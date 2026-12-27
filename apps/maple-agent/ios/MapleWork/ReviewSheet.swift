import SwiftUI

// The card and its options also use integer IDs. Address the field,
// not the enclosing card, when revealing a custom response.
private struct AnswerField: Hashable {
  let index: Int
}

struct ReviewSheet: View {
  let state: WorkState
  let chat: Chat
  let review: Review
  @Environment(WorkStore.self) private var store
  @Environment(\.dismiss) private var dismiss
  @Environment(\.dynamicTypeSize) private var textSize
  @Environment(\.verticalSizeClass) private var height
  @State private var responses = QuestionResponses()
  @State private var allowFurther = false
  @FocusState private var custom: Int?

  // Keep the choice and its action visible together on small phones. Leave
  // more space to scroll in landscape and at larger text sizes. File
  // approvals always follow the full proposal in the scrollable content.
  private var asking: Bool {
    if case .questions = review.kind { return true }
    return false
  }
  private var pinAnswers: Bool { height != .compact && textSize < .xxLarge }

  var body: some View {
    NavigationStack {
      VStack(spacing: 0) {
        ScrollViewReader { proxy in
          ScrollView {
            VStack(alignment: .leading, spacing: 20) {
              VStack(alignment: .leading, spacing: 6) {
                if state.phone != nil {
                  Label("This iPhone", systemImage: "iphone")
                    .font(.subheadline).foregroundStyle(Color.quietInk)
                } else if let host = state.selected {
                  Label {
                    Text(verbatim: host.name + " · " + host.suffix)
                  } icon: {
                    Image(systemName: "desktopcomputer")
                  }.font(.subheadline).foregroundStyle(Color.quietInk)
                }
                if !chat.title.isEmpty {
                  Text(verbatim: chat.title).font(.chrome(17, emphasis: true))
                }
              }
              Divider()
              StatusMessage(state: state)
              switch review.kind {
              case .permission(let prompt):
                ApprovalView(prompt: prompt, phone: state.phone != nil)
                if state.phone != nil, prompt.reason == "shareResult", prompt.tool == "python" {
                  Toggle(isOn: $allowFurther) {
                    Text("Allow more results for this reply").font(.subheadline.weight(.medium))
                  }
                  .accessibilityIdentifier("allow-more-results")
                  .tint(.workTint)
                  if allowFurther {
                    Text(
                      "Up to 8 KiB of additional results may include file contents. Web requests still need approval."
                    )
                    .font(.footnote).foregroundStyle(Color.quietInk)
                  }
                }
                let actions =
                  textSize.isAccessibilitySize
                  ? AnyLayout(VStackLayout(spacing: 8)) : AnyLayout(HStackLayout(spacing: 12))
                actions {
                  Button("Deny", role: .destructive) { decide(false) }
                    .buttonStyle(.bordered).controlSize(.large)
                    .accessibilityIdentifier("deny")
                  if prompt.canAllow {
                    Button {
                      if allowFurther {
                        store.send(.allowPhoneResults(request: review.id), from: state)
                      } else {
                        decide(true)
                      }
                    } label: {
                      if allowFurther { Text("Allow for this reply") } else { Text("Allow once") }
                    }
                    .buttonStyle(PrimaryAction())
                    .accessibilityIdentifier("allow-once")
                  }
                }.disabled(state.busy)
              case .questions(let cards):
                Questions(cards: cards, responses: $responses, custom: $custom).disabled(state.busy)
                if !pinAnswers { questionActions(cards) }
              case .unsupported:
                Text("Open this request on the computer to see more details.")
              }
            }
            .padding(20).frame(maxWidth: .infinity, alignment: .leading)
          }
          .scrollDismissesKeyboard(.interactively)
          // Follow the field as the keyboard changes the space above
          // the answer bar. Keep the bottom in bounds as it closes.
          .defaultScrollAnchor(asking ? .bottom : nil, for: .sizeChanges)
          .onScrollGeometryChange(for: CGFloat.self) {
            $0.containerSize.height
          } action: { before, after in
            if after < before, let custom {
              proxy.scrollTo(AnswerField(index: custom), anchor: .center)
            }
          }
        }
        if pinAnswers, case .questions(let cards) = review.kind {
          questionActions(cards)
            .padding(.horizontal, 20).padding(.vertical, 12)
            .background(.regularMaterial)
        }
      }
      .background(Color.paper)
      .navigationTitle("Review request").navigationBarTitleDisplayMode(.inline)
      .toolbar { ToolbarItem(placement: .cancellationAction) { Button("Close") { dismiss() } } }
    }
  }

  private func questionActions(_ cards: [QuestionCard]) -> some View {
    let answers = responses.values(for: cards)
    let layout =
      pinAnswers ? AnyLayout(HStackLayout(spacing: 12)) : AnyLayout(VStackLayout(spacing: 8))
    return layout {
      Button {
        store.send(.skipQuestion(request: review.id), from: state)
      } label: {
        Text("Skip question").font(.chrome(15, emphasis: true)).multilineTextAlignment(.center)
          .foregroundStyle(Color.quietInk).padding(.horizontal, 6).frame(minHeight: 44)
      }.buttonStyle(PressSurface()).accessibilityIdentifier("skip-question")
      Button("Submit answer") {
        store.send(.answer(request: review.id, answers: answers), from: state)
      }.buttonStyle(PrimaryAction()).disabled(answers.isEmpty || answers.contains(where: \.isEmpty))
    }.disabled(state.busy)
  }

  private func decide(_ allow: Bool) {
    store.send(.decide(request: review.id, allow: allow), from: state)
  }
}

private struct ApprovalView: View {
  let prompt: Approval
  let phone: Bool

