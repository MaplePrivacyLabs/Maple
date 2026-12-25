import SwiftUI

/// Block boundaries and link policy come from the shared parser. The native
/// view only styles the currently visible piece. It never renders HTML.
struct RichReply: View {
  let row: TranscriptRow
  @Environment(WorkStore.self) private var store
  @Environment(\.openURL) private var openURL
  @State private var destination: URL?

  var body: some View {
    Group {
      if let blocks = row.blocks {
        VStack(alignment: .leading, spacing: 9) {
          ForEach(blocks.indices, id: \.self) { index in
            let block = blocks[index]
            if case .table = block.style {
              if index == 0 || !blocks[index - 1].isTable || block.isHeader {
                table(blocks[index...])
              }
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
        guard ["https", "http"].contains(url.scheme?.lowercased() ?? ""),
          url.host != nil, url.user == nil, url.password == nil
        else { return .discarded }
        destination = url
        return .handled
      }
    )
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

  @ViewBuilder private func section(_ block: RichBlock) -> some View {
    HStack(alignment: .firstTextBaseline, spacing: 7) {
      if let marker = block.marker {
        Text(verbatim: marker).foregroundStyle(.secondary).monospacedDigit()
      }
      switch block.style {
      case .heading(let level):
        Text(block.spans.styled)
          .font(level == 1 ? .title2 : level == 2 ? .title3 : .headline)
          .fontWeight(.semibold).accessibilityAddTraits(.isHeader)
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
      if block.quote { RoundedRectangle(cornerRadius: 2).fill(.workTint).frame(width: 3) }
    }
  }

  private func code(_ block: RichBlock, language: String, start: UInt64) -> some View {
    let body = block.spans.map(\.text).joined()
    return VStack(alignment: .leading, spacing: 6) {
      if start >= row.offset {
        HStack {
          if language.isEmpty { Text("Code") } else { Text(verbatim: language) }
          Spacer()
          Button("Copy code", systemImage: "doc.on.doc") {
            // A single code fence can span many layout pieces.
            var all = ""
            for piece in store.rows where piece.id == row.id {
              for part in piece.blocks ?? [] where part.style == block.style {
                for span in part.spans { all += span.text }
              }
            }
            UIPasteboard.general.setItems(
              [["public.utf8-plain-text": all]], options: [.localOnly: true])
          }.accessibilityIdentifier("copy-code")
        }.font(.caption.weight(.medium)).foregroundStyle(.secondary)
      }
      Text(verbatim: body.last?.isNewline == true ? String(body.dropLast()) : body)
        .font(.footnote.monospaced()).fixedSize(horizontal: false, vertical: true)
        .frame(maxWidth: .infinity, alignment: .leading)
        .environment(\.layoutDirection, .leftToRight)
    }
    .padding(.horizontal, 12).padding(.vertical, 9)
    .background(Color(uiColor: .secondarySystemBackground), in: RoundedRectangle(cornerRadius: 12))
  }

  private func table(_ slice: ArraySlice<RichBlock>) -> some View {
    let end =
      slice.indices.dropFirst().first { !slice[$0].isTable || slice[$0].isHeader } ?? slice.endIndex
    return ScrollView(.horizontal) {
      Grid(alignment: .topLeading, horizontalSpacing: 0, verticalSpacing: 0) {
        ForEach(slice.startIndex..<end, id: \.self) { index in
          let block = slice[index]
          if case .table(let head, let count) = block.style {
            GridRow {
              ForEach(0..<Int(count), id: \.self) { column in
                Text(block.spans.filter { Int($0.column) == column }.styled)
                  .font(.subheadline).fontWeight(head ? .semibold : .regular)
                  .frame(minWidth: 55, maxWidth: 225, alignment: .leading)
                  .fixedSize(horizontal: false, vertical: true)
                  .padding(9)
              }
            }
            .background(head ? Color.secondary.opacity(0.12) : Color.clear, in: Rectangle())
            Divider().gridCellUnsizedAxes(.horizontal)
          }
        }
      }
      .background(Color(uiColor: .secondarySystemBackground))
      .clipShape(RoundedRectangle(cornerRadius: 12))
    }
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
        text.font = .body.monospaced()
        text.backgroundColor = Color.secondary.opacity(0.12)
      }
      if !intent.isEmpty { text.inlinePresentationIntent = intent }
      if let target = span.link, let url = URL(string: target) { text.link = url }
      result.append(text)
    }
    return result
  }
}
