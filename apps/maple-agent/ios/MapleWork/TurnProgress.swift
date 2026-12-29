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
    guard files.isEmpty else { return false }
    switch kind {
    case .thinking, .tool:
      // A tool can fail and be retried within one turn. Its status stays
      // visible on expansion. Requests and terminal notices stay separate.
      return status == nil || status == "completed" || status == "running"
        || status == "in_progress" || (kind == .tool && status == "failed")
    default: return false
    }
  }
}

enum TurnPhase {
  case resting, sending, working, writing, waiting

  var label: LocalizedStringKey {
    switch self {
    case .sending: "Sending…"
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
      if (phase == .working || phase == .writing || phase == .sending) && !still && scene == .active
      {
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

// A fallback must never put a command, an input path or raw JSON in
// the transcript. The complete item stays available in Action details.
extension TranscriptRow {
  fileprivate var step: (icon: String, label: Text) {
    let icon: String
    let fallback: Text
    // Some versions send “read: path” as the title.
    let name = title?.prefix(40).prefix { $0 != ":" && !$0.isWhitespace }.lowercased()
    if kind == .thinking {
      (icon, fallback) = ("brain", Text("Thinking"))
    } else {
      (icon, fallback) =
        switch name {
        case "read", "read_file": ("doc.text", Text("Read file"))
        case "write", "edit", "apply_patch", "write_file": ("square.and.pencil", Text("Edit file"))
        case "bash", "shell", "terminal": ("terminal", Text("Run command"))
        case "find", "grep", "ls", "search": ("magnifyingglass", Text("Find files"))
        case "web_search", "web_fetch": ("globe", Text("Web search"))
        case "python": ("chevron.left.forwardslash.chevron.right", Text("Run Python"))
        case "open_url", "open_urls": ("link", Text("Open web link"))
        case "subagent", "agent": ("person.2", Text("Agent"))
        default: ("wrench.and.screwdriver", Text("Tool"))
        }
    }
    if let summary, !summary.isEmpty { return (icon, Text(verbatim: summary)) }
    return (icon, fallback)
  }
}

struct WorkSteps: View {
  let steps: ArraySlice<TranscriptRow>
  let busy: Bool
  let phase: TurnPhase
  let onExpansion: (Bool) -> Void
  @Environment(\.accessibilityReduceMotion) private var still
  @Environment(\.dynamicTypeSize) private var typeSize
  @State private var expanded = false

  var body: some View {
    if let latest = steps.last(where: { $0.summary?.isEmpty == false }) ?? steps.last {
      VStack(alignment: .leading, spacing: 0) {
        Button {
          onExpansion(!expanded)
          withAnimation(still ? nil : .easeOut(duration: 0.17)) { expanded.toggle() }
        } label: {
          VStack(alignment: .leading, spacing: 6) {
            HStack(spacing: 9) {
              TurnMark(phase: phase)
              Text(phase.label).font(.chrome(14, emphasis: true))
            }
            HStack(spacing: 7) {
              Image(systemName: "chevron.right").font(.caption2.weight(.semibold))
                .rotationEffect(.degrees(expanded ? 90 : 0))
                .frame(width: 17)
              Group {
                if steps.count == 1 {
                  Text("1 step")
                } else {
                  Text("\(steps.count) steps")
                }
              }.layoutPriority(1)
              if !expanded {
                let caption = latest.step
                Image(systemName: caption.icon).font(.caption)
                caption.label.lineLimit(typeSize.isAccessibilitySize ? 3 : 1)
                  .contentTransition(still ? .identity : .opacity)
              }
            }
            .font(.subheadline)
          }
          .foregroundStyle(Color.quietInk)
          .frame(maxWidth: .infinity, minHeight: 44, alignment: .leading)
          .padding(.vertical, 5)
        }
        .buttonStyle(PressSurface())
        .accessibilityIdentifier("work-steps")
        .accessibilityValue(expanded ? Text("Expanded") : Text("Collapsed"))
        if expanded {
          VStack(alignment: .leading, spacing: 0) {
            ForEach(steps, id: \.id) { step in
              ActionLine(row: step, busy: busy)
              RowOutput(row: step, busy: busy)
            }
          }
          .padding(.leading, 16)
          .overlay(alignment: .leading) {
            Rectangle().fill(Color.workBorder).frame(width: 1).padding(.leading, 8)
          }
          .padding(.bottom, 7)
          .transition(still ? .identity : .opacity)
        }
      }
      // The stack below moves as the disclosure grows. Mask the reveal
      // to that same animated height so its text never covers the reply.
      .clipped()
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
      HStack(alignment: .firstTextBaseline, spacing: 9) {
        let caption = row.step
        Image(systemName: caption.icon).foregroundStyle(Color.quietInk).frame(width: 17)
        VStack(alignment: .leading, spacing: 3) {
          caption.label.font(.subheadline).multilineTextAlignment(.leading)
          if let status = row.status, status != "completed" {
            ActionStatus(value: status).font(.caption).foregroundStyle(Color.quietInk)
          }
        }
        Spacer(minLength: 4)
        Image(systemName: "chevron.right").font(.caption2.weight(.semibold))
          .foregroundStyle(Color.quietInk)
      }
      .foregroundStyle(Color.ink)
      .padding(.vertical, 7).padding(.horizontal, 6)
      .frame(maxWidth: .infinity, minHeight: 44, alignment: .leading)
    }
    .buttonStyle(PressSurface()).disabled(busy)
    .accessibilityIdentifier(row.kind == .thinking ? "read-thinking" : "inspect-tool")
    .accessibilityHint("Inspect action")
  }
}
