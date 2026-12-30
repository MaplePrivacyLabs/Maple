import { readNativeUserAuth, type OpenSecretContextType } from "@mapleai/sdk";
import { isIOS } from "@/utils/platform";
import { AppleBillingRetryPolicy } from "./appleBillingRetryPolicy";
import {
  storeKit,
  StoreKitCreditPendingError,
  StoreKitRecovery,
  type SignedStoreKitTransaction,
  type StoreKitBridge
} from "@/services/storeKitService";
import {
  AppleBillingApiError,
  AppleIncompleteResponseError,
  fetchAppleAccountToken,
  fetchAppleCreditDelivery,
  submitAppleTransaction,
  type AppleBillingRequestOptions,
  type AppleTransactionResponse
} from "./appleBillingApi";

/** Identity only. Never retain SDK credentials or its native cache root here. */
export interface AppleBillingIdentity {
  apiOrigin: string;
  revision: number;
  principalId: string | null;
}

export class AppleBillingSessionChangedError extends Error {
  readonly code = "apple_billing_session_changed";

  constructor() {
    super("apple_billing_session_changed");
    this.name = "AppleBillingSessionChangedError";
  }
}

/** A verified auto-renewable transaction was rejected by billing for this owner. */
export class AppleSubscriptionRejectionError extends AppleBillingApiError {
  constructor(error: AppleBillingApiError) {
    super(error.code, error.status);
  }
}

function temporaryConfirmationFailure(error: unknown): error is AppleBillingApiError {
  return (
    error instanceof AppleBillingApiError &&
    (error.code === "network_error" || error.code === "unavailable")
  );
}

export interface AppleBillingSessionOptions {
  userId: string;
  openSecretApiUrl: string;
  billingUrl: string;
  auth: Pick<OpenSecretContextType, "generateThirdPartyToken">;
  readIdentity: () => AppleBillingIdentity;
  bridge: StoreKitBridge;
  fetch?: AppleBillingRequestOptions["fetch"];
  allowInsecureLoopback?: boolean;
  retryPolicy?: AppleBillingRetryPolicy;
  /** Synchronous notification only; consumers fence their own later async work. */
  onAcknowledged?: (response: AppleTransactionResponse) => void;
  onListenerError?: (error: unknown) => void;
  /** Called only after a listener-delivered transaction has also finished. */
  onListenerRecovered?: () => void;
}

export type AppleBillingPurchaseResult =
  | { status: "pending" | "cancelled" | "reconciled" }
  | { status: "success"; acknowledgement: AppleTransactionResponse };

/**
 * One immutable credential revision owns this instance, its token cache, native
 * listener and recovery queue. Dispose synchronously before logout/deletion or
 * account replacement. A revoked instance can never be reactivated, even for
 * the same user. SDK refresh also advances revision: create a fresh session and
 * recover after refresh rather than adopting the new credentials in place.
 *
 * Longer retries belong to the lifecycle. No JWS is persisted here.
 */
export class AppleBillingSession {
  private readonly options: AppleBillingSessionOptions;
  private readonly identity: AppleBillingIdentity;
  private readonly abort = new AbortController();
  private readonly recovery: StoreKitRecovery<AppleTransactionResponse>;
  private readonly retryPolicy: AppleBillingRetryPolicy;
  private active = true;
  private token: string | undefined;
  private tokenRequest: Promise<string> | undefined;
  private accountTokenRequest: Promise<string> | undefined;
  private listenerRequest: Promise<void> | undefined;
  private removeListener: (() => void) | undefined;

