import Foundation
import StoreKit
import Tauri
import UIKit
import WebKit

struct GetProductsArgs: Decodable { let productIds: [String] }
struct TransactionQuery: Decodable { let recoverCredit: PurchaseArgs? }
struct FinishArgs: Decodable { let transactionId: String }

@available(iOS 16.0, *)
class IapPlugin: Plugin {
    private let client = StoreKitClient()
    private var transactionTask: Task<Void, Never>?
    private var storefrontTask: Task<Void, Never>?
    private weak var appWebView: WKWebView?

    override func load(webview: WKWebView) {
        super.load(webview: webview)
        appWebView = webview
        transactionTask?.cancel()
        storefrontTask?.cancel()
        transactionTask = Task { [weak self, client] in
            for await result in Transaction.updates {
                guard !Task.isCancelled else { break }
                guard let payload = try? await client.signedPayload(result) else { continue }
                // No product lookup, and no finish, even if no JS listener exists.
                // The client retains the verified credit handle for an explicit finish only.
                await MainActor.run { [weak self] in
                    guard !Task.isCancelled else { return }
                    try? self?.trigger("transactionUpdated", data: payload)
                }
            }
        }
        storefrontTask = Task { [weak self] in
            for await storefront in Storefront.updates {
                guard !Task.isCancelled else { break }
                let payload = StorefrontPayload(countryCode: storefront.countryCode)
                await MainActor.run { [weak self] in
                    guard !Task.isCancelled else { return }
                    try? self?.trigger("storefrontChanged", data: payload)
                }
            }
        }
    }

    deinit {
        transactionTask?.cancel()
        storefrontTask?.cancel()
    }

    @objc func getProducts(_ invoke: Invoke) async throws {
        let args: GetProductsArgs
        do { args = try invoke.parseArgs(GetProductsArgs.self) }
        catch { invoke.reject(IapFailure.invalidRequest.rawValue); return }
        do {
            invoke.resolve(try await client.products(args.productIds))
        } catch { reject(invoke, error, fallback: "products_unavailable") }
    }

    @objc func purchase(_ invoke: Invoke) async throws {
        let args: PurchaseArgs
        do { args = try invoke.parseArgs(PurchaseArgs.self) }
        catch { invoke.reject(IapFailure.invalidRequest.rawValue); return }
        do { invoke.resolve(try await client.purchase(productId: args.productId, appAccountToken: args.appAccountToken)) }
        catch { reject(invoke, error, fallback: "purchase_failed") }
    }

    @objc func getSignedTransactions(_ invoke: Invoke) async throws {
        let query: TransactionQuery
        do { query = try invoke.parseArgs(TransactionQuery.self) }
        catch { invoke.reject(IapFailure.invalidRequest.rawValue); return }
        invoke.resolve(await client.getSignedTransactions(recoverCredit: query.recoverCredit))
    }

    @objc func finishTransaction(_ invoke: Invoke) async throws {
        let args: FinishArgs
        do { args = try invoke.parseArgs(FinishArgs.self) }
        catch { invoke.reject(IapFailure.invalidRequest.rawValue); return }
        do { try await client.finishTransaction(args.transactionId); invoke.resolve() }
        catch { reject(invoke, error, fallback: "finish_failed") }
    }

    @objc func sync(_ invoke: Invoke) async throws {
        do { try await AppStore.sync(); invoke.resolve() }
        catch { reject(invoke, error, fallback: "sync_failed") }
    }

    @objc func getStorefront(_ invoke: Invoke) async throws {
        invoke.resolve(StorefrontPayload(countryCode: await Storefront.current?.countryCode))
    }

    @MainActor @objc func manageSubscriptions(_ invoke: Invoke) async throws {
        let scene = appWebView?.window?.windowScene ?? UIApplication.shared.connectedScenes
            .compactMap { $0 as? UIWindowScene }
            .first { $0.activationState == .foregroundActive }
        guard let scene else { invoke.reject(IapFailure.manageUnavailable.rawValue); return }
        do { try await AppStore.showManageSubscriptions(in: scene); invoke.resolve() }
        catch { reject(invoke, error, fallback: "manage_subscriptions_failed") }
    }

    private func reject(_ invoke: Invoke, _ error: Error, fallback: String) {
        // Do not bridge Apple's error text/userInfo, which may include purchase data.
        invoke.reject((error as? IapFailure)?.rawValue ?? fallback)
    }
}

@_cdecl("init_plugin_iap")
public func initPlugin() -> Plugin {
    if #available(iOS 16.0, *) { return IapPlugin() }
    return Plugin()
}
