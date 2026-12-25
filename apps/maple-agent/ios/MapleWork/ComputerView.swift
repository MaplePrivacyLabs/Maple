import SwiftUI

struct ComputerView: View {
  let state: WorkState
  let peer: Peer
  @Binding var forget: Peer?
  @Environment(WorkStore.self) private var store

  var body: some View {
    Group {
      switch state.stage {
      case .connecting:
        ProgressView("Connecting…")
      case .disconnected:
        ContentUnavailableView {
          Label("Couldn’t connect", systemImage: "desktopcomputer.trianglebadge.exclamationmark")
        } description: {
          Text(verbatim: peer.name + " · " + peer.suffix)
          StatusMessage(state: state)
        } actions: {
          if state.retrying { ProgressView("Reconnecting…") }
          if case .remote(.revoked) = state.issue {
            Button("Forget computer", role: .destructive) { forget = peer }
              .accessibilityIdentifier("forget-revoked")
          } else if peer.pairing != .new {
            Button("Try again") { store.send(.reconnect, from: state) }.buttonStyle(
              .borderedProminent)
          }
          Button("Computers") { store.send(.computers, from: state) }
        }
      default:
        projects
      }
    }
    .navigationTitle("Tasks")
    .toolbar {
      ToolbarItem(placement: .topBarTrailing) { ActivityButton(state: state) }
      if state.stage == .projects {
        ToolbarItem(placement: .topBarTrailing) {
          Menu {
            Button("Browse folders", systemImage: "folder") {
              store.send(.folder(action: .home), from: state)
            }
            Button("New project", systemImage: "plus") {
              store.send(.folder(action: .newProject), from: state)
            }
          } label: {
            Image(systemName: "folder.badge.plus")
          }
          .accessibilityLabel("Add project").accessibilityIdentifier("add-project")
          .disabled(state.busy)
        }
        ToolbarItem(placement: .topBarTrailing) {
          Button("Refresh", systemImage: "arrow.clockwise") { store.send(.refresh, from: state) }
            .disabled(state.busy)
        }
      }
      if peer.pairing != .new {
        ToolbarItem(placement: .topBarTrailing) {
          Menu {
            Button("Forget computer", systemImage: "trash", role: .destructive) { forget = peer }
          } label: {
            Image(systemName: "ellipsis")
          }
          .accessibilityLabel("Computer options")
          .disabled(state.busy)
        }
      }
    }
    .modifier(WorkPanel(state: state, enabled: state.stage == .projects))
  }

  private var projects: some View {
    List {
      Section {
        HStack(spacing: 14) {
          Image(systemName: "desktopcomputer").font(.title2).accessibilityHidden(true)
          VStack(alignment: .leading, spacing: 4) {
            Text(verbatim: peer.name).font(.headline)
            Text(verbatim: peer.suffix).font(.caption.monospaced()).foregroundStyle(.secondary)
          }
          Spacer()
          Label("Connected", systemImage: "checkmark.circle.fill")
            .labelStyle(.iconOnly).foregroundStyle(.green)
        }
        .padding(.vertical, 4)
        StatusMessage(state: state)
      }

      if state.projects.isEmpty && !state.busy {
        ContentUnavailableView(
          "No projects", systemImage: "folder",
          description: Text("Open a project on this computer to get started."))
      }
      ForEach(state.projects, id: \.root) { project in
        Section {
          if project.tasks.isEmpty { Text("No tasks yet").foregroundStyle(.secondary) }
          ForEach(project.tasks, id: \.id) { task in
            Button {
              store.send(.openTask(id: task.id), from: state)
            } label: {
              TaskLine(
                task: task,
                marker: state.activity.first {
                  $0.unread && $0.endpoint == peer.endpoint && $0.task == task.id
                }?.kind)
            }
            .buttonStyle(.plain)
            .accessibilityIdentifier("open-task")
          }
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
        } header: {
          HStack {
            Label {
              Text(verbatim: project.name)
            } icon: {
              Image(systemName: "folder")
            }
            .font(.headline).lineLimit(2)
            Spacer()
            if project.canCreate {
              Button("New task", systemImage: "plus.circle.fill") {
                store.send(.chooseModel(project: project.root), from: state)
              }
              .font(.title2).labelStyle(.iconOnly).frame(minWidth: 44, minHeight: 44)
              .accessibilityIdentifier("new-task")
            }
          }
          .textCase(nil)
        }
      }
      if state.moreProjects {
        Button("More projects") { store.send(.moreProjects, from: state) }
      }
    }
    .disabled(state.busy)
  }
}

private struct TaskLine: View {
  let task: TaskSummary
  let marker: ActivityKind?
  var body: some View {
    HStack(spacing: 10) {
      VStack(alignment: .leading, spacing: 6) {
        if task.title.isEmpty { Text("New task") } else { Text(verbatim: task.title).lineLimit(2) }
        HStack {
          if task.waiting {
            Label("Needs review", systemImage: "hand.raised.fill").foregroundStyle(.workTint)
          } else if task.working {
            Label("Working", systemImage: "waveform").foregroundStyle(.green)
          } else if marker == .completed {
            Label("Finished", systemImage: "checkmark.circle.fill").foregroundStyle(.green)
          } else if marker == .failed {
            Label("Failed", systemImage: "exclamationmark.triangle.fill").foregroundStyle(.red)
          } else if let model = task.model {
            Text(verbatim: model).lineLimit(1).truncationMode(.middle)
          }
          Spacer(minLength: 4)
          Text(Date(timeIntervalSince1970: Double(task.updatedMs) / 1000), style: .relative)
            .lineLimit(1)
        }.font(.caption).foregroundStyle(.secondary)
      }
      Image(systemName: "chevron.right").font(.caption.bold()).foregroundStyle(.tertiary)
    }
    .padding(.vertical, 6).contentShape(Rectangle())
    .accessibilityElement(children: .combine)
  }
}
