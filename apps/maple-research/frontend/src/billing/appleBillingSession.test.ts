import { describe, expect, test } from "bun:test";
import { spawnSync } from "node:child_process";
import {
  storeKit,
  StoreKitCreditPendingError,
  StoreKitRecoveryError,
  type SignedStoreKitTransaction,
  type StoreKitBridge,
  type StoreKitPurchaseResult
} from "@/services/storeKitService";
import { AppleBillingApiError, type AppleTransactionResponse } from "./appleBillingApi";
import { AppleBillingLifecycle, appleCreditRecoveryError } from "./appleBillingLifecycle";
import { AppleBillingRetryPolicy } from "./appleBillingRetryPolicy";
import {
  AppleBillingSession,
  AppleBillingSessionChangedError,
  type AppleBillingIdentity,
  type AppleBillingSessionOptions
} from "./appleBillingSession";

const accountToken = "11111111-1111-4111-8111-111111111111";
const transaction: SignedStoreKitTransaction = {
  transactionId: "9007199254740993",
  originalTransactionId: "9007199254740993",
  productId: "cloud.opensecret.maple.pro.monthly",
  jws: "opaque-test-transaction"
};

function deferred<T>() {
  let resolve!: (value: T) => void;
  let reject!: (reason?: unknown) => void;
  const promise = new Promise<T>((accept, fail) => {
    resolve = accept;
    reject = fail;
  });
  return { promise, resolve, reject };
}

function response(id = transaction.transactionId): AppleTransactionResponse {
  return {
    acknowledged_transaction_id: id,
    payment_provider: "stripe",
    is_subscribed: true,
    stripe_customer_id: null,
    product_id: "existing-max",
    product_name: "Max",
    subscription_status: "active",
    current_period_end: null,
    can_chat: true,
    chats_remaining: null,
    total_tokens: null,
    used_tokens: null,
    usage_reset_date: null,
    ios_iap_enabled: false,
    ios_us_external_link_enabled: false,
    subscriptions: [
      { provider: "apple", plan: "Pro", state: "active", renews_at: null, manage: "app_store" }
    ]
  };
}

function json(value: unknown, status = 200) {
  return new Response(JSON.stringify(value), {
    status,
    headers: { "Content-Type": "application/json" }
  });
}

function fixture() {
  let identity: AppleBillingIdentity = {
    apiOrigin: "https://opensecret.example.test",
    principalId: "account-a",
    revision: 1
  };
  let listener: ((transaction: SignedStoreKitTransaction) => void) | undefined;
  let listed = [transaction];
  let purchaseResult: StoreKitPurchaseResult = { status: "success", transaction };
  let mints = 0;
  let syncs = 0;
  let removals = 0;
  const finished: string[] = [];
  const purchases: { productId: string; token: string }[] = [];
  const notifications: AppleTransactionResponse[] = [];
  const errors: unknown[] = [];
  const calls: { url: string; init: RequestInit }[] = [];
  const bridge: StoreKitBridge = {
    getProducts: async () => [],
    purchase: async (productId, token) => {
      purchases.push({ productId, token });
      return purchaseResult;
    },
    getSignedTransactions: async () => ({
      transactions: listed,
      unfinishedTransactionIds: listed.map((tx) => tx.transactionId)
    }),
    finishTransaction: async (id) => {
      finished.push(id);
    },
    sync: async () => {
      syncs++;
    },
    getStorefront: async () => "USA",
    manageSubscriptions: async () => {},
    onStorefront: async () => () => {},
    onTransaction: async (callback) => {
      listener = callback;
      return () => {
        removals++;
      };
    }
  };
  const options: AppleBillingSessionOptions = {
    userId: "account-a",
    openSecretApiUrl: identity.apiOrigin,
    billingUrl: "https://billing.example.test",
    readIdentity: () => identity,
    auth: {
      generateThirdPartyToken: async (audience) => {
        expect(audience).toBe("https://billing.example.test");
        return { token: `test-jwt-${++mints}` };
      }
    },
    bridge,
    fetch: async (input, init) => {
      const url = String(input);
      calls.push({ url, init: init! });
      return url.endsWith("/account-token")
        ? json({ app_account_token: accountToken })
        : json(response());
    },
    onAcknowledged: (ack) => {
      notifications.push(ack);
    },
    onListenerError: (error) => {
      errors.push(error);
    }
  };
  return {
    options,
    bridge,
    finished,
    purchases,
    notifications,
    errors,
    calls,
    get mints() {
      return mints;
    },
    get syncs() {
      return syncs;
    },
    get removals() {
      return removals;
    },
    emit(tx = transaction) {
      listener?.(tx);
    },
    identity(value: AppleBillingIdentity) {
      identity = value;
    },
    advance(principalId: string | null = "account-a") {
      identity = { ...identity, principalId, revision: identity.revision + 1 };
    },
    list(value: SignedStoreKitTransaction[]) {
      listed = value;
    },
    result(value: StoreKitPurchaseResult) {
      purchaseResult = value;
    },
    session(overrides: Partial<AppleBillingSessionOptions> = {}) {
      return new AppleBillingSession({ ...options, ...overrides });
    }
  };
}

