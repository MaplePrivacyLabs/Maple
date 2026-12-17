import { afterEach, beforeEach, describe, expect, test } from "bun:test";
import type { BillingProduct, BillingStatus } from "@/billing/billingApi";
import {
  clearUnconfirmedAppliedClaim,
  hasUnconfirmedAppliedClaim,
  holdReferralCode,
  peekReferralCode,
  resetReferralCodeStateForTests,
  settleReferralClaim
} from "@/services/referralCode";
import type { GetReferralResponse, ReferralClaimResponse } from "@/services/referralsApi";
import {
  CHECKOUT_VOUCHER_RETRY_MESSAGE,
  type CheckoutDiscountParams,
  CheckoutSessionChangedError,
  CheckoutVoucherError,
  getReferralPlanPriceDisplay,
  isCheckoutProductEligibleForVoucher,
  resolveCheckoutDiscountToken,
  resolveCheckoutDiscountTokenForSession,
  shouldFetchReferralOnPricing
} from "./useReferralStatus";

function freeStatus(): BillingStatus {
  return {
    is_subscribed: false,
    product_id: "prod_free",
    product_name: "Free",
    plan_group: "free",
    subscription_status: null,
    current_period_end: null,
    can_chat: true,
    chats_remaining: 25,
    payment_provider: null,
    total_tokens: null,
    used_tokens: null,
    usage_reset_date: null
  };
}

function paidStatus(): BillingStatus {
  return {
    ...freeStatus(),
    is_subscribed: true,
    product_id: "prod_pro",
    product_name: "Pro",
    plan_group: "pro",
    subscription_status: "active",
    payment_provider: "stripe"
  };
}

function referralWithDiscount(
  discountPercent: number | null,
  discountEligible = true
): GetReferralResponse {
  return {
    code: null,
    disabled: false,
    joined: 0,
    pending_rewards: 0,
    rewards_earned: 0,
    discount_percent: discountPercent,
    incoming_referral: {
      referral_id: "ref_123",
      status: "pending",
      discount_eligible: discountEligible,
      claimed_on: "2026-12-17"
    }
  };
}

function makeProduct(name: string, interval = "month", intervalCount = 1): BillingProduct {
  return {
    id: `prod_${name.toLowerCase()}`,
    name,
    description: name,
    active: true,
    default_price: {
      id: `price_${name.toLowerCase()}`,
      currency: "usd",
      unit_amount: 2000,
      recurring: { interval, interval_count: intervalCount }
    }
  };
}

describe("shouldFetchReferralOnPricing", () => {
  test("enables only for signed-in non-guest confirmed Free users on non-phone builds with flag on", () => {
    expect(
      shouldFetchReferralOnPricing({
        userId: "user-1",
        referralsEnabled: true,
        isGuestUser: false,
        billingStatus: freeStatus(),
        billingStatusConfirmed: true,
        phoneBuild: false
      })
    ).toBe(true);

    // Paying users skip GET /v1/referral on /pricing
    expect(
      shouldFetchReferralOnPricing({
        userId: "user-1",
        referralsEnabled: true,
        isGuestUser: false,
        billingStatus: paidStatus(),
        billingStatusConfirmed: true,
        phoneBuild: false
      })
    ).toBe(false);

    // Guests, phone builds, unconfirmed status, and flag-off skip
    expect(
      shouldFetchReferralOnPricing({
        userId: "user-1",
        referralsEnabled: true,
        isGuestUser: true,
        billingStatus: freeStatus(),
        billingStatusConfirmed: true,
        phoneBuild: false
      })
    ).toBe(false);
    expect(
      shouldFetchReferralOnPricing({
        userId: "user-1",
        referralsEnabled: true,
        isGuestUser: false,
        billingStatus: freeStatus(),
        billingStatusConfirmed: true,
        phoneBuild: true
      })
    ).toBe(false);
    expect(
      shouldFetchReferralOnPricing({
        userId: "user-1",
        referralsEnabled: false,
        isGuestUser: false,
        billingStatus: freeStatus(),
        billingStatusConfirmed: true,
        phoneBuild: false
      })
    ).toBe(false);
  });
});

