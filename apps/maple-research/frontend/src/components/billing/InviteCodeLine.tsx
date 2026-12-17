import { useEffect, useRef, useState } from "react";
import { useOpenSecret } from "@mapleai/sdk";
import { useQueryClient } from "@tanstack/react-query";
import { CheckCircle2, Gift, Info, Loader2 } from "lucide-react";
import type { BillingStatus } from "@/billing/billingApi";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import {
  clearHeldReferralCode,
  markReferralClaimApplied,
  normalizeReferralCode
} from "@/services/referralCode";
import {
  formatDiscountPercent,
  type GetReferralResponse,
  type ReferralClaimResponse
} from "@/services/referralsApi";
import { getReferralsService, REFERRAL_QUERY_KEY } from "@/services/referralsService";
import { cn } from "@/utils/utils";
import {
  inviteCodeErrorMessage,
  useReferralStatus,
  useRejectedClaimReason,
  type InviteCodeErrorReason
} from "@/services/useReferralStatus";

export interface InviteCodeLineViewProps {
  phoneBuild: boolean;
  eligibleQueryEnabled: boolean;
  referralStatus: GetReferralResponse | undefined;
  isError: boolean;
  useBitcoin: boolean;
  sitewidePromoActive: boolean;
  initialRejectedReason?: InviteCodeErrorReason | null;
  onClaimCode: (code: string) => Promise<ReferralClaimResponse>;
  onClaimApplied: () => Promise<void> | void;
  onSwitchToCard: () => void;
}

const BANNER_ROW = "mx-auto flex w-full max-w-7xl justify-center px-4 pt-6 sm:px-6 lg:px-8";
const BANNER_BOX =
  "inline-flex max-w-full items-start gap-2 rounded-lg border border-border/70 bg-card/80 px-3 py-2 text-xs shadow-sm backdrop-blur sm:items-center sm:px-4 sm:py-2.5 sm:text-sm";

