import AVFoundation
import Observation
import SwiftUI

enum VoicePreferences {
  static let options = speechOptions()
  static let voiceKey = "work.speech.voice"
  static let speedKey = "work.speech.speed"

  static var selected: String {
    let saved = UserDefaults.standard.string(forKey: voiceKey)
    return options.voices.first { $0.id == saved }?.id ?? options.defaultVoice
  }
  static var speed: Float {
    let saved = UserDefaults.standard.float(forKey: speedKey)
    return options.speeds.contains(saved) ? saved : options.defaultSpeed
  }
}

@MainActor @Observable
final class WorkVoice {
  enum Phase: Equatable {
    case idle, authorizing, recording, recorded, transcribing
    case loading(String)
    case playing(String)
    case paused(String)
  }
  private(set) var phase = Phase.idle
  private(set) var seconds = 0
  private(set) var availability: WorkCatalog?
  var problem: LocalizedStringKey?
  @ObservationIgnored private var operation: Task<Void, Never>?
  @ObservationIgnored private var owner: AccountServices?
  @ObservationIgnored private var recorder: AVAudioRecorder?
  @ObservationIgnored private var audioDirectory: URL?
  @ObservationIgnored private var player: AVAudioPlayer?
  @ObservationIgnored private var activeSession = false
  @ObservationIgnored private var generation = UUID()

  var dictating: Bool {
    switch phase {
    case .recording, .recorded, .authorizing, .transcribing: true
    default: false
    }
  }

  func connect(_ client: AccountServices?) async {
    disconnect()
    owner = client
    guard let client else { return }
    let capabilities = await client.workCatalog()
    guard !Task.isCancelled, owner === client else { return }
    availability = capabilities
  }

  func disconnect() {
    stop()
    owner = nil
    availability = nil
  }

  func stop() {
    generation = UUID()
    operation?.cancel()
    operation = nil
    owner?.cancelVoice()
    player?.stop()
    player = nil
    recorder?.stop()
    recorder = nil
    releaseSession()
    removeFile()
    seconds = 0
    phase = .idle
    problem = nil
  }

  private func releaseSession() {
    guard activeSession else { return }
    try? AVAudioSession.sharedInstance().setActive(false, options: .notifyOthersOnDeactivation)
    activeSession = false
  }

  private func removeFile() {
    if let folder = audioDirectory { try? FileManager.default.removeItem(at: folder) }
    audioDirectory = nil
  }

  private func fail(_ reason: LocalizedStringKey) {
    stop()
    problem = reason
  }

  func record() {
    guard owner != nil, availability?.transcription == true else { return }
    stop()
    let id = generation
    phase = .authorizing
    operation = Task {
      let granted = await AVAudioApplication.requestRecordPermission()
      guard !Task.isCancelled, id == generation else { return }
      guard granted else {
        fail("Allow microphone access in Settings to dictate a message.")
        return
      }
      do {
        let directory = try WorkFiles.directory()
        audioDirectory = directory
        let session = AVAudioSession.sharedInstance()
        try session.setCategory(.record, mode: .default)
        try session.setActive(true)
        activeSession = true
        let url = directory.appending(path: "recording.wav")
        let capture = try AVAudioRecorder(
          url: url,
          settings: [
            AVFormatIDKey: kAudioFormatLinearPCM,
            AVSampleRateKey: 16000.0,
            AVNumberOfChannelsKey: 1,
            AVLinearPCMBitDepthKey: 16,
            AVLinearPCMIsBigEndianKey: false,
            AVLinearPCMIsFloatKey: false,
          ])
        guard capture.prepareToRecord() else {
          fail("Couldn’t prepare the microphone.")
          return
        }
        try FileManager.default.setAttributes(
          [.protectionKey: FileProtectionType.complete], ofItemAtPath: url.path)
        guard capture.record(forDuration: 600) else {
          fail("Couldn’t start recording.")
          return
        }
        recorder = capture
        phase = .recording
        while !Task.isCancelled, id == generation {
          if !capture.isRecording {
            phase = .recorded
            releaseSession()
            return
          }
          seconds = Int(capture.currentTime)
          try await Task.sleep(for: .milliseconds(200))
        }
      } catch {
        if !Task.isCancelled && id == generation { fail("Couldn’t start recording.") }
      }
    }
  }

