import Observation
import SwiftUI

enum WorkBuild {
  #if WORK_DEV
    static let packagedDev = true
  #elseif targetEnvironment(simulator)
    static let packagedDev = false
  #else
    #error("Use the MapleWorkDev scheme for iOS device builds.")
  #endif

  static func startClient() -> WorkCore? {
    installPageReader(reader: DevicePageReader())
    let id = Bundle.main.bundleIdentifier
    #if WORK_DEV
      guard id == "cloud.opensecret.maple.agent.dev" else { return nil }
      return startWork(expected: .dev)
    #else
      switch id {
      case "cloud.opensecret.maple.agent.native-local-simulator": return startWork(expected: .local)
      case "cloud.opensecret.maple.agent.native-dev-relay-simulator":
        return startWork(expected: .devRelay)
      default: return nil
      }
    #endif
  }
}

/// A renderer for the Rust presentation model. No account, RPC, reconnect or
/// approval decisions live here. A fresh listener always starts at frame zero.
@MainActor @Observable
final class WorkStore {
  private(set) var state: WorkState?
  private(set) var rows: [TranscriptRow] = []
  private(set) var outgoing: OutgoingMessage?
  private(set) var layout = TurnLayout()
  private(set) var rowVersion = 0
  private(set) var stopped = false
  @ObservationIgnored private var core: WorkCore?

  /// A navigation transition can outlive the host's reply. Share the
  /// outgoing arrays by value for that slide only, without the live core.
  func transitionSnapshot() -> WorkStore {
    let snapshot = WorkStore()
    snapshot.state = state
    snapshot.rows = rows
    snapshot.layout = layout
    snapshot.rowVersion = rowVersion
    snapshot.outgoing = outgoing
    return snapshot
  }

  func run(generateSummaries: Bool) async {
    guard core == nil else { return }
    WorkFiles.clear()
    guard let client = WorkBuild.startClient() else {
      stopped = true
      return
    }
    core = client
    client.setSummaryGeneration(enabled: generateSummaries)
    defer {
      client.shutdown()
      core = nil
      state = nil
      outgoing = nil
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
    if let next = frame.state { state = next }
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
        outgoing = nil
        rows = []
        layout = TurnLayout()
        return 0
      }
      layout.update(rows, from: edit.reset ? 0 : first)
      rowVersion &+= 1
    }
    if let outgoing, let state, !outgoing.isPending(in: state, rows: rows) {
      self.outgoing = nil
    }
    return frame.sequence
  }

  @discardableResult
  func send(_ intent: Intent, from view: WorkState) -> Bool {
    guard core?.dispatch(ticket: view.ticket, intent: intent) == true else { return false }
    if case .submit(let text, .send) = intent {
      outgoing = OutgoingMessage(text: text, from: view, rows: rows)
    }
    return true
  }

  func edit(_ text: String, in editor: UInt64) {
    core?.editDraft(editor: editor, text: text)
  }

  func setSummaryGeneration(_ enabled: Bool) {
    core?.setSummaryGeneration(enabled: enabled)
  }

  func memoryPressure() {
    core?.memoryPressure()
  }

  func foreground(_ active: Bool) {
    if !active { outgoing = nil }
    core?.foreground(active: active)
  }
}

@main
struct MapleWorkApp: App {
  @State private var store = WorkStore()
  @AppStorage(PhonePreferences.languageKey) private var language = WorkLanguage.system
  @AppStorage(PhonePreferences.appearanceKey) private var appearance = PhoneAppearance.system
  @AppStorage(PhonePreferences.summariesKey) private var summaries = true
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
            RemoteRoot(state: state).id(state.sessionScope)
          }
        } else if store.stopped {
          ContentUnavailableView(
            "Maple Work couldn’t start", systemImage: "exclamationmark.triangle",
            description: Text("Reopen the app. If this continues, install the latest build."))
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
        .task { await store.run(generateSummaries: summaries) }
        .onChange(of: summaries) { _, enabled in store.setSummaryGeneration(enabled) }
      #endif
      .onReceive(
        NotificationCenter.default.publisher(for: UIApplication.didReceiveMemoryWarningNotification)
      ) { _ in store.memoryPressure() }
      .onChange(of: phase) { _, next in
        if next == .background { store.foreground(false) }
        if next == .active { store.foreground(true) }
      }
    }
  }
}

// Match LaunchScreen.storyboard. The system snapshot, app switcher and
// restoration screen share one center even as the keyboard changes height.
private struct WorkCover: View {
  var body: some View {
    Color.paper.overlay {
      Image("MapleMark").resizable().scaledToFit().frame(width: 50, height: 50)
        .foregroundStyle(Color.displayInk).accessibilityHidden(true)
    }
    .ignoresSafeArea()
  }
}

struct LaunchView: View {
  @State private var waiting = false

  var body: some View {
    WorkCover()
      .overlay {
        if waiting {
          ProgressView("Opening Maple Work").offset(y: 84)
        }
      }
      .task {
        // Keep a quick restore from flashing a spinner.
        try? await Task.sleep(for: .milliseconds(350))
        if !Task.isCancelled { waiting = true }
      }
  }
}

private struct PrivacyCover: ViewModifier {
  @Environment(\.scenePhase) private var phase

  func body(content: Content) -> some View {
    content.accessibilityHidden(phase != .active)
      .overlay {
        if phase != .active {
          WorkCover()
        }
      }
  }
}

extension View {
  func privateWhenInactive() -> some View { modifier(PrivacyCover()) }
}
