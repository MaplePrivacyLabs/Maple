import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { AppleBillingRuntime } from "@/billing/AppleBillingProvider";
import { AppleBillingLifecycle } from "@/billing/appleBillingLifecycle";
import { AppleBillingSession } from "@/billing/appleBillingSession";
import { useStoreKitCatalog } from "@/billing/useAppleProducts";
import { CreditBalanceCard } from "@/components/apikeys/ApiCreditsSection";
import { AppleCreditCheckout } from "@/components/billing/AppleCreditPacks";
import { mapleAppVariant, nativeCallbackScheme } from "@/config/mapleAppVariant";
import "../../index.css";
import {
  storeKit,
  StoreKitRecovery,
  StoreKitRecoveryError,
  type SignedStoreKitTransaction,
  type StoreKitAcknowledgement,
  type StoreKitProduct
} from "@/services/storeKitService";

const bundle = nativeCallbackScheme(mapleAppVariant());
const creditPacks = [20000, 40000, 100000, 400000].map((credits) => ({
  credits,
  product_id: `${bundle}.credits.${credits}`
}));
const creditIds = creditPacks.map((pack) => pack.product_id);
const productIds = [
  `${bundle}.pro.monthly`,
  `${bundle}.max.monthly`,
  `${bundle}.pro.yearly`,
  ...creditIds
];
const fixtureOrigin = "http://127.0.0.1:38863";

// Only this loopback lab simulates Sandbox delivery for a local Xcode order.
// The original signed Xcode transaction still has to pass fixture verification.
function fixtureTransaction(tx: SignedStoreKitTransaction) {
  return tx.creditEnvironment === "Xcode" ? { ...tx, creditEnvironment: "Sandbox" } : tx;
}

const fixtureBridge: typeof storeKit = {
  ...storeKit,
  async purchase(id, token) {
    const result = await storeKit.purchase(id, token);
    return result.status === "success"
      ? { ...result, transaction: fixtureTransaction(result.transaction) }
      : result;
  },
  async getSignedTransactions(recoverCredit) {
    const result = await storeKit.getSignedTransactions(recoverCredit);
    return { ...result, transactions: result.transactions.map(fixtureTransaction) };
  },
  onTransaction: (receive) => storeKit.onTransaction((tx) => receive(fixtureTransaction(tx)))
};

function localSigningMetadata(
  transaction: SignedStoreKitTransaction,
  certificateSource: "verified_purchase" | "verified_recovery"
) {
  // Diagnostic bootstrap only: StoreKit has already verified this transaction.
  // Export only the public signing certificate, never the signed transaction.
  // The fixture server independently pins and verifies the certificate later.
  const decode = (part: string) => JSON.parse(atob(part.replace(/-/g, "+").replace(/_/g, "/")));
  try {
    const [header, payload] = transaction.jws.split(".");
    const environment = decode(payload).environment;
    const certificate = decode(header).x5c?.[0];
    return environment === "Xcode" && typeof certificate === "string"
      ? { environment, certificateSource, localSigningCertificate: certificate }
      : {
          environment: "unexpected",
          certificateSource: undefined,
          localSigningCertificate: undefined
        };
  } catch {
    return {
      environment: "unreadable",
      certificateSource: undefined,
      localSigningCertificate: undefined
    };
  }
}

async function fixtureRequest<T>(path: string, body?: unknown): Promise<T> {
  const response = await fetch(`${fixtureOrigin}${path}`, {
    method: body === undefined ? "GET" : "POST",
    headers: { "Content-Type": "application/json", "X-Maple-StoreKit-Fixture": "1" },
    body: body === undefined ? undefined : JSON.stringify(body),
    signal: AbortSignal.timeout(10_000)
  });
  if (!response.ok) throw new Error(`fixture_http_${response.status}`);
  return response.json();
}

type CheckoutMode = "normal" | "dropReply" | "dropFinish";

/** A fixture-only screen loaded by main.tsx after the native simulator guard. */
export default function StoreKitLab() {
  const [checkout, setCheckout] = useState<CheckoutMode | null>(null);
  return checkout ? <FixtureCheckout mode={checkout} /> : <Diagnostics onCheckout={setCheckout} />;
}

