import type { AppleCreditPack, BillingStatus, BillingSubscription } from "./billingApi";
import { isAppleCreditProduct } from "./appleCreditPacks";

export interface AppleBillingRequestOptions {
  billingUrl: string;
  token: string;
  signal: AbortSignal;
  fetch?: (input: RequestInfo | URL, init?: RequestInit) => Promise<Response>;
  /** Explicitly enabled only by callers using a local development server. */
  allowInsecureLoopback?: boolean;
  /** May shorten, but never extend, the 30-second HTTP deadline (including body parsing). */
  timeoutMs?: number;
}

export interface AppleAccountTokenResponse {
  app_account_token: string;
}

export type AppleSubscriptionHint = BillingSubscription;

type AppleSubmission = BillingStatus & {
  acknowledged_transaction_id: string;
  credit_purchase?: AppleCreditPack;
};

/** A receipt lookup proves delivery only. It has no authority over the plan. */
export interface AppleCreditDelivery {
  acknowledged_transaction_id: string;
  environment: string;
  credit_purchase: AppleCreditPack;
  api_credit_balance: number;
}

export type AppleTransactionResponse = AppleSubmission | AppleCreditDelivery;

export type AppleBillingErrorCode =
  | "invalid_configuration"
  | "invalid_request"
  | "aborted"
  | "network_error"
  | "invalid_response"
  | "transaction_mismatch"
  | "unauthorized"
  | "forbidden"
  | "invalid_transaction"
  | "conflict"
  | "unavailable"
  | "http_error";

/** Deliberately excludes response bodies, request data, and original errors. */
export class AppleBillingApiError extends Error {
  constructor(
    readonly code: AppleBillingErrorCode,
    readonly status: number | null = null
  ) {
    super(`apple_billing_${code}`);
    this.name = "AppleBillingApiError";
  }
}

/** HTTP succeeded but no usable body or plan snapshot arrived. This error
 * cannot acknowledge a purchase. The independent delivery check still can. */
export class AppleIncompleteResponseError extends AppleBillingApiError {
  constructor() {
    super("invalid_response");
  }
}

const decimalId = /^(?:0|[1-9][0-9]*)$/;
const maxTransactionId = "18446744073709551615";

function validTransactionId(id: string): boolean {
  return (
    typeof id === "string" &&
    decimalId.test(id) &&
    (id.length < maxTransactionId.length ||
      (id.length === maxTransactionId.length && id <= maxTransactionId))
  );
}

const uuid = /^[0-9a-f]{8}-(?:[0-9a-f]{4}-){3}[0-9a-f]{12}$/i;

