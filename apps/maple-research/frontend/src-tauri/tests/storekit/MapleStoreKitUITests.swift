import Foundation
import StoreKit
import StoreKitTest
import XCTest

private enum HarnessFailure: Error {
    case configurationNotApplied
    case invalidFixtureResponse
    case staleFixtureJournal
}

// BEGIN SNAPSHOT PARSER: Foundation-only code also exercised by the host fixtures.
private enum StoreKitSnapshotError: Error {
    case snapshotTooLarge, missingStatus, conflictingStatus, invalidCertificateSource
}

private func storeKitStatusSnapshot(_ snapshot: String) throws -> [String: Any] {
    let bytes = Array(snapshot.utf8)
    guard bytes.count <= 2_000_000 else { throw StoreKitSnapshotError.snapshotTooLarge }
    let prefixes = [Array("label: '".utf8), Array("value: ".utf8)]
    var found: [String: Any]?
    var canonical: Data?
    var offset = 0
    while offset < bytes.count {
        guard let prefix = prefixes.first(where: {
            offset + $0.count <= bytes.count && bytes[offset..<(offset + $0.count)].elementsEqual($0)
        }) else { offset += 1; continue }
        offset += prefix.count
        // XCTest emits full JSON in the quoted label and may truncate its value.
        if prefix == prefixes[1], offset < bytes.count, bytes[offset] == 39 { offset += 1 }
        while offset < bytes.count && [9, 10, 13, 32].contains(bytes[offset]) { offset += 1 }
        guard offset < bytes.count, bytes[offset] == 123 else { continue }
        let start = offset
        var depth = 0
        var quoted = false
        var escaped = false
        var end: Int?
        for index in start..<min(bytes.count, start + 65_536) {
            let byte = bytes[index]
            if quoted {
                if escaped { escaped = false }
                else if byte == 92 { escaped = true }
                else if byte == 34 { quoted = false }
            } else if byte == 34 { quoted = true }
            else if byte == 123 { depth += 1 }
            else if byte == 125 {
                depth -= 1
                if depth == 0 { end = index + 1; break }
            }
        }
        guard let end,
              let object = try? JSONSerialization.jsonObject(with: Data(bytes[start..<end])) as? [String: Any],
              object["purchaseStatus"] is String else { continue }
        let encoded = try JSONSerialization.data(withJSONObject: object, options: [.sortedKeys])
        if let canonical, canonical != encoded { throw StoreKitSnapshotError.conflictingStatus }
        found = object
        canonical = encoded
        offset = end
    }
    guard let found else { throw StoreKitSnapshotError.missingStatus }
    return found
}

private func storeKitCertificateFromSnapshot(_ object: [String: Any]) throws -> Data {
    let verifiedRecovery = object["certificateSource"] as? String == "verified_recovery"
        && object["signedTransactionsPresent"] as? Bool == true
        && (object["transactionCount"] as? Int ?? 0) > 0
    guard object["environment"] as? String == "Xcode",
          object["purchaseStatus"] as? String == "success" || verifiedRecovery,
          let encoded = object["localSigningCertificate"] as? String,
          let certificate = Data(base64Encoded: encoded), !certificate.isEmpty else {
        throw StoreKitSnapshotError.invalidCertificateSource
    }
    return certificate
}
// END SNAPSHOT PARSER

private func storeKitStatus(_ app: XCUIApplication) -> [String: Any]? {
    let candidates = app.descendants(matching: .any).matching(NSPredicate(
        format: "label CONTAINS %@ OR value CONTAINS %@", "\"purchaseStatus\"", "\"purchaseStatus\""
    ))
    for element in candidates.allElementsBoundByIndex {
        for text in [element.value as? String, element.label].compactMap({ $0 }) {
            guard let data = text.data(using: .utf8),
                  let object = try? JSONSerialization.jsonObject(with: data) as? [String: Any]
            else { continue }
            return object
        }
    }
    return nil
}

/// Read-only capture from a Maple process already running under Xcode's Run
/// action. This deliberately neither activates SKTestSession nor relaunches Maple.
@MainActor
final class MapleStoreKitCaptureUITests: XCTestCase {
    func testExportPublicSigningCertificate() throws {
        continueAfterFailure = false
        let app = XCUIApplication(bundleIdentifier: try MapleTestCatalog.selected().rawValue)
        XCTAssertEqual(app.state, .runningForeground, "Keep Maple's verified transaction diagnostic screen open")
        let description = app.debugDescription
        let tree = XCTAttachment(string: description)
        tree.name = "Maple-accessibility-state"
        tree.lifetime = .keepAlways
        add(tree)
        // Parse this one actual AX snapshot. No additional element queries or
        // screenshot requests are needed to export the public certificate.
        let object = try storeKitStatusSnapshot(description)
        // Recovery can expose a native-verified transaction without making a
        // new purchase. Export its certificate without changing purchaseStatus.
        let certificate = try storeKitCertificateFromSnapshot(object)
        let attachment = XCTAttachment(data: certificate, uniformTypeIdentifier: "public.data")
        attachment.name = "MapleStoreKitSigningCertificate.cer"
        attachment.lifetime = .keepAlways
        add(attachment)
        let statusData = try JSONSerialization.data(withJSONObject: object, options: [.prettyPrinted, .sortedKeys])
        let statusAttachment = XCTAttachment(data: statusData, uniformTypeIdentifier: "public.json")
        statusAttachment.name = "Maple-diagnostic-status.json"
        statusAttachment.lifetime = .keepAlways
        add(statusAttachment)
    }
}

