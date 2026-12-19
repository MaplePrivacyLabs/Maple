import type { OpenSecretContextType } from "@mapleai/sdk";
import {
  DEFAULT_REFERRALS_REQUEST_TIMEOUT_MS,
  fetchReferral,
  postCheckoutVoucher,
  postReferralClaim,
  postReferralCode,
  resolveReferralsApiOrigin,
  type CheckoutVoucherResponse,
  type GetReferralResponse,
  type MintReferralCodeResponse,
  type ReferralClaimResponse,
  type ReferralsFetch
} from "./referralsApi";
import { ThirdPartyTokenClient, type ThirdPartyIdentity } from "./thirdPartyTokenClient";

/** React Query key prefix for `GET /v1/referral`. Append the user id. */
export const REFERRAL_QUERY_KEY = ["referral"] as const;

export class ReferralsSessionChangedError extends Error {
  constructor() {
    super("referrals_session_changed");
    this.name = "ReferralsSessionChangedError";
  }
}

export interface ReferralsServiceOptions {
  baseUrl?: string;
  fetchFn?: ReferralsFetch;
  requestTimeoutMs?: number;
  readIdentity?: () => ThirdPartyIdentity;
}

export class ReferralsService {
  private readonly tokens: ThirdPartyTokenClient;
  private readonly baseUrl: string;
  private readonly fetchFn: ReferralsFetch;
  private readonly requestTimeoutMs: number;

  constructor(os: OpenSecretContextType, options: ReferralsServiceOptions = {}) {
    this.baseUrl = (options.baseUrl ?? resolveReferralsApiOrigin()).replace(/\/+$/, "");
    this.fetchFn = options.fetchFn ?? ((input, init) => globalThis.fetch(input, init));
    this.requestTimeoutMs = options.requestTimeoutMs ?? DEFAULT_REFERRALS_REQUEST_TIMEOUT_MS;
    this.tokens = new ThirdPartyTokenClient(os, {
      audience: () => this.baseUrl,
      sessionChanged: () => new ReferralsSessionChangedError(),
      unavailableMessage: "Referrals authentication unavailable",
      readIdentity: options.readIdentity
    });
  }

  updateOpenSecret(os: OpenSecretContextType): void {
    this.tokens.updateOpenSecret(os);
  }

  clearToken(): void {
    this.tokens.clearToken();
  }

  private executeWithToken<T>(apiCall: (token: string) => Promise<T>): Promise<T> {
    return this.tokens.execute(apiCall);
  }

  async getReferral(): Promise<GetReferralResponse> {
    return this.executeWithToken((token) =>
      fetchReferral(token, this.baseUrl, this.fetchFn, this.requestTimeoutMs)
    );
  }

  async mintReferralCode(): Promise<MintReferralCodeResponse> {
    return this.executeWithToken((token) =>
      postReferralCode(token, this.baseUrl, this.fetchFn, this.requestTimeoutMs)
    );
  }

  async claimReferralCode(code: string): Promise<ReferralClaimResponse> {
    return this.executeWithToken((token) =>
      postReferralClaim(token, code, this.baseUrl, this.fetchFn, this.requestTimeoutMs)
    );
  }

  async mintCheckoutVoucher(): Promise<CheckoutVoucherResponse | null> {
    return this.executeWithToken((token) =>
      postCheckoutVoucher(token, this.baseUrl, this.fetchFn, this.requestTimeoutMs)
    );
  }
}

let referralsServiceInstance: ReferralsService | null = null;

export function initReferralsService(os: OpenSecretContextType): ReferralsService {
  if (!referralsServiceInstance) {
    referralsServiceInstance = new ReferralsService(os);
  } else {
    referralsServiceInstance.updateOpenSecret(os);
  }
  return referralsServiceInstance;
}

export function getReferralsService(): ReferralsService {
  if (!referralsServiceInstance) {
    throw new Error("Referrals service not initialized. Call initReferralsService first.");
  }
  return referralsServiceInstance;
}
