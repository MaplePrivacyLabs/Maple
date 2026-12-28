import SwiftUI

/// One editor for the first prompt, replies, and requests that arrive
/// mid-turn. Keep the field and system picker while the same draft gets
/// a new editor after returning from the background.
struct Composer: View {
  let state: WorkState
  let chat: Chat
  let first: Bool
  let height: CGFloat
  let compactAccessories: Bool
  @Binding var fullAccessRevision: UInt64?
  @Environment(WorkVoice.self) private var voice
  @Environment(WorkStore.self) private var store
  @Environment(\.workNames) private var names
  @Environment(\.dynamicTypeSize) private var typeSize
  @Environment(\.verticalSizeClass) private var verticalSize
  @Environment(\.accessibilityReduceMotion) private var still
  @Environment(\.colorSchemeContrast) private var contrast
  @ScaledMetric(relativeTo: .body) private var lineHeight: CGFloat = 21
  @State private var draft: String
  @State private var preparing = false
  @FocusState private var focus: Bool

  init(
    state: WorkState, chat: Chat, first: Bool, height: CGFloat, compactAccessories: Bool,
    fullAccessRevision: Binding<UInt64?>
  ) {
    self.state = state
    self.chat = chat
    self.first = first
    self.height = height
    self.compactAccessories = compactAccessories
    _fullAccessRevision = fullAccessRevision
    _draft = State(initialValue: chat.draft)
  }

  private var hasContent: Bool {
    store.outgoing == nil && (!chat.attachments.isEmpty || draft.contains { !$0.isWhitespace })
  }

  private var canSubmit: Bool {
    chat.canSend && !state.busy && !preparing && !voice.dictating && hasContent
      && chat.attachments.allSatisfy { $0.phase == .ready }
  }

  // Match desktop Return during a run. Steer and Stop are explicit actions.
  private var defaultDelivery: Delivery? {
    guard let run = chat.run else { return .send }
    guard state.phone == nil else { return nil }
    if draft.split(maxSplits: 1, whereSeparator: \.isWhitespace).first == "/btw" { return .send }
    return .queue(run: run)
  }

  private var prompt: LocalizedStringKey {
    if state.phone != nil { return "Message Maple…" }
    if first { return "Ask Maple to work in this folder…" }
    return chat.run == nil ? "Reply to Maple…" : "Send a follow-up…"
  }

  // At accessibility sizes a long access label can leave only a few
  // characters for the draft. Keep the whole control visible in the bar.
  // Opening a menu can lower the keyboard. Its placement must stay stable.
  private var modeInBar: Bool { verticalSize == .compact && typeSize >= .xxLarge }

  private var narrowHeight: Bool { verticalSize == .compact && compactAccessories }

  private var maxLines: Int {
    if typeSize.isAccessibilitySize {
      if verticalSize == .compact || compactAccessories { return 1 }
      return height < 570 ? 2 : 3
    }
    if height < 260 { return 1 }
    return height < 400 ? 3 : 6
  }

