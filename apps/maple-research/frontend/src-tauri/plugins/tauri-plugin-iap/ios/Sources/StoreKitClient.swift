import Foundation
import StoreKit

// No CustomStringConvertible/DebugDescription: never render a signed payload in logs.
struct SignedTransactionPayload: Codable, Equatable {
    let transactionId: String
    let originalTransactionId: String
    let productId: String
    let isAutoRenewable: Bool
    let jws: String
    // Only a verified consumable may look up a committed delivery. Never
    // infer the transaction environment from the build or the storefront.
    var creditEnvironment: String?
}

struct SignedTransactionsPayload: Encodable {
    let transactions: [SignedTransactionPayload]
    let unfinishedTransactionIds: [String]
}

struct PurchaseArgs: Decodable { let productId: String; let appAccountToken: String }

struct StorefrontPayload: Encodable {
    let countryCode: String?
    enum CodingKeys: String, CodingKey { case countryCode }
    func encode(to encoder: Encoder) throws {
        var values = encoder.container(keyedBy: CodingKeys.self)
        try values.encode(countryCode, forKey: .countryCode)
    }
}

struct ProductPayload: Encodable {
    let productId: String
    let title: String
    let description: String
    let formattedPrice: String
    let priceCurrencyCode: String
    let isConsumable: Bool
    let appEnvironment: String?
    let subscriptionPeriod: String?
    enum CodingKeys: String, CodingKey {
        case productId, title, description, formattedPrice, priceCurrencyCode, isConsumable, appEnvironment, subscriptionPeriod
    }
    func encode(to encoder: Encoder) throws {
        var values = encoder.container(keyedBy: CodingKeys.self)
        try values.encode(productId, forKey: .productId)
        try values.encode(title, forKey: .title)
        try values.encode(description, forKey: .description)
        try values.encode(formattedPrice, forKey: .formattedPrice)
        try values.encode(priceCurrencyCode, forKey: .priceCurrencyCode)
        try values.encode(isConsumable, forKey: .isConsumable)
        try values.encodeIfPresent(appEnvironment, forKey: .appEnvironment)
        try values.encode(subscriptionPeriod, forKey: .subscriptionPeriod)
    }
}

struct ProductsPayload: Encodable { let products: [ProductPayload] }

enum PurchaseOutcome: Encodable {
    case success(SignedTransactionPayload)
    case pending
    case cancelled
    enum CodingKeys: String, CodingKey { case status, transaction }
    func encode(to encoder: Encoder) throws {
        var values = encoder.container(keyedBy: CodingKeys.self)
        switch self {
        case .success(let transaction):
            try values.encode("success", forKey: .status)
            try values.encode(transaction, forKey: .transaction)
        case .pending: try values.encode("pending", forKey: .status)
        case .cancelled: try values.encode("cancelled", forKey: .status)
        }
    }
}

enum IapFailure: String, Error {
    case invalidRequest = "invalid_request"
    case invalidAccountToken = "invalid_app_account_token"
    case invalidTransactionId = "invalid_transaction_id"
    case productUnavailable = "product_unavailable"
    case unsupportedProduct = "unsupported_product_type"
    case purchaseInProgress = "purchase_in_progress"
    case verificationFailed = "transaction_verification_failed"
    case transactionNotFound = "transaction_not_found"
    case unknownPurchaseResult = "unknown_purchase_result"
    case manageUnavailable = "manage_subscriptions_unavailable"
}

// Union the sequences by transaction ID without requiring product metadata. A newer
// signed version wins, and membership in unfinished is tracked independently.
struct SignedTransactionCollection {
    private var rows: [String: (Date, SignedTransactionPayload)] = [:]
    private var unfinished = Set<String>()

    mutating func markUnfinished(_ transactionId: String) {
        unfinished.insert(transactionId)
    }

    mutating func insert(_ value: SignedTransactionPayload, signedDate: Date, isUnfinished: Bool) {
        if isUnfinished { unfinished.insert(value.transactionId) }
        if let previous = rows[value.transactionId], previous.0 > signedDate { return }
        rows[value.transactionId] = (signedDate, value)
    }

    var payload: SignedTransactionsPayload {
        SignedTransactionsPayload(
            transactions: rows.keys.sorted().compactMap { rows[$0]?.1 },
            unfinishedTransactionIds: unfinished.sorted()
        )
    }
}

func parseTransactionId(_ value: String) throws -> UInt64 {
    guard let id = UInt64(value), String(id) == value else {
        throw IapFailure.invalidTransactionId
    }
    return id
}

