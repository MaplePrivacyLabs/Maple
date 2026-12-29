import SwiftUI

/// Keep useful secondary controls close to the composer while preserving
/// the same host targets when a sheet is on screen.
struct ConversationTools: View {
  let state: WorkState
  let chat: Chat
  @Environment(WorkStore.self) private var store

  var body: some View {
    HStack(spacing: 8) {
      if chat.compacting {
        ProgressView().controlSize(.small)
        Text("Compacting…").foregroundStyle(.secondary)
      }
      if let agents = chat.agents, !agents.isEmpty {
        Button {
          store.send(.agents, from: state)
        } label: {
          Label("\(agents.count) running", systemImage: "person.2.fill")
        }.frame(minHeight: 44).accessibilityIdentifier("show-agents")
      }
      if let phase = chat.aside {
        Button {
          store.send(.ask(question: ""), from: state)
        } label: {
          Label(
            "Side question", systemImage: phase == .streaming ? "ellipsis.bubble" : "bubble.left")
        }.frame(minHeight: 44).accessibilityIdentifier("reopen-aside")
      }
      Spacer(minLength: 0)
    }.font(.chrome(14, emphasis: true)).lineLimit(2).tint(Color.ink)
      .disabled(state.busy)
  }
}

struct AgentList: View {
  let state: WorkState
  @Environment(WorkStore.self) private var store
  var body: some View {
    List {
      StatusMessage(state: state)
      Section("Active on this computer") { AgentRows(state: state) }
      Button("Refresh") { store.send(.refresh, from: state) }
    }.workList().navigationTitle("Subagents")
  }
}

struct AgentRows: View {
  let state: WorkState
  @Environment(WorkStore.self) private var store
  @Environment(\.workNames) private var names
  @State private var stopping: ActiveAgent?

  var body: some View {
    if let children = state.chat?.agents {
      if children.isEmpty { Text("No subagents running").foregroundStyle(.secondary) }
      ForEach(children, id: \.id) { child in
        VStack(alignment: .leading, spacing: 7) {
          HStack {
            if let name = child.provider {
              Text(verbatim: name.capitalized).font(.chrome(16, emphasis: true)).lineLimit(2)
            }
            if child.background {
              Label("Background", systemImage: "moon").font(.caption).foregroundStyle(.secondary)
            }
            Spacer()
            if child.canStop {
              Button("Stop", role: .destructive) { stopping = child }
                .buttonStyle(.bordered).controlSize(.small)
                .accessibilityIdentifier("stop-child")
            }
          }
          if let model = child.model {
            Text(verbatim: names[model] ?? model).font(.caption).foregroundStyle(Color.quietInk)
          }
          Text(verbatim: child.task).font(.subheadline).textSelection(.enabled)
          HStack(spacing: 8) {
            ProgressView().controlSize(.small)
            if let tool = child.activity {
              Text(verbatim: tool).lineLimit(2)
            } else {
              Text("Working")
            }
            Spacer()
            Text("\(child.elapsedMs / 1000)s at last check").font(.caption2)
          }.font(.caption).foregroundStyle(.secondary)
        }.padding(.vertical, 3)
      }
      .confirmationDialog(
        "Stop this subagent?",
        isPresented: Binding(
          get: { stopping != nil && children.contains { $0.id == stopping?.id } },
          set: { if !$0 { stopping = nil } }
        ), titleVisibility: .visible, presenting: stopping
      ) { child in
        Button("Stop subagent", role: .destructive) {
          store.send(.stopChild(id: child.id), from: state)
        }
        Button("Cancel", role: .cancel) {}
      } message: { child in
        Text(verbatim: child.task)
      }
    } else {
      Text("Unavailable").foregroundStyle(.secondary)
    }
  }
}

struct IntegrationRows: View {
  let state: WorkState
  let items: [TaskSwitch]?
  @Environment(WorkStore.self) private var store
  var body: some View {
    Section {
      if let items {
        if items.isEmpty { Text("No integrations configured").foregroundStyle(.secondary) }
        ForEach([true, false], id: \.self) { agent in
          ForEach(items.filter { $0.agent == agent }, id: \.name) { item in
            Toggle(
              isOn: Binding(
                get: { item.enabled },
                set: { next in
                  store.send(
                    .toggleIntegration(name: item.name, agent: item.agent, enabled: next),
                    from: state)
                })
            ) {
              VStack(alignment: .leading, spacing: 5) {
                Label {
                  if !item.agent && item.name == "cua-driver" {
                    Text("Computer use")
                  } else if item.agent && item.name == "maple" {
                    Text("Maple subagents")
                  } else {
                    Text(verbatim: item.displayName)
                  }
                } icon: {
                  Image(systemName: agent ? "person.crop.circle" : "puzzlepiece.extension")
                }
                if !item.available {
                  Text("Set up on the computer").font(.caption).foregroundStyle(.secondary)
                } else if !item.agent && item.name == "cua-driver" {
                  Text("Let Maple see the screen and use apps on this computer.")
                    .font(.caption).foregroundStyle(.secondary)
                } else if !item.description.isEmpty {
                  Text(verbatim: item.description).font(.caption).foregroundStyle(.secondary)
                }
              }
            }.disabled(!item.enabled && !item.available)
              .accessibilityIdentifier(agent ? "task-agent" : "task-mcp")
          }
        }
      } else {
        Text("Unavailable").foregroundStyle(.secondary)
      }
    } header: {
      Text("Task integrations")
    } footer: {
      Text(
        "Changes apply to this task. Set up providers, sign-ins and computer permissions on the computer."
      )
    }
  }
}