describe("getReferralPlanPriceDisplay", () => {
  test("computes dynamic discounted month-1 card prices from discount_percent", () => {
    expect(
      getReferralPlanPriceDisplay({
        monthlyOriginalPrice: "20",
        isFreePlan: false,
        isTeamPlan: false,
        useBitcoin: false,
        sitewidePromoActive: false,
        referralStatus: referralWithDiscount(20)
      })
    ).toEqual({
      showReferralDiscount: true,
      displayPrice: "16"
    });

    expect(
      getReferralPlanPriceDisplay({
        monthlyOriginalPrice: "100",
        isFreePlan: false,
        isTeamPlan: false,
        useBitcoin: false,
        sitewidePromoActive: false,
        referralStatus: referralWithDiscount(15)
      })
    ).toEqual({
      showReferralDiscount: true,
      displayPrice: "85"
    });

    expect(
      getReferralPlanPriceDisplay({
        monthlyOriginalPrice: "200",
        isFreePlan: false,
        isTeamPlan: false,
        useBitcoin: false,
        sitewidePromoActive: false,
        referralStatus: referralWithDiscount(20)
      })
    ).toEqual({
      showReferralDiscount: true,
      displayPrice: "160"
    });
  });

  test("hides referral strikethrough when discount_percent is null, sitewide sale active, Team, Free, or Bitcoin", () => {
    for (const overrides of [
      { referralStatus: referralWithDiscount(null) },
      { referralStatus: referralWithDiscount(20, false) },
      { sitewidePromoActive: true },
      { isTeamPlan: true },
      { isFreePlan: true },
      { useBitcoin: true }
    ]) {
      const res = getReferralPlanPriceDisplay({
        monthlyOriginalPrice: "20",
        isFreePlan: false,
        isTeamPlan: false,
        useBitcoin: false,
        sitewidePromoActive: false,
        referralStatus: referralWithDiscount(20),
        ...overrides
      });
      expect(res.showReferralDiscount).toBe(false);
      expect(res.displayPrice).toBe("20");
    }
  });
});

describe("checkout voucher handoff", () => {
  test("only monthly personal card plans are eligible for voucher minting", () => {
    expect(isCheckoutProductEligibleForVoucher(makeProduct("Pro"), false)).toBe(true);
    expect(isCheckoutProductEligibleForVoucher(makeProduct("Max"), false)).toBe(true);
    expect(isCheckoutProductEligibleForVoucher(makeProduct("Max+"), false)).toBe(true);
    expect(isCheckoutProductEligibleForVoucher(makeProduct("Team"), false)).toBe(false);
    expect(isCheckoutProductEligibleForVoucher(makeProduct("Free"), false)).toBe(false);
    expect(isCheckoutProductEligibleForVoucher(makeProduct("Pro"), true)).toBe(false);
    expect(isCheckoutProductEligibleForVoucher(makeProduct("Pro", "year", 1), false)).toBe(false);
  });
});

