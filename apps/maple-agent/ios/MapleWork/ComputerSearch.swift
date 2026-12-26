import SwiftUI

struct ComputerSearch: View {
  let state: WorkState
  @Environment(WorkStore.self) private var store
  @State private var text = ""
  @FocusState private var editing: Bool

  var body: some View {
    Section {
      HStack {
        Image(systemName: "magnifyingglass").foregroundStyle(.secondary)
        TextField("Search connected computers", text: $text)
          .textInputAutocapitalization(.never).autocorrectionDisabled()
          .focused($editing).submitLabel(.search)
          .onSubmit { find() }.accessibilityIdentifier("search-computers")
        if !text.isEmpty || state.matches != nil {
          Button("Clear search", systemImage: "xmark.circle.fill") {
            text = ""
            find()
          }.buttonStyle(.borderless).labelStyle(.iconOnly)
        }
      }.frame(minHeight: 38)
    } footer: {
      if let matches = state.matches {
        if matches.hosts.isEmpty {
          Text("No computers are connected.")
        } else {
          Text("Results for “\(matches.text)” from connected computers.")
        }
      }
    }.listRowBackground(Color.surface).onAppear {
      if let current = state.matches { text = current.text }
    }
    if let matches = state.matches {
      ForEach(matches.hosts, id: \.peer.endpoint) { result in
        Section {
          if result.failed {
            Text("This computer didn’t return results.").foregroundStyle(.secondary)
          } else if result.tasks.isEmpty {
            Text("No matching tasks").foregroundStyle(.secondary)
          }
          ForEach(result.tasks, id: \.id) { task in
            Button {
              store.send(.openMatch(endpoint: result.peer.endpoint, task: task.id), from: state)
            } label: {
              TaskLine(
                task: task,
                marker: state.activity.first {
                  $0.unread && $0.endpoint == result.peer.endpoint && $0.task == task.id
                }?.kind, showProject: true)
            }.buttonStyle(.plain).accessibilityIdentifier("open-match")
              .disabled(!state.connected.contains(result.peer.endpoint))
          }
          if result.more {
            Button("More tasks") {
              store.send(.find(text: matches.text, more: result.peer.endpoint), from: state)
            }
          }
        } header: {
          Text(verbatim: result.peer.name + " · " + result.peer.suffix).textCase(nil)
        }.listRowBackground(Color.surface)
      }
    }
  }

  private func find() {
    editing = false
    store.send(.find(text: text, more: nil), from: state)
  }
}
