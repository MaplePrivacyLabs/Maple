import PDFKit
import Vision

/// This adapter owns no selected URLs or chat state. The Rust desk supplies
/// an admitted in-memory copy and a one-based range when Python needs it.
final class DevicePageReader: PhonePageReader {
  func readPdf(data: Data, first: UInt32, limit: UInt32, reply: ScanReply) {
    Task.detached(priority: .userInitiated) {
      let rows = await DevicePageReader.pages(data: data, first: first, limit: limit) {
        reply.cancelled()
      }
      if !reply.cancelled() { reply.finish(pages: rows) }
    }
  }

  static func pages(
    data: Data, first: UInt32, limit: UInt32, cancelled: @Sendable () -> Bool
  ) async -> [ScannedPage] {
    guard (1...100).contains(first), (1...4).contains(limit),
      let document = PDFDocument(data: data), !document.isLocked,
      (Int(first)...100).contains(document.pageCount)
    else { return [] }
    let count = UInt32(document.pageCount)
    var result: [ScannedPage] = []
    for number in first...min(first + limit - 1, count) {
      guard !Task.isCancelled, !cancelled() else { return [] }
      var page = ScannedPage(
        page: number, pageCount: count, native: nil, complete: false,
        transcript: "", tables: [], lines: [])
      guard let pdfPage = document.page(at: Int(number) - 1) else {
        result.append(page)
        continue
      }
      let layer = autoreleasepool { pdfPage.string ?? "" }
      if layer.utf8.count <= 128 * 1024 { page.native = layer }
      // Even a page with a searchable layer can contain a scanned statement
      // with a selectable header or watermark. Inspect the visible page too.
      if let image = autoreleasepool(invoking: { Self.draw(pdfPage, upright: true) }) {
        await Self.recognize(image, into: &page)
        if !Task.isCancelled, !cancelled(), page.transcript.isEmpty, page.lines.isEmpty,
          pdfPage.rotation % 360 != 0,
          let rotated = autoreleasepool(invoking: { Self.draw(pdfPage, upright: false) })
        {
          await Self.recognize(rotated, into: &page)
        }
      }
      result.append(page)
    }
    return result
  }

  private static func draw(_ page: PDFPage, upright: Bool) -> CGImage? {
    guard let pdf = page.pageRef else { return nil }
    let box = pdf.getBoxRect(.cropBox)
    guard box.width.isFinite, box.height.isFinite, box.width >= 1, box.height >= 1 else {
      return nil
    }
    let rotate = upright ? -(pdf.rotationAngle % 360) : 0
    let swap = !upright && (pdf.rotationAngle / 90) % 2 != 0
    let size = swap ? CGSize(width: box.height, height: box.width) : box.size
    let scale = 2048 / max(size.width, size.height)
    let w = Int((size.width * scale).rounded())
    let h = Int((size.height * scale).rounded())
    guard (1...2048).contains(w), (1...2048).contains(h),
      let canvas = CGContext(
        data: nil, width: w, height: h, bitsPerComponent: 8, bytesPerRow: w * 4,
        space: CGColorSpaceCreateDeviceRGB(),
        bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue)
    else { return nil }
    canvas.setFillColor(gray: 1, alpha: 1)
    canvas.fill(CGRect(x: 0, y: 0, width: w, height: h))
    // getDrawingTransform may fit without enlarging. Scale explicitly so a
    // 612-point page uses the full recognition resolution for fine print.
    canvas.scaleBy(x: CGFloat(w) / size.width, y: CGFloat(h) / size.height)
    canvas.concatenate(
      pdf.getDrawingTransform(
        .cropBox, rect: CGRect(origin: .zero, size: size), rotate: rotate,
        preserveAspectRatio: true))
    canvas.drawPDFPage(pdf)
    return canvas.makeImage()
  }

  private static func recognize(_ image: CGImage, into page: inout ScannedPage) async {
    guard !Task.isCancelled else { return }
    if #available(iOS 26.0, *),
      let observations = try? await RecognizeDocumentsRequest().perform(on: image)
    {
      let text = observations.map { $0.document.text.transcript }.joined(separator: "\n")
      let tables = observations.flatMap { $0.document.tables }.map { table in
        table.rows.map { row in row.map { $0.content.text.transcript } }
      }
      let size = tables.joined().joined().reduce(text.utf8.count) { $0 + $1.utf8.count }
      if !text.isEmpty, size <= 256 * 1024, tables.joined().joined().count <= 16_384 {
        page.transcript = text
        page.tables = tables
        page.complete = true
        return
      }
    }
    guard !Task.isCancelled else { return }
    // The text recognizer also covers older systems and failed document
    // recognition. Keep positions so the shared reader can reconstruct rows.
    let request = VNRecognizeTextRequest()
    request.recognitionLevel = .accurate
    request.usesLanguageCorrection = false
    request.automaticallyDetectsLanguage = true
    do {
      try VNImageRequestHandler(cgImage: image, options: [:]).perform([request])
      let lines = (request.results ?? []).compactMap { observation -> ScanLine? in
        guard let text = observation.topCandidates(1).first?.string else { return nil }
        let box = observation.boundingBox
        return ScanLine(
          x: Float(box.minX), y: Float(1 - box.midY), height: Float(box.height), text: text)
      }
      guard lines.count <= 4096, lines.reduce(0, { $0 + $1.text.utf8.count }) <= 128 * 1024 else {
        return
      }
      page.lines = lines
      page.complete = true
    } catch {
      page.complete = false
    }
  }
}
