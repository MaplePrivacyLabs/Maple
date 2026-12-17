const DEV_REFERRALS_API_ORIGIN = "https://referrals-dev.maple.ai";
const PROD_REFERRALS_API_ORIGIN = "https://referrals.maple.ai";
const DEV_BILLING_API_ORIGIN = "https://billing-dev.opensecret.cloud";
export const DEFAULT_REFERRALS_REQUEST_TIMEOUT_MS = 5 * 1000;

export type ReferralStatus =
  | "pending"
  | "month1_paid"
  | "month2_paid_waiting"
  | "payout_in_progress"
  | "rewarded"
  | "voided";

export interface IncomingReferralView {
  referral_id: string;
  status: ReferralStatus;
  discount_eligible: boolean;
  claimed_on: string;
}

export interface GetReferralResponse {
  code: string | null;
  disabled: boolean;
  joined: number;
  pending_rewards: number;
  rewards_earned: number;
  discount_percent: number | null;
  incoming_referral: IncomingReferralView | null;
}

export interface MintReferralCodeResponse {
  code: string;
  disabled: boolean;
  created_on: string;
}

export type ReferralClaimStatus =
  | "applied"
  | "already_used"
  | "account_not_eligible"
  | "own_code"
  | "not_found";

export interface ReferralClaimResponse {
  status: ReferralClaimStatus;
  referral_id?: string;
}

export interface CheckoutVoucherResponse {
  discount_token: string;
  expires_at: number;
  referral_id: string;
}

/** Formats `discount_percent` for display, e.g. `20%`. `null` when there is no discount. */
export function formatDiscountPercent(percent: number | null | undefined): string | null {
  if (typeof percent !== "number" || !Number.isFinite(percent) || percent <= 0) {
    return null;
  }
  const rounded = Math.round(percent * 100) / 100;
  return `${Number.isInteger(rounded) ? rounded.toFixed(0) : String(rounded)}%`;
}

export type ReferralsFetch = (input: RequestInfo | URL, init?: RequestInit) => Promise<Response>;

export class ReferralsApiError extends Error {
  readonly status: number;

  constructor(message: string, status: number) {
    super(message);
    this.name = "ReferralsApiError";
    this.status = status;
  }
}

export interface ReferralsOriginEnv {
  VITE_REFERRALS_API_URL?: string;
  VITE_MAPLE_APP_VARIANT?: string;
  VITE_MAPLE_BILLING_API_URL?: string;
  PROD?: boolean;
}

export function resolveReferralsApiOrigin(env: ReferralsOriginEnv = import.meta.env): string {
  const configured = env.VITE_REFERRALS_API_URL?.trim();
  if (configured) {
    return configured.replace(/\/+$/, "");
  }
  const billingOrigin = env.VITE_MAPLE_BILLING_API_URL?.trim().replace(/\/+$/, "");
  const isDev =
    env.VITE_MAPLE_APP_VARIANT === "dev" ||
    billingOrigin === DEV_BILLING_API_ORIGIN ||
    env.PROD === false;
  return isDev ? DEV_REFERRALS_API_ORIGIN : PROD_REFERRALS_API_ORIGIN;
}

const defaultFetch: ReferralsFetch = (input, init) => globalThis.fetch(input, init);

/** One authenticated JSON call. A 204 resolves to `null`, so include it in `T` where expected. */
async function requestJson<T>(
  method: "GET" | "POST",
  path: string,
  token: string,
  baseUrl: string,
  fetchFn: ReferralsFetch,
  body?: unknown,
  timeoutMs: number = DEFAULT_REFERRALS_REQUEST_TIMEOUT_MS
): Promise<T> {
  const controller = new AbortController();
  const timeout = globalThis.setTimeout(() => controller.abort(), timeoutMs);
  try {
    const response = await fetchFn(`${baseUrl.replace(/\/+$/, "")}${path}`, {
      method,
      headers: {
        Authorization: `Bearer ${token}`,
        Accept: "application/json",
        ...(body !== undefined && { "Content-Type": "application/json" })
      },
      ...(body !== undefined && { body: JSON.stringify(body) }),
      signal: controller.signal
    });
    if (response.status === 401) {
      throw new Error("Unauthorized");
    }
    if (!response.ok) {
      throw new ReferralsApiError(`${method} ${path} failed (${response.status})`, response.status);
    }
    return (response.status === 204 ? null : await response.json()) as T;
  } finally {
    globalThis.clearTimeout(timeout);
  }
}

export function fetchReferral(
  token: string,
  baseUrl: string = resolveReferralsApiOrigin(),
  fetchFn: ReferralsFetch = defaultFetch,
  timeoutMs: number = DEFAULT_REFERRALS_REQUEST_TIMEOUT_MS
): Promise<GetReferralResponse> {
  return requestJson("GET", "/v1/referral", token, baseUrl, fetchFn, undefined, timeoutMs);
}

export function postReferralCode(
  token: string,
  baseUrl: string = resolveReferralsApiOrigin(),
  fetchFn: ReferralsFetch = defaultFetch,
  timeoutMs: number = DEFAULT_REFERRALS_REQUEST_TIMEOUT_MS
): Promise<MintReferralCodeResponse> {
  return requestJson("POST", "/v1/referral/code", token, baseUrl, fetchFn, undefined, timeoutMs);
}

export function postReferralClaim(
  token: string,
  code: string,
  baseUrl: string = resolveReferralsApiOrigin(),
  fetchFn: ReferralsFetch = defaultFetch,
  timeoutMs: number = DEFAULT_REFERRALS_REQUEST_TIMEOUT_MS
): Promise<ReferralClaimResponse> {
  return requestJson("POST", "/v1/referral/claim", token, baseUrl, fetchFn, { code }, timeoutMs);
}

/** Resolves to `null` when the account has no discount to redeem (204). */
export function postCheckoutVoucher(
  token: string,
  baseUrl: string = resolveReferralsApiOrigin(),
  fetchFn: ReferralsFetch = defaultFetch,
  timeoutMs: number = DEFAULT_REFERRALS_REQUEST_TIMEOUT_MS
): Promise<CheckoutVoucherResponse | null> {
  return requestJson(
    "POST",
    "/v1/referral/checkout-voucher",
    token,
    baseUrl,
    fetchFn,
    undefined,
    timeoutMs
  );
}
