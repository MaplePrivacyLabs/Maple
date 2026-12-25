import SwiftUI

extension ActivityKind {
  fileprivate var title: LocalizedStringKey {
    switch self {
    case .working: "Working"
    case .permission: "Permission requested"
    case .question: "Question for you"
    case .completed: "Turn finished"
    case .failed: "Turn failed"
    }
  }

  fileprivate var symbol: String {
    switch self {
    case .working: "waveform"
    case .permission: "hand.raised.fill"
    case .question: "questionmark.bubble.fill"
    case .completed: "checkmark.circle.fill"
    case .failed: "exclamationmark.triangle.fill"
    }
  }

  fileprivate var color: Color {
    switch self {
    case .working: .displayInk
    case .completed: .finishedDot
    case .failed: .red
    case .permission, .question: .workTint
    }
  }
}

struct ActivityButton: View {
  let state: WorkState
  @State private var presenting = false

  var body: some View {
    let unread = state.activity.filter(\.unread).count
    Button {
      presenting = true
    } label: {
      Image(systemName: unread > 0 ? "bell.badge.fill" : "bell")
        .symbolRenderingMode(.hierarchical)
        .foregroundStyle(unread > 0 ? Color.workTint : .primary)
        .accessibilityLabel("Activity")
        .accessibilityValue("\(unread) unread")
    }
    .tint(unread > 0 ? .workTint : Color.ink)
    .accessibilityIdentifier("show-activity")
    .sheet(isPresented: $presenting) {
      CurrentWork { current in ActivityList(state: current) }
        .presentationDetents(
          state.activity.count > 2 || state.connected.count > 1 ? [.large] : [.medium, .large]
        )
        .presentationDragIndicator(.visible)
        .privateWhenInactive()
    }
  }
}

private struct ActivityList: View {
  let state: WorkState
  @Environment(WorkStore.self) private var store
  @Environment(\.dismiss) private var dismiss

  var body: some View {
    NavigationStack {
      List {
        ForEach(state.computers.filter { $0.pairing == .paired }) { computer in
          let items = state.activity.filter { $0.endpoint == computer.id }
          Section {
            if items.isEmpty {
              if state.connected.contains(computer.id) {
                Label("No active tasks", systemImage: "checkmark.circle")
                  .foregroundStyle(.secondary)
              } else {
                Label("No live connection", systemImage: "bolt.horizontal.circle")
                  .foregroundStyle(.secondary)
              }
            }
            ForEach(items, id: \.id) { item in
              Button {
                if store.send(.openActivity(id: item.id), from: state) { dismiss() }
              } label: {
                HStack(spacing: 12) {
                  Image(systemName: item.kind.symbol).font(.title3).foregroundStyle(item.kind.color)
                    .frame(width: 28).accessibilityHidden(true)
                  VStack(alignment: .leading, spacing: 5) {
                    if item.title.isEmpty {
                      Text("Task \(item.task.suffix(8))")
                    } else {
                      Text(verbatim: item.title).lineLimit(2)
                    }
                    Text(item.kind.title).font(.subheadline).foregroundStyle(Color.quietInk)
                  }
                  Spacer(minLength: 0)
                  if item.unread {
                    Circle().fill(.workTint).frame(width: 8, height: 8).accessibilityLabel("Unread")
                  }
                  Image(systemName: "chevron.right").font(.caption.bold()).foregroundStyle(
                    .tertiary)
                }
                .accessibilityElement(children: .combine)
                .padding(.vertical, 5).contentShape(Rectangle())
              }
              .buttonStyle(.plain).disabled(state.busy)
              .accessibilityIdentifier("activity-task")
              .accessibilityHint(Text(verbatim: computer.name + " · " + computer.suffix))
              .listRowBackground(Color.surface)
            }
          } header: {
            Label {
              HStack {
                if computer.name.isEmpty {
                  Text("Saved computer")
                } else {
                  Text(verbatim: computer.name)
                }
                Text(verbatim: computer.suffix).font(.caption.monospaced()).foregroundStyle(
                  .secondary)
              }
            } icon: {
              Image(systemName: "desktopcomputer")
            }
            .textCase(nil).foregroundStyle(Color.quietInk)
          }
        }
      }
      .workList()
      .navigationTitle("Activity")
      .navigationBarTitleDisplayMode(.inline)
      .toolbar {
        ToolbarItem(placement: .confirmationAction) { Button("Done") { dismiss() } }
      }
    }
  }
}

/// No notification service or persisted content. Keep titles and review
/// contents inside Activity. The brief signal only identifies the computer.
struct ActivityBanner: View {
  let state: WorkState
  @Environment(WorkStore.self) private var store
  @Environment(\.verticalSizeClass) private var verticalSize
  @State private var shown: UInt64 = 0
  @State private var visible: UInt64?
  @Environment(\.accessibilityReduceMotion) private var still

  var body: some View {
    let newest = state.activity.filter(\.unread).max { $0.id < $1.id }
    Group {
      if let item = newest, visible == item.id,
        let peer = state.computers.first(where: { $0.endpoint == item.endpoint })
      {
        HStack(spacing: 6) {
          Button {
            if store.send(.openActivity(id: item.id), from: state) { visible = nil }
          } label: {
            HStack(spacing: 12) {
              Image(systemName: item.kind.symbol).font(.headline).foregroundStyle(item.kind.color)
                .frame(width: 36, height: 36).background(
                  item.kind.color.opacity(0.10), in: Circle()
                )
                .accessibilityHidden(true)
              VStack(alignment: .leading, spacing: 3) {
                Text(item.kind.title).font(.chrome(15, emphasis: true))
                Text(verbatim: peer.name + " · " + peer.suffix)
                  .font(.caption).foregroundStyle(.secondary).lineLimit(1)
              }
              Spacer(minLength: 0)
            }.contentShape(Rectangle())
          }
          .disabled(state.busy)
          .accessibilityIdentifier("open-notification")
          Button("Dismiss", systemImage: "xmark.circle.fill") { visible = nil }
            .labelStyle(.iconOnly).foregroundStyle(.secondary).frame(width: 44, height: 44)
        }
        .buttonStyle(.plain).padding(.leading, 16).padding(.trailing, 4).padding(.vertical, 8)
        .background(.regularMaterial, in: RoundedRectangle(cornerRadius: 20))
        .shadow(color: .black.opacity(0.12), radius: 12, y: 4)
        .padding(.horizontal, 12)
        .padding(
          state.chat == nil ? .bottom : .top,
          state.chat == nil ? 10 : (verticalSize == .compact ? 68 : 54)
        )
        .transition(
          still
            ? .opacity : .move(edge: state.chat == nil ? .bottom : .top).combined(with: .opacity))
      }
    }
    .animation(still ? nil : .easeOut(duration: 0.18), value: visible)
    .task(id: newest?.id) {
      guard let id = newest?.id, id > shown else { return }
      shown = id
      visible = id
      try? await Task.sleep(for: .seconds(5))
      if !Task.isCancelled, visible == id { visible = nil }
    }
  }
}
