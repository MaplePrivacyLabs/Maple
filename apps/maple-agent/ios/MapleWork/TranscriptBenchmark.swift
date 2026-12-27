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
        try checkNavigation()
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
          if next == .first { try checkSending(store) }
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
      rows[1].shortened = true
      rows[1].expandable = true
      for status in ["running", "in_progress", "failed", "completed"] {
        rows[1].status = status
        layout.update(rows, from: 1)
        guard layout.entries.map(\.range) == [0..<3, 3..<4],
          layout.entries.first?.id == first
        else { throw Failure.incomplete }
      }
      for status in ["waiting", "pending", "denied", "cancelled", "unknown"] {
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

    // Exercise the real generated state. A provisional bubble is never
    // inserted in the history and cannot acknowledge a send on its own.
    private func checkSending(_ store: WorkStore) throws {
      guard var screen = store.state, var chat = screen.chat, var user = store.rows.first else {
        throw Failure.incomplete
      }
      chat.run = nil
      chat.canSend = true
      chat.history = nil
      screen.chat = chat
      screen.busy = false
      screen.unresolved = false
      user.kind = .user
      user.text = "Repeat"
      let before = [user]
      guard let pending = OutgoingMessage(text: user.text, from: screen, rows: before),
        pending.needsPreview(in: before), pending.isPending(in: screen, rows: before),
        OutgoingMessage(text: " /btw question", from: screen, rows: before) == nil
      else { throw Failure.incomplete }
      screen.ticket += 1
      guard !pending.isPending(in: screen, rows: before) else { throw Failure.incomplete }
      screen.busy = true
      user.id += "-different-occurrence"
      guard pending.isPending(in: screen, rows: before), !pending.needsPreview(in: before + [user])
      else { throw Failure.incomplete }
      screen.unresolved = true
      guard !pending.isPending(in: screen, rows: before) else { throw Failure.incomplete }
      screen.unresolved = false
      screen.chat?.editor += 1
      guard !pending.isPending(in: screen, rows: before) else { throw Failure.incomplete }
      screen.chat = chat
      screen.selected?.endpoint = "other"
      guard !pending.isPending(in: screen, rows: before) else { throw Failure.incomplete }

      // A phone chat can have the same ID and editor as a remote task.
      // Neither optimistic bubble may follow a switch to the other one.
      var local = screen
      local.selected = nil
      local.phone = PhoneState(documents: [], allChats: false, notice: nil)
      guard !pending.isPending(in: local, rows: before),
        let preview = OutgoingMessage(text: "/plain text", from: local, rows: before),
        preview.isPending(in: local, rows: before), !preview.isPending(in: screen, rows: before),
        !preview.needsPreview(in: before + [user])
      else { throw Failure.incomplete }
      local.chat?.editor += 1
      guard !preview.isPending(in: local, rows: before) else { throw Failure.incomplete }
      local.chat?.run = "first-paint"
      guard preview.isPending(in: local, rows: before),
        !preview.isPending(in: local, rows: before + [user])
      else { throw Failure.incomplete }
    }

    private func checkNavigation() throws {
      var nav = WorkNavigation()
      let projects = [WorkNavigation.Page.computer("a")]
      let chat = projects + [.task("a", "one")]
      let other = projects + [.task("a", "two")]
      var attempts = 0
      func accept(_ action: Intent) -> Bool {
        attempts += 1
        return true
      }
      // The native pop wins over in-flight stream frames. A busy ticket
      // defers the read, but a rejected ticket can be tried on its successor.
      nav.pop(to: projects, from: chat)
      nav.reconcile(chat, ticket: 1, busy: true, dispatch: accept)
      guard nav.visible(chat) == projects, attempts == 0 else { throw Failure.incomplete }
      nav.reconcile(chat, ticket: 2, busy: false) { _ in false }
      nav.reconcile(chat, ticket: 3, busy: false, dispatch: accept)
      nav.reconcile(chat, ticket: 3, busy: false, dispatch: accept)
      guard attempts == 1, nav.visible(chat) == projects, nav.visible(other) == other else {
        throw Failure.incomplete
      }
      // Another Back before the first response must not surface the list twice.
      nav.pop(to: [], from: chat)
      nav.reconcile(projects, ticket: 4, busy: false) { intent in
        guard case .workspaces = intent else { return false }
        return accept(intent)
      }
      guard attempts == 2, nav.visible(projects).isEmpty else { throw Failure.incomplete }
      nav.reconcile([], ticket: 5, busy: false, dispatch: accept)
      guard nav.visible(chat) == chat, attempts == 2 else { throw Failure.incomplete }
      nav.pop(to: projects, from: chat)
      nav.reconcile(chat, ticket: 6, busy: false, dispatch: accept)
      nav.reconcile(chat, ticket: 8, busy: false, dispatch: accept)
      guard nav.visible(chat) == chat, attempts == 3 else { throw Failure.incomplete }

      // Local back never opens the computer picker.
      let phone = [WorkNavigation.Page.phoneChat("one")]
      nav.pop(to: [], from: phone)
      nav.reconcile(phone, ticket: 9, busy: false) { intent in
        guard case .projects = intent else { return false }
        return accept(intent)
      }
      guard attempts == 4, nav.visible(phone).isEmpty, nav.visible(chat) == chat else {
        throw Failure.incomplete
      }
      for direct: [WorkNavigation.Page] in [[.task("a", "one")], [.directory]] {
        nav.reconcile([], ticket: 10, busy: false, dispatch: accept)
        nav.pop(to: [], from: direct)
        nav.reconcile(direct, ticket: 11, busy: false) { intent in
          guard case .workspaces = intent else { return false }
          return accept(intent)
        }
        guard nav.visible(direct).isEmpty else { throw Failure.incomplete }
      }
      guard attempts == 6 else { throw Failure.incomplete }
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
