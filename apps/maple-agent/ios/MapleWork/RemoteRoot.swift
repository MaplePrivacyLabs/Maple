import SwiftUI

struct RemoteRoot: View {
  let state: WorkState
  @Environment(WorkStore.self) private var store
  @State private var pairing: Peer?
  @State private var forget: Peer?
  @Environment(\.locale) private var locale
  @State private var settings = false
  @State private var names: [String: String] = [:]
  @State private var nickname: NameChange?
  @Environment(\.scenePhase) private var phase
  @State private var showResume = false

  @State private var navigation = WorkNavigation()
  @State private var departure: Departure?
  @Environment(\.horizontalSizeClass) private var width
  @AppStorage("work.ui.sidebarHidden") private var savedSidebarHidden = false
  @State private var pendingSidebarHidden: Bool?
  private typealias Page = WorkNavigation.Page

  private var hostPath: [Page] {
    if state.stage == .computers { return [.directory] }
    // Do not push a project page for the brief interval between joining
    // a host and opening the selected task (or creating an empty one).
    if state.workspace.direct {
      if let chat = state.conversationPage { return [chat] }
      if state.busy { return [] }
    }
    var pages: [Page] = state.phone?.allChats == true ? [.phoneLibrary] : []
    if let peer = state.selected { pages.append(.computer(peer.endpoint)) }
    if let chat = state.conversationPage { pages.append(chat) }
    return pages
  }

  private func reconcile() {
    navigation.reconcile(hostPath, ticket: state.ticket, busy: state.busy) { intent in
      store.send(intent, from: state)
    }
    if let departure, navigation.visible(hostPath).contains(departure.page) {
      self.departure = nil
    }
  }

  private var path: [Page] { navigation.visible(hostPath) }

  private func pop(to next: [Page]) {
    // Reflect a native pop immediately, including when a ticket is in flight.
    let current = path
    navigation.pop(to: next, from: hostPath)
    if let page = current.last, path != current {
      departure = Departure(page: page, snapshot: store.transitionSnapshot())
    }
    reconcile()
  }

  // SwiftUI can write .detailOnly just before a fold or resize, while
  // the size class is still regular. Show the change immediately, but
  // only save a preference if the window stays at the same width.
  private var sidebarHidden: Binding<Bool> {
    Binding(
      get: { pendingSidebarHidden ?? savedSidebarHidden },
      set: { pendingSidebarHidden = $0 == savedSidebarHidden ? nil : $0 })
  }

  private var columns: Binding<NavigationSplitViewVisibility> {
    Binding(
      get: { sidebarHidden.wrappedValue ? .detailOnly : .all },
      set: { value in
        // Compact navigation and a regular-width sidebar are independent.
        if width == .regular { sidebarHidden.wrappedValue = value == .detailOnly }
      })
  }

  private var compactColumn: Binding<NavigationSplitViewColumn> {
    Binding(
      get: { path.isEmpty ? .sidebar : .detail },
      set: { column in
        if width == .compact && column == .sidebar { pop(to: []) }
      })
  }

  private func destination(_ page: Page) -> some View {
    Destination(
      page: page, departure: $departure, forget: $forget, showResume: $showResume,
      settings: $settings, pairing: $pairing, nickname: $nickname)
  }

