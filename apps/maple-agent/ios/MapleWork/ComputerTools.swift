import SwiftUI

/// Device prerequisites and interactive sign-in stay on the execution
/// computer. The host returns the effective settings after every change.
struct ComputerTools: View {
  let state: WorkState
  let info: ComputerFeatures
  @Environment(WorkStore.self) private var store

  var body: some View {
    List {
      StatusMessage(state: state)
      if let peer = state.selected {
        Label {
          Text(verbatim: peer.name + " · " + peer.suffix)
        } icon: {
          Image(systemName: "desktopcomputer")
        }
      }
      Section {
        if let integrations = info.integrations {
          if integrations.isEmpty { Text("No integrations reported.") }
          switches(integrations)
        } else {
          Text("Integrations are unavailable on this computer.")
        }
      } header: {
        Text("Integrations")
      } footer: {
        Text(
          "Set up providers and grant system permissions on the computer. Enable agents here, then choose them in Task details. Computer use is a default for new tasks."
        )
      }
      Section {
        if let tools = info.tools {
          switches(tools)
        } else {
          Text("Update Maple Work on this computer to manage its tools.")
        }
      } header: {
        Text("Tools")
      } footer: {
        Text(
          "These switches apply to your tasks on this computer. Each task keeps its own permission mode."
        )
      }
      Button("Refresh", systemImage: "arrow.clockwise") {
        store.send(.features(action: .read), from: state)
      }
    }.workList().navigationTitle("Tools and integrations")
  }

  @ViewBuilder private func switches(_ rows: [ComputerSwitch]) -> some View {
    ForEach(rows, id: \.id) { item in
      Toggle(
        isOn: Binding(
          get: { item.enabled },
          set: { value in
            store.send(
              .features(action: .toggle(kind: item.kind, id: item.id, enabled: value)), from: state)
          })
      ) {
        VStack(alignment: .leading, spacing: 4) {
          item.title.font(.chrome(16, emphasis: true)).foregroundStyle(Color.heading)
          if let hint = item.hint {
            Text(hint).font(.footnote).foregroundStyle(Color.quietInk)
          }
        }
      }
      .disabled(item.availability != .ready && !item.enabled)
      .accessibilityIdentifier("computer-switch-" + item.id)
    }
  }
}

extension ComputerSwitch {
  fileprivate var title: Text {
    switch (kind, id) {
    case (.integration, "maple"): Text("Maple subagents")
    case (.integration, "cua-driver"): Text("Computer use")
    case (.tool, "shell"): Text("Shell")
    case (.tool, "read"): Text("Read files")
    case (.tool, "write"): Text("Write files")
    case (.tool, "edit"): Text("Edit files")
    case (.tool, "grep"): Text("Search file contents")
    case (.tool, "find"): Text("Find files")
    case (.tool, "ls"): Text("List folders")
    case (.tool, "read_image"): Text("Read images")
    case (.tool, "web"): Text("Web search and open links")
    case (.tool, "todo_write"): Text("Manage to-do lists")
    case (.tool, "request_user_input"): Text("Ask questions")
    case (.tool, "python"): Text("Python")
    default: Text(verbatim: name)
    }
  }
  fileprivate var hint: LocalizedStringKey? {
    switch availability {
    case .setup: "Finish setup on the computer"
    case .missing: "Not detected on this computer"
    case .unavailable: "Unavailable on this computer"
    case .ready:
      if let byDefault, enabled != byDefault {
        byDefault ? "On by default" : "Off by default"
      } else {
        nil
      }
    }
  }
}
