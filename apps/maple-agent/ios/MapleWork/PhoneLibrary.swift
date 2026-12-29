import SwiftUI

/// Filter titles already available on this phone. A search never opens a
/// journal, reads a transcript or sends a query to the paired computers.
struct PhoneLibrary: View {
  let state: WorkState
  @State private var query = ""
  @Environment(\.workSidebarVisible) private var sidebar

  private var chats: [TaskSummary] {
    guard state.phone != nil else { return [] }
    let value = query.trimmingCharacters(in: .whitespacesAndNewlines)
    return value.isEmpty
      ? state.list.rows
      : state.list.rows.filter { $0.title.localizedStandardContains(value) }
  }

  var body: some View {
    let results = chats
    List {
      ForEach(results, id: \.id) { item in
        PhoneChatRow(state: state, item: item, selected: state.chat?.id == item.id)
          .listRowBackground(Color.clear).listRowSeparator(.hidden)
          .listRowInsets(EdgeInsets(top: 2, leading: 0, bottom: 2, trailing: 12))
      }
    }
    .workList().listStyle(.plain)
    .searchable(
      text: $query, placement: .navigationBarDrawer(displayMode: .always),
      prompt: "Search chat titles"
    )
    .scrollDismissesKeyboard(.immediately)
    .overlay {
      if results.isEmpty && !query.isEmpty { ContentUnavailableView.search(text: query) }
    }
    .navigationTitle("All chats").navigationBarTitleDisplayMode(.inline)
    .toolbar {
      if !sidebar { ToolbarItem(placement: .topBarTrailing) { NewChatButton(state: state) } }
    }
    .allowsHitTesting(state.phone != nil && state.stage == .projects && !state.busy)
  }
}

struct PhoneChatRow: View {
  let state: WorkState
  let item: TaskSummary
  let selected: Bool
  var inLibrary = true
  @Environment(WorkStore.self) private var store
  @State private var removing = false

  var body: some View {
    Button {
      store.send(inLibrary ? .openTask(id: item.id) : .openPhoneChat(id: item.id), from: state)
    } label: {
      WorkspaceRow(
        title: item.title.isEmpty ? Text("New chat") : Text(verbatim: item.title),
        selected: selected, draft: item.draft,
        kind: item.waiting ? .permission : (item.working ? .working : nil))
    }
    .buttonStyle(PressSurface()).accessibilityIdentifier("open-phone-chat")
    .swipeActions(edge: .trailing, allowsFullSwipe: false) {
      // A destructive swipe starts removing the row before the alert can confirm it.
      deleteButton(role: nil).tint(.red)
    }
    .contextMenu { deleteButton(role: .destructive) }
    .alert("Delete chat?", isPresented: $removing) {
      Button("Cancel", role: .cancel) {}
      Button("Delete", role: .destructive) {
        store.send(.deletePhoneChat(id: item.id, confirmed: true), from: state)
      }.accessibilityIdentifier("confirm-delete-phone-chat")
    } message: {
      Text("Permanently delete “\(item.title)” from this device?")
    }
  }

  @ViewBuilder private func deleteButton(role: ButtonRole?) -> some View {
    if !item.working && !item.waiting {
      Button("Delete", systemImage: "trash", role: role) { removing = true }
        .accessibilityIdentifier("delete-phone-chat")
    }
  }
}
