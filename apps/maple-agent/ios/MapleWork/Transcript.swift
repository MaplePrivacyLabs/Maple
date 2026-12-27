import SwiftUI

extension ScrollGeometry {
  // The visible rectangle extends behind the bars. containerSize is
  // the unobscured viewport. The offset starts at -contentInsets.top,
  // which also changes as the navigation transition finishes.
  fileprivate var transcriptEnd: CGFloat {
    contentSize.height - containerSize.height - contentInsets.top
  }

  fileprivate var atEnd: Bool { transcriptEnd - contentOffset.y < 42 }
}

struct Transcript: View {
  let earlier: Bool
  let history: Bool
  let busy: Bool
  @Environment(WorkStore.self) private var store
  private enum Position: Equatable {
    case latest, returning, reading
    case inspecting(TurnLayout.Entry.ID)
  }

  @State private var position = Position.latest
  @State private var atEnd = true
  private var following: Bool { position == .latest }
  @Environment(\.accessibilityReduceMotion) private var still

  private var live: TurnPhase {
    guard !history, let chat = store.state?.chat else { return .resting }
    if chat.review != nil { return .waiting }
    if let outgoing = store.outgoing {
      if outgoing.needsPreview(in: store.rows) { return .sending }
    } else if chat.run == nil {
      return .resting
    }
    return store.rows.last?.kind == .assistant ? .writing : .working
  }

  private enum Anchor { case top, end }

  var body: some View {
    let rows = store.rows
    let entries = store.layout.entries
    let phase = live
    return ScrollViewReader { proxy in
      ScrollView {
        // Each long answer arrives as stable, independently laid out pieces.
        // Only the tail changes while the user reads earlier messages.
        LazyVStack(alignment: .leading, spacing: 0) {
          Color.clear.frame(height: 1).id(Anchor.top)
          if !history && earlier {
            Button("Earlier messages") {
              if let state = store.state { store.send(.earlier, from: state) }
            }
            .buttonStyle(.bordered).disabled(busy).frame(maxWidth: .infinity)
            .padding(.top, 18)
          }
          ForEach(entries) { entry in
            // One lazy cell per entry, whether it shows steps or a message.
            VStack(alignment: .leading, spacing: 0) {
              if entry.folded {
                let next = entry.range.upperBound
                let active =
                  phase != .sending
                  && (next == rows.count || (phase == .writing && rows[next].id == rows.last?.id))
                WorkSteps(steps: rows[entry.range], busy: busy, phase: active ? phase : .resting) {
                  expanded in
                  // Keep the tapped heading on screen as the details open.
                  // Closing resumes following unless the reader scrolled away.
                  if expanded && following {
                    position = .inspecting(entry.id)
                  } else if !expanded && position == .inspecting(entry.id) {
                    position = .latest
                  }
                }
                .padding(.top, 9)
              } else {
                let row = rows[entry.range.lowerBound]
                let afterSteps =
                  entry.range.lowerBound > 0 && rows[entry.range.lowerBound - 1].foldableStep
                let writing = phase == .writing && row.id == rows.last?.id
                VStack(alignment: .leading, spacing: 0) {
                  if writing && !afterSteps && row.offset == 0 {
                    TurnProgress(phase: .writing)
                  }
                  TranscriptLine(row: row, busy: busy, writing: writing)
                }
                .padding(.top, spacing(row, afterSteps: afterSteps))
              }
            }
          }
          if phase == .sending, let message = store.outgoing {
            VStack(alignment: .trailing, spacing: 6) {
              if !message.text.isEmpty {
                UserBubble(text: message.text, first: true, more: false)
              }
              ForEach(message.files, id: \.operation) { file in
                Label {
                  Text(verbatim: file.name).lineLimit(1).truncationMode(.middle)
                } icon: {
                  Image(systemName: "paperclip")
                }
                .font(.subheadline).foregroundStyle(Color.quietInk)
              }
            }
            .frame(maxWidth: .infinity, alignment: .trailing)
            .padding(.top, 20)
            .accessibilityIdentifier("outgoing-message")
            TurnProgress(phase: .sending).padding(.top, 6)
          } else if phase != .resting && phase != .writing && entries.last?.folded != true {
            TurnProgress(phase: phase).padding(.top, 6)
          }
          Color.clear.frame(height: 6).id(Anchor.end)
        }
        .padding(.horizontal, 18)
        .frame(maxWidth: WorkLayout.conversationWidth)
        .frame(maxWidth: .infinity)
        .foregroundStyle(Color.ink)
      }
      .scrollDismissesKeyboard(.interactively)
      .defaultScrollAnchor(!history ? .bottom : .top, for: .initialOffset)
      .defaultScrollAnchor(!history ? .bottom : .top, for: .alignment)
      .defaultScrollAnchor(following && !history ? .bottom : nil, for: .sizeChanges)
      .modifier(FollowEnd(proxy: proxy, history: history, following: following))
      .onScrollGeometryChange(for: Bool.self) {
        $0.atEnd
      } action: { _, near in
        atEnd = near
        if near && position == .returning { position = .latest }
      }
      .onScrollPhaseChange { _, phase, context in
        // Scrolling takes over from a disclosure. A growing response,
        // the keyboard or a larger font can also move the last row.
        if phase == .interacting {
          position = .reading
        } else if phase == .idle
          && (position == .returning || position == .reading && context.geometry.atEnd)
        {
          position = .latest
        }
      }
      .onChange(of: store.rowVersion, initial: true) { _, _ in
        if history {
          proxy.scrollTo(Anchor.top, anchor: .top)
        }
      }
      .onChange(of: history) { _, history in
        position = history ? .reading : .latest
        proxy.scrollTo(history ? Anchor.top : Anchor.end, anchor: history ? .top : .bottom)
      }
      .onChange(of: store.outgoing?.ticket) { _, ticket in
        guard ticket != nil && !history else { return }
        if !following {
          position = .latest
          proxy.scrollTo(Anchor.end, anchor: .bottom)
        }
      }
      .overlay(alignment: .bottom) {
        if !following && position != .returning && !atEnd && !history && !rows.isEmpty {
          Button {
            // Let this one scroll finish before incoming deltas start
            // tracking the bottom again. A drag can still interrupt it.
            position = still ? .latest : .returning
            withAnimation(still ? nil : .smooth(duration: 0.22)) {
              proxy.scrollTo(Anchor.end, anchor: .bottom)
            }
          } label: {
            Image(systemName: "arrow.down").font(.body.weight(.semibold))
              .foregroundStyle(Color.heading).frame(width: 42, height: 42)
              .background(.regularMaterial, in: Circle())
              .overlay { Circle().strokeBorder(Color.workBorder) }
              .shadow(color: .black.opacity(0.10), radius: 6, y: 2)
              .frame(width: 46, height: 46)
          }
          .buttonStyle(PressSurface()).accessibilityLabel("Latest message")
          .padding(.bottom, 6)
          .transition(.opacity)
        }
      }
      .animation(still ? nil : .easeOut(duration: 0.16), value: following)
    }
  }