  var body: some View {
    NavigationSplitView(columnVisibility: columns, preferredCompactColumn: compactColumn) {
      Workspaces(state: state, settings: $settings)
        .navigationSplitViewColumnWidth(min: 248, ideal: 300)
    } detail: {
      // The first page is the detail root. Opening a task via All tasks
      // or All chats pushes one more page within that same column.
      NavigationStack(
        path: Binding(
          get: { Array(path.dropFirst()) },
          set: { next in pop(to: Array(path.prefix(1)) + next) })
      ) {
        Group {
          if let page = path.first ?? departure?.page {
            destination(page).id(page)
          } else if state.busy {
            ProgressView("Connecting…")
              .frame(maxWidth: .infinity, maxHeight: .infinity)
              .background(Color.paper.ignoresSafeArea())
          } else {
            // The window widened while Workspaces was on top. Let the
            // user choose a destination without silently opening a chat.
            VStack(spacing: 24) {
              Text("Ask Maple anything…")
                .font(.display(33)).foregroundStyle(Color.displayInk)
                .multilineTextAlignment(.center).accessibilityAddTraits(.isHeader)
              Button("New chat", systemImage: "square.and.pencil") {
                store.send(.openPhoneChat(id: nil), from: state)
              }
              .buttonStyle(.bordered).buttonBorderShape(.capsule).controlSize(.large)
              .accessibilityIdentifier("start-chat")
            }
            .padding(18)
            .frame(maxWidth: .infinity, maxHeight: .infinity)
            .background(Color.paper.ignoresSafeArea())
          }
        }
        .navigationDestination(for: Page.self) { page in destination(page) }
      }
      .navigationSplitViewColumnWidth(min: 320, ideal: 640)
    }
    .navigationSplitViewStyle(.balanced)
    .environment(\.workSidebarHidden, width == .regular ? sidebarHidden : nil)
    .onGeometryChange(for: CGFloat.self, of: { $0.size.width }) { _, _ in pendingSidebarHidden = nil }
    .onChange(of: width) { pendingSidebarHidden = nil }
    .task(id: pendingSidebarHidden) {
      guard let hidden = pendingSidebarHidden else { return }
      do { try await Task.sleep(for: .milliseconds(250)) } catch { return }
      guard width == .regular, pendingSidebarHidden == hidden else { return }
      savedSidebarHidden = hidden
      pendingSidebarHidden = nil
    }
    // A pop can complete during a send or an authority refresh, when
    // there isn't an available command ticket yet.
    .onChange(of: state.ticket) { _, _ in reconcile() }
    // Refresh the cached navigation title without replacing the settings sheet.
    .id(locale.identifier)
    .environment(\.workNames, names)
    // UniFFI creates a new Swift wrapper for the same account on each
    // frame. Load once on entering work, independent of frame identities.
    .task(id: state.selected != nil || state.phone != nil) {
      if state.selected != nil || state.phone != nil, names.isEmpty,
        let service = state.account?.services,
        let catalog = await service.workCatalog(),
        !Task.isCancelled
      {
        names = catalog.names
      }
    }
    .overlay(alignment: state.chat == nil ? .bottom : .top) {
      if state.resuming {
        if showResume && state.chat == nil {
          HStack(spacing: 8) {
            ProgressView().controlSize(.small)
            Text("Reconnecting…").font(.footnote.weight(.medium))
          }
          .padding(.horizontal, 14).padding(.vertical, 9)
          .background(.regularMaterial, in: Capsule()).padding(.vertical, 8)
          .accessibilityElement(children: .combine)
          .accessibilityIdentifier("resume-progress")
          .allowsHitTesting(false)
        }
      } else if state.phone == nil {
        ActivityBanner(state: state)
      }
    }
    .task(id: state.resuming && phase == .active) {
      showResume = false
      guard state.resuming, phase == .active else { return }
      do {
        try await Task.sleep(for: .milliseconds(450))
        showResume = true
      } catch {}
    }
    .sheet(item: $pairing) { host in
      PairComputer(peer: host, state: state)
        .presentationDetents([.large])
        .presentationDragIndicator(.visible)
        .privateWhenInactive()
    }
    .onChange(of: state.stage) { _, stage in
      if stage != .computers { pairing = nil }
    }
    .sheet(item: $nickname) { target in
      NameForm(target: target) { name in
        store.send(.nickname(endpoint: target.id, value: name), from: state)
      }.privateWhenInactive()
    }
    .alert(
      "Forget this computer?",
      isPresented: Binding(
        get: { forget != nil }, set: { if !$0 { forget = nil } }
      ), presenting: forget
    ) { host in
      Button("Cancel", role: .cancel) {}
      Button("Forget computer", role: .destructive) {
        store.send(.forget(endpoint: host.endpoint), from: state)
      }.accessibilityIdentifier("confirm-forget")
    } message: { host in
      Text(
        "Remove the pairing and unresolved receipt for \(host.suffix) from this device. Tasks keep running. Revoke this device on the computer to remove its access."
      )
    }
    .sheet(isPresented: $settings) {
      CurrentWork { current in
        if let service = current.account?.services {
          WorkSettings(state: current, account: service)
        } else if current.resuming {
          ProgressView("Reconnecting…")
        }
      }.privateWhenInactive()
    }
  }

