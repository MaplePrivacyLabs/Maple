import SwiftUI

struct SessionsSettings: View {
  let service: AccountServices
  @State private var rows: [DeviceSession]?
  @State private var loading = true
  @State private var changing = false
  @State private var message: LocalizedStringKey?
  @State private var pending: Revocation?
  @State private var includeManaged = false
  @State private var retry = 0

  private enum Revocation {
    case device(DeviceSession)
    case others(Bool)

    var title: LocalizedStringKey {
      switch self {
      case .device(let item): item.managed ? "Sign out this managed host?" : "Sign out this device?"
      case .others(true): "Sign out all other devices and managed hosts?"
      case .others(false): "Sign out all other devices?"
      }
    }
    var label: LocalizedStringKey {
      switch self {
      case .device: "Sign out device"
      case .others: "Sign out others"
      }
    }
    var explanation: LocalizedStringKey {
      switch self {
      case .device(let item):
        if item.managed {
          "Work on this managed host may stop. It will need approval to connect again."
        } else {
          "The selected device will need to sign in again."
        }
      case .others(true):
        "Only this device will stay signed in. Work on managed hosts may stop."
      case .others(false):
        "This device and your managed hosts will stay signed in. All other devices will need to sign in again."
      }
    }
  }

  var body: some View {
    List {
      if changing { ProgressView("Signing out…") }
      if let message { Text(message).font(.subheadline) }
      if let rows {
        let active = rows.filter(\.active)
        let ended = rows.filter { !$0.active }
        Section("Active sessions") {
          if active.isEmpty { Text("No active devices reported.") }
          ForEach(active, id: \.key) { item in
            DeviceRow(item: item)
            if !item.current {
              Button("Sign out device", role: .destructive) { pending = .device(item) }
                .font(.subheadline)
                .accessibilityIdentifier("revoke-device")
                .accessibilityHint(Text(verbatim: item.name ?? item.client ?? ""))
            }
          }
        }
        if active.contains(where: { !$0.current }) {
          Section {
            if active.contains(where: { $0.managed }) {
              Toggle("Include managed hosts", isOn: $includeManaged)
            }
            Button("Sign out other devices", role: .destructive) {
              pending = .others(includeManaged)
            }
            .disabled(!active.contains(where: { !$0.current && (includeManaged || !$0.managed) }))
            .accessibilityIdentifier("revoke-others")
          } footer: {
            Text(
              "Signing out a device ends its Maple session. Computer pairings are managed separately."
            )
          }
        }
        if !ended.isEmpty {
          DisclosureGroup("Ended sessions") {
            ForEach(ended, id: \.key) { item in DeviceRow(item: item) }
          }
        }
      } else if loading {
        ProgressView("Loading devices…")
      } else {
        SettingsProblem(message: "Couldn’t load your devices.") { retry += 1 }
      }
    }
    .privacySensitive()
    .workList().navigationTitle("Signed-in devices")
    .disabled(changing || loading)
    .interactiveDismissDisabled(changing)
    .navigationBarBackButtonHidden(changing)
    .refreshable { await load() }
    .task(id: retry) { await load() }
    .alert(
      pending?.title ?? "Sign out?",
      isPresented: Binding(
        get: { pending != nil }, set: { if !$0 { pending = nil } }), presenting: pending
    ) { target in
      Button("Cancel", role: .cancel) {}
      Button(target.label, role: .destructive) { signOut(target) }
        .accessibilityIdentifier("confirm-revoke")
    } message: { target in
      if case .device(let item) = target, let name = item.name ?? item.client {
        Text(verbatim: name)
        Text(target.explanation)
      } else {
        Text(target.explanation)
      }
    }
  }

  private func load() async {
    loading = true
    let result = await service.sessions()
    guard !Task.isCancelled else { return }
    includeManaged = false
    rows = result
    loading = false
  }

  private func signOut(_ target: Revocation) {
    guard !loading, !changing else { return }
    changing = true
    message = nil
    Task {
      let result: AccountResult
      switch target {
      case .device(let item):
        result = await service.signOutDevice(device: item.key, confirmed: true)
      case .others(let managed):
        result = await service.signOutOtherDevices(includeManaged: managed, confirmed: true)
      }
      message = result.warning ?? "Signed out."
      await load()
      changing = false
    }
  }
}

private struct DeviceRow: View {
  let item: DeviceSession

  var body: some View {
    VStack(alignment: .leading, spacing: 6) {
      HStack {
        if item.current {
          Label(LocalDevice.label, systemImage: LocalDevice.symbol).accessibilityIdentifier(
            "current-device")
        } else if let name = item.name, !name.isEmpty {
          Text(verbatim: name)
        } else if item.managed {
          Text("Managed host")
        } else {
          Text("Maple session")
        }
      }.font(.chrome(17, emphasis: true)).foregroundStyle(Color.heading)
      if let client = item.client, !client.isEmpty { Text(verbatim: client).font(.subheadline) }
      Group {
        LabeledContent("Signed in") { stamp(item.signedIn) }
        LabeledContent("Last refreshed") { stamp(item.refreshed) }
        if let end = item.revoked {
          LabeledContent("Revoked") { stamp(end) }
        } else if item.active {
          LabeledContent("Expires") { stamp(item.expires) }
        } else {
          LabeledContent("Expired") { stamp(item.expires) }
        }
      }.font(.caption).foregroundStyle(Color.quietInk)
    }.padding(.vertical, 5)
  }

  private func stamp(_ value: Int64) -> some View {
    Text(
      Date(timeIntervalSince1970: TimeInterval(value)),
      format: .dateTime.year().month().day().hour().minute())
  }
}