/// Exercises the actual prebuilt Maple WebView -> Tauri -> StoreKit bridge.
/// run.py must set UITargetAppPath to Maple.app, so SKTestSession targets Maple
/// rather than the build-only placeholder application.
@MainActor
final class MapleStoreKitUITests: XCTestCase {
    private var session: SKTestSession!
    private var app: XCUIApplication!
    private var bundle = MapleTestCatalog.standard.rawValue
    private var proMonthly: String { "\(bundle).pro.monthly" }

    override func setUp() async throws {
        continueAfterFailure = false
        let catalog = try MapleTestCatalog.selected()
        bundle = catalog.rawValue
        session = try catalog.session(for: self)
        session.resetToDefaultState()
        session.clearTransactions()
        XCTAssertTrue(session.allTransactions().isEmpty, "StoreKit transaction history did not clear")
        session.disableDialogs = true
        session.timeRate = .realTime
        session.storefront = "USA"
        // Fail before UI automation when StoreKit's control channel is broken.
        // Property setters can log an error without throwing.
        try await session.setSimulatedError(.generic(.userCancelled), forAPI: .purchase)
        let echoed = await session.simulatedError(forAPI: .purchase)
        guard echoed == SKTestFailures.Purchase.generic(.userCancelled) else {
            XCTFail("StoreKit configuration control did not round-trip; Maple was not launched")
            throw HarnessFailure.configurationNotApplied
        }
        try await session.setSimulatedError(nil, forAPI: .purchase)
        guard await session.simulatedError(forAPI: .purchase) == nil else {
            XCTFail("StoreKit simulated purchase error did not clear; Maple was not launched")
            throw HarnessFailure.configurationNotApplied
        }
        app = XCUIApplication()
        app.launch()
        XCTAssertTrue(button("Load products").waitForExistence(timeout: 30), "Expected the experiment-enabled Maple build, not the placeholder or production paywall")
        button("Load products").tap()
        assertText(proMonthly)
    }

    override func tearDownWithError() throws {
        if let app {
            let screenshot = XCTAttachment(screenshot: app.screenshot())
            screenshot.name = name
            screenshot.lifetime = .keepAlways
            add(screenshot)
            app.terminate()
        }
        session?.resetToDefaultState()
    }

    func test01CatalogAndStorefront() throws {
        let expected = [proMonthly, "\(bundle).max.monthly",
                        "\(bundle).pro.yearly"] +
            [20000, 40000, 100000, 400000].map { "\(bundle).credits.\($0)" }
        assertStatus("productIDs", file: #filePath, line: #line) { value in
            guard let ids = value as? [String] else { return false }
            return ids.count == expected.count && Set(ids) == Set(expected)
        }
        assertJSON("storefront", string: "USA")
        session.storefront = "CAN"
        assertJSON("storefront", string: "CAN")
        XCTAssertTrue(session.allTransactions().isEmpty)
    }

    func test02SigningCertificate() async throws {
        // The bootstrap fixture server provides the fixed local account token,
        // but accepts no transactions until this public certificate is pinned.
        try await requireFreshFixture(allowBootstrap: true)
        button("Purchase Pro").tap()
        assertJSON("purchaseStatus", string: "success")
        assertJSON("environment", string: "Xcode")
        assertJSON("unfinishedCount", number: 1)
        let purchased = try purchaseIdentity()
        try await assertJournal(purchased, present: false)
        let object = try XCTUnwrap(storeKitStatus(app))
        let encoded = try XCTUnwrap(object["localSigningCertificate"] as? String)
        let certificate = try XCTUnwrap(Data(base64Encoded: encoded))
        let attachment = XCTAttachment(data: certificate, uniformTypeIdentifier: "public.data")
        attachment.name = "MapleStoreKitSigningCertificate.cer"
        attachment.lifetime = .keepAlways
        add(attachment)
    }

    func test02PurchaseAcknowledgmentThenFinish() async throws {
        try await requireFreshFixture()
        try await fixtureMode("ok")
        button("Purchase Pro").tap()
        assertJSON("purchaseStatus", string: "success")
        assertJSON("unfinishedCount", number: 1)
        XCTAssertEqual(session.allTransactions().count, 1)
        let purchased = try purchaseIdentity()
        try await assertJournal(purchased, present: false)
        button("Recover purchases").tap()
        assertJSON("acknowledgedCount", number: 1)
        assertJSON("acknowledgedTransactionId", string: purchased.id)
        assertJSON("unfinishedCount", number: 0)
        try await assertJournal(purchased, present: true)
    }

