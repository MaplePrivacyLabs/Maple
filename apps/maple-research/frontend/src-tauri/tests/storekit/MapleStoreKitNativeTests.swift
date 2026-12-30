import StoreKit
import StoreKitTest
import XCTest

@MainActor
final class MapleStoreKitNativeTests: XCTestCase {
    let bundle = MapleTestCatalog.standard.rawValue
    var session: SKTestSession!
    let token = UUID(uuidString: "11111111-1111-4111-8111-111111111111")!
    lazy var client = StoreKitClient(bundle: bundle)
    var listener: Task<Void, Never>?
    var smallest: String { "\(bundle).credits.20000" }

    override func setUp() async throws {
        continueAfterFailure = false
        XCTAssertEqual(Bundle.main.bundleIdentifier, "cloud.opensecret.maple.storekit.harnesshost")
        session = try MapleTestCatalog.standard.session(for: self)
        session.resetToDefaultState()
        session.clearTransactions()
        session.disableDialogs = true
        session.timeRate = .realTime
        session.storefront = "USA"
        XCTAssertTrue(session.disableDialogs)
        try await session.setSimulatedError(.generic(.userCancelled), forAPI: .purchase)
        let echoed = await session.simulatedError(forAPI: .purchase)
        XCTAssertNotNil(echoed)
        try await session.setSimulatedError(nil, forAPI: .purchase)
        listener = Task { for await _ in Transaction.updates { if Task.isCancelled { return } } }
        XCTAssertEqual(session.allTransactions().count, 0)
    }

    override func tearDown() async throws {
        listener?.cancel()
        session?.resetToDefaultState()
    }

    func testCatalog() async throws {
        let credits = [20000, 40000, 100000, 400000].map { "\(bundle).credits.\($0)" }
        let prices = ["23.00", "46.00", "114.99", "459.99"].map { Decimal(string: $0)! }
        let products = try await Product.products(for: credits)
        XCTAssertEqual(products.count, 4)
        for (id, price) in zip(credits, prices) {
            let item = try XCTUnwrap(products.first { $0.id == id })
            XCTAssertEqual(item.type, .consumable)
            XCTAssertTrue(supportsMapleProduct(id: item.id, type: item.type, bundle: bundle))
            XCTAssertNil(item.subscription)
            XCTAssertEqual(item.price, price)
            XCTAssertFalse(item.displayPrice.isEmpty)
        }
        XCTAssertFalse(supportsMapleProduct(id: smallest, type: .autoRenewable, bundle: bundle))
        XCTAssertFalse(supportsMapleProduct(id: smallest, type: .nonConsumable, bundle: bundle))
        XCTAssertFalse(
            supportsMapleProduct(id: "cloud.opensecret.maple.dev.credits.20000", type: .consumable, bundle: bundle))
        XCTAssertFalse(supportsMapleProduct(id: "\(bundle).credits.99999", type: .consumable, bundle: bundle))
        XCTAssertTrue(supportsMapleProduct(id: "\(bundle).pro.monthly", type: .autoRenewable, bundle: bundle))
    }

    func testCanadianStorefrontUsesStoreKitCurrencyAndDisplayPrice() async throws {
        session.storefront = "CAN"
        let catalog = try await client.products([smallest])
        let item = try XCTUnwrap(catalog.products.first)
        let expected = try await Product.products(for: [smallest])
        XCTAssertEqual(item.priceCurrencyCode, "CAD")
        XCTAssertEqual(item.formattedPrice, expected.first?.displayPrice)
        XCTAssertTrue(item.isConsumable)
    }

    func testProductBridgePreservesLocalizedPricesAndTypes() async throws {
        let ids = [20000, 40000, 100000, 400000].map { "\(bundle).credits.\($0)" }
        let subscription = "\(bundle).pro.monthly"
        let rows = try await client.products(ids + [subscription])
        let objects = try XCTUnwrap(
            JSONSerialization.jsonObject(with: JSONEncoder().encode(rows)) as? [String: [[String: Any]]])
        let products = try XCTUnwrap(objects["products"])
        XCTAssertEqual(products.count, 5)
        for id in ids {
            let value = try XCTUnwrap(products.first { $0["productId"] as? String == id })
            XCTAssertEqual(value["isConsumable"] as? Bool, true)
            XCTAssertEqual(value["appEnvironment"] as? String, AppStore.Environment.xcode.rawValue)
            XCTAssertTrue(value["subscriptionPeriod"] is NSNull)
            XCTAssertEqual(value["priceCurrencyCode"] as? String, "USD")
            XCTAssertFalse(try XCTUnwrap(value["formattedPrice"] as? String).isEmpty)
        }
        let sub = try XCTUnwrap(products.first { $0["productId"] as? String == subscription })
        XCTAssertEqual(sub["isConsumable"] as? Bool, false)
        XCTAssertEqual(sub["subscriptionPeriod"] as? String, "P1M")
        let dev = StoreKitClient(bundle: bundle + ".dev")
        let mismatched = try await dev.products(ids)
        XCTAssertTrue(mismatched.products.isEmpty)
        do {
            _ = try await dev.purchase(productId: smallest, appAccountToken: token.uuidString)
            XCTFail("Wrong bundle was purchasable")
        } catch IapFailure.unsupportedProduct {}
    }