describe("consumable credit delivery", () => {
  const productId = "cloud.opensecret.maple.dev.credits.20000";
  const credit = { ...transaction, productId };
  const grant = { product_id: productId, credits: 20000 };
  const sandbox = { ...credit, isAutoRenewable: false, creditEnvironment: "Sandbox" };
  const delivered = {
    acknowledged_transaction_id: sandbox.transactionId,
    environment: sandbox.creditEnvironment,
    credit_purchase: grant,
    api_credit_balance: 25000
  };

  test("recovers the exact webhook delivery after a rejected device receipt without a restart", async () => {
    const f = fixture();
    f.result({ status: "success", transaction: sandbox });
    const routes: string[] = [];
    const session = f.session({
      fetch: async (url, init) => {
        const path = new URL(String(url)).pathname;
        routes.push(path.split("/").pop()!);
        if (path.endsWith("/account-token")) return json({ app_account_token: accountToken });
        if (path.endsWith("/transactions")) return json({ code: "apple_transaction_invalid" }, 400);
        expect(path).toBe("/v1/maple/subscription/apple/credit-delivery");
        expect(init!.method).toBe("POST");
        expect(JSON.parse(init!.body as string)).toEqual({
          transaction_id: sandbox.transactionId,
          environment: "Sandbox",
          product_id: productId
        });
        return json({ delivery: delivered });
      }
    });
    const purchase = await session.purchase(productId);
    expect(purchase).toMatchObject({ status: "success", acknowledgement: delivered });
    expect(routes).toEqual(["account-token", "transactions", "credit-delivery"]);
    expect(f.notifications).toEqual([delivered]);
    expect(f.purchases).toHaveLength(1);
    expect(f.finished).toEqual([sandbox.transactionId]);
    session.dispose();
  });

  test("a rejected revision stays blocked while the same order can be confirmed later by the webhook", async () => {
    const f = fixture();
    f.list([]);
    let posted = 0;
    let checked = 0;
    let visible = false;
    const session = f.session({
      fetch: async (input) => {
        if (String(input).endsWith("/transactions")) {
          posted++;
          return json({}, 400);
        }
        checked++;
        return json({ delivery: visible ? delivered : null });
      }
    });
    const first = session.acknowledge(sandbox);
    await expect(first).rejects.toBeInstanceOf(StoreKitCreditPendingError);
    expect(f.finished).toEqual([]);
    expect(f.notifications).toEqual([]);
    visible = true;
    // StoreKit skipped the ID on the second pass. The retained revision must
    // carry its verified environment without reposting the rejected JWS.
    await expect(session.recover()).resolves.toEqual([delivered]);
    expect(f.finished).toEqual([sandbox.transactionId]);
    expect(f.notifications).toEqual([delivered]);
    expect([posted, checked]).toEqual([1, 3]);
    session.dispose();
  });

  test("listener and purchase share one delivery lookup and one finish when the response is lost", async () => {
    const f = fixture();
    f.result({ status: "success", transaction: sandbox });
    f.list([]);
    const checking = deferred<void>();
    const pending = deferred<Response>();
    const session = f.session({
      fetch: async (input) => {
        if (String(input).endsWith("/account-token"))
          return json({ app_account_token: accountToken });
        if (String(input).endsWith("/transactions")) throw new TypeError("response interrupted");
        checking.resolve();
        return pending.promise;
      }
    });
    await session.start();
    const purchase = session.purchase(productId);
    await checking.promise;
    f.emit(sandbox);
    pending.resolve(json({ delivery: delivered }));
    await expect(purchase).resolves.toEqual({ status: "success", acknowledgement: delivered });
    expect(f.finished).toEqual([sandbox.transactionId]);
    expect(f.notifications).toEqual([delivered]);
    expect(f.purchases).toHaveLength(1);
    expect(f.errors).toEqual([]);
    session.dispose();
  });

  test("disposal during delivery lookup cannot publish or finish the old account's receipt", async () => {
    const f = fixture();
    const checking = deferred<void>();
    const pending = deferred<Response>();
    const session = f.session({
      fetch: async (input) => {
        if (String(input).endsWith("/transactions")) return json({}, 400);
        checking.resolve();
        return pending.promise;
      }
    });
    const confirmation = session.acknowledge(sandbox);
    await checking.promise;
    f.advance("account-b");
    session.dispose();
    pending.resolve(json({ delivery: delivered }));
    await expect(confirmation).rejects.toBeInstanceOf(AppleBillingSessionChangedError);
    expect(f.finished).toEqual([]);
    expect(f.notifications).toEqual([]);
  });

  test("an older billing server without a delivery route still accepts a safe signed replay", async () => {
    const f = fixture();
    let submitted = 0;
    const ack = { ...response(), credit_purchase: grant, api_credit_balance: 20000 };
    const session = f.session({
      fetch: async (input) => {
        if (String(input).endsWith("/credit-delivery")) return json({}, 404);
        return ++submitted === 1 ? json({}, 503) : json(ack);
      }
    });
    await expect(session.acknowledge(sandbox)).resolves.toEqual(ack);
    expect(f.finished).toEqual([sandbox.transactionId]);
    expect(submitted).toBe(2);
    session.dispose();
  });

  test("ownership, authentication, rate limits and a wrong order never trigger a lookup", async () => {
    for (const status of [401, 403, 409, 429, 200]) {
      const f = fixture();
      const calls: string[] = [];
      const session = f.session({
        fetch: async (url) => {
          calls.push(String(url).split("/").pop()!);
          return json({ ...response("41"), credit_purchase: grant }, status);
        }
      });
      await expect(session.acknowledge(sandbox)).rejects.toThrow();
      expect(calls).toEqual(status === 401 ? ["transactions", "transactions"] : ["transactions"]);
      expect(f.finished).toEqual([]);
      expect(f.notifications).toEqual([]);
      session.dispose();
    }
  });

  test("missing or revoked credit environment disables the independent lookup", async () => {
    for (const env of [undefined, "Xcode"]) {
      const f = fixture();
      const session = f.session({
        fetch: async (url) => {
          f.calls.push({ url: String(url), init: {} });
          return json({}, 400);
        }
      });
      await expect(
        session.acknowledge({ ...sandbox, creditEnvironment: env })
      ).rejects.toBeInstanceOf(AppleBillingApiError);
      expect(f.calls).toHaveLength(1);
      expect(f.finished).toEqual([]);
      session.dispose();
    }
  });

  test("a lost native purchase callback reconciles signed unfinished credits without opening another sheet", async () => {
    const f = fixture();
    const queries: unknown[] = [];
    const scan = f.bridge.getSignedTransactions;
    f.bridge.getSignedTransactions = async (recoverCredit) => {
      queries.push(recoverCredit);
      return scan(recoverCredit);
    };
    f.list([
      {
        ...transaction,
        transactionId: "31",
        originalTransactionId: "31",
        isAutoRenewable: true,
        jws: "other-plan"
      },
      sandbox
    ]);
    let sheets = 0;
    f.bridge.purchase = async () => {
      sheets++;
      throw new Error("native reply lost");
    };
    const session = f.session({
      fetch: async (input) => {
        if (String(input).endsWith("/account-token"))
          return json({ app_account_token: accountToken });
        if (String(input).endsWith("/transactions")) return json({}, 400);
        return json({ delivery: delivered });
      }
    });
    await expect(session.purchase(productId)).resolves.toEqual({ status: "reconciled" });
    expect(queries).toEqual([{ productId, appAccountToken: accountToken }]);
    f.list([]);
    await session.recover();
    expect(queries).toEqual([{ productId, appAccountToken: accountToken }, undefined]);
    expect(sheets).toBe(1);
    expect(f.finished).toEqual([sandbox.transactionId]);
    expect(f.notifications).toEqual([delivered]);
    session.dispose();
  });

  test("a missing native callback cannot turn an empty or unverified queue into success", async () => {
    for (const unfinishedTransactionIds of [[], [sandbox.transactionId]]) {
      const f = fixture();
      f.bridge.purchase = async () => {
        throw new Error("native error");
      };
      f.bridge.getSignedTransactions = async () => ({ transactions: [], unfinishedTransactionIds });
      const session = f.session();
      await expect(session.purchase(productId)).rejects.toThrow();
      expect(f.calls).toHaveLength(1);
      expect(f.finished).toEqual([]);
      expect(f.notifications).toEqual([]);
      session.dispose();
    }
  });

  test("leaving checkout before the account token arrives never opens a delayed sheet", async () => {
    const f = fixture();
    const token = deferred<Response>();
    const requested = deferred<void>();
    const session = f.session({
      fetch: async () => {
        requested.resolve();
        return token.promise;
      }
    });
    const tap = new AbortController();
    const purchase = session.purchase(productId, tap.signal);
    await requested.promise;
    tap.abort();
    token.resolve(json({ app_account_token: accountToken }));
    await expect(purchase).resolves.toEqual({ status: "cancelled" });
    expect(f.purchases).toHaveLength(0);
    session.dispose();
  });

  test("once a sheet opens, dismissing checkout cannot abandon its paid receipt", async () => {
    const f = fixture();
    const tap = new AbortController();
    f.bridge.purchase = async () => {
      tap.abort();
      return { status: "success", transaction: credit };
    };
    const session = f.session({
      fetch: async (url) =>
        String(url).endsWith("/account-token")
          ? json({ app_account_token: accountToken })
          : json({ ...response(), credit_purchase: grant })
    });
    await expect(session.purchase(productId, tap.signal)).resolves.toMatchObject({
      status: "success"
    });
    expect(f.finished).toEqual([credit.transactionId]);
    session.dispose();
  });

  test("a late credit update during account-token lookup prevents a second payment sheet", async () => {
    const f = fixture();
    f.list([]);
    const tokenLookup = deferred<void>();
    const token = deferred<Response>();
    const confirmation = deferred<Response>();
    const recovered = deferred<void>();
    const session = f.session({
      onListenerRecovered: recovered.resolve,
      fetch: async (url) => {
        if (String(url).endsWith("/account-token")) {
          tokenLookup.resolve();
          return token.promise;
        }
        return confirmation.promise;
      }
    });
    await session.start();
    const purchase = session.purchase(productId);
    await tokenLookup.promise;
    f.emit({ ...credit, isAutoRenewable: false });
    token.resolve(json({ app_account_token: accountToken }));
    await expect(purchase).rejects.toBeInstanceOf(StoreKitCreditPendingError);
    expect(f.purchases).toEqual([]);
    confirmation.resolve(json({ ...response(), credit_purchase: grant }));
    await recovered.promise;
    expect(f.notifications).toHaveLength(1);
    expect(f.finished).toEqual([credit.transactionId]);
    expect(f.purchases).toEqual([]);
    session.dispose();
  });

  test("a slow verified subscription check does not serialize credit checkout behind it", async () => {
    const f = fixture();
    const pendingSubscription = deferred<Response>();
    const checking = deferred<void>();
    f.list([{ ...transaction, isAutoRenewable: true }]);
    f.result({
      status: "success",
      transaction: { ...credit, transactionId: "42", originalTransactionId: "42", jws: "pack" }
    });
    const lifecycle = new AppleBillingLifecycle({
      readIdentity: f.options.readIdentity,
      createSession: (_, onAcknowledged, onListenerError, retryPolicy, onListenerRecovered) =>
        f.session({
          onAcknowledged,
          onListenerError,
          retryPolicy,
          onListenerRecovered,
          fetch: async (url, init) => {
            if (String(url).endsWith("/account-token"))
              return json({ app_account_token: accountToken });
            if (JSON.parse(String(init?.body)).signed_transaction === "pack") {
              return json({ ...response("42"), credit_purchase: grant, api_credit_balance: 20000 });
            }
            checking.resolve();
            return pendingSubscription.promise;
          }
        }),
      onAcknowledged: (status) => f.notifications.push(status)
    });
    lifecycle.activate();
    lifecycle.setUser(f.options.userId);
    const background = lifecycle.recoverAutomatically();
    await checking.promise;
    expect(lifecycle.getSnapshot()).toMatchObject({ busy: true, creditBusy: false });
    const purchase = lifecycle.purchase(productId);
    await expect(lifecycle.purchase(productId)).rejects.toThrow("apple_billing_busy");
    await expect(purchase).resolves.toMatchObject({ status: "success" });
    expect(f.purchases).toHaveLength(1);
    expect(f.finished).toEqual(["42"]);
    expect(lifecycle.getSnapshot()).toMatchObject({ busy: true, creditBusy: false });
    pendingSubscription.resolve(json({}, 409));
    await expect(background).rejects.toBeInstanceOf(StoreKitRecoveryError);
    expect(lifecycle.getSnapshot().creditRecoveryError).toBeNull();
    expect(lifecycle.getSnapshot().recoveryError).toContain("another Maple account");
    lifecycle.dispose();
  });

  test("unknown, unverified and retained credits never open checkout as subscription-only work", async () => {
    for (const item of [credit, { ...credit, isAutoRenewable: true }, transaction]) {
      const f = fixture();
      f.list([item]);
      const session = f.session({ fetch: async () => json({}, 409) });
      const scans: boolean[] = [];
      const onScan = (clear: boolean) => {
        scans.push(clear);
      };
      await expect(session.start(onScan)).rejects.toBeInstanceOf(StoreKitRecoveryError);
      f.list([]);
      await expect(session.start(onScan)).rejects.toBeInstanceOf(StoreKitRecoveryError);
      expect(scans).toEqual([false, false]);
      session.dispose();
    }
    const f = fixture();
    f.bridge.getSignedTransactions = async () => ({
      transactions: [],
      unfinishedTransactionIds: ["23"]
    });
    const session = f.session();
    let released: boolean | undefined;
    await expect(
      session.start((clear) => {
        released = clear;
      })
    ).rejects.toBeInstanceOf(StoreKitRecoveryError);
    expect(released).toBe(false);
    session.dispose();
  });

  test("only definitive verified subscription rejections are unrelated to the credit queue", async () => {
    for (const [tx, status, blocks] of [
      [{ ...transaction, isAutoRenewable: true }, 409, false],
      [{ ...transaction, isAutoRenewable: true }, 400, false],
      [{ ...transaction, isAutoRenewable: true }, 401, true],
      [{ ...transaction, isAutoRenewable: true }, 429, true],
      [{ ...transaction, isAutoRenewable: true }, 503, true],
      [transaction, 409, true],
      [transaction, 400, true],
      [{ ...credit, isAutoRenewable: false }, 409, true],
      [{ ...credit, isAutoRenewable: true }, 409, true]
    ] as const) {
      const f = fixture();
      f.list([]);
      const delivered = deferred<unknown>();
      const session = f.session({
        fetch: async () => json({}, status),
        onListenerError: delivered.resolve
      });
      await session.start();
      f.emit(tx);
      expect(!!appleCreditRecoveryError(await delivered.promise)).toBe(blocks);
      const retry = await session.recover().catch((error: unknown) => error);
      expect(retry).toBeInstanceOf(StoreKitRecoveryError);
      expect(!!appleCreditRecoveryError(retry)).toBe(blocks);
      expect(f.finished).toEqual([]);
      session.dispose();
    }
  });

  test("a subscription conflict survives a credit outage, retry and separate purchase", async () => {
    const f = fixture();
    const subscription = {
      ...transaction,
      productId: "cloud.opensecret.maple.dev.pro.monthly",
      isAutoRenewable: true
    };
    const pack = {
      ...credit,
      transactionId: "42",
      originalTransactionId: "42",
      jws: "signed-credit",
      isAutoRenewable: false
    };
    f.list([subscription, pack]);
    let offline = true;
    const lifecycle = new AppleBillingLifecycle({
      readIdentity: f.options.readIdentity,
      createSession: (_, onAcknowledged, onListenerError, retryPolicy, onListenerRecovered) =>
        f.session({
          onAcknowledged,
          onListenerError,
          retryPolicy,
          onListenerRecovered,
          fetch: async (input, init) => {
            if (String(input).endsWith("/account-token"))
              return json({ app_account_token: accountToken });
            const signed = JSON.parse(init!.body as string).signed_transaction;
            if (signed === subscription.jws) return json({}, 409);
            if (offline) return json({}, 503);
            return json({ ...response(signed === pack.jws ? "42" : "43"), credit_purchase: grant });
          }
        }),
      onAcknowledged: (ack) => f.notifications.push(ack)
    });
    lifecycle.activate();
    lifecycle.setUser(f.options.userId);
    await expect(lifecycle.recoverAutomatically()).rejects.toBeInstanceOf(StoreKitRecoveryError);
    expect(lifecycle.getSnapshot().recoveryError).toContain("another Maple account");
    expect(lifecycle.getSnapshot().creditRecoveryError).toContain("confirming your credits");
    await expect(lifecycle.purchase(productId)).rejects.toThrow();
    expect(f.purchases).toEqual([]);
    expect(f.finished).toEqual([]);

    // Both retained receipts still need processing even when omitted by StoreKit.
    f.list([]);
    offline = false;
    await expect(lifecycle.retry()).rejects.toBeInstanceOf(StoreKitRecoveryError);
    expect(lifecycle.getSnapshot().creditRecoveryError).toBeNull();
    expect(lifecycle.getSnapshot().recoveryError).toContain("another Maple account");
    expect(f.finished).toEqual(["42"]);
    expect(f.purchases).toEqual([]);

    f.result({
      status: "success",
      transaction: {
        ...pack,
        transactionId: "43",
        originalTransactionId: "43",
        jws: "next-credit"
      }
    });
    await expect(lifecycle.purchase(productId)).resolves.toMatchObject({ status: "success" });
    expect(f.purchases).toEqual([{ productId, token: accountToken }]);
    expect(f.finished).toEqual(["42", "43"]);
    expect(f.notifications.map((ack) => ack.credit_purchase)).toEqual([grant, grant]);
    expect(lifecycle.getSnapshot().recoveryError).toContain("another Maple account");
    lifecycle.dispose();
  });

  function creditFixture(confirm: () => Response) {
    const f = fixture();
    f.result({ status: "success", transaction: credit });
    f.list([credit]);
    const session = f.session({
      fetch: async (input, init) => {
        if (String(input).endsWith("/account-token")) {
          return json({ app_account_token: accountToken });
        }
        expect(JSON.parse(init!.body as string)).toEqual({ signed_transaction: credit.jws });
        return confirm();
      }
    });
    return { ...f, session };
  }

  test("lost JSON or an unreadable plan snapshot requires a separate exact delivery", async () => {
    for (const responseBody of [
      new Response('{"acknowledged_transaction_id":'),
      json({ ...response(), credit_purchase: grant, used_tokens: "unreadable" })
    ]) {
      const f = fixture();
      const session = f.session({
        fetch: async (url) => {
          if (String(url).endsWith("/transactions")) return responseBody;
          return json({ delivery: delivered });
        }
      });
      await expect(session.acknowledge(sandbox)).resolves.toEqual(delivered);
      expect(f.finished).toEqual([sandbox.transactionId]);
      expect(f.notifications).toEqual([delivered]);
      session.dispose();
    }
  });

  test("never accepts a contradictory grant, even when an independent grant would be available", async () => {
    for (const wrong of [
      { ...grant, credits: 20001 },
      { ...grant, product_id: "other.credits.20000" },
      undefined
    ]) {
      const f = fixture();
      const session = f.session({
        fetch: async (url) => {
          if (String(url).endsWith("/transactions"))
            return json({ ...response(), credit_purchase: wrong });
          return json({ delivery: delivered });
        }
      });
      await expect(session.acknowledge(sandbox)).rejects.toBeInstanceOf(AppleBillingApiError);
      expect(f.finished).toEqual([]);
      expect(f.notifications).toEqual([]);
      session.dispose();
    }
  });

  for (const interruption of ["response lost", "body interrupted", "status unavailable"]) {
    test(`recovers a committed credit when ${interruption} without another order`, async () => {
      const ack = { ...response(), credit_purchase: grant, api_credit_balance: 25000 };
      let attempts = 0;
      const f = creditFixture(() => {
        if (++attempts > 1) return json(ack);
        if (interruption === "response lost") throw new TypeError("fetch failed");
        if (interruption === "body interrupted") {
          const reply = json(ack);
          reply.json = async () => {
            throw new TypeError("connection closed");
          };
          return reply;
        }
        return json({}, 503);
      });
      const purchase = f.session.purchase(productId);
      await expect(purchase).resolves.toEqual({ status: "success", acknowledgement: ack });
      expect(attempts).toBe(2);
      expect(f.purchases).toEqual([{ productId, token: accountToken }]);
      expect(f.notifications).toEqual([ack]);
      expect(f.finished).toEqual([credit.transactionId]);
      f.session.dispose();
    });
  }

  test("an account change during the credit retry delay cancels the replay and finish", async () => {
    let attempts = 0;
    const first = deferred<void>();
    const f = creditFixture(() => {
      attempts++;
      first.resolve();
      return json({}, 503);
    });
    const purchase = f.session.purchase(productId);
    await first.promise;
    await new Promise((resolve) => setTimeout(resolve, 0));
    f.advance("account-b");
    f.session.dispose();
    await expect(purchase).rejects.toBeInstanceOf(AppleBillingSessionChangedError);
    expect(attempts).toBe(1);
    expect(f.finished).toEqual([]);
    expect(f.notifications).toEqual([]);
  });

  test("purchase and listener share one retry and still check the exact receipt", async () => {
    let attempts = 0;
    const first = deferred<void>();
    const f = creditFixture(() => {
      first.resolve();
      return ++attempts === 1
        ? json({}, 503)
        : json({ ...response("43"), credit_purchase: grant, api_credit_balance: 25000 });
    });
    f.list([]);
    await f.session.start();
    const purchase = f.session.purchase(productId);
    await first.promise;
    f.emit(credit);
    await expect(purchase).rejects.toMatchObject({ code: "transaction_mismatch" });
    expect(f.errors).toHaveLength(1);
    expect(attempts).toBe(2);
    expect(f.finished).toEqual([]);
    expect(f.notifications).toEqual([]);
    expect(f.purchases).toHaveLength(1);
    f.session.dispose();
  });

  test("losing the finish reply after delivery only repeats the same native command", async () => {
    const ack = { ...response(), credit_purchase: grant, api_credit_balance: 25000 };
    let submits = 0;
    const f = creditFixture(() => {
      submits++;
      return json(ack);
    });
    const finishes: string[] = [];
    f.bridge.finishTransaction = async (id) => {
      finishes.push(id);
      if (finishes.length === 1) throw new Error("lost finish reply");
    };
    await expect(f.session.purchase(productId)).resolves.toEqual({
      status: "success",
      acknowledgement: ack
    });
    expect(finishes).toEqual([credit.transactionId, credit.transactionId]);
    expect(f.notifications).toEqual([ack]);
    expect(f.purchases).toHaveLength(1);
    expect(submits).toBe(1);
    f.session.dispose();
  });

  test("a confirmed grant survives a failed StoreKit finish without resubmitting or buying", async () => {
    const ack = { ...response(), credit_purchase: grant, api_credit_balance: 25000 };
    let attempts = 0;
    const f = creditFixture(() => {
      attempts++;
      return json(ack);
    });
    let finishes = 0;
    f.bridge.finishTransaction = async (id) => {
      if (++finishes <= 2) throw new Error("private native failure");
      f.finished.push(id);
    };
    await expect(f.session.purchase(productId)).rejects.toBeInstanceOf(StoreKitCreditPendingError);
    expect(f.notifications).toEqual([ack]);
    expect(finishes).toBe(2);
    f.list([]);
    expect(await f.session.recover()).toEqual([ack]);
    expect(f.finished).toEqual([credit.transactionId]);
    expect(f.notifications).toEqual([ack]);
    expect(f.purchases).toHaveLength(1);
    expect(attempts).toBe(1);
    f.session.dispose();
  });

  test("a longer outage clears on the next scheduled recovery without a new purchase or restart", async () => {
    const f = fixture();
    f.list([]);
    f.result({ status: "success", transaction: credit });
    let now = 0;
    let attempts = 0;
    const ack = { ...response(), credit_purchase: grant, api_credit_balance: 25000 };
    const lifecycle = new AppleBillingLifecycle({
      now: () => now,
      readIdentity: f.options.readIdentity,
      createSession: (_, onAcknowledged, onListenerError, retryPolicy, onListenerRecovered) =>
        f.session({
          onAcknowledged,
          onListenerError,
          retryPolicy,
          onListenerRecovered,
          fetch: async (url) => {
            if (String(url).endsWith("/account-token"))
              return json({ app_account_token: accountToken });
            return ++attempts <= 2 ? json({}, 503) : json(ack);
          }
        }),
      onAcknowledged: (status) => f.notifications.push(status)
    });
    lifecycle.activate();
    lifecycle.setUser(f.options.userId);
    await lifecycle.recoverAutomatically();
    await expect(lifecycle.purchase(productId)).rejects.toBeInstanceOf(StoreKitCreditPendingError);
    expect(lifecycle.getSnapshot().creditRecoveryError).toContain("confirming your credits");
    await expect(lifecycle.purchase(productId)).rejects.toThrow("apple_credit_recovery_incomplete");
    now = 14_999;
    await lifecycle.recoverAutomatically();
    expect(attempts).toBe(2);
    expect(f.finished).toEqual([]);
    now++;
    lifecycle.tick();
    await lifecycle.recoverAutomatically();
    expect(lifecycle.getSnapshot().creditRecoveryError).toBeNull();
    expect(lifecycle.getSnapshot().lastCreditPurchase).toEqual(grant);
    expect(f.purchases).toHaveLength(1);
    expect(attempts).toBe(3);
    expect(f.notifications).toEqual([ack]);
    expect(f.finished).toEqual([credit.transactionId]);
    lifecycle.dispose();
  });

  test("does not immediately replay a rejected or rate-limited credit receipt", async () => {
    for (const status of [400, 403, 409, 429]) {
      let attempts = 0;
      const f = creditFixture(() => {
        attempts++;
        return json({}, status);
      });
      await expect(f.session.purchase(productId)).rejects.toThrow();
      expect(attempts).toBe(1);
      expect(f.finished).toEqual([]);
      expect(f.notifications).toEqual([]);
      f.session.dispose();
    }
  });

  for (const credits of [20000, 15000, 0]) {
    test(`acknowledges exactly ${credits} net credits without changing the selected plan`, async () => {
      const ack = {
        ...response(),
        ios_iap_enabled: true,
        ios_credit_packs: [grant],
        credit_purchase: { ...grant, credits },
        api_credit_balance: 5000 + credits,
        plan_group: "individual",
        plan_rank: 2,
        plan_display_name: "Max",
        plan_key: "max",
        usage_period_start: "2026-12-01T00:00:00Z"
      };
      const f = creditFixture(() => json(ack));
      expect(await f.session.purchase(productId)).toEqual({
        status: "success",
        acknowledgement: ack
      });
      expect(f.purchases).toEqual([{ productId, token: accountToken }]);
      expect(f.notifications).toEqual([ack]);
      expect(f.finished).toEqual([credit.transactionId]);
      f.session.dispose();
    });
  }

  for (const invalid of [
    {},
    { credit_purchase: { ...grant, product_id: "cloud.opensecret.maple.credits.20000" } },
    { credit_purchase: { ...grant, credits: 20001 } },
    { credit_purchase: { ...grant, credits: 50.2 } },
    { credit_purchase: { ...grant, credits: -5 } },
    { credit_purchase: { ...grant, credits: "20000" } },
    { credit_purchase: grant, acknowledged_transaction_id: "77" }
  ]) {
    test(`keeps an invalid grant unfinished through recovery ${JSON.stringify(invalid)}`, async () => {
      let valid = false;
      const ack = { ...response(), credit_purchase: grant };
      const f = creditFixture(() => json(valid ? ack : { ...response(), ...invalid }));
      await expect(f.session.purchase(productId)).rejects.toBeInstanceOf(AppleBillingApiError);
      f.list([]);
      await expect(f.session.recover()).rejects.toBeInstanceOf(StoreKitRecoveryError);
      expect(f.notifications).toEqual([]);
      expect(f.finished).toEqual([]);
      valid = true;
      expect(await f.session.recover()).toEqual([ack]);
      expect(f.finished).toEqual([credit.transactionId]);
      expect(f.purchases).toHaveLength(1);
      f.session.dispose();
    });
  }

  test("a subscription response cannot finish a credit, or vice versa", async () => {
    const f = creditFixture(() => json({ ...response(), credit_purchase: grant }));
    await expect(f.session.purchase(transaction.productId)).rejects.toBeInstanceOf(
      AppleBillingApiError
    );
    await expect(f.session.acknowledge(transaction)).rejects.toBeInstanceOf(AppleBillingApiError);
    expect(f.finished).toEqual([]);
    expect(f.notifications).toEqual([]);
    f.session.dispose();
  });

  test("a delayed credit confirmation cannot update or finish for another account", async () => {
    const f = fixture();
    const started = deferred<void>();
    const reply = deferred<Response>();
    const session = f.session({
      fetch: async () => {
        started.resolve();
        return reply.promise;
      }
    });
    const pending = session.acknowledge(credit);
    await started.promise;
    f.advance("another-account");
    reply.resolve(json({ ...response(), credit_purchase: grant }));
    await expect(pending).rejects.toBeInstanceOf(AppleBillingSessionChangedError);
    expect(f.finished).toEqual([]);
    expect(f.notifications).toEqual([]);
  });
});