  var body: some View {
    // The landscape keyboard can leave less than 100 pt. Reposition the
    // existing field without changing its identity or losing the selection.
    let layout =
      narrowHeight
      ? AnyLayout(HStackLayout(spacing: 0))
      : AnyLayout(VStackLayout(spacing: 0))
    VStack(spacing: 0) {
      if store.outgoing == nil, !compactAccessories,
        let files = state.phone?.documents.filter(\.pending), !files.isEmpty
      {
        PhoneFileTray(state: state, chat: chat, files: files).padding(.top, 9)
      }
      if store.outgoing == nil && !chat.attachments.isEmpty && !compactAccessories {
        AttachmentTray(chat: chat, state: state)
          .padding(.horizontal, 8).padding(.top, 6)
      }
      if voice.dictating {
        DictationControls { text in
          guard let current = store.state, current.conversationPage == state.conversationPage,
            current.chat?.editor == chat.editor
          else { return }
          if let last = draft.last, !last.isWhitespace { draft += " " }
          draft += text
          store.edit(draft, in: chat.editor)
          focus = true
        }.padding(.horizontal, 12)
      }
      layout {
        field
        controls
      }
    }
    .background(Color.inputWell, in: RoundedRectangle(cornerRadius: 20))
    .overlay {
      RoundedRectangle(cornerRadius: 20)
        .strokeBorder(
          focus ? Color.workFocus : Color.workBorder,
          lineWidth: contrast == .increased ? 1.5 : 0.8
        )
        .allowsHitTesting(false)
        .animation(still ? nil : .easeOut(duration: 0.16), value: focus)
    }
    .padding(5)
    .background {
      RoundedRectangle(cornerRadius: 25)
        .fill(Color.tray)
        .shadow(color: .black.opacity(0.08), radius: 15, y: 3)
    }
    .overlay {
      RoundedRectangle(cornerRadius: 25)
        .strokeBorder(Color.workBorder, lineWidth: 0.6)
        .allowsHitTesting(false)
    }
    .transaction { transaction in
      if store.outgoing != nil {
        transaction.animation = nil
        transaction.disablesAnimations = true
      }
    }
    .toolbar {
      if modeInBar && chat.settingsRevision != nil {
        ToolbarItem(placement: .topBarLeading) { accessButton }
      }
      if compactAccessories, let files = state.phone?.documents, !files.isEmpty {
        ToolbarItem(placement: .topBarTrailing) {
          Button {
            focus = false
          } label: {
            HStack(spacing: 3) {
              Image(systemName: "paperclip")
              Text(files.count, format: .number)
            }
          }.tint(Color.ink).accessibilityLabel("Includes attachments")
            .accessibilityValue(Text(files.count, format: .number))
            .accessibilityHint("Dismiss keyboard")
        }
      }
      if store.outgoing == nil && compactAccessories && !chat.attachments.isEmpty {
        ToolbarItem(placement: .topBarTrailing) { attachmentSummary }
      }
      if focus && (first || compactAccessories) {
        ToolbarItem(placement: .topBarTrailing) {
          Button("Dismiss keyboard", systemImage: "keyboard.chevron.compact.down") {
            focus = false
          }
          .tint(Color.ink).accessibilityIdentifier("dismiss-keyboard")
        }
      }
    }
    .onChange(of: chat.editor) { draft = chat.draft }
    .onDisappear { if voice.dictating { voice.stop() } }
  }

  // Don't silently hide an attachment when the keyboard covers its tray.
  private var attachmentSummary: some View {
    let icon: String
    let label: LocalizedStringKey
    if chat.attachments.contains(where: { $0.phase == .failed }) {
      icon = "exclamationmark.triangle"
      label = "Upload failed. Remove and retry."
    } else if chat.attachments.contains(where: { $0.phase == .uploading }) {
      icon = "arrow.up.circle"
      label = "Uploading…"
    } else {
      icon = "paperclip"
      label = "Includes attachments"
    }
    return Button {
      focus = false
    } label: {
      HStack(spacing: 3) {
        Image(systemName: icon)
        Text(chat.attachments.count, format: .number)
      }
    }
    .tint(Color.ink).accessibilityLabel(Text(label))
    .accessibilityValue(Text(chat.attachments.count, format: .number))
    .accessibilityHint("Dismiss keyboard")
    .accessibilityIdentifier("show-attachments")
  }

  private var field: some View {
    let text = Binding(
      // Hide the submitted draft immediately. Only a confirmed change of
      // editor retires it. On refusal this binding reveals the original.
      get: { store.outgoing == nil ? draft : "" },
      set: { value in
        guard store.outgoing == nil else { return }
        draft = value
        store.edit(value, in: chat.editor)
      })
    // A vertical TextField submits even on Shift-Return. TextEditor leaves
    // modified keys, software input and paste to the native text system.
    return TextEditor(text: text)
      .font(.body)
      .foregroundStyle(Color.ink)
      .scrollContentBackground(.hidden)
      .focused($focus)
      .onKeyPress(.return, phases: [.down, .repeat]) { key in
        guard LocalDevice.pad, focus, key.modifiers.subtracting([.capsLock, .numericPad]).isEmpty
        else { return .ignored }
        if key.phase == .down, let defaultDelivery { submit(defaultDelivery) }
        return .handled
      }
      .lineLimit(1...maxLines)
      // Account for TextEditor's native text container insets.
      .frame(maxHeight: lineHeight * CGFloat(maxLines) + 16)
      .padding(.horizontal, -5).padding(.vertical, -8)
      .overlay(alignment: .topLeading) {
        if text.wrappedValue.isEmpty {
          Text(prompt).foregroundStyle(Color.quietInk).lineLimit(1)
            .allowsHitTesting(false).accessibilityHidden(true)
        }
      }
      .padding(.horizontal, 14)
      .padding(.top, narrowHeight ? 6 : 13).padding(.bottom, narrowHeight ? 6 : 9)
      .frame(minHeight: 44)
      // Reserve the full editor height, including its insets. A 44 pt
      // proposal can otherwise leave large text overlapping the menu below.
      .fixedSize(horizontal: false, vertical: true)
      .contentShape(Rectangle())
      .onTapGesture { focus = true }
      .disabled(store.outgoing != nil || state.resuming)
      .accessibilityLabel(Text(prompt))
      .accessibilityIdentifier("composer")
  }

