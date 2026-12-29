import SwiftUI

struct StatusMessage: View {
  let state: WorkState
  @Environment(WorkStore.self) private var store

  private func message(_ issue: Issue) -> LocalizedStringKey {
    guard state.phone != nil else { return issue.label }
    switch issue {
    case .storage: return "Couldn’t access chat history on this device."
    case .remote(.changed): return "This chat changed. Try again."
    default: return issue.label
    }
  }

  var body: some View {
    if let issue = state.issue {
      Label {
        Text(message(issue)).fixedSize(horizontal: false, vertical: true)
      } icon: {
        Image(systemName: "exclamationmark.circle.fill").foregroundStyle(.workTint)
      }
      .font(.subheadline).foregroundStyle(Color.heading)
      .accessibilityIdentifier("work-issue")
    }
    if state.preferencesUnsaved {
      Label(
        "Changes to drafts and preferences couldn’t be saved on this device.",
        systemImage: "externaldrive.badge.exclamationmark"
      ).font(.footnote).foregroundStyle(.secondary)
    }
    if state.unresolved {
      VStack(alignment: .leading, spacing: 8) {
        Label(
          "Delivery is uncertain. Check the original message before sending again.",
          systemImage: "exclamationmark.triangle")
        Button("Check delivery") { store.send(.checkDelivery, from: state) }
          .buttonStyle(.bordered).disabled(state.busy)
      }
      .font(.subheadline)
    } else if state.issue == nil, let notice = state.notice,
      notice != .cancelled || state.chat?.run != nil, let copy = notice.label
    {
      Text(copy).font(.footnote).foregroundStyle(.secondary)
        .accessibilityIdentifier("work-notice")
    }
  }
}

extension Issue {
  var label: LocalizedStringKey {
    switch self {
    case .configuration: "This build is misconfigured. Install the latest build and try again."
    case .required: "Enter your email and password."
    case .credentials: "Check your email and password and try again."
    case .newPassword: "Use a password with 8 to 64 characters."
    case .passwordMismatch: "The passwords don’t match."
    case .registration: "Couldn’t create this account. Check your email address or try signing in."
    case .browser: "Browser sign-in didn’t finish. Try again."
    case .unavailable: "Couldn’t reach Maple. Try again."
    case .rateLimited: "Too many attempts. Wait a minute and try again."
    case .identity: "Couldn’t verify this account. Sign in again."
    case .localSignOut: "Signed out here. The server couldn’t confirm sign-out."
    case .expired: "Your session expired. Sign in again."
    case .verifyEmail: "Verify your email to connect a computer."
    case .plan: "Remote access requires a paid Maple plan."
    case .eligibilityUnavailable: "Maple couldn’t check your plan. Try again in a moment."
    case .invalidListing: "Couldn’t verify the computer list."
    case .locked: "Unlock this device and try again."
    case .storage: "Couldn’t access the Keychain on this device."
    case .clearFailed: "Couldn’t remove your account. Unlock this device and retry sign-out."
    case .saveFailed: "Couldn’t save the session. Sign in again."
    case .remote(let problem): problem.label
    }
  }
}

extension Problem {
  var label: LocalizedStringKey {
    switch self {
    case .offline: "Lost contact with this computer. Check that Maple Work is running."
    case .revoked: "This pairing is no longer valid. Forget the computer here and pair again."
    case .incompatible: "Update Maple Work on this computer to use these controls."
    case .invalid: "Couldn’t read the response from this computer."
    case .needWindow: "Create a pairing code on the computer and enter it before it expires."
    case .invalidCode: "Check the eight characters in the pairing code."
    case .freshCode: "Create a new code on the computer and try again."
    case .pending: "Choose Finish pairing to confirm the connection."
    case .changed: "The task changed. Review it again."
    case .refused: "The computer declined this action."
    case .noModel: "No compatible model is available on this computer."
    case .pendingSend: "Check the original delivery before sending another message."
    case .cannotSend: "Answer any open questions before sending a message."
    case .foldersUnsupported: "Update Maple Work on this computer to browse or create projects."
    case .commandFiles: "Remove attachments before using a slash command."
    case .compactFailed: "Couldn’t confirm compaction. The task may be too short or still working."
    case .filesUnsupported: "Update Maple Work on the computer to open project files."
    case .unsupportedCommand:
      "This command isn’t available here. Check Commands or open the task on desktop."
    }
  }
}

extension Notice {
  var label: LocalizedStringKey? {
    switch self {
    case .sent, .queued, .steered, .removed, .answered, .updated: nil
    case .pending: "Delivery is uncertain."
    case .changed: "The task changed. Review it again."
    case .defaultUnavailable: "Task created. Couldn’t confirm the new default model."
    case .notSent: "Message wasn’t sent."
    case .interrupted: "Delivery was interrupted. Check the conversation before sending again."
    case .refused: "The computer declined this action."
    case .cancelled: "Stop requested."
    case .requestClosed: "Request closed on another device."
    }
  }
}

extension Access {
  var label: LocalizedStringKey {
    switch self {
    case .readOnly: "Read only"
    case .auto: "Auto"
    case .fullAccess: "Full access"
    }
  }

  var icon: String {
    switch self {
    case .readOnly: "eye"
    case .auto: "shield.lefthalf.filled"
    case .fullAccess: "lock.open"
    }
  }
}