    func test03FailureRelaunchAndRecovery() async throws {
        try await requireFreshFixture()
        try await fixtureMode("unavailable")
        button("Purchase Pro").tap()
        assertJSON("unfinishedCount", number: 1)
        let purchased = try purchaseIdentity()
        try await assertJournal(purchased, present: false)
        button("Recover purchases").tap()
        assertText("storekit_recovery_incomplete")
        button("List transactions").tap()
        assertJSON("unfinishedCount", number: 1)
        try await assertJournal(purchased, present: false)

        app.terminate()
        app.launch()
        XCTAssertTrue(button("List transactions").waitForExistence(timeout: 30))
        button("List transactions").tap()
        assertJSON("unfinishedCount", number: 1)
        try await assertJournal(purchased, present: false)
        try await fixtureMode("ok")
        button("Recover purchases").tap()
        assertJSON("acknowledgedCount", number: 1)
        assertJSON("acknowledgedTransactionId", string: purchased.id)
        assertJSON("unfinishedCount", number: 0)
        try await assertJournal(purchased, present: true)
    }

    func test04PendingApprovalUsesListener() async throws {
        try await requireFreshFixture()
        try await fixtureMode("ok")
        assertJSON("listenersReady", bool: true)
        button("Toggle automatic recovery").tap()
        assertJSON("automaticRecovery", bool: true)
        session.askToBuyEnabled = true
        button("Purchase Pro").tap()
        assertJSON("purchaseStatus", string: "pending")
        let pending = try XCTUnwrap(session.allTransactions().first(where: { $0.pendingAskToBuyConfirmation }))
        let pendingIdentity = JournalIdentity(id: String(pending.identifier),
                                             originalID: String(pending.originalTransactionIdentifier), productID: pending.productIdentifier)
        try await assertJournal(pendingIdentity, present: false)
        try session.approveAskToBuyTransaction(identifier: pending.identifier)
        assertStatus("listenerCount", file: #filePath, line: #line) { ($0 as? Int ?? 0) >= 1 }
        assertStatus("acknowledgedCount", file: #filePath, line: #line) { ($0 as? Int ?? 0) >= 1 }
        assertJSON("unfinishedCount", number: 0)
        let status = try XCTUnwrap(storeKitStatus(app))
        let listenerID = try XCTUnwrap(status["listenerTransactionId"] as? String)
        XCTAssertEqual(status["acknowledgedTransactionId"] as? String, listenerID)
        let approved = try XCTUnwrap(session.allTransactions().first { String($0.identifier) == listenerID })
        try await assertJournal(JournalIdentity(id: listenerID,
                                               originalID: String(approved.originalTransactionIdentifier), productID: approved.productIdentifier),
                                present: true)
        // Initial UI state is zero, so it cannot prove finishing. A cold launch
        // removes cached fields; only a new successful native query sets them.
        app.terminate()
        app.launch()
        XCTAssertTrue(button("List transactions").waitForExistence(timeout: 30))
        let initial = try XCTUnwrap(storeKitStatus(app))
        XCTAssertNil(initial["signedTransactionsPresent"])
        button("List transactions").tap()
        assertJSON("signedTransactionsPresent", bool: true)
        let refreshed = try XCTUnwrap(storeKitStatus(app))
        XCTAssertTrue(refreshed["error"] is NSNull)
        let unfinished = try XCTUnwrap(refreshed["unfinishedTransactionIds"] as? [String])
        XCTAssertFalse(unfinished.contains(listenerID), "Approved transaction remained unfinished after acknowledgment")
        XCTAssertTrue(unfinished.isEmpty)
    }

    func test05CancelledPurchase() async throws {
        try await requireFreshFixture(allowBootstrap: true)
        try await session.setSimulatedError(.generic(.userCancelled), forAPI: .purchase)
        let echoed = await session.simulatedError(forAPI: .purchase)
        XCTAssertEqual(echoed, .generic(.userCancelled))
        button("Purchase Pro").tap()
        assertJSON("purchaseStatus", string: "cancelled")
        XCTAssertTrue(session.allTransactions().isEmpty)
        button("List transactions").tap()
        assertJSON("unfinishedCount", number: 0)
        let status = try await fixtureJSON("/__test__/status")
        XCTAssertTrue(try journalRecords(status).isEmpty)
    }

    func test06ConsumableOutageRecoveryAndRepeat() async throws {
        try await requireFreshFixture()
        let product = "\(bundle).credits.20000"
        try await fixtureMode("unavailable")
        button("Purchase credits").tap()
        assertJSON("unfinishedCount", number: 1)
        let first = try purchaseIdentity(product: product)
        try await assertJournal(first, present: false)
        button("Recover purchases").tap()
        assertText("storekit_recovery_incomplete")
        try await assertJournal(first, present: false)
        app.terminate()
        app.launch()
        XCTAssertTrue(button("Load products").waitForExistence(timeout: 30))
        button("Load products").tap()
        assertText(product)
        try await fixtureMode("ok")
        button("Recover purchases").tap()
        assertJSON("acknowledgedTransactionId", string: first.id)
        assertJSON("unfinishedCount", number: 0)
        try await assertJournal(first, present: true)
        button("Purchase credits").tap()
        assertJSON("unfinishedCount", number: 1)
        let second = try purchaseIdentity(product: product)
        XCTAssertNotEqual(first.id, second.id)
        try await assertJournal(second, present: false)
        button("Recover purchases").tap()
        assertJSON("acknowledgedTransactionId", string: second.id)
        assertJSON("unfinishedCount", number: 0)
        try await assertJournal(first, present: true)
        try await assertJournal(second, present: true)
    }

    func test07CreditCheckoutRetryAndBalance() async throws {
        try await requireFreshFixture()
        button("Credit checkout").tap()
        assertText("Buy extra credits")
        // WebKit exposes HTML buttons with aria-pressed as switches in the iOS accessibility tree.
        XCTAssertTrue(app.switches["20,000 credits for $23.00"].waitForExistence(timeout: 15))
        let secondPack = app.switches["40,000 credits for $46.00"]
        XCTAssertTrue(secondPack.waitForExistence(timeout: 10))
        XCTAssertTrue(app.switches["100,000 credits for $114.99"].exists)
        XCTAssertTrue(app.switches["400,000 credits for $459.99"].exists)
        XCTAssertFalse(button("Pay with Card").exists)
        XCTAssertFalse(button("Pay with Bitcoin").exists)
        secondPack.tap()
        let pay = button("Buy for $46.00")
        XCTAssertTrue(pay.waitForExistence(timeout: 10))
        captureCheckout("Maple-credit-checkout")
        try await fixtureMode("unavailable")
        pay.tap()
        XCTAssertTrue(button("Retry confirmation").waitForExistence(timeout: 20))
        XCTAssertFalse(pay.isEnabled)
        captureCheckout("Maple-credit-retry")
        XCTAssertEqual(session.allTransactions().count, 1)
        let before = try journalRecords(try await fixtureJSON("/__test__/status"))
        XCTAssertTrue(before.isEmpty)
        try await fixtureMode("ok")
        button("Retry confirmation").tap()
        XCTAssertTrue(app.staticTexts["40,000"].waitForExistence(timeout: 20))
        XCTAssertEqual(session.allTransactions().count, 1, "Retry must never charge again")
        assertText("Apple purchases checked")
        captureCheckout("Maple-credit-confirmed")
        pay.tap()
        XCTAssertTrue(app.staticTexts["80,000"].waitForExistence(timeout: 20))
        assertText("40,000 credits added")
        captureCheckout("Maple-credit-repeat")
        let purchases = session.allTransactions()
        XCTAssertEqual(purchases.count, 2)
        XCTAssertEqual(Set(purchases.map(\.identifier)).count, 2)
        for tx in purchases {
            XCTAssertEqual(tx.productIdentifier, "\(bundle).credits.40000")
            try await assertJournal(JournalIdentity(id: String(tx.identifier),
                originalID: String(tx.originalTransactionIdentifier), productID: tx.productIdentifier), present: true)
        }
    }

    func test08BuyAllCreditPacks() async throws {
        try await requireFreshFixture()
        button("Credit checkout").tap()
        let offers = [
            ("20,000", "$23.00", "20,000"),
            ("40,000", "$46.00", "60,000"),
            ("100,000", "$114.99", "160,000"),
            ("400,000", "$459.99", "560,000"),
        ]
        for (index, offer) in offers.enumerated() {
            let (count, price, balance) = offer
            let selector = app.switches["\(count) credits for \(price)"]
            XCTAssertTrue(selector.waitForExistence(timeout: 15))
            selector.tap()
            let pay = button("Buy for \(price)")
            XCTAssertTrue(pay.waitForExistence(timeout: 10))
            pay.tap()
            XCTAssertTrue(app.staticTexts[balance].waitForExistence(timeout: 20))
            assertText("\(count) credits added")
            let expected = "\(bundle).credits." + count.replacingOccurrences(of: ",", with: "")
            let purchases = session.allTransactions()
            XCTAssertEqual(purchases.count, index + 1)
            let tx = try XCTUnwrap(purchases.first { $0.productIdentifier == expected })
            try await assertJournal(JournalIdentity(id: String(tx.identifier),
                originalID: String(tx.originalTransactionIdentifier), productID: expected), present: true)
        }
        captureCheckout("Maple-credit-all-packs")
    }

    func test09CreditApprovalAndRecovery() async throws {
        try await requireFreshFixture()
        session.askToBuyEnabled = true
        button("Credit checkout").tap()
        let pay = button("Buy for $23.00")
        XCTAssertTrue(pay.waitForExistence(timeout: 15))
        pay.tap()
        assertText("Purchase pending")
        let pending = try XCTUnwrap(session.allTransactions().first { $0.pendingAskToBuyConfirmation })
        XCTAssertEqual(pending.productIdentifier, "\(bundle).credits.20000")
        let before = try journalRecords(try await fixtureJSON("/__test__/status"))
        XCTAssertTrue(before.isEmpty)
        try session.approveAskToBuyTransaction(identifier: pending.identifier)
        XCTAssertTrue(app.staticTexts["20,000"].waitForExistence(timeout: 20))
        assertText("Your extra credit balance has been updated.")
        XCTAssertFalse(app.staticTexts.matching(NSPredicate(format: "label CONTAINS %@", "Purchase pending")).firstMatch.exists)
        captureCheckout("Maple-credit-approved")
        let records = try journalRecords(try await fixtureJSON("/__test__/status"))
        XCTAssertEqual(records.count, 1)
        XCTAssertEqual(records.first?["product_id"] as? String, pending.productIdentifier)
        app.terminate()
        app.launch()
        XCTAssertTrue(button("List transactions").waitForExistence(timeout: 30))
        button("List transactions").tap()
        assertJSON("signedTransactionsPresent", bool: true)
        assertJSON("unfinishedCount", number: 0)
    }

    // Opt in on an English iOS Simulator. Check Xcode's test disclosure and
    // exact product details before interacting with either system dialog.
    func test10CreditPaymentSheet() async throws {
        try await requireFreshFixture()
        try await fixtureMode("webhook_only")
        session.disableDialogs = false
        XCTAssertFalse(session.disableDialogs)
        button("Credit checkout").tap()
        let pay = button("Buy for $23.00")
        XCTAssertTrue(pay.waitForExistence(timeout: 15))
        let system = XCUIApplication(bundleIdentifier: "com.apple.springboard")
        let purchase = system.buttons["Purchase"].firstMatch

        // SpringBoard can remove transient elements as the sheet slides in.
        // Read a single snapshot per attempt so a disappearing index cannot
        // fail the test or mix labels from two different payment sheets.
        func requireSheet(_ matches: ([String]) -> Bool) async throws {
            let deadline = ContinuousClock.now + .seconds(5)
            repeat {
                var pending = [try system.snapshot()]
                var labels: [String] = []
                while let element = pending.popLast() {
                    if element.elementType == .staticText { labels.append(element.label) }
                    pending.append(contentsOf: element.children)
                }
                if matches(labels) { return }
                try await Task.sleep(for: .milliseconds(100))
            } while ContinuousClock.now < deadline
            throw HarnessFailure.configurationNotApplied
        }

        func captureSheet(_ name: String) async throws {
            // The accessibility tree is ready before the sheet finishes animating.
            // Delay the attachment only. Assertions above use the actual UI state.
            try await Task.sleep(nanoseconds: 600_000_000)
            let screen = XCTAttachment(screenshot: XCUIScreen.main.screenshot())
            screen.name = "Maple-local-credit-sheet-\(name)"
            screen.lifetime = .keepAlways
            add(screen)
        }

        func openSheet() async throws {
            let ready = XCTNSPredicateExpectation(predicate: NSPredicate(format: "enabled == true"), object: pay)
            await fulfillment(of: [ready], timeout: 15)
            pay.tap()
            XCTAssertTrue(purchase.waitForExistence(timeout: 15))
            try await requireSheet { labels in
                labels.contains("Xcode") && labels.contains("20,000 Maple credits")
                    && labels.contains("$23.00") && labels.contains("One-time charge")
                    && labels.contains(where: { $0.contains("You will not be charged") })
            }
            let records = try journalRecords(try await fixtureJSON("/__test__/status"))
            XCTAssertTrue(records.isEmpty)
        }

        try await openSheet()
        system.buttons["close"].firstMatch.tap()
        XCTAssertTrue(purchase.waitForNonExistence(timeout: 10))
        XCTAssertTrue(app.staticTexts["0"].waitForExistence(timeout: 10))

        try await openSheet()
        try await captureSheet("confirm")
        purchase.tap()
        let dismiss = system.buttons["OK"].firstMatch
        XCTAssertTrue(dismiss.waitForExistence(timeout: 15))
        try await requireSheet { labels in
            labels.contains(where: { $0.contains("Environment: Xcode") && $0.contains("successful") })
        }
        try await captureSheet("success")
        dismiss.tap()
        XCTAssertTrue(app.staticTexts["20,000"].waitForExistence(timeout: 20))
        assertText("20,000 credits added")
        XCTAssertFalse(button("Retry confirmation").exists)
        let state = try await fixtureJSON("/__test__/status")
        XCTAssertEqual(state["delivery_checks"] as? [Int], [2])
        let records = try journalRecords(state)
        XCTAssertEqual(records.count, 1)
        XCTAssertEqual(records.first?["product_id"] as? String, "\(bundle).credits.20000")
        XCTAssertEqual(session.allTransactions().count, 1)
        captureCheckout("Maple-credit-after-sheet")
    }

    func test11CreditCheckoutWithConflictingSubscription() async throws {
        try await requireFreshFixture()
        // Leave a different account's expired subscription unfinished before
        // launching the actual credit checkout and its recovery listener.
        app.terminate()
        let otherAccount = UUID()
        let old = try await session.buyProduct(identifier: proMonthly, options: [.appAccountToken(otherAccount)])
        XCTAssertEqual(old.appAccountToken, otherAccount)
        try session.expireSubscription(productIdentifier: proMonthly)
        app.launch()
        XCTAssertTrue(button("Credit checkout").waitForExistence(timeout: 30))
        button("Credit checkout").tap()
        let pay = button("Buy for $23.00")
        XCTAssertTrue(pay.waitForExistence(timeout: 15))
        // Catalog loading and receipt recovery run independently.
        var rejection: [String: Any]?
        for _ in 0..<50 {
            rejection = try await fixtureJSON("/__test__/status")["last_rejection"] as? [String: Any]
            if rejection != nil { break }
            try await Task.sleep(for: .milliseconds(100))
        }
        let conflict = try XCTUnwrap(rejection)
        XCTAssertEqual(conflict["status"] as? Int, 409)
        XCTAssertEqual(conflict["code"] as? String, "wrong_account_token")
        XCTAssertTrue(pay.wait(for: \.isEnabled, toEqual: true, timeout: 10))
        XCTAssertFalse(button("Retry confirmation").exists)
        captureCheckout("Maple-credit-subscription-conflict")

        // A real credit confirmation failure must still block a second order.
        try await fixtureMode("unavailable")
        pay.tap()
        let retry = button("Retry confirmation")
        XCTAssertTrue(retry.waitForExistence(timeout: 20))
        XCTAssertFalse(pay.isEnabled)
        XCTAssertEqual(session.allTransactions().count, 2)
        try await fixtureMode("ok")
        retry.tap()
        XCTAssertTrue(app.staticTexts["20,000"].waitForExistence(timeout: 20))
        XCTAssertTrue(retry.waitForNonExistence(timeout: 10))
        XCTAssertTrue(pay.isEnabled)
        XCTAssertEqual(session.allTransactions().count, 2)
        let records = try journalRecords(try await fixtureJSON("/__test__/status"))
        XCTAssertEqual(records.count, 1)
        XCTAssertEqual(records.first?["product_id"] as? String, "\(bundle).credits.20000")
        captureCheckout("Maple-credit-recovered-with-subscription-conflict")

        app.terminate()
        app.launch()
        XCTAssertTrue(button("List transactions").waitForExistence(timeout: 30))
        button("List transactions").tap()
        assertJSON("unfinishedCount", number: 1)
        XCTAssertEqual(storeKitStatus(app)?["unfinishedTransactionIds"] as? [String], [String(old.id)])
    }

    func test12CreditConfirmationAfterCommit() async throws {
        try await requireFreshFixture()
        try await fixtureMode("fail_after_credit_commit")
        button("Credit checkout").tap()
        let pay = button("Buy for $23.00")
        XCTAssertTrue(pay.waitForExistence(timeout: 15))
        for (index, balance) in ["20,000", "40,000"].enumerated() {
            pay.tap()
            // The first response for each transaction fails *after* the grant.
            // Recover in this checkout without Retry, relaunch or a new order.
            guard app.staticTexts[balance].waitForExistence(timeout: 12) else {
                XCTFail("The confirmed credit balance did not appear automatically")
                return
            }
            assertText("20,000 credits added")
            XCTAssertFalse(button("Retry confirmation").exists)
            XCTAssertTrue(pay.isEnabled)
            let purchases = session.allTransactions()
            XCTAssertEqual(purchases.count, index + 1)
            let records = try journalRecords(try await fixtureJSON("/__test__/status"))
            XCTAssertEqual(records.count, index + 1)
            XCTAssertEqual(Set(records.compactMap { $0["transaction_id"] as? String }),
                           Set(purchases.map { String($0.identifier) }))
        }
        app.terminate()
        app.launch()
        XCTAssertTrue(button("List transactions").waitForExistence(timeout: 30))
        button("List transactions").tap()
        assertJSON("unfinishedCount", number: 0)
    }

    func test13CreditCheckoutDuringSlowSubscription() async throws {
        try await requireFreshFixture()
        app.terminate()
        _ = try await session.buyProduct(identifier: proMonthly, options: [.appAccountToken(UUID())])
        try session.expireSubscription(productIdentifier: proMonthly)
        try await fixtureMode("hold_account_conflict")
        app.launch()
        XCTAssertTrue(button("Credit checkout").waitForExistence(timeout: 30))
        button("Credit checkout").tap()
        let pack = app.switches["40,000 credits for $46.00"]
        XCTAssertTrue(pack.waitForExistence(timeout: 15))
        var held = 0
        for _ in 0..<50 {
            held = try await fixtureJSON("/__test__/status")["held_conflicts"] as? Int ?? 0
            if held > 0 { break }
            try await Task.sleep(for: .milliseconds(100))
        }
        XCTAssertGreaterThan(held, 0)
        XCTAssertTrue(pack.isEnabled)
        pack.tap()
        let pay = button("Buy for $46.00")
        XCTAssertTrue(pay.waitForExistence(timeout: 5))
        XCTAssertTrue(pay.isEnabled)
        pay.tap()
        XCTAssertTrue(app.staticTexts["40,000"].waitForExistence(timeout: 10))
        let state = try await fixtureJSON("/__test__/status")
        XCTAssertGreaterThan(state["held_conflicts"] as? Int ?? 0, 0)
        let records = try journalRecords(state)
        XCTAssertEqual(records.count, 1)
        XCTAssertEqual(records.first?["product_id"] as? String, "\(bundle).credits.40000")
        try await fixtureMode("ok")
        assertText("40,000 credits added")
        XCTAssertFalse(button("Retry confirmation").exists)
        XCTAssertEqual(session.allTransactions().count, 2)
    }

    func test14CreditRecoveryWithoutAnotherTap() async throws {
        try await requireFreshFixture()
        try await fixtureMode("unavailable")
        button("Credit checkout").tap()
        let pay = button("Buy for $23.00")
        XCTAssertTrue(pay.waitForExistence(timeout: 15))
        pay.tap()
        let retry = button("Retry confirmation")
        XCTAssertTrue(retry.waitForExistence(timeout: 15))
        assertText("Maple is confirming your credits automatically")
        XCTAssertFalse(pay.isEnabled)
        let otherPack = app.switches["40,000 credits for $46.00"]
        XCTAssertTrue(otherPack.isEnabled)
        otherPack.tap()
        let next = button("Buy for $46.00")
        XCTAssertTrue(next.waitForExistence(timeout: 5))
        XCTAssertFalse(next.isEnabled)
        try await fixtureMode("ok")
        // No Retry, new purchase, navigation or relaunch.
        XCTAssertTrue(app.staticTexts["20,000"].waitForExistence(timeout: 45))
        XCTAssertTrue(retry.waitForNonExistence(timeout: 5))
        XCTAssertTrue(next.isEnabled)
        captureCheckout("Maple-credit-background-recovered")
        let records = try journalRecords(try await fixtureJSON("/__test__/status"))
        XCTAssertEqual(records.count, 1)
        XCTAssertEqual(records.first?["product_id"] as? String, "\(bundle).credits.20000")
        XCTAssertEqual(session.allTransactions().count, 1)
        app.terminate()
        app.launch()
        XCTAssertTrue(button("List transactions").waitForExistence(timeout: 30))
        button("List transactions").tap()
        assertJSON("unfinishedCount", number: 0)
    }

    func test15CreditDeliveryAfterRejectedReceipt() async throws {
        try await requireFreshFixture()
        try await fixtureMode("webhook_only")
        button("Credit checkout").tap()
        let pay = button("Buy for $23.00")
        XCTAssertTrue(pay.waitForExistence(timeout: 15))
        for (index, balance) in ["20,000", "40,000"].enumerated() {
            pay.tap()
            guard app.staticTexts[balance].waitForExistence(timeout: 12) else {
                captureCheckout("Maple-credit-unconfirmed")
                XCTFail("A committed order never reached the balance")
                return
            }
            assertText("20,000 credits added")
            XCTAssertFalse(button("Retry confirmation").exists)
            XCTAssertTrue(pay.isEnabled)
            let status = try await fixtureJSON("/__test__/status")
            let error = try XCTUnwrap(status["last_rejection"] as? [String: Any])
            XCTAssertEqual(error["status"] as? Int, 400)
            XCTAssertEqual(status["delivery_checks"] as? [Int], Array(repeating: 2, count: index + 1))
            let records = try journalRecords(status)
            let payments = session.allTransactions()
            XCTAssertEqual(payments.count, index + 1)
            XCTAssertEqual(records.count, payments.count)
            XCTAssertEqual(Set(records.compactMap { $0["transaction_id"] as? String }),
                           Set(payments.map { String($0.identifier) }))
        }
        captureCheckout("Maple-credit-delivered")
        app.terminate()
        app.launch()
        XCTAssertTrue(button("List transactions").waitForExistence(timeout: 30))
        button("List transactions").tap()
        assertJSON("unfinishedCount", number: 0)
    }

    func test16CreditMissingNativeReply() async throws {
        try await requireFreshFixture()
        try await fixtureMode("webhook_only")
        button("Drop checkout reply").tap()
        let pay = button("Buy for $23.00")
        XCTAssertTrue(pay.waitForExistence(timeout: 15))
        pay.tap()
        XCTAssertTrue(app.staticTexts["20,000"].waitForExistence(timeout: 15))
        assertText("Apple purchases checked")
        XCTAssertFalse(button("Retry confirmation").exists)
        XCTAssertTrue(pay.isEnabled)
        let records = try journalRecords(try await fixtureJSON("/__test__/status"))
        let payments = session.allTransactions()
        XCTAssertEqual(records.count, 1)
        XCTAssertEqual(payments.count, 1)
        let id = try XCTUnwrap(payments.first?.identifier)
        XCTAssertEqual(records.first?["transaction_id"] as? String, String(id))
        app.terminate()
        app.launch()
        XCTAssertTrue(button("List transactions").waitForExistence(timeout: 30))
        button("List transactions").tap()
        assertJSON("unfinishedCount", number: 0)
    }

    func test17CreditMissingFinishReply() async throws {
        try await requireFreshFixture()
        button("Drop finish reply").tap()
        let pay = button("Buy for $23.00")
        XCTAssertTrue(pay.waitForExistence(timeout: 15))
        pay.tap()
        assertText("Test finish reply dropped")
        assertText("20,000 credits added")
        XCTAssertTrue(app.staticTexts["20,000"].exists)
        XCTAssertFalse(button("Retry confirmation").exists)
        XCTAssertTrue(pay.isEnabled)
        let records = try journalRecords(try await fixtureJSON("/__test__/status"))
        let payments = session.allTransactions()
        XCTAssertEqual(payments.count, 1)
        XCTAssertEqual(records.count, 1)
        let id = try XCTUnwrap(payments.first?.identifier)
        XCTAssertEqual(records.first?["transaction_id"] as? String, String(id))
        app.terminate()
        app.launch()
        XCTAssertTrue(button("List transactions").waitForExistence(timeout: 30))
        button("List transactions").tap()
        assertJSON("unfinishedCount", number: 0)
    }

    private func captureCheckout(_ name: String) {
        let preview = XCTAttachment(screenshot: app.screenshot())
        preview.name = name
        preview.lifetime = .keepAlways
        add(preview)
    }

    private func button(_ label: String) -> XCUIElement {
        app.buttons.matching(identifier: label).firstMatch
    }

    private func assertText(_ text: String, file: StaticString = #filePath, line: UInt = #line) {
        let element = app.staticTexts.matching(NSPredicate(format: "label CONTAINS %@", text)).firstMatch
        XCTAssertTrue(element.waitForExistence(timeout: 20), "Missing expected diagnostic text: \(text)", file: file, line: line)
    }

    private func assertJSON(_ key: String, string value: String, file: StaticString = #filePath, line: UInt = #line) {
        assertStatus(key, file: file, line: line) { $0 as? String == value }
    }

    private func assertJSON(_ key: String, number value: Int, file: StaticString = #filePath, line: UInt = #line) {
        assertStatus(key, file: file, line: line) { $0 as? Int == value }
    }

    private func assertJSON(_ key: String, bool value: Bool, file: StaticString = #filePath, line: UInt = #line) {
        assertStatus(key, file: file, line: line) { $0 as? Bool == value }
    }

    private func assertStatus(_ key: String, file: StaticString, line: UInt, matches: @escaping (Any?) -> Bool) {
        let predicate = NSPredicate { [unowned self] _, _ in matches(storeKitStatus(self.app)?[key]) }
        let expectation = XCTNSPredicateExpectation(predicate: predicate, object: app)
        XCTAssertEqual(XCTWaiter.wait(for: [expectation], timeout: 20), .completed,
                       "Expected exact diagnostic field: \(key)", file: file, line: line)
    }

    private struct JournalIdentity {
        let id: String
        let originalID: String
        let productID: String
    }

    private func purchaseIdentity(product: String? = nil) throws -> JournalIdentity {
        let status = try XCTUnwrap(storeKitStatus(app))
        XCTAssertEqual(status["environment"] as? String, "Xcode")
        XCTAssertEqual(status["purchaseJwsPresent"] as? Bool, true)
        let id = try XCTUnwrap(status["purchaseTransactionId"] as? String)
        let record = try XCTUnwrap(session.allTransactions().first { String($0.identifier) == id })
        XCTAssertEqual(record.productIdentifier, product ?? proMonthly)
        return JournalIdentity(id: id, originalID: String(record.originalTransactionIdentifier), productID: record.productIdentifier)
    }

    private func journalRecords(_ status: [String: Any]) throws -> [[String: Any]] {
        guard status["fixture_only"] as? Bool == true, status["bundle_id"] as? String == bundle,
              let records = status["acknowledged_transactions"] as? [[String: Any]] else {
            XCTFail("Unexpected fixture status schema")
            throw HarnessFailure.invalidFixtureResponse
        }
        return records
    }

    private func requireFreshFixture(allowBootstrap: Bool = false) async throws {
        let status = try await fixtureJSON("/__test__/status")
        let records = try journalRecords(status)
        guard records.isEmpty, status["mode"] as? String == "ok",
              let bootstrap = status["bootstrap_only"] as? Bool,
              allowBootstrap || !bootstrap else {
            XCTFail("Use a fresh fixture process/journal for this case; acknowledgment cases also require a certificate pin")
            throw HarnessFailure.staleFixtureJournal
        }
    }

    private func assertJournal(_ transaction: JournalIdentity, present: Bool) async throws {
        let records = try journalRecords(try await fixtureJSON("/__test__/status"))
        let matches = records.filter { $0["transaction_id"] as? String == transaction.id }
        if present {
            XCTAssertEqual(matches.count, 1, "Expected this exact transaction in the durable fixture journal")
            let record = try XCTUnwrap(matches.first)
            XCTAssertEqual(record["original_transaction_id"] as? String, transaction.originalID)
            XCTAssertEqual(record["product_id"] as? String, transaction.productID)
            XCTAssertEqual(record["environment"] as? String, "Xcode")
        } else {
            XCTAssertTrue(matches.isEmpty, "This transaction must not already be acknowledged")
        }
    }

    private func fixtureMode(_ mode: String) async throws {
        _ = try await fixtureJSON("/__test__/mode", body: ["mode": mode])
    }

    private func fixtureJSON(_ path: String, body: [String: String]? = nil) async throws -> [String: Any] {
        var request = URLRequest(url: URL(string: "http://127.0.0.1:38863" + path)!)
        request.httpMethod = body == nil ? "GET" : "POST"
        request.setValue("application/json", forHTTPHeaderField: "Content-Type")
        request.setValue("1", forHTTPHeaderField: "X-Maple-StoreKit-Fixture")
        request.setValue("storekit-harness", forHTTPHeaderField: "X-Maple-Fixture-Control")
        if let body { request.httpBody = try JSONSerialization.data(withJSONObject: body) }
        request.timeoutInterval = 5
        let (data, response) = try await URLSession.shared.data(for: request)
        guard (response as? HTTPURLResponse)?.statusCode == 200,
              let object = try JSONSerialization.jsonObject(with: data) as? [String: Any] else {
            XCTFail("Local fixture request failed; no acknowledgment proof is available")
            throw HarnessFailure.invalidFixtureResponse
        }
        return object
    }
}