    func testDevCatalogAndDeliveryAreBoundToTheDevBundle() async throws {
        let devBundle = MapleTestCatalog.dev.rawValue
        session = try MapleTestCatalog.dev.session(for: self)
        session.resetToDefaultState()
        session.clearTransactions()
        session.disableDialogs = true
        session.storefront = "USA"
        let dev = StoreKitClient(bundle: devBundle)
        let ids = [20000, 40000, 100000, 400000].map { "\(devBundle).credits.\($0)" }
        let catalog = try await dev.products(ids)
        XCTAssertEqual(Set(catalog.products.map(\.productId)), Set(ids))
        XCTAssertTrue(catalog.products.allSatisfy { $0.isConsumable && $0.appEnvironment == nil })
        let result = try await dev.purchase(productId: ids[0], appAccountToken: token.uuidString)
        guard case .success(let tx) = result else { return XCTFail("Missing Dev purchase") }
        XCTAssertEqual(tx.productId, ids[0])
        guard case .verified(let actual) = await Transaction.latest(for: ids[0]) else {
            return XCTFail("Missing verified Dev transaction")
        }
        XCTAssertEqual(actual.appAccountToken, token)
        XCTAssertEqual(actual.environment, .xcode)
        let pending = await dev.getSignedTransactions()
        XCTAssertEqual(pending.unfinishedTransactionIds, [tx.transactionId])
        try await dev.finishTransaction(tx.transactionId)
        let complete = await dev.getSignedTransactions()
        XCTAssertTrue(complete.transactions.isEmpty)
    }

    func testAllPacksLeaveNoEntitlementAfterAcknowledgement() async throws {
        for size in [20000, 40000, 100000, 400000] {
            let tx = try await purchase("\(bundle).credits.\(size)")
            XCTAssertEqual(tx.creditEnvironment, "Xcode")
            guard case .verified(let transaction) = await Transaction.latest(for: tx.productId) else {
                return XCTFail("Missing signed purchase price")
            }
            let products = try await Product.products(for: [tx.productId])
            let offer = try XCTUnwrap(products.first)
            XCTAssertEqual(transaction.id.description, tx.transactionId)
            XCTAssertEqual(transaction.currency?.identifier, "USD")
            XCTAssertEqual(transaction.price, offer.price)
            try await client.finishTransaction(tx.transactionId)
            let rows = await client.getSignedTransactions()
            XCTAssertTrue(rows.transactions.isEmpty)
            XCTAssertTrue(rows.unfinishedTransactionIds.isEmpty)
        }
    }

    func testSubscriptionStaysCurrentAfterBuyingCredits() async throws {
        let id = "\(bundle).pro.monthly"
        let result = try await client.purchase(productId: id, appAccountToken: token.uuidString)
        guard case .success(let subscription) = result else { return XCTFail("No subscription") }
        XCTAssertTrue(subscription.isAutoRenewable)
        try await client.finishTransaction(subscription.transactionId)
        let credits = try await purchase(smallest)
        try await client.finishTransaction(credits.transactionId)
        let rows = await client.getSignedTransactions()
        XCTAssertTrue(rows.unfinishedTransactionIds.isEmpty)
        XCTAssertEqual(rows.transactions.map { $0.productId }, [id])
    }

    func testCancellationLeavesNoCreditTransaction() async throws {
        try await session.setSimulatedError(.generic(.userCancelled), forAPI: .purchase)
        let result = try await client.purchase(productId: smallest, appAccountToken: token.uuidString)
        guard case .cancelled = result else { return XCTFail("Expected cancellation") }
        XCTAssertTrue(session.allTransactions().isEmpty)
        let rows = await client.getSignedTransactions()
        XCTAssertTrue(rows.transactions.isEmpty)
        XCTAssertTrue(rows.unfinishedTransactionIds.isEmpty)
    }

