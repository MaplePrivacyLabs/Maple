#if WORK_TRANSCRIPT_BENCHMARK && targetEnvironment(simulator)
  import Darwin
  import Foundation
  import UIKit

  /// Simulator-only replay of the synthetic Rust fixture. No account worker,
  /// remote connection, live host, or extra model calls. The display link
  /// measures main-loop delays, not the frame rate of a physical iPhone.
  @MainActor final class TranscriptBenchmark: NSObject {
    private enum Stage: UInt8, CaseIterable {
      case pages = 1
      case first, stream, metadata, busy, compact, scroll
      var interval: Double { self == .pages ? 0.1 : 0.048 }
    }
    private enum Failure: Error { case malformed, incomplete }

    private let directory = URL.documentsDirectory
    private var reports: [String: [String: Double]] = [:]
    private var stage: Stage?
    private var received = 0
    private var start = 0.0
    private var cpu = 0.0
    private var peak = 0.0
    private var last = 0.0
    private var intervals: [Double] = []

    func run(_ store: WorkStore) async {
      guard
        Bundle.main.bundleIdentifier == "cloud.opensecret.maple.agent.native-benchmark-simulator"
      else { return }
      let clock = CADisplayLink(target: self, selector: #selector(pulse))
      clock.preferredFramesPerSecond = 60
      clock.add(to: .main, forMode: .common)
      defer { clock.invalidate() }
      do {
        try checkStepGroups()
        let input = try FileHandle(forReadingFrom: directory.appending(path: "input.bin"))
        defer { try? input.close() }
        try await Task.sleep(for: .milliseconds(450))
        var sequence: UInt64 = 0
        while let header = try input.read(upToCount: 5) {
          guard header.count == 5, let next = Stage(rawValue: header[0]), next != .scroll else {
            throw Failure.malformed
          }
          let count = header.dropFirst().reduce(0) { ($0 << 8) | Int($1) }
          if next != stage {
            if stage != nil {
              try await Task.sleep(for: .milliseconds(stage == .first ? 650 : 200))
              finish()
            }
            if next == .metadata {
              guard let tail = store.rows.last, tail.kind == .assistant, !tail.more,
                tail.text.hasSuffix("Line 4607 – review range and message content.\n"),
                tail.files.first?.key == "notes.md"
              else { throw Failure.incomplete }
            }
            if next == .busy { try await scroll() }
            try begin(next)
          }
          let delay = start + Double(received) * next.interval - CACurrentMediaTime()
          // Let SwiftUI lay out each received change, even when it falls behind.
          try await Task.sleep(for: .seconds(max(0.001, delay)))
          guard count > 0, count <= 4 * 1024 * 1024,
            let data = try input.read(upToCount: count), data.count == count
          else { throw Failure.malformed }
          var buf = (data: data, offset: 0)
          let frame = try FfiConverterTypeWorkFrame.read(from: &buf)
          guard frame.sequence == sequence + 1, buf.offset == count else { throw Failure.malformed }
          if next == .metadata && frame.rows != nil { throw Failure.malformed }
          sequence = store.apply(frame)
          guard sequence == frame.sequence else { throw Failure.incomplete }
          received += 1
        }
        try await Task.sleep(for: .milliseconds(850))
        finish()
        guard reports.count == Stage.allCases.count, stage == .compact,
          store.rows.count == 1, store.rows.first?.kind == .notice
        else { throw Failure.incomplete }
        let data = try JSONSerialization.data(
          withJSONObject: reports, options: [.prettyPrinted, .sortedKeys])
        try data.write(to: directory.appending(path: "measures.json"), options: .atomic)
      } catch {
        try? Data("Replay failed".utf8).write(
          to: directory.appending(path: "failed"), options: .atomic)
      }
    }

    // Exercise the same incremental layout before collecting timings. An
    // in-place status change must reveal a blocked action, even between
    // two steps that previously shared a single disclosure.
    private func checkStepGroups() throws {
      func step(_ id: String, _ kind: RowKind) -> TranscriptRow {
        TranscriptRow(
          id: id, offset: 0, more: false, kind: kind, blocks: nil, expandable: false,
          text: "", title: nil, summary: nil, status: nil, shortened: false, files: [])
      }
      var layout = TurnLayout()
      var rows = [
        step("a", .thinking), step("b", .tool), step("c", .thinking), step("d", .assistant),
      ]
      rows[1].status = "completed"
      layout.update(rows, from: 0)
      let first = layout.entries.first?.id
      guard layout.entries.map(\.range) == [0..<3, 3..<4] else { throw Failure.incomplete }
      for status in ["waiting", "running", "failed", "denied", "unknown"] {
        rows[1].status = status
        layout.update(rows, from: 1)
        guard layout.entries.map(\.folded) == [true, false, true, false],
          layout.entries[1].id.item == "b"
        else { throw Failure.incomplete }
      }
      rows.remove(at: 1)
      layout.update(rows, from: 1)
      guard layout.entries.map(\.range) == [0..<2, 2..<3],
        layout.entries.first?.id == first
      else { throw Failure.incomplete }
    }

    @objc private func pulse() {
      let now = CACurrentMediaTime()
      if last > 0 { intervals.append((now - last) * 1000) }
      last = now
      if intervals.count.isMultiple(of: 8) { peak = max(peak, memoryMiB()) }
    }

    private func begin(_ next: Stage) throws {
      stage = next
      try String(describing: next).write(
        to: directory.appending(path: "stage"), atomically: true, encoding: .utf8)
      received = 0
      intervals = []
      last = 0
      peak = memoryMiB()
      start = CACurrentMediaTime()
      cpu = cpuSeconds()
    }

    private func finish() {
      guard let stage else { return }
      let cost = cpuSeconds() - cpu
      let elapsed = CACurrentMediaTime() - start
      let sorted = intervals.sorted()
      let viewport = transcript()
      var gap = 0.0
      if let view = viewport {
        gap =
          view.contentSize.height + view.adjustedContentInset.bottom - view.contentOffset.y
          - view.bounds.height
      }
      reports[String(describing: stage)] = [
        "seconds": elapsed, "cpu_s": cost, "received": Double(received),
        "peak_MiB": max(peak, memoryMiB()), "display_ticks": Double(sorted.count),
        "50ms": Double(sorted.filter { $0 > 50 }.count), "worst_ms": sorted.last ?? -1,
        "p95_ms": sorted.isEmpty ? -1 : sorted[(sorted.count - 1) * 95 / 100],
        "height": Double(viewport?.contentSize.height ?? 0), "bottom_gap": gap,
      ]
    }

    private func scroll() async throws {
      guard let view = transcript(), view.contentSize.height > 3800 else {
        throw Failure.incomplete
      }
      try begin(.scroll)
      let end = view.contentSize.height + view.adjustedContentInset.bottom - view.bounds.height
      for index in 0..<8 {
        let y = max(-view.adjustedContentInset.top, end - (index.isMultiple(of: 2) ? 3800 : 0))
        view.setContentOffset(CGPoint(x: 0, y: y), animated: true)
        try await Task.sleep(for: .milliseconds(450))
      }
      finish()
    }

    // The conversation has one tall vertical scroll view, plus short inputs.
    private func transcript() -> UIScrollView? {
      var found: UIScrollView?
      func visit(_ view: UIView) {
        if let scroll = view as? UIScrollView, scroll.isScrollEnabled, scroll.bounds.width > 200,
          scroll.contentSize.height > (found?.contentSize.height ?? 500)
        {
          found = scroll
        }
        for child in view.subviews { visit(child) }
      }
      for scene in UIApplication.shared.connectedScenes {
        if let window = (scene as? UIWindowScene)?.keyWindow { visit(window) }
      }
      return found
    }

    private func cpuSeconds() -> Double {
      var usage = rusage()
      getrusage(RUSAGE_SELF, &usage)
      return Double(usage.ru_utime.tv_sec + usage.ru_stime.tv_sec)
        + 1e-6 * Double(usage.ru_utime.tv_usec + usage.ru_stime.tv_usec)
    }

    private func memoryMiB() -> Double {
      var info = task_vm_info_data_t()
      let size = MemoryLayout<task_vm_info_data_t>.size / MemoryLayout<integer_t>.size
      var count = mach_msg_type_number_t(size)
      let result = withUnsafeMutablePointer(to: &info) { pointer in
        pointer.withMemoryRebound(to: integer_t.self, capacity: size) { buffer in
          task_info(mach_task_self_, task_flavor_t(TASK_VM_INFO), buffer, &count)
        }
      }
      return result == KERN_SUCCESS ? Double(info.phys_footprint) / 1_048_576 : -1
    }
  }
#endif
