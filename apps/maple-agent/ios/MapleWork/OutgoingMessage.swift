/// A transient presentation of an accepted tap, never a transcript row or a
/// delivery receipt. Rust still owns the draft, send ID and recovery policy.
struct OutgoingMessage {
  let ticket: UInt64
  let text: String
  let files: [DraftFile]
  private let endpoint: String
  private let task: String
  private let editor: UInt64
  private let previousUser: String?

  init?(text: String, from state: WorkState, rows: [TranscriptRow]) {
    // A slash command can open a panel, compact or ask a side question.
    // Those, queued messages and steers never get a speculative chat row.
    guard state.stage == .conversation, !state.unresolved,
      let endpoint = state.selected?.endpoint, let chat = state.chat,
      chat.canSend, chat.run == nil, chat.history == nil,
      text.first(where: { !$0.isWhitespace }) != "/"
    else { return nil }
    self.endpoint = endpoint
    self.task = chat.id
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

  func isPending(in state: WorkState) -> Bool {
    state.stage == .conversation && state.selected?.endpoint == endpoint
      && state.chat?.id == task && state.chat?.editor == editor
      && (state.busy || state.ticket == ticket) && !state.unresolved
  }

  // An echoed row can beat the RPC result. Prefer the real transcript in
  // that case, even if two successive messages have identical text.
  func needsPreview(in rows: [TranscriptRow]) -> Bool {
    rows.last(where: { $0.kind == .user })?.id == previousUser
  }
}
