import SwiftUI

struct ReviewSheet: View {
  let state: WorkState
  let chat: Chat
  let review: Review
  @Environment(WorkStore.self) private var store
  @Environment(\.dismiss) private var dismiss

  var body: some View {
    NavigationStack {
      ScrollView {
        VStack(alignment: .leading, spacing: 18) {
          if let host = state.selected {
            Label {
              Text(verbatim: host.name + " · " + host.suffix)
            } icon: {
              Image(systemName: "desktopcomputer")
            }
            .font(.caption).foregroundStyle(.secondary)
          }
          if !chat.title.isEmpty { Text(verbatim: chat.title).font(.headline) }
          StatusMessage(state: state)
          switch review.kind {
          case .permission(let prompt):
            ApprovalView(prompt: prompt)
            HStack {
              Button("Deny", role: .destructive) { decide(false) }
                .buttonStyle(.bordered).controlSize(.large)
                .accessibilityIdentifier("deny")
              if prompt.canAllow {
                Button("Allow once") { decide(true) }
                  .buttonStyle(PrimaryAction())
                  .accessibilityIdentifier("allow-once")
              }
            }
            .disabled(state.busy)
          case .questions(let cards):
            Questions(cards: cards) { answers in
              store.send(.answer(request: review.id, answers: answers), from: state)
            }.disabled(state.busy)
            Button("Skip question") {
              store.send(.skipQuestion(request: review.id), from: state)
            }.disabled(state.busy).accessibilityIdentifier("skip-question")
          case .unsupported:
            Text("Open this request on the computer to see more details.")
          }
        }
        .padding(20).frame(maxWidth: .infinity, alignment: .leading)
      }
      .navigationTitle("Review request").navigationBarTitleDisplayMode(.inline)
      .toolbar { ToolbarItem(placement: .cancellationAction) { Button("Close") { dismiss() } } }
    }
  }

  private func decide(_ allow: Bool) {
    store.send(.decide(request: review.id, allow: allow), from: state)
  }
}

private struct ApprovalView: View {
  let prompt: Approval

  var body: some View {
    Label {
      Text(reason)
    } icon: {
      Image(systemName: "hand.raised.fill").foregroundStyle(.workTint)
    }
    .font(.headline)
    VStack(alignment: .leading, spacing: 9) {
      LabeledContent("Tool", value: prompt.tool)
      if let mode = prompt.mode { LabeledContent("Task access") { Text(mode.label) } }
      if let agent = prompt.subagent { LabeledContent("Subagent", value: agent) }
      Text(verbatim: prompt.action).font(.body.monospaced()).textSelection(.enabled)
        .fixedSize(horizontal: false, vertical: true)
    }
    .padding(14).background(
      Color(uiColor: .secondarySystemBackground), in: RoundedRectangle(cornerRadius: 15))
    if let source = prompt.proposedWrite {
      Text("Proposed file contents").font(.headline)
      if source.isEmpty {
        Text("This would write an empty file.")
      } else {
        Text(verbatim: source).font(.footnote.monospaced()).textSelection(.enabled)
          .fixedSize(horizontal: false, vertical: true)
          .environment(\.layoutDirection, .leftToRight)
          .frame(maxWidth: .infinity, alignment: .leading).padding(14)
          .background(
            Color(uiColor: .secondarySystemBackground), in: RoundedRectangle(cornerRadius: 15))
      }
    } else if !prompt.canAllow {
      Text("Open this request on the computer to see the complete action.")
    } else if prompt.tool == "write" {
      Text(
        "This is the action summary from the computer. A file path doesn’t show the contents being written."
      )
      .font(.subheadline).foregroundStyle(.secondary)
    }
  }

  private var reason: LocalizedStringKey {
    switch prompt.reason {
    case "secrets": "This reads secrets or credentials."
    case "secretsLeaving": "This could send secrets off this computer."
    case "sendsOut": "This sends or publishes something outside this computer."
    case "remoteCode": "This runs code from the network."
    case "rewritesHistory": "This rewrites shared version-control history."
    case "discardsWork": "This throws away uncommitted work."
    case "disablesSafeguards": "This turns off a safety check."
    case "destructive": "This could destroy data that can’t be recovered."
    case "changesProject": "This changes files in the project."
    case "changesOutsideProject": "This changes something outside the project."
    case "uncertain": "Maple isn’t sure this is safe to run."
    case "tooLong": "This action is too long for Maple to check."
    default: "Maple couldn’t check this action."
    }
  }
}

private struct Questions: View {
  let cards: [QuestionCard]
  let submit: ([[String]]) -> Void
  @State private var picks: [Int: [String]] = [:]
  @State private var answers: [Int: String] = [:]

  var body: some View {
    ForEach(cards.indices, id: \.self) { index in
      let card = cards[index]
      VStack(alignment: .leading, spacing: 12) {
        Text(verbatim: card.header).font(.headline)
        Text(verbatim: card.prompt)
        ForEach(card.options.indices, id: \.self) { option in
          let item = card.options[option]
          Button {
            select(item.label, at: index)
          } label: {
            HStack {
              Image(
                systemName: (picks[index] ?? []).contains(item.label)
                  ? "checkmark.circle.fill" : "circle")
              VStack(alignment: .leading) {
                Text(verbatim: item.label)
                if !item.detail.isEmpty {
                  Text(verbatim: item.detail).font(.caption).foregroundStyle(.secondary)
                }
              }
            }.frame(minHeight: 44)
          }
        }
        TextField(
          "Your own answer",
          text: Binding(
            get: { answers[index] ?? "" },
            set: { text in
              answers[index] = text
              if !card.multiple && !text.isEmpty { picks[index] = [] }
            }
          ), axis: .vertical
        ).inputSurface()
      }
    }
    Button("Submit answer") { submit(values) }
      .buttonStyle(PrimaryAction()).disabled(values.contains(where: \.isEmpty))
  }

  private var values: [[String]] {
    cards.indices.map { index in
      let extra = answers[index] ?? ""
      var values = picks[index] ?? []
      if !extra.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty && !values.contains(extra) {
        values.append(extra)
      }
      return values
    }
  }

  private func select(_ option: String, at index: Int) {
    if let offset = picks[index]?.firstIndex(of: option) {
      picks[index]?.remove(at: offset)
    } else if cards[index].multiple {
      picks[index, default: []].append(option)
    } else {
      picks[index] = [option]
      answers[index] = ""
    }
  }
}
