import XCTest

/// Opt in only on a disposable Work Local simulator signed in to a test
/// account. This test spends one short inference and leaves its chat on disk.
final class PhoneChatTests: XCTestCase {
  @MainActor func testChatWithoutComputer() {
    continueAfterFailure = false
    let app = XCUIApplication(
      bundleIdentifier: "cloud.opensecret.maple.agent.native-local-simulator")
    app.launchArguments = ["-AppleLanguages", "(en)"]
    let composer = app.descendants(matching: .any).matching(identifier: "composer").firstMatch
    let menu = app.buttons["phone-menu"]
    let copy = app.buttons["copy-reply"].firstMatch
    let draft = "Keep this follow-up"

    func ready(_ item: XCUIElement) {
      let available = XCTNSPredicateExpectation(
        predicate: NSPredicate(format: "exists == true AND enabled == true AND hittable == true"), object: item)
      XCTAssertEqual(XCTWaiter.wait(for: [available], timeout: 30), .completed)
    }

    app.launch()
    ready(menu)
    ready(composer)
    // Never send to an existing conversation, a computer, or over a draft.
    XCTAssertFalse(app.buttons["new-phone-chat"].exists)
    XCTAssertFalse(app.buttons["task-details"].exists)
    XCTAssertFalse(copy.exists)
    XCTAssertTrue(
      (composer.value as? String ?? "").isEmpty || composer.value as? String == composer.placeholderValue)
    composer.tap()
    composer.typeText("Name one planet in our solar system. Just its name.")
    let send = app.buttons["send"]
    ready(send)
    send.tap()
    XCTAssertTrue(copy.waitForExistence(timeout: 90))
    XCTAssertFalse(app.buttons["continue-phone"].exists)
    ready(composer)
    composer.tap()
    composer.typeText(draft)

    XCUIDevice.shared.press(.home)
    XCTAssertTrue(app.wait(for: .runningBackground, timeout: 10))
    app.activate()
    ready(menu)
    ready(composer)
    XCTAssertTrue(composer.value as? String == draft)
    app.terminate()
    app.launch()
    ready(menu)
    ready(composer)
    XCTAssertTrue(composer.value as? String == draft)
    XCTAssertTrue(copy.exists)
    XCTAssertFalse(app.buttons["stop-run"].exists)
    XCTAssertFalse(app.buttons["discover"].exists)
  }
}
