import SwiftUI

enum NameChange: Identifiable {
  case task(TaskSummary)
  case project(Project)
  case computer(Peer)

  var id: String {
    switch self {
    case .task(let t): t.id
    case .project(let p): p.root
    case .computer(let c): c.endpoint
    }
  }

  var initial: String {
    switch self {
    case .task(let task): task.title
    case .project(let project): project.name
    case .computer(let computer): computer.name
    }
  }

  var title: LocalizedStringKey {
    switch self {
    case .task: "Rename task"
    case .project: "Rename project"
    case .computer: "Computer nickname"
    }
  }
}

struct NameForm: View {
  let target: NameChange
  let submit: (String) -> Void
  @State private var name: String
  @Environment(\.dismiss) private var dismiss
  @FocusState private var focused: Bool

  init(target: NameChange, submit: @escaping (String) -> Void) {
    self.target = target
    self.submit = submit
    _name = State(initialValue: target.initial)
  }

  private var valid: Bool {
    let result = name.trimmingCharacters(in: .whitespacesAndNewlines)
    if case .computer = target { return result.count <= 80 }
    return !result.isEmpty && result.utf8.count <= 4096
  }

  var body: some View {
    NavigationStack {
      Form {
        Section {
          TextField("Name", text: $name)
            .focused($focused).submitLabel(.done).onSubmit { save() }.accessibilityIdentifier(
              "new-name")
        } footer: {
          switch target {
          case .task: Text("The new name will appear on every connected device.")
          case .project(let project): Text("The folder stays at \(project.root).")
          case .computer:
            Text(
              "Only this iPhone will use this nickname. Leave it blank to use the computer’s name.")
          }
        }
      }
      .workList()
      .navigationTitle(target.title).navigationBarTitleDisplayMode(.inline)
      .toolbar {
        ToolbarItem(placement: .cancellationAction) { Button("Cancel") { dismiss() } }
        ToolbarItem(placement: .confirmationAction) {
          Button("Save", action: save).disabled(!valid).accessibilityIdentifier("save-name")
        }
      }.onAppear { focused = true }
    }.presentationDetents([.medium, .large])
  }

  private func save() {
    guard valid else { return }
    submit(name)
    dismiss()
  }
}

enum Removal {
  case task(TaskSummary)
  case project(Project)

  var title: LocalizedStringKey {
    switch self {
    case .task: "Delete task?"
    case .project: "Archive project?"
    }
  }
  var label: LocalizedStringKey {
    switch self {
    case .task: "Delete task"
    case .project: "Archive project"
    }
  }
  var confirmed: Organize {
    switch self {
    case .task(let task): .task(id: task.id, action: .delete(confirmed: true))
    case .project(let p): .project(root: p.root, action: .archive(confirmed: true))
    }
  }
}

struct SequenceEdit: Identifiable {
  let id = UUID()
  struct Row: Identifiable {
    let id: String
    let name: String
  }
  let rows: [Row]
  let pinned: Bool?

  init(projects: [Project]) {
    rows = projects.map { Row(id: $0.root, name: $0.name) }
    pinned = nil
  }

  init(tasks: [TaskSummary], pinned: Bool) {
    rows = tasks.map { Row(id: $0.id, name: $0.title) }
    self.pinned = pinned
  }

  var title: LocalizedStringKey {
    switch pinned {
    case true: "Reorder pins"
    case false: "Reorder tasks"
    case nil: "Reorder projects"
    }
  }
}

struct OrderForm: View {
  let order: SequenceEdit
  let save: (Organize) -> Void
  @State private var rows: [SequenceEdit.Row]
  @Environment(\.dismiss) private var dismiss

  init(order: SequenceEdit, save: @escaping (Organize) -> Void) {
    self.order = order
    self.save = save
    _rows = State(initialValue: order.rows)
  }

  var body: some View {
    NavigationStack {
      List {
        Section {
          ForEach(rows) { row in
            Text(verbatim: row.name).lineLimit(2)
          }.onMove { index, offset in rows.move(fromOffsets: index, toOffset: offset) }
        } footer: {
          Text("This order applies only on this iPhone.")
        }
      }.workList().environment(\.editMode, .constant(.active))
        .navigationTitle(order.title)
        .toolbar {
          ToolbarItem(placement: .cancellationAction) { Button("Cancel") { dismiss() } }
          ToolbarItem(placement: .confirmationAction) {
            Button("Save") {
              let ids = rows.map(\.id)
              if let pinned = order.pinned {
                save(.orderTasks(ids: ids, pinned: pinned))
              } else {
                save(.orderProjects(roots: ids))
              }
              dismiss()
            }
          }
        }
    }
  }
}
