import SwiftUI

/// Layout indices only. Retain every source row for copy, file and report
/// actions. Append a step to the last group without walking earlier turns.
struct TurnLayout {
  struct Entry: Identifiable {
    struct ID: Hashable {
      let item: String
      let offset: UInt64
    }
    let id: ID
    let folded: Bool
    let range: Range<Int>
  }

  private(set) var entries: [Entry] = []

  mutating func update(_ rows: [TranscriptRow], from start: Int) {
    // Include the boundary so an insertion or deletion can join two groups.
    while let last = entries.last, last.range.upperBound > start { entries.removeLast() }
    if let previous = entries.last, previous.folded,
      previous.range.upperBound < rows.count, rows[previous.range.upperBound].foldableStep
    {
      entries.removeLast()
    }
    var i = entries.last?.range.upperBound ?? 0
    while i < rows.count {
      let row = rows[i]
      let folded = row.foldableStep
      var end = i + 1
      if folded {
        while end < rows.count && rows[end].foldableStep { end += 1 }
      }
      entries.append(
        Entry(id: Entry.ID(item: row.id, offset: row.offset), folded: folded, range: i..<end))
      i = end
    }
  }
}

extension TranscriptRow {
  var foldableStep: Bool {
    guard files.isEmpty, !shortened, !expandable else { return false }
    switch kind {
    case .thinking, .tool:
      // Failed actions, outstanding requests and unknown statuses always
      // get their own visible row.
      return status == nil || status == "completed"
    default: return false
    }
  }
}

enum TurnPhase {
  case resting, working, writing, waiting

  var label: LocalizedStringKey {
    switch self {
    case .waiting: "Waiting for you"
    case .working: "Maple is working"
    case .writing: "Maple is writing"
    case .resting: "Worked"
    }
  }
}

/// Follow the desktop 5 × 5 mark (app/src/ui/chat/turn.rs). Pulse only
/// the 13 cells along the stroke. The surrounding text never reflows.
private struct TurnMark: View {
  let phase: TurnPhase
  @Environment(\.accessibilityReduceMotion) private var still
  @Environment(\.scenePhase) private var scene
  @ScaledMetric(relativeTo: .subheadline) private var side = 17.0

  var body: some View {
    Group {
      if (phase == .working || phase == .writing) && !still && scene == .active {
        TimelineView(.animation(minimumInterval: 1.0 / 30)) { tick in
          let elapsed = tick.date.timeIntervalSinceReferenceDate.truncatingRemainder(
            dividingBy: 2.6)
          mark(head: elapsed / 2.6 / 0.77 * 15 - 1.5)
        }
      } else {
        mark(head: -2)
      }
    }
    .frame(width: side, height: side)
    .accessibilityHidden(true)
  }

  // The slot along the stroke, -1 for a solid cell and nil for the notch.
  private static let shape: [Int?] = [
    4, nil, nil, nil, 8,
    3, 5, nil, 7, 9,
    2, -1, 6, -1, 10,
    1, -1, -1, -1, 11,
    0, -1, -1, -1, 12,
  ]

  private func mark(head: Double) -> some View {
    let tone: Color = phase == .waiting ? .workTint : .runningDot
    return Canvas { ctx, size in
      let unit = size.width / 19
      var blocks = Path()
      for (index, slot) in Self.shape.enumerated() {
        guard let slot else { continue }
        let x = max(0, 1 - abs(Double(slot) - head) / 1.5)
        let level = slot < 0 ? 0 : x * x * (3 - 2 * x)
        let inset = 0.9 * unit * level
        let cell = CGRect(
          x: CGFloat(index % 5) * 4 * unit, y: CGFloat(index / 5) * 4 * unit,
          width: 3 * unit, height: 3 * unit)
        blocks.addRoundedRect(
          in: cell.insetBy(dx: inset, dy: inset),
          cornerSize: CGSize(width: unit / 2, height: unit / 2))
      }
      ctx.fill(blocks, with: .color(tone))
    }
  }
}

