import CoreTransferable
import ImageIO
import PhotosUI
import SwiftUI
import UniformTypeIdentifiers

/// The share sheet is the only way out of this temporary directory. Clean
/// stale previews from an interrupted process before restoring an account.
enum WorkFiles {
  static let root = FileManager.default.temporaryDirectory.appending(
    path: "WorkTransfers", directoryHint: .isDirectory)

  static func clear() {
    try? FileManager.default.removeItem(at: root)
  }

  static func directory() throws -> URL {
    let directory = root.appending(path: UUID().uuidString, directoryHint: .isDirectory)
    try FileManager.default.createDirectory(
      at: directory, withIntermediateDirectories: true,
      attributes: [.protectionKey: FileProtectionType.complete, .posixPermissions: 0o700])
    return directory
  }
}

private enum SelectionError: Error { case unavailable }

private struct Photo: Transferable {
  let handle: PickedFile

  static var transferRepresentation: some TransferRepresentation {
    FileRepresentation(importedContentType: .image) { received in
      Photo(handle: try prepare(received.file, photo: true))
    }
  }
}

private func prepare(_ url: URL, photo: Bool) throws -> PickedFile {
  let attributes = try url.resourceValues(forKeys: [
    .fileSizeKey, .isRegularFileKey, .isSymbolicLinkKey,
  ])
  guard attributes.isRegularFile == true, attributes.isSymbolicLink != true,
    let size = attributes.fileSize, size <= 30 * 1024 * 1024
  else { throw SelectionError.unavailable }
  let directory = try WorkFiles.directory()
  defer { try? FileManager.default.removeItem(at: directory) }
  let copy = directory.appending(path: "selection")
  var type = UTType(filenameExtension: url.pathExtension) ?? .data
  if photo || type.conforms(to: .image) {
    guard let source = CGImageSourceCreateWithURL(url as CFURL, nil),
      let identifier = CGImageSourceGetType(source), let imageType = UTType(identifier as String)
    else { throw SelectionError.unavailable }
    type = imageType
  }
  if type.conforms(to: .image) && ![.jpeg, .png, .gif, .webP].contains(type) {
    // Photos can supply HEIC even when the picker requests compatibility.
    // Convert locally to a format the host accepts, with bounded dimensions.
    let options =
      [
        kCGImageSourceCreateThumbnailFromImageAlways: true,
        kCGImageSourceCreateThumbnailWithTransform: true,
        kCGImageSourceThumbnailMaxPixelSize: 4096,
      ] as CFDictionary
    guard let source = CGImageSourceCreateWithURL(url as CFURL, nil),
      let image = CGImageSourceCreateThumbnailAtIndex(source, 0, options),
      let destination = CGImageDestinationCreateWithURL(
        copy as CFURL, UTType.jpeg.identifier as CFString, 1, nil)
    else { throw SelectionError.unavailable }
    CGImageDestinationAddImage(destination, image, nil)
    guard CGImageDestinationFinalize(destination) else { throw SelectionError.unavailable }
    type = .jpeg
  } else {
    try FileManager.default.copyItem(at: url, to: copy)
  }
  let name = photo ? "Photo" : url.deletingPathExtension().lastPathComponent
  let leaf =
    type.conforms(to: .image)
    ? name + "." + (type.preferredFilenameExtension ?? "jpg") : url.lastPathComponent
  guard
    let file = prepareAttachment(
      path: copy.path, name: leaf, mime: type.preferredMIMEType ?? "application/octet-stream")
  else {
    throw SelectionError.unavailable
  }
  return file
}

private func document(_ url: URL) throws -> PickedFile {
  let access = url.startAccessingSecurityScopedResource()
  defer { if access { url.stopAccessingSecurityScopedResource() } }
  var result: PickedFile?
  var error: NSError?
  NSFileCoordinator().coordinate(readingItemAt: url, options: [], error: &error) { file in
    result = try? prepare(file, photo: false)
  }
  guard let result, error == nil else { throw SelectionError.unavailable }
  return result
}

struct AttachmentPicker: View {
  let chat: Chat
  @Binding var preparing: Bool
  @Environment(WorkStore.self) private var store
  @State private var pasteImage = false
  @State private var photoPicker = false
  @State private var documents = false
  @State private var photos: [PhotosPickerItem] = []
  @State private var failed = false

