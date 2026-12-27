import CoreTransferable
import ImageIO
import PDFKit
import PhotosUI
import SwiftUI
import UniformTypeIdentifiers

/// Import a snapshot. The security-scoped URL, provider and any credentials
/// stay here. Only the selected document or a normalized image goes to Work.
enum PhoneFiles {
  enum Problem: Error { case unavailable }

  static let types =
    ["pdf", "txt", "md", "json", "csv", "docx", "xlsx"].compactMap {
      UTType(filenameExtension: $0)
    } + [.image]

  @concurrent static func read(_ urls: [URL]) async throws -> [PhoneSource] {
    guard (1...12).contains(urls.count) else { throw Problem.unavailable }
    var remaining = 12 * 1024 * 1024
    return try urls.map { url in
      try Task.checkCancellation()
      let access = url.startAccessingSecurityScopedResource()
      defer { if access { url.stopAccessingSecurityScopedResource() } }
      var result: PhoneSource?
      var error: NSError?
      NSFileCoordinator().coordinate(readingItemAt: url, options: [], error: &error) { file in
        result = try? snapshot(file, remaining: remaining)
      }
      guard let result, error == nil else { throw Problem.unavailable }
      remaining -= result.data.count + result.pages.reduce(0) { $0 + $1.utf8.count }
      return result
    }
  }

  private static func snapshot(_ url: URL, remaining: Int) throws -> PhoneSource {
    let fields = try url.resourceValues(forKeys: [
      .fileSizeKey, .isRegularFileKey, .isSymbolicLinkKey,
    ])
    if UTType(filenameExtension: url.pathExtension)?.conforms(to: .image) == true {
      let image = try photo(url, name: url.deletingPathExtension().lastPathComponent)
      guard image.data.count <= remaining else { throw Problem.unavailable }
      return image
    }
    let limit = min(remaining, 6 * 1024 * 1024)
    guard fields.isRegularFile == true, fields.isSymbolicLink != true, let size = fields.fileSize,
      size > 0, size <= limit
    else { throw Problem.unavailable }
    let handle = try FileHandle(forReadingFrom: url)
    defer { try? handle.close() }
    guard let data = try handle.read(upToCount: limit + 1), data.count == size else {
      throw Problem.unavailable
    }
    if url.pathExtension.lowercased() == "pdf" {
      guard let pdf = PDFDocument(data: data), !pdf.isLocked, (1...100).contains(pdf.pageCount)
      else { throw Problem.unavailable }
    }
    return PhoneSource(name: url.lastPathComponent, data: data, pages: [])
  }

  /// Decode orientation once. A new bitmap and JPEG drop embedded location,
  /// thumbnails and EXIF. The native picker is the only photo permission.
  static func photo(_ url: URL, name: String) throws -> PhoneSource {
    let fields = try url.resourceValues(forKeys: [
      .fileSizeKey, .isRegularFileKey, .isSymbolicLinkKey,
    ])
    let options =
      [
        kCGImageSourceCreateThumbnailFromImageAlways: true,
        kCGImageSourceCreateThumbnailWithTransform: true,
        kCGImageSourceThumbnailMaxPixelSize: 2048,
        kCGImageSourceShouldCacheImmediately: true,
      ] as CFDictionary
    let output = NSMutableData()
    guard fields.isRegularFile == true, fields.isSymbolicLink != true,
      let size = fields.fileSize, (1...30 * 1024 * 1024).contains(size),
      let source = CGImageSourceCreateWithURL(url as CFURL, nil),
      let thumb = CGImageSourceCreateThumbnailAtIndex(source, 0, options),
      (1...2048).contains(thumb.width), (1...2048).contains(thumb.height),
      let canvas = CGContext(
        data: nil, width: thumb.width, height: thumb.height, bitsPerComponent: 8,
        bytesPerRow: thumb.width * 4, space: CGColorSpaceCreateDeviceRGB(),
        bitmapInfo: CGImageAlphaInfo.noneSkipLast.rawValue),
      let destination = CGImageDestinationCreateWithData(
        output, UTType.jpeg.identifier as CFString, 1, nil)
    else { throw Problem.unavailable }
    let rect = CGRect(x: 0, y: 0, width: thumb.width, height: thumb.height)
    canvas.setFillColor(gray: 1, alpha: 1)
    canvas.fill(rect)
    canvas.draw(thumb, in: rect)
    guard let image = canvas.makeImage() else { throw Problem.unavailable }
    CGImageDestinationAddImage(
      destination, image, [kCGImageDestinationLossyCompressionQuality: 0.91] as CFDictionary)
    guard CGImageDestinationFinalize(destination), output.length <= 6 * 1024 * 1024 else {
      throw Problem.unavailable
    }
    return PhoneSource(name: name + ".jpg", data: output as Data, pages: [])
  }
}

private struct PhonePhoto: Transferable {
  let source: PhoneSource

  static var transferRepresentation: some TransferRepresentation {
    FileRepresentation(importedContentType: .image) { item in
      PhonePhoto(
        source: try PhoneFiles.photo(item.file, name: "Photo-" + UUID().uuidString.prefix(8)))
    }
  }
}

