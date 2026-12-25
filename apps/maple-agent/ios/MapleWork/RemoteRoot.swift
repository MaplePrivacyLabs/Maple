import SwiftUI

struct RemoteRoot: View {
  let state: WorkState
  @Environment(WorkStore.self) private var store
  @State private var pairing: Peer?
  @State private var forget: Peer?
  @State private var signOut = false
  @State private var nickname: NameChange?

  private enum Page: Hashable {
    case computer(String)
    case task(String, String)
  }

  private var path: [Page] {
    guard let peer = state.selected, state.stage != .computers else { return [] }
    var pages: [Page] = [.computer(peer.endpoint)]
    if let chat = state.chat { pages.append(.task(peer.endpoint, chat.id)) }
    return pages
  }

  var body: some View {
    NavigationStack(
      path: Binding(
        get: { path },
        set: { next in
          guard next.count < path.count else { return }
          store.send(next.isEmpty ? .computers : .projects, from: state)
        })
    ) {
      computerList
        .navigationDestination(for: Page.self) { page in
          // NavigationStack retains destinations by path. Subscribe inside
          // the destination so a pairing or a new event updates it in place.
          CurrentWork { state in
            switch page {
            case .computer(let endpoint):
              if let peer = state.selected, peer.endpoint == endpoint {
                ComputerView(state: state, peer: peer, forget: $forget)
              }
            case .task(let endpoint, let id):
              if state.selected?.endpoint == endpoint, let chat = state.chat, chat.id == id {
                ConversationView(state: state, chat: chat)
              }
            }
          }
        }
    }
    .overlay(alignment: .top) { ActivityBanner(state: state) }
    .sheet(item: $pairing) { host in
      PairComputer(peer: host, state: state)
        .presentationDetents([.medium, .large])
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
        "Remove the pairing and unresolved receipt for \(host.suffix) from this iPhone. Tasks keep running. Revoke this iPhone on the computer to remove its access."
      )
    }
    .alert("Sign out of Maple Work?", isPresented: $signOut) {
      Button("Cancel", role: .cancel) {}
      Button("Sign out", role: .destructive) { store.send(.signOut, from: state) }
        .accessibilityIdentifier("confirm-sign-out")
    } message: {
      Text("Unsent drafts will be cleared. Your paired computers stay saved for this account.")
    }
  }

  private var computerList: some View {
    List {
      Section {
        VStack(alignment: .leading, spacing: 12) {
          Image(systemName: "laptopcomputer.and.iphone")
            .font(.system(size: 36, weight: .regular)).foregroundStyle(.workTint)
            .accessibilityHidden(true)
          Text("Connect a computer").font(.title3.weight(.semibold))
          Text(
            "Sign in to Maple Work with the same account on your Mac. In Settings, open Remote computers and turn on remote access."
          )
          .font(.subheadline).foregroundStyle(.secondary)
        }
        .padding(.vertical, 10)
      }
      if !state.connected.isEmpty || state.matches != nil { ComputerSearch(state: state) }
      if let issue = state.issue {
        Section {
          Label {
            Text(issue.label)
          } icon: {
            Image(systemName: "exclamationmark.circle")
          }
          .accessibilityIdentifier("work-issue")
        }
      }
      Section {
        if state.busy && state.computers.isEmpty {
          ProgressView("Looking for computers…")
        } else if state.computers.isEmpty && state.issue == nil {
          Text("No computers found").foregroundStyle(.secondary)
        }
        ForEach(state.computers) { peer in
          HStack(spacing: 12) {
            Image(systemName: "desktopcomputer").foregroundStyle(.secondary)
              .font(.title2).accessibilityHidden(true)
            VStack(alignment: .leading, spacing: 3) {
              if peer.name.isEmpty { Text("Saved computer") } else { Text(verbatim: peer.name) }
              Text(verbatim: peer.suffix).font(.caption.monospaced()).foregroundStyle(.secondary)
              if state.connected.contains(peer.endpoint) {
                let unread = state.activity.filter { $0.endpoint == peer.endpoint && $0.unread }
                  .count
                HStack(spacing: 5) {
                  Circle().fill(.green).frame(width: 7, height: 7)
                  Text("Connected")
                  if unread > 0 { Text("· \(unread) unread").foregroundStyle(.workTint) }
                }.font(.caption).foregroundStyle(.secondary)
              }
            }
            Spacer(minLength: 0)
            if peer.listed {
              Button(peer.action) {
                if peer.pairing == .new {
                  pairing = peer
                } else {
                  store.send(.connect(endpoint: peer.endpoint), from: state)
                }
              }.buttonStyle(.bordered).accessibilityIdentifier("open-computer")
                .accessibilityHint(Text(verbatim: peer.name + " · " + peer.suffix))
            } else {
              Text("Offline").font(.caption).foregroundStyle(.secondary)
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
                Image(systemName: "ellipsis.circle")
              }
              .accessibilityLabel("Manage computer")
              .accessibilityHint(Text(verbatim: peer.name + " · " + peer.suffix))
            }
          }.padding(.vertical, 5)
        }
        Button {
          store.send(.discover, from: state)
        } label: {
          Label("Find computers", systemImage: "arrow.clockwise")
        }.accessibilityIdentifier("discover")
      }
      Section {
        if let user = state.account {
          DisclosureGroup("Account") {
            if let email = user.email { Text(verbatim: email).privacySensitive() }
            Text(state.devRelay ? "Dev relay" : "Local server").foregroundStyle(.secondary)
          }
        }
        Button("Sign out", role: .destructive) { signOut = true }
          .accessibilityIdentifier("sign-out")
      }
    }
    .disabled(state.busy)
    .navigationTitle("Computers")
    .toolbar {
      ToolbarItem(placement: .topBarTrailing) {
        if state.computers.contains(where: { $0.pairing == .paired }) {
          ActivityButton(state: state)
        } else {
          Image("MapleMark").resizable().scaledToFit().frame(width: 26, height: 26)
            .foregroundStyle(.workTint).accessibilityLabel("Maple Work")
        }
      }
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
            .font(.headline)
          Text(
            "On this computer, open Remote computers and choose Show pairing code. Each code works once."
          )
          .font(.subheadline).foregroundStyle(.secondary)
          SecureField("Pairing code", text: $code)
            .textContentType(.oneTimeCode).keyboardType(.asciiCapable)
            .textInputAutocapitalization(.characters).autocorrectionDisabled()
            .accessibilityIdentifier("pairing-code")
            .focused($focus).submitLabel(.go).onSubmit(pair)
            .inputSurface()
          Button("Pair", action: pair).buttonStyle(PrimaryAction())
            .accessibilityIdentifier("pair")
            .disabled(code.isEmpty || state.busy)
        }.padding(22)
      }
      .navigationTitle("Pair this iPhone").navigationBarTitleDisplayMode(.inline)
      .toolbar {
        ToolbarItem(placement: .cancellationAction) { Button("Cancel") { dismiss() } }
      }
    }
    .onAppear { focus = true }
    .onDisappear { code.removeAll() }
  }

  private func pair() {
    guard !code.isEmpty && store.send(.pair(endpoint: peer.endpoint, code: code), from: state)
    else { return }
    code.removeAll()
    dismiss()
  }
}
