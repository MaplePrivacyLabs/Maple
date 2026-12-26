import SwiftUI

enum PhoneAppearance: String, CaseIterable {
  case system, light, dark
  var scheme: ColorScheme? {
    switch self {
    case .system: nil
    case .light: .light
    case .dark: .dark
    }
  }
  var label: LocalizedStringKey {
    switch self {
    case .system: "System"
    case .light: "Light"
    case .dark: "Dark"
    }
  }
}

enum WorkLanguage: String, CaseIterable {
  case system, en, es, de, ko
  var label: LocalizedStringKey {
    switch self {
    case .system: "System"
    case .en: "English"
    case .es: "Español"
    case .de: "Deutsch"
    case .ko: "한국어"
    }
  }
  var locale: Locale {
    self == .system ? .autoupdatingCurrent : Locale(identifier: rawValue)
  }
}

enum PhonePreferences {
  static let languageKey = "work.ui.language"
  static let appearanceKey = "work.ui.appearance"
  static let summariesKey = "work.ui.summaries"
}

struct WorkLanguagePicker: View {
  @AppStorage(PhonePreferences.languageKey) private var language = WorkLanguage.system

  var body: some View {
    Picker(selection: $language) {
      ForEach(WorkLanguage.allCases, id: \.self) { item in
        Text(item.label).tag(item)
      }
    } label: {
      PreferenceLabel(title: "Language", icon: "globe")
    }.accessibilityIdentifier("language")
  }
}

struct WorkSettings: View {
  let state: WorkState
  let account: AccountServices
  @Environment(WorkStore.self) private var store
  @Environment(\.dismiss) private var dismiss
  @AppStorage(PhonePreferences.languageKey) private var language = WorkLanguage.system
  @AppStorage(PhonePreferences.appearanceKey) private var appearance = PhoneAppearance.system
  @AppStorage(PhonePreferences.summariesKey) private var summaries = true
  @State private var signOut = false

  var body: some View {
    NavigationStack {
      Form {
        Section {
          NavigationLink {
            AccountSettings(service: account)
          } label: {
            PreferenceLabel(title: "Account", icon: "person.crop.circle")
          }.accessibilityIdentifier("account-settings")
          NavigationLink {
            SessionsSettings(service: account)
          } label: {
            PreferenceLabel(title: "Signed-in devices", icon: "laptopcomputer.and.iphone")
          }.accessibilityIdentifier("device-settings")
          NavigationLink {
            UsageSettings(service: account)
          } label: {
            PreferenceLabel(title: "Usage and billing", icon: "chart.bar")
          }.accessibilityIdentifier("usage-settings")
        }
        Section {
          Picker(selection: $appearance) {
            ForEach(PhoneAppearance.allCases, id: \.self) { item in
              Text(item.label).tag(item)
            }
          } label: {
            PreferenceLabel(title: "Appearance", icon: "circle.lefthalf.filled")
          }.accessibilityIdentifier("appearance")
          WorkLanguagePicker()
          NavigationLink {
            SpeechSettings(service: account)
          } label: {
            PreferenceLabel(title: "Voice", icon: "waveform")
          }.accessibilityIdentifier("voice-settings")
          if state.phone == nil {
            Toggle(isOn: $summaries) {
              PreferenceLabel(title: "Summarize steps", icon: "text.justify.leading")
            }.accessibilityIdentifier("step-summaries")
          }
        } header: {
          Text("This iPhone")
        } footer: {
          if state.phone == nil {
            Text(
              "Summarizing the latest turn can use extra tokens on the computer. Saved summaries stay visible."
            )
          }
        }
        Section {
          Button("Sign out", role: .destructive) { signOut = true }
            .disabled(state.busy).accessibilityIdentifier("sign-out")
        } footer: {
          Text(
            WorkBuild.packagedDev
              ? "Maple Work Dev" : (state.devRelay ? "Dev relay" : "Local server"))
        }
      }
      .workList().navigationTitle("Settings")
      .navigationBarTitleDisplayMode(.inline)
      .toolbar {
        ToolbarItem(placement: .confirmationAction) {
          Button("Done") { dismiss() }.accessibilityIdentifier("settings-done")
        }
      }
      .alert("Sign out of Maple Work?", isPresented: $signOut) {
        Button("Cancel", role: .cancel) {}
        Button("Sign out", role: .destructive) { store.send(.signOut, from: state) }
          .accessibilityIdentifier("confirm-sign-out")
      } message: {
        Text("Unsent drafts will be cleared. Your paired computers stay saved for this account.")
        Text("Chat history stays on this iPhone.")
      }
    }
    .id(language)
    .preferredColorScheme(appearance.scheme)
    .environment(\.locale, language.locale)
  }
}

private struct SpeechSettings: View {
  let service: AccountServices
  @AppStorage(VoicePreferences.voiceKey) private var voice = VoicePreferences.options.defaultVoice
  @AppStorage(VoicePreferences.speedKey) private var speed = Double(
    VoicePreferences.options.defaultSpeed)
  @State private var availability: WorkCatalog?
  @State private var loading = true
  var body: some View {
    Form {
      Section {
        Picker("Reading voice", selection: $voice) {
          ForEach(VoicePreferences.options.voices, id: \.id) { item in
            Text(LocalizedStringKey(item.label)).tag(item.id)
          }
        }.pickerStyle(.navigationLink).accessibilityIdentifier("voice-list")
        Picker("Speed", selection: $speed) {
          ForEach(VoicePreferences.options.speeds, id: \.self) { value in
            Text("\(value,format:.number.precision(.fractionLength(0...1)))×").tag(Double(value))
          }
        }.accessibilityIdentifier("voice-speed")
      } header: {
        Text("Read aloud")
      } footer: {
        Text(
          "Maple reads replies aloud using this voice and speed on your iPhone. Code blocks are skipped."
        )
      }
      Section {
        if let status = availability {
          LabeledContent("Dictation") {
            if status.transcription { Text("Available") } else { Text("Unavailable") }
          }
          LabeledContent("Read aloud") {
            if status.speech { Text("Available") } else { Text("Unavailable") }
          }
        } else if loading {
          ProgressView("Checking availability…")
        } else {
          Button("Check availability") { Task { await load() } }
        }
      } header: {
        Text("Your account")
      } footer: {
        Text(
          "Record a message and tap Transcribe to send the audio to Maple. You can edit the draft before sending it."
        )
      }
    }
    .workList().navigationTitle("Voice")
    .task { await load() }
  }

  private func load() async {
    loading = true
    availability = await service.workCatalog()
    loading = false
  }
}

private struct PreferenceLabel: View {
  let title: LocalizedStringKey
  let icon: String
  var body: some View {
    Label {
      Text(title).font(.chrome(16, emphasis: true)).foregroundStyle(Color.heading)
    } icon: {
      Image(systemName: icon).font(.body).foregroundStyle(Color.displayInk)
        .frame(width: 28, height: 28)
    }.padding(.vertical, 3)
  }
}