  var body: some View {
    Menu {
      Button("Photo Library", systemImage: "photo") { photoPicker = true }
      Button("Choose Files", systemImage: "folder") { documents = true }
      Button("Paste image", systemImage: "doc.on.clipboard") { pasteImage = true }
      Divider()
      Button("Ask a side question", systemImage: "bubble.left.and.bubble.right") {
        if let current = store.state { store.send(.ask(question: ""), from: current) }
      }
      Button("Skills and commands", systemImage: "command") {
        if let current = store.state { store.send(.commands, from: current) }
      }
    } label: {
      Group {
        if preparing {
          ProgressView()
        } else {
          Image(systemName: "plus").font(.title3).dynamicTypeSize(...DynamicTypeSize.xxxLarge)
        }
      }
      .frame(width: 44, height: 44).contentShape(Rectangle())
    }
    .accessibilityLabel("Attachments and commands").accessibilityIdentifier("add-file")
    .disabled(preparing || chat.attachments.count >= 10 || store.state?.busy != false)
    .popover(isPresented: $pasteImage) {
      VStack(spacing: 14) {
        Text("Paste image").font(.headline)
        PasteButton(payloadType: Photo.self) { selection in
          pasteImage = false
          guard !selection.isEmpty && selection.count + chat.attachments.count <= 10 else {
            failed = true
            return
          }
          attach { selection.map(\.handle) }
        }.accessibilityIdentifier("paste-image")
      }.padding(24).presentationCompactAdaptation(.popover)
    }
    .photosPicker(
      isPresented: $photoPicker, selection: $photos,
      maxSelectionCount: max(1, 10 - chat.attachments.count), matching: .images,
      preferredItemEncoding: .compatible
    )
    .onChange(of: photos) { _, selection in
      guard !selection.isEmpty else { return }
      photos = []
      attach {
        var files: [PickedFile] = []
        for item in selection {
          guard let photo = try await item.loadTransferable(type: Photo.self) else {
            throw SelectionError.unavailable
          }
          files.append(photo.handle)
        }
        return files
      }
    }
    .fileImporter(
      isPresented: $documents, allowedContentTypes: [.data], allowsMultipleSelection: true
    ) { result in
      guard let urls = try? result.get(), !urls.isEmpty else { return }
      guard urls.count + chat.attachments.count <= 10 else {
        failed = true
        return
      }
      attach { try await Task.detached(priority: .userInitiated) { try urls.map(document) }.value }
    }
    .alert("Couldn’t add the selection", isPresented: $failed) {
      Button("OK", role: .cancel) {}
    } message: {
      Text(
        "Choose up to 10 files. Each image can be up to 10 MiB and other files up to 30 MiB. Try again when the task is ready."
      )
    }
  }

  private func attach(_ open: @escaping () async throws -> [PickedFile]) {
    let target = chat.draftScope
    preparing = true
    Task {
      defer { preparing = false }
      do {
        let picked = try await open()
        // A system picker can finish before account and pairing verification.
        // Only the same verified draft may receive this explicit selection.
        let deadline = ContinuousClock.now + .seconds(30)
        while store.state?.resuming == true, ContinuousClock.now < deadline {
          try await Task.sleep(for: .milliseconds(100))
        }
        guard let current = store.state, !current.resuming, !current.busy,
          let active = current.chat, active.draftScope == target, active.canSend,
          store.send(.attach(editor: active.editor, picked: picked), from: current)
        else { throw SelectionError.unavailable }
      } catch { failed = true }
    }
  }
}

struct AttachmentTray: View {
  @Environment(\.verticalSizeClass) private var verticalSize
  @Environment(\.dynamicTypeSize) private var typeSize
  let chat: Chat
  let state: WorkState
  @Environment(WorkStore.self) private var store
  var body: some View {
    // Put the filename and status side by side when tall text would push
    // the draft controls off the bottom of a landscape phone.
    let inline = verticalSize == .compact && typeSize.isAccessibilitySize
    let layout =
      inline
      ? AnyLayout(HStackLayout(spacing: 10))
      : AnyLayout(VStackLayout(alignment: .leading, spacing: 2))
    ScrollView(.horizontal) {
      HStack(spacing: 8) {
        ForEach(chat.attachments, id: \.operation) { file in
          HStack(spacing: 9) {
            if file.phase == .uploading {
              ProgressView(value: Double(file.sent), total: Double(max(1, file.total)))
                .progressViewStyle(.circular).controlSize(.small)
            } else {
              Image(
                systemName: file.phase == .ready
                  ? "checkmark.circle.fill" : "exclamationmark.triangle"
              )
              .foregroundStyle(file.phase == .ready ? Color.finishedDot : Color.workTint)
            }
            layout {
              Text(verbatim: file.name).font(.chrome(14, emphasis: true)).foregroundStyle(
                Color.heading
              ).lineLimit(1).truncationMode(
                .middle)
              Group {
                switch file.phase {
                case .uploading: Text("Uploading…")
                case .failed:
                  if typeSize.isAccessibilitySize {
                    Text("Failed").accessibilityLabel("Upload failed. Remove and retry.")
                  } else {
                    Text("Upload failed. Remove and retry.")
                  }
                case .ready:
                  Text(
                    "Ready · \(ByteCountFormatter.string(fromByteCount:Int64(file.total), countStyle:.file))"
                  )
                }
              }.font(.caption).foregroundStyle(Color.quietInk).lineLimit(
                typeSize.isAccessibilitySize ? 1 : nil
              )
              .minimumScaleFactor(typeSize.isAccessibilitySize ? 0.5 : 1)
            }.frame(maxWidth: inline ? 440 : 180, alignment: .leading)
            Button {
              store.send(.discardFile(operation: file.operation), from: state)
            } label: {
              Image(systemName: "xmark.circle.fill").foregroundStyle(Color.quietInk).frame(
                width: 44, height: 44)
            }
            .accessibilityLabel("Remove \(file.name)").accessibilityIdentifier("discard-file")
            .disabled(state.busy)
          }.padding(.leading, 10).background(Color.sidebar, in: RoundedRectangle(cornerRadius: 12))
        }
      }
    }.scrollIndicators(.hidden)
  }
}
