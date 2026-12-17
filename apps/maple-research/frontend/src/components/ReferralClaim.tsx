import { useEffect, useRef } from "react";
import { useOpenSecret } from "@mapleai/sdk";
import { useQueryClient } from "@tanstack/react-query";
import { FEATURE_FLAGS } from "@/services/flags";
import { settleReferralClaim } from "@/services/referralCode";
import type { ReferralClaimResponse } from "@/services/referralsApi";
import { getReferralsService, REFERRAL_QUERY_KEY } from "@/services/referralsService";
import { useFeatureFlag } from "@/services/useFeatureFlag";

export interface ReferralClaimEffectProps {
  userId: string | undefined;
  referralsEnabled: boolean | undefined;
  isGuestUser: boolean;
  claimReferralCode: (code: string) => Promise<ReferralClaimResponse>;
}

/**
 * Claims a held `#ref=` code for the signed-in account once the referrals flag
 * is on. Guests never auto-claim. A transient failure leaves the code held for
 * the next settlement, such as the one checkout runs.
 */
export function ReferralClaimEffect({
  userId,
  referralsEnabled,
  isGuestUser,
  claimReferralCode
}: ReferralClaimEffectProps) {
  const queryClient = useQueryClient();
  const claimFnRef = useRef(claimReferralCode);
  claimFnRef.current = claimReferralCode;

  useEffect(() => {
    if (!userId || referralsEnabled !== true || isGuestUser) {
      return;
    }
    // Settlement is idempotent, so StrictMode's second run joins the first. It
    // is not tied to effect cleanup: a claim that outlives this render still
    // has to clear the held code and refresh the referral status.
    void settleReferralClaim(userId, (code) => claimFnRef.current(code)).then(
      (result) => {
        if (result) {
          void queryClient.invalidateQueries({ queryKey: REFERRAL_QUERY_KEY });
        }
      },
      () => {}
    );
  }, [userId, referralsEnabled, isGuestUser, queryClient]);

  return null;
}

export function ReferralClaim() {
  const { auth } = useOpenSecret();
  const userId = auth.user?.user.id;
  const referralsEnabled = useFeatureFlag(userId, FEATURE_FLAGS.REFERRALS);

  return (
    <ReferralClaimEffect
      userId={userId}
      referralsEnabled={referralsEnabled}
      isGuestUser={auth.user?.user.login_method?.toLowerCase() === "guest"}
      claimReferralCode={(code) => getReferralsService().claimReferralCode(code)}
    />
  );
}