  constructor(input: AppleBillingSessionOptions) {
    const options = {
      ...input,
      auth: { generateThirdPartyToken: input.auth.generateThirdPartyToken.bind(input.auth) }
    };
    this.options = options;
    this.retryPolicy = options.retryPolicy ?? new AppleBillingRetryPolicy();
    // Project even an injected reader's result: credential-bearing extra fields
    // must not become part of the retained session owner.
    const { apiOrigin, revision, principalId } = options.readIdentity();
    this.identity = { apiOrigin, revision, principalId };
    if (
      !options.userId ||
      principalId !== options.userId ||
      apiOrigin !== new URL(options.openSecretApiUrl).origin ||
      !Number.isSafeInteger(revision) ||
      revision < 0
    ) {
      throw new AppleBillingSessionChangedError();
    }
    this.recovery = new StoreKitRecovery(
      {
        getSignedTransactions: async (recoverCredit) => {
          const result = await this.native(() =>
            options.bridge.getSignedTransactions(recoverCredit)
          );
          for (const transaction of result.transactions) this.observe(transaction);
          return result;
        },
        sync: () => this.native(() => options.bridge.sync()),
        finishTransaction: (id) => this.native(() => options.bridge.finishTransaction(id))
      },
      async (
        signedTransaction,
        expectedTransactionId,
        expectedProductId,
        isAutoRenewable,
        creditEnvironment
      ) => {
        this.assertCurrent();
        let response: AppleTransactionResponse;
        try {
          const submit = (timeoutMs?: number) => {
            this.retryPolicy.assertMaySubmit(expectedTransactionId, signedTransaction);
            return this.request((request) =>
              submitAppleTransaction({
                ...request,
                signedTransaction,
                expectedTransactionId,
                expectedProductId,
                timeoutMs
              })
            );
          };
          response =
            !isAutoRenewable && expectedProductId.includes(".credits.")
              ? await this.confirmCredit(
                  submit,
                  signedTransaction,
                  expectedTransactionId,
                  expectedProductId,
                  creditEnvironment
                )
              : await submit();
        } catch (error) {
          this.assertCurrent();
          // Preserve the error's scope on listener delivery and cached retries alike.
          const failure =
            isAutoRenewable &&
            !expectedProductId.includes(".credits.") &&
            error instanceof AppleBillingApiError &&
            (error.code === "conflict" || error.code === "invalid_transaction")
              ? new AppleSubscriptionRejectionError(error)
              : error;
          this.retryPolicy.failed(expectedTransactionId, signedTransaction, failure);
          throw failure;
        }
        this.notify(options.onAcknowledged, response);
        this.assertCurrent();
        return response;
      }
    );
  }

  private async confirmCredit(
    submit: (timeoutMs?: number) => Promise<AppleTransactionResponse>,
    signedTransaction: string,
    transactionId: string,
    productId: string,
    environment?: string
  ): Promise<AppleTransactionResponse> {
    const canCheck = environment === "Sandbox" || environment === "Production";
    // A rejected device revision cannot be resubmitted, but Apple's separate
    // notification may already have committed this exact order for this user.
    // Keep that read-only check inside the receipt's single flight.
    let lookupOnly = false;
    for (let attempt = 0; attempt < 2; attempt++) {
      if (attempt) await this.waitForDelivery(lookupOnly ? 1_800 : 1_000);
      if (!lookupOnly) {
        try {
          return await submit(attempt ? 5_000 : undefined);
        } catch (error) {
          this.assertCurrent();
          if (
            canCheck &&
            error instanceof AppleBillingApiError &&
            (error.code === "invalid_transaction" || error instanceof AppleIncompleteResponseError)
          ) {
            this.retryPolicy.failed(transactionId, signedTransaction, error);
            lookupOnly = true;
          } else if (!temporaryConfirmationFailure(error)) {
            // Never reinterpret an ownership conflict, wrong ID or invalid grant.
            throw error;
          } else if (
            error.status === 429 ||
            (error.code === "unavailable" && error.status === null)
          ) {
            throw new StoreKitCreditPendingError();
          }
        }
      }
      if (canCheck) {
        try {
          const delivery = await this.request((request) =>
            fetchAppleCreditDelivery(
              { ...request, timeoutMs: 3_000 },
              transactionId,
              productId,
              environment
            )
          );
          if (delivery) return delivery;
        } catch (error) {
          this.assertCurrent();
          // An older server may not have the lookup route yet.
          if (!(error instanceof AppleBillingApiError && error.status === 404)) {
            if (!temporaryConfirmationFailure(error)) throw error;
            if (error.status === 429 || (error.code === "unavailable" && error.status === null))
              break;
          }
        }
      }
    }
    throw new StoreKitCreditPendingError();
  }

