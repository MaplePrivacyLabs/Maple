import SwiftUI

/// Only the presented dialog, partial text, and native reorder gesture are
/// local to this view. The Rust controller validates every catalog action.
struct TaskBrowser: View {
  let state: WorkState
  let peer: Peer
  @Environment(WorkStore.self) private var store
  @State private var search = ""
  @State private var finding = false
  @Environment(\.accessibilityReduceMotion) private var still
  @Environment(\.dynamicTypeSize) private var textSize
  @State private var edit: NameChange?
  @State private var removal: Removal?
  @State private var reopen: TaskSummary?
  @State private var sequence: SequenceEdit?
  private enum Opening: Equatable {
    case new
    case task(String)
  }
  @State private var opening: Opening?
  @FocusState private var typing: Bool

  // The controller emits either a catalog or a conversation. Keep the last
  // visible rows behind the pushed screen, including during an interactive
  // swipe back. Never target an action at that presentation snapshot.
  private struct Catalog: Equatable {
    let projects: [Project]
    let list: TaskList
    let more: Bool
  }
  @State private var backdrop: Catalog?
  private var liveCatalog: Catalog? {
    guard state.stage == .projects else { return nil }
    return Catalog(projects: state.projects, list: state.list, more: state.moreProjects)
  }
  private var projects: [Project] { (liveCatalog ?? backdrop)?.projects ?? [] }
  private var list: TaskList { (liveCatalog ?? backdrop)?.list ?? state.list }

  var body: some View {
    List {
      Group {
        VStack(spacing: 14) {
          HStack(spacing: 9) {
            Image(systemName: "desktopcomputer").font(.body).accessibilityHidden(true)
            let identity =
              textSize >= .xxxLarge
              ? AnyLayout(VStackLayout(alignment: .leading, spacing: 3))
              : AnyLayout(HStackLayout(spacing: 9))
            identity {
              Text(verbatim: peer.name).font(.chrome(17, emphasis: true)).lineLimit(2)
                .frame(maxWidth: .infinity, alignment: .leading)
              Text(verbatim: peer.suffix).font(.caption.monospaced()).lineLimit(1)
                .foregroundStyle(Color.quietInk).layoutPriority(1)
            }
            Circle().fill(Color.finishedDot).frame(width: 8, height: 8).accessibilityLabel(
              "Connected")
          }.foregroundStyle(Color.ink).padding(.top, 8)
          if finding {
            searchField
          } else if list.scope == .projects {
            newTask
          }
          StatusMessage(state: state)
        }.listRowSeparator(.hidden)

        filterBar.listRowSeparator(.hidden)
        if list.scope == .projects {
          if state.stage == .projects && projects.isEmpty && !state.busy {
            ContentUnavailableView {
              Label("No projects", systemImage: "folder")
            } description: {
              Text("Open a project on this computer to get started.")
            } actions: {
              Button("Browse folders") { store.send(.folder(action: .home), from: state) }
                .buttonStyle(.bordered)
            }
            .listRowSeparator(.hidden)
          }
          ForEach(projects, id: \.root) { project in
            Group {
              header(project)
              if !project.collapsed {
                if project.tasks.isEmpty {
                  Text("No tasks yet").font(.subheadline).foregroundStyle(Color.quietInk)
                    .padding(.leading, 27)
                }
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
            }.listRowSeparator(.hidden)
              .listRowInsets(EdgeInsets(top: 0, leading: 20, bottom: 0, trailing: 20))
          }
          if (liveCatalog ?? backdrop)?.more == true {
            Button("More projects") { store.send(.moreProjects, from: state) }
          }
        } else {
          if state.stage == .projects && list.rows.isEmpty && !state.busy {
            ContentUnavailableView("No tasks here", systemImage: "tray").listRowSeparator(.hidden)
          }
          tasks(list.rows)
            .listRowInsets(EdgeInsets(top: 0, leading: 20, bottom: 0, trailing: 20))
            .listRowSeparator(.hidden)
          if list.more { Button("More tasks") { send(.more) } }
        }
      }.listRowBackground(Color.clear)
    }
    .listStyle(.plain).workList()
    .environment(\.defaultMinListRowHeight, 44)
    .toolbar {
      ToolbarItem(placement: .topBarTrailing) {
        Button(
          finding ? "Close search" : "Search tasks and projects",
          systemImage: finding ? "xmark" : "magnifyingglass"
        ) {
          if finding {
            closeSearch()
          } else {
            withAnimation(still ? nil : .easeOut(duration: 0.16)) { finding = true }
          }
        }
        .tint(Color.ink).accessibilityIdentifier("find-tasks").disabled(state.busy)
      }
    }
    .scrollDismissesKeyboard(.interactively)
    // A retained list is a backdrop for the interactive pop. Disabling
    // every button tints the whole page gray and then flashes it back
    // to full contrast when the Mac returns its refreshed catalog.
    .allowsHitTesting(state.stage == .projects && !state.busy)
    .accessibilityHidden(state.stage != .projects)
    .disabled(state.stage == .projects && state.busy && opening == nil)
    .onChange(of: state.ticket) { _, _ in
      if !state.busy || state.stage != .projects { opening = nil }
    }
    // On return the Mac may insert the just-created task above the old
    // first row. Animate that handoff only, not every live status update.
    .animation(still ? nil : .easeOut(duration: 0.22), value: liveCatalog != nil)
    .onChange(of: liveCatalog, initial: true) { _, catalog in
      if let catalog { backdrop = catalog }
    }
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
      if case .search(let text) = scope {
        search = text
        finding = true
      }
    }
  }

