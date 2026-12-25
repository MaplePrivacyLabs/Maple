import SwiftUI

/// Only the presented dialog, partial text, and native reorder gesture are
/// local to this view. The Rust controller validates every catalog action.
struct TaskBrowser: View {
  let state: WorkState
  let peer: Peer
  @Environment(WorkStore.self) private var store
  @State private var search = ""
  @State private var edit: NameChange?
  @State private var removal: Removal?
  @State private var reopen: TaskSummary?
  @State private var sequence: SequenceEdit?
  @FocusState private var typing: Bool

  private var list: TaskList { state.list }

  var body: some View {
    List {
      Section {
        HStack(spacing: 12) {
          Image(systemName: "desktopcomputer").foregroundStyle(.secondary)
          Text(verbatim: peer.name).font(.headline)
          Text(verbatim: peer.suffix).font(.caption.monospaced()).foregroundStyle(.secondary)
          Spacer()
          Label("Connected", systemImage: "checkmark.circle.fill").labelStyle(.iconOnly)
            .foregroundStyle(.green)
        }
        HStack {
          Image(systemName: "magnifyingglass").foregroundStyle(.secondary)
          TextField("Search tasks and projects", text: $search)
            .textInputAutocapitalization(.never).autocorrectionDisabled().focused($typing)
            .submitLabel(.search)
            .onSubmit { find() }.accessibilityIdentifier("search-tasks")
          if !search.isEmpty {
            Button("Clear search", systemImage: "xmark.circle.fill") {
              search = ""
              if case .search = list.scope { show(.projects) }
            }.labelStyle(.iconOnly).buttonStyle(.borderless)
          }
        }
        HStack {
          Menu {
            Button("Projects", systemImage: "folder") { show(.projects) }
            Button("Pinned (\(list.pinCount))", systemImage: "pin") { show(.pinned) }
            Button("Active tasks", systemImage: "circle") { show(.active) }
            Button("Settled", systemImage: "checkmark.circle") { show(.settled) }
            Button("Archived (\(list.archived))", systemImage: "archivebox") { show(.archived) }
          } label: {
            Label {
              title
            } icon: {
              Image(systemName: "line.3.horizontal.decrease.circle")
            }
          }
          .accessibilityIdentifier("task-filter")
          Spacer()
          if list.personal {
            Menu {
              Button("Last updated", systemImage: list.manual ? "clock" : "checkmark") {
                send(.manual(enabled: false))
              }
              Button("Manual order", systemImage: list.manual ? "checkmark" : "list.number") {
                send(.manual(enabled: true))
              }
              if state.projects.count > 1 {
                Button("Reorder projects", systemImage: "folder") {
                  sequence = SequenceEdit(projects: state.projects)
                }
              }
              if list.rows.count > 1 { orderMenu(list.rows) }
            } label: {
              Label(
                list.manual ? "Manual order" : "Last updated", systemImage: "arrow.up.arrow.down")
            }
            .accessibilityIdentifier("task-sort")
          }
        }.buttonStyle(.borderless).font(.subheadline)
        StatusMessage(state: state)
      }

      if list.scope == .projects {
        if state.projects.isEmpty && !state.busy {
          ContentUnavailableView(
            "No projects", systemImage: "folder",
            description: Text("Open a project on this computer to get started."))
        }
        ForEach(state.projects, id: \.root) { project in
          Section {
            if !project.collapsed {
              if project.tasks.isEmpty { Text("No tasks yet").foregroundStyle(.secondary) }
              tasks(project.tasks)
              if project.moreActive {
                Button("More active tasks") {
                  store.send(.moreTasks(root: project.root, active: true), from: state)
                }
              }
              if project.moreSettled {
                Button("More completed tasks") {
                  store.send(.moreTasks(root: project.root, active: false), from: state)
                }
              }
            }
          } header: {
            header(project)
          }
        }
        if state.moreProjects { Button("More projects") { store.send(.moreProjects, from: state) } }
      } else {
        Section {
          if list.rows.isEmpty && !state.busy {
            ContentUnavailableView("No tasks here", systemImage: "tray")
          }
          tasks(list.rows)
          if list.more { Button("More tasks") { send(.more) } }
        } header: {
          if case .search(let text) = list.scope { Text(verbatim: text).textCase(nil) }
        }
      }
    }
    .scrollDismissesKeyboard(.interactively)
    .disabled(state.busy)
    .sheet(item: $edit) { target in
      NameForm(target: target) { title in
        switch target {
        case .task(let task): send(.task(id: task.id, action: .rename(title: title)))
        case .project(let project): send(.project(root: project.root, action: .rename(name: title)))
        case .computer: break
        }
      }.privateWhenInactive()
    }
    .sheet(item: $sequence) { order in
      OrderForm(order: order) { action in send(action) }.privateWhenInactive()
    }
    .alert(
      removal?.title ?? "Confirm",
      isPresented: Binding(get: { removal != nil }, set: { if !$0 { removal = nil } }),
      presenting: removal
    ) { action in
      Button("Cancel", role: .cancel) {}
      Button(action.label, role: .destructive) { send(action.confirmed) }
    } message: { action in
      switch action {
      case .project(let project):
        Text(
          "Archive all tasks in \(project.name) on \(peer.name)? Its folder and files will stay on the computer."
        )
      case .task(let task):
        Text(
          "Permanently delete “\(task.title)” on \(peer.name)? This removes its conversation for every connected device."
        )
      }
    }
    .alert(
      "Reopen project?",
      isPresented: Binding(get: { reopen != nil }, set: { if !$0 { reopen = nil } }),
      presenting: reopen
    ) { task in
      Button("Cancel", role: .cancel) {}
      Button("Reopen") {
        if let root = task.reopen { send(.task(id: task.id, action: .reopenProject(root: root))) }
      }
    } message: { task in
      Text(
        "This adds \(task.reopen ?? task.project) back to Projects and makes it the default folder for new tasks on \(peer.name). Its trust setting stays the same."
      )
    }
    .onChange(of: list.scope, initial: true) { _, scope in
      if case .search(let text) = scope { search = text }
    }
  }

