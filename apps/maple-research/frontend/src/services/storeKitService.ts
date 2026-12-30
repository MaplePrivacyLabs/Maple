import { addPluginListener, invoke } from "@tauri-apps/api/core";

export interface StoreKitProduct {
  productId: string;
  title: string;
  description: string;
  formattedPrice: string;
  priceCurrencyCode: string;
  subscriptionPeriod: string | null;
  isConsumable?: boolean;
  appEnvironment?: string;
}

export interface SignedStoreKitTransaction {
  transactionId: string;
  originalTransactionId: string;
  productId: string;
  /** Only a verified StoreKit transaction can positively identify a subscription. */
  isAutoRenewable?: boolean;
  /** Only present for a verified, non-revoked consumable. */
  creditEnvironment?: string;
  jws: string;
}

export interface StoreKitTransactions {
  transactions: SignedStoreKitTransaction[];
  unfinishedTransactionIds: string[];
}

interface CreditPurchaseRequest {
  productId: string;
  appAccountToken: string;
}

export type StoreKitPurchaseResult =
  | { status: "success"; transaction: SignedStoreKitTransaction }
  | { status: "pending" }
  | { status: "cancelled" };

export interface StoreKitBridge {
  getProducts(productIds: string[]): Promise<StoreKitProduct[]>;
  purchase(productId: string, appAccountToken: string): Promise<StoreKitPurchaseResult>;
  getSignedTransactions(recoverCredit?: CreditPurchaseRequest): Promise<StoreKitTransactions>;
  finishTransaction(transactionId: string): Promise<void>;
  sync(): Promise<void>;
  getStorefront(): Promise<string | null>;
  manageSubscriptions(): Promise<void>;
  onTransaction(callback: (transaction: SignedStoreKitTransaction) => void): Promise<() => void>;
  onStorefront(callback: (countryCode: string | null) => void): Promise<() => void>;
}

/** iOS only. Callers initialize platform detection before selecting this adapter. */
export const storeKit: StoreKitBridge = {
  async getProducts(productIds) {
    const response = await invoke<{ products: StoreKitProduct[] }>("plugin:iap|get_products", {
      productIds
    });
    return response.products;
  },
  purchase: (productId, appAccountToken) =>
    invoke("plugin:iap|purchase", { productId, appAccountToken }),
  getSignedTransactions: (recoverCredit) =>
    invoke("plugin:iap|get_signed_transactions", recoverCredit ? { recoverCredit } : {}),
  finishTransaction: (transactionId) => invoke("plugin:iap|finish_transaction", { transactionId }),
  sync: () => invoke("plugin:iap|sync"),
  async getStorefront() {
    const result = await invoke<{ countryCode: string | null }>("plugin:iap|get_storefront");
    return result.countryCode;
  },
  manageSubscriptions: () => invoke("plugin:iap|manage_subscriptions"),
  async onTransaction(callback) {
    const listener = await addPluginListener("iap", "transactionUpdated", callback);
    return () => listener.unregister();
  },
  async onStorefront(callback) {
    const listener = await addPluginListener<{ countryCode: string | null }>(
      "iap",
      "storefrontChanged",
      (event) => callback(event.countryCode)
    );
    return () => listener.unregister();
  }
};

export interface StoreKitAcknowledgement {
  acknowledged_transaction_id: string;
  // The selected entitlement can still be Stripe, a team, or another provider.
  payment_provider?: string | null;
}

export interface StoreKitRecoveryFailure {
  transactionId: string;
  error: unknown;
}

/** A verified credit receipt is retained for confirmation or final StoreKit finish. */
export class StoreKitCreditPendingError extends Error {
  constructor() {
    super("storekit_credit_pending");
  }
}

export class StoreKitRecoveryError<
  Acknowledgement extends StoreKitAcknowledgement = StoreKitAcknowledgement
> extends Error {
  readonly acknowledgements: readonly Acknowledgement[];
  readonly failures: readonly StoreKitRecoveryFailure[];

  constructor(
    acknowledgements: readonly Acknowledgement[],
    failures: readonly StoreKitRecoveryFailure[] = []
  ) {
    super("storekit_recovery_incomplete");
    this.name = "StoreKitRecoveryError";
    this.acknowledgements = [...acknowledgements];
    this.failures = [...failures];
  }
}

interface RevisionRequest<Acknowledgement> {
  promise: Promise<Acknowledgement>;
  resolve: (acknowledgement: Acknowledgement) => void;
  reject: (error: unknown) => void;
}

interface ObservedRevision<Acknowledgement> {
  jws: string;
  productId: string;
  isAutoRenewable: boolean;
  creditEnvironment?: string;
  acknowledgement?: Acknowledgement;
  request?: RevisionRequest<Acknowledgement>;
}

