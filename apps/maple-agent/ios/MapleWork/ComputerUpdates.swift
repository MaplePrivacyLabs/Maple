import SwiftUI

struct ComputerUpdates: View {
  let state: WorkState
  let info: UpdateInfo
  @Environment(WorkStore.self) private var store
  @State private var proposed: String?
  @State private var inspected: String?

  var body: some View {
    List {
      StatusMessage(state: state)
      Section {
        Label {
          Text(verbatim: state.selected?.name ?? "")
        } icon: {
          Image(systemName: "desktopcomputer")
        }
        LabeledContent("Maple Work", value: info.version)
        if let build = info.build { LabeledContent("Build", value: build) }
        LabeledContent("Platform", value: info.platform)
        LabeledContent("Source", value: String(info.source.prefix(12))).monospacedDigit()
        LabeledContent(LocalDevice.label, value: info.controller)
      } footer: {
        if info.version != "unknown" && info.version != info.controller
          && info.offered != info.controller
        {
          Text("The computer and this device run different versions of Maple Work.")
        }
      }
      Section {
        if info.stale && state.busy {
          ProgressView("Contacting computer…")
        } else {
          Text(info.state.label).font(.chrome(17, emphasis: true)).accessibilityIdentifier(
            "computer-update-state")
        }
        if let version = info.offered {
          LabeledContent("Offered version", value: version)
          if let build = info.offeredBuild { LabeledContent("Build", value: build) }
          if let source = info.offeredSource {
            LabeledContent("Source", value: String(source.prefix(12)))
          }
        }
        if info.stale && !state.busy {
          Text("This is an earlier status. Check again before updating.").foregroundStyle(
            .secondary)
        }
        if let outcome = info.outcome, !info.stale {
          if let version = info.requested {
            LabeledContent("Requested version", value: version)
          }
          Text(outcome.label).accessibilityIdentifier("update-outcome")
          if let token = info.acknowledge {
            Button("I checked this computer") { inspected = token }
          }
        } else if let block = info.blocked, info.confirmation == nil {
          Text(block.label).foregroundStyle(.secondary)
        } else if !info.canUpdate {
          Text("Update locally on this computer. This version cannot install updates remotely.")
        }
        if let token = info.confirmation, let version = info.offered {
          Button("Update to \(version)…") { proposed = token }
            .disabled(state.unresolved).accessibilityIdentifier("propose-install")
        }
        Button("Check again", systemImage: "arrow.clockwise") {
          send(.status)
        }.accessibilityIdentifier("read-update-status")
      } header: {
        Text("Reported status")
      } footer: {
        Text(
          "Check again reads the computer’s last status. After a restart, reconnect and return here to check the result."
        )
      }
      if info.canCheck {
        Section {
          Button("Check for updates", systemImage: "arrow.down.circle") { send(.check) }
            .accessibilityIdentifier("refresh-computer-update")
        } footer: {
          Text(
            "Ask the computer to check for a new release. Its automatic download settings still apply. Installation requires separate confirmation."
          )
        }
      } else {
        Text("Check for new releases directly on this computer.")
      }
    }
    .workList().navigationTitle("Computer updates")
    .alert(
      "Update the remote computer?",
      isPresented: Binding(get: { proposed != nil }, set: { if !$0 { proposed = nil } }),
      presenting: proposed
    ) { token in
      Button("Cancel", role: .cancel) {}
      Button("Update and restart", role: .destructive) {
        send(.install(token: token, confirmed: true))
      }
    } message: { _ in
      Text(
        "Updating \(state.selected?.name ?? "") to \(info.offered ?? "") (build \(info.offeredBuild ?? "")) stops work and remote access. This device will stay on \(info.controller). Different versions may affect compatibility with your computers. This feature is experimental. Continue only if you can reach the computer directly for repair."
      )
    }
    .alert(
      "Clear the unconfirmed result?",
      isPresented: Binding(get: { inspected != nil }, set: { if !$0 { inspected = nil } }),
      presenting: inspected
    ) { token in
      Button("Cancel", role: .cancel) {}
      Button("Clear result", role: .destructive) {
        send(.acknowledge(token: token, checkedComputer: true))
      }
    } message: { _ in
      Text(
        "Only clear this after verifying on the computer that installation has finished or never started. Clearing cannot stop an update."
      )
    }
    .task(id: info.watch) {
      guard info.watch else { return }
      // Read status only. The signed-feed check and install always require taps.
      try? await Task.sleep(for: .seconds(5))
      guard !Task.isCancelled, let current = store.state, !current.busy,
        current.selected?.endpoint == state.selected?.endpoint,
        case .maintenance(let latest) = current.panel, latest.details().watch
      else { return }
      store.send(.maintenance(action: .status), from: current)
    }
  }

  private func send(_ action: UpdateAction) {
    store.send(.maintenance(action: action), from: state)
  }
}

extension HostUpdateState {
  fileprivate var label: LocalizedStringKey {
    switch self {
    case .disabled: "Updates disabled"
    case .idle: "No recent check"
    case .checking: "Checking for updates…"
    case .current: "Up to date"
    case .available: "Update available"
    case .downloading: "Downloading…"
    case .ready: "Ready to install"
    case .installing: "Installing…"
    case .restartRequired: "Restart required"
    case .error: "Update check failed"
    case .unknown: "Status unavailable"
    }
  }
}

extension UpdateBlock {
  fileprivate var label: LocalizedStringKey {
    switch self {
    case .password: "Password-protected computers must be updated locally."
    case .unsupported: "This installation doesn’t support remote updates."
    case .disabled: "Updates are disabled on this computer."
    case .notReady: "The update isn’t ready yet."
    case .busy: "The computer is busy. Check again later."
    case .desktop: "Open Maple Work on this computer to manage updates."
    case .coordinator: "The computer’s updater is unavailable."
    case .pairing: "Confirm pairing again on this computer."
    case .other: "Check the updater on this computer."
    }
  }
}

extension InstallOutcome {
  fileprivate var label: LocalizedStringKey {
    switch self {
    case .accepted: "The computer accepted the request. Waiting for the result."
    case .installing: "The computer is installing the update."
    case .succeeded: "The computer confirmed this update succeeded."
    case .failed: "The computer reported this update failed."
    case .unconfirmed:
      "We couldn’t confirm this request. Check again or inspect the computer directly before trying another update."
    case .refused: "The computer declined the request. Check again before trying another update."
    case .needsDownload: "Download this update on the computer first."
    case .offerChanged: "The update changed. Check again to review the current offer."
    case .storageUnavailable: "Unlock this device to check for pending update requests."
    }
  }
}