  private func closeSearch() {
    typing = false
    withAnimation(still ? nil : .easeOut(duration: 0.14)) { finding = false }
    search = ""
    if case .search = list.scope { show(.projects) }
  }

  private var searchField: some View {
    HStack(spacing: 9) {
      Image(systemName: "magnifyingglass").foregroundStyle(Color.quietInk)
      TextField("Search tasks and projects", text: $search)
        .textInputAutocapitalization(.never).autocorrectionDisabled().focused($typing)
        .submitLabel(.search).onSubmit { find() }.accessibilityIdentifier("search-tasks")
        .onAppear { if search.isEmpty { typing = true } }
      if !search.isEmpty {
        Button("Clear search", systemImage: "xmark.circle.fill") {
          search = ""
          if case .search = list.scope { show(.projects) }
          typing = true
        }.buttonStyle(.borderless).labelStyle(.iconOnly).frame(width: 44, height: 44)
      }
    }.padding(.leading, 14).padding(.trailing, 4).frame(minHeight: 50).workTile()
  }

  @ViewBuilder private var newTask: some View {
    let targets = projects.filter(\.canCreate)
    if let project = targets.first {
      if targets.count == 1 {
        Button {
          start(project)
        } label: {
          startLabel
        }
        .buttonStyle(PressSurface()).accessibilityIdentifier("new-task")
        .accessibilityHint(Text(verbatim: project.name))
      } else {
        Menu {
          Section("Projects") {
            ForEach(targets, id: \.root) { project in
              Button {
                start(project)
              } label: {
                Label {
                  Text(verbatim: project.name)
                } icon: {
                  Image(systemName: "folder")
                }
              }.accessibilityIdentifier("start-in-project")
            }
          }
        } label: {
          startLabel
        }
        .buttonStyle(.borderless).accessibilityIdentifier("new-task")
      }
    }
  }

  private var startLabel: some View {
    HStack(spacing: 11) {
      Image(systemName: "square.and.pencil").font(.title3).foregroundStyle(.workTint)
      Text("New task").font(.chrome(17, emphasis: true)).foregroundStyle(Color.ink)
      Spacer()
      if opening == .new {
        ProgressView().controlSize(.small)
      } else {
        Image(systemName: "plus").foregroundStyle(Color.quietInk).accessibilityHidden(true)
      }
    }.padding(.horizontal, 17).padding(.vertical, 10).frame(minHeight: 58)
      .workTile(radius: 18).contentShape(Rectangle())
  }

  private func start(_ project: Project) {
    if store.send(.startTask(project: project.root), from: state) { opening = .new }
  }

