import SwiftUI

struct ConversationView: View {
  let state: WorkState
  let chat: Chat
  let reconnecting: Bool
  @Binding var settings: Bool
  @Environment(WorkStore.self) private var store
  @State private var reviewID: String?
  @State private var voice = WorkVoice()
  @State private var queue = false
  @State private var titleWidth: CGFloat = 180
  @State private var fullAccessRevision: UInt64?

  @Environment(\.verticalSizeClass) private var verticalSize
  @Environment(\.dynamicTypeSize) private var typeSize
  @Environment(\.accessibilityReduceMotion) private var still
  @Environment(\.workSidebarHidden) private var sidebarHidden
  private var sidebar: Bool { sidebarHidden?.wrappedValue == false }

  private var fresh: Bool {
    chat.history == nil && !chat.earlier && chat.run == nil && chat.review == nil
      && (state.phone != nil || chat.canSend) && store.rows.isEmpty && store.outgoing == nil
  }

  private var remoteActivity: Bool {
    state.activity.contains { $0.unread || $0.kind == .permission || $0.kind == .question }
  }

  private var title: Text {
    if state.phone != nil && chat.title.isEmpty { return Text("New chat") }
    // The host supplies its English placeholder before the first prompt.
    // Localize the empty state only. Keep named conversations verbatim.
    if chat.title.isEmpty || (fresh && chat.title == "New task") { return Text("New task") }
    return Text(verbatim: chat.title)
  }

  private var workspaceButton: some View {
    Button("Workspaces", systemImage: "sidebar.leading") {
      if let sidebarHidden {
        withAnimation(still ? nil : .default) { sidebarHidden.wrappedValue = false }
      } else {
        store.send(.workspaces, from: state)
      }
    }.disabled(state.busy).accessibilityIdentifier("show-workspaces")
  }

