import SwiftUI

struct PhonePrivacy: View {
  var body: some View {
    VStack(spacing: 4) {
      HStack(alignment: .firstTextBaseline, spacing: 5) {
        Image(systemName: "lock").accessibilityHidden(true)
        Text("Chat history stays on this iPhone.")
      }
      Text("Models run through Maple. Web lookups use Exa.")
    }
    .font(.footnote).foregroundStyle(Color.quietInk)
    .frame(maxWidth: .infinity).multilineTextAlignment(.center)
    .fixedSize(horizontal: false, vertical: true)
    .accessibilityElement(children: .combine)
  }
}

struct RemoteComputersButton: View {
  let state: WorkState
  var manage = false
  @Environment(WorkStore.self) private var store

  var body: some View {
    Button {
      store.send(.computers, from: state)
    } label: {
      Group {
        if manage {
          Label("Manage computers", systemImage: "slider.horizontal.3")
        } else {
          Label("Remote computers", systemImage: "desktopcomputer")
        }
      }.frame(minHeight: 44).contentShape(Rectangle())
    }
    .disabled(state.busy).accessibilityIdentifier("remote-computers")
  }
}

struct NewChatButton: View {
  let state: WorkState
  @Environment(WorkStore.self) private var store

  var body: some View {
    Button("New chat", systemImage: "square.and.pencil") {
      store.send(.newPhoneChat, from: state)
    }
    .tint(Color.ink).disabled(state.busy).accessibilityIdentifier("new-phone-chat")
  }
}

struct PhoneSettingsButton: View {
  let state: WorkState
  @Binding var settings: Bool

  var body: some View {
    Button("Settings", systemImage: "gearshape") { settings = true }
      .tint(Color.ink).disabled(state.account?.services == nil)
      .accessibilityIdentifier("settings")
  }
}

/// Only deliberate taps restart a turn. A storage retry never resends a prompt.
struct PhoneNoticeBar: View {
  let state: WorkState
  let notice: PhoneNotice
  @Environment(WorkStore.self) private var store
  @Environment(\.dynamicTypeSize) private var typeSize

  private var message: LocalizedStringKey {
    switch notice {
    case .interrupted: "Reply interrupted"
    case .failed: "Maple couldn’t finish the reply."
    case .unsaved: "This chat couldn’t be saved."
    case .offline: "Couldn’t load models."
    case .files: "Couldn’t add the selection. Check the format, names and sizes."
    case .limit: "This message is too long. Shorten it and try again."
    }
  }

  var body: some View {
    let layout =
      typeSize.isAccessibilitySize
      ? AnyLayout(VStackLayout(alignment: .leading, spacing: 6))
      : AnyLayout(HStackLayout(spacing: 8))
    layout {
      Label(
        message,
        systemImage: notice == .interrupted ? "pause.circle" : "exclamationmark.circle"
      )
      .font(.subheadline).foregroundStyle(Color.ink)
      .frame(maxWidth: .infinity, alignment: .leading)
      .fixedSize(horizontal: false, vertical: true)
      .accessibilityIdentifier("phone-notice")
      Group {
        switch notice {
        case .interrupted, .failed:
          Button("Continue") { store.send(.continuePhone, from: state) }
            .disabled(state.chat?.canSend != true)
            .accessibilityIdentifier("continue-phone")
        case .unsaved:
          Button("Try again") { store.send(.retryPhoneSave, from: state) }
            .accessibilityIdentifier("retry-phone-save")
        case .offline:
          Button("Try again") { store.send(.refresh, from: state) }
            .accessibilityIdentifier("retry-phone-models")
        case .files, .limit: EmptyView()
        }
      }
      .buttonStyle(.bordered).buttonBorderShape(.capsule)
      .font(.chrome(15, emphasis: true)).frame(minHeight: 44)
      .disabled(state.busy)
    }
    .padding(.horizontal, 6)
  }
}
