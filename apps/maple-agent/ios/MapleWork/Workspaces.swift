import SwiftUI

/// One list serves both the leading column and the compact Back destination.
struct Workspaces: View {
  let state: WorkState
  @Binding var settings: Bool
  @Environment(WorkStore.self) private var store
  @Environment(\.accessibilityReduceMotion) private var still
  @Environment(\.workSidebarHidden) private var sidebarHidden
  @State private var lastPage: WorkNavigation.Page?
  private var sidebar: Bool { sidebarHidden != nil }
  private var selection: WorkNavigation.Page? { sidebar ? state.conversationPage : lastPage }
  @State private var phoneOpen = true

  private var home: Bool { state.phone != nil && state.stage == .projects }
  private var live: Bool { sidebar || home }
  private var chats: [TaskSummary] {
    state.phone != nil ? state.list.rows : state.workspace.phoneRecents
  }
  // Keep an older chat in reach when returning from a search.
  private var recent: [TaskSummary] {
    let first = chats.prefix(3)
    if case .phoneChat(let id) = selection, !first.contains(where: { $0.id == id }),
      let previous = chats.first(where: { $0.id == id })
    {
      return Array(first.prefix(2)) + [previous]
    }
    return Array(first)
  }
  private var computers: [Peer] { state.computers.filter { $0.pairing == .paired } }

  var body: some View {
    List {
      Group {
        Text("Workspaces").font(.display(sidebar ? 26 : 32)).foregroundStyle(Color.displayInk)
          .accessibilityAddTraits(.isHeader)
          .padding(.top, 10).padding(.bottom, 6)
        if home && state.phone?.allChats == false {
          StatusMessage(state: state)
          if let notice = state.phone?.notice {
            PhoneNoticeBar(state: state, notice: notice)
          }
        }
        phone
        ForEach(computers) { peer in
          ComputerWorkspace(
            state: state, peer: peer, selection: selection,
            first: peer.endpoint
              == computers.first(where: { state.connected.contains($0.endpoint) })?.endpoint,
            duplicate: peer.name.isEmpty
              || computers.contains { $0.id != peer.id && $0.name == peer.name }
          )
        }
        Rectangle().fill(Color.workBorder).frame(height: 0.75).padding(.vertical, 10)
        RemoteComputersButton(state: state, manage: !computers.isEmpty)
          .font(.chrome(15, emphasis: true)).foregroundStyle(Color.quietInk)
          .buttonStyle(PressSurface())
        if !sidebar && computers.isEmpty { PhonePrivacy().padding(.vertical, 16) }
      }
      .listRowInsets(EdgeInsets(top: 0, leading: 18, bottom: 0, trailing: 14))
      .listRowBackground(Color.clear)
      .listRowSeparator(.hidden)
    }
    .environment(\.defaultMinListRowHeight, 0)
    .listStyle(.plain).workList()
    .overlay(alignment: .trailing) {
      if sidebar { HStack { Divider() }.ignoresSafeArea().allowsHitTesting(false) }
    }
    .navigationTitle("Workspaces").navigationBarTitleDisplayMode(.inline)
    .toolbar {
      ToolbarItem(placement: .topBarLeading) {
        PhoneSettingsButton(state: state, settings: $settings)
      }
      ToolbarItem(placement: .principal) { Wordmark(width: 80) }
      if !computers.isEmpty {
        ToolbarItem(placement: .topBarTrailing) { ActivityButton(state: state) }
      }
    }
    .allowsHitTesting(live && !state.busy && !state.resuming)
    .accessibilityHidden(!live)
    .onChange(of: state.conversationPage, initial: true) { _, page in
      if let page {
        lastPage = page
        if case .phoneChat = page { phoneOpen = true }
      }
    }
  }

  @ViewBuilder private var phone: some View {
    HStack(spacing: 0) {
      WorkspaceDisclosure(
        title: Text(LocalDevice.label), icon: LocalDevice.symbol, expanded: phoneOpen
      ) {
        withAnimation(still ? nil : .snappy(duration: 0.23)) { phoneOpen.toggle() }
      }.accessibilityIdentifier("this-phone")
      if !phoneOpen, let pending = chats.first(where: \.waiting) {
        Button {
          store.send(.openPhoneChat(id: pending.id), from: state)
        } label: {
          WorkspaceStatus(kind: .permission)
        }
        .buttonStyle(PressSurface()).accessibilityIdentifier("review-phone")
      }
      WorkspacePlus(label: "New chat") {
        store.send(.openPhoneChat(id: nil), from: state)
      }.accessibilityIdentifier("new-phone-chat")
    }
    if phoneOpen {
      if state.workspace.composeDraft || chats.isEmpty
        || (sidebar && state.phone != nil && state.chat?.title == "")
      {
        Button {
          store.send(.openPhoneChat(id: nil), from: state)
        } label: {
          WorkspaceRow(
            title: Text("New chat"), icon: "square.and.pencil",
            selected: sidebar && state.phone != nil && state.chat?.title == "",
            draft: state.workspace.composeDraft)
        }.buttonStyle(PressSurface()).accessibilityIdentifier("compose-phone")
      }
      ForEach(recent, id: \.id) { item in
        PhoneChatRow(
          state: state, item: item, selected: selection == .phoneChat(item.id), inLibrary: false)
      }
      if chats.count > 3 {
        Button {
          store.send(.allPhoneChats, from: state)
        } label: {
          WorkspaceMore(
            title: "All chats",
            selected: sidebar && state.phone?.allChats == true && state.chat == nil)
        }.buttonStyle(PressSurface()).accessibilityIdentifier("all-phone-chats")
      }
    }
  }
}