  // Growing text changes the estimated end even between model updates.
  // Keep those adjustments local so they don't rebuild the timeline.
  private struct FollowEnd: ViewModifier {
    let proxy: ScrollViewProxy
    let history: Bool
    let following: Bool
    @State private var end: CGFloat = 0

    func body(content: Content) -> some View {
      content
        // A lazy stack replaces its height estimate after the navigation
        // transition and after measuring rich blocks. Keep following that
        // change, even when no new model event arrives.
        .onScrollGeometryChange(for: CGFloat.self) { geometry in
          // Small turns already align to the bottom. Scrolling to an
          // anchor in that space during keyboard movement double-counts
          // the changing inset and can pull a message under the composer.
          max(0, geometry.contentSize.height - geometry.containerSize.height).rounded()
        } action: { _, value in
          if following && !history { end = value }
        }
        .task(id: history || !following ? nil : end) {
          // Let navigation and cell sizing finish their layout pass before
          // positioning. Observing the offset here would feed back into it.
          await Task.yield()
          guard !Task.isCancelled, following && !history, end > 0 else { return }
          proxy.scrollTo(Anchor.end, anchor: .bottom)
        }
    }
  }

  private func spacing(_ row: TranscriptRow, afterSteps: Bool) -> CGFloat {
    if row.offset != 0 { return row.kind == .assistant ? 3 : 0 }
    if row.kind == .assistant && afterSteps { return 4 }
    return row.kind == .user ? 20 : 12
  }
}