function requestUrl(options: AppleBillingRequestOptions, path: string): string {
  let url: URL;
  try {
    url = new URL(options.billingUrl);
  } catch {
    throw new AppleBillingApiError("invalid_configuration");
  }
  const loopback = ["localhost", "127.0.0.1", "[::1]"].includes(url.hostname);
  if (
    // Reject non-origin syntax before URL normalization can erase it.
    !/^https?:\/\/[^/?#\\\s@]+\/?$/.test(options.billingUrl) ||
    url.username ||
    url.password ||
    (url.protocol !== "https:" &&
      !(url.protocol === "http:" && loopback && options.allowInsecureLoopback))
  ) {
    throw new AppleBillingApiError("invalid_configuration");
  }
  return new URL(path, url).href;
}

function assertNotAborted(signal: AbortSignal): void {
  if (signal.aborted) throw new AppleBillingApiError("aborted");
}

function httpError(status: number): AppleBillingApiError {
  const code: AppleBillingErrorCode =
    status === 401
      ? "unauthorized"
      : status === 403
        ? "forbidden"
        : status === 400
          ? "invalid_transaction"
          : status === 409
            ? "conflict"
            : status === 429 || status >= 500
              ? "unavailable"
              : "http_error";
  return new AppleBillingApiError(code, status);
}

async function request(
  options: AppleBillingRequestOptions,
  path: string,
  post?: Record<string, string>
): Promise<unknown> {
  const url = requestUrl(options, path);
  if (typeof options.token !== "string" || !options.token || /\s/.test(options.token)) {
    throw new AppleBillingApiError("invalid_request");
  }
  assertNotAborted(options.signal);
  const timeoutMs = options.timeoutMs ?? 30_000;
  if (!Number.isSafeInteger(timeoutMs) || timeoutMs < 1 || timeoutMs > 30_000) {
    throw new AppleBillingApiError("invalid_configuration");
  }
  const controller = new AbortController();
  let expired = false;
  let interrupt!: (error: AppleBillingApiError) => void;
  const interrupted = new Promise<never>((_resolve, reject) => {
    interrupt = reject;
  });
  const onAbort = () => {
    controller.abort();
    interrupt(new AppleBillingApiError("aborted"));
  };
  options.signal.addEventListener("abort", onAbort, { once: true });
  const timer = setTimeout(() => {
    expired = true;
    controller.abort();
    interrupt(new AppleBillingApiError("unavailable"));
  }, timeoutMs);

  try {
    // The race also bounds transports/body readers that ignore AbortSignal.
    // Promise.race observes a losing operation's later rejection, while the
    // composed signal stops it before reading a late response body.
    const body = await Promise.race([
      fetchResponse(options, url, controller.signal, post),
      interrupted
    ]);
    assertNotAborted(options.signal);
    assertNotAborted(controller.signal);
    return body;
  } catch (error) {
    // Explicit account disposal takes precedence over a simultaneous deadline.
    assertNotAborted(options.signal);
    if (expired) throw new AppleBillingApiError("unavailable");
    throw error;
  } finally {
    clearTimeout(timer);
    options.signal.removeEventListener("abort", onAbort);
  }
}

async function fetchResponse(
  options: AppleBillingRequestOptions,
  url: string,
  signal: AbortSignal,
  post?: Record<string, string>
): Promise<unknown> {
  let response: Response;
  try {
    response = await (options.fetch ?? globalThis.fetch)(url, {
      method: post === undefined ? "GET" : "POST",
      headers: {
        Authorization: `Bearer ${options.token}`,
        Accept: "application/json",
        ...(post === undefined ? {} : { "Content-Type": "application/json" })
      },
      ...(post === undefined ? {} : { body: JSON.stringify(post) }),
      signal,
      credentials: "omit",
      redirect: "error",
      cache: "no-store",
      referrerPolicy: "no-referrer"
    });
  } catch {
    assertNotAborted(signal);
    throw new AppleBillingApiError("network_error");
  }
  assertNotAborted(signal);
  if (
    response.redirected ||
    response.type === "opaqueredirect" ||
    (response.url && response.url !== url)
  ) {
    throw new AppleBillingApiError("invalid_response");
  }
  if (!response.ok) throw httpError(response.status);
  try {
    const body: unknown = await response.json();
    assertNotAborted(signal);
    return body;
  } catch (error) {
    assertNotAborted(signal);
    // Fetch can resolve with headers and still lose the body mid-response.
    // Malformed JSON and invalid grants must continue to fail validation.
    if (error instanceof TypeError) throw new AppleBillingApiError("network_error");
    throw new AppleIncompleteResponseError();
  }
}

function invalidResponse(): never {
  throw new AppleBillingApiError("invalid_response");
}

function record(value: unknown): Record<string, unknown> {
  return value !== null && typeof value === "object" && !Array.isArray(value)
    ? (value as Record<string, unknown>)
    : invalidResponse();
}

function string(value: unknown): string {
  return typeof value === "string" ? value : invalidResponse();
}

function boolean(value: unknown): boolean {
  return typeof value === "boolean" ? value : invalidResponse();
}

function number(value: unknown): number {
  return typeof value === "number" && Number.isFinite(value) ? value : invalidResponse();
}

function nullable<T>(value: unknown, parse: (value: unknown) => T): T | null {
  return value === null ? null : parse(value);
}

function subscription(value: unknown): AppleSubscriptionHint {
  const hint = record(value);
  return {
    provider: string(hint.provider),
    plan: string(hint.plan),
    state: string(hint.state),
    renews_at: nullable(hint.renews_at, number),
    manage: string(hint.manage),
    ...(hint.environment === undefined ? {} : { environment: string(hint.environment) }),
    ...(hint.product_id === undefined ? {} : { product_id: string(hint.product_id) }),
    ...(hint.selected === undefined ? {} : { selected: boolean(hint.selected) }),
    ...(hint.auto_renew_enabled === undefined
      ? {}
      : { auto_renew_enabled: nullable(hint.auto_renew_enabled, boolean) })
  };
}

function creditPack(value: unknown): AppleCreditPack {
  const pack = record(value);
  const credits = number(pack.credits);
  if (!Number.isSafeInteger(credits) || credits < 0) invalidResponse();
  return { product_id: string(pack.product_id), credits };
}

function matchingCredit(value: unknown, expectedProductId: string): AppleCreditPack {
  const purchase = creditPack(value);
  // Refunds may reduce a grant, but it can never exceed the signed pack size.
  const size = Number(expectedProductId.split(".").at(-1));
  if (
    purchase.product_id !== expectedProductId ||
    !Number.isSafeInteger(size) ||
    size <= 0 ||
    purchase.credits > size
  )
    invalidResponse();
  return purchase;
}

function transactionResponse(
  body: unknown,
  expectedId: string,
  expectedProductId?: string
): AppleSubmission {
  const value = record(body);
  const acknowledgedId = string(value.acknowledged_transaction_id);
  if (!validTransactionId(acknowledgedId)) invalidResponse();
  if (acknowledgedId !== expectedId) throw new AppleBillingApiError("transaction_mismatch");
  const purchase = expectedProductId?.includes(".credits.")
    ? matchingCredit(value.credit_purchase, expectedProductId)
    : undefined;
  if (!purchase && value.credit_purchase !== undefined) invalidResponse();
  try {
    const status = billingSnapshot(value);
    return {
      ...status,
      acknowledged_transaction_id: acknowledgedId,
      ...(purchase && { credit_purchase: purchase })
    };
  } catch (error) {
    if (purchase && error instanceof AppleBillingApiError) throw new AppleIncompleteResponseError();
    throw error;
  }
}

function billingSnapshot(value: Record<string, unknown>): BillingStatus {
  const provider = value.payment_provider;
  if (
    provider !== null &&
    provider !== "apple" &&
    provider !== "stripe" &&
    provider !== "zaprite" &&
    provider !== "subscription_pass"
  ) {
    invalidResponse();
  }
  const result: BillingStatus = {
    payment_provider: provider,
    is_subscribed: boolean(value.is_subscribed),
    stripe_customer_id: nullable(value.stripe_customer_id ?? null, string),
    product_id: string(value.product_id),
    product_name: nullable(value.product_name, string),
    subscription_status: nullable(value.subscription_status, string),
    current_period_end: nullable(value.current_period_end, (period) =>
      typeof period === "number" ? number(period) : string(period)
    ),
    can_chat: boolean(value.can_chat),
    chats_remaining: nullable(value.chats_remaining, number),
    total_tokens: nullable(value.total_tokens, number),
    used_tokens: nullable(value.used_tokens, number),
    usage_reset_date: nullable(value.usage_reset_date, string)
  };
  for (const key of ["plan_key", "plan_group", "plan_display_name"] as const) {
    if (value[key] !== undefined) result[key] = string(value[key]);
  }
  if (value.plan_rank !== undefined) result.plan_rank = nullable(value.plan_rank, number);
  if (value.usage_period_start !== undefined) {
    result.usage_period_start = nullable(value.usage_period_start, string);
  }
  if (value.ios_credit_packs !== undefined) {
    if (!Array.isArray(value.ios_credit_packs)) invalidResponse();
    result.ios_credit_packs = value.ios_credit_packs.map(creditPack);
  }
  if (value.api_credit_balance !== undefined) {
    result.api_credit_balance = number(value.api_credit_balance);
  }
  if (value.pending_plan_change !== undefined) {
    result.pending_plan_change = nullable(value.pending_plan_change, (change) => {
      const fields = record(change);
      return {
        id: string(fields.id),
        type: string(fields.type),
        target_plan_name: string(fields.target_plan_name),
        status: string(fields.status),
        expires_at: string(fields.expires_at)
      };
    });
  }
  for (const flag of [
    "ios_iap_enabled",
    "ios_us_external_link_enabled",
    "ios_sandbox_credits_enabled"
  ] as const) {
    if (value[flag] !== undefined) result[flag] = boolean(value[flag]);
  }
  if (value.subscriptions !== undefined) {
    if (!Array.isArray(value.subscriptions)) invalidResponse();
    result.subscriptions = value.subscriptions.map(subscription);
  }
  if (value.conflict !== undefined) {
    result.conflict = nullable(value.conflict, (conflict) => {
      const fields = record(conflict);
      return { other_provider: string(fields.other_provider), action: string(fields.action) };
    });
  }
  return result;
}

export async function fetchAppleAccountToken(
  options: AppleBillingRequestOptions
): Promise<AppleAccountTokenResponse> {
  const body = record(await request(options, "/v1/maple/subscription/apple/account-token"));
  const token = string(body.app_account_token);
  if (!uuid.test(token)) invalidResponse();
  return { app_account_token: token };
}

/** Read an earlier Apple-verified grant. Never infer delivery from balance changes. */
export async function fetchAppleCreditDelivery(
  options: AppleBillingRequestOptions,
  transactionId: string,
  productId: string,
  environment: string
): Promise<AppleCreditDelivery | null> {
  if (
    !validTransactionId(transactionId) ||
    !isAppleCreditProduct(productId) ||
    (productId.startsWith("cloud.opensecret.maple.dev.") && environment !== "Sandbox") ||
    (environment !== "Sandbox" && environment !== "Production")
  ) {
    throw new AppleBillingApiError("invalid_request");
  }
  const body = record(
    await request(options, "/v1/maple/subscription/apple/credit-delivery", {
      transaction_id: transactionId,
      product_id: productId,
      environment
    })
  );
  if (body.delivery === null) return null;
  const delivery = record(body.delivery);
  if (
    delivery.acknowledged_transaction_id !== transactionId ||
    delivery.environment !== environment
  ) {
    throw new AppleBillingApiError("transaction_mismatch");
  }
  const balance = number(delivery.api_credit_balance);
  if (!Number.isSafeInteger(balance)) invalidResponse();
  return {
    acknowledged_transaction_id: transactionId,
    environment,
    credit_purchase: matchingCredit(delivery.credit_purchase, productId),
    api_credit_balance: balance
  };
}

export async function submitAppleTransaction(
  options: AppleBillingRequestOptions & {
    signedTransaction: string;
    expectedTransactionId: string;
    expectedProductId?: string;
  }
): Promise<AppleSubmission> {
  if (
    typeof options.signedTransaction !== "string" ||
    !options.signedTransaction.trim() ||
    !validTransactionId(options.expectedTransactionId)
  ) {
    throw new AppleBillingApiError("invalid_request");
  }
  return transactionResponse(
    await request(options, "/v1/maple/subscription/apple/transactions", {
      signed_transaction: options.signedTransaction
    }),
    options.expectedTransactionId,
    options.expectedProductId
  );
}