// Exercise the shipped checkout, account lifecycle and strict billing response
// parser against only the loopback verifier. No SDK credentials enter the lab.
function FixtureCheckout({ mode }: { mode: CheckoutMode }) {
  const [balance, setBalance] = useState(0);
  const [finishDropped, setFinishDropped] = useState(false);
  const catalog = useStoreKitCatalog(creditIds);
  const offers = creditPacks.flatMap((pack) => {
    const item = catalog.products.find((product) => product.productId === pack.product_id);
    return item?.isConsumable && item.subscriptionPeriod === null && item.formattedPrice
      ? [{ ...pack, price: item.formattedPrice }]
      : [];
  });
  const reset = useCallback(() => setBalance(0), []);
  const userId = "fixture";
  const lifecycle = useMemo(() => {
    let dropFinish = mode === "dropFinish";
    const bridge: typeof storeKit = {
      ...fixtureBridge,
      async purchase(id, token) {
        const result = await fixtureBridge.purchase(id, token);
        if (mode === "dropReply" && result.status === "success")
          throw new Error("fixture_native_reply_dropped");
        return result;
      },
      async finishTransaction(id) {
        await fixtureBridge.finishTransaction(id);
        if (dropFinish) {
          dropFinish = false;
          setFinishDropped(true);
          throw new Error("fixture_finish_reply_dropped");
        }
      }
    };
    const readIdentity = () => ({ principalId: userId, apiOrigin: fixtureOrigin, revision: 1 });
    return new AppleBillingLifecycle({
      readIdentity,
      createSession: (owner, onAcknowledged, onListenerError, retryPolicy, onListenerRecovered) =>
        new AppleBillingSession({
          userId: owner,
          openSecretApiUrl: fixtureOrigin,
          billingUrl: fixtureOrigin,
          allowInsecureLoopback: true,
          readIdentity,
          bridge,
          auth: { generateThirdPartyToken: async () => ({ token: "fixture-only" }) },
          fetch: async (input, init) => {
            if (new URL(String(input)).origin !== fixtureOrigin) throw new Error("fixture_origin");
            return fetch(input, {
              ...init,
              redirect: "error",
              headers: { "Content-Type": "application/json", "X-Maple-StoreKit-Fixture": "1" }
            });
          },
          onAcknowledged,
          onListenerError,
          retryPolicy,
          onListenerRecovered
        }),
      onAcknowledged: (ack) => {
        if (ack.api_credit_balance !== undefined) setBalance(ack.api_credit_balance);
      }
    });
  }, [mode]);
  return (
    <AppleBillingRuntime lifecycle={lifecycle} userId={userId} onAccountChange={reset}>
      <main className="h-dvh space-y-4 overflow-y-auto bg-background px-4 pb-8 pt-16 text-foreground">
        <p className="text-center text-xs text-muted-foreground">
          Local StoreKit test · No real charges
        </p>
        <CreditBalanceCard balance={balance} />
        <AppleCreditCheckout catalog={catalog} offers={offers} isGuest={false} />
        {finishDropped && <p>Test finish reply dropped</p>}
      </main>
    </AppleBillingRuntime>
  );
}

