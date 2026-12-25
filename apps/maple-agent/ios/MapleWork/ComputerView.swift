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
        TaskBrowser(state: state, peer: peer)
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
            if state.stage == .projects {
              Button("Tools and integrations", systemImage: "switch.2") {
                store.send(.features(action: .read), from: state)
              }
              Button("Computer updates", systemImage: "arrow.down.circle") {
                store.send(.maintenance(action: .status), from: state)
              }
              Divider()
            }
            Button("Forget computer", systemImage: "trash", role: .destructive) { forget = peer }
          } label: {
            Image(systemName: "ellipsis")
          }
          .accessibilityLabel("Computer options").accessibilityIdentifier("computer-options")
          .disabled(state.busy)
        }
      }
    }
    .modifier(WorkPanel(state: state, enabled: state.stage == .projects))
  }

}

struct TaskLine: View {
  let task: TaskSummary
  let marker: ActivityKind?
  var showProject = false
  var body: some View {
    HStack(spacing: 10) {
      VStack(alignment: .leading, spacing: 6) {
        if showProject {
          Text(verbatim: task.project).font(.caption).foregroundStyle(.secondary).lineLimit(1)
        }
        HStack(spacing: 6) {
          if task.pinned {
            Image(systemName: "pin.fill").foregroundStyle(.workTint).accessibilityLabel("Pinned")
          }
          if task.title.isEmpty {
            Text("New task")
          } else {
            Text(verbatim: task.title).lineLimit(2)
          }
          if task.draft {
            Image(systemName: "pencil").foregroundStyle(.secondary).accessibilityLabel("Draft")
          }
        }
        HStack {
          if task.archived {
            Label("Archived", systemImage: "archivebox")
          } else if task.waiting {
            Label("Needs review", systemImage: "hand.raised.fill").foregroundStyle(.workTint)
          } else if task.working {
            Label("Working", systemImage: "waveform").foregroundStyle(.green)
          } else if marker == .completed {
            Label("Finished", systemImage: "checkmark.circle.fill").foregroundStyle(.green)
          } else if marker == .failed {
            Label("Failed", systemImage: "exclamationmark.triangle.fill").foregroundStyle(.red)
          } else if task.settled {
            Label("Settled", systemImage: "checkmark.circle")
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
