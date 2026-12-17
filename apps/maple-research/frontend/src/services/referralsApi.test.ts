import { describe, expect, test } from "bun:test";
import type { OpenSecretContextType } from "@mapleai/sdk";
import {
  fetchReferral,
  formatDiscountPercent,
  postCheckoutVoucher,
  postReferralClaim,
  postReferralCode,
  ReferralsApiError,
  resolveReferralsApiOrigin
} from "./referralsApi";
import { ReferralsService, ReferralsSessionChangedError } from "./referralsService";
import type { ThirdPartyIdentity } from "./thirdPartyTokenClient";

function jsonResponse(body: unknown, status = 200): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: { "Content-Type": "application/json" }
  });
}

describe("resolveReferralsApiOrigin", () => {
  test("prefers explicit VITE_REFERRALS_API_URL and strips trailing slashes", () => {
    expect(
      resolveReferralsApiOrigin({
        VITE_REFERRALS_API_URL: " http://127.0.0.1:36080/// ",
        PROD: true
      })
    ).toBe("http://127.0.0.1:36080");
  });

  test("resolves hosted dev and prod origins when explicit URL is absent", () => {
    expect(resolveReferralsApiOrigin({ PROD: true })).toBe("https://referrals.maple.ai");
    expect(resolveReferralsApiOrigin({ PROD: false })).toBe("https://referrals-dev.maple.ai");
    expect(resolveReferralsApiOrigin({ PROD: true, VITE_MAPLE_APP_VARIANT: "dev" })).toBe(
      "https://referrals-dev.maple.ai"
    );
    expect(
      resolveReferralsApiOrigin({
        PROD: true,
        VITE_MAPLE_BILLING_API_URL: "https://billing-dev.opensecret.cloud/"
      })
    ).toBe("https://referrals-dev.maple.ai");
  });
});

describe("formatDiscountPercent", () => {
  test("formats integers and decimals, and returns null without a discount", () => {
    expect(formatDiscountPercent(20)).toBe("20%");
    expect(formatDiscountPercent(15.5)).toBe("15.5%");
    expect(formatDiscountPercent(0)).toBeNull();
    expect(formatDiscountPercent(null)).toBeNull();
    expect(formatDiscountPercent(undefined)).toBeNull();
  });
});