struct PhoneFilePicker: View {
  let chat: Chat
  @Binding var preparing: Bool
  @Environment(WorkStore.self) private var store
  @State private var showing = false
  @State private var photoPicker = false
  @State private var pasteImage = false
  @State private var photos: [PhotosPickerItem] = []
  @State private var destination: UInt64?
  @State private var failed = false

  var body: some View {
    Menu {
      Button("Photo Library", systemImage: "photo") {
        destination = chat.draftScope
        photoPicker = true
      }
      Button("Choose Files", systemImage: "folder") {
        destination = chat.draftScope
        showing = true
      }
      Button("Paste image", systemImage: "doc.on.clipboard") {
        destination = chat.draftScope
        pasteImage = true
      }
    } label: {
      Group {
        if preparing {
          ProgressView()
        } else {
          Image(systemName: "plus").font(.title3).dynamicTypeSize(...DynamicTypeSize.xxxLarge)
        }
      }.frame(width: 44, height: 44).contentShape(Rectangle())
    }
    .accessibilityLabel("Attachments and commands").accessibilityIdentifier("phone-add-file")
    .disabled(preparing || !chat.canSend || store.state?.busy != false)
    .popover(isPresented: $pasteImage) {
      PasteButton(payloadType: PhonePhoto.self) { selection in
        pasteImage = false
        add { selection.map(\.source) }
      }.padding(24).presentationCompactAdaptation(.popover)
    }
    .photosPicker(
      isPresented: $photoPicker, selection: $photos, maxSelectionCount: 10, matching: .images,
      preferredItemEncoding: .current
    )
    .onChange(of: photos) { _, selection in
      guard !selection.isEmpty else { return }
      photos = []
      add {
        var files: [PhoneSource] = []
        var remaining = 12 * 1024 * 1024
        for item in selection {
          guard let photo = try await item.loadTransferable(type: PhonePhoto.self),
            photo.source.data.count <= remaining
          else { throw PhoneFiles.Problem.unavailable }
          remaining -= photo.source.data.count
          files.append(photo.source)
        }
        return files
      }
    }
    .fileImporter(
      isPresented: $showing, allowedContentTypes: PhoneFiles.types, allowsMultipleSelection: true
    ) { result in
      switch result {
      case .success(let urls) where !urls.isEmpty: add { try await PhoneFiles.read(urls) }
      case .failure: failed = true
      default: break
      }
    }
    .alert("Couldn’t add the selection", isPresented: $failed) {
      Button("OK", role: .cancel) {}
    } message: {
      Text(
        "Choose up to 12 distinct files, 6 MiB each and 12 MiB in total. PDFs can have up to 100 pages."
      )
    }
  }

  private func add(_ load: @escaping () async throws -> [PhoneSource]) {
    guard let target = destination, target == chat.draftScope, !preparing else { return }
    destination = nil
    let id = chat.id
    preparing = true
    Task {
      defer { preparing = false }
      do {
        let files = try await load()
        guard (1...12).contains(files.count),
          files.reduce(0, { $0 + $1.data.count }) <= 12 * 1024 * 1024
        else { throw PhoneFiles.Problem.unavailable }
        let deadline = ContinuousClock.now + .seconds(30)
        while let state = store.state, ContinuousClock.now < deadline,
          state.resuming || state.busy
            || (state.chat?.draftScope == target && state.chat?.canSend == false
              && state.phone?.notice == nil)
        {
          try await Task.sleep(for: .milliseconds(100))
        }
        guard let current = store.state, current.phone != nil, !current.resuming, !current.busy,
          let active = current.chat, active.id == id, active.draftScope == target, active.canSend,
          store.send(.pickPhoneFiles(chat: id, editor: active.editor, files: files), from: current)
        else { throw PhoneFiles.Problem.unavailable }
      } catch { failed = true }
    }
  }
}

extension PhoneDocument {
  fileprivate var symbol: String {
    switch (name as NSString).pathExtension.lowercased() {
    case "xlsx", "csv": "tablecells"
    case "pdf": "doc.richtext"
    case "jpg": "photo"
    default: "doc.text"
    }
  }

  fileprivate var displayStem: String {
    (name as NSString).deletingPathExtension.replacingOccurrences(of: "_", with: "_\u{200B}")
  }

  fileprivate var byteCount: Text {
    Text(Int64(size), format: .byteCount(style: .file))
  }
}

/// A sent selection moves into the conversation. The composer only shows
/// copies attached to the message being written.
struct PhoneFileTray: View {
  let state: WorkState
  let chat: Chat
  let files: [PhoneDocument]
  @Environment(WorkStore.self) private var store

