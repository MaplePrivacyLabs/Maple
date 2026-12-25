import SwiftUI

struct ConversationView: View {
  let state: WorkState
  let chat: Chat
  @Environment(WorkStore.self) private var store
  @State private var reviewID: String?
  @State private var voice = WorkVoice()
  @State private var queue = false
  @State private var fullAccessRevision: UInt64?

  var body: some View {
    // Drop the old lazy stack's estimated offsets when compaction replaces
    // the transcript. Leave the draft, toolbar and sheets alone.
    Transcript(earlier: chat.earlier, history: chat.history != nil, busy: state.busy)
      .id(chat.rowsEpoch)
      .safeAreaInset(edge: .bottom, spacing: 0) {
        VStack(spacing: 9) {
          StatusMessage(state: state)
          VoiceBar()
          if let history = chat.history {
            historyControls(history)
          } else {
            controls
          }
        }
        .padding(.horizontal, 14).padding(.vertical, 8).frame(maxWidth: .infinity)
        .background(.bar)
      }
      .navigationTitle(chat.title.isEmpty ? Text("New task") : Text(verbatim: chat.title))
      .navigationBarTitleDisplayMode(.inline)
      .toolbar {
        ToolbarItem(placement: .principal) {
          VStack(spacing: 1) {
            if chat.title.isEmpty {
              Text("New task").font(.headline)
            } else {
              Text(verbatim: chat.title).font(.headline).lineLimit(1)
            }
            HStack(spacing: 4) {
              if let peer = state.selected {
                Text(verbatim: peer.name).lineLimit(1)
                Text("·")
              }
              if chat.review != nil {
                Text("Needs review").foregroundStyle(.workTint)
              } else if chat.run != nil {
                Text("Working").foregroundStyle(.green)
              } else {
                Text("Ready")
              }
            }.font(.caption2).foregroundStyle(.secondary)
          }.accessibilityElement(children: .combine)
        }
        ToolbarItem(placement: .topBarTrailing) { ActivityButton(state: state) }
        ToolbarItem(placement: .topBarTrailing) {
          Button("Task details", systemImage: "info.circle") { store.send(.inspect, from: state) }
            .accessibilityIdentifier("task-details")
            .disabled(state.busy || chat.history != nil)
        }
      }
      .environment(voice)
      .modifier(
        VoiceLifetime(
          voice: voice, client: state.account?.services,
          target: [state.selected?.endpoint ?? "", chat.id], editor: chat.editor)
      )
      .modifier(WorkPanel(state: state, enabled: true))
      .sheet(
        isPresented: Binding(
          get: { reviewID != nil && reviewID == chat.review?.id },
          set: { if !$0 { reviewID = nil } })
      ) {
        CurrentWork { current in
          if let active = current.chat, active.id == chat.id,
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

  @ViewBuilder private var controls: some View {
    if chat.compacting || chat.aside != nil || !(chat.agents?.isEmpty ?? true) {
      ConversationTools(state: state, chat: chat)
    }
    if let review = chat.review {
      Button {
        reviewID = review.id
      } label: {
        Label("Review request", systemImage: "hand.raised")
      }
      .buttonStyle(PrimaryAction()).accessibilityIdentifier("review-request")
    } else if chat.canSend {
      if !chat.attachments.isEmpty { AttachmentTray(chat: chat, state: state) }
      Composer(state: state, chat: chat)
        .id(chat.editor)
    }
    HStack(spacing: 12) {
      if let revision = chat.settingsRevision {
        Menu {
          ForEach([Access.readOnly, .auto, .fullAccess], id: \.self) { mode in
            Button {
              if mode == .fullAccess {
                fullAccessRevision = revision
              } else {
                store.send(
                  .setAccess(mode: mode, revision: revision, confirmed: false), from: state)
              }
            } label: {
              Label(mode.label, systemImage: chat.mode == mode ? "checkmark" : mode.icon)
            }
          }
        } label: {
          Label(chat.mode.label, systemImage: chat.mode.icon).lineLimit(1)
        }
        .accessibilityIdentifier("task-mode")
      }
      if !chat.queued.isEmpty {
        Button {
          queue = true
        } label: {
          Label("\(chat.queued.count)", systemImage: "text.badge.plus")
        }
        .accessibilityLabel("Queued messages").accessibilityIdentifier("queued")
      }
      Spacer(minLength: 0)
      if let run = chat.run {
        Button("Stop", systemImage: "stop.circle.fill", role: .destructive) {
          store.send(.stop(run: run), from: state)
        }.accessibilityIdentifier("stop-run")
      } else if let model = chat.nextModel ?? chat.model {
        Button {
          store.send(.chooseModel(project: nil), from: state)
        } label: {
          HStack(spacing: 3) {
            if chat.nextModel != nil { Image(systemName: "arrow.forward.circle") }
            Text(verbatim: model).lineLimit(1).truncationMode(.middle)
            if chat.canChooseModel { Image(systemName: "chevron.down").font(.caption2) }
          }
        }
        .disabled(!chat.canChooseModel)
        .accessibilityIdentifier("next-model")
      }
    }
    .font(.subheadline.weight(.medium))
    .frame(minHeight: 36)
    .disabled(state.busy)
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

private struct Composer: View {
  let state: WorkState
  let chat: Chat
  @Environment(WorkVoice.self) private var voice
  @State private var draft: String
  @State private var preparing = false
  @FocusState private var focus: Bool
  @Environment(WorkStore.self) private var store

  init(state: WorkState, chat: Chat) {
    self.state = state
    self.chat = chat
    _draft = State(initialValue: chat.draft)
  }

  var body: some View {
    VStack(spacing: 0) {
      if voice.dictating {
        DictationControls { text in
          guard let active = store.state?.chat, active.editor == chat.editor, active.id == chat.id
          else { return }
          if let last = draft.last, !last.isWhitespace { draft += " " }
          draft += text
          store.edit(draft, in: chat.editor)
          focus = true
        }
      }
      content
    }
    .onDisappear { if voice.dictating { voice.stop() } }
  }

  private var content: some View {
    HStack(alignment: .bottom, spacing: 6) {
      AttachmentPicker(chat: chat, preparing: $preparing)
      TextField(
        "Message Maple",
        text: Binding(
          get: { draft },
          set: { value in
            draft = value
            store.edit(value, in: chat.editor)
          }), axis: .vertical
      )
      .focused($focus)
      .lineLimit(1...6)
      .padding(.vertical, 13)
      .accessibilityIdentifier("composer")
      if !voice.dictating, voice.availability?.transcription == true {
        Button("Dictate", systemImage: "mic.fill") {
          focus = false
          voice.record()
        }
        .labelStyle(.iconOnly).frame(width: 40, height: 46)
        .accessibilityIdentifier("dictate").disabled(preparing || state.busy)
        .accessibilityHint("Record a message for Maple to transcribe into this draft.")
      }
      if chat.run != nil
        && draft.trimmingCharacters(in: .whitespacesAndNewlines).split(
          whereSeparator: \.isWhitespace
        ).first == "/btw"
      {
        Button("Ask") { submit(.send) }.frame(minHeight: 44)
          .accessibilityIdentifier("ask-command").disabled(!canSubmit)
      } else if let run = chat.run {
        Button("Steer") { submit(.steer(run: run)) }
          .font(.subheadline.bold()).frame(minHeight: 44)
          .accessibilityIdentifier("steer").disabled(!canSubmit)
        Button("Queue", systemImage: "text.badge.plus") { submit(.queue(run: run)) }
          .accessibilityIdentifier("queue-message").labelStyle(.iconOnly)
          .font(.title3.weight(.semibold)).frame(width: 44, height: 46)
          .disabled(!canSubmit)
      } else {
        Button("Send", systemImage: "arrow.up.circle.fill") { submit(.send) }
          .labelStyle(.iconOnly).font(.system(size: 32))
          .frame(width: 46, height: 46)
          .accessibilityIdentifier("send").disabled(!canSubmit)
      }
    }
    .background(Color(uiColor: .systemBackground), in: RoundedRectangle(cornerRadius: 23))
    .overlay { RoundedRectangle(cornerRadius: 23).strokeBorder(.quaternary) }
  }

  private var canSubmit: Bool {
    !state.busy && !preparing && !voice.dictating
      && chat.attachments.allSatisfy { $0.phase == .ready }
      && (!chat.attachments.isEmpty
        || !draft.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
  }

  private func submit(_ delivery: Delivery) {
    guard canSubmit, store.send(.submit(text: draft, delivery: delivery), from: state) else {
      return
    }
    focus = false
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
              Text(verbatim: item.text)
              if item.preview { Text("Preview only").font(.caption).foregroundStyle(.secondary) }
              HStack {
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
                }
              }.buttonStyle(.bordered)
                .disabled(state.busy || state.unresolved || chat.editing != nil)
            }
            if item.attachments {
              Label("Includes attachments", systemImage: "paperclip").font(.caption)
            }
          }
        }
      }
      .navigationTitle("Queued messages").navigationBarTitleDisplayMode(.inline)
      .toolbar {
        if chat.editing == nil {
          Button("Done") { dismiss() }.disabled(state.busy)
        }
      }
    }.interactiveDismissDisabled(state.busy || chat.editing != nil)
  }
}

