import {
  AppleBillingSessionChangedError,
  AppleSubscriptionRejectionError,
  type AppleBillingIdentity,
  type AppleBillingPurchaseResult,
  type AppleBillingSession
} from "./appleBillingSession";
import { AppleBillingApiError, type AppleTransactionResponse } from "./appleBillingApi";
import { StoreKitCreditPendingError, StoreKitRecoveryError } from "@/services/storeKitService";
import { AppleBillingRetryPolicy, shouldRetryAppleBilling } from "./appleBillingRetryPolicy";

type Session = Pick<
  AppleBillingSession,
  "assertCurrent" | "dispose" | "start" | "purchase" | "restore"
>;

export interface AppleBillingLifecycleState {
  ownerKey: string | null;
  ready: boolean;
  busy: boolean;
  creditBusy: boolean;
  /** A tap can wait for local enumeration. False discards it, even if recovery later succeeds. */
  creditScan?: Promise<boolean>;
  recoveryError: string | null;
  creditRecoveryError: string | null;
  lastCreditPurchase?: AppleTransactionResponse["credit_purchase"];
}

interface Options {
  readIdentity(): AppleBillingIdentity;
  createSession(
    userId: string,
    onAcknowledged: (response: AppleTransactionResponse) => void,
    onListenerError: (error: unknown) => void,
    retryPolicy: AppleBillingRetryPolicy,
    onListenerRecovered: () => void
  ): Session;
  onAcknowledged(response: AppleTransactionResponse, userId: string): void;
  now?: () => number;
}

const RETRY_DELAYS = [15_000, 30_000, 60_000, 120_000, 300_000];

export const CREDIT_CONFIRMATION_PENDING =
  "Apple approved your purchase. Maple is confirming your credits automatically. You don’t need to buy again.";

function recoveryCauses(error: unknown): unknown[] {
  if (error instanceof StoreKitRecoveryError && error.failures.length > 0) {
    return error.failures.flatMap((failure) => recoveryCauses(failure.error));
  }
  return [error];
}

/** Bounded public messages only: never surface a JWS, native error, or response body. */
function publicMessage(causes: unknown[]): string {
  if (causes.some((error) => error instanceof AppleBillingApiError && error.code === "conflict")) {
    return "This Apple purchase belongs to another Maple account. Sign in to that account or contact support.";
  }
  if (causes.some((error) => error instanceof AppleBillingSessionChangedError)) {
    return "Your account changed. Please try again.";
  }
  if (causes.length && causes.every((error) => error instanceof StoreKitCreditPendingError)) {
    return CREDIT_CONFIRMATION_PENDING;
  }
  return "We couldn't confirm your Apple purchases. Your purchases are saved by Apple; try again when you're connected.";
}

export function appleBillingErrorMessage(error: unknown): string {
  return publicMessage(recoveryCauses(error));
}

/** A mixed recovery must still report every failure that could involve a credit pack. */
export function appleCreditRecoveryError(error: unknown): string | null {
  const causes = recoveryCauses(error).filter(
    (cause) => !(cause instanceof AppleSubscriptionRejectionError)
  );
  return causes.length ? publicMessage(causes) : null;
}

/**
 * Runtime owner for one mounted iOS app. Sessions themselves fence every await
 * against SDK authority; the periodic check only reattaches recovery after a
 * refresh. No credentials or signed transactions are persisted by this layer.
 */
export class AppleBillingLifecycle {
  private userId: string | null = null;
  private identity: AppleBillingIdentity | null = null;
  private session: Session | null = null;
  private stopped = true;
  private readonly suspensions = new Map<string, number>();
  private operations = 0;
  private creditBlockers = 0;
  private purchasing = false;
  private scanAfterPurchase = false;
  private recovering: Promise<AppleTransactionResponse[]> | null = null;
  private retryAt: number | null = null;
  private failures = 0;
  private failureVersion = 0;
  private creditFailureVersion = 0;
  private ownerSequence = 0;
  private retryPolicy = new AppleBillingRetryPolicy();
  private retryOwner: { userId: string; apiOrigin: string } | null = null;
  private readonly listeners = new Set<() => void>();
  private state: AppleBillingLifecycleState = {
    ownerKey: null,
    ready: false,
    busy: false,
    creditBusy: false,
    recoveryError: null,
    creditRecoveryError: null
  };

  constructor(private readonly options: Options) {}

  /** Remount starts a fresh session; a disposed credential owner is never reused. */
  activate(): void {
    this.stopped = false;
    this.tick();
  }

  getSnapshot = (): AppleBillingLifecycleState => this.state;
  subscribe = (listener: () => void): (() => void) => {
    this.listeners.add(listener);
    return () => this.listeners.delete(listener);
  };

  private publish(patch: Partial<AppleBillingLifecycleState>): void {
    const next = { ...this.state, ...patch };
    if (
      next.ownerKey === this.state.ownerKey &&
      next.ready === this.state.ready &&
      next.busy === this.state.busy &&
      next.creditBusy === this.state.creditBusy &&
      next.creditScan === this.state.creditScan &&
      next.lastCreditPurchase === this.state.lastCreditPurchase &&
      next.recoveryError === this.state.recoveryError &&
      next.creditRecoveryError === this.state.creditRecoveryError
    )
      return;
    this.state = next;
    for (const listener of this.listeners) listener();
  }