    func purchase(_ product: String) async throws -> SignedTransactionPayload {
        let result = try await client.purchase(productId: product, appAccountToken: token.uuidString)
        guard case .success(let tx) = result else { throw IapFailure.unknownPurchaseResult }
        XCTAssertEqual(tx.transactionId, tx.originalTransactionId)
        XCTAssertEqual(tx.productId, product)
        XCTAssertFalse(tx.isAutoRenewable)
        let body = tx.jws.split(separator: ".")
        XCTAssertEqual(body.count, 3)
        let live = await client.getSignedTransactions()
        XCTAssertTrue(
            live.transactions.contains { $0.transactionId == tx.transactionId && $0.productId == product })
        XCTAssertTrue(live.unfinishedTransactionIds.contains(tx.transactionId))
        guard case .verified(let actual) = await Transaction.latest(for: product) else {
            throw IapFailure.verificationFailed
        }
        XCTAssertEqual(actual.environment, .xcode)
        XCTAssertEqual(actual.appAccountToken, token)
        XCTAssertEqual(actual.purchasedQuantity, 1)
        XCTAssertEqual(actual.productType, .consumable)
        return tx
    }

    func testDeferredFinishRecoveryAndRepeat() async throws {
        let a = try await purchase(smallest)
        let replacement = StoreKitClient(bundle: bundle)
        let snapshot = await replacement.getSignedTransactions()
        XCTAssertTrue(snapshot.unfinishedTransactionIds.contains(a.transactionId))
        try await replacement.finishTransaction(a.transactionId)
        let done = await replacement.getSignedTransactions()
        XCTAssertFalse(done.unfinishedTransactionIds.contains(a.transactionId))
        let b = try await purchase(smallest)
        XCTAssertNotEqual(a.transactionId, b.transactionId)
        do { try await replacement.finishTransaction(a.transactionId) } catch IapFailure.transactionNotFound
        { /* finished consumables may be omitted from history */  }
        let afterRetry = await replacement.getSignedTransactions()
        XCTAssertEqual(afterRetry.unfinishedTransactionIds, [b.transactionId])
        try await client.finishTransaction(b.transactionId)
        let final = await replacement.getSignedTransactions()
        XCTAssertTrue(final.unfinishedTransactionIds.isEmpty)
        XCTAssertEqual(session.allTransactions().filter { $0.productIdentifier == smallest }.count, 2)
    }

    func testVerifiedCreditCanFinishWhenStoreKitStopsListingIt() async throws {
        // Hide every finish lookup without deleting Apple's test transaction.
        // A separate observer checks the real queue before and after finish.
        let observer = StoreKitClient(bundle: bundle)
        let buyer = StoreKitClient(bundle: bundle, finishSources: [])
        let first = try await buyer.purchase(productId: smallest, appAccountToken: token.uuidString)
        guard case .success(let paid) = first else { return XCTFail("No verified credit") }
        let fresh = StoreKitClient(bundle: bundle, finishSources: [])
        do {
            try await fresh.finishTransaction(paid.transactionId)
            XCTFail("An unknown credit transaction must not count as finished")
        } catch IapFailure.transactionNotFound {}
        let before = await observer.getSignedTransactions()
        XCTAssertEqual(before.unfinishedTransactionIds, [paid.transactionId])
        try await buyer.finishTransaction(paid.transactionId)
        let after = await observer.getSignedTransactions()
        XCTAssertTrue(after.unfinishedTransactionIds.isEmpty)

        let second = try await purchase(smallest)
        // Retrying a lost finish response must not require a history entry.
        try await buyer.finishTransaction(paid.transactionId)
        let snapshot = await fresh.getSignedTransactions()
        XCTAssertEqual(snapshot.unfinishedTransactionIds, [second.transactionId])
        try await fresh.finishTransaction(second.transactionId)
        let done = await observer.getSignedTransactions()
        XCTAssertTrue(done.unfinishedTransactionIds.isEmpty)
    }

    func testMissingCreditReplyIsScopedToThePurchasingAccountAndPack() async throws {
        let paid = try await purchase(smallest)
        let empty = SignedTransactionsPayload(transactions: [], unfinishedTransactionIds: [])
        let request = PurchaseArgs(productId: smallest, appAccountToken: token.uuidString)
        let other = PurchaseArgs(productId: smallest, appAccountToken: UUID().uuidString)
        let wrongPack = PurchaseArgs(productId: "\(bundle).credits.40000", appAccountToken: token.uuidString)
        for query in [nil, other, wrongPack] {
            let absent = await client.supplementMissingReply(empty, recoverCredit: query)
            XCTAssertTrue(absent.transactions.isEmpty)
        }
        let unknown = SignedTransactionsPayload(transactions: [], unfinishedTransactionIds: [paid.transactionId])
        let unverified = await client.supplementMissingReply(unknown, recoverCredit: request)
        XCTAssertTrue(unverified.transactions.isEmpty)
        let recovered = await client.supplementMissingReply(empty, recoverCredit: request)
        XCTAssertEqual(recovered.transactions.map(\.transactionId), [paid.transactionId])
        XCTAssertTrue(recovered.transactions.first?.jws == paid.jws)
        XCTAssertTrue(recovered.unfinishedTransactionIds.isEmpty)
        let listed = await client.getSignedTransactions(recoverCredit: request)
        XCTAssertEqual(listed.transactions.map(\.transactionId), [paid.transactionId])
        try await client.finishTransaction(paid.transactionId)
        let complete = await client.supplementMissingReply(empty, recoverCredit: request)
        XCTAssertTrue(complete.transactions.isEmpty)
    }