  private async waitForDelivery(delay: number): Promise<void> {
    const { signal } = this.abort;
    await new Promise<void>((resolve) => {
      const resume = () => {
        clearTimeout(timer);
        signal.removeEventListener("abort", resume);
        resolve();
      };
      const timer = setTimeout(resume, delay);
      signal.addEventListener("abort", resume, { once: true });
    });
    this.assertCurrent();
  }

  /** Also use immediately before publishing results returned by this session. */
  assertCurrent(): void {
    if (!this.active) throw new AppleBillingSessionChangedError();
    try {
      const current = this.options.readIdentity();
      if (
        current.apiOrigin === this.identity.apiOrigin &&
        current.revision === this.identity.revision &&
        current.principalId === this.identity.principalId
      ) {
        return;
      }
    } catch {
      // Failure to read credential authority must also revoke this owner.
    }
    this.dispose();
    throw new AppleBillingSessionChangedError();
  }

  dispose(): void {
    if (!this.active) return;
    this.active = false;
    this.abort.abort();
    this.recovery.dispose();
    this.token = undefined;
    this.tokenRequest = undefined;
    this.accountTokenRequest = undefined;
    if (this.removeListener) this.releaseListener(this.removeListener);
    this.removeListener = undefined;
  }

  private async native<T>(call: () => Promise<T>): Promise<T> {
    this.assertCurrent();
    // No await between the ownership check and invoking the native operation.
    // Once invoked, StoreKit purchase/finish cannot be revoked by JS disposal.
    try {
      const result = await call();
      this.assertCurrent();
      return result;
    } catch (error) {
      this.assertCurrent();
      throw error;
    }
  }

  private billingToken(): Promise<string> {
    this.assertCurrent();
    if (this.token !== undefined) return Promise.resolve(this.token);
    if (this.tokenRequest) return this.tokenRequest;
    const request = this.mintToken();
    this.tokenRequest = request;
    void request
      .finally(() => {
        if (this.tokenRequest === request) this.tokenRequest = undefined;
      })
      .catch(() => {});
    return request;
  }

  private async mintToken(): Promise<string> {
    this.assertCurrent();
    let result: { token: string };
    try {
      result = await this.options.auth.generateThirdPartyToken(this.options.billingUrl);
    } catch {
      this.assertCurrent();
      throw new Error("apple_billing_auth_unavailable");
    }
    this.assertCurrent();
    if (typeof result.token !== "string" || !result.token) {
      throw new Error("apple_billing_auth_unavailable");
    }
    this.token = result.token;
    return result.token;
  }

  private async request<T>(call: (options: AppleBillingRequestOptions) => Promise<T>): Promise<T> {
    let token = await this.billingToken();
    for (let attempt = 0; attempt < 2; attempt++) {
      this.assertCurrent();
      try {
        const result = await call({
          billingUrl: this.options.billingUrl,
          token,
          signal: this.abort.signal,
          fetch: this.options.fetch,
          allowInsecureLoopback: this.options.allowInsecureLoopback
        });
        this.assertCurrent();
        return result;
      } catch (error) {
        this.assertCurrent();
        if (!(error instanceof AppleBillingApiError) || error.status !== 401 || attempt !== 0) {
          throw error;
        }
        // A late 401 for an old token must not discard a newer single-flight mint.
        if (this.token === token) this.token = undefined;
        token = await this.billingToken();
      }
    }
    throw new Error("apple_billing_auth_unavailable");
  }

  getAccountToken(): Promise<string> {
    this.assertCurrent();
    if (this.accountTokenRequest) return this.accountTokenRequest;
    const request = this.request(fetchAppleAccountToken).then((response) => {
      this.assertCurrent();
      return response.app_account_token;
    });
    this.accountTokenRequest = request;
    void request.catch(() => {
      if (this.accountTokenRequest === request) this.accountTokenRequest = undefined;
    });
    return request;
  }

