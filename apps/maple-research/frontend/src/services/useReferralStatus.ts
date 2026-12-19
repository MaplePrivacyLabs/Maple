import { useEffect, useState } from "react";
import { useQuery } from "@tanstack/react-query";
import type { BillingProduct, BillingStatus } from "@/billing/billingApi";
import { planGroup } from "@/billing/plan";
import { FEATURE_FLAGS } from "@/services/flags";
import {
  clearUnconfirmedAppliedClaim,
  consumeLastClaimResult,
  hasUnconfirmedAppliedClaim,
  markReferralClaimApplied,
  settleReferralClaim,
  subscribeLastClaimResult
} from "@/services/referralCode";
import type {
  CheckoutVoucherResponse,
  GetReferralResponse,
  ReferralClaimResponse,
  ReferralClaimStatus
} from "@/services/referralsApi";
import { getReferralsService, REFERRAL_QUERY_KEY } from "@/services/referralsService";
import { useFeatureFlag } from "@/services/useFeatureFlag";
import { isTauriMobile } from "@/utils/platform";

export const CHECKOUT_VOUCHER_RETRY_MESSAGE =
  "Couldn't verify your invite discount — please try again.";

export interface ShouldFetchReferralParams {
  userId: string | undefined;
  referralsEnabled: boolean | undefined;
  isGuestUser: boolean;
  billingStatus: BillingStatus | undefined;
  billingStatusConfirmed: boolean;
  phoneBuild: boolean;
}

/**
 * Only signed-in, non-guest Free accounts on non-phone builds with the
 * `referrals_enabled` flag enabled fetch `GET /v1/referral` on `/pricing`.
 */
export function shouldFetchReferralOnPricing({
  userId,
  referralsEnabled,
  isGuestUser,
  billingStatus,
  billingStatusConfirmed,
  phoneBuild
}: ShouldFetchReferralParams): boolean {
  if (phoneBuild || !userId || referralsEnabled !== true || isGuestUser) {
    return false;
  }
  if (!billingStatusConfirmed) {
    return false;
  }
  return planGroup(billingStatus) === "free";
}

export interface ReferralPlanPriceDisplayParams {
  monthlyOriginalPrice: string;
  isFreePlan: boolean;
  isTeamPlan: boolean;
  useBitcoin: boolean;
  sitewidePromoActive: boolean;
  referralStatus: GetReferralResponse | undefined;
}

export interface ReferralPlanPriceDisplay {
  showReferralDiscount: boolean;
  /** The first-month price when the discount shows, else the regular price. */
  displayPrice: string;
}

export function getReferralPlanPriceDisplay({
  monthlyOriginalPrice,
  isFreePlan,
  isTeamPlan,
  useBitcoin,
  sitewidePromoActive,
  referralStatus
}: ReferralPlanPriceDisplayParams): ReferralPlanPriceDisplay {
  const regular = { showReferralDiscount: false, displayPrice: monthlyOriginalPrice };
  const discountPercent = referralStatus?.discount_percent;
  const original = Number(monthlyOriginalPrice);
  if (
    isFreePlan ||
    isTeamPlan ||
    useBitcoin ||
    sitewidePromoActive ||
    referralStatus?.incoming_referral?.discount_eligible !== true ||
    typeof discountPercent !== "number" ||
    !(discountPercent > 0 && discountPercent < 100) ||
    !(original > 0)
  ) {
    return regular;
  }

  const discounted = Math.round(original * (1 - discountPercent / 100) * 100) / 100;
  return {
    showReferralDiscount: true,
    displayPrice: Number.isInteger(discounted) ? discounted.toFixed(0) : discounted.toFixed(2)
  };
}

export function isCheckoutProductEligibleForVoucher(
  product: BillingProduct | undefined,
  useBitcoin: boolean
): boolean {
  if (useBitcoin || !product) {
    return false;
  }
  const name = product.name.toLowerCase();
  if (name.includes("free") || name.includes("team")) {
    return false;
  }
  const recurring = product.default_price?.recurring;
  return recurring?.interval === "month" && recurring?.interval_count === 1;
}

