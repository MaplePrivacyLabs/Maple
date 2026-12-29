/// A transient presentation of an accepted tap, never a transcript row or a
/// delivery receipt. Rust still owns the draft, send ID and recovery policy.
struct OutgoingMessage {
  let ticket: UInt64
  let text: String
  let files: [DraftFile]
  private let page: WorkNavigation.Page
  private let editor: UInt64
  private let previousUser: String?

  init?(text: String, from state: WorkState, rows: [TranscriptRow]) {
    // A remote slash command can open a panel, compact or ask a side question.
    // Those, queued messages and steers never get a speculative chat row.
    guard state.stage == .conversation, !state.unresolved,
      let page = state.conversationPage, let chat = state.chat,
      chat.canSend, chat.run == nil, chat.history == nil,
      state.phone != nil || text.first(where: { !$0.isWhitespace }) != "/"
    else { return nil }
    self.page = page
    self.editor = chat.editor
    self.ticket = state.ticket
    // A large paste should not make the first frame lay out an unbounded
    // Text view. The host's reply replaces this preview with the full,
    // selectable message split into its normal layout pieces.
    let prefix = text.prefix(2048)
    self.text = prefix.endIndex == text.endIndex ? text : String(prefix) + "…"
    self.files = chat.attachments
    self.previousUser = rows.last(where: { $0.kind == .user })?.id
  }

  func isPending(in state: WorkState, rows: [TranscriptRow]) -> Bool {
    guard state.stage == .conversation, state.conversationPage == page, !state.unresolved else {
      return false
    }
    if state.chat?.editor == editor { return state.busy || state.ticket == ticket }
    // A phone turn advances the editor before Pi emits its first user
    // row. Bridge those frames, including when only the row patch arrives.
    return state.phone != nil && state.chat?.run != nil && needsPreview(in: rows)
  }

  // An echoed row can beat the RPC result. Prefer the real transcript in
  // that case, even if two successive messages have identical text.
  func needsPreview(in rows: [TranscriptRow]) -> Bool {
    rows.last(where: { $0.kind == .user })?.id == previousUser
  }
}
