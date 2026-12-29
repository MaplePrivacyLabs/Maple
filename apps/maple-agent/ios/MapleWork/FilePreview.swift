import ImageIO
import PDFKit
import QuickLook
import SwiftUI
import UniformTypeIdentifiers

struct FileChip: View {
  let file: FileReference
  let row: String
  @Environment(WorkStore.self) private var store

  private var icon: String {
    if file.mime?.hasPrefix("image/") == true { return "photo" }
    let type = UTType(filenameExtension: (file.name as NSString).pathExtension)
    if type?.conforms(to: .image) == true { return "photo" }
    if type?.conforms(to: .sourceCode) == true { return "chevron.left.forwardslash.chevron.right" }
    return "doc.text"
  }

  var body: some View {
    Button {
      guard let state = store.state else { return }
      if state.phone != nil, let chat = state.chat {
        store.send(.openPhoneFile(chat: chat.id, id: file.key), from: state)
      } else {
        store.send(.openFile(row: row, file: file), from: state)
      }
    } label: {
      HStack(spacing: 10) {
        Image(systemName: icon).font(.title3).foregroundStyle(.workTint).frame(width: 27)
        VStack(alignment: .leading, spacing: 3) {
          Text(verbatim: file.name).lineLimit(1).truncationMode(.middle).font(
            .subheadline.weight(.medium))
          Group {
            if file.mime == "image/unknown" {
              Text("Image unavailable")
            } else if let size = file.size {
              Text(
                verbatim: ByteCountFormatter.string(
                  fromByteCount: Int64(clamping: size), countStyle: .file))
            } else {
              Text("Project file")
            }
          }.font(.caption).foregroundStyle(.secondary)
        }
        Spacer(minLength: 0)
        Image(systemName: store.state?.phone == nil ? "arrow.down.circle" : "chevron.right")
          .foregroundStyle(.secondary)
      }.padding(12)
        .background(.quaternary, in: RoundedRectangle(cornerRadius: 14))
    }.buttonStyle(.plain)
      .disabled(file.mime == "image/unknown")
      .accessibilityIdentifier("open-file")
  }
}

private enum PreviewError: Error { case incomplete }

private final class PreviewFile: Sendable {
  let url: URL
  let size: Int
  let image: CGImage?
  let text: String?

  init(url: URL, size: Int) {
    self.url = url
    self.size = size
    let type = UTType(filenameExtension: url.pathExtension)
    if type?.conforms(to: .image) == true,
      let source = CGImageSourceCreateWithURL(url as CFURL, nil)
    {
      let options =
        [
          kCGImageSourceCreateThumbnailFromImageAlways: true,
          kCGImageSourceCreateThumbnailWithTransform: true,
          kCGImageSourceShouldCacheImmediately: true,
          kCGImageSourceThumbnailMaxPixelSize: 2560,
        ] as CFDictionary
      image = CGImageSourceCreateThumbnailAtIndex(source, 0, options)
    } else {
      image = nil
    }
    if size <= 1024 * 1024 && image == nil && type != .pdf,
      let value = try? String(contentsOf: url, encoding: .utf8), !value.contains("\0")
    {
      text = value
    } else {
      text = nil
    }
  }

  deinit { try? FileManager.default.removeItem(at: url.deletingLastPathComponent()) }

  /// At most one pending part goes across UniFFI. No preview or sharing
  /// target exists until Rust has verified the final range.
  @concurrent static func receive(
    _ stream: FileStream,
    progress: @MainActor @Sendable (Double) -> Void
  ) async throws -> PreviewFile {
    let directory = try WorkFiles.directory()
    var finished = false
    defer { if !finished { try? FileManager.default.removeItem(at: directory) } }
    let part = directory.appending(path: UUID().uuidString)
    try Data().write(to: part, options: [.withoutOverwriting, .completeFileProtection])
    let handle = try FileHandle(forWritingTo: part)
    defer { try? handle.close() }
    var count = 0
    while let next = await stream.nextPart() {
      try Task.checkCancellation()
      try handle.write(contentsOf: next.bytes)
      count += next.bytes.count
      if next.done {
        guard count == next.total else { throw PreviewError.incomplete }
        try handle.close()
        let url = directory.appending(component: next.name)
        try FileManager.default.moveItem(at: part, to: url)
        let file = PreviewFile(url: url, size: count)
        finished = true
        return file
      }
      await progress(Double(count) / Double(max(1, next.total)))
    }
    throw PreviewError.incomplete
  }
}

struct FilePreview: View {
  let stream: FileStream
  let local: Bool
  @State private var file: PreviewFile?
  @State private var progress = 0.0
  @State private var failed = false
  @State private var zoom: CGFloat = 1
  @GestureState private var magnification: CGFloat = 1