private struct QueueEditor: View {
  let state: WorkState
  let chat: Chat
  let item: WaitingMessage
  @Environment(WorkStore.self) private var store
  @State private var replacement: String

  init(state: WorkState, chat: Chat, item: WaitingMessage) {
    self.state = state
    self.chat = chat
    self.item = item
    _replacement = State(initialValue: item.text)
  }

  var body: some View {
    TextField("Edit message", text: $replacement, axis: .vertical)
      .lineLimit(1...5).textFieldStyle(.roundedBorder).accessibilityIdentifier("edit-message")
    Group {
      if chat.run == nil {
        Text("Saving will start a new turn with the waiting messages.")
      } else {
        Text("The queue is paused while you edit. Leaving the app cancels the edit.")
      }
    }.font(.footnote).foregroundStyle(.secondary)
    HStack {
      Button("Cancel") {
        store.send(.endEdit(id: item.id), from: state)
      }.accessibilityIdentifier("cancel-queued-edit")
      Button(chat.run == nil ? "Save and send" : "Save") {
        store.send(
          .editQueued(id: item.id, revision: chat.queueRevision, text: replacement), from: state)
      }.accessibilityIdentifier("save-queued")
        .disabled(
          !chat.canSend || replacement.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
    }.buttonStyle(.bordered).disabled(state.busy)
  }
}