interface TransactionRecovery<Acknowledgement> {
  originalTransactionId: string;
  revisions: Map<string, ObservedRevision<Acknowledgement>>;
  running: boolean;
}

/**
 * One instance belongs to one immutable authenticated account/session. Dispose
 * it on logout or account change; never replace its submit callback in place.
 * Recovery consults StoreKit and retains in-session failures; no JWS goes into web storage.
 */
export class StoreKitRecovery<
  Acknowledgement extends StoreKitAcknowledgement = StoreKitAcknowledgement
> {
  private active = true;
  private readonly transactions = new Map<string, TransactionRecovery<Acknowledgement>>();
  private readonly chainSubmissions = new Map<string, Promise<void>>();

  constructor(
    private readonly bridge: Pick<
      StoreKitBridge,
      "finishTransaction" | "getSignedTransactions" | "sync"
    >,
    private readonly submit: (
      signedTransaction: string,
      transactionId: string,
      productId: string,
      isAutoRenewable: boolean,
      creditEnvironment?: string
    ) => Promise<Acknowledgement>
  ) {}

  dispose(): void {
    this.active = false;
    this.transactions.clear();
    this.chainSubmissions.clear();
  }

  private assertActive(): void {
    if (!this.active) throw new Error("storekit_session_changed");
  }

  acknowledge(transaction: SignedStoreKitTransaction): Promise<Acknowledgement> {
    return this.acknowledgeRevision(transaction);
  }

  private acknowledgeRevision({
    transactionId,
    originalTransactionId,
    productId,
    isAutoRenewable,
    creditEnvironment,
    jws
  }: SignedStoreKitTransaction): Promise<Acknowledgement> {
    this.assertActive();
    let recovery = this.transactions.get(transactionId);
    if (!recovery) {
      recovery = { originalTransactionId, revisions: new Map(), running: false };
      this.transactions.set(transactionId, recovery);
    }
    let revision = recovery.revisions.get(jws);
    if (!revision) {
      revision = { jws, productId, isAutoRenewable: isAutoRenewable === true, creditEnvironment };
      recovery.revisions.set(jws, revision);
    }
    if (revision.request) return revision.request.promise;
    let resolve!: RevisionRequest<Acknowledgement>["resolve"];
    let reject!: RevisionRequest<Acknowledgement>["reject"];
    const promise = new Promise<Acknowledgement>((accept, fail) => {
      resolve = accept;
      reject = fail;
    });
    revision.request = { promise, resolve, reject };
    if (!recovery.running) {
      recovery.running = true;
      void this.submitAndFinish(transactionId, recovery);
    }
    return promise;
  }

  /**
   * Billing commits only the latest concurrent confirmation of a subscription,
   * so renewals sharing an original transaction must not race each other.
   */
  private submitInChainOrder(
    originalTransactionId: string,
    transactionId: string,
    revision: ObservedRevision<Acknowledgement>
  ): Promise<Acknowledgement> {
    const previous = this.chainSubmissions.get(originalTransactionId) ?? Promise.resolve();
    const submission = previous.then(() => {
      this.assertActive();
      return this.submit(
        revision.jws,
        transactionId,
        revision.productId,
        revision.isAutoRenewable,
        revision.creditEnvironment
      );
    });
    const settled = submission.then(
      () => undefined,
      () => undefined
    );
    this.chainSubmissions.set(originalTransactionId, settled);
    void settled.then(() => {
      if (this.chainSubmissions.get(originalTransactionId) === settled) {
        this.chainSubmissions.delete(originalTransactionId);
      }
    });
    return submission;
  }

  private async submitAndFinish(
    transactionId: string,
    recovery: TransactionRecovery<Acknowledgement>
  ): Promise<void> {
    try {
      while (recovery.revisions.size > 0) {
        const failures: StoreKitRecoveryFailure[] = [];
        // Map iteration includes revisions added while a submission is pending.
        // Failed revisions remain in memory and must succeed on a later retry
        // before any acknowledged revision of this ID can cause a finish.
        for (const revision of recovery.revisions.values()) {
          this.assertActive();
          if (revision.acknowledgement) continue;
          try {
            const acknowledgement = await this.submitInChainOrder(
              recovery.originalTransactionId,
              transactionId,
              revision
            );
            this.assertActive();
            if (acknowledgement.acknowledged_transaction_id !== transactionId) {
              throw new Error("storekit_acknowledgement_mismatch");
            }
            revision.acknowledgement = acknowledgement;
          } catch (error) {
            // The submit adapter may report a typed account/session change.
            // Stop immediately on disposal without replacing that error.
            if (!this.active) throw error;
            // Newer signed state can resolve a prior conflict. Submit every
            // observed snapshot, but retain any failed snapshot as a barrier.
            failures.push({ transactionId, error });
          }
        }
        this.assertActive();
        if (failures.length === 1) throw failures[0].error;
        if (failures.length > 1) throw new StoreKitRecoveryError([], failures);
        const ready = [...recovery.revisions.values()];
        // All revisions observed before this invocation are acknowledged. A
        // revision arriving during the native call cannot retract that call;
        // it stays queued for its own submission and a subsequent finish.
        try {
          await this.bridge.finishTransaction(transactionId);
        } catch (error) {
          if (
            !this.active ||
            !ready.every((r) => !r.isAutoRenewable && r.productId.includes(".credits."))
          ) {
            throw error;
          }
          // A native reply can disappear after StoreKit finished the order.
          // Repeat only the idempotent finish for this already confirmed ID.
          // A new revision must go through billing before another finish.
          if (recovery.revisions.size !== ready.length) throw new StoreKitCreditPendingError();
          try {
            await this.bridge.finishTransaction(transactionId);
          } catch (retryError) {
            if (!this.active) throw retryError;
            throw new StoreKitCreditPendingError();
          }
        }
        this.assertActive();
        for (const revision of ready) {
          recovery.revisions.delete(revision.jws);
          revision.request?.resolve(revision.acknowledgement!);
        }
      }
      this.transactions.delete(transactionId);
    } catch (error) {
      for (const revision of recovery.revisions.values()) {
        revision.request?.reject(error);
        revision.request = undefined;
      }
    } finally {
      recovery.running = false;
    }
  }

  /** An unknown type, including a retained revision, could be an unfinished payment. */
  get hasPendingCredit(): boolean {
    for (const recovery of this.transactions.values()) {
      for (const revision of recovery.revisions.values()) {
        if (!revision.isAutoRenewable || revision.productId.includes(".credits.")) return true;
      }
    }
    return false;
  }

  async recover(
    onCreditScan?: (clear: boolean) => void,
    recoverCredit?: CreditPurchaseRequest
  ): Promise<Acknowledgement[]> {
    this.assertActive();
    const { transactions, unfinishedTransactionIds } =
      await this.bridge.getSignedTransactions(recoverCredit);
    this.assertActive();
    const candidates = [...transactions];
    const listedIds = new Set(candidates.map(({ transactionId }) => transactionId));
    // Retry retained failures even when StoreKit omits the ID from this query.
    for (const [transactionId, recovery] of this.transactions) {
      if (!listedIds.has(transactionId)) {
        const latest = [...recovery.revisions.values()].at(-1);
        if (latest) {
          candidates.push({
            transactionId,
            originalTransactionId: recovery.originalTransactionId,
            productId: latest.productId,
            isAutoRenewable: latest.isAutoRenewable,
            creditEnvironment: latest.creditEnvironment,
            jws: latest.jws
          });
        }
      }
    }
    // Register every observed revision before waiting. A slow or conflicting
    // transaction must not prevent another subscription from submitting and finishing.
    // A missing credit checkout callback should not wait on a separate
    // subscription. Keep unknown types and unverified IDs fail-closed.
    const queue = !recoverCredit
      ? candidates
      : candidates.filter(
          (tx) => tx.isAutoRenewable !== true || tx.productId.includes(".credits.")
        );
    const requests = queue.map(async (candidate) => this.acknowledgeRevision(candidate));
    // Don't hold a separate credit purchase behind network calls for verified
    // subscriptions. An unverified ID still has to fail closed below.
    onCreditScan?.(
      !this.hasPendingCredit && unfinishedTransactionIds.every((id) => listedIds.has(id))
    );
    const results = await Promise.allSettled(requests);
    this.assertActive();
    const acknowledgements = results.flatMap((result) =>
      result.status === "fulfilled" ? [result.value] : []
    );
    const failures = results.flatMap((result, index) =>
      result.status === "rejected"
        ? [{ transactionId: queue[index].transactionId, error: result.reason as unknown }]
        : []
    );
    // StoreKit can report an unfinished ID without a verified payload. We
    // cannot rule out a credit purchase or finish that ID on the user's behalf.
    for (const transactionId of unfinishedTransactionIds) {
      if (!listedIds.has(transactionId)) {
        failures.push({ transactionId, error: new Error("storekit_transaction_unverified") });
      }
    }
    if (failures.length > 0) {
      throw new StoreKitRecoveryError(acknowledgements, failures);
    }
    return acknowledgements;
  }

  /** Only call from an explicit Restore action: sync may prompt for Apple login. */
  async restore(): Promise<Acknowledgement[]> {
    this.assertActive();
    await this.bridge.sync();
    this.assertActive();
    return this.recover();
  }
}