function Diagnostics({ onCheckout }: { onCheckout: (mode: CheckoutMode) => void }) {
  const [products, setProducts] = useState<StoreKitProduct[]>([]);
  const [busy, setBusy] = useState(false);
  const [showCertificate, setShowCertificate] = useState(false);
  const [status, setStatus] = useState<Record<string, unknown>>({
    purchaseStatus: "idle",
    unfinishedCount: 0,
    acknowledgedCount: 0,
    listenerCount: 0,
    automaticRecovery: false
  });
  const recoveryRef = useRef<StoreKitRecovery | null>(null);
  const automaticRef = useRef(false);
  const mountedRef = useRef(false);

  const update = useCallback((values: Record<string, unknown>) => {
    if (mountedRef.current) setStatus((current) => ({ ...current, ...values }));
  }, []);

  const refreshTransactions = useCallback(async () => {
    const result = await storeKit.getSignedTransactions();
    const firstTransaction = result.transactions[0];
    update({
      ...(firstTransaction ? localSigningMetadata(firstTransaction, "verified_recovery") : {}),
      transactionCount: result.transactions.length,
      unfinishedCount: result.unfinishedTransactionIds.length,
      unfinishedTransactionIds: result.unfinishedTransactionIds,
      signedTransactionsPresent: result.transactions.every((tx) => tx.jws.split(".").length === 3)
    });
  }, [update]);

  const withTransactionRefresh = useCallback(
    async (operation: () => Promise<void>) => {
      let failed = false;
      let failure: unknown;
      try {
        await operation();
      } catch (error) {
        failed = true;
        failure = error;
      }
      try {
        await refreshTransactions();
      } catch (error) {
        // Preserve the recovery error if refreshing also fails.
        if (!failed) {
          failed = true;
          failure = error;
        }
      }
      if (failed) throw failure;
    },
    [refreshTransactions]
  );

  const recordAcknowledgement = useCallback((ack: StoreKitAcknowledgement) => {
    if (!mountedRef.current) return;
    setStatus((current) => ({
      ...current,
      acknowledgedCount: Number(current.acknowledgedCount) + 1,
      acknowledgedTransactionId: ack.acknowledged_transaction_id,
      paymentProvider: ack.payment_provider
    }));
  }, []);

  useEffect(() => {
    mountedRef.current = true;
    const recovery = new StoreKitRecovery(storeKit, async (signed_transaction) => {
      const ack = await fixtureRequest<StoreKitAcknowledgement>(
        "/v1/maple/subscription/apple/transactions",
        { signed_transaction }
      );
      return ack;
    });
    recoveryRef.current = recovery;
    let disposed = false;
    const unlisteners: (() => void)[] = [];
    const register = async () => {
      const transactionListener = await storeKit.onTransaction((transaction) => {
        if (disposed) return;
        setStatus((current) => ({
          ...current,
          listenerCount: Number(current.listenerCount) + 1,
          listenerTransactionId: transaction.transactionId,
          listenerJwsPresent: transaction.jws.split(".").length === 3
        }));
        if (automaticRef.current) {
          void withTransactionRefresh(async () => {
            const ack = await recovery.acknowledge(transaction);
            if (!disposed) recordAcknowledgement(ack);
          }).catch(() => update({ error: "listener_recovery_pending" }));
        }
      });
      if (disposed) transactionListener();
      else unlisteners.push(transactionListener);
      const storefrontListener = await storeKit.onStorefront((storefront) =>
        update({ storefront })
      );
      if (disposed) storefrontListener();
      else unlisteners.push(storefrontListener);
      if (!disposed) update({ listenersReady: true });
    };
    void register().catch(() => update({ error: "listener_registration_failed" }));
    return () => {
      disposed = true;
      mountedRef.current = false;
      recovery.dispose();
      recoveryRef.current = null;
      for (const unlisten of unlisteners) unlisten();
    };
  }, [recordAcknowledgement, update, withTransactionRefresh]);

  async function run(operation: () => Promise<void>) {
    setBusy(true);
    update({ error: null });
    try {
      await operation();
    } catch (error) {
      // Native errors and JWS are deliberately not reflected into the UI/logs.
      const message = error instanceof Error ? error.message : "native_operation_failed";
      update({
        error: /^(fixture_http_\d{3}|storekit_[a-z_]+)$/.test(message)
          ? message
          : "operation_failed"
      });
    } finally {
      if (mountedRef.current) setBusy(false);
    }
  }

  async function purchase(productId: string) {
    await withTransactionRefresh(async () => {
      const token = await fixtureRequest<{ app_account_token: string }>(
        "/v1/maple/subscription/apple/account-token"
      );
      const result = await storeKit.purchase(productId, token.app_account_token);
      update({ purchaseStatus: result.status });
      if (result.status === "success") {
        const tx: SignedStoreKitTransaction = result.transaction;
        update({
          ...localSigningMetadata(tx, "verified_purchase"),
          purchaseTransactionId: tx.transactionId,
          purchaseProductId: tx.productId,
          purchaseJwsPresent: tx.jws.split(".").length === 3
        });
        if (automaticRef.current && recoveryRef.current) {
          recordAcknowledgement(await recoveryRef.current.acknowledge(tx));
        }
      }
    });
  }

  async function recoverPurchases(restore: boolean) {
    await withTransactionRefresh(async () => {
      try {
        const recovery = recoveryRef.current!;
        const acknowledgements = await (restore ? recovery.restore() : recovery.recover());
        acknowledgements.forEach(recordAcknowledgement);
      } catch (error) {
        if (error instanceof StoreKitRecoveryError) {
          error.acknowledgements.forEach(recordAcknowledgement);
        }
        throw error;
      }
    });
  }

  const { localSigningCertificate, ...statusBeforeCertificate } = status;
  const buttonClass = "rounded border border-gray-500 px-3 py-2 text-left disabled:opacity-50";
  if (showCertificate) {
    return (
      <main className="h-dvh bg-white px-3 pb-3 pt-14 text-black">
        <button className={buttonClass} onClick={() => setShowCertificate(false)}>
          Back
        </button>
        <h1 className="mt-3 text-sm font-semibold">Public Xcode signing certificate</h1>
        <pre
          aria-label="Public Xcode signing certificate"
          className="mt-2 whitespace-pre-wrap break-all font-mono text-[11px] leading-[13px]"
        >
          {typeof localSigningCertificate === "string"
            ? localSigningCertificate
            : "No public certificate available"}
        </pre>
      </main>
    );
  }
  return (
    <main className="h-dvh overflow-y-auto bg-white px-5 pb-8 pt-16 text-black">
      <h1 className="text-xl font-semibold">StoreKit local experiment</h1>
      <p className="my-2 text-sm">Xcode fixtures only. No real charges or Maple plan access.</p>
      <div className="my-4 grid grid-cols-2 gap-2">
        <button
          className={buttonClass}
          disabled={busy}
          onClick={() =>
            void run(async () => {
              const loaded = await storeKit.getProducts(productIds);
              setProducts(loaded);
              update({
                productIDs: loaded.map((product) => product.productId),
                storefront: await storeKit.getStorefront()
              });
            })
          }
        >
          Load products
        </button>
        <button
          className={buttonClass}
          disabled={busy || products.length === 0}
          onClick={() => void run(() => purchase(productIds[0]))}
        >
          Purchase Pro
        </button>
        <button
          className={buttonClass}
          disabled={busy}
          onClick={() => void run(refreshTransactions)}
        >
          List transactions
        </button>
        <button
          className={buttonClass}
          disabled={busy}
          onClick={() => void run(() => recoverPurchases(false))}
        >
          Recover purchases
        </button>
        <button
          className={buttonClass}
          disabled={busy}
          onClick={() => void run(() => recoverPurchases(true))}
        >
          Restore purchases
        </button>
        <button
          className={buttonClass}
          disabled={busy}
          onClick={() => void run(() => storeKit.manageSubscriptions())}
        >
          Manage subscriptions
        </button>
        <button
          className={buttonClass}
          disabled={busy}
          onClick={() => {
            automaticRef.current = !automaticRef.current;
            update({ automaticRecovery: automaticRef.current });
          }}
        >
          Toggle automatic recovery
        </button>
        <button
          className={buttonClass}
          disabled={busy || typeof localSigningCertificate !== "string"}
          onClick={() => setShowCertificate(true)}
        >
          Show public certificate
        </button>
        <button
          className={buttonClass}
          disabled={busy || !products.some((p) => p.productId === creditIds[0] && p.isConsumable)}
          onClick={() => void run(() => purchase(creditIds[0]))}
        >
          Purchase credits
        </button>
        <button className={buttonClass} disabled={busy} onClick={() => onCheckout("normal")}>
          Credit checkout
        </button>
        <button className={buttonClass} disabled={busy} onClick={() => onCheckout("dropReply")}>
          Drop checkout reply
        </button>
        <button className={buttonClass} disabled={busy} onClick={() => onCheckout("dropFinish")}>
          Drop finish reply
        </button>
      </div>
      {products.map((product) => (
        <p key={product.productId} className="text-sm">
          {product.title}: {product.formattedPrice}
        </p>
      ))}
      <pre
        role="status"
        data-testid="storekit-status"
        className="mt-4 whitespace-pre-wrap break-all text-xs"
      >
        {JSON.stringify({ ...statusBeforeCertificate, busy, localSigningCertificate }, null, 2)}
      </pre>
    </main>
  );
}