export class CheckoutVoucherError extends Error {
  constructor(message: string = CHECKOUT_VOUCHER_RETRY_MESSAGE) {
    super(message);
    this.name = "CheckoutVoucherError";
  }
}

export interface CheckoutDiscountParams {
  userId: string | undefined;
  isGuestUser: boolean;
  isPaidPlan: boolean;
  phoneBuild: boolean;
  /** The product takes a referral voucher: a monthly personal plan paid by card. */
  eligibleForVoucher: boolean;
  /** User explicitly chose to continue at full price after a voucher verification error. */
  skipReferralDiscount?: boolean;
  /** Resolves the `referrals_enabled` flag, waiting for it if it is still loading. */
  isReferralsEnabled: () => Promise<boolean>;
  /** Claims any held invite code. Rejects when the claim could not be made. */
  settleClaim: () => Promise<ReferralClaimResponse | null>;
  /** Reads `GET /v1/referral` fresh. */
  fetchReferralStatus: () => Promise<GetReferralResponse>;
  /** The page already showed this account an invite discount. */
  discountShown: () => boolean;
  mintCheckoutVoucher: () => Promise<CheckoutVoucherResponse | null>;
}

/**
 * Resolves the `discount_token` for a checkout, or `undefined` for full price.
 *
 * Nothing is requested from the referrals service unless the flag is on for a
 * Free, non-guest account on a non-phone build. A held invite code is claimed
 * here first, so a claim that failed earlier is retried before the price is
 * set. Whenever a discount is owed or may be owed and cannot be confirmed,
 * this throws `CheckoutVoucherError` instead of charging full price. That
 * includes a claim applied earlier, by any caller, that no `GET /v1/referral`
 * has confirmed since.
 */
export async function resolveCheckoutDiscountToken({
  userId,
  isGuestUser,
  isPaidPlan,
  phoneBuild,
  eligibleForVoucher,
  skipReferralDiscount = false,
  isReferralsEnabled,
  settleClaim,
  fetchReferralStatus,
  discountShown,
  mintCheckoutVoucher
}: CheckoutDiscountParams): Promise<string | undefined> {
  if (
    skipReferralDiscount ||
    !userId ||
    phoneBuild ||
    isGuestUser ||
    isPaidPlan ||
    !(await isReferralsEnabled())
  ) {
    return undefined;
  }

  let claimed: ReferralClaimResponse | null;
  try {
    claimed = await settleClaim();
  } catch {
    // The code stays held. Paying now would end this account's eligibility,
    // so a plan that takes the discount waits for a retry.
    if (eligibleForVoucher) throw new CheckoutVoucherError();
    return undefined;
  }
  if (!eligibleForVoucher) {
    return undefined;
  }

  let status: GetReferralResponse;
  try {
    status = await fetchReferralStatus();
  } catch {
    if (claimed?.status === "applied" || hasUnconfirmedAppliedClaim(userId) || discountShown()) {
      throw new CheckoutVoucherError();
    }
    return undefined;
  }
  if (status.incoming_referral?.discount_eligible !== true) {
    clearUnconfirmedAppliedClaim(userId);
    return undefined;
  }

  try {
    const voucher = await mintCheckoutVoucher();
    clearUnconfirmedAppliedClaim(userId);
    return voucher?.discount_token || undefined;
  } catch {
    // Preserve fail-closed protection if the user clicks "Try again" and the
    // follow-up GET /v1/referral also fails before the page cache has populated.
    markReferralClaimApplied(userId);
    throw new CheckoutVoucherError();
  }
}

export class CheckoutSessionChangedError extends Error {
  constructor() {
    super("checkout_session_changed");
    this.name = "CheckoutSessionChangedError";
  }
}