  private var controls: some View {
    // With large text the access label can otherwise squeeze the model
    // down to its chevron. Keep the access mode beside the attachment
    // button unless a running draft needs that space for Steer and Queue.
    let modelAbove = typeSize >= .xxLarge && !modeInBar
    let modeAbove = modelAbove && (!typeSize.isAccessibilitySize || (chat.run != nil && hasContent))
    return VStack(spacing: 0) {
      if modelAbove {
        HStack(spacing: 8) {
          modelButton
          if modeAbove { accessButton }
          Spacer(minLength: 0)
        }.padding(.horizontal, 11)
      }
      HStack(spacing: 0) {
        if state.phone == nil {
          AttachmentPicker(chat: chat, preparing: $preparing)
        } else {
          PhoneFilePicker(chat: chat, preparing: $preparing)
        }
        if !modelAbove { modelButton }
        if !modeAbove && !modeInBar { accessButton }
        if !narrowHeight { Spacer(minLength: 0) }
        if !voice.dictating, voice.availability?.transcription == true {
          dictate
        }
        delivery
      }
    }
    .fixedSize(horizontal: narrowHeight, vertical: false)
    .padding(.horizontal, 4).padding(.bottom, narrowHeight ? 0 : 4)
    .foregroundStyle(Color.quietInk)
    .tint(Color.quietInk)
    // A send moves the whole editor with the keyboard. Don't also leave
    // the button fading in its old screen coordinates.
    .animation(still || store.outgoing != nil ? nil : .easeOut(duration: 0.16), value: hasContent)
  }

  @ViewBuilder private var modelButton: some View {
    if !narrowHeight, let model = chat.nextModel ?? chat.model,
      state.phone != nil || chat.run == nil || !hasContent
    {
      Button {
        store.send(.chooseModel(project: nil), from: state)
      } label: {
        HStack(spacing: 4) {
          if chat.nextModel != nil { Image(systemName: "arrow.forward.circle") }
          Text(verbatim: names[model] ?? model)
            .lineLimit(typeSize >= .xxLarge && !modeInBar ? 2 : 1)
            .multilineTextAlignment(.leading).truncationMode(.middle)
            .minimumScaleFactor(typeSize.isAccessibilitySize ? 0.72 : 0.9)
          if chat.canChooseModel { Image(systemName: "chevron.down").font(.caption2) }
        }
        .font(.chrome(13, emphasis: true))
        .frame(minWidth: 44, minHeight: 44)
        .padding(.trailing, 4)
      }
      .buttonStyle(PressSurface())
      .disabled(state.busy || !chat.canChooseModel)
      .accessibilityValue(Text(verbatim: model))
      .accessibilityIdentifier("next-model")
    } else if !narrowHeight, let phone = state.phone, chat.model == nil, phone.notice == nil {
      ProgressView("Loading models…").controlSize(.small).font(.caption)
        .frame(minHeight: 44)
    }
  }

  private var accessButton: some View {
    ModeMenu(state: state, chat: chat, fullAccessRevision: $fullAccessRevision)
  }

  private var dictate: some View {
    Button {
      focus = false
      voice.record()
    } label: {
      Image(systemName: "mic")
        .font(.system(size: 17, weight: .medium))
        .foregroundStyle(Color.heading)
        .frame(width: 34, height: 34)
        .background(
          hasContent || chat.run != nil || store.outgoing != nil ? Color.clear : Color.userBubble,
          in: Circle()
        )
        .frame(width: 44, height: 44)
    }
    .buttonStyle(PressSurface())
    .accessibilityLabel("Dictate").accessibilityIdentifier("dictate")
    .disabled(preparing || state.busy)
    .accessibilityHint("Record a message for Maple to transcribe into this draft.")
  }