  private struct Departure {
    let page: Page
    let snapshot: WorkStore
  }

  // NavigationStack retains destinations by path. Read the binding here
  // so an already-pushed page keeps its content for the exit transition.
  private struct Destination: View {
    let page: Page
    @Binding var departure: Departure?
    @Binding var forget: Peer?
    @Binding var showResume: Bool
    @Binding var settings: Bool
    @Binding var pairing: Peer?
    @Binding var nickname: NameChange?
    @Environment(WorkStore.self) private var store

    var body: some View {
      let exiting = departure?.page == page ? departure?.snapshot : nil
      CurrentWork { state in
        switch page {
        case .phoneLibrary:
          PhoneLibrary(state: state)
        case .directory:
          ComputerDirectory(
            state: state, settings: $settings, pairing: $pairing, forget: $forget,
            nickname: $nickname)
        case .computer(let endpoint):
          if let peer = state.selected, peer.endpoint == endpoint {
            ComputerView(state: state, peer: peer, forget: $forget)
          }
        case .task, .phoneChat:
          if state.conversationPage == page, let chat = state.chat {
            ConversationView(
              state: state, chat: chat, reconnecting: state.resuming && showResume,
              settings: $settings)
          }
        }
      }
      .environment(exiting ?? store)
      .allowsHitTesting(exiting == nil)
      .onDisappear { if departure?.page == page { departure = nil } }
    }
  }

}

extension EnvironmentValues {
  /// Only a regular window has a collapsible sidebar. Compact back
  /// navigation never writes the user's wide-window preference.
  @Entry var workSidebarHidden: Binding<Bool>?
  var workSidebarVisible: Bool { workSidebarHidden?.wrappedValue == false }
}

private struct ComputerDirectory: View {
  let state: WorkState
  @Binding var settings: Bool
  @Binding var pairing: Peer?
  @Binding var forget: Peer?
  @Binding var nickname: NameChange?
  @Environment(WorkStore.self) private var store

  @Environment(\.workSidebarVisible) private var sidebar

  var body: some View {
    let paired = state.computers.contains(where: { $0.pairing == .paired })
    return List {
      if !paired {
        ComputerGuide()
          .listRowBackground(Color.clear)
          .listRowInsets(EdgeInsets(top: 16, leading: 0, bottom: 0, trailing: 0))
      } else {
        Text("Computers")
          .font(.display()).foregroundStyle(Color.displayInk)
          .accessibilityAddTraits(.isHeader)
          .listRowBackground(Color.clear)
          .listRowInsets(EdgeInsets(top: 12, leading: 2, bottom: 0, trailing: 0))
        if !state.connected.isEmpty || state.matches != nil { ComputerSearch(state: state) }
      }
      if let account = state.account, !account.verified, account.email != nil,
        let service = account.services
      {
        VerifyEmail(service: service) { store.send(.discover, from: state) }
          .listRowBackground(Color.surface)
      }
      if state.issue != nil && state.issue != .verifyEmail {
        Section { StatusMessage(state: state) }.listRowBackground(Color.surface)
      }
      Section {
        if state.busy && state.computers.isEmpty {
          ProgressView("Looking for computers…").padding(.vertical, 8)
        } else if state.computers.isEmpty && state.issue == nil {
          Text("No computers found").foregroundStyle(Color.quietInk)
        }
        ForEach(state.computers) { peer in
          computer(peer)
        }
      }.listRowBackground(Color.surface)
      Section {
        Button {
          store.send(.discover, from: state)
        } label: {
          Label("Find computers", systemImage: "arrow.clockwise")
            .font(.chrome(16, emphasis: true)).frame(maxWidth: .infinity, minHeight: 44)
        }.accessibilityIdentifier("discover").buttonStyle(PressSurface())
          .foregroundStyle(Color.ink)
        if paired {
          DisclosureGroup("Connect a computer") {
            ComputerGuide.instructions.padding(.vertical, 8)
          }.font(.chrome(15)).tint(Color.quietInk)
        }
      }.listRowBackground(Color.clear)
    }
    .workList().listSectionSpacing(16)
    .scrollDismissesKeyboard(.interactively)
    .disabled(state.busy)
    .navigationTitle("Computers")
    .navigationBarTitleDisplayMode(.inline)
    .toolbar {
      if !sidebar {
        ToolbarItem(placement: .principal) { Wordmark() }
        ToolbarItem(placement: .topBarTrailing) {
          if paired {
            ActivityButton(state: state)
          } else {
            PhoneSettingsButton(state: state, settings: $settings)
          }
        }
      }
    }
  }

