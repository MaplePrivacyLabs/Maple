import SwiftUI

struct ProjectFolders: View {
  let state: WorkState
  let page: DirectoryPage
  @Environment(WorkStore.self) private var store
  @State private var creating = false
  @State private var folder = ""
  var body: some View {
    List {
      StatusMessage(state: state)
      Section {
        Text(verbatim: page.path).font(.workMono).textSelection(.enabled)
        Button("Use this folder", systemImage: "folder.badge.checkmark") {
          store.send(.folder(action: .review), from: state)
        }.accessibilityIdentifier("review-folder")
        if page.hasParent {
          Button("Parent folder", systemImage: "arrow.turn.up.left") {
            store.send(.folder(action: .parent), from: state)
          }.accessibilityIdentifier("parent-folder")
        }
      } header: {
        if let name = state.selected?.name { Text(verbatim: name) }
      }
      Section {
        Button("Create folder", systemImage: "folder.badge.plus") {
          folder = ""
          creating = true
        }.accessibilityIdentifier("create-folder")
        Toggle(
          "Show hidden folders",
          isOn: Binding(
            get: { page.hidden },
            set: { next in
              store.send(.folder(action: .hidden(value: next)), from: state)
            }))
      }
      Section("Folders") {
        if page.contents.isEmpty { Text("No folders here").foregroundStyle(.secondary) }
        ForEach(page.contents, id: \.path) { entry in
          Button {
            store.send(.folder(action: .enter(path: entry.path)), from: state)
          } label: {
            HStack {
              Image(systemName: "folder")
              Text(verbatim: entry.name).foregroundStyle(.primary)
              Spacer()
              Image(systemName: "chevron.right").font(.caption).foregroundStyle(.tertiary)
            }.padding(.vertical, 3)
          }.accessibilityIdentifier("open-folder")
        }
        if page.more {
          Button("More folders") { store.send(.folder(action: .more), from: state) }
        }
      }
    }.workList().id(page.path).navigationTitle("Browse folders")
      .alert("Create folder", isPresented: $creating) {
        TextField("Folder name", text: $folder).autocorrectionDisabled()
        Button("Cancel", role: .cancel) {}
        Button("Create") { store.send(.folder(action: .create(name: folder)), from: state) }
          .disabled(folder.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
      } message: {
        Text(verbatim: page.path)
      }
  }
}

struct ProjectTrustView: View {
  let state: WorkState
  let info: TrustInfo
  @Environment(WorkStore.self) private var store
  @State private var confirm = false
  var body: some View {
    List {
      StatusMessage(state: state)
      Section {
        if let name = state.selected?.name {
          Label {
            nameText(name)
          } icon: {
            Image(systemName: "desktopcomputer")
          }
        }
        Text(verbatim: info.path).font(.workMono).textSelection(.enabled)
        if let trusted = info.trusted {
          if trusted {
            Label("Trusted", systemImage: "checkmark.circle.fill").foregroundStyle(Color.ink)
          } else {
            Label("Restricted", systemImage: "lock.fill")
          }
        } else {
          Label("No decision yet", systemImage: "lock")
        }
      } header: {
        Text("Project on computer")
      }
      Section {
        if info.features.isEmpty {
          Text("No protected project resources reported.").foregroundStyle(.secondary)
        }
        ForEach(info.features, id: \.self) { feature in
          switch feature {
          case "skills": Label("Project skills", systemImage: "command")
          case "prompt_templates": Label("Prompt templates", systemImage: "text.page")
          case "system_prompt": Label("Project system prompt", systemImage: "text.badge.checkmark")
          default: Text(verbatim: feature)
          }
        }
      } header: {
        Text("Resources available with trust")
      } footer: {
        Text(
          "Project instructions can influence the agent. Only trust folders from sources you know. Trust applies to this project on the computer. Task permissions are separate."
        )
      }
      if info.available {
        if info.trusted != true {
          Button("Trust project") { confirm = true }
            .accessibilityIdentifier("grant-trust")
        }
        if info.trusted != false {
          Button("Keep restricted") {
            store.send(.setTrust(path: info.path, trusted: false), from: state)
          }
          .accessibilityIdentifier("restrict-project")
        }
      } else {
        Text("Project trust is unavailable on this computer.").foregroundStyle(.secondary)
      }
      if info.selecting {
        Button("Choose model for new task", systemImage: "plus.bubble") {
          store.send(.folder(action: .choose), from: state)
        }.accessibilityIdentifier("use-project")
      } else {
        Button("View commands", systemImage: "command") { store.send(.commands, from: state) }
          .accessibilityIdentifier("trusted-commands")
      }
    }
    .workList().navigationTitle("Project trust")
    .alert("Trust project instructions?", isPresented: $confirm) {
      Button("Cancel", role: .cancel) {}
      Button("Trust") { store.send(.setTrust(path: info.path, trusted: true), from: state) }
    } message: {
      Text(verbatim: info.path)
    }
  }
  private func nameText(_ name: String) -> some View {
    Text(verbatim: name).font(.chrome(17, emphasis: true))
  }
}