/// The same policy applies to the catalog and the actual purchase request.
/// In particular, a misconfigured subscription must never be sold as credits.
@available(iOS 16.0, *)
func supportsMapleProduct(id: String, type: Product.ProductType, bundle: String? = Bundle.main.bundleIdentifier)
    -> Bool
{
    guard let bundle, bundle == "cloud.opensecret.maple" || bundle == "cloud.opensecret.maple.dev" else {
        return false
    }
    if id.hasPrefix(bundle + ".credits.") {
        return type == .consumable && [20000, 40000, 100000, 400000].contains { id == "\(bundle).credits.\($0)" }
    }
    return type == .autoRenewable && !id.contains(".credits.")
}

@available(iOS 16.0, *)
actor StoreKitClient {
    private var purchasing = false
    private let bundle: String?
    // A verified consumable can disappear from all three StoreKit sequences
    // while billing is still confirming it. Keep the actual finish handle in
    // this actor. It is never persisted or treated as proof of delivery.
    private var pendingCreditFinishes: [UInt64: Transaction] = [:]
    private var recentlyFinishedCredits: [UInt64] = []
    private var lastCreditReply: SignedTransactionPayload?
    private let finishSources: [@Sendable () -> Transaction.Transactions]

    init(
        bundle: String? = Bundle.main.bundleIdentifier,
        finishSources: [@Sendable () -> Transaction.Transactions] = [
            { Transaction.unfinished }, { Transaction.currentEntitlements }, { Transaction.all }
        ]
    ) {
        self.bundle = bundle
        self.finishSources = finishSources
    }

    func signedPayload(_ result: VerificationResult<Transaction>) throws -> SignedTransactionPayload {
        guard case .verified(let transaction) = result else {
            if case .unverified(let tx, _) = result {
                pendingCreditFinishes.removeValue(forKey: tx.id)
                recentlyFinishedCredits.removeAll { $0 == tx.id }
                if lastCreditReply?.transactionId == String(tx.id) { lastCreditReply = nil }
            }
            throw IapFailure.verificationFailed
        }
        if transaction.productType == .consumable,
            supportsMapleProduct(id: transaction.productID, type: transaction.productType, bundle: bundle),
            pendingCreditFinishes[transaction.id].map({ $0.signedDate <= transaction.signedDate }) ?? true {
            pendingCreditFinishes[transaction.id] = transaction
        }
        return SignedTransactionPayload(
            transactionId: String(transaction.id),
            originalTransactionId: String(transaction.originalID),
            productId: transaction.productID,
            isAutoRenewable: transaction.productType == .autoRenewable,
            jws: result.jwsRepresentation,
            creditEnvironment: transaction.productType == .consumable && transaction.revocationDate == nil
                ? transaction.environment.rawValue : nil
        )
    }

    func products(_ ids: [String]) async throws -> ProductsPayload {
        let products = try await Product.products(for: ids)
        // Only the release app serves both paying customers and App Review.
        // Keep this extra lookup out of subscription and internal Dev requests.
        // The server independently verifies the actual transaction environment.
        var appEnvironment: String?
        if bundle == "cloud.opensecret.maple", products.contains(where: { $0.type == .consumable }),
            case .verified(let app) = try? await AppTransaction.shared {
            appEnvironment = app.environment.rawValue
        }
        let values = products.filter { supportsMapleProduct(id: $0.id, type: $0.type, bundle: bundle) }.map {
            product in
            ProductPayload(
                productId: product.id, title: product.displayName,
                description: product.description, formattedPrice: product.displayPrice,
                priceCurrencyCode: product.priceFormatStyle.currencyCode,
                isConsumable: product.type == .consumable,
                appEnvironment: product.type == .consumable ? appEnvironment : nil,
                subscriptionPeriod: product.subscription.map { Self.formatPeriod($0.subscriptionPeriod) }
            )
        }
        return ProductsPayload(products: values)
    }

    func purchase(productId: String, appAccountToken: String) async throws -> PurchaseOutcome {
        guard !productId.isEmpty else { throw IapFailure.invalidRequest }
        guard let token = UUID(uuidString: appAccountToken) else { throw IapFailure.invalidAccountToken }
        guard !purchasing else { throw IapFailure.purchaseInProgress }
        purchasing = true
        lastCreditReply = nil
        defer { purchasing = false }
        guard let product = try await Product.products(for: [productId]).first else {
            throw IapFailure.productUnavailable
        }
        guard product.id == productId, supportsMapleProduct(id: product.id, type: product.type, bundle: bundle)
        else { throw IapFailure.unsupportedProduct }
        switch try await product.purchase(options: [.appAccountToken(token)]) {
        case .success(let result):
            let payload = try signedPayload(result)
            if payload.creditEnvironment != nil, payload.productId == productId,
                case .verified(let paid) = result, paid.appAccountToken == token {
                lastCreditReply = payload
            }
            return .success(payload)
        case .pending: return .pending
        case .userCancelled: return .cancelled
        @unknown default: throw IapFailure.unknownPurchaseResult
        }
    }

    func getSignedTransactions(recoverCredit: PurchaseArgs? = nil) async -> SignedTransactionsPayload {
        var collection = SignedTransactionCollection()
        for await result in Transaction.unfinished {
            if let value = try? signedPayload(result), case .verified(let transaction) = result {
                collection.insert(value, signedDate: transaction.signedDate, isUnfinished: true)
            } else if case .unverified(let transaction, _) = result {
                // Diagnostic queue membership is not an entitlement or a verified JWS.
                collection.markUnfinished(String(transaction.id))
            }
        }
        for await result in Transaction.currentEntitlements {
            if let value = try? signedPayload(result), case .verified(let transaction) = result {
                collection.insert(value, signedDate: transaction.signedDate, isUnfinished: false)
            }
        }
        return supplementMissingReply(collection.payload, recoverCredit: recoverCredit)
    }

    // Recover a dropped purchase IPC response even if Apple's queue is empty.
    // Never export a retained receipt on a normal scan or across Maple owners.
    func supplementMissingReply(
        _ listed: SignedTransactionsPayload, recoverCredit: PurchaseArgs?
    ) -> SignedTransactionsPayload {
        guard let request = recoverCredit, let owner = UUID(uuidString: request.appAccountToken),
            let reply = lastCreditReply, reply.productId == request.productId,
            let id = UInt64(reply.transactionId), let verified = pendingCreditFinishes[id],
            verified.appAccountToken == owner, verified.productID == request.productId,
            verified.revocationDate == nil,
            !listed.unfinishedTransactionIds.contains(reply.transactionId),
            !listed.transactions.contains(where: { $0.transactionId == reply.transactionId })
        else { return listed }
        return SignedTransactionsPayload(
            transactions: listed.transactions + [reply],
            unfinishedTransactionIds: listed.unfinishedTransactionIds
        )
    }

    func finishTransaction(_ value: String) async throws {
        let id = try parseTransactionId(value)
        var transaction = pendingCreditFinishes.removeValue(forKey: id)
        if lastCreditReply?.transactionId == value { lastCreditReply = nil }
        if transaction == nil {
            // Tauri can lose the response after finish returned. Only a
            // completed finish of this exact ID makes that retry a no-op.
            if recentlyFinishedCredits.contains(id) { return }
            // Cold starts and subscriptions retain verified, exact-ID lookup.
            for source in finishSources {
                if let match = try await findTransaction(id, in: source()) {
                    transaction = match
                    break
                }
            }
        }
        guard let transaction else { throw IapFailure.transactionNotFound }
        // The only finish site. The caller must have durably acknowledged
        // this exact transaction on its server before invoking this command.
        await transaction.finish()
        if transaction.productType == .consumable,
            supportsMapleProduct(id: transaction.productID, type: transaction.productType, bundle: bundle) {
            recentlyFinishedCredits.removeAll { $0 == id }
            recentlyFinishedCredits.append(id)
            if recentlyFinishedCredits.count > 32 { recentlyFinishedCredits.removeFirst() }
        }
    }

    private func findTransaction(_ id: UInt64, in transactions: Transaction.Transactions) async throws
        -> Transaction?
    {
        for await result in transactions {
            switch result {
            case .verified(let transaction) where transaction.id == id:
                return transaction
            case .unverified(let transaction, _) where transaction.id == id:
                throw IapFailure.verificationFailed
            default:
                continue
            }
        }
        return nil
    }

    private static func formatPeriod(_ period: Product.SubscriptionPeriod) -> String {
        switch period.unit {
        case .day: return "P\(period.value)D"
        case .week: return "P\(period.value)W"
        case .month: return "P\(period.value)M"
        case .year: return "P\(period.value)Y"
        @unknown default: return ""
        }
    }
}
