import SwiftUI

/// The phone's library lives at the root of the native stack. Switching
/// computers is an explicit choice, never a side effect of swiping back.
struct PhoneChats: View {
  let state: WorkState
  @Binding var settings: Bool
  @Environment(WorkStore.self) private var store
  @Environment(\.dynamicTypeSize) private var typeSize
  @State private var removal: TaskSummary?

  private var live: Bool { state.stage == .projects }

  var body: some View {
    List {
      Section {
        VStack(alignment: .leading, spacing: 12) {
          Text("Chats").font(.display()).foregroundStyle(Color.displayInk)
            .accessibilityAddTraits(.isHeader)
          let layout =
            typeSize >= .xxLarge
            ? AnyLayout(VStackLayout(alignment: .leading, spacing: 4))
            : AnyLayout(HStackLayout(spacing: 8))
          layout {
            Label("This iPhone", systemImage: "iphone")
              .font(.chrome(16, emphasis: true)).foregroundStyle(Color.ink)
              .frame(maxWidth: .infinity, alignment: .leading)
            RemoteComputersButton(state: state)
              .font(.chrome(14, emphasis: true)).buttonStyle(PressSurface())
              .foregroundStyle(Color.ink)
          }
          if live {
            StatusMessage(state: state)
            if let notice = state.phone?.notice {
              PhoneNoticeBar(state: state, notice: notice)
            }
          }
        }
        .listRowInsets(EdgeInsets(top: 12, leading: 2, bottom: 0, trailing: 2))
      }.listRowBackground(Color.clear)
      Section {
        if state.list.rows.isEmpty {
          Button {
            store.send(.newPhoneChat, from: state)
          } label: {
            Label("New chat", systemImage: "square.and.pencil")
          }
          .buttonStyle(PrimaryAction()).accessibilityIdentifier("new-phone-chat")
          .listRowBackground(Color.clear)
          .listRowInsets(EdgeInsets())
        }
        ForEach(state.list.rows, id: \.id) { item in
          Button {
            store.send(.openTask(id: item.id), from: state)
          } label: {
            TaskLine(task: item, marker: nil, untitled: "New chat")
          }
          .buttonStyle(PressSurface())
          .accessibilityIdentifier("open-phone-chat")
          .swipeActions(edge: .trailing, allowsFullSwipe: false) { delete(item) }
          .contextMenu { delete(item) }
        }
      } footer: {
        PhonePrivacy()
      }
      .listRowBackground(Color.surface)
    }
    .workList().listSectionSpacing(18)
    .navigationTitle("Chats").navigationBarTitleDisplayMode(.inline)
    .toolbar {
      ToolbarItem(placement: .topBarLeading) {
        PhoneSettingsButton(state: state, settings: $settings)
      }
      ToolbarItem(placement: .principal) { Wordmark(width: 80) }
      if !state.list.rows.isEmpty {
        ToolbarItem(placement: .topBarTrailing) { NewChatButton(state: state) }
      }
    }
    .allowsHitTesting(live && !state.busy)
    .accessibilityHidden(!live)
    .alert(
      "Delete chat?",
      isPresented: Binding(get: { removal != nil }, set: { if !$0 { removal = nil } }),
      presenting: removal
    ) { item in
      Button("Cancel", role: .cancel) {}
      Button("Delete", role: .destructive) {
        store.send(.deletePhoneChat(id: item.id, confirmed: true), from: state)
      }.accessibilityIdentifier("confirm-delete-phone-chat")
    } message: { item in
      Text("Permanently delete “\(item.title)” from this iPhone?")
    }
  }

  @ViewBuilder private func delete(_ item: TaskSummary) -> some View {
    if !item.working && !item.waiting {
      Button("Delete", systemImage: "trash", role: .destructive) { removal = item }
        .accessibilityIdentifier("delete-phone-chat")
    }
  }
}

struct PhonePrivacy: View {
  var body: some View {
    VStack(spacing: 4) {
      Label("Chat history stays on this iPhone.", systemImage: "lock")
      Text("Models and web search run through Maple.")
    }
    .font(.footnote).foregroundStyle(Color.quietInk)
    .frame(maxWidth: .infinity).multilineTextAlignment(.center)
    .accessibilityElement(children: .combine)
  }
}

struct RemoteComputersButton: View {
  let state: WorkState
  @Environment(WorkStore.self) private var store

  var body: some View {
    Button {
      store.send(.computers, from: state)
    } label: {
      Label("Remote computers", systemImage: "desktopcomputer")
        .frame(minHeight: 44).contentShape(Rectangle())
    }
    .disabled(state.busy).accessibilityIdentifier("remote-computers")
  }
}

struct NewChatButton: View {
  let state: WorkState
  @Environment(WorkStore.self) private var store

  var body: some View {
    Button("New chat", systemImage: "square.and.pencil") {
      store.send(.newPhoneChat, from: state)
    }
    .tint(Color.ink).disabled(state.busy).accessibilityIdentifier("new-phone-chat")
  }
}

struct PhoneSettingsButton: View {
  let state: WorkState
  @Binding var settings: Bool

  var body: some View {
    Button("Settings", systemImage: "gearshape") { settings = true }
      .tint(Color.ink).disabled(state.account?.services == nil)
      .accessibilityIdentifier("settings")
  }
}

/// Only deliberate taps restart a turn. A storage retry never resends a prompt.
struct PhoneNoticeBar: View {
  let state: WorkState
  let notice: PhoneNotice
  @Environment(WorkStore.self) private var store
  @Environment(\.dynamicTypeSize) private var typeSize

  private var message: LocalizedStringKey {
    switch notice {
    case .interrupted: "Reply interrupted"
    case .failed: "Maple couldn’t finish the reply."
    case .unsaved: "This chat couldn’t be saved."
    case .offline: "Couldn’t load models."
    case .limit: "This message is too long. Shorten it and try again."
    }
  }

  var body: some View {
    let layout =
      typeSize.isAccessibilitySize
      ? AnyLayout(VStackLayout(alignment: .leading, spacing: 6))
      : AnyLayout(HStackLayout(spacing: 8))
    layout {
      Label(
        message,
        systemImage: notice == .interrupted ? "pause.circle" : "exclamationmark.circle"
      )
      .font(.subheadline).foregroundStyle(Color.ink)
      .frame(maxWidth: .infinity, alignment: .leading)
      .fixedSize(horizontal: false, vertical: true)
      .accessibilityIdentifier("phone-notice")
      Group {
        switch notice {
        case .interrupted, .failed:
          Button("Continue") { store.send(.continuePhone, from: state) }
            .disabled(state.chat?.canSend != true)
            .accessibilityIdentifier("continue-phone")
        case .unsaved:
          Button("Try again") { store.send(.retryPhoneSave, from: state) }
            .accessibilityIdentifier("retry-phone-save")
        case .offline:
          Button("Try again") { store.send(.refresh, from: state) }
            .accessibilityIdentifier("retry-phone-models")
        case .limit: EmptyView()
        }
      }
      .buttonStyle(.bordered).buttonBorderShape(.capsule)
      .font(.chrome(15, emphasis: true)).frame(minHeight: 44)
      .disabled(state.busy)
    }
    .padding(.horizontal, 6)
  }
}