struct TurnProgress: View {
  let phase: TurnPhase
  var body: some View {
    HStack(spacing: 9) {
      TurnMark(phase: phase)
      Text(phase.label).font(.chrome(14, emphasis: true)).foregroundStyle(Color.quietInk)
    }
    .frame(minHeight: 44)
    .accessibilityElement(children: .combine)
  }
}

struct WorkSteps: View {
  let steps: ArraySlice<TranscriptRow>
  let busy: Bool
  let phase: TurnPhase
  @Environment(WorkStore.self) private var store
  @Environment(\.accessibilityReduceMotion) private var still
  @State private var expanded = false

  var body: some View {
    if let first = steps.first {
      VStack(alignment: .leading, spacing: 0) {
        Button {
          if steps.count == 1 {
            if let state = store.state { store.send(.toolDetail(row: first.id), from: state) }
          } else {
            withAnimation(still ? nil : .easeOut(duration: 0.17)) { expanded.toggle() }
          }
        } label: {
          HStack(spacing: 8) {
            TurnMark(phase: phase)
            Group {
              if phase != .resting {
                Text(phase.label)
              } else if steps.count == 1 {
                Text("1 step")
              } else {
                Text("\(steps.count) steps")
              }
            }
            .font(.chrome(14, emphasis: true)).layoutPriority(1)
            if phase == .resting, !expanded,
              let summary = first.summary ?? (first.kind == .tool ? first.title : nil),
              !summary.isEmpty
            {
              Text(verbatim: summary).font(.subheadline).lineLimit(1)
            }
            Image(systemName: "chevron.right").font(.caption2.weight(.semibold))
              .rotationEffect(.degrees(expanded && steps.count > 1 ? 90 : 0))
          }
          .foregroundStyle(Color.quietInk)
          .frame(maxWidth: .infinity, minHeight: 44, alignment: .leading)
        }
        .buttonStyle(PressSurface()).disabled(busy && steps.count == 1)
        .accessibilityIdentifier(
          steps.count > 1
            ? "work-steps" : (first.kind == .thinking ? "read-thinking" : "inspect-tool"))
        if expanded && steps.count > 1 {
          ForEach(steps, id: \.id) { step in
            ActionLine(row: step, busy: busy)
          }
          .padding(.leading, 16)
          .overlay(alignment: .leading) {
            Rectangle().fill(Color.workBorder).frame(width: 1).padding(.leading, 8)
          }
          .padding(.bottom, 7)
        }
      }
    }
  }
}

struct ActionLine: View {
  let row: TranscriptRow
  let busy: Bool
  @Environment(WorkStore.self) private var store

  var body: some View {
    Button {
      if let state = store.state { store.send(.toolDetail(row: row.id), from: state) }
    } label: {
      VStack(alignment: .leading, spacing: 5) {
        HStack {
          Image(systemName: row.kind == .thinking ? "brain" : "wrench.and.screwdriver")
            .foregroundStyle(Color.quietInk)
          if row.kind == .thinking {
            Text("Thinking")
          } else if let title = row.title {
            Text(verbatim: title)
          } else {
            Text("Tool")
          }
          Spacer(minLength: 4)
          if let status = row.status {
            ActionStatus(value: status).font(.caption).foregroundStyle(Color.quietInk)
          }
          Image(systemName: "chevron.right").font(.caption2.weight(.semibold))
            .foregroundStyle(Color.quietInk)
        }.font(.chrome(14, emphasis: true))
        if let summary = row.summary {
          Text(verbatim: summary).font(.subheadline).lineLimit(2)
        } else if !row.text.isEmpty {
          Text(verbatim: row.displayed).font(.workMono).lineLimit(2).foregroundStyle(Color.quietInk)
        }
      }
      .foregroundStyle(Color.ink)
      .frame(maxWidth: .infinity, minHeight: 44, alignment: .leading).padding(9)
      .background(Color.sidebar, in: RoundedRectangle(cornerRadius: 13))
      .padding(.vertical, 3)
    }
    .buttonStyle(PressSurface()).disabled(busy)
    .accessibilityIdentifier(row.kind == .thinking ? "read-thinking" : "inspect-tool")
    .accessibilityHint("Inspect action")
  }
}