  private var filterBar: some View {
    HStack(spacing: 0) {
      Menu {
        Button("Projects", systemImage: "folder") { show(.projects) }
        Button("Pinned (\(list.pinCount))", systemImage: "pin") { show(.pinned) }
        Button("Active tasks", systemImage: "circle") { show(.active) }
        Button("Settled", systemImage: "checkmark.circle") { show(.settled) }
        Button("Archived (\(list.archived))", systemImage: "archivebox") { show(.archived) }
      } label: {
        HStack(spacing: 6) {
          title.font(.chrome(16, emphasis: true))
          Image(systemName: "chevron.down").font(.caption2.bold())
        }.frame(minHeight: 44)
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
          if projects.count > 1 {
            Button("Reorder projects", systemImage: "folder") {
              sequence = SequenceEdit(projects: projects)
            }
          }
          if list.rows.count > 1 { orderMenu(list.rows) }
        } label: {
          Label(
            list.manual ? "Manual order" : "Last updated", systemImage: "arrow.up.arrow.down"
          )
          .labelStyle(.iconOnly).dynamicTypeSize(...DynamicTypeSize.xxxLarge)
          .frame(minWidth: 44, minHeight: 44)
        }
        .accessibilityIdentifier("task-sort")
      }

      Menu {
        Button("Browse folders", systemImage: "folder") {
          store.send(.folder(action: .home), from: state)
        }
        Button("New project", systemImage: "plus") {
          store.send(.folder(action: .newProject), from: state)
        }
      } label: {
        Image(systemName: "folder.badge.plus").dynamicTypeSize(...DynamicTypeSize.xxxLarge)
          .frame(minWidth: 44, minHeight: 44)
      }.accessibilityLabel("Add project").accessibilityIdentifier("add-project")
    }
    .buttonStyle(.borderless).tint(Color.quietInk)
    .listRowInsets(EdgeInsets(top: 0, leading: 20, bottom: 0, trailing: 9))
  }

  private func find() {
    let text = search.trimmingCharacters(in: .whitespacesAndNewlines)
    show(text.isEmpty ? .projects : .search(text: text))
  }

  private func show(_ scope: Shelf) {
    typing = false
    if case .search = scope {
    } else {
      search = ""
      finding = false
    }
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
    VStack(spacing: 0) {
      if project.root != projects.first?.root { Divider().padding(.vertical, 6) }
      HStack(spacing: 6) {
        Button {
          send(.project(root: project.root, action: .fold(collapsed: !project.collapsed)))
        } label: {
          HStack(spacing: 9) {
            Image(systemName: "folder")
            Text(verbatim: project.name).font(.chrome(16, emphasis: true)).lineLimit(2)
              .multilineTextAlignment(.leading)
            if list.personal && project.editable {
              Image(systemName: "chevron.right").font(.caption2.bold())
                .foregroundStyle(Color.quietInk)
                .rotationEffect(.degrees(project.collapsed ? 0 : 90))
                .animation(still ? nil : .easeOut(duration: 0.15), value: project.collapsed)
            }
            Spacer(minLength: 0)
          }.frame(minHeight: 46).contentShape(Rectangle())
        }.buttonStyle(.plain).foregroundStyle(Color.ink)
          .accessibilityIdentifier("toggle-project")
          .accessibilityValue(project.collapsed ? "Collapsed" : "Expanded")
          .disabled(!list.personal || !project.editable)
        if project.canCreate || (project.editable && list.personal) {
          Menu {
            if project.canCreate {
              Button("New task", systemImage: "square.and.pencil") { start(project) }
              Button("Choose starting model", systemImage: "cpu") {
                store.send(.chooseModel(project: project.root), from: state)
              }.accessibilityIdentifier("choose-starting-model")
            }
            if project.editable && list.personal {
              Divider()
              Button("Rename project", systemImage: "pencil") { edit = .project(project) }
              orderMenu(project.tasks)
              Button("Archive project", systemImage: "archivebox", role: .destructive) {
                removal = .project(project)
              }
            }
          } label: {
            Image(systemName: "ellipsis").foregroundStyle(Color.quietInk)
              .frame(minWidth: 44, minHeight: 44).contentShape(Rectangle())
          }.buttonStyle(.borderless)
            .accessibilityLabel("Project options").accessibilityHint(Text(verbatim: project.name))
            .accessibilityIdentifier("project-actions")
        }
      }
    }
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
        if store.send(.openTask(id: task.id), from: state) { opening = .task(task.id) }
      } label: {
        TaskLine(
          task: task,
          marker: state.activity.first {
            $0.unread && $0.endpoint == peer.endpoint && $0.task == task.id
          }?.kind, showProject: list.scope != .projects, opening: opening == .task(task.id))
      }.buttonStyle(.plain).accessibilityIdentifier("open-task")
        // A newly inserted title fades in beneath the moving row.
        // An opaque cell keeps the two lines from drawing over each other.
        .listRowBackground(Color.sidebar)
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