  var body: some View {
    let titleGutter: CGFloat = !sidebar && remoteActivity && !fresh ? 211 : 160
    GeometryReader { area in
      let first = fresh
      let room =
        first && area.size.height >= 320 && !typeSize.isAccessibilitySize
        && state.issue == nil && state.phone?.notice == nil && chat.attachments.isEmpty
        && !voice.dictating
      VStack(spacing: 0) {
        if first {
          Spacer(minLength: 0)
          if room {
            Text(state.phone == nil ? "Work on anything…" : "Ask Maple anything…")
              .font(.display(33)).foregroundStyle(Color.displayInk)
              .multilineTextAlignment(.center).minimumScaleFactor(0.83)
              .padding(.horizontal, 18)
              .padding(.bottom, area.size.height >= 520 ? 39 : 15)
              .accessibilityAddTraits(.isHeader)
              .transition(.identity)
          }
          if state.phone == nil && area.size.height >= 250 && !voice.dictating {
            Label {
              Text(verbatim: chat.project).lineLimit(1).truncationMode(.middle)
            } icon: {
              Image(systemName: "folder")
            }
            .font(.chrome(15, emphasis: true)).foregroundStyle(Color.ink)
            .frame(maxWidth: .infinity, alignment: .leading)
            .padding(.horizontal, 22).padding(.bottom, 10)
            .frame(maxWidth: WorkLayout.conversationWidth)
            .transition(.identity)
          }
        } else {
          // Reset estimated scroll offsets on compaction. Retain the
          // composer, toolbar and sheets when the timeline is replaced.
          Transcript(earlier: chat.earlier, history: chat.history != nil, busy: state.busy)
            .id(chat.rowsEpoch)
            .transition(still ? .identity : .opacity.animation(.easeOut(duration: 0.12)))
        }

        dock(first: first, height: area.size.height)
          .frame(maxWidth: WorkLayout.conversationWidth)
          // Let the keyboard and the new-task layout move the whole tray.
          // Without a geometry boundary, controls that change identity can
          // animate in screen coordinates and escape the rounded background.
          .geometryGroup()

        if first {
          if room && area.size.height >= 480 {
            if state.phone != nil {
              VStack(spacing: 14) {
                PhonePrivacy()
                if !sidebar {
                  Group {
                    if state.computers.contains(where: { $0.pairing == .paired }) {
                      workspaceButton
                    } else {
                      RemoteComputersButton(state: state)
                    }
                  }
                  .font(.chrome(14, emphasis: true)).tint(Color.ink).frame(minHeight: 44)
                }
              }
              .padding(.horizontal).padding(.top, 18)
              .transition(.identity)
            } else {
              Label("Encrypted and private at every step", systemImage: "lock")
                .font(.footnote).foregroundStyle(Color.quietInk)
                .padding(.horizontal).padding(.top, 18).multilineTextAlignment(.center)
                .transition(.identity)
            }
          }
          Spacer(minLength: 0)
        }
      }
      .frame(maxWidth: .infinity, maxHeight: .infinity)
      .animation(still ? nil : .smooth(duration: 0.23), value: first)
      .background(Color.paper.ignoresSafeArea())
    }
    // A principal Menu asks for its unbounded intrinsic title. Even with
    // the sidebar visible, the system can place status items beside it.
    .onGeometryChange(for: CGFloat.self) { geometry in
      max(121, min(356, geometry.size.width - titleGutter))
    } action: { width in
      titleWidth = width
    }
    .navigationTitle(title)
    .navigationBarTitleDisplayMode(.inline)
    .toolbar {
      if state.phone != nil {
        ToolbarItem(placement: .principal) {
          Menu {
            Button("Files", systemImage: "folder") {
              store.send(.phoneFiles(chat: chat.id), from: state)
            }
            .badge(state.phone?.documents.count ?? 0)
            .disabled(state.busy)
            .accessibilityIdentifier("phone-file-menu")
            Divider()
            if !sidebar { workspaceButton }
            RemoteComputersButton(state: state)
            PhoneSettingsButton(state: state, settings: $settings)
          } label: {
            VStack(spacing: 1) {
              if !chat.title.isEmpty {
                title.font(.chrome(16, emphasis: true)).foregroundStyle(Color.heading).lineLimit(1)
              }
              HStack(spacing: 5) {
                Text(LocalDevice.label)
                  .font(chat.title.isEmpty ? .chrome(16, emphasis: true) : .caption2)
                  .foregroundStyle(chat.title.isEmpty ? Color.heading : Color.quietInk)
                  .lineLimit(1)
                Image(systemName: "chevron.down").font(.caption2.weight(.semibold))
                  .foregroundStyle(Color.quietInk)
              }
            }.frame(maxWidth: titleWidth, minHeight: 44).contentShape(Rectangle())
          }.accessibilityIdentifier("phone-menu")
        }
        ToolbarItemGroup(placement: .topBarTrailing) {
          if !sidebar && remoteActivity { ActivityButton(state: state) }
          if !fresh && !sidebar {
            NewChatButton(state: state)
          } else if !sidebar && !remoteActivity {
            PhoneSettingsButton(state: state, settings: $settings)
          }
        }
      } else {
        ToolbarItem(placement: .principal) { remoteTitle }
        if !sidebar { ToolbarItem(placement: .topBarTrailing) { ActivityButton(state: state) } }
      }
    }
    .environment(voice)
    .modifier(
      VoiceLifetime(
        voice: voice, client: state.account?.services,
        target: state.conversationPage, editor: chat.editor)
    )
    .modifier(WorkPanel(state: state, enabled: true))
    .sheet(
      isPresented: Binding(
        get: { reviewID != nil && reviewID == chat.review?.id },
        set: { if !$0 { reviewID = nil } })
    ) {
      CurrentWork { current in
        if current.conversationPage == state.conversationPage, let active = current.chat,
          let review = active.review, review.id == reviewID
        {
          ReviewSheet(state: current, chat: active, review: review)
            .id(review.id).privateWhenInactive()
        }
      }
    }
    .onChange(of: chat.review?.id) { _, id in
      if id != reviewID { reviewID = nil }
    }
    .sheet(isPresented: $queue) {
      CurrentWork { current in
        if let active = current.chat, active.id == chat.id {
          QueueSheet(state: current, chat: active)
        }
      }
      .presentationDetents([.medium, .large]).privateWhenInactive()
    }
    .alert(
      "Use full access?",
      isPresented: Binding(
        get: { fullAccessRevision != nil && fullAccessRevision == chat.settingsRevision },
        set: { if !$0 { fullAccessRevision = nil } }
      ), presenting: fullAccessRevision
    ) { revision in
      Button("Cancel", role: .cancel) {}
      Button("Use full access", role: .destructive) {
        store.send(
          .setAccess(mode: .fullAccess, revision: revision, confirmed: true), from: state)
      }
    } message: { _ in
      Text(
        "This agent can act on the computer without asking, including making changes outside this project."
      )
    }
  }