  var body: some View {
    Group {
      if let file {
        if let image = file.image {
          GeometryReader { geometry in
            let scale = max(1, min(5, zoom * magnification))
            ScrollView([.horizontal, .vertical]) {
              Image(decorative: image, scale: 1).resizable().scaledToFit()
                .frame(width: geometry.size.width * scale, height: geometry.size.height * scale)
            }
            .simultaneousGesture(
              MagnifyGesture()
                .updating($magnification) { value, state, _ in state = value.magnification }
                .onEnded { value in zoom = min(5, max(1, zoom * value.magnification)) }
            )
            .onTapGesture(count: 2) { zoom = zoom > 1 ? 1 : 2 }
          }.accessibilityElement(children: .ignore)
            .accessibilityLabel("Image preview").accessibilityIdentifier("image-preview")
        } else if let text = file.text {
          CodePreview(text: text)
        } else if file.url.pathExtension.lowercased() == "pdf" {
          PDFPreview(url: file.url)
        } else if local, ["xlsx", "docx"].contains(file.url.pathExtension.lowercased()),
          QLPreviewController.canPreview(file.url as NSURL)
        {
          OfficePreview(url: file.url)
        } else {
          ContentUnavailableView(
            "File ready", systemImage: "doc",
            description: Text("Use Share to save or open this file."))
        }
      } else if failed {
        ContentUnavailableView(
          "Couldn’t open this file", systemImage: "doc.badge.ellipsis",
          description: local
            ? nil : Text("Check that it’s still available on the computer and hasn’t changed."))
      } else {
        if local {
          ProgressView().padding(30)
        } else {
          ProgressView("Reading from computer…", value: progress, total: 1).padding(30)
        }
      }
    }
    .background(Color.paper)
    .navigationTitle(file.map { Text(verbatim: $0.url.lastPathComponent) } ?? Text("Preview"))
    .toolbar {
      if let file {
        ToolbarItem(placement: .cancellationAction) {
          ShareLink(item: file.url).labelStyle(.iconOnly).accessibilityIdentifier("share-file")
        }
      }
    }
    .task {
      do {
        let ready = try await PreviewFile.receive(stream) { value in progress = value }
        try Task.checkCancellation()
        file = ready
      } catch { failed = true }
    }
    .onDisappear { file = nil }
  }
}

/// Quick Look receives only the selected, complete preview. Work's existing
/// protected temporary file is released when the panel goes away.
private struct OfficePreview: UIViewControllerRepresentable {
  let url: URL

  final class Source: NSObject, QLPreviewControllerDataSource {
    let url: URL
    init(_ url: URL) { self.url = url }
    func numberOfPreviewItems(in controller: QLPreviewController) -> Int { 1 }
    func previewController(_ controller: QLPreviewController, previewItemAt index: Int)
      -> any QLPreviewItem
    {
      url as NSURL
    }
  }

  func makeCoordinator() -> Source { Source(url) }

  func makeUIViewController(context: Context) -> QLPreviewController {
    let preview = QLPreviewController()
    preview.dataSource = context.coordinator
    preview.view.accessibilityIdentifier = "office-preview"
    return preview
  }

  func updateUIViewController(_ controller: QLPreviewController, context: Context) {}
}

private struct PDFPreview: UIViewRepresentable {
  let url: URL
  func makeUIView(context: Context) -> PDFView {
    let viewer = PDFView()
    viewer.document = PDFDocument(url: url)
    viewer.autoScales = true
    viewer.accessibilityIdentifier = "pdf-preview"
    return viewer
  }
  func updateUIView(_ view: PDFView, context: Context) {}
}

struct CodePreview: UIViewRepresentable {
  let text: String
  func makeUIView(context: Context) -> UITextView {
    let viewer = UITextView()
    viewer.isEditable = false
    viewer.adjustsFontForContentSizeCategory = true
    viewer.font = UIFontMetrics.default.scaledFont(
      for: UIFont(name: "GeistMono-Regular", size: 14)
        ?? .monospacedSystemFont(ofSize: 14, weight: .regular))
    viewer.backgroundColor = UIColor(Color.codeWell)
    viewer.textColor = UIColor(Color.ink)
    viewer.textContainerInset = UIEdgeInsets(top: 16, left: 12, bottom: 16, right: 12)
    viewer.text = text
    viewer.accessibilityIdentifier = "text-preview"
    return viewer
  }
  func updateUIView(_ view: UITextView, context: Context) {
    if view.text != text { view.text = text }
  }
}