describe("authenticated Apple billing session", () => {
  test("listener completion is published only after every revision acknowledges and finish succeeds", async () => {
    const f = fixture();
    const completed = deferred<void>();
    const finishing = deferred<void>();
    const finishStarted = deferred<void>();
    let recovered = false;
    let rejected = true;
    const session = f.session({
      fetch: async () => (rejected ? json({}, 409) : json(response())),
      bridge: {
        ...f.bridge,
        finishTransaction: async (id) => {
          finishStarted.resolve();
          await finishing.promise;
          await f.bridge.finishTransaction(id);
        }
      },
      onListenerRecovered: () => {
        recovered = true;
        completed.resolve();
      }
    });
    await expect(session.start()).rejects.toBeInstanceOf(StoreKitRecoveryError);
    expect(recovered).toBe(false);
    rejected = false;
    f.emit({ ...transaction, jws: "fresh-listener-state" });
    await finishStarted.promise;
    expect(recovered).toBe(false);
    finishing.resolve();
    await completed.promise;
    expect(f.finished).toEqual([transaction.transactionId]);
    session.dispose();
  });

  for (const status of [400, 409]) {
    test(`${status} recovery waits for changed evidence or explicit restore across SDK refresh`, async () => {
      const f = fixture();
      const retryPolicy = new AppleBillingRetryPolicy();
      const submissions: string[] = [];
      let rejected = true;
      const fetch: AppleBillingSessionOptions["fetch"] = async (_input, init) => {
        const jws = JSON.parse(init!.body as string).signed_transaction as string;
        submissions.push(jws);
        return rejected ? json({}, status) : json(response());
      };
      const session = f.session({ retryPolicy, fetch });
      await expect(session.start()).rejects.toBeInstanceOf(StoreKitRecoveryError);
      await expect(session.start()).rejects.toBeInstanceOf(StoreKitRecoveryError);
      f.emit();
      await expect(session.recover()).rejects.toBeInstanceOf(StoreKitRecoveryError);
      expect(submissions).toEqual([transaction.jws]);
      expect(f.finished).toEqual([]);

      session.dispose();
      f.advance();
      const refreshed = f.session({ retryPolicy, fetch });
      await expect(refreshed.start()).rejects.toBeInstanceOf(StoreKitRecoveryError);
      expect(submissions).toEqual([transaction.jws]);

      f.list([{ ...transaction, jws: "new-signed-state" }]);
      await expect(refreshed.recover()).rejects.toBeInstanceOf(StoreKitRecoveryError);
      expect(submissions).toEqual([transaction.jws, transaction.jws, "new-signed-state"]);
      // Repeated enumeration must not unlock an already-observed revision.
      await expect(refreshed.recover()).rejects.toBeInstanceOf(StoreKitRecoveryError);
      expect(submissions).toHaveLength(3);
      rejected = false; // e.g. support resolves the ownership/configuration issue.
      await expect(refreshed.restore()).resolves.toEqual([response()]);
      expect(f.syncs).toBe(1);
      expect(f.finished).toEqual([transaction.transactionId]);
      expect(submissions).toHaveLength(5);
      refreshed.dispose();
    });
  }

  test("a conflicted transaction does not resubmit while an independent 503 recovers", async () => {
    const f = fixture();
    const other = { ...transaction, transactionId: "456", jws: "other-signed-state" };
    f.list([transaction, other]);
    const submitted: string[] = [];
    let unavailable = true;
    const session = f.session({
      fetch: async (_input, init) => {
        const jws = JSON.parse(init!.body as string).signed_transaction as string;
        submitted.push(jws);
        if (jws === transaction.jws) return json({}, 409);
        return unavailable ? json({}, 503) : json(response(other.transactionId));
      }
    });
    await expect(session.start()).rejects.toBeInstanceOf(StoreKitRecoveryError);
    unavailable = false;
    await expect(session.recover()).rejects.toBeInstanceOf(StoreKitRecoveryError);
    expect(submitted).toEqual([transaction.jws, other.jws, other.jws]);
    expect(f.finished).toEqual([other.transactionId]);
    session.dispose();
  });

  test("new signed state retries retained conflicts without allowing an unacknowledged finish", async () => {
    const f = fixture();
    const submitted: string[] = [];
    let oldStatus = 409;
    const session = f.session({
      fetch: async (_input, init) => {
        const jws = JSON.parse(init!.body as string).signed_transaction as string;
        submitted.push(jws);
        return jws === transaction.jws && oldStatus !== 200
          ? json({}, oldStatus)
          : json(response());
      }
    });
    await expect(session.start()).rejects.toBeInstanceOf(StoreKitRecoveryError);
    f.list([{ ...transaction, jws: "updated-state" }]);
    await expect(session.recover()).rejects.toBeInstanceOf(StoreKitRecoveryError);
    expect(submitted).toEqual([transaction.jws, transaction.jws, "updated-state"]);
    expect(f.finished).toEqual([]);
    oldStatus = 200;
    await session.restore();
    expect(submitted).toEqual([transaction.jws, transaction.jws, "updated-state", transaction.jws]);
    expect(f.finished).toEqual([transaction.transactionId]);
    session.dispose();
  });

  test("429 remains retryable and a late old-owner conflict cannot poison the current policy", async () => {
    const f = fixture();
    const retryPolicy = new AppleBillingRetryPolicy();
    let attempts = 0;
    const stale = deferred<Response>();
    const started = deferred<void>();
    const session = f.session({
      retryPolicy,
      fetch: async () => {
        if (++attempts === 1) return json({}, 429);
        started.resolve();
        return stale.promise;
      }
    });
    await expect(session.start()).rejects.toBeInstanceOf(StoreKitRecoveryError);
    const pending = session.recover().catch((error: unknown) => error);
    await started.promise;
    expect(attempts).toBe(2);
    session.dispose();
    f.advance();
    stale.resolve(json({}, 409));
    expect(await pending).toBeInstanceOf(Error);
    const refreshed = f.session({ retryPolicy });
    await refreshed.start();
    expect(f.finished).toEqual([transaction.transactionId]);
    refreshed.dispose();
  });

  test("purchase passes the server account token and finishes after a provider-independent acknowledgement", async () => {
    const f = fixture();
    const session = f.session();
    const result = await session.purchase(transaction.productId);
    expect(result).toEqual({ status: "success", acknowledgement: response() });
    expect(f.purchases).toEqual([{ productId: transaction.productId, token: accountToken }]);
    expect(f.finished).toEqual([transaction.transactionId]);
    expect(f.notifications).toEqual([response()]);
    expect(f.mints).toBe(1);
    expect(await session.getAccountToken()).toBe(accountToken);
    expect(f.calls).toHaveLength(2);
    expect(f.calls[1].init.headers).toMatchObject({ Authorization: "Bearer test-jwt-1" });
    expect(JSON.parse(f.calls[1].init.body as string)).toEqual({
      signed_transaction: transaction.jws
    });
    session.dispose();
  });

  for (const status of ["pending", "cancelled"] as const) {
    test(`${status} does not submit or finish a transaction`, async () => {
      const f = fixture();
      f.result({ status });
      const session = f.session();
      expect(await session.purchase(transaction.productId)).toEqual({ status });
      expect(f.calls).toHaveLength(1);
      expect(f.finished).toEqual([]);
      expect(f.notifications).toEqual([]);
      session.dispose();
    });
  }

  test("coalesces concurrent token minting and refreshes a rejected JWT only once", async () => {
    const f = fixture();
    const other = { ...transaction, transactionId: "0", jws: "second-test-transaction" };
    const mint = deferred<{ token: string }>();
    const mintStarted = deferred<void>();
    let mints = 0;
    const used: string[] = [];
    const session = f.session({
      auth: {
        generateThirdPartyToken: async () => {
          mints++;
          if (mints === 1) {
            mintStarted.resolve();
            return mint.promise;
          }
          return { token: "fresh-jwt" };
        }
      },
      fetch: async (_input, init) => {
        const token = new Headers(init?.headers).get("Authorization")!;
        used.push(token);
        if (token === "Bearer stale-jwt") return json({ error: "ignored" }, 401);
        const body = JSON.parse(init?.body as string);
        return json(
          response(
            body.signed_transaction === other.jws ? other.transactionId : transaction.transactionId
          )
        );
      }
    });
    const first = session.acknowledge(transaction);
    const second = session.acknowledge(other);
    await mintStarted.promise;
    expect(mints).toBe(1);
    mint.resolve({ token: "stale-jwt" });
    await Promise.all([first, second]);
    expect(mints).toBe(2);
    expect(used.filter((value) => value === "Bearer fresh-jwt")).toHaveLength(2);
    expect([...f.finished].sort()).toEqual(["0", transaction.transactionId]);
    session.dispose();
  });

  test("a second 401 is returned without another refresh or finish", async () => {
    const f = fixture();
    let requests = 0;
    const session = f.session({
      fetch: async () => {
        requests++;
        return json({}, 401);
      }
    });
    await expect(session.acknowledge(transaction)).rejects.toBeInstanceOf(AppleBillingApiError);
    expect(requests).toBe(2);
    expect(f.mints).toBe(2);
    expect(f.finished).toEqual([]);
    session.dispose();
  });

  test("unobserved A-to-B-to-A during token minting cannot issue a billing request", async () => {
    const f = fixture();
    const mint = deferred<{ token: string }>();
    const started = deferred<void>();
    const session = f.session({
      auth: {
        generateThirdPartyToken: () => {
          started.resolve();
          return mint.promise;
        }
      }
    });
    const pending = session.getAccountToken();
    await started.promise;
    f.advance("account-b");
    f.advance("account-a");
    mint.resolve({ token: "old-account-jwt" });
    await expect(pending).rejects.toBeInstanceOf(AppleBillingSessionChangedError);
    expect(f.calls).toEqual([]);
    expect(() => session.assertCurrent()).toThrow("apple_billing_session_changed");
  });

  test("same-user credential refresh revokes an old response and a fresh owner can recover", async () => {
    const f = fixture();
    const held = deferred<Response>();
    const started = deferred<AbortSignal>();
    const old = f.session({
      fetch: (_input, init) => {
        started.resolve(init!.signal!);
        return held.promise;
      }
    });
    const pending = old.acknowledge(transaction);
    const signal = await started.promise;
    f.advance();
    held.resolve(json(response()));
    await expect(pending).rejects.toBeInstanceOf(AppleBillingSessionChangedError);
    // The HTTP response completed before the session noticed the SDK refresh.
    // Its deadline/parent listener is already released; the old session itself
    // remains revoked even though that completed transport is detached.
    expect(signal.aborted).toBe(false);
    expect(() => old.assertCurrent()).toThrow(AppleBillingSessionChangedError);
    expect(f.finished).toEqual([]);
    expect(f.notifications).toEqual([]);
    const current = f.session();
    expect(await current.recover()).toEqual([response()]);
    expect(f.finished).toEqual([transaction.transactionId]);
    current.dispose();
  });

  test("synchronous revocation from an acknowledgement observer fences the native finish", async () => {
    const f = fixture();
    const session = f.session({ onAcknowledged: () => f.advance("account-b") });
    await expect(session.acknowledge(transaction)).rejects.toBeInstanceOf(
      AppleBillingSessionChangedError
    );
    expect(f.finished).toEqual([]);
  });

  test("disposal aborts a pending HTTP request even if fetch ignores abort", async () => {
    const f = fixture();
    const held = deferred<Response>();
    const started = deferred<AbortSignal>();
    const session = f.session({
      fetch: (_input, init) => {
        started.resolve(init!.signal!);
        return held.promise;
      }
    });
    const pending = session.acknowledge(transaction);
    const signal = await started.promise;
    session.dispose();
    expect(signal.aborted).toBe(true);
    held.resolve(json(response()));
    await expect(pending).rejects.toBeInstanceOf(AppleBillingSessionChangedError);
    expect(f.finished).toEqual([]);
    expect(f.notifications).toEqual([]);
  });

  test("late listener registration is unregistered after disposal without enumeration", async () => {
    const f = fixture();
    const registered = deferred<() => void>();
    const started = deferred<void>();
    let removed = 0;
    const session = f.session({
      bridge: {
        ...f.bridge,
        onTransaction: () => {
          started.resolve();
          return registered.promise;
        }
      }
    });
    const pending = session.start();
    await started.promise;
    session.dispose();
    registered.resolve(() => {
      removed++;
    });
    await expect(pending).rejects.toBeInstanceOf(AppleBillingSessionChangedError);
    expect(removed).toBe(1);
    expect(f.calls).toEqual([]);
  });

  test("listener revisions observed during submission cannot finish before every acknowledgement", async () => {
    const f = fixture();
    f.list([]);
    const first = deferred<Response>();
    const firstStarted = deferred<void>();
    const second = deferred<Response>();
    const secondStarted = deferred<void>();
    const finished = deferred<void>();
    const revised = { ...transaction, jws: "newer-test-transaction" };
    const session = f.session({
      bridge: {
        ...f.bridge,
        finishTransaction: async (id) => {
          await f.bridge.finishTransaction(id);
          finished.resolve();
        }
      },
      fetch: (_input, init) => {
        if (JSON.parse(init?.body as string).signed_transaction === transaction.jws) {
          firstStarted.resolve();
          return first.promise;
        }
        secondStarted.resolve();
        return second.promise;
      }
    });
    await session.start();
    f.emit();
    await firstStarted.promise;
    f.emit(revised);
    first.resolve(json(response()));
    await secondStarted.promise;
    expect(f.finished).toEqual([]);
    second.resolve(json(response()));
    await finished.promise;
    expect(f.finished).toEqual([transaction.transactionId]);
    session.dispose();
    f.emit();
    expect(f.removals).toBe(1);
  });

  test("partial recovery retains typed ownership failures and completed status; restore alone calls sync", async () => {
    const f = fixture();
    const other = { ...transaction, transactionId: "7", jws: "other-owner-test-transaction" };
    f.list([transaction, other]);
    const session = f.session({
      fetch: async (_input, init) =>
        JSON.parse(init?.body as string).signed_transaction === other.jws
          ? json({}, 409)
          : json(response())
    });
    const error: unknown = await session.recover().catch((failure: unknown) => failure);
    expect(error).toBeInstanceOf(StoreKitRecoveryError);
    if (!(error instanceof StoreKitRecoveryError)) throw new Error("expected partial failure");
    expect(error.acknowledgements).toEqual([response()]);
    expect(error.failures).toHaveLength(1);
    expect(error.failures[0].transactionId).toBe(other.transactionId);
    expect(error.failures[0].error).toMatchObject({ code: "conflict", status: 409 });
    expect(f.finished).toEqual([transaction.transactionId]);
    expect(f.syncs).toBe(0);
    await expect(session.restore()).rejects.toBeInstanceOf(StoreKitRecoveryError);
    expect(f.syncs).toBe(1);
    session.dispose();
  });

  test("the shipped JS StoreKit bridge carries the account token and exact ID over Tauri IPC", async () => {
    // Other suites intentionally replace @tauri-apps/api/core process-wide.
    // A fresh pinned Bun process exercises the shipped bridge and core module.
    if (process.env.APPLE_BILLING_ISOLATED_IPC_TEST !== "1") {
      const isolated = spawnSync(
        process.execPath,
        [
          "--no-env-file",
          "test",
          import.meta.path,
          "--test-name-pattern",
          "the shipped JS StoreKit bridge"
        ],
        {
          env: { ...process.env, APPLE_BILLING_ISOLATED_IPC_TEST: "1" },
          encoding: "utf8",
          timeout: 30_000
        }
      );
      expect(isolated.error).toBeUndefined();
      expect(isolated.status).toBe(0);
      return;
    }
    const prior = Object.getOwnPropertyDescriptor(globalThis, "window");
    const commands: { command: string; args: unknown }[] = [];
    Object.defineProperty(globalThis, "window", {
      configurable: true,
      value: {
        __TAURI_INTERNALS__: {
          invoke: async (command: string, args: unknown) => {
            commands.push({ command, args });
            if (command === "plugin:iap|purchase") return { status: "success", transaction };
            if (command === "plugin:iap|finish_transaction") return undefined;
            if (command === "plugin:iap|get_signed_transactions")
              return { transactions: [], unfinishedTransactionIds: [] };
            throw new Error("unexpected IPC command");
          }
        }
      }
    });
    const f = fixture();
    const session = f.session({ bridge: storeKit });
    try {
      expect((await session.purchase(transaction.productId)).status).toBe("success");
      const recoverCredit = {
        productId: "cloud.opensecret.maple.dev.credits.20000",
        appAccountToken: accountToken
      };
      await storeKit.getSignedTransactions(recoverCredit);
      await storeKit.getSignedTransactions();
      expect(commands).toEqual([
        {
          command: "plugin:iap|purchase",
          args: { productId: transaction.productId, appAccountToken: accountToken }
        },
        {
          command: "plugin:iap|finish_transaction",
          args: { transactionId: transaction.transactionId }
        },
        { command: "plugin:iap|get_signed_transactions", args: { recoverCredit } },
        { command: "plugin:iap|get_signed_transactions", args: {} }
      ]);
    } finally {
      session.dispose();
      if (prior) Object.defineProperty(globalThis, "window", prior);
      else Reflect.deleteProperty(globalThis, "window");
    }
  });
});