  var body: some View {
    ScrollViewReader { reader in
      ScrollView(.horizontal) {
        HStack(spacing: 7) {
          ForEach(files, id: \.id) { file in
            HStack(spacing: 0) {
              Button {
                store.send(.openPhoneFile(chat: chat.id, id: file.id), from: state)
              } label: {
                HStack(spacing: 7) {
                  Image(systemName: file.symbol).foregroundStyle(Color.quietInk)
                  VStack(alignment: .leading, spacing: 2) {
                    Text(verbatim: file.name).font(.subheadline.weight(.medium)).lineLimit(1)
                      .truncationMode(.middle).frame(maxWidth: 180, alignment: .leading)
                    file.byteCount.font(.caption2).foregroundStyle(Color.quietInk)
                  }.fixedSize(horizontal: true, vertical: false)
                }.padding(.leading, 10).frame(minHeight: 44).contentShape(Rectangle())
              }.accessibilityIdentifier("phone-file")
              Button {
                store.send(.removePhoneFile(chat: chat.id, id: file.id), from: state)
              } label: {
                Image(systemName: "xmark").font(.caption.weight(.medium))
                  .foregroundStyle(Color.quietInk).frame(width: 44, height: 44).contentShape(
                    Rectangle())
              }.accessibilityLabel("Remove \(file.name)").accessibilityIdentifier("phone-remove")
                .disabled(!chat.canSend || state.busy)
            }
            .buttonStyle(.plain).foregroundStyle(Color.ink)
            .background(Color.paper, in: RoundedRectangle(cornerRadius: 12))
            .overlay {
              RoundedRectangle(cornerRadius: 12).strokeBorder(Color.workBorder, lineWidth: 0.6)
            }
            .id(file.id)
          }
        }.padding(.horizontal, 10)
      }
      .scrollIndicators(.hidden)
      .onChange(of: files.last?.id) { _, id in
        if let id { reader.scrollTo(id, anchor: .trailing) }
      }
    }
    .dynamicTypeSize(...DynamicTypeSize.xxxLarge)
  }
}

struct PhoneFileList: View {
  let state: WorkState
  let chat: Chat
  let files: [PhoneDocument]
  @Environment(WorkStore.self) private var store
  @State private var removing: PhoneDocument?

  var body: some View {
    Group {
      if files.isEmpty {
        ContentUnavailableView(
          "No files yet", systemImage: "folder",
          description: Text("Tap + in the chat to add copies from your files."))
      } else {
        List {
          section("Created by Maple", files.reversed().filter(\.generated))
          section("Added by you", files.reversed().filter { !$0.generated })
        }
        .scrollContentBackground(.hidden).background(Color.paper)
        .accessibilityIdentifier("phone-files")
      }
    }
    .navigationTitle("Files")
    .confirmationDialog(
      "Remove from chat",
      isPresented: Binding(
        get: { removing != nil }, set: { if !$0 { removing = nil } }
      ), presenting: removing
    ) { file in
      Button("Remove from chat", role: .destructive) {
        store.send(.removePhoneFile(chat: chat.id, id: file.id), from: state)
      }
      Button("Cancel", role: .cancel) {}
    } message: { _ in
      Text(
        "This removes the copy and clears Python variables. Existing messages and other files stay in the chat."
      )
    }
  }

  @ViewBuilder
  private func section(_ title: LocalizedStringKey, _ items: [PhoneDocument]) -> some View {
    if !items.isEmpty {
      Section(title) {
        ForEach(items, id: \.id) { file in
          HStack(spacing: 4) {
            Button {
              store.send(.openPhoneFile(chat: chat.id, id: file.id), from: state)
            } label: {
              HStack(spacing: 12) {
                Image(systemName: file.symbol)
                  .foregroundStyle(file.generated ? Color.workTint : Color.quietInk)
                  .frame(width: 36, height: 44)
                VStack(alignment: .leading, spacing: 5) {
                  Text(verbatim: file.displayStem).font(.subheadline.weight(.medium))
                    .foregroundStyle(Color.heading).fixedSize(horizontal: false, vertical: true)
                  HStack(spacing: 6) {
                    Text(verbatim: (file.name as NSString).pathExtension.uppercased())
                    Text(verbatim: "·")
                    file.byteCount
                    if file.pending { Text("Selected") }
                  }.font(.caption).foregroundStyle(Color.quietInk)
                }
                Spacer(minLength: 0)
              }.frame(minHeight: 48).contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .accessibilityLabel(Text(verbatim: file.name))
            .accessibilityValue(file.byteCount)
            .accessibilityIdentifier(file.generated ? "phone-draft" : "phone-copy")
            if chat.canSend {
              Menu {
                Button("Remove from chat", systemImage: "trash", role: .destructive) {
                  removing = file
                }
              } label: {
                Image(systemName: "ellipsis").frame(width: 44, height: 44).contentShape(Rectangle())
              }
              .foregroundStyle(Color.quietInk).accessibilityLabel(Text(verbatim: file.name))
              .accessibilityIdentifier("phone-file-actions")
            }
          }
          .listRowBackground(Color.inputWell)
          .swipeActions {
            if chat.canSend {
              Button("Remove from chat", systemImage: "trash", role: .destructive) {
                removing = file
              }
            }
          }
        }
      }
    }
  }
}