/**
 * Resolves the checkout discount for the session that asked for it.
 *
 * `assertSessionCurrent` is a session guard captured before this call; it
 * throws once the account signed out or changed. The referral requests can
 * take a while, so the guard is checked when they finish, however they
 * finish. A changed session throws `CheckoutSessionChangedError` and the
 * caller must not start a checkout.
 */
export async function resolveCheckoutDiscountTokenForSession(
  assertSessionCurrent: () => void,
  params: CheckoutDiscountParams
): Promise<string | undefined> {
  const assertUnchanged = () => {
    try {
      assertSessionCurrent();
    } catch {
      throw new CheckoutSessionChangedError();
    }
  };
  let token: string | undefined;
  try {
    token = await resolveCheckoutDiscountToken(params);
  } catch (error) {
    assertUnchanged();
    throw error;
  }
  assertUnchanged();
  return token;
}

export function useReferralStatus(params: {
  userId: string | undefined;
  isGuestUser: boolean;
  billingStatus: BillingStatus | undefined;
  billingStatusConfirmed: boolean;
}) {
  const { userId } = params;
  const phoneBuild = isTauriMobile();
  const referralsEnabled = useFeatureFlag(userId, FEATURE_FLAGS.REFERRALS);
  const enabled = shouldFetchReferralOnPricing({
    userId,
    referralsEnabled,
    isGuestUser: params.isGuestUser,
    billingStatus: params.billingStatus,
    billingStatusConfirmed: params.billingStatusConfirmed,
    phoneBuild
  });

  const query = useQuery<GetReferralResponse>({
    queryKey: [...REFERRAL_QUERY_KEY, userId],
    queryFn: async () => {
      // Claim a held #ref= code first so this read already reflects it. A
      // failed claim stays held, and checkout retries it.
      if (userId) {
        const service = getReferralsService();
        await settleReferralClaim(userId, (code) => service.claimReferralCode(code)).catch(
          () => null
        );
      }
      const referral = await getReferralsService().getReferral();
      // Only clear applied-claim evidence once the server response reflects an
      // incoming referral, so an older pre-claim background GET cannot wipe
      // evidence written by a concurrent manual claim.
      if (userId && referral.incoming_referral !== null) {
        clearUnconfirmedAppliedClaim(userId);
      }
      return referral;
    },
    enabled,
    retry: false
  });

  return { phoneBuild, enabled, query };
}

export type InviteCodeErrorReason = Exclude<ReferralClaimStatus, "applied"> | "network_error";

export function inviteCodeErrorMessage(reason: InviteCodeErrorReason): string {
  switch (reason) {
    case "not_found":
      return "That invite code isn't valid. Check it and try again.";
    case "already_used":
      return "This account has already used an invite code. Each account can use one.";
    case "own_code":
      return "That's your own invite code. It can't be used on your own account, so share it with a friend instead.";
    case "account_not_eligible":
      return "Invite codes are for new customers. This account has already had a paid plan.";
    case "network_error":
      return "We couldn't check that invite code. Try again.";
  }
}

/**
 * The reason an invite link's claim was rejected for `userId`, for a one-time
 * notice. The claim can settle before or after `enabled` turns true, so this
 * takes the result whenever it arrives, and only ever for this account.
 */
export function useRejectedClaimReason(
  userId: string | undefined,
  enabled: boolean
): InviteCodeErrorReason | null {
  const [rejected, setRejected] = useState<{
    userId: string;
    reason: InviteCodeErrorReason;
  } | null>(null);

  useEffect(() => {
    if (!enabled || !userId) return;
    const take = () => {
      const result = consumeLastClaimResult(userId);
      if (result && result.status !== "applied") {
        setRejected({ userId, reason: result.status });
      }
    };
    take();
    return subscribeLastClaimResult(take);
  }, [enabled, userId]);

  return rejected && rejected.userId === userId ? rejected.reason : null;
}
