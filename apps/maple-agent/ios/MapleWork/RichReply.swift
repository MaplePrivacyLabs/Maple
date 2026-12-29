import SwiftUI

/// Block boundaries and link policy come from the shared parser. The native
/// view only styles the currently visible piece. It never renders HTML.
struct RichReply: View {
  let row: TranscriptRow
  @Environment(WorkStore.self) private var store
  @Environment(\.openURL) private var openURL
  @State private var destination: URL?
  @State private var unavailable = false

  var body: some View {
    Group {
      if let blocks = row.blocks {
        VStack(alignment: .leading, spacing: 11) {
          ForEach(blocks.indices, id: \.self) { index in
            let block = blocks[index]
            if case .table = block.style {
              if index == 0 || !blocks[index - 1].isTable || block.isHeader {
                table(blocks[index...])
              }
            } else if let file = standaloneFile(block) {
              FileChip(file: file, row: row.id).disabled(store.state?.busy == true)
            } else {
              section(block)
            }
          }
        }
      } else {
        Text(verbatim: row.displayed).lineSpacing(3)
      }
    }
    .textSelection(.enabled)
    .environment(
      \.openURL,
      OpenURLAction { url in
        if url.scheme == "maple-file" {
          guard let state = store.state, let chat = state.chat,
            let file = state.phone?.documents.first(where: {
              url.absoluteString == "maple-file://chat/\($0.id)"
            })
          else {
            unavailable = true
            return .handled
          }
          store.send(.openPhoneFile(chat: chat.id, id: file.id), from: state)
          return .handled
        }
        guard ["https", "http"].contains(url.scheme?.lowercased() ?? ""),
          url.host != nil, url.user == nil, url.password == nil
        else { return .discarded }
        destination = url
        return .handled
      }
    )
    .alert("This file is no longer in this chat.", isPresented: $unavailable) {
      Button("OK", role: .cancel) {}
    }
    .alert(
      "Open web link?",
      isPresented: Binding(
        get: { destination != nil }, set: { if !$0 { destination = nil } }), presenting: destination
    ) { url in
      Button("Open") { openURL(url) }
      Button("Cancel", role: .cancel) {}
    } message: { url in
      Text(verbatim: url.absoluteString)
    }
  }

  // A filename on its own line gets a full-size tap target. Preserve
  // descriptive labels and links inside sentences as selectable text.
  private func standaloneFile(_ block: RichBlock) -> FileReference? {
    guard case .paragraph = block.style, !block.quote, block.spans.count == 1,
      let span = block.spans.first, let link = span.link, link.hasPrefix("maple-file://chat/"),
      let file = store.state?.phone?.documents.first(where: {
        link == "maple-file://chat/\($0.id)" && span.text == $0.name
      })
    else { return nil }
    return FileReference(key: file.id, name: file.name, size: file.size, mime: nil)
  }

  @ViewBuilder private func section(_ block: RichBlock) -> some View {
    HStack(alignment: .firstTextBaseline, spacing: 7) {
      if let marker = block.marker {
        Text(verbatim: marker).foregroundStyle(.secondary).monospacedDigit()
      }
      switch block.style {
      case .heading(let level):
        Text(block.spans.styled)
          .font(.chrome(level == 1 ? 22 : level == 2 ? 20 : 17, emphasis: true))
          .foregroundStyle(Color.heading)
          .accessibilityAddTraits(.isHeader)
      case .paragraph:
        Text(block.spans.styled).lineSpacing(3)
      case .code(let language, let start):
        code(block, language: language, start: start)
      case .rule: Divider()
      case .table: EmptyView()
      }
    }
    .padding(.leading, CGFloat(max(0, Int(block.indent) - 1)) * 12 + (block.quote ? 12 : 0))
    .overlay(alignment: .leading) {
      if block.quote { RoundedRectangle(cornerRadius: 2).fill(Color.runningDot).frame(width: 3) }
    }
  }

  private func code(_ block: RichBlock, language: String, start: UInt64) -> some View {
    let body = block.spans.map(\.text).joined()
    return VStack(alignment: .leading, spacing: 0) {
      if start >= row.offset {
        HStack {
          if language.isEmpty { Text("Code") } else { Text(verbatim: language) }
          Spacer()
          CopyAction(title: "Copy code") {
            // A single code fence can span many layout pieces.
            var all = ""
            for piece in store.rows where piece.id == row.id {
              for part in piece.blocks ?? [] where part.style == block.style {
                for span in part.spans { all += span.text }
              }
            }
            return all
          }.accessibilityIdentifier("copy-code")
        }
        .font(.chrome(13, emphasis: true)).foregroundStyle(Color.quietInk)
        .padding(.leading, 13).padding(.trailing, 3)
        .background(Color.tray)
        Divider()
      }
      Text(verbatim: body.last?.isNewline == true ? String(body.dropLast()) : body)
        .font(.workMono).lineSpacing(2)
        .fixedSize(horizontal: false, vertical: true)
        .padding(12)
        .frame(maxWidth: .infinity, alignment: .leading)
        .environment(\.layoutDirection, .leftToRight)
    }
    .background(Color.codeWell).clipShape(RoundedRectangle(cornerRadius: 13))
    .overlay { RoundedRectangle(cornerRadius: 13).strokeBorder(Color.workBorder) }
  }

