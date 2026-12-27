import SwiftUI

struct ComputerView: View {
  let state: WorkState
  let peer: Peer
  @Binding var forget: Peer?
  @Environment(WorkStore.self) private var store
  @Environment(\.workSidebarVisible) private var sidebar

  var body: some View {
    Group {
      switch state.stage {
      case .connecting:
        ProgressView("Connecting…")
          .frame(maxWidth: .infinity, maxHeight: .infinity)
          .background(Color.paper.ignoresSafeArea())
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
    .navigationBarTitleDisplayMode(.inline)
    .tint(Color.ink)
    .toolbar {
      if !sidebar {
        ToolbarItem(placement: .principal) { Wordmark(width: 80) }
        ToolbarItem(placement: .topBarTrailing) { ActivityButton(state: state) }
      }
      if peer.pairing != .new {
        ToolbarItem(placement: .topBarTrailing) {
          Menu {
            if state.stage == .projects {
              Button("Refresh", systemImage: "arrow.clockwise") {
                store.send(.refresh, from: state)
              }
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
          .tint(Color.ink)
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
  var opening = false
  var untitled: LocalizedStringKey = "New task"
  @Environment(\.accessibilityReduceMotion) private var still
  @Environment(\.dynamicTypeSize) private var textSize

  var body: some View {
    HStack(spacing: 9) {
      VStack(spacing: 4) {
        if opening {
          ProgressView().controlSize(.small)
        } else {
          status
        }
        if task.pinned {
          Image(systemName: "pin.fill").font(.caption2).accessibilityLabel("Pinned")
        }
      }.frame(width: 18).foregroundStyle(Color.quietInk)
      VStack(alignment: .leading, spacing: 4) {
        if showProject {
          Text(verbatim: task.project).font(.caption).foregroundStyle(Color.quietInk).lineLimit(1)
        }
        HStack(spacing: 5) {
          Group {
            if task.title.isEmpty { Text(untitled) } else { Text(verbatim: task.title) }
          }
          .font(.chrome(16, emphasis: task.waiting || marker != nil))
          .lineLimit(textSize.isAccessibilitySize ? nil : 2)
          .foregroundStyle(task.settled || task.archived ? Color.quietInk : Color.ink)
          .multilineTextAlignment(.leading)
          if task.draft {
            Image(systemName: "pencil").font(.subheadline).foregroundStyle(Color.quietInk)
              .accessibilityLabel("Draft")
          }
        }
        if task.waiting { Text("Needs review").foregroundStyle(.workTint).font(.caption) }
        if textSize.isAccessibilitySize { age }
      }
      Spacer(minLength: 4)
      if !textSize.isAccessibilitySize { age }
    }
    .padding(.vertical, 7).frame(minHeight: 46)
    .contentShape(Rectangle()).accessibilityElement(children: .combine)
  }

  private var age: some View {
    let updated = Date(timeIntervalSince1970: Double(task.updatedMs) / 1000)
    return Text(updated, format: .relative(presentation: .named, unitsStyle: .narrow))
      .font(.caption).foregroundStyle(Color.quietInk).lineLimit(1)
      .accessibilityLabel(Text(updated, style: .relative))
  }

  @ViewBuilder private var status: some View {
    if task.archived {
      Image(systemName: "archivebox").accessibilityLabel("Archived")
    } else if task.waiting {
      Image(systemName: "hand.raised.fill").foregroundStyle(.workTint).accessibilityHidden(true)
    } else if task.working {
      Image(systemName: "circle.fill").font(.system(size: 9)).foregroundStyle(Color.runningDot)
        .symbolEffect(.pulse, options: .repeating, isActive: !still)
        .accessibilityLabel("Working")
    } else if marker == .completed {
      Image(systemName: "checkmark.circle.fill").foregroundStyle(Color.finishedDot)
        .accessibilityLabel("Finished")
    } else if marker == .failed {
      Image(systemName: "exclamationmark.triangle.fill").foregroundStyle(.red).accessibilityLabel(
        "Failed")
    } else if task.settled {
      Image(systemName: "checkmark.circle").accessibilityLabel("Settled")
    }
  }
}