  private var remoteTitle: some View {
    Button {
      store.send(.inspect, from: state)
    } label: {
      VStack(spacing: 1) {
        HStack(spacing: 5) {
          title
            .font(.chrome(16, emphasis: true)).foregroundStyle(Color.heading).lineLimit(1)
          if chat.history == nil {
            Image(systemName: "chevron.down").font(.caption2.weight(.semibold))
              .foregroundStyle(Color.quietInk)
              .opacity(state.resuming ? 0 : 1)
          }
        }
        if let peer = state.selected {
          // Use the subtitle's space while the task is unavailable. The
          // toolbar and transcript keep their size and VoiceOver identity.
          Group {
            if reconnecting {
              Label("Reconnecting…", systemImage: "arrow.triangle.2.circlepath")
                .labelStyle(.titleAndIcon)
                .foregroundStyle(Color.workTint)
            } else {
              Text(verbatim: peer.name).foregroundStyle(Color.quietInk)
            }
          }
          .font(.caption2).lineLimit(1)
          .accessibilityLabel(Text(verbatim: peer.name))
        }
      }.frame(maxWidth: titleWidth, minHeight: 44).contentShape(Rectangle())
    }
    .buttonStyle(PressSurface(dimWhenDisabled: !state.resuming))
    .accessibilityIdentifier("task-details")
    .accessibilityValue(reconnecting ? Text("Reconnecting…") : Text(verbatim: ""))
    .accessibilityHint("Task details")
    .disabled(state.busy || chat.history != nil)
  }

  private func dock(first: Bool, height: CGFloat) -> some View {
    let compactAccessories =
      verticalSize == .compact ? height < 180 : typeSize.isAccessibilitySize && height < 420
    let editing = chat.review == nil && (chat.canSend || state.phone != nil)
    let tools =
      chat.compacting || chat.aside != nil || !(chat.agents?.isEmpty ?? true)
      || !chat.queued.isEmpty
    return VStack(spacing: 6) {
      StatusMessage(state: state)
      if let phone = state.phone {
        if let active = state.list.rows.first(where: { $0.working || $0.waiting }),
          active.id != chat.id
        {
          Button {
            store.send(.openTask(id: active.id), from: state)
          } label: {
            VStack(spacing: 3) {
              Label(
                "Return to active chat",
                systemImage: active.waiting ? "hand.raised" : "bubble.left.and.bubble.right"
              ).font(.chrome(15, emphasis: true))
              if !compactAccessories {
                Text("One chat can run at a time on this device.")
                  .font(.caption).foregroundStyle(Color.quietInk)
              }
            }
            .frame(minHeight: 44)
          }
          .disabled(state.busy).accessibilityIdentifier("active-phone-chat")
          .accessibilityHint(Text(verbatim: active.title))
        } else if let notice = phone.notice {
          PhoneNoticeBar(state: state, notice: notice)
        }
      }
      VoiceBar()
      if let history = chat.history {
        historyControls(history)
      } else {
        // At larger text sizes even a portrait keyboard can leave too little
        // room. Dismissing it restores agents, side questions and the queue.
        if state.phone == nil && tools && (!editing || !compactAccessories) {
          HStack(spacing: 8) {
            ConversationTools(state: state, chat: chat)
            if !chat.queued.isEmpty {
              Button {
                queue = true
              } label: {
                Label("\(chat.queued.count)", systemImage: "text.badge.plus")
                  .frame(minWidth: 44, minHeight: 44)
              }
              .disabled(state.busy)
              .accessibilityLabel("Queued messages").accessibilityIdentifier("queued")
            }
          }.padding(.horizontal, 6)
        }
        if editing {
          Composer(
            state: state, chat: chat, first: first, height: height,
            compactAccessories: compactAccessories, fullAccessRevision: $fullAccessRevision
          )
          .id(chat.draftScope)
        } else {
          if chat.review != nil {
            Button {
              reviewID = chat.review?.id
            } label: {
              Label("Review request", systemImage: "hand.raised")
            }
            .buttonStyle(PrimaryAction()).accessibilityIdentifier("review-request")
          }
          if chat.settingsRevision != nil || chat.run != nil {
            HStack {
              ModeMenu(state: state, chat: chat, fullAccessRevision: $fullAccessRevision)
              Spacer()
              if let run = chat.run { StopRun(state: state, run: run) }
            }
          }
        }
      }
    }
    .frame(maxWidth: .infinity)
    .padding(.horizontal, 12).padding(.vertical, first ? 0 : 6)
  }

