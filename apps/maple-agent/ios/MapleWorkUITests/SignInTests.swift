import XCTest

/// Use an empty simulator installation and a loopback server. Real account and
/// pairing credentials never enter XCTest's launch arguments or activity log.
final class SignInTests: XCTestCase {
  @MainActor func testLocalSignIn() {
    continueAfterFailure = false
    let app = XCUIApplication()
    app.launch()
    let email = app.textFields["email"]
    XCTAssertTrue(email.waitForExistence(timeout: 15))
    XCTAssertTrue(app.secureTextFields["password"].exists)
    let submit = app.buttons["sign-in"]
    submit.tap()
    XCTAssertTrue(app.staticTexts["Enter your email and password."].waitForExistence(timeout: 5))
    email.tap()
    email.typeText("nobody@example.invalid")
    let password = app.secureTextFields["password"]
    password.tap()
    password.typeText("unregistered-simulator-input\n")
    XCTAssertTrue(
      app.staticTexts["Check your email and password and try again."].waitForExistence(timeout: 30))
    XCTAssertFalse(app.buttons["discover"].exists)
    app.terminate()
    app.launch()
    XCTAssertTrue(email.waitForExistence(timeout: 10))
    XCTAssertEqual(email.value as? String, email.placeholderValue)
  }
}
