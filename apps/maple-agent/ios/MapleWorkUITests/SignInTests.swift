import XCTest

/// Use an empty simulator installation and a loopback server. Real account and
/// pairing credentials never enter XCTest's launch arguments or activity log.
final class SignInTests: XCTestCase {
  @MainActor func testLocalSignIn() {
    continueAfterFailure = false
    let app = XCUIApplication()
    app.launchArguments = ["-AppleLanguages", "(en)"]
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

  @MainActor func testLanguageChangeDuringSignIn() {
    continueAfterFailure = false
    let app = XCUIApplication()
    app.launchArguments = ["-AppleLanguages", "(en)"]
    app.launch()
    let submit = app.buttons["sign-in"]
    XCTAssertTrue(submit.waitForExistence(timeout: 15))
    submit.tap()
    XCTAssertTrue(app.staticTexts["Enter your email and password."].waitForExistence(timeout: 5))

    // Switch the unresolved validation message in place. No account or
    // credentials are needed. Restore the device preference at the end.
    for (language, message) in [
      ("Español", "Ingresa tu correo electrónico y contraseña."),
      ("Deutsch", "Gib deine E-Mail-Adresse und dein Passwort ein."),
      ("한국어", "이메일과 비밀번호를 입력하세요."),
      ("English", "Enter your email and password."),
      ("System", "Enter your email and password."),
    ] {
      app.buttons["sign-in-language"].tap()
      let choice = app.buttons[language].firstMatch
      XCTAssertTrue(choice.waitForExistence(timeout: 5))
      choice.tap()
      XCTAssertTrue(app.staticTexts[message].waitForExistence(timeout: 5), language)
      XCTAssertTrue(submit.isEnabled)
    }
    XCTAssertFalse(app.buttons["discover"].exists)
  }
}
