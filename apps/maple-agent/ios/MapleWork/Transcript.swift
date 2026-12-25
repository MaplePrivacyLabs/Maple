import SwiftUI

extension ScrollGeometry {
  // The visible rectangle extends behind the bars. containerSize is
  // the unobscured viewport. The offset starts at -contentInsets.top,
  // which also changes as the navigation transition finishes.
  fileprivate var transcriptEnd: CGFloat {
    contentSize.height - containerSize.height - contentInsets.top
  }
}

struct Transcript: View {
  let earlier: Bool
  let history: Bool
  let busy: Bool
  @Environment(WorkStore.self) private var store
  @State private var following = true
  @Environment(\.accessibilityReduceMotion) private var still

  private var live: TurnPhase {
    guard !history, let chat = store.state?.chat else { return .resting }
    if chat.review != nil { return .waiting }
    if chat.run == nil { return .resting }
    return store.rows.last?.kind == .assistant ? .writing : .working
  }

  private enum Anchor { case top, end }

  var body: some View {
    GeometryReader { viewport in timeline(height: viewport.size.height) }
  }

  private func timeline(height: CGFloat) -> some View {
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
                  next == rows.count || (phase == .writing && rows[next].id == rows.last?.id)
                WorkSteps(steps: rows[entry.range], busy: busy, phase: active ? phase : .resting)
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
          if phase != .resting && phase != .writing && entries.last?.folded != true {
            TurnProgress(phase: phase).padding(.top, 6)
          }
          Color.clear.frame(height: 6).id(Anchor.end)
        }
        // Give short turns actual room above the first row. Applying a
        // bottom alignment anchor to undersized scroll content instead
        // can double that space when SwiftUI dismisses a sheet.
        .frame(minHeight: height, alignment: .bottom)
        .padding(.horizontal, 18)
        .foregroundStyle(Color.ink)
      }
      .scrollDismissesKeyboard(.interactively)
      .defaultScrollAnchor(!history ? .bottom : .top, for: .initialOffset)
      .defaultScrollAnchor(following && !history ? .bottom : nil, for: .sizeChanges)
      .modifier(FollowEnd(proxy: proxy, history: history, following: $following))
      .onScrollPhaseChange { _, phase, context in
        // Only user scrolling turns off follow mode. A growing response,
        // the keyboard or a larger font can also move the last row.
        if phase == .interacting {
          following = false
        } else if phase == .idle {
          following = context.geometry.transcriptEnd - context.geometry.contentOffset.y < 42
        }
      }
      .onChange(of: store.rowVersion, initial: true) { _, _ in
        if history {
          proxy.scrollTo(Anchor.top, anchor: .top)
        } else if following {
          proxy.scrollTo(Anchor.end, anchor: .bottom)
        }
      }
      .onChange(of: history) { _, history in
        following = !history
        proxy.scrollTo(history ? Anchor.top : Anchor.end, anchor: history ? .top : .bottom)
      }
      .overlay(alignment: .bottom) {
        if !following && !history && !rows.isEmpty {
          Button {
            following = true
            proxy.scrollTo(Anchor.end, anchor: .bottom)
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
    @Binding var following: Bool
    @State private var end: CGFloat = 0

    func body(content: Content) -> some View {
      content
        // A lazy stack replaces its height estimate after the navigation
        // transition and after measuring rich blocks. Keep following that
        // change, even when no new model event arrives.
        .onScrollGeometryChange(for: CGFloat.self) { geometry in
          geometry.transcriptEnd.rounded()
        } action: { _, value in
          if following && !history { end = value }
        }
        .task(id: history ? nil : end) {
          // Let navigation and cell sizing finish their layout pass before
          // positioning. Observing the offset here would feed back into it.
          await Task.yield()
          guard !Task.isCancelled, following && !history else { return }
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
          Text(verbatim: row.displayed)
            .lineSpacing(2)
            .textSelection(.enabled)
            .frame(maxWidth: first && !row.more ? nil : .infinity, alignment: .leading)
            .padding(.horizontal, 15)
            .padding(.top, first ? 11 : 0).padding(.bottom, row.more ? 0 : 11)
            .background(Color.userBubble, in: bubble(17))
            .padding(.leading, 28)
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
      if row.expandable {
        Button("View full output", systemImage: "doc.text.magnifyingglass") {
          if let view = store.state { store.send(.expandRow(row: row.id), from: view) }
        }.font(.footnote).disabled(busy).accessibilityIdentifier("expand-output")
      } else if row.shortened {
        Text("Shortened by the host").font(.caption).foregroundStyle(.secondary)
      }
    }
    .frame(maxWidth: .infinity, alignment: user ? .trailing : .leading)
  }

  private func bubble(_ radius: CGFloat) -> UnevenRoundedRectangle {
    let top = first ? radius : 0
    let bottom = row.more ? 0 : radius
    return UnevenRoundedRectangle(
      topLeadingRadius: top, bottomLeadingRadius: bottom, bottomTrailingRadius: bottom,
      topTrailingRadius: top, style: .continuous)
  }
}