  @ViewBuilder private var delivery: some View {
    if let run = chat.run {
      if hasContent, let defaultDelivery {
        if defaultDelivery == .send {
          action("Ask", .send).accessibilityIdentifier("ask-command")
        } else {
          action("Steer", .steer(run: run)).accessibilityIdentifier("steer")
          Button {
            submit(defaultDelivery)
          } label: {
            Image(systemName: "text.badge.plus").font(.title3).dynamicTypeSize(
              ...DynamicTypeSize.xxxLarge
            )
            .frame(width: 44, height: 44)
          }
          .buttonStyle(PressSurface())
          .accessibilityLabel("Queue").accessibilityIdentifier("queue-message")
          .disabled(!canSubmit)
        }
      }
      StopRun(state: state, run: run)
    } else if store.outgoing != nil {
      ProgressView().controlSize(.small).frame(width: 44, height: 44)
        .accessibilityHidden(true)
    } else if hasContent || voice.availability?.transcription != true {
      Button {
        submit(.send)
      } label: {
        SendGlyph(active: canSubmit)
      }
      .buttonStyle(PressSurface()).disabled(!canSubmit)
      .accessibilityLabel("Send").accessibilityIdentifier("send")
      .transition(
        still
          ? .identity
          : .asymmetric(
            insertion: .scale(scale: 0.88).combined(with: .opacity), removal: .identity))
    }
  }

  private func action(_ title: LocalizedStringKey, _ delivery: Delivery) -> some View {
    Button {
      submit(delivery)
    } label: {
      Text(title).font(.chrome(14, emphasis: true)).lineLimit(1)
        .minimumScaleFactor(0.7)
        .foregroundStyle(.black.opacity(0.86)).padding(.horizontal, 12)
        .frame(minHeight: 34).background(.maple, in: Capsule()).frame(minHeight: 44)
    }
    .buttonStyle(PressSurface()).disabled(!canSubmit)
  }

  private func submit(_ delivery: Delivery) {
    guard canSubmit, store.send(.submit(text: draft, delivery: delivery), from: state) else {
      return
    }
    focus = false
  }
}

struct ModeMenu: View {
  let state: WorkState
  let chat: Chat
  @Binding var fullAccessRevision: UInt64?
  @Environment(WorkStore.self) private var store

  var body: some View {
    if state.phone == nil, let revision = chat.settingsRevision {
      Menu {
        ForEach([Access.readOnly, .auto, .fullAccess], id: \.self) { mode in
          Button {
            if mode == .fullAccess {
              fullAccessRevision = revision
            } else {
              store.send(.setAccess(mode: mode, revision: revision, confirmed: false), from: state)
            }
          } label: {
            Label(mode.label, systemImage: chat.mode == mode ? "checkmark" : mode.icon)
          }
        }
      } label: {
        HStack(spacing: 4) {
          Image(systemName: chat.mode.icon)
          Text(chat.mode.label).lineLimit(1).minimumScaleFactor(0.65)
        }
        .font(.chrome(13, emphasis: true))
        .foregroundStyle(chat.mode == .fullAccess ? Color.workTint : Color.quietInk)
        .padding(.horizontal, 5).frame(minWidth: 44, minHeight: 44)
        .contentShape(Rectangle())
      }
      .layoutPriority(1).disabled(state.busy)
      .accessibilityLabel(Text(chat.mode.label)).accessibilityIdentifier("task-mode")
    }
  }
}

struct StopRun: View {
  let state: WorkState
  let run: String
  @Environment(WorkStore.self) private var store

  var body: some View {
    Button {
      store.send(.stop(run: run), from: state)
    } label: {
      Image(systemName: "stop.fill").font(.system(size: 14, weight: .bold))
        .foregroundStyle(Color.paper)
        .frame(width: 34, height: 34)
        .background(Color.heading, in: Circle())
        .frame(width: 44, height: 44)
    }
    .buttonStyle(PressSurface()).disabled(state.busy)
    .accessibilityLabel("Stop").accessibilityIdentifier("stop-run")
  }
}

struct SendGlyph: View {
  let active: Bool
  var body: some View {
    Image(systemName: "arrow.up").font(.system(size: 18, weight: .bold))
      .foregroundStyle(active ? Color.black.opacity(0.86) : Color.quietInk)
      .frame(width: 34, height: 34)
      .background(active ? Color.maple : Color.userBubble, in: Circle())
      .frame(width: 44, height: 44)
  }
}