private struct ComputerWorkspace: View {
  let state: WorkState
  let peer: Peer
  let selection: WorkNavigation.Page?
  let first: Bool
  let duplicate: Bool
  @Environment(WorkStore.self) private var store
  @Environment(\.accessibilityReduceMotion) private var still
  @Environment(\.dynamicTypeSize) private var size
  @State private var expanded: Bool?
  @State private var folders: [String: Bool] = [:]
  private enum Opening: Equatable {
    case project(String)
    case task(String)
  }
  @State private var opening: Opening?

  private var space: WorkspaceHost? {
    state.workspace.hosts.first { $0.endpoint == peer.endpoint }
  }
  private var online: Bool { state.connected.contains(peer.endpoint) }
  private var open: Bool { expanded ?? first }
  private var activity: [ActivityItem] { state.activity.filter { $0.endpoint == peer.id } }
  private var title: Text {
    let name = peer.name.isEmpty ? Text("Saved computer") : Text(verbatim: peer.name)
    return duplicate ? name + Text(verbatim: " · \(peer.suffix)") : name
  }
  private var hiddenRequest: ActivityItem? {
    activity.first { item in
      guard item.kind == .question || item.kind == .permission else { return false }
      return !open
        || space?.projects.contains { project in
          isOpen(project) && project.tasks.contains { $0.id == item.task }
        } != true
    }
  }

  var body: some View {
    Rectangle().fill(Color.workBorder).frame(height: 0.75).padding(.vertical, 10)
    let header =
      size.isAccessibilitySize
      ? AnyLayout(VStackLayout(alignment: .leading, spacing: 0))
      : AnyLayout(HStackLayout(spacing: 4))
    header {
      WorkspaceDisclosure(title: title, icon: "desktopcomputer", expanded: open) {
        withAnimation(still ? nil : .snappy(duration: 0.23)) { expanded = !open }
      }.accessibilityIdentifier("workspace-computer")
      if let item = hiddenRequest {
        Button {
          store.send(.openActivity(id: item.id), from: state)
        } label: {
          WorkspaceStatus(kind: item.kind)
        }
        .buttonStyle(PressSurface()).accessibilityIdentifier("review-computer")
        .accessibilityHint(Text(verbatim: item.title))
        .padding(.leading, size.isAccessibilitySize ? 32 : 0)
      } else {
        HStack(spacing: 5) {
          Circle().fill(online ? Color.finishedDot : Color.runningDot).frame(width: 7, height: 7)
          Text(online ? "Online" : "Offline").font(.caption.weight(.medium)).foregroundStyle(
            Color.quietInk)
        }.fixedSize().padding(.trailing, 9)
          .padding(.leading, size.isAccessibilitySize ? 32 : 0)
      }
    }
    if open {
      if let space {
        ForEach(space.drafts, id: \.self) { id in
          let label = Text("Resume draft")
          taskButton(
            id, in: space,
            title: space.drafts.count == 1 ? label : label + Text(verbatim: " · \(id.prefix(6))"),
            icon: "square.and.pencil"
          ).accessibilityIdentifier("workspace-draft")
        }
        ForEach(space.projects, id: \.root) { project in
          folder(project, space: space)
        }
      }
      Button {
        store.send(.connect(endpoint: peer.endpoint), from: state)
      } label: {
        WorkspaceMore(
          title: online ? "All tasks" : "Reconnect",
          selected: state.selected?.id == peer.id && state.stage == .projects)
      }
      .buttonStyle(PressSurface())
      .accessibilityIdentifier("workspace-all-tasks")
      .accessibilityHint(Text(verbatim: peer.name))
    }
  }

  private func isOpen(_ project: WorkspaceProject) -> Bool {
    folders[project.root] ?? (space?.projects.first?.root == project.root)
  }

  @ViewBuilder private func folder(_ project: WorkspaceProject, space: WorkspaceHost) -> some View {
    let key = Opening.project(project.root)
    HStack(spacing: 0) {
      WorkspaceDisclosure(
        title: Text(verbatim: project.name), icon: "folder", expanded: isOpen(project)
      ) {
        withAnimation(still ? nil : .snappy(duration: 0.23)) {
          folders[project.root] = !isOpen(project)
        }
      }
      .accessibilityIdentifier("workspace-project")
      .accessibilityHint(Text(verbatim: project.root))
      WorkspacePlus(label: "New task", pending: pending(key)) {
        if store.send(.newWorkspaceTask(workspace: space.id, project: project.root), from: state) {
          opening = key
          folders[project.root] = true
        }
      }
      .accessibilityIdentifier("workspace-new-task")
      .accessibilityHint(Text(verbatim: "\(peer.name) · \(project.name)"))
    }.padding(.leading, 18)
    if isOpen(project) {
      ForEach(project.tasks, id: \.id) { task in
        taskButton(
          task.id, in: space,
          title: task.title.isEmpty ? Text("New task") : Text(verbatim: task.title),
          draft: task.draft
        ).padding(.leading, 18).accessibilityIdentifier("workspace-task")
      }
    }
  }

  private func taskButton(
    _ id: String, in space: WorkspaceHost, title: Text, icon: String = "bubble.left",
    draft: Bool = false
  ) -> some View {
    Button {
      guard state.conversationPage != .task(peer.id, id) else { return }
      if store.send(.openWorkspaceTask(workspace: space.id, task: id), from: state) {
        opening = .task(id)
      }
    } label: {
      WorkspaceRow(
        title: title, icon: icon, selected: selection == .task(peer.id, id), draft: draft,
        kind: activity.first { $0.task == id }?.kind, pending: pending(.task(id)))
    }.buttonStyle(PressSurface())
  }

  private func pending(_ page: Opening) -> Bool {
    opening == page && state.workspace.direct && state.busy && state.chat == nil
      && state.selected?.id == peer.id
  }
}