  var body: some View {
    Label {
      Text(reason)
    } icon: {
      Image(systemName: "hand.raised.fill").foregroundStyle(.workTint)
    }
    .font(.chrome(17, emphasis: true))
    VStack(alignment: .leading, spacing: 9) {
      LabeledContent("Tool") {
        switch (phone, prompt.tool) {
        case (true, "python"): Text(verbatim: "Python")
        case (true, "web_search"): Text("Web search")
        case (true, "open_url"): Text("Open web link")
        default: Text(verbatim: prompt.tool)
        }
      }
      if !phone, let mode = prompt.mode { LabeledContent("Task access") { Text(mode.label) } }
      if let agent = prompt.subagent { LabeledContent("Subagent", value: agent) }
      Divider()
      Text(verbatim: prompt.action).font(.workMono).textSelection(.enabled)
        .fixedSize(horizontal: false, vertical: true)
    }
    .padding(14).background(
      Color.sidebar, in: RoundedRectangle(cornerRadius: 15))
    if phone && prompt.reason == "shareResult" {
      Text(
        "Python ran on this iPhone. Allowing adds the text above to this conversation and sends it to Maple."
      )
      .font(.subheadline).foregroundStyle(Color.quietInk)
    } else if let source = prompt.proposedWrite {
      Text("Proposed file contents").font(.chrome(17, emphasis: true))
      if source.isEmpty {
        Text("This would write an empty file.")
      } else {
        Text(verbatim: source).font(.workMono).textSelection(.enabled)
          .fixedSize(horizontal: false, vertical: true)
          .environment(\.layoutDirection, .leftToRight)
          .frame(maxWidth: .infinity, alignment: .leading).padding(14)
          .background(
            Color.codeWell, in: RoundedRectangle(cornerRadius: 15))
      }
    } else if !prompt.canAllow && !phone {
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
    case "secretsLeaving":
      phone
        ? "This could send secrets off this iPhone." : "This could send secrets off this computer."
    case "shareResult" where phone: "Send this result to the model?"
    case "sendsOut":
      phone
        ? "Maple will send this request to the web."
        : "This sends or publishes something outside this computer."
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
  @Binding var responses: QuestionResponses
  @FocusState.Binding var custom: Int?

  var body: some View {
    ForEach(cards.indices, id: \.self) { index in
      let card = cards[index]
      VStack(alignment: .leading, spacing: 10) {
        if !card.header.isEmpty {
          Text(verbatim: card.header).font(.chrome(14, emphasis: true)).foregroundStyle(
            Color.quietInk)
        }
        Text(verbatim: card.prompt).font(.chrome(20, emphasis: true))
          .accessibilityAddTraits(.isHeader).padding(.bottom, 4)
        ForEach(card.options.indices, id: \.self) { option in
          let item = card.options[option]
          let picked = responses.picks[index]?.contains(item.label) == true
          Button {
            custom = nil
            responses.select(item.label, at: index, multiple: card.multiple)
          } label: {
            HStack(alignment: .top, spacing: 12) {
              Image(
                systemName: card.multiple
                  ? (picked ? "checkmark.square.fill" : "square")
                  : (picked ? "checkmark.circle.fill" : "circle")
              )
              .font(.body).foregroundStyle(picked ? Color.workTint : Color.quietInk)
              .padding(.top, 2).accessibilityHidden(true)
              VStack(alignment: .leading, spacing: 4) {
                Text(verbatim: item.label).font(.chrome(16, emphasis: true))
                if !item.detail.isEmpty {
                  Text(verbatim: item.detail).font(.subheadline).foregroundStyle(Color.quietInk)
                }
              }.fixedSize(horizontal: false, vertical: true)
            }
            .multilineTextAlignment(.leading)
            .frame(maxWidth: .infinity, alignment: .leading).padding(14)
            .background(
              picked ? Color.accentTile : Color.paper, in: RoundedRectangle(cornerRadius: 16)
            )
            .overlay {
              RoundedRectangle(cornerRadius: 16).strokeBorder(
                picked ? Color.workFocus : Color.workBorder, lineWidth: picked ? 1.5 : 1)
            }
          }
          .buttonStyle(PressSurface())
          .accessibilityAddTraits(picked ? .isSelected : [])
          .accessibilityIdentifier("question-option")
        }
        TextField(
          "Your own answer",
          text: Binding(
            get: { responses.answers[index] ?? "" },
            set: { text in
              responses.answers[index] = text
              if !card.multiple && !text.isEmpty { responses.picks[index] = [] }
            }
          ), axis: .vertical
        ).focused($custom, equals: index).inputSurface(focused: custom == index)
          .accessibilityIdentifier("custom-answer").id(AnswerField(index: index))
      }
    }
    .toolbar {
      if custom != nil {
        ToolbarItem(placement: .topBarTrailing) {
          Button("Dismiss keyboard", systemImage: "keyboard.chevron.compact.down") { custom = nil }
            .accessibilityIdentifier("dismiss-keyboard")
        }
      }
    }
  }
}

private struct QuestionResponses {
  var picks: [Int: [String]] = [:]
  var answers: [Int: String] = [:]

  func values(for cards: [QuestionCard]) -> [[String]] {
    cards.indices.map { index in
      let extra = answers[index] ?? ""
      var values = picks[index] ?? []
      if !extra.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty && !values.contains(extra) {
        values.append(extra)
      }
      return values
    }
  }

  mutating func select(_ option: String, at index: Int, multiple: Bool) {
    if let offset = picks[index]?.firstIndex(of: option) {
      picks[index]?.remove(at: offset)
    } else if multiple {
      picks[index, default: []].append(option)
    } else {
      picks[index] = [option]
      answers[index] = ""
    }
  }
}