describe("referralsApi HTTP methods", () => {
  test("GET /v1/referral returns typed payload with Bearer auth", async () => {
    const calls: Array<{ url: string; init?: RequestInit }> = [];
    const result = await fetchReferral(
      "jwt-1",
      "https://referrals.maple.ai/",
      async (url, init) => {
        calls.push({ url: String(url), init });
        return jsonResponse({
          code: "K7QMP4XA",
          disabled: false,
          joined: 2,
          pending_rewards: 1,
          rewards_earned: 1,
          discount_percent: 20,
          incoming_referral: null
        });
      }
    );

    expect(calls[0]?.url).toBe("https://referrals.maple.ai/v1/referral");
    expect(calls[0]?.init?.method).toBe("GET");
    expect((calls[0]?.init?.headers as Record<string, string>).Authorization).toBe("Bearer jwt-1");
    expect(result.code).toBe("K7QMP4XA");
    expect(result.pending_rewards).toBe(1);
    expect(result.discount_percent).toBe(20);
  });

  test("POST /v1/referral/code mints and returns code", async () => {
    const result = await postReferralCode(
      "jwt-2",
      "https://referrals.maple.ai",
      async (url, init) => {
        expect(String(url)).toBe("https://referrals.maple.ai/v1/referral/code");
        expect(init?.method).toBe("POST");
        return jsonResponse({ code: "K7QMP4XA", disabled: false, created_on: "2026-12-17" });
      }
    );

    expect(result).toEqual({ code: "K7QMP4XA", disabled: false, created_on: "2026-12-17" });
  });

  test("POST /v1/referral/claim sends code body and returns flat status", async () => {
    const result = await postReferralClaim(
      "jwt-3",
      "K7QMP4XA",
      "https://referrals.maple.ai",
      async (url, init) => {
        expect(String(url)).toBe("https://referrals.maple.ai/v1/referral/claim");
        expect(init?.method).toBe("POST");
        expect(JSON.parse(String(init?.body))).toEqual({ code: "K7QMP4XA" });
        return jsonResponse({ status: "applied", referral_id: "ref_123" });
      }
    );

    expect(result).toEqual({ status: "applied", referral_id: "ref_123" });
  });

  test("POST /v1/referral/checkout-voucher handles 200, 204 -> null, and non-2xx errors", async () => {
    const voucher = await postCheckoutVoucher("jwt-4", "https://referrals.maple.ai", async () =>
      jsonResponse({
        discount_token: "hdr.pay.sig",
        expires_at: 1765819500,
        referral_id: "ref_abc"
      })
    );
    expect(voucher).toEqual({
      discount_token: "hdr.pay.sig",
      expires_at: 1765819500,
      referral_id: "ref_abc"
    });

    const empty = await postCheckoutVoucher(
      "jwt-4",
      "https://referrals.maple.ai",
      async () => new Response(null, { status: 204 })
    );
    expect(empty).toBeNull();

    await expect(
      postCheckoutVoucher(
        "jwt-4",
        "https://referrals.maple.ai",
        async () => new Response("unavailable", { status: 503 })
      )
    ).rejects.toBeInstanceOf(ReferralsApiError);
  });

  test("aborts hung requests after the configured timeout", async () => {
    let sawSignal = false;
    await expect(
      fetchReferral(
        "jwt-timeout",
        "https://referrals.maple.ai",
        (_url, init) =>
          new Promise<Response>((_resolve, reject) => {
            const signal = init?.signal;
            sawSignal = signal instanceof AbortSignal;
            if (!signal) return;
            const onAbort = () => reject(new DOMException("Aborted", "AbortError"));
            if (signal.aborted) {
              onAbort();
            } else {
              signal.addEventListener("abort", onAbort, { once: true });
            }
          }),
        20
      )
    ).rejects.toThrow("Aborted");
    expect(sawSignal).toBe(true);
  });
});

describe("ReferralsService", () => {
  test("mints OpenSecret third-party token for the referrals origin and refreshes once on 401", async () => {
    const audiences: string[] = [];
    const seenAuth: string[] = [];
    let tokenCount = 0;

    let identity: ThirdPartyIdentity = {
      apiOrigin: "https://api.example.test",
      principalId: "user-1",
      revision: 1
    };

    const os = {
      apiUrl: "https://api.example.test",
      auth: { user: { user: { id: "user-1" } } },
      generateThirdPartyToken: async (audience?: string) => {
        audiences.push(audience ?? "");
        tokenCount += 1;
        return { token: `ref-token-${tokenCount}` };
      }
    } as unknown as OpenSecretContextType;

    let callCount = 0;
    const service = new ReferralsService(os, {
      baseUrl: "https://referrals.maple.ai",
      readIdentity: () => identity,
      fetchFn: async (_url, init) => {
        callCount += 1;
        seenAuth.push((init?.headers as Record<string, string>).Authorization);
        if (callCount === 1) {
          return new Response("expired", { status: 401 });
        }
        return jsonResponse({
          code: "ABCD2345",
          disabled: false,
          joined: 0,
          pending_rewards: 0,
          rewards_earned: 0,
          discount_percent: 20,
          incoming_referral: null
        });
      }
    });

    const data = await service.getReferral();
    expect(data.code).toBe("ABCD2345");
    expect(audiences).toEqual(["https://referrals.maple.ai", "https://referrals.maple.ai"]);
    expect(seenAuth).toEqual(["Bearer ref-token-1", "Bearer ref-token-2"]);

    // Sign-out clears the cached token: the next call mints a fresh one.
    service.clearToken();
    await service.getReferral();
    expect(seenAuth.at(-1)).toBe("Bearer ref-token-3");

    // Session revision change revokes cached owner cleanly
    identity = { apiOrigin: "https://api.example.test", principalId: "user-2", revision: 2 };
    await expect(service.getReferral()).rejects.toBeInstanceOf(ReferralsSessionChangedError);
  });
});