  func finish(_ insert: @escaping @MainActor (String) -> Void) {
    guard let owner, let recorder, phase == .recording || phase == .recorded else { return }
    let url = recorder.url
    operation?.cancel()
    recorder.stop()
    self.recorder = nil
    releaseSession()
    let id = generation
    phase = .transcribing
    operation = Task {
      let data = await Task.detached(priority: .userInitiated) { () -> Data? in
        guard let size = (try? url.resourceValues(forKeys: [.fileSizeKey]))?.fileSize,
          (8_000...19_265_536).contains(size)
        else { return nil }
        return try? Data(contentsOf: url)
      }.value
      guard !Task.isCancelled, id == generation else { return }
      removeFile()
      guard let data else {
        fail("Record a longer clip and try again.")
        return
      }
      let result = await owner.transcribe(wav: data)
      guard !Task.isCancelled, id == generation else { return }
      if case .transcript(let text) = result {
        stop()
        insert(text)
      } else {
        fail(result.message)
      }
    }
  }

  func speak(_ row: String, text: String) {
    guard let owner, availability?.speech == true, !dictating else { return }
    stop()
    let id = generation
    let voice = VoicePreferences.selected
    let speed = VoicePreferences.speed
    phase = .loading(row)
    operation = Task {
      let chunks = await Task.detached(priority: .userInitiated) { spokenChunks(markdown: text) }
        .value
      guard !Task.isCancelled, id == generation else { return }
      guard !chunks.isEmpty else {
        fail("There’s no text to read aloud.")
        return
      }
      @MainActor func fetch(_ index: Int) -> Task<VoiceReply, Never> {
        Task {
          guard !Task.isCancelled, id == generation else { return .cancelled }
          return await owner.speak(input: chunks[index], voice: voice, speed: speed)
        }
      }
      // Keep at most one extra chunk ready, like the desktop player.
      var next = fetch(0)
      defer { next.cancel() }
      for index in chunks.indices {
        phase = .loading(row)
        let result = await next.value
        guard !Task.isCancelled, id == generation else { return }
        guard case .clip(let data) = result else {
          fail(result.message)
          return
        }
        do {
          if !activeSession {
            let session = AVAudioSession.sharedInstance()
            try session.setCategory(.playback, mode: .spokenAudio)
            try session.setActive(true)
            activeSession = true
          }
          let clip = try AVAudioPlayer(data: data)
          player = clip
          guard clip.prepareToPlay(), clip.play() else {
            fail("Couldn’t play this response.")
            return
          }
          phase = .playing(row)
          if index + 1 < chunks.count { next = fetch(index + 1) }
          while clip.isPlaying || phase == .paused(row) {
            try await Task.sleep(for: .milliseconds(100))
            guard !Task.isCancelled, id == generation else { return }
          }
          player = nil
        } catch {
          if !Task.isCancelled, id == generation { fail("Couldn’t play this response.") }
          return
        }
      }
      if id == generation { stop() }
    }
  }

  func playPause() {
    switch phase {
    case .playing(let row):
      player?.pause()
      phase = .paused(row)
    case .paused(let row):
      if player?.play() == true { phase = .playing(row) } else { fail("Couldn’t resume playback.") }
    default: break
    }
  }
}

extension VoiceReply {
  fileprivate var message: LocalizedStringKey {
    switch self {
    case .plan: "Voice isn’t available on this plan."
    case .rateLimited: "Too many voice requests. Try again later."
    case .empty: "No speech detected. Try recording again."
    case .invalid: "Maple couldn’t process this audio. Try again."
    default: "Couldn’t reach Maple for voice. Try again."
    }
  }
}