export function InviteCodeLineView({
  phoneBuild,
  eligibleQueryEnabled,
  referralStatus,
  isError,
  useBitcoin,
  sitewidePromoActive,
  initialRejectedReason = null,
  onClaimCode,
  onClaimApplied,
  onSwitchToCard
}: InviteCodeLineViewProps) {
  const [isOpen, setIsOpen] = useState(false);
  const [rawCode, setRawCode] = useState("");
  const [isChecking, setIsChecking] = useState(false);
  const [errorReason, setErrorReason] = useState<InviteCodeErrorReason | null>(
    initialRejectedReason
  );
  const inputRef = useRef<HTMLInputElement>(null);

  useEffect(() => {
    setErrorReason(initialRejectedReason);
  }, [initialRejectedReason]);

  useEffect(() => {
    if (isOpen) {
      inputRef.current?.focus();
    }
  }, [isOpen]);

  // Signed-out visitors see nothing: no discount is promised before the
  // account and the referrals flag are known.
  if (phoneBuild || !eligibleQueryEnabled || isError || !referralStatus) {
    return null;
  }

  const incoming = referralStatus.incoming_referral;
  const discountLabel = formatDiscountPercent(referralStatus.discount_percent);

  // Active applied referral
  if (incoming?.discount_eligible) {
    const showBitcoinNeedsCard = useBitcoin && !sitewidePromoActive && Boolean(discountLabel);
    return (
      <div className={BANNER_ROW}>
        <div
          role="status"
          className={cn(BANNER_BOX, showBitcoinNeedsCard && "flex-wrap sm:flex-nowrap")}
        >
          {showBitcoinNeedsCard ? (
            <>
              <Info className="mt-0.5 h-4 w-4 shrink-0 text-muted-foreground sm:mt-0" />
              <p className="min-w-0 flex-1 basis-48 text-left text-muted-foreground">
                <span className="font-semibold text-foreground">
                  Your invite discount needs a card.
                </span>{" "}
                Bitcoin plans are billed yearly at their own annual rate.
              </p>
              <Button
                type="button"
                variant="outline"
                size="sm"
                onClick={onSwitchToCard}
                className="h-8 shrink-0"
              >
                Switch to card
              </Button>
            </>
          ) : (
            <>
              <CheckCircle2 className="mt-0.5 h-4 w-4 shrink-0 text-maple-success sm:mt-0" />
              <p className="text-left text-muted-foreground">
                <span className="font-semibold text-foreground">Invite code applied.</span>
                {discountLabel && !sitewidePromoActive
                  ? ` ${discountLabel} off your first month of Pro or Max.`
                  : null}
              </p>
            </>
          )}
        </div>
      </div>
    );
  }

  // Already has a non-eligible incoming referral (e.g. rewarded/voided/paid): hide unless showing one-time rejected link error.
  if (incoming !== null) {
    if (!errorReason) {
      return null;
    }
    return (
      <div className={BANNER_ROW}>
        <p role="alert" className="text-center text-sm text-destructive">
          {inviteCodeErrorMessage(errorReason)}
        </p>
      </div>
    );
  }

  const handleSubmit = async (event?: React.FormEvent) => {
    event?.preventDefault();
    const trimmed = rawCode.trim();
    if (!trimmed || isChecking) return;

    const normalized = normalizeReferralCode(trimmed);
    if (!normalized) {
      setErrorReason("not_found");
      return;
    }

    setIsChecking(true);
    setErrorReason(null);
    try {
      const result = await onClaimCode(normalized);
      if (result.status === "applied") {
        await onClaimApplied();
        setIsOpen(false);
        setRawCode("");
        setErrorReason(null);
      } else {
        setErrorReason(result.status);
      }
    } catch {
      setErrorReason("network_error");
    } finally {
      setIsChecking(false);
    }
  };

  const closeField = () => {
    setIsOpen(false);
    setRawCode("");
    setErrorReason(null);
  };

  return (
    <div className="mx-auto flex w-full max-w-7xl flex-col items-center gap-2 px-4 pt-6 sm:px-6 lg:px-8">
      {!isOpen ? (
        <>
          <Button
            type="button"
            variant="outline"
            onClick={() => {
              setIsOpen(true);
              setErrorReason(null);
            }}
          >
            <Gift className="mr-2 h-4 w-4" aria-hidden="true" />
            Have an invite code?
          </Button>
          {errorReason && (
            <p role="alert" className="text-center text-xs text-destructive">
              {inviteCodeErrorMessage(errorReason)}
            </p>
          )}
        </>
      ) : (
        <div className="flex w-full max-w-md flex-col items-center gap-2">
          <Label htmlFor="pricing-invite-code">Have an invite code?</Label>
          <form
            onSubmit={(e) => void handleSubmit(e)}
            className="flex w-full flex-wrap items-center justify-center gap-2"
          >
            <Input
              ref={inputRef}
              id="pricing-invite-code"
              type="text"
              placeholder="Invite code"
              value={rawCode}
              disabled={isChecking}
              onChange={(e) => {
                setRawCode(e.target.value.toUpperCase().replace(/\s+/g, ""));
                if (errorReason) setErrorReason(null);
              }}
              onKeyDown={(e) => {
                if (e.key === "Escape") {
                  e.preventDefault();
                  closeField();
                }
              }}
              className="w-[200px] bg-card font-mono tracking-[0.08em]"
            />
            <Button type="submit" disabled={isChecking || rawCode.trim().length === 0}>
              {isChecking ? (
                <>
                  <Loader2 className="mr-2 h-4 w-4 animate-spin" aria-hidden="true" />
                  Checking…
                </>
              ) : (
                "Apply"
              )}
            </Button>
            <Button type="button" variant="ghost" onClick={closeField} disabled={isChecking}>
              {errorReason === "already_used" ? "Close" : "Cancel"}
            </Button>
          </form>
          {errorReason && (
            <p role="alert" className="text-center text-xs text-destructive">
              {inviteCodeErrorMessage(errorReason)}
            </p>
          )}
        </div>
      )}
    </div>
  );
}

export interface InviteCodeLineProps {
  useBitcoin: boolean;
  sitewidePromoActive: boolean;
  isGuestUser: boolean;
  billingStatus: BillingStatus | undefined;
  billingStatusConfirmed: boolean;
  onSwitchToCard: () => void;
  onApplied?: () => void;
}

export function InviteCodeLine({
  useBitcoin,
  sitewidePromoActive,
  isGuestUser,
  billingStatus,
  billingStatusConfirmed,
  onSwitchToCard,
  onApplied
}: InviteCodeLineProps) {
  const { auth } = useOpenSecret();
  const queryClient = useQueryClient();
  const userId = auth.user?.user.id;
  const { phoneBuild, enabled, query } = useReferralStatus({
    userId,
    isGuestUser,
    billingStatus,
    billingStatusConfirmed
  });

  const rejectedReason = useRejectedClaimReason(userId, enabled);

  return (
    <InviteCodeLineView
      key={userId ?? "signed-out"}
      phoneBuild={phoneBuild}
      eligibleQueryEnabled={enabled}
      referralStatus={query.data}
      isError={query.isError}
      useBitcoin={useBitcoin}
      sitewidePromoActive={sitewidePromoActive}
      initialRejectedReason={rejectedReason}
      onClaimCode={async (code) => {
        const result = await getReferralsService().claimReferralCode(code);
        if (result.status === "applied" && userId) {
          markReferralClaimApplied(userId);
          clearHeldReferralCode();
        }
        return result;
      }}
      onClaimApplied={async () => {
        onApplied?.();
        await queryClient.invalidateQueries({ queryKey: REFERRAL_QUERY_KEY });
      }}
      onSwitchToCard={onSwitchToCard}
    />
  );
}