  setUser(userId: string | null): void {
    if (this.userId !== userId) {
      this.revoke();
      this.resetRetryPolicy();
      this.userId = userId;
    }
    this.tick();
  }

  /** Synchronous disposal before the first await in logout/account deletion. */
  suspend(userId: string): () => void {
    if (this.userId !== userId || this.stopped) return () => {};
    this.suspensions.set(userId, (this.suspensions.get(userId) ?? 0) + 1);
    this.revoke();
    let released = false;
    return () => {
      if (released) return;
      released = true;
      const remaining = (this.suspensions.get(userId) ?? 1) - 1;
      if (remaining === 0) this.suspensions.delete(userId);
      else this.suspensions.set(userId, remaining);
      this.tick();
    };
  }

  dispose(): void {
    this.stopped = true;
    this.revoke();
    this.resetRetryPolicy();
  }

  private resetRetryPolicy(): void {
    this.retryPolicy = new AppleBillingRetryPolicy();
    this.retryOwner = null;
  }

  private revoke(): void {
    this.session?.dispose();
    this.session = null;
    this.identity = null;
    this.operations = 0;
    this.creditBlockers = 0;
    this.purchasing = false;
    this.scanAfterPurchase = false;
    this.recovering = null;
    this.retryAt = null;
    this.failures = 0;
    this.publish({
      ownerKey: null,
      ready: false,
      busy: false,
      creditBusy: false,
      creditScan: undefined,
      recoveryError: null,
      creditRecoveryError: null,
      lastCreditPurchase: undefined
    });
  }

  tick = (): void => {
    if (this.stopped || !this.userId || this.suspensions.has(this.userId)) return;
    let identity: AppleBillingIdentity;
    try {
      identity = this.options.readIdentity();
      if (identity.principalId !== this.userId) throw new AppleBillingSessionChangedError();
    } catch {
      this.revoke();
      return;
    }
    if (
      !this.identity ||
      identity.apiOrigin !== this.identity.apiOrigin ||
      identity.principalId !== this.identity.principalId ||
      identity.revision !== this.identity.revision
    ) {
      this.revoke();
      const owner = this.userId;
      if (this.retryOwner?.userId !== owner || this.retryOwner.apiOrigin !== identity.apiOrigin) {
        this.resetRetryPolicy();
        this.retryOwner = { userId: owner, apiOrigin: identity.apiOrigin };
      }
      try {
        const session = this.options.createSession(
          owner,
          (response) => {
            if (!this.current(session)) return;
            this.options.onAcknowledged(response, owner);
            if (response.credit_purchase && this.current(session)) {
              this.publish({ lastCreditPurchase: response.credit_purchase });
            }
          },
          (error) => {
            if (this.current(session)) this.failed(error);
          },
          this.retryPolicy,
          () => this.listenerRecovered(session)
        );
        this.session = session;
        this.identity = identity;
        this.publish({ ownerKey: `apple-session:${++this.ownerSequence}`, ready: true });
        void this.recover().catch(() => {});
      } catch {
        this.revoke();
      }
    } else if (
      !this.purchasing &&
      this.retryAt !== null &&
      this.now() >= this.retryAt &&
      !this.recovering
    ) {
      void this.recover().catch(() => {});
    }
  };

  private now(): number {
    return (this.options.now ?? Date.now)();
  }

  private listenerRecovered(session: Session): void {
    // Do not clear another ID's failure just because this listener finished.
    // Wait for any overlapping enumeration, then reconcile all pending IDs.
    void Promise.resolve(this.recovering)
      .catch(() => {})
      .then(() => {
        if (this.current(session) && this.state.recoveryError) {
          return this.recoverAutomatically();
        }
      })
      .catch(() => {});
  }

  private current(session: Session): boolean {
    if (
      this.stopped ||
      !this.userId ||
      this.suspensions.has(this.userId) ||
      this.session !== session
    )
      return false;
    try {
      session.assertCurrent();
      return true;
    } catch {
      return false;
    }
  }

  private requiredSession(): Session {
    this.tick();
    const session = this.session;
    if (!session || !this.current(session)) throw new AppleBillingSessionChangedError();
    return session;
  }

  assertOwner(ownerKey: string | null): void {
    this.requiredSession();
    if (!ownerKey || this.state.ownerKey !== ownerKey) throw new AppleBillingSessionChangedError();
  }

  private failed(error: unknown, reconciledCredits = false): void {
    this.failureVersion++;
    const creditError = appleCreditRecoveryError(error);
    if (creditError) this.creditFailureVersion++;
    if (shouldRetryAppleBilling(error)) {
      this.retryAt = this.now() + RETRY_DELAYS[Math.min(this.failures++, RETRY_DELAYS.length - 1)];
    }
    // A single subscription update cannot clear an earlier credit failure.
    this.publish({
      recoveryError: appleBillingErrorMessage(error),
      creditRecoveryError:
        creditError ?? (reconciledCredits ? null : this.state.creditRecoveryError)
    });
  }

