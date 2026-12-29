import SwiftUI

struct WorkPanel: ViewModifier {
  let state: WorkState
  let enabled: Bool
  @Environment(WorkStore.self) private var store

  func body(content: Content) -> some View {
    content.sheet(
      isPresented: Binding(
        get: { enabled && state.panel != nil },
        set: { if !$0 && enabled && state.panel != nil { store.send(.dismissPanel, from: state) } }
      )
    ) {
      CurrentWork { current in
        NavigationStack {
          Group {
            switch current.panel {
            case .maintenance(let snapshot):
              ComputerUpdates(state: current, info: snapshot.details())
            case .features(let info): ComputerTools(state: current, info: info)
            case .side(let turns): SideConversation(state: current, turns: turns)
            case .commands(let choices): TaskCommands(state: current, choices: choices)
            case .agents: AgentList(state: current)
            case .fullOutput(let reader): FullOutput(reader: reader)
            case .previewTool(let report): ToolDetails(report: report)
            case .folders(let page): ProjectFolders(state: current, page: page)
            case .trust(let info): ProjectTrustView(state: current, info: info)
            case .phoneFiles:
              if let chat = current.chat, let phone = current.phone {
                PhoneFileList(state: current, chat: chat, files: phone.documents)
              }
            case .preview(let stream): FilePreview(stream: stream, local: current.phone != nil)
            case .models(let project, let choices, let saved):
              ModelPicker(state: current, project: project, choices: choices, saved: saved)
            case .details(let info):
              InspectionView(state: current, info: info)
            case nil: EmptyView()
            }
          }
          .disabled(current.busy)
          .navigationBarTitleDisplayMode(.inline)
          .toolbar {
            if current.phone != nil, case .preview = current.panel, let chat = current.chat {
              ToolbarItem(placement: .navigation) {
                Button("Files", systemImage: "folder") {
                  store.send(.phoneFiles(chat: chat.id), from: current)
                }.disabled(current.busy).accessibilityIdentifier("phone-back-to-files")
              }
            }
            ToolbarItem(placement: .confirmationAction) {
              Button("Done") { store.send(.dismissPanel, from: current) }.disabled(current.busy)
            }
          }
        }
        .interactiveDismissDisabled(current.busy)
      }
      .privateWhenInactive()
    }
  }
}

private struct ModelPicker: View {
  let state: WorkState
  let project: String?
  let choices: [String]
  let saved: String?
  @Environment(WorkStore.self) private var store
  @State private var search = ""
  @Environment(\.workNames) private var names

  private var results: [String] {
    let ordered = (saved.map { [$0] } ?? []) + choices.filter { $0 != saved }
    if search.isEmpty { return ordered }
    return ordered.filter { id in
      id.localizedCaseInsensitiveContains(search)
        || names[id]?.localizedCaseInsensitiveContains(search) == true
    }
  }

  var body: some View {
    List {
      Section {
        ForEach(results, id: \.self) { model in
          Button {
            store.send(.pickModel(model: model), from: state)
          } label: {
            HStack {
              ModelName(model: model)
              Spacer()
              if model == saved && state.phone == nil {
                Label("Default", systemImage: "checkmark.circle.fill").font(.caption)
              } else if model == (state.chat?.nextModel ?? state.chat?.model) {
                Image(systemName: "checkmark").accessibilityLabel("Selected")
              }
            }.padding(.vertical, 5).frame(minHeight: 46).contentShape(Rectangle())
          }
          .accessibilityIdentifier("select-model")
        }
      } header: {
        if state.phone != nil
          || (project == nil && (!store.rows.isEmpty || state.chat?.earlier != false))
        {
          Text("Your selection applies to the next message you send.")
        } else {
          Text("Your choice becomes the default for new tasks on this computer.")
        }
      }
    }
    .workList()
    .searchable(text: $search, prompt: "Search models")
    .navigationTitle(project == nil ? "Change model" : "New task")
  }
}

private struct InspectionView: View {
  let state: WorkState
  let info: Inspection
  @Environment(WorkStore.self) private var store

  private func effort(_ level: String) -> Text {
    switch level {
    case "off": Text("Off")
    case "minimal": Text("Minimal")
    case "low": Text("Low")
    case "medium": Text("Medium")
    case "high": Text("High")
    case "xhigh": Text("Extra high")
    case "max": Text("Maximum")
    default: Text(verbatim: level)
    }
  }

  var body: some View {
    List {
      StatusMessage(state: state)
      Section("Model") {
        if let model = info.model { ModelName(model: model) }
        if let next = state.chat?.nextModel { LabeledContent("Next turn", value: next) }
        if state.chat?.canChooseModel == true {
          Button("Change model") { store.send(.chooseModel(project: nil), from: state) }
            .accessibilityIdentifier("change-model")
        }
        if let level = info.effort, !info.levels.isEmpty {
          Picker(
            "Thinking effort",
            selection: Binding(
              get: { level }, set: { store.send(.setEffort(level: $0), from: state) }
            )
          ) {
            ForEach(info.levels, id: \.self) { effort($0).tag($0) }
          }
          .accessibilityIdentifier("thinking-effort")
        }
      }
      Section("Context") {
        if let used = info.used, let capacity = info.capacity, capacity > 0 {
          ProgressView(value: min(Double(used) / Double(capacity), 1)) {
            Text("\(used) of \(capacity) tokens")
          }
        } else {
          Text("Unavailable").foregroundStyle(.secondary)
        }
      }
      Section("Subagents") {
        AgentRows(state: state)
      }
      IntegrationRows(state: state, items: info.integrations)
      Section("Project") {
        Button("Review project trust", systemImage: "folder.badge.questionmark") {
          store.send(.projectTrust, from: state)
        }
        .accessibilityIdentifier("trust-project")
        Button("Skills and commands", systemImage: "command") { store.send(.commands, from: state) }
          .accessibilityIdentifier("show-commands")
      }
      Button("Refresh details") { store.send(.inspect, from: state) }
    }.workList().navigationTitle("Task details")
  }
}

private struct ModelName: View {
  let model: String
  @Environment(\.workNames) private var names

  var body: some View {
    VStack(alignment: .leading, spacing: 5) {
      if let name = names[model], name != model {
        Text(verbatim: name).font(.chrome(16, emphasis: true)).foregroundStyle(Color.ink)
        Text(verbatim: model).font(.caption.monospaced()).foregroundStyle(Color.quietInk)
      } else {
        Text(verbatim: model).font(.chrome()).foregroundStyle(Color.ink)
      }
    }.multilineTextAlignment(.leading)
  }
}
