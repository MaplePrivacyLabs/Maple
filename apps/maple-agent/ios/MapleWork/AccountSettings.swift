import SwiftUI

extension AccountResult {
  var warning: LocalizedStringKey? {
    switch self {
    case .done: nil
    case .invalid: "Check the details and try again."
    case .currentPassword: "Check your current password."
    case .verify: "Sign in again to continue."
    case .changed: "Account details changed. Refresh and try again."
    case .rateLimited: "Too many requests. Try again later."
    case .unavailable: "Couldn’t reach Maple. Try again."
    case .unconfirmed: "Maple couldn’t confirm this change. Check your account before trying again."
    }
  }
}

struct SettingsProblem: View {
  let message: LocalizedStringKey
  let retry: () -> Void

  var body: some View {
    VStack(alignment: .leading, spacing: 10) {
      Label(message, systemImage: "exclamationmark.circle").font(.subheadline)
      Button("Try again", action: retry).buttonStyle(.bordered)
    }
  }
}

struct AccountSettings: View {
  let service: AccountServices
  @State private var profile: AccountProfile?
  @State private var loading = true
  @State private var reload = 0

  var body: some View {
    Form {
      if let profile {
        Section {
          if let name = profile.name, !name.isEmpty {
            LabeledContent("Name") { Text(verbatim: name) }
          }
          if let email = profile.email {
            LabeledContent("Email") { Text(verbatim: email).textSelection(.enabled) }
              .accessibilityIdentifier("account-email")
            LabeledContent("Email status") {
              if profile.verified {
                Label("Verified", systemImage: "checkmark.seal.fill").foregroundStyle(Color.ink)
              } else {
                Text("Unverified")
              }
            }
          }
          LabeledContent("Sign-in method") {
            switch profile.method {
            case .email: Text("Email")
            case .guest: Text("Anonymous")
            case .github: Text(verbatim: "GitHub")
            case .google: Text(verbatim: "Google")
            case .apple: Text(verbatim: "Apple")
            }
          }
          LabeledContent("Joined") {
            Text(Date(timeIntervalSince1970: TimeInterval(profile.joined)), style: .date)
          }
        }.privacySensitive()
        if !profile.verified && profile.email != nil {
          VerifyEmail(service: service) { reload += 1 }
        }
        if profile.password {
          NavigationLink("Change password") {
            ChangePassword(service: service)
          }.accessibilityIdentifier("password-settings")
        }
      } else if loading {
        ProgressView("Loading account…")
      } else {
        SettingsProblem(message: "Couldn’t load your account.") { reload += 1 }
      }
    }
    .workList().navigationTitle("Account")
    .refreshable { await load() }
    .task(id: reload) { await load() }
  }
  private func load() async {
    loading = true
    let result = await service.profile()
    guard !Task.isCancelled else { return }
    profile = result
    loading = false
  }
}

private struct VerifyEmail: View {
  let service: AccountServices
  let verified: () -> Void
  @State private var code = ""
  @State private var sending = false
  @State private var message: LocalizedStringKey?
  var body: some View {
    Section {
      SecureField("Verification code", text: $code)
        .textContentType(.oneTimeCode).textInputAutocapitalization(.never)
        .autocorrectionDisabled()
      Button("Verify email") { submit(resend: false) }
        .disabled(code.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
      Button("Send a new code") { submit(resend: true) }
      if sending { ProgressView() }
    } header: {
      Text("Verify email")
    } footer: {
      if let message { Text(message) }
    }
    .disabled(sending)
    .onDisappear { code = "" }
  }

  private func submit(resend: Bool) {
    guard !sending else { return }
    sending = true
    message = nil
    let input = code
    code = ""
    Task {
      let outcome =
        resend ? await service.sendVerification() : await service.verifyEmail(code: input)
      sending = false
      if let warning = outcome.warning {
        message = warning
      } else if resend {
        message = "Check your email for a new code."
      } else {
        verified()
      }
    }
  }
}

private struct ChangePassword: View {
  let service: AccountServices
  @State private var current = ""
  @State private var next = ""
  @State private var confirmation = ""
  @State private var saving = false
  @State private var message: LocalizedStringKey?
  @FocusState private var field: Entry?
  enum Entry { case current, new, confirm }

  private var problem: LocalizedStringKey? {
    if next.unicodeScalars.count < 8 { return "Use at least 8 characters." }
    if next == current { return "Choose a different password." }
    if !confirmation.isEmpty && confirmation != next { return "The new passwords don’t match." }
    return nil
  }

  var body: some View {
    Form {
      Section {
        SecureField("Current password", text: $current)
          .textContentType(.password)
          .focused($field, equals: .current)
          .submitLabel(.next).onSubmit { field = .new }
          .accessibilityIdentifier("current-password")
        SecureField("New password", text: $next)
          .textContentType(.newPassword)
          .focused($field, equals: .new)
          .submitLabel(.next).onSubmit { field = .confirm }
          .accessibilityIdentifier("new-password")
        SecureField("Confirm new password", text: $confirmation)
          .textContentType(.newPassword)
          .focused($field, equals: .confirm)
          .submitLabel(.done).onSubmit { field = nil }
          .accessibilityIdentifier("confirm-password")
      } footer: {
        if let problem { Text(problem) }
      }
      Section {
        Button("Save password", action: save)
          .disabled(current.isEmpty || problem != nil || confirmation.isEmpty)
          .accessibilityIdentifier("save-password")
        if saving { ProgressView("Saving…") }
      } footer: {
        if let message { Text(message) }
      }
    }
    .disabled(saving)
    .interactiveDismissDisabled(saving)
    .navigationBarBackButtonHidden(saving)
    .textInputAutocapitalization(.never)
    .autocorrectionDisabled()
    .privacySensitive()
    .workList().navigationTitle("Change password")
    .onDisappear(perform: clear)
  }

  private func clear() {
    current = ""
    next = ""
    confirmation = ""
    field = nil
  }

  private func save() {
    guard !saving, !current.isEmpty, problem == nil, !confirmation.isEmpty else { return }
    saving = true
    message = nil
    Task { [current, next, confirmation] in
      let result = await service.updatePassword(
        current: current, newPassword: next, confirmation: confirmation)
      saving = false
      message = result.warning ?? "Password updated."
    }
    clear()
  }
}
