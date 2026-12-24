import XCTest

@MainActor
final class MapleSignInUITests: XCTestCase {
    // The only app here is the installed GPUI binary. This target is a standalone UI test.
    private let bid = "cloud.opensecret.maple.agent.signin-preview"
    private let warning = "Sign-in is disabled in this preview."
    private let notice = "Simulator preview · Use test data only"

    private func capture(_ name: String) {
        let a = XCTAttachment(screenshot: XCUIScreen.main.screenshot())
        a.name = name
        a.lifetime = .keepAlways
        add(a)
    }

    private func start() -> XCUIApplication {
        continueAfterFailure = false
        let app = XCUIApplication(bundleIdentifier: bid)
        app.launch()
        XCTAssertTrue(app.textFields["login-identifier"].waitForExistence(timeout: 7))
        return app
    }

    func testForm() {
        let app = start()
        let email = app.textFields["login-identifier"]
        let secret = app.secureTextFields["login-password"]
        let sample = "test-only-716"
        XCTAssertEqual(email.label, "Email")
        XCTAssertEqual(secret.label, "Password")
        XCTAssertTrue(app.staticTexts[notice].exists)
        for label in ["Sign in", "GitHub", "Google", "Apple", "Anon"] {
            let control = app.buttons[label]
            XCTAssertTrue(control.isHittable, label)
            XCTAssertGreaterThanOrEqual(control.frame.height, 44, label)
        }
        capture("initial")
        email.tap()
        email.typeText("sim@example.invalid")
        let keyboard = app.keyboards.firstMatch
        XCTAssertTrue(keyboard.waitForExistence(timeout: 3))
        XCTAssertLessThanOrEqual(secret.frame.maxY, keyboard.frame.minY)
        XCTAssertEqual(email.value as? String, "sim@example.invalid")
        for label in ["Sign in", "GitHub", "Google", "Apple", "Anon"] {
            XCTAssertLessThanOrEqual(app.buttons[label].frame.maxY, keyboard.frame.minY + 0.5, label)
        }
        capture("email")
        email.typeText("\n")
        secret.typeText(sample)
        XCTAssertEqual(secret.value as? String, String(repeating: "•", count: sample.count))
        XCTAssertLessThanOrEqual(secret.frame.maxY, keyboard.frame.minY)
        secret.typeText("\n")
        XCTAssertTrue(keyboard.waitForNonExistence(timeout: 2))
        app.buttons["Sign in"].tap()
        XCTAssertTrue(app.staticTexts[warning].waitForExistence(timeout: 3))
        XCTAssertEqual(email.value as? String ?? "", "")
        XCTAssertEqual(secret.value as? String ?? "", "")
        capture("blocked")
        app.buttons["Anon"].tap()
        XCTAssertTrue(app.buttons["Back to email sign in"].waitForExistence(timeout: 2))
        XCTAssertEqual(email.label, "Account ID")
        XCTAssertFalse(app.buttons["Google"].exists)
        capture("anonymous")
        email.tap()
        email.typeText("sample")
        app.coordinate(withNormalizedOffset: CGVector(dx: 0.06, dy: 0.135)).tap()
        XCTAssertTrue(keyboard.waitForNonExistence(timeout: 2))
        app.buttons["Back to email sign in"].tap()
        XCTAssertTrue(app.buttons["Google"].waitForExistence(timeout: 2))
        XCTAssertEqual(email.value as? String ?? "", "")
        XCTAssertEqual(email.label, "Email")
        XCTAssertTrue(app.staticTexts[notice].exists)
    }

    func testRestartDoesNotRestoreInput() {
        let app = start()
        app.buttons["Anon"].tap()
        let account = app.textFields["login-identifier"]
        account.tap()
        account.typeText("example")
        app.terminate()
        app.launch()
        XCTAssertTrue(account.waitForExistence(timeout: 7))
        XCTAssertEqual(account.label, "Email")
        XCTAssertEqual(account.value as? String ?? "", "")
        XCTAssertTrue(app.staticTexts[notice].exists)
    }

    func testProvidersStayOffline() {
        let app = start()
        for label in ["GitHub", "Google", "Apple"] {
            app.buttons[label].tap()
            XCTAssertTrue(app.staticTexts[warning].waitForExistence(timeout: 2))
            XCTAssertEqual(app.state, .runningForeground)
            app.buttons["Anon"].tap()
            app.buttons["Back to email sign in"].tap()
            XCTAssertTrue(app.staticTexts[notice].waitForExistence(timeout: 2))
        }
    }
}