describe("resolveCheckoutDiscountToken", () => {
  const voucher = { discount_token: "hdr.pay.sig", expires_at: 1765819500, referral_id: "ref_1" };

  /** A Free, signed-in account buying a monthly card plan with the flag on. */
  function checkout(overrides: Partial<CheckoutDiscountParams> = {}) {
    const calls: string[] = [];
    const params: CheckoutDiscountParams = {
      userId: "user-1",
      isGuestUser: false,
      isPaidPlan: false,
      phoneBuild: false,
      eligibleForVoucher: true,
      isReferralsEnabled: async () => true,
      settleClaim: async () => {
        calls.push("claim");
        return null;
      },
      fetchReferralStatus: async () => {
        calls.push("GET /v1/referral");
        return referralWithDiscount(20);
      },
      discountShown: () => false,
      mintCheckoutVoucher: async () => {
        calls.push("voucher");
        return voucher;
      },
      ...overrides
    };
    return { calls, token: resolveCheckoutDiscountToken(params) };
  }

  beforeEach(resetReferralCodeStateForTests);
  afterEach(resetReferralCodeStateForTests);

  test("flag off with a held code: no claim, no GET /v1/referral, no voucher", async () => {
    holdReferralCode("K7QMP4XA");
    const claimCalls: string[] = [];
    const { calls, token } = checkout({
      isReferralsEnabled: async () => false,
      settleClaim: () =>
        settleReferralClaim("user-1", async (code) => {
          claimCalls.push(code);
          return { status: "applied" };
        })
    });

    expect(await token).toBeUndefined();
    expect(calls).toEqual([]);
    expect(claimCalls).toEqual([]);
    expect(peekReferralCode()?.code).toBe("K7QMP4XA");
  });

  test("guest, paid, phone, and signed-out checkouts never ask for the flag or the API", async () => {
    for (const overrides of [
      { isGuestUser: true },
      { isPaidPlan: true },
      { phoneBuild: true },
      { userId: undefined }
    ]) {
      let flagReads = 0;
      const { calls, token } = checkout({
        ...overrides,
        isReferralsEnabled: async () => {
          flagReads += 1;
          return true;
        }
      });
      expect(await token).toBeUndefined();
      expect(calls).toEqual([]);
      expect(flagReads).toBe(0);
    }
  });

  test("a claim that failed with a transient 503 is retried at checkout and the discount applies", async () => {
    holdReferralCode("K7QMP4XA");
    let attempts = 0;
    const claim = async (): Promise<ReferralClaimResponse> => {
      attempts += 1;
      if (attempts === 1) throw new Error("Failed to claim referral code (503)");
      return { status: "applied", referral_id: "ref_1" };
    };

    // The automatic claim after sign-in fails and leaves the code held.
    await expect(settleReferralClaim("user-1", claim)).rejects.toThrow("503");
    expect(peekReferralCode()?.code).toBe("K7QMP4XA");

    const { calls, token } = checkout({ settleClaim: () => settleReferralClaim("user-1", claim) });

    expect(await token).toBe("hdr.pay.sig");
    expect(attempts).toBe(2);
    expect(calls).toEqual(["GET /v1/referral", "voucher"]);
    expect(peekReferralCode()).toBeNull();
  });

  test("fails closed when the claim retry at checkout also fails", async () => {
    holdReferralCode("K7QMP4XA");
    const claim = async (): Promise<ReferralClaimResponse> => {
      throw new Error("Failed to claim referral code (503)");
    };

    const { calls, token } = checkout({ settleClaim: () => settleReferralClaim("user-1", claim) });

    await expect(token).rejects.toBeInstanceOf(CheckoutVoucherError);
    expect(calls).toEqual([]);
    // Still held for the next attempt.
    expect(peekReferralCode()?.code).toBe("K7QMP4XA");
  });

  test("auto-checkout during an in-flight claim waits for it, then reads fresh status and passes discount_token", async () => {
    holdReferralCode("K7QMP4XA");
    const order: string[] = [];
    let resolveClaim!: (result: ReferralClaimResponse) => void;
    const claim = (code: string) => {
      order.push(`claim ${code}`);
      return new Promise<ReferralClaimResponse>((resolve) => {
        resolveClaim = resolve;
      });
    };
    let flagResolved!: (enabled: boolean) => void;

    // ReferralClaim starts the claim; checkout starts while it is in flight
    // and while the flag is still loading for this render.
    const mounted = settleReferralClaim("user-1", claim);
    const { token } = checkout({
      isReferralsEnabled: () =>
        new Promise<boolean>((resolve) => {
          flagResolved = resolve;
        }),
      settleClaim: () => settleReferralClaim("user-1", claim),
      fetchReferralStatus: async () => {
        order.push("GET /v1/referral");
        return referralWithDiscount(20);
      },
      mintCheckoutVoucher: async () => {
        order.push("voucher");
        return voucher;
      }
    });

    flagResolved(true);
    await new Promise((resolve) => setTimeout(resolve, 5));
    expect(order).toEqual(["claim K7QMP4XA"]);

    resolveClaim({ status: "applied", referral_id: "ref_1" });
    await mounted;

    expect(await token).toBe("hdr.pay.sig");
    expect(order).toEqual(["claim K7QMP4XA", "GET /v1/referral", "voucher"]);
  });

  test("no voucher when the fresh status is not discount eligible, or the server returns 204", async () => {
    const notEligible = checkout({
      fetchReferralStatus: async () => referralWithDiscount(20, false)
    });
    expect(await notEligible.token).toBeUndefined();
    expect(notEligible.calls).toEqual(["claim"]);

    const noContent = checkout({ mintCheckoutVoucher: async () => null });
    expect(await noContent.token).toBeUndefined();
  });

  test("plans that take no voucher still settle the claim but skip status and voucher", async () => {
    const { calls, token } = checkout({ eligibleForVoucher: false });
    expect(await token).toBeUndefined();
    expect(calls).toEqual(["claim"]);

    const failedClaim = checkout({
      eligibleForVoucher: false,
      settleClaim: async () => {
        throw new Error("503");
      }
    });
    expect(await failedClaim.token).toBeUndefined();
  });

  test("an unreadable status fails closed only when a discount is owed", async () => {
    const down = async (): Promise<never> => {
      throw new Error("Failed to load referral status (503)");
    };

    // No invite in play: a referrals outage must not block a full-price checkout.
    expect(await checkout({ fetchReferralStatus: down }).token).toBeUndefined();

    await expect(
      checkout({ fetchReferralStatus: down, discountShown: () => true }).token
    ).rejects.toThrow(CHECKOUT_VOUCHER_RETRY_MESSAGE);
    await expect(
      checkout({
        fetchReferralStatus: down,
        settleClaim: async () => ({ status: "applied", referral_id: "ref_1" })
      }).token
    ).rejects.toBeInstanceOf(CheckoutVoucherError);
  });

  test("an automatic claim applied before checkout still fails closed when the status read fails", async () => {
    // The automatic claim applies and drops the held code. No GET /v1/referral
    // has succeeded since, so nothing on the page shows a discount.
    holdReferralCode("K7QMP4XA");
    await settleReferralClaim("user-1", async () => ({ status: "applied", referral_id: "ref_1" }));
    expect(peekReferralCode()).toBeNull();

    const unreadable = {
      settleClaim: () =>
        settleReferralClaim("user-1", async () => {
          throw new Error("nothing is held, so nothing is claimed");
        }),
      fetchReferralStatus: async () => {
        throw new Error("Failed to load referral (503)");
      },
      discountShown: () => false
    };
    const failed = checkout(unreadable);
    await expect(failed.token).rejects.toBeInstanceOf(CheckoutVoucherError);
    expect(failed.calls).toEqual([]);
    // Still owed on the next attempt.
    expect(hasUnconfirmedAppliedClaim("user-1")).toBe(true);
    await expect(checkout(unreadable).token).rejects.toBeInstanceOf(CheckoutVoucherError);

    // Another account in this browser owes nothing.
    expect(await checkout({ ...unreadable, userId: "user-2" }).token).toBeUndefined();

    // Once the status reads, the discount is minted and the evidence is spent.
    const retried = checkout({ settleClaim: unreadable.settleClaim });
    expect(await retried.token).toBe(voucher.discount_token);
    expect(retried.calls).toEqual(["GET /v1/referral", "voucher"]);
    expect(hasUnconfirmedAppliedClaim("user-1")).toBe(false);
    expect(await checkout(unreadable).token).toBeUndefined();
  });

  test("evidence cleared at sign-out no longer blocks a full-price checkout", async () => {
    holdReferralCode("K7QMP4XA");
    await settleReferralClaim("user-1", async () => ({ status: "applied" }));
    clearUnconfirmedAppliedClaim("user-1");

    const { token } = checkout({
      fetchReferralStatus: async () => {
        throw new Error("Failed to load referral (503)");
      }
    });
    expect(await token).toBeUndefined();
  });

  test("fails closed when the voucher cannot be minted", async () => {
    await expect(
      checkout({
        mintCheckoutVoucher: async () => {
          throw new Error("503 Service Unavailable");
        }
      }).token
    ).rejects.toThrow(CHECKOUT_VOUCHER_RETRY_MESSAGE);
  });

  test("skipReferralDiscount bypasses all referral requests for the full-price fallback", async () => {
    holdReferralCode("K7QMP4XA");
    let flagReads = 0;
    const { calls, token } = checkout({
      skipReferralDiscount: true,
      isReferralsEnabled: async () => {
        flagReads += 1;
        return true;
      },
      discountShown: () => true,
      mintCheckoutVoucher: async () => {
        throw new Error("503 Service Unavailable");
      }
    });

    expect(await token).toBeUndefined();
    expect(flagReads).toBe(0);
    expect(calls).toEqual([]);
  });
});