struct TaskCommands: View {
  let state: WorkState
  let choices: [CommandChoice]
  @State private var search = ""
  @Environment(WorkStore.self) private var store

  private var matches: [CommandChoice] {
    let term = search.trimmingCharacters(in: .whitespacesAndNewlines)
    guard !term.isEmpty else { return choices }
    return choices.filter {
      ("/" + $0.name).localizedCaseInsensitiveContains(term)
        || $0.description.localizedCaseInsensitiveContains(term)
    }
  }

  var body: some View {
    let filtered = matches
    List {
      StatusMessage(state: state)
      Section("Conversation") {
        Button("Ask a side question", systemImage: "bubble.left.and.bubble.right") {
          store.send(.ask(question: ""), from: state)
        }
        .accessibilityIdentifier("open-aside")
        Button("Compact context", systemImage: "arrow.down.right.and.arrow.up.left") {
          store.send(.compact, from: state)
        }
        .disabled(state.chat?.run != nil || state.chat?.canSend != true)
        .accessibilityIdentifier("compact")
      }
      Section {
        if filtered.isEmpty {
          if choices.isEmpty { Text("No commands available") } else { Text("No matching commands") }
        }
        ForEach(filtered, id: \.name) { choice in
          Button {
            store.send(.insertCommand(name: choice.name), from: state)
          } label: {
            VStack(alignment: .leading, spacing: 6) {
              HStack {
                Text(verbatim: "/" + choice.name).font(.workMono).foregroundStyle(Color.heading)
                if let hint = choice.hint {
                  Text(verbatim: hint).font(.caption).foregroundStyle(.secondary)
                }
              }
              Text(verbatim: choice.description).font(.footnote).foregroundStyle(.secondary)
            }.padding(.vertical, 4).frame(maxWidth: .infinity, alignment: .leading)
              .contentShape(Rectangle())
          }.buttonStyle(.plain).accessibilityIdentifier("project-command")
        }
      } header: {
        Text("Skills and templates")
      } footer: {
        Text(
          "Choose a command to insert it before your draft. The computer expands it when you submit."
        )
      }
      Button("Review project trust", systemImage: "folder.badge.questionmark") {
        store.send(.projectTrust, from: state)
      }
      .accessibilityIdentifier("trust-project")
    }.workList().navigationTitle("Commands")
      .searchable(text: $search, prompt: "Search skills and templates")
  }
}

struct SideConversation: View {
  let state: WorkState
  let turns: [Aside]
  @State private var text = ""
  @Environment(WorkStore.self) private var store
  @FocusState private var focused: Bool
  private var busy: Bool { turns.last?.status == .streaming }
  private var ready: Bool { !busy && !text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty }
  var body: some View {
    VStack(alignment: .leading, spacing: 10) {
      Text(
        "Uses this task’s context and model without adding messages to the task. Leaving the task closes the side conversation."
      )
      .font(.footnote).foregroundStyle(Color.quietInk)
      StatusMessage(state: state)
      if state.chat?.run != nil {
        Label("Main task working", systemImage: "waveform").font(.footnote.weight(.medium))
          .foregroundStyle(Color.quietInk)
      }
      ScrollView {
        VStack(alignment: .leading, spacing: 16) {
          ForEach(turns.indices, id: \.self) { index in
            let turn = turns[index]
            Text(verbatim: turn.question)
              .foregroundStyle(Color.ink).textSelection(.enabled)
              .padding(.horizontal, 15).padding(.vertical, 11).background(
                Color.userBubble, in: RoundedRectangle(cornerRadius: 17)
              ).padding(.leading, 28)
              .frame(maxWidth: .infinity, alignment: .trailing)
            if !turn.answer.isEmpty {
              Text(verbatim: turn.answer).foregroundStyle(Color.ink).textSelection(.enabled)
                .lineSpacing(3)
            }
            switch turn.status {
            case .streaming: TurnProgress(phase: .writing)
            case .failed: Text("Couldn’t finish this answer.").foregroundStyle(.secondary)
            case .interrupted:
              Text("Connection interrupted. This answer may be incomplete.").foregroundStyle(
                .secondary)
            case .finished: EmptyView()
            }
          }
        }.frame(maxWidth: .infinity, alignment: .leading)
      }.defaultScrollAnchor(.bottom).scrollDismissesKeyboard(.interactively)
      HStack(alignment: .bottom, spacing: 4) {
        TextField("Side question", text: $text, axis: .vertical)
          .lineLimit(1...5).padding(.leading, 14).padding(.vertical, 12)
          .foregroundStyle(Color.ink).frame(minHeight: 44)
          .focused($focused).accessibilityIdentifier("aside-input")
        Button {
          if store.send(.ask(question: text), from: state) {
            text = ""
            focused = false
          }
        } label: {
          SendGlyph(active: ready)
        }
        .buttonStyle(PressSurface()).accessibilityLabel("Ask").disabled(!ready)
        .accessibilityIdentifier("ask-side")
      }.padding(4).background(Color.inputWell, in: RoundedRectangle(cornerRadius: 22))
        .overlay {
          RoundedRectangle(cornerRadius: 22).strokeBorder(
            focused ? Color.workFocus : Color.workBorder, lineWidth: 1
          ).allowsHitTesting(false)
        }
    }.padding(.horizontal, 18).padding(.vertical, 12).background(Color.paper)
      .navigationTitle("Side question")
      .toolbar {
        if !turns.isEmpty {
          ToolbarItem(placement: .cancellationAction) {
            Button("Clear", role: .destructive) { store.send(.clearAside, from: state) }
              .accessibilityIdentifier("clear-side")
          }
        }
      }
  }
}
