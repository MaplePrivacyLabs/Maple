import XCTest

/// Opt in on a dedicated, paired Work Local installation. Never type into
/// the conversation, send a message, or put the draft in an assertion log.
final class ResumeTests: XCTestCase {
  @MainActor func testReturnToSavedConversation() {
    continueAfterFailure = false
    let app = XCUIApplication(
      bundleIdentifier: "cloud.opensecret.maple.agent.native-local-simulator")
    let details = app.buttons["task-details"]
    let editor = app.descendants(matching: .any).matching(identifier: "composer").firstMatch
    let ready = NSPredicate(format: "enabled == true")

    func waitForConnection() {
      let connected = XCTNSPredicateExpectation(predicate: ready, object: details)
      XCTAssertEqual(XCTWaiter.wait(for: [connected], timeout: 30), .completed)
      XCTAssertTrue(details.isHittable)
    }

    app.launch()
    XCTAssertTrue(details.waitForExistence(timeout: 30), "Open a paired Local task first.")
    waitForConnection()
    let title = details.label
    let draft = editor.value as? String
    XCTAssertFalse(title.isEmpty)
    XCTAssertTrue(draft == "Keep this draft", "Leave the synthetic draft in the Local task.")

    func checkPage() {
      XCTAssertTrue(details.exists)
      XCTAssertFalse(app.buttons["discover"].exists)
      XCTAssertTrue(details.label == title)
      XCTAssertTrue(editor.value as? String == draft)
    }

    for _ in 0..<3 {
      XCUIDevice.shared.press(.home)
      XCTAssertTrue(app.wait(for: .runningBackground, timeout: 5))
      app.activate()
      checkPage()
      waitForConnection()
      checkPage()
    }
    app.terminate()
    app.launch()
    XCTAssertTrue(details.waitForExistence(timeout: 30))
    waitForConnection()
    checkPage()

    // A cold restored task has a direct route back to the workspace
    // list. Reconnecting must not insert an extra project browser.
    XCUIDevice.shared.press(.home)
    XCTAssertTrue(app.wait(for: .runningBackground, timeout: 5))
    app.activate()
    waitForConnection()
    checkPage()
    if app.buttons["this-phone"].isHittable {
      XCTAssertTrue(app.buttons["workspace-task"].firstMatch.isSelected)
    } else {
      app.buttons["BackButton"].firstMatch.tap()
    }
    XCTAssertTrue(app.buttons["this-phone"].waitForExistence(timeout: 8))
    XCTAssertFalse(app.buttons["computer-options"].exists)
    XCTAssertFalse(app.buttons["discover"].exists)
  }
}