  private func find() {
    let text = search.trimmingCharacters(in: .whitespacesAndNewlines)
    show(text.isEmpty ? .projects : .search(text: text))
  }

  private func show(_ scope: Shelf) {
    typing = false
    if case .search = scope {} else { search = "" }
    send(.show(shelf: scope))
  }

  private func send(_ action: Organize) {
    store.send(.organize(action: action), from: state)
  }

  private var title: Text {
    switch list.scope {
    case .projects: Text("Projects")
    case .active: Text("Active tasks")
    case .settled: Text("Settled")
    case .archived: Text("Archived")
    case .pinned: Text("Pinned")
    case .search: Text("Results")
    }
  }

  private func header(_ project: Project) -> some View {
    HStack(spacing: 8) {
      Button {
        send(.project(root: project.root, action: .fold(collapsed: !project.collapsed)))
      } label: {
        HStack(spacing: 8) {
          Image(systemName: project.collapsed ? "chevron.right" : "chevron.down").font(.caption)
          Text(verbatim: project.name).font(.headline).lineLimit(2).multilineTextAlignment(.leading)
        }.frame(minHeight: 44)
      }.accessibilityIdentifier("toggle-project")
        .disabled(!list.personal || !project.editable)
      Spacer()
      if project.editable && list.personal {
        Menu {
          Button("Rename project", systemImage: "pencil") { edit = .project(project) }
          orderMenu(project.tasks)
          Button("Archive project", systemImage: "archivebox", role: .destructive) {
            removal = .project(project)
          }
        } label: {
          Image(systemName: "ellipsis.circle").font(.title3).frame(minWidth: 38, minHeight: 44)
        }.accessibilityLabel("Project options").accessibilityIdentifier("project-actions")
      }
      if project.canCreate {
        Button("New task", systemImage: "plus.circle.fill") {
          store.send(.chooseModel(project: project.root), from: state)
        }.font(.title2).labelStyle(.iconOnly).frame(minWidth: 44, minHeight: 44)
          .accessibilityIdentifier("new-task")
      }
    }.textCase(nil)
  }

  @ViewBuilder private func orderMenu(_ tasks: [TaskSummary]) -> some View {
    let pins = tasks.filter(\.pinned)
    let rest = tasks.filter { !$0.pinned }
    if pins.count > 1 {
      Button("Reorder pins", systemImage: "pin") {
        sequence = SequenceEdit(tasks: pins, pinned: true)
      }
    }
    if rest.count > 1 {
      Button("Reorder tasks", systemImage: "list.number") {
        sequence = SequenceEdit(tasks: rest, pinned: false)
      }
    }
  }

  @ViewBuilder private func tasks(_ rows: [TaskSummary]) -> some View {
    ForEach(rows, id: \.id) { task in
      Button {
        store.send(.openTask(id: task.id), from: state)
      } label: {
        TaskLine(
          task: task,
          marker: state.activity.first {
            $0.unread && $0.endpoint == peer.endpoint && $0.task == task.id
          }?.kind, showProject: list.scope != .projects)
      }.buttonStyle(.plain).accessibilityIdentifier("open-task")
        .contextMenu { actions(task) }
        .swipeActions(edge: .trailing, allowsFullSwipe: false) {
          if list.personal && !state.unresolved {
            if task.archived { restore(task) } else { archive(task) }
            Button("Delete", systemImage: "trash", role: .destructive) { removal = .task(task) }
          }
        }
        .swipeActions(edge: .leading, allowsFullSwipe: false) {
          if list.personal && !task.archived { pin(task) }
        }
      if list.personal && !state.unresolved && task.reopen != nil {
        Button("Reopen project", systemImage: "folder.badge.plus") { reopen = task }
          .accessibilityIdentifier("reopen-project")
      }
    }
  }

  @ViewBuilder private func actions(_ task: TaskSummary) -> some View {
    if list.personal {
      if !task.archived { pin(task) }
      if !state.unresolved {
        Button("Rename task", systemImage: "pencil") { edit = .task(task) }
        if task.archived || task.settled {
          restore(task)
        } else {
          Button("Mark settled", systemImage: "checkmark.circle") {
            send(.task(id: task.id, action: .settle))
          }
        }
        if !task.archived { archive(task) }
        Button("Delete task", systemImage: "trash", role: .destructive) { removal = .task(task) }
      }
    }
  }
  private func pin(_ task: TaskSummary) -> some View {
    Button(task.pinned ? "Unpin" : "Pin", systemImage: task.pinned ? "pin.slash" : "pin") {
      send(.task(id: task.id, action: .pin(pinned: !task.pinned)))
    }.tint(.orange)
  }
  private func archive(_ task: TaskSummary) -> some View {
    Button("Archive", systemImage: "archivebox") { send(.task(id: task.id, action: .archive)) }
      .tint(.indigo)
  }
  private func restore(_ task: TaskSummary) -> some View {
    Button(task.archived ? "Restore" : "Mark active", systemImage: "arrow.uturn.backward.circle") {
      send(.task(id: task.id, action: .activate))
    }.tint(.green)
  }
}
