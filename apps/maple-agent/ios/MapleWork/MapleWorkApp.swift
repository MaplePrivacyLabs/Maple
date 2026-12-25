import Observation
import SwiftUI

/// A renderer for the Rust presentation model. No account, RPC, reconnect or
/// approval decisions live here. A fresh listener always starts at frame zero.
@MainActor @Observable
final class WorkStore {
  private(set) var state: WorkState?
  private(set) var rows: [TranscriptRow] = []
  private(set) var layout = TurnLayout()
  private(set) var rowVersion = 0
  private(set) var stopped = false
  @ObservationIgnored private var core: WorkCore?

  private func startClient() -> WorkCore? {
    switch Bundle.main.bundleIdentifier {
    case "cloud.opensecret.maple.agent.native-local-simulator": startWork(expected: .local)
    case "cloud.opensecret.maple.agent.native-dev-relay-simulator": startWork(expected: .devRelay)
    default: nil
    }
  }

  func run() async {
    guard core == nil else { return }
    WorkFiles.clear()
    guard let client = startClient() else {
      stopped = true
      return
    }
    core = client
    defer {
      client.shutdown()
      core = nil
      state = nil
      rows = []
      layout = TurnLayout()
      stopped = !Task.isCancelled
    }
    await withTaskCancellationHandler {
      var sequence: UInt64 = 0
      while !Task.isCancelled, let frame = await client.nextFrame(after: sequence) {
        sequence = apply(frame)
      }
    } onCancel: {
      client.shutdown()
    }
  }

  /// Apply exactly the same generated records in the simulator replay.
  /// Returning zero requests a reset after an invalid splice.
  func apply(_ frame: WorkFrame) -> UInt64 {
    if let next = frame.state {
      state = next
    }
    if let edit = frame.rows {
      let first = Int(edit.start)
      let end = first + Int(edit.remove)
      if edit.reset {
        rows = edit.insert
      } else if end <= rows.count {
        rows.replaceSubrange(first..<end, with: edit.insert)
      } else {
        // No new intents against an incomplete projection.
        state = nil
        rows = []
        layout = TurnLayout()
        return 0
      }
      layout.update(rows, from: edit.reset ? 0 : first)
      rowVersion &+= 1
    }
    return frame.sequence
  }

  @discardableResult
  func send(_ intent: Intent, from view: WorkState) -> Bool {
    core?.dispatch(ticket: view.ticket, intent: intent) ?? false
  }

  func edit(_ text: String, in editor: UInt64) {
    core?.editDraft(editor: editor, text: text)
  }

  func foreground(_ active: Bool) {
    core?.foreground(active: active)
  }
}

@main
struct MapleWorkApp: App {
  @State private var store = WorkStore()
  @AppStorage(PhonePreferences.languageKey) private var language = WorkLanguage.system
  @AppStorage(PhonePreferences.appearanceKey) private var appearance = PhoneAppearance.system
  @Environment(\.scenePhase) private var phase

  var body: some Scene {
    WindowGroup {
      Group {
        if let state = store.state {
          switch state.stage {
          case .restoring, .suspended:
            LaunchView()
          case .blocked, .signedOut:
            SignIn(state: state)
          case .computers, .connecting, .disconnected, .projects, .conversation:
            RemoteRoot(state: state)
          }
        } else if store.stopped {
          ContentUnavailableView(
            "Maple Work couldn’t start", systemImage: "exclamationmark.triangle",
            description: Text("Check the simulator build settings and reopen the app."))
        } else {
          LaunchView()
        }
      }
      .environment(store)
      .preferredColorScheme(appearance.scheme)
      .environment(\.locale, language.locale)
      .tint(.workTint)
      .background(Color.paper.ignoresSafeArea())
      .privateWhenInactive()
      #if WORK_TRANSCRIPT_BENCHMARK && targetEnvironment(simulator)
        .task { await TranscriptBenchmark().run(store) }
      #else
        .task { await store.run() }
      #endif
      .onChange(of: phase) { _, next in
        if next == .background { store.foreground(false) }
        if next == .active { store.foreground(true) }
      }
    }
  }
}

struct LaunchView: View {
  var body: some View {
    VStack(spacing: 18) {
      Image("MapleMark").resizable().scaledToFit().frame(width: 54, height: 54)
        .foregroundStyle(Color.displayInk).accessibilityHidden(true)
      ProgressView("Opening Maple Work")
    }
    .frame(maxWidth: .infinity, maxHeight: .infinity)
    .background(Color.paper)
  }
}

private struct PrivacyCover: ViewModifier {
  @Environment(\.scenePhase) private var phase

  func body(content: Content) -> some View {
    content.accessibilityHidden(phase != .active)
      .overlay {
        if phase != .active {
          Color.paper.ignoresSafeArea().overlay {
            Image("MapleMark").resizable().scaledToFit().frame(width: 50).foregroundStyle(
              Color.displayInk)
          }
        }
      }
  }
}

extension View {
  func privateWhenInactive() -> some View { modifier(PrivacyCover()) }
}
