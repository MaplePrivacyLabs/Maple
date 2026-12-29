import UIKit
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
    let local = app.buttons["this-phone"].firstMatch
    let saved = app.buttons["open-phone-chat"].firstMatch
    let draft = "Keep this follow-up"

    func ready(_ item: XCUIElement) {
      let available = XCTNSPredicateExpectation(
        predicate: NSPredicate(format: "exists == true AND enabled == true AND hittable == true"),
        object: item)
      XCTAssertEqual(XCTWaiter.wait(for: [available], timeout: 30), .completed)
    }

    app.launch()
    ready(menu)
    ready(composer)
    // Never send to an existing conversation, a computer, or over a draft.
    let split = local.exists && local.isHittable
    if split {
      XCTAssertTrue(app.buttons["compose-phone"].firstMatch.isSelected)
      XCTAssertFalse(saved.exists)
    } else {
      XCTAssertFalse(app.buttons["new-phone-chat"].exists)
    }
    XCTAssertFalse(app.buttons["task-details"].exists)
    XCTAssertFalse(copy.exists)
    let addFile = app.buttons["phone-add-file"]
    ready(addFile)
    addFile.tap()
    for title in ["Choose Files", "Photo Library", "Paste image"] {
      XCTAssertTrue(app.buttons[title].firstMatch.waitForExistence(timeout: 5))
    }
    XCTAssertFalse(app.buttons["Skills and commands"].exists)
    // The open Duo reports a portrait application frame and a landscape window.
    let window = app.windows.firstMatch
    window.coordinate(withNormalizedOffset: CGVector(dx: 0.82, dy: 0.22)).tap()
    ready(menu)
    menu.tap()
    ready(app.buttons["phone-file-menu"])
    app.buttons["phone-file-menu"].tap()
    XCTAssertTrue(app.staticTexts["No files yet"].waitForExistence(timeout: 10))
    app.buttons["Done"].tap()
    ready(composer)
    XCTAssertTrue(
      (composer.value as? String ?? "").isEmpty
        || composer.value as? String == composer.placeholderValue)
    composer.tap()
    // Text insertion must stay multiline, even where hardware Return sends.
    let pad = UIDevice.current.userInterfaceIdiom == .pad
    let question = "Name one planet\nin our solar system."
    composer.typeText(question)
    if pad {
      composer.typeKey("\n", modifierFlags: .shift)
    } else {
      composer.typeText("\n")
    }
    composer.typeText("Just its name.")
    XCTAssertEqual(composer.value as? String, question + "\nJust its name.")
    let send = app.buttons["send"]
    ready(send)
    if pad {
      composer.typeKey("\n", modifierFlags: [])
    } else {
      send.tap()
    }
    XCTAssertTrue(copy.waitForExistence(timeout: 90))
    XCTAssertFalse(app.buttons["continue-phone"].exists)
    ready(composer)
    composer.tap()
    composer.typeText(draft)

    if split && !pad {
      // XCTest's Home button leaves the open Duo in the foreground.
      let edge = window.coordinate(withNormalizedOffset: CGVector(dx: 0.5, dy: 0.999))
      let top = window.coordinate(withNormalizedOffset: CGVector(dx: 0.5, dy: 0.25))
      edge.press(forDuration: 0.05, thenDragTo: top, withVelocity: .fast, thenHoldForDuration: 0)
    } else {
      XCUIDevice.shared.press(.home)
    }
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

    // The navigation root must always offer the phone first, even when a
    // discovery reply arrives between dismissal and the next tap.
    if split {
      // Hiding the sidebar must not navigate away or replace the editor.
      ready(saved)
      XCTAssertTrue(saved.isSelected)
      app.buttons["Hide Sidebar"].firstMatch.tap()
      ready(app.buttons["Show Sidebar"].firstMatch)
      XCTAssertTrue(composer.value as? String == draft)
      app.terminate()
      app.launch()
      ready(app.buttons["Show Sidebar"].firstMatch)
      ready(composer)
      XCTAssertTrue(composer.value as? String == draft)
      app.buttons["Show Sidebar"].firstMatch.tap()
    } else {
      app.buttons["BackButton"].firstMatch.tap()
    }
    ready(local)
    ready(app.buttons["new-phone-chat"])
    ready(saved)

    // A swipe only asks for confirmation. Cancelling must leave the row
    // available to reopen with the same reply and draft below.
    let title = saved.label
    saved.swipeLeft()
    let delete = app.buttons["delete-phone-chat"].firstMatch
    ready(delete)
    delete.tap()
    let alert = app.alerts.firstMatch
    ready(alert.buttons["confirm-delete-phone-chat"].firstMatch)
    alert.buttons["Cancel"].tap()
    XCTAssertTrue(alert.waitForNonExistence(timeout: 5))
    ready(saved)
    XCTAssertEqual(saved.label, title)

    // A plus tap on a folded phone section must never open the remote
    // picker or leave the chat list hidden on the way back.
    local.tap()
    XCTAssertTrue(saved.waitForNonExistence(timeout: 5))
    app.buttons["new-phone-chat"].tap()
    ready(menu)
    ready(composer)
    XCTAssertFalse(copy.exists)
    XCTAssertTrue(
      (composer.value as? String ?? "").isEmpty
        || composer.value as? String == composer.placeholderValue)
    if !split { app.buttons["BackButton"].firstMatch.tap() }
    ready(saved)
    saved.tap()
    ready(menu)
    ready(composer)
    XCTAssertTrue(composer.value as? String == draft)
    XCTAssertTrue(copy.exists)
    if split {
      XCTAssertTrue(saved.isSelected)
      app.buttons["remote-computers"].firstMatch.tap()
      ready(app.buttons["discover"].firstMatch)
      ready(saved)
      saved.tap()
      ready(composer)
      XCTAssertTrue(composer.value as? String == draft)
      XCTAssertTrue(copy.exists)
    }
  }
}