  private func table(_ slice: ArraySlice<RichBlock>) -> some View {
    let end =
      slice.indices.dropFirst().first { !slice[$0].isTable || slice[$0].isHeader } ?? slice.endIndex
    return ReplyTable(rows: slice[..<end])
  }
}

private struct ReplyTable: View {
  let rows: ArraySlice<RichBlock>
  @ScaledMetric(relativeTo: .subheadline) private var em: CGFloat = 15
  @State private var more: HorizontalEdge.Set = []

  var body: some View {
    let widths = columnWidths
    // Preserve short labels. Let descriptions take the remaining width.
    let minimums = widths.map { $0 < 8 * em ? $0 : max(5.5 * em, $0 * 0.57) }
    let minimum = minimums.reduce(0, +)
    let extra = max(1, widths.reduce(0, +) - minimum)
    return ScrollView(.horizontal) {
      VStack(alignment: .leading, spacing: 0) {
        ForEach(rows.indices, id: \.self) { index in
          let row = rows[index]
          HStack(alignment: .top, spacing: 0) {
            ForEach(widths.indices, id: \.self) { column in
              let width = widths[column]
              Text(row.spans.filter { Int($0.column) == column }.styled)
                .font(row.isHeader ? .chrome(14, emphasis: true) : .subheadline)
                .foregroundStyle(row.isHeader ? Color.heading : Color.ink)
                .lineSpacing(2)
                .fixedSize(horizontal: false, vertical: true)
                .padding(.horizontal, 9).padding(.vertical, 10)
                .containerRelativeFrame(.horizontal, alignment: .leading) { viewport, _ in
                  // Use the same proposal when measuring and drawing every
                  // cell. An unconstrained Grid can overlap wrapped rows.
                  let fraction = min(1, max(0, (viewport - minimum) / extra))
                  let low = minimums[column]
                  return floor(low + fraction * (width - low))
                }
            }
          }
          .background(row.isHeader ? Color.tray : Color.paper)
          .overlay(alignment: .top) { if index != rows.startIndex { Divider() } }
        }
      }
      .clipShape(RoundedRectangle(cornerRadius: 12))
      .overlay { RoundedRectangle(cornerRadius: 12).strokeBorder(Color.workBorder) }
    }
    .scrollBounceBehavior(.basedOnSize, axes: .horizontal)
    .onScrollGeometryChange(for: HorizontalEdge.Set.self) { geometry in
      var edges: HorizontalEdge.Set = []
      if geometry.visibleRect.minX > 1 { edges.insert(.leading) }
      if geometry.visibleRect.maxX + 1 < geometry.contentSize.width { edges.insert(.trailing) }
      return edges
    } action: { _, edges in
      more = edges
    }
    .mask {
      HStack(spacing: 0) {
        if more.contains(.leading) { fade(from: .leading, to: .trailing) }
        Color.black
        if more.contains(.trailing) { fade(from: .trailing, to: .leading) }
      }
    }
  }

  private func fade(from start: UnitPoint, to end: UnitPoint) -> some View {
    LinearGradient(colors: [.clear, .black], startPoint: start, endPoint: end).frame(width: 24)
  }

  private var columnWidths: [CGFloat] {
    guard let first = rows.first, case .table(_, let columns) = first.style else { return [] }
    let font = UIFont.systemFont(ofSize: em)
    var widths = Array(repeating: 5.5 * em, count: Int(columns))
    for row in rows {
      for column in widths.indices {
        let value = row.spans.filter { Int($0.column) == column }.map(\.text).joined()
        let ideal = ceil((value as NSString).size(withAttributes: [.font: font]).width) + 23
        widths[column] = max(widths[column], min(ideal, 16 * em))
      }
    }
    return widths
  }
}

extension RichBlock {
  fileprivate var isTable: Bool {
    if case .table = style { return true }
    return false
  }
  fileprivate var isHeader: Bool {
    if case .table(let head, _) = style { return head }
    return false
  }
}

extension Array where Element == RichSpan {
  fileprivate var styled: AttributedString {
    var result = AttributedString()
    for span in self {
      var text = AttributedString(span.text)
      var intent: InlinePresentationIntent = []
      if span.bold { intent.insert(.stronglyEmphasized) }
      if span.italic { intent.insert(.emphasized) }
      if span.strike { intent.insert(.strikethrough) }
      if span.mono {
        intent.insert(.code)
        text.font = .custom("GeistMono-Regular", size: 15, relativeTo: .body)
        text.backgroundColor = Color.userBubble
      }
      if !intent.isEmpty { text.inlinePresentationIntent = intent }
      if let target = span.link, let url = URL(string: target) { text.link = url }
      result.append(text)
    }
    return result
  }
}

struct CopyAction: View {
  let title: LocalizedStringKey
  let content: () -> String
  @State private var copied = false

  var body: some View {
    Button {
      UIPasteboard.general.setItems(
        [["public.utf8-plain-text": content()]], options: [.localOnly: true])
      copied = true
    } label: {
      Group {
        if copied {
          Image(systemName: "checkmark").fontWeight(.semibold)
            .task {
              try? await Task.sleep(for: .milliseconds(1600))
              copied = false
            }
        } else {
          Image(systemName: "doc.on.doc")
        }
      }
      .font(.subheadline).frame(width: 44, height: 44)
    }
    .buttonStyle(PressSurface())
    .accessibilityLabel(copied ? "Copied" : title)
    .sensoryFeedback(.success, trigger: copied) { _, new in new }
  }
}