  private func computer(_ peer: Peer) -> some View {
    let connected = state.connected.contains(peer.endpoint)
    let unread = state.activity.filter { $0.endpoint == peer.endpoint && $0.unread }.count
    return HStack(spacing: 4) {
      ViewThatFits(in: .horizontal) {
        HStack(spacing: 9) {
          Image(systemName: "desktopcomputer").font(.title3).foregroundStyle(Color.displayInk)
            .accessibilityHidden(true)
          peerName(peer, connected: connected, unread: unread)
          open(peer).fixedSize()
        }
        VStack(alignment: .leading, spacing: 5) {
          peerName(peer, connected: connected, unread: unread)
          open(peer)
        }
      }
      if peer.pairing != .new {
        Menu {
          if peer.pairing == .paired {
            Button("Nickname", systemImage: "character.cursor.ibeam") {
              nickname = .computer(peer)
            }
          }
          Button("Forget computer", role: .destructive) { forget = peer }
        } label: {
          Image(systemName: "ellipsis").frame(minWidth: 44, minHeight: 44)
            .foregroundStyle(Color.quietInk).contentShape(Rectangle())
        }
        .accessibilityLabel("Manage computer")
        .accessibilityHint(Text(verbatim: peer.name + " · " + peer.suffix))
      }
    }
    .padding(.vertical, 6)
  }

  private func peerName(_ peer: Peer, connected: Bool, unread: Int) -> some View {
    VStack(alignment: .leading, spacing: 4) {
      Group {
        if peer.name.isEmpty { Text("Saved computer") } else { Text(verbatim: peer.name) }
      }.font(.chrome(16, emphasis: true)).foregroundStyle(Color.ink)
      Text(verbatim: peer.suffix).font(.caption.monospaced()).foregroundStyle(Color.quietInk)
      if connected {
        HStack(spacing: 5) {
          Circle().fill(Color.finishedDot).frame(width: 7, height: 7)
          Text("Connected")
          if unread > 0 { Text("· \(unread) unread").foregroundStyle(.workTint) }
        }.font(.caption).foregroundStyle(Color.quietInk)
      }
    }.frame(maxWidth: .infinity, alignment: .leading)
  }

  @ViewBuilder private func open(_ peer: Peer) -> some View {
    if peer.listed {
      Button(peer.action) {
        if peer.pairing == .new {
          pairing = peer
        } else {
          store.send(.connect(endpoint: peer.endpoint), from: state)
        }
      }
      .buttonStyle(.borderedProminent).buttonBorderShape(.capsule)
      .tint(Color.heading).foregroundStyle(Color.paper)
      .font(.chrome(15, emphasis: true)).frame(minHeight: 44)
      .accessibilityIdentifier("open-computer")
      .accessibilityHint(Text(verbatim: peer.name + " · " + peer.suffix))
    } else {
      Text("Offline").font(.caption).foregroundStyle(Color.quietInk)
    }
  }

}

struct CurrentWork<Content: View>: View {
  @Environment(WorkStore.self) private var store
  @ViewBuilder let content: (WorkState) -> Content

  var body: some View {
    if let state = store.state { content(state) }
  }
}

extension Peer: Identifiable {
  public var id: String { endpoint }

  var action: LocalizedStringKey {
    switch pairing {
    case .new: "Pair"
    case .pending: "Finish pairing"
    case .paired: "Open"
    }
  }
}

