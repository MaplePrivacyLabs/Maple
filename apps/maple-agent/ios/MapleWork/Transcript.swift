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

  private enum Anchor { case top, end }

  var body: some View {
    ScrollViewReader { proxy in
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
          if store.rows.isEmpty && !busy {
            ContentUnavailableView("Start a conversation", systemImage: "text.bubble")
          }
          ForEach(store.rows, id: \.pieceID) { row in
            TranscriptLine(row: row, busy: busy)
              .padding(.top, row.offset == 0 ? 18 : (row.kind == .assistant ? 3 : 0))
          }
          Color.clear.frame(height: 1).id(Anchor.end)
        }
        .padding(.horizontal, 17).padding(.bottom, 12)
      }
      .scrollDismissesKeyboard(.interactively)
      .defaultScrollAnchor(!history ? .bottom : .top, for: .initialOffset)
      .defaultScrollAnchor(following && !history ? .bottom : nil, for: .sizeChanges)
      .defaultScrollAnchor(.bottom, for: .alignment)
      // A lazy stack replaces its height estimate after the navigation
      // transition and after measuring rich blocks. Keep following that
      // change, even when no new model event arrives.
      .onScrollGeometryChange(for: CGFloat.self) { geometry in
        geometry.transcriptEnd
      } action: { _, _ in
        if following && !history { proxy.scrollTo(Anchor.end, anchor: .bottom) }
      }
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
      .overlay(alignment: .bottomTrailing) {
        if !following && !history && !store.rows.isEmpty {
          Button("Latest message", systemImage: "arrow.down") {
            following = true
            proxy.scrollTo(Anchor.end, anchor: .bottom)
          }.labelStyle(.iconOnly).buttonStyle(.bordered).buttonBorderShape(.circle)
            .padding()
        }
      }
    }
  }
}

private struct PieceID: Hashable {
  let item: String
  let offset: UInt64
}

extension TranscriptRow {
  fileprivate var pieceID: PieceID { PieceID(item: id, offset: offset) }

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
            .textSelection(.enabled)
            .frame(maxWidth: first && !row.more ? nil : .infinity, alignment: .leading)
            .padding(.horizontal, 15)
            .padding(.top, first ? 11 : 0).padding(.bottom, row.more ? 0 : 11)
            .background(.maple.opacity(0.19), in: bubble(19))
            .padding(.leading, 28)
        }
      case .assistant:
        if first {
          HStack(spacing: 6) {
            Image("MapleMark").resizable().frame(width: 16, height: 16).accessibilityHidden(true)
            Text("Maple").font(.caption.weight(.semibold))
          }.foregroundStyle(.secondary)
        }
        RichReply(row: row)
      case .thinking:
        Button {
          if let view = store.state { store.send(.toolDetail(row: row.id), from: view) }
        } label: {
          HStack {
            Label("Thinking", systemImage: "brain")
            if let summary = row.summary { Text(verbatim: summary).lineLimit(2) }
            Image(systemName: "chevron.right").font(.caption)
          }.frame(minHeight: 40)
        }.font(.subheadline).foregroundStyle(.secondary).disabled(busy)
          .accessibilityIdentifier("read-thinking")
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
      case .tool:
        if first { tool }
      }
      if !row.more && (row.kind == .assistant || !first && row.kind == .user) {
        HStack(spacing: 18) {
          Button(row.kind == .assistant ? "Copy reply" : "Copy message", systemImage: "doc.on.doc")
          {
            UIPasteboard.general.setItems(
              [["public.utf8-plain-text": completeText]], options: [.localOnly: true])
          }
          .font(.footnote)
          .accessibilityIdentifier("copy-reply")
          if row.kind == .assistant && voice.availability?.speech == true && !row.shortened {
            Button("Read aloud", systemImage: "speaker.wave.2") {
              voice.speak(row.id, text: completeText)
            }.font(.footnote).disabled(voice.dictating).accessibilityIdentifier("read-aloud")
          }
        }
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

  private var tool: some View {
    Button {
      if let view = store.state { store.send(.toolDetail(row: row.id), from: view) }
    } label: {
      VStack(alignment: .leading, spacing: 5) {
        HStack {
          Image(systemName: "wrench.and.screwdriver")
          if let title = row.title { Text(verbatim: title) } else { Text("Tool") }
          Spacer()
          if let status = row.status {
            ActionStatus(value: status).font(.caption).foregroundStyle(.secondary)
          }
          Image(systemName: "chevron.right").font(.caption).foregroundStyle(.secondary)
        }.font(.subheadline.weight(.medium))
        if let summary = row.summary {
          Text(verbatim: summary).font(.subheadline).lineLimit(2)
        } else if !row.text.isEmpty {
          Text(verbatim: row.displayed).font(.footnote.monospaced()).lineLimit(2).foregroundStyle(
            .secondary)
        }
      }
      .frame(maxWidth: .infinity, alignment: .leading).padding(12)
      .background(
        Color(uiColor: .secondarySystemBackground), in: RoundedRectangle(cornerRadius: 14))
    }.buttonStyle(.plain).disabled(busy).accessibilityIdentifier("inspect-tool")
      .accessibilityHint("Inspect action")
  }
}
