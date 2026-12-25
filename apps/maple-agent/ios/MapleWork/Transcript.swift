import SwiftUI

struct Transcript: View {
  let chat: Chat
  let state: WorkState
  @Environment(WorkStore.self) private var store
  @State private var following = true

  private enum Anchor { case top, end }

  var body: some View {
    ScrollViewReader { proxy in
      ScrollView {
        // The host pages the timeline. Measure one page exactly. Estimating
        // a long reply's height can open a task on a blank viewport.
        VStack(alignment: .leading, spacing: 18) {
          Color.clear.frame(height: 1).id(Anchor.top)
          if chat.history == nil && chat.earlier {
            Button("Earlier messages") { store.send(.earlier, from: state) }
              .buttonStyle(.bordered).disabled(state.busy).frame(maxWidth: .infinity)
          }
          if store.rows.isEmpty && !state.busy {
            ContentUnavailableView("Start a conversation", systemImage: "text.bubble")
          }
          ForEach(store.rows, id: \.id) { row in
            TranscriptLine(row: row)
          }
          Color.clear.frame(height: 1).id(Anchor.end)
        }
        .padding(.horizontal, 17).padding(.bottom, 12)
      }
      .scrollDismissesKeyboard(.interactively)
      .defaultScrollAnchor(chat.history == nil ? .bottom : .top, for: .initialOffset)
      .defaultScrollAnchor(following && chat.history == nil ? .bottom : nil, for: .sizeChanges)
      .defaultScrollAnchor(.bottom, for: .alignment)
      .onScrollPhaseChange { _, phase, context in
        // Only user scrolling turns off follow mode. A growing response,
        // the keyboard or a larger font can also move the last row.
        if phase == .interacting {
          following = false
        } else if phase == .idle {
          following = context.geometry.contentSize.height - context.geometry.visibleRect.maxY < 42
        }
      }
      .onChange(of: store.rowVersion) { _, _ in
        if chat.history != nil {
          proxy.scrollTo(Anchor.top, anchor: .top)
        } else if following {
          proxy.scrollTo(Anchor.end, anchor: .bottom)
        }
      }
      .onChange(of: chat.history != nil) { _, history in
        following = !history
        proxy.scrollTo(history ? Anchor.top : Anchor.end, anchor: history ? .top : .bottom)
      }
      .overlay(alignment: .bottomTrailing) {
        if !following && chat.history == nil && !store.rows.isEmpty {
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

private struct TranscriptLine: View {
  let row: TranscriptRow
  @Environment(WorkStore.self) private var store

  var body: some View {
    VStack(alignment: row.kind == .user ? .trailing : .leading, spacing: 6) {
      switch row.kind {
      case .user:
        if !row.text.isEmpty {
          Text(verbatim: row.text)
            .textSelection(.enabled)
            .padding(.horizontal, 15).padding(.vertical, 11)
            .background(
              .maple.opacity(0.19), in: RoundedRectangle(cornerRadius: 19, style: .continuous)
            )
            .padding(.leading, 28)
        }
      case .assistant:
        HStack(spacing: 6) {
          Image("MapleMark").resizable().frame(width: 16, height: 16).accessibilityHidden(true)
          Text("Maple").font(.caption.weight(.semibold))
        }.foregroundStyle(.secondary)
        Text(verbatim: row.text).textSelection(.enabled).lineSpacing(3)
      case .thinking:
        Label("Thinking", systemImage: "brain").font(.subheadline).foregroundStyle(.secondary)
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
            if !row.text.isEmpty { Text(verbatim: row.text).textSelection(.enabled) }
          }
        } icon: {
          Image(systemName: row.kind == .error ? "exclamationmark.triangle" : "info.circle")
            .foregroundStyle(row.kind == .error ? Color.red : Color.secondary)
        }
        .font(.subheadline)
      case .tool:
        VStack(alignment: .leading, spacing: 6) {
          HStack {
            Image(systemName: "wrench.and.screwdriver")
            if let title = row.title { Text(verbatim: title) } else { Text("Tool") }
            Spacer()
            if let status = row.status { Text(verbatim: status).font(.caption) }
          }.font(.subheadline.weight(.medium))
          if !row.text.isEmpty {
            Text(verbatim: row.text).font(.footnote.monospaced()).textSelection(.enabled)
          }
          Button("Inspect action", systemImage: "list.bullet.rectangle") {
            if let view = store.state { store.send(.toolDetail(row: row.id), from: view) }
          }.font(.footnote).foregroundStyle(.workTint)
            .accessibilityIdentifier("inspect-tool")
        }
        .foregroundStyle(.secondary).padding(12)
        .background(
          Color(uiColor: .secondarySystemBackground), in: RoundedRectangle(cornerRadius: 14))
      }
      ForEach(row.files, id: \.key) { file in FileChip(file: file, row: row.id) }
      if row.shortened { Text("Shortened by the host").font(.caption).foregroundStyle(.secondary) }
    }
    .frame(maxWidth: .infinity, alignment: row.kind == .user ? .trailing : .leading)
  }
}