    func testVerifiedListenerCreditAndUnverifiedUpdate() async throws {
        let paid = try await purchase(smallest)
        let listener = StoreKitClient(bundle: bundle, finishSources: [])
        guard let result = await Transaction.latest(for: smallest), case .verified(let tx) = result
        else { return XCTFail("Missing verified transaction") }
        _ = try await listener.signedPayload(result)
        do {
            _ = try await listener.signedPayload(.unverified(tx, .invalidSignature))
            XCTFail("Unverified updates cannot supply a signed payload")
        } catch IapFailure.verificationFailed {}
        do {
            try await listener.finishTransaction(paid.transactionId)
            XCTFail("Unverified updates must invalidate an earlier finish handle")
        } catch IapFailure.transactionNotFound {}
        let pending = await client.getSignedTransactions()
        XCTAssertEqual(pending.unfinishedTransactionIds, [paid.transactionId])
        _ = try await listener.signedPayload(result)
        try await listener.finishTransaction(paid.transactionId)
        let done = await client.getSignedTransactions()
        XCTAssertTrue(done.unfinishedTransactionIds.isEmpty)
    }

    func testPendingAndApproval() async throws {
        session.askToBuyEnabled = true
        let result = try await client.purchase(productId: smallest, appAccountToken: token.uuidString)
        guard case .pending = result else {
            XCTFail("missing pending result")
            return
        }
        let before = await client.getSignedTransactions()
        XCTAssertTrue(before.unfinishedTransactionIds.isEmpty)
        let pending = try XCTUnwrap(session.allTransactions().first { $0.pendingAskToBuyConfirmation })
        try session.approveAskToBuyTransaction(identifier: pending.identifier)
        for _ in 0..<45 {
            let after = await client.getSignedTransactions()
            if let approved = after.transactions.first(where: { $0.productId == smallest }) {
                XCTAssertTrue(after.unfinishedTransactionIds.contains(approved.transactionId))
                try await client.finishTransaction(approved.transactionId)
                return
            }
            try await Task.sleep(nanoseconds: 200_000_000)
        }
        XCTFail("No approved signed consumable")
    }

    func testDeclinedAskToBuy() async throws {
        session.askToBuyEnabled = true
        let result = try await client.purchase(productId: smallest, appAccountToken: token.uuidString)
        guard case .pending = result else {
            XCTFail("missing pending result")
            return
        }
        let pending = try XCTUnwrap(session.allTransactions().first { $0.pendingAskToBuyConfirmation })
        try session.declineAskToBuyTransaction(identifier: pending.identifier)
        let rows = await client.getSignedTransactions()
        XCTAssertTrue(rows.unfinishedTransactionIds.isEmpty)
    }

    func testInvalidInputsAndStoreFailureReleasePurchaseLock() async throws {
        do {
            _ = try await client.purchase(productId: smallest, appAccountToken: "wrong")
            XCTFail("invalid account accepted")
        } catch IapFailure.invalidAccountToken {}
        do {
            _ = try await client.purchase(productId: "\(bundle).credits.99999", appAccountToken: token.uuidString)
            XCTFail("unknown product accepted")
        } catch IapFailure.productUnavailable {}
        try await session.setSimulatedError(
            .generic(.networkError(URLError(.notConnectedToInternet))), forAPI: .purchase)
        do {
            _ = try await client.purchase(productId: smallest, appAccountToken: token.uuidString)
            XCTFail("network error did not surface")
        } catch {}
        try await session.setSimulatedError(nil, forAPI: .purchase)
        XCTAssertTrue(session.allTransactions().isEmpty)
        let good = try await purchase(smallest)
        try await client.finishTransaction(good.transactionId)
    }

    func testAppleRefund() async throws {
        let good = try await purchase(smallest)
        let first = try XCTUnwrap(session.allTransactions().first)
        try session.refundTransaction(identifier: first.identifier)
        for _ in 0..<45 {
            if case .verified(let tx) = await Transaction.latest(for: smallest), tx.revocationDate != nil {
                XCTAssertEqual(tx.id.description, good.transactionId)
                try await client.finishTransaction(good.transactionId)
                return
            }
            try await Task.sleep(nanoseconds: 200_000_000)
        }
        XCTFail("refund did not surface")
    }
}