struct VoiceBar: View {
  @Environment(WorkVoice.self) private var voice
  var body: some View {
    if let problem = voice.problem {
      HStack {
        Label(problem, systemImage: "exclamationmark.circle")
          .font(.footnote).foregroundStyle(Color.heading).accessibilityIdentifier("voice-error")
        Spacer()
        Button("Dismiss", systemImage: "xmark") { voice.problem = nil }.labelStyle(.iconOnly).tint(
          Color.quietInk
        ).frame(width: 44, height: 44)
      }
    }
    if !voice.dictating && voice.phase != .idle {
      HStack {
        if case .loading = voice.phase {
          ProgressView().controlSize(.small)
          Text("Preparing audio…").font(.footnote)
        } else {
          let paused = if case .paused = voice.phase { true } else { false }
          Button(paused ? "Resume" : "Pause", systemImage: paused ? "play.fill" : "pause.fill") {
            voice.playPause()
          }.accessibilityIdentifier("voice-play-pause")
            .frame(minHeight: 44)
        }
        Spacer()
        Button("Stop reading", systemImage: "stop.fill") { voice.stop() }
          .accessibilityIdentifier("stop-reading").frame(minHeight: 44)
      }.font(.chrome(14, emphasis: true)).tint(Color.heading)
        .padding(.horizontal, 14).background(Color.sidebar, in: RoundedRectangle(cornerRadius: 18))
    }
  }
}

struct DictationControls: View {
  let insert: @MainActor (String) -> Void
  @Environment(WorkVoice.self) private var voice
  var body: some View {
    HStack {
      switch voice.phase {
      case .recording, .recorded:
        if voice.phase == .recording {
          Image(systemName: "waveform").foregroundStyle(.workTint)
          Text(Duration.seconds(voice.seconds).formatted(.time(pattern: .minuteSecond)))
            .monospacedDigit().foregroundStyle(Color.heading).accessibilityIdentifier(
              "recording-time")
        } else {
          Text("Recording stopped")
        }
        Spacer()
        Button("Transcribe", systemImage: "checkmark") { voice.finish(insert) }
          .accessibilityIdentifier("finish-dictation")
      case .authorizing, .transcribing:
        ProgressView().controlSize(.small)
        Text(voice.phase == .transcribing ? "Transcribing…" : "Preparing microphone…")
        Spacer()
      default: EmptyView()
      }
      Button("Cancel", role: .cancel) { voice.stop() }
        .foregroundStyle(Color.quietInk).accessibilityIdentifier("cancel-dictation")
    }.font(.chrome(14, emphasis: true)).frame(minHeight: 44)
  }
}

struct VoiceLifetime: ViewModifier {
  let voice: WorkVoice
  let client: AccountServices?
  let target: WorkNavigation.Page?
  let editor: UInt64
  @Environment(\.scenePhase) private var phase

  func body(content: Content) -> some View {
    content
      .task(id: target) { await voice.connect(client) }
      .onChange(of: editor) { _, _ in if voice.dictating { voice.stop() } }
      .onChange(of: phase) { _, phase in
        if phase == .background || (phase == .inactive && voice.phase != .authorizing) {
          voice.stop()
        }
      }
      .onReceive(NotificationCenter.default.publisher(for: AVAudioSession.interruptionNotification))
    { notice in
      if notice.userInfo?[AVAudioSessionInterruptionTypeKey] as? UInt
        == AVAudioSession.InterruptionType.began.rawValue
      {
        voice.stop()
      }
    }
      .onReceive(NotificationCenter.default.publisher(for: AVAudioSession.routeChangeNotification))
    { notice in
      if notice.userInfo?[AVAudioSessionRouteChangeReasonKey] as? UInt
        == AVAudioSession.RouteChangeReason.oldDeviceUnavailable.rawValue
      {
        voice.stop()
      }
    }
      .onDisappear { voice.disconnect() }
  }
}