  private func historyControls(_ history: HistoryPosition) -> some View {
    HStack {
      Button("Older") { store.send(.earlier, from: state) }.disabled(!history.older)
      Spacer()
      Button("Back to task") { store.send(.backToLive, from: state) }.buttonStyle(.bordered)
      Spacer()
      Button("Newer") { store.send(.newer, from: state) }.disabled(!history.newer)
    }.disabled(state.busy)
  }
}

private struct QueueSheet: View {
  let state: WorkState
  let chat: Chat
  @Environment(WorkStore.self) private var store
  @Environment(\.dismiss) private var dismiss

  var body: some View {
    NavigationStack {
      List {
        StatusMessage(state: state)
        if chat.queued.isEmpty { Text("No messages waiting").foregroundStyle(.secondary) }
        ForEach(chat.queued, id: \.id) { item in
          VStack(alignment: .leading, spacing: 10) {
            if chat.editing == item.id && !item.preview {
              QueueEditor(state: state, chat: chat, item: item)
            } else {
              Text(verbatim: item.text).foregroundStyle(Color.ink)
              if item.preview { Text("Preview only").font(.caption).foregroundStyle(.secondary) }
              QueueActions {
                if chat.canSend {
                  Button("Edit") {
                    store.send(.beginEdit(id: item.id, revision: chat.queueRevision), from: state)
                  }.accessibilityIdentifier("edit-queued")
                }
                if let run = chat.run, chat.canSend {
                  Button("Steer") {
                    store.send(
                      .steerQueued(id: item.id, run: run, revision: chat.queueRevision), from: state
                    )
                  }.accessibilityIdentifier("steer-queued")
                }
                Button("Remove", role: .destructive) {
                  store.send(.removeQueued(id: item.id, revision: chat.queueRevision), from: state)
                }.tint(.red)
              }
              .disabled(state.busy || state.unresolved || chat.editing != nil)
            }
            if item.attachments {
              Label("Includes attachments", systemImage: "paperclip").font(.caption)
            }
          }
        }
      }
      .workList().navigationTitle("Queued messages").navigationBarTitleDisplayMode(.inline)
      .toolbar {
        if chat.editing == nil {
          Button("Done") { dismiss() }.disabled(state.busy)
        }
      }
    }.interactiveDismissDisabled(state.busy || chat.editing != nil)
  }
}

private struct QueueActions<Actions: View>: View {
  @ViewBuilder let actions: Actions

  var body: some View {
    ViewThatFits(in: .horizontal) {
      HStack { actions }.fixedSize(horizontal: true, vertical: true)
      VStack(alignment: .leading) { actions }
    }
    .buttonStyle(.bordered).controlSize(.large).font(.subheadline)
  }
}

private struct QueueEditor: View {
  let state: WorkState
  let chat: Chat
  let item: WaitingMessage
  @Environment(WorkStore.self) private var store
  @State private var replacement: String
  @FocusState private var focused: Bool

  init(state: WorkState, chat: Chat, item: WaitingMessage) {
    self.state = state
    self.chat = chat
    self.item = item
    _replacement = State(initialValue: item.text)
  }

  var body: some View {
    TextField("Edit message", text: $replacement, axis: .vertical)
      .lineLimit(2...5).fixedSize(horizontal: false, vertical: true)
      .focused($focused).inputSurface(focused: focused)
      .accessibilityIdentifier("edit-message").onAppear { focused = true }
    Group {
      if chat.run == nil {
        Text("Saving will start a new turn with the waiting messages.")
      } else {
        Text("The queue is paused while you edit. Leaving the app cancels the edit.")
      }
    }.font(.footnote).foregroundStyle(.secondary)
    QueueActions {
      Button("Cancel") {
        store.send(.endEdit(id: item.id), from: state)
      }.accessibilityIdentifier("cancel-queued-edit")
      Button(chat.run == nil ? "Save and send" : "Save") {
        store.send(
          .editQueued(id: item.id, revision: chat.queueRevision, text: replacement), from: state)
      }.accessibilityIdentifier("save-queued")
        .disabled(
          !chat.canSend || replacement.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
    }.disabled(state.busy)
  }
}