describe("resolveCheckoutDiscountTokenForSession", () => {
  const params: CheckoutDiscountParams = {
    userId: "user-1",
    isGuestUser: false,
    isPaidPlan: false,
    phoneBuild: false,
    eligibleForVoucher: true,
    isReferralsEnabled: async () => true,
    settleClaim: async () => null,
    fetchReferralStatus: async () => referralWithDiscount(20),
    discountShown: () => false,
    mintCheckoutVoucher: async () => ({
      discount_token: "hdr.pay.sig",
      expires_at: 1765819500,
      referral_id: "ref_1"
    })
  };

  /** A guard like `captureSessionGuard()`: throws once the session changed. */
  function sessionGuard() {
    const session = { changed: false, checks: 0 };
    const assertCurrent = () => {
      session.checks += 1;
      if (session.changed) throw new Error("billing_session_changed");
    };
    return { session, assertCurrent };
  }

  beforeEach(resetReferralCodeStateForTests);
  afterEach(resetReferralCodeStateForTests);

  test("returns the discount token while the session is unchanged", async () => {
    const { session, assertCurrent } = sessionGuard();
    expect(await resolveCheckoutDiscountTokenForSession(assertCurrent, params)).toBe("hdr.pay.sig");
    expect(session.checks).toBe(1);
  });

  test("a sign-out or account switch during the referral awaits aborts before checkout", async () => {
    const { session, assertCurrent } = sessionGuard();
    let checkoutStarted = false;
    let releaseStatus!: () => void;
    const statusRead = new Promise<void>((resolve) => {
      releaseStatus = resolve;
    });

    const checkout = (async () => {
      const token = await resolveCheckoutDiscountTokenForSession(assertCurrent, {
        ...params,
        fetchReferralStatus: async () => {
          await statusRead;
          return referralWithDiscount(20);
        }
      });
      checkoutStarted = true;
      return token;
    })();

    // The user signs out while GET /v1/referral is still in flight.
    session.changed = true;
    releaseStatus();

    await expect(checkout).rejects.toBeInstanceOf(CheckoutSessionChangedError);
    expect(checkoutStarted).toBe(false);
  });

  test("a session change wins over a voucher failure, and full price is not charged either", async () => {
    const changedThenFailed = sessionGuard();
    changedThenFailed.session.changed = true;
    await expect(
      resolveCheckoutDiscountTokenForSession(changedThenFailed.assertCurrent, {
        ...params,
        mintCheckoutVoucher: async () => {
          throw new Error("Failed to mint checkout voucher (503)");
        }
      })
    ).rejects.toBeInstanceOf(CheckoutSessionChangedError);

    const changedAtFullPrice = sessionGuard();
    changedAtFullPrice.session.changed = true;
    await expect(
      resolveCheckoutDiscountTokenForSession(changedAtFullPrice.assertCurrent, {
        ...params,
        eligibleForVoucher: false
      })
    ).rejects.toBeInstanceOf(CheckoutSessionChangedError);
  });

  test("a voucher failure in an unchanged session still fails closed", async () => {
    const { assertCurrent } = sessionGuard();
    await expect(
      resolveCheckoutDiscountTokenForSession(assertCurrent, {
        ...params,
        mintCheckoutVoucher: async () => {
          throw new Error("Failed to mint checkout voucher (503)");
        }
      })
    ).rejects.toBeInstanceOf(CheckoutVoucherError);
  });

  test("retry stays fail-closed if voucher mint fails first and GET /v1/referral fails on retry", async () => {
    const { assertCurrent } = sessionGuard();
    // Attempt 1: GET /v1/referral confirms discount_eligible, mint fails 503.
    await expect(
      resolveCheckoutDiscountTokenForSession(assertCurrent, {
        ...params,
        discountShown: () => false,
        mintCheckoutVoucher: async () => {
          throw new Error("Failed to mint checkout voucher (503)");
        }
      })
    ).rejects.toBeInstanceOf(CheckoutVoucherError);

    // Attempt 2 ("Try again"): GET /v1/referral now fails 503 while page cache is empty.
    await expect(
      resolveCheckoutDiscountTokenForSession(assertCurrent, {
        ...params,
        discountShown: () => false,
        fetchReferralStatus: async () => {
          throw new Error("Failed to load referral (503)");
        }
      })
    ).rejects.toBeInstanceOf(CheckoutVoucherError);
  });
});