extension TranscriptRow {
  // Adjacent text views already start on separate lines. Retain every
  // byte in the model, including CRLF, for copying the complete reply.
  var displayed: String {
    guard more, text.last?.isNewline == true else { return text }
    return String(text.dropLast())
  }
}

private struct TranscriptLine: View {
  let row: TranscriptRow
  let busy: Bool
  let writing: Bool
  @Environment(WorkStore.self) private var store

  @Environment(WorkVoice.self) private var voice
  // Reassemble only on an explicit action. Keep the original line endings.
  private var completeText: String {
    store.rows.lazy.filter { $0.id == row.id && $0.kind == row.kind }.map(\.text).joined()
  }

  private var first: Bool { row.offset == 0 }
  private var user: Bool { row.kind == .user }

  var body: some View {
    VStack(alignment: user ? .trailing : .leading, spacing: 6) {
      switch row.kind {
      case .user:
        if !row.text.isEmpty {
          UserBubble(text: row.displayed, first: first, more: row.more)
        }
      case .assistant:
        RichReply(row: row)
      case .thinking, .tool:
        ActionLine(row: row, busy: busy)
      case .stopped:
        Label("Stopped by user", systemImage: "stop.circle")
          .font(.subheadline).foregroundStyle(.secondary)
      case .cancelled:
        Label("Request cancelled", systemImage: "xmark.circle")
          .font(.subheadline).foregroundStyle(.secondary)
      case .notice, .error:
        Label {
          VStack(alignment: .leading, spacing: 5) {
            if let title = row.title { Text(verbatim: title).fontWeight(.medium) }
            if !row.text.isEmpty { Text(verbatim: row.displayed).textSelection(.enabled) }
          }
        } icon: {
          Image(systemName: row.kind == .error ? "exclamationmark.triangle" : "info.circle")
            .foregroundStyle(row.kind == .error ? Color.red : Color.secondary)
            .opacity(first ? 1 : 0)
        }
        .font(.subheadline)
      }
      if !writing && !row.more && (row.kind == .assistant || !first && row.kind == .user) {
        HStack(spacing: 0) {
          CopyAction(title: row.kind == .assistant ? "Copy reply" : "Copy message") {
            completeText
          }.accessibilityIdentifier("copy-reply")
          if row.kind == .assistant && voice.availability?.speech == true && !row.shortened {
            Button {
              voice.speak(row.id, text: completeText)
            } label: {
              Image(systemName: "speaker.wave.2").frame(width: 44, height: 44)
            }
            .disabled(voice.dictating).accessibilityLabel("Read aloud")
            .accessibilityIdentifier("read-aloud")
          }
        }
        .buttonStyle(PressSurface()).font(.subheadline)
        .foregroundStyle(Color.quietInk)
        .padding(user ? .trailing : .leading, -12)
      }
      ForEach(row.files, id: \.key) { file in FileChip(file: file, row: row.id).disabled(busy) }
      RowOutput(row: row, busy: busy)
    }
    .frame(maxWidth: .infinity, alignment: user ? .trailing : .leading)
  }
}

struct RowOutput: View {
  let row: TranscriptRow
  let busy: Bool
  @Environment(WorkStore.self) private var store

  var body: some View {
    if row.expandable {
      Button("View full output", systemImage: "doc.text.magnifyingglass") {
        if let view = store.state { store.send(.expandRow(row: row.id), from: view) }
      }.font(.footnote).disabled(busy).accessibilityIdentifier("expand-output")
    } else if row.shortened {
      Text("Shortened by the host").font(.caption).foregroundStyle(.secondary)
    }
  }
}

private struct UserBubble: View {
  let text: String
  let first: Bool
  let more: Bool

  var body: some View {
    let top: CGFloat = first ? 17 : 0
    let bottom: CGFloat = more ? 0 : 17
    let shape = UnevenRoundedRectangle(
      topLeadingRadius: top, bottomLeadingRadius: bottom, bottomTrailingRadius: bottom,
      topTrailingRadius: top, style: .continuous)
    Text(verbatim: text)
      .lineSpacing(2)
      .textSelection(.enabled)
      .frame(maxWidth: first && !more ? nil : .infinity, alignment: .leading)
      .padding(.horizontal, 15)
      .padding(.top, first ? 11 : 0).padding(.bottom, more ? 0 : 11)
      .background(Color.userBubble, in: shape)
      .padding(.leading, 28)
  }
}