  async purchase(
    productId: string,
    beforeSheet?: AbortSignal
  ): Promise<AppleBillingPurchaseResult> {
    const token = await this.getAccountToken();
    // Cancellation is only valid before invoking StoreKit. Once the sheet is
    // presented, any successful transaction must be reconciled even offscreen.
    if (beforeSheet?.aborted) return { status: "cancelled" };
    // A StoreKit update (e.g. Ask to Buy approval) can arrive after the scan
    // or while fetching the account token. Check again before opening a sheet.
    if (productId.includes(".credits.") && this.recovery.hasPendingCredit) {
      throw new StoreKitCreditPendingError();
    }
    let result;
    try {
      result = await this.native(() => this.options.bridge.purchase(productId, token));
    } catch (error) {
      this.assertCurrent();
      if (!productId.includes(".credits.")) throw error;
      // Recover verified receipts, including a reply still in native memory
      // for this account and pack. Without a returned order ID only
      // report that reconciliation happened, never attribute a specific sale.
      const recovered = await this.recovery.recover(undefined, {
        productId,
        appAccountToken: token
      });
      this.assertCurrent();
      if (recovered.some((ack) => ack.credit_purchase?.product_id === productId)) {
        return { status: "reconciled" };
      }
      throw error;
    }
    if (result.status !== "success") return result;
    if (result.transaction.productId !== productId) {
      throw new AppleBillingApiError("transaction_mismatch");
    }
    return { status: "success", acknowledgement: await this.acknowledge(result.transaction) };
  }

  acknowledge(transaction: SignedStoreKitTransaction): Promise<AppleTransactionResponse> {
    this.assertCurrent();
    this.observe(transaction);
    return this.recovery.acknowledge(transaction);
  }

  private observe(transaction: SignedStoreKitTransaction): void {
    this.retryPolicy.observe(transaction.transactionId, transaction.jws);
  }

  recover(): Promise<AppleTransactionResponse[]> {
    this.assertCurrent();
    return this.recovery.recover();
  }

  restore(): Promise<AppleTransactionResponse[]> {
    this.assertCurrent();
    this.retryPolicy.retry();
    return this.recovery.restore();
  }

  /** Register before initial enumeration so launch-time delivery cannot race it. */
  async start(onCreditScan?: (clear: boolean) => void): Promise<AppleTransactionResponse[]> {
    this.assertCurrent();
    if (!this.listenerRequest) {
      const request = this.listen();
      this.listenerRequest = request;
      void request.catch(() => {
        if (this.listenerRequest === request) this.listenerRequest = undefined;
      });
    }
    await this.listenerRequest;
    this.assertCurrent();
    return this.recovery.recover(onCreditScan);
  }

  private async listen(): Promise<void> {
    const remove = await this.options.bridge.onTransaction((transaction) => {
      try {
        // Register observed revisions synchronously, before an older pending
        // submission can continue into finish on its next microtask.
        void this.acknowledge(transaction).then(
          () => this.notify(this.options.onListenerRecovered, undefined),
          (error: unknown) => this.notify(this.options.onListenerError, error)
        );
      } catch (error) {
        this.notify(this.options.onListenerError, error);
      }
    });
    try {
      this.assertCurrent();
      this.removeListener = remove;
    } catch (error) {
      this.releaseListener(remove);
      throw error;
    }
  }

  private releaseListener(remove: () => void): void {
    try {
      // The Tauri listener implementation returns an asynchronous unregister,
      // despite the bridge's void cleanup type. Always consume its rejection.
      void Promise.resolve(remove()).catch(() => {});
    } catch {
      // The revoked owner still fences callbacks if native cleanup fails.
    }
  }

  private notify<T>(callback: ((value: T) => void) | undefined, value: T): void {
    try {
      this.assertCurrent();
      // Observer failures must not change durable acknowledgement/finish rules.
      void Promise.resolve(callback?.(value)).catch(() => {});
    } catch {
      // Never publish an obsolete owner's result or log callback payloads.
    }
  }
}

/** Uses the shipped SDK and native bridge; no production UI is mounted here. */
export function createAppleBillingSession(
  options: Omit<AppleBillingSessionOptions, "readIdentity" | "bridge">
): AppleBillingSession {
  if (!isIOS()) throw new Error("apple_billing_requires_ios");
  return new AppleBillingSession({
    ...options,
    bridge: storeKit,
    readIdentity: () => {
      const { apiOrigin, revision, principalId } = readNativeUserAuth(options.openSecretApiUrl);
      return { apiOrigin, revision, principalId };
    }
  });
}