private struct PairComputer: View {
  let peer: Peer
  let state: WorkState
  @Environment(WorkStore.self) private var store
  @Environment(\.dismiss) private var dismiss
  @State private var code = ""
  @FocusState private var focus: Bool

  var body: some View {
    NavigationStack {
      ScrollView {
        VStack(alignment: .leading, spacing: 18) {
          Text(verbatim: peer.name + " · " + peer.suffix)
            .font(.chrome(18, emphasis: true))
          Text(
            "On this computer, open Remote computers and choose Show pairing code. Each code works once."
          )
          .font(.subheadline).foregroundStyle(.secondary)
          PairingCodeField(code: $code, focused: focus)
            .focused($focus).submitLabel(.go).onSubmit(pair)
          Button("Pair", action: pair).buttonStyle(PrimaryAction())
            .accessibilityIdentifier("pair")
            .disabled(!canPair)
        }.padding(22)
      }
      .background(Color.paper)
      .navigationTitle(LocalDevice.pair).navigationBarTitleDisplayMode(.inline)
      .toolbar {
        ToolbarItem(placement: .cancellationAction) { Button("Cancel") { dismiss() } }
      }
    }
    .onAppear { focus = true }
    .onDisappear { code.removeAll() }
  }

  private var canPair: Bool { code.count == 8 && !state.busy }

  private func pair() {
    guard canPair && store.send(.pair(endpoint: peer.endpoint, code: code), from: state)
    else { return }
    code.removeAll()
    dismiss()
  }
}

/// A single secure editor keeps paste, deletion, AutoFill and VoiceOver native.
/// The cells mirror the computer's four-and-four grouping, never eight fields.
private struct PairingCodeField: View {
  @Binding var code: String
  let focused: Bool
  @Environment(\.isSceneCaptured) private var captured
  @Environment(\.scenePhase) private var phase

  var body: some View {
    SecureField("Pairing code", text: Binding(get: { code }, set: edit))
      .textContentType(.oneTimeCode).keyboardType(.asciiCapable)
      .textInputAutocapitalization(.characters).autocorrectionDisabled()
      .accessibilityIdentifier("pairing-code")
      .frame(height: 52)
      .tint(.clear)
      .overlay {
        let characters = Array(code)
        HStack(spacing: 5) {
          ForEach(0..<8, id: \.self) { index in
            if index == 4 {
              Capsule().fill(Color.quietInk).frame(width: 10, height: 2)
            }
            let active = focused && index == min(characters.count, 7)
            let visible = focused && phase == .active && !captured
            Text(
              verbatim: index < characters.count ? (visible ? String(characters[index]) : "•") : ""
            )
            .font(.system(.title3, design: .monospaced, weight: .medium))
            .lineLimit(1).minimumScaleFactor(0.5)
            .foregroundStyle(Color.ink)
            .frame(maxWidth: .infinity, maxHeight: .infinity)
            .background(Color.inputWell, in: RoundedRectangle(cornerRadius: 10))
            .overlay {
              RoundedRectangle(cornerRadius: 10)
                .strokeBorder(
                  active ? Color.workFocus : Color.workBorder, lineWidth: active ? 2 : 1)
            }
          }
        }
        .background(Color.paper)
        .privacySensitive()
        .allowsHitTesting(false)
        .accessibilityHidden(true)
      }
      .frame(maxWidth: 415)
      .environment(\.layoutDirection, .leftToRight)
  }

  private func edit(_ input: String) {
    // Software keyboard capitalization doesn't cover hardware keyboards
    // or paste. Match the host's ASCII alphabet and never truncate a paste.
    var value = input.trimmingCharacters(in: .whitespacesAndNewlines)
    if value.count == 9, value.dropFirst(4).first == "-" {
      value.remove(at: value.index(value.startIndex, offsetBy: 4))
    }
    guard value.utf8.count <= 8,
      value.allSatisfy({ $0.isASCII && ($0.isLetter || ("2"..."7").contains($0)) })
    else { return }
    code = value.uppercased()
  }
}