  private async run<T>(
    session: Session,
    operation: (onCreditScan: (clear: boolean) => void) => Promise<T>,
    kind: "purchase" | "restore" | "recovery" = "purchase"
  ): Promise<T> {
    const clearsRecovery = kind !== "purchase";
    const failureVersion = this.failureVersion;
    const creditFailureVersion = this.creditFailureVersion;
    let scanned: ((clear: boolean) => void) | undefined;
    const creditScan =
      kind === "recovery" && this.creditBlockers === 0
        ? new Promise<boolean>((resolve) => {
            scanned = resolve;
          })
        : undefined;
    this.operations++;
    this.creditBlockers++;
    this.publish({ busy: true, creditBusy: true, creditScan });
    // Only automatic enumeration can release its own credit lock early. A
    // concurrent purchase, restore or later session keeps its own lock.
    let blocksCredits = true;
    const onCreditScan = (clear: boolean) => {
      if (!blocksCredits || !this.current(session)) return;
      if (clear) {
        blocksCredits = false;
        this.creditBlockers--;
      }
      this.publish({ creditBusy: this.creditBlockers > 0, creditScan: undefined });
      scanned?.(clear);
    };
    try {
      const result = await operation(onCreditScan);
      if (!this.current(session)) throw new AppleBillingSessionChangedError();
      if (clearsRecovery && this.failureVersion === failureVersion) {
        this.failures = 0;
        this.retryAt = null;
        this.publish({ recoveryError: null, creditRecoveryError: null });
      } else if (clearsRecovery && this.creditFailureVersion === creditFailureVersion) {
        this.publish({ creditRecoveryError: null });
      }
      return result;
    } catch (error) {
      if (this.current(session)) {
        this.failed(error, clearsRecovery && this.creditFailureVersion === creditFailureVersion);
      }
      throw error;
    } finally {
      scanned?.(false);
      if (this.session === session) {
        this.operations--;
        if (blocksCredits) this.creditBlockers--;
        this.publish({
          busy: this.operations > 0,
          creditBusy: this.creditBlockers > 0,
          creditScan: undefined
        });
      }
    }
  }

  private recover(): Promise<AppleTransactionResponse[]> {
    if (this.recovering) return this.recovering;
    const session = this.session;
    if (!session || !this.current(session))
      return Promise.reject(new AppleBillingSessionChangedError());
    this.retryAt = null;
    const request = this.run(session, (onCreditScan) => session.start(onCreditScan), "recovery");
    this.recovering = request;
    void request
      .finally(() => {
        if (this.recovering === request) this.recovering = null;
      })
      .catch(() => {});
    return request;
  }

  retry = async (): Promise<void> => {
    this.requiredSession();
    this.retryPolicy.retry();
    await this.recover();
  };

  /** Foreground/network events enumerate new evidence without lifting 400/409 blocks. */
  recoverAutomatically = async (): Promise<void> => {
    this.requiredSession();
    if (this.retryAt !== null && this.now() < this.retryAt) return;
    // Dismissing the system sheet can fire focus, pageshow and visibilitychange
    // before purchase() has delivered its verified transaction. Avoid racing
    // that callback with a partial queue snapshot. The listener stays active.
    if (this.purchasing) {
      this.scanAfterPurchase = true;
      return;
    }
    await this.recover();
  };

  purchase = async (
    productId: string,
    beforeSheet?: AbortSignal
  ): Promise<AppleBillingPurchaseResult> => {
    const session = this.requiredSession();
    const credit = productId.includes(".credits.");
    if (credit ? this.state.creditBusy : this.state.busy) throw new Error("apple_billing_busy");
    if (credit && this.state.creditRecoveryError) {
      throw new Error("apple_credit_recovery_incomplete");
    }
    this.purchasing = true;
    try {
      return await this.run(session, () => session.purchase(productId, beforeSheet));
    } finally {
      if (this.current(session)) {
        this.purchasing = false;
        if (this.scanAfterPurchase) {
          this.scanAfterPurchase = false;
          void this.recoverAutomatically().catch(() => {});
        }
      }
    }
  };

  restore = async (): Promise<AppleTransactionResponse[]> => {
    const session = this.requiredSession();
    if (this.state.busy) throw new Error("apple_billing_busy");
    return this.run(session, () => session.restore(), "restore");
  };
}

const mountedLifecycles = new Set<AppleBillingLifecycle>();

export function registerAppleBillingLifecycle(lifecycle: AppleBillingLifecycle): () => void {
  mountedLifecycles.add(lifecycle);
  return () => mountedLifecycles.delete(lifecycle);
}

export function suspendAppleBillingForAccount(userId: string | null | undefined): () => void {
  if (!userId) return () => {};
  const releases = [...mountedLifecycles].map((lifecycle) => lifecycle.suspend(userId));
  return () => releases.forEach((release) => release());
}
