/// Native back gestures own the visible path immediately. The controller
/// still owns the destination, the work on it and every forward transition.
struct WorkNavigation {
  enum Page: Hashable {
    case phoneLibrary
    case directory
    case computer(String)
    case task(String, String)
    case phoneChat(String)
  }

  private struct Return {
    let source: [Page]
    let target: [Page]
    var sent: UInt64?

    var action: Intent {
      // A task opened directly from a workspace has no intermediate
      // browser. A task opened from All tasks keeps its browser.
      if case .phoneChat = source.last, source.count == 1 { return .projects }
      return target.isEmpty ? .workspaces : .projects
    }

    func isPending(on path: [Page]) -> Bool {
      // A second Back can pass through Projects on the way to Workspaces.
      // Never carry the gesture over to a different task or endpoint.
      source.starts(with: path) && path.count > target.count
    }
  }

  private var pending: Return?

  func visible(_ host: [Page]) -> [Page] {
    guard let pending, pending.isPending(on: host) else { return host }
    return pending.target
  }

  mutating func pop(to target: [Page], from host: [Page]) {
    let current = visible(host)
    guard target.count < current.count, current.starts(with: target) else { return }
    pending = Return(source: host, target: target)
  }

  mutating func reconcile(
    _ host: [Page], ticket: UInt64, busy: Bool, dispatch: (Intent) -> Bool
  ) {
    guard let back = pending else { return }
    guard back.isPending(on: host) else {
      pending = nil
      return
    }
    guard !busy else { return }
    if let sent = back.sent {
      // The request finished without changing screens. Show the host's
      // error on the live destination rather than leaving a disabled list.
      if sent != ticket { pending = nil }
    } else if dispatch(back.action) {
      pending?.sent = ticket
    }
  }
}

extension WorkState {
  // Use the same identity for the navigation destination and optimistic
  // message, even when a phone chat and a remote task have the same ID.
  var conversationPage: WorkNavigation.Page? {
    guard let chat else { return nil }
    if phone != nil { return .phoneChat(chat.id) }
    guard let selected else { return nil }
    return .task(selected.endpoint, chat.id)
  }
}
