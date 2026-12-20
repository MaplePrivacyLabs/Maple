import { useEffect, useRef, useState } from "react";
import { useNavigate } from "@tanstack/react-router";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { useOpenSecret } from "@mapleai/sdk";
import { ArrowRight, Check, Copy, Gift, Info, Loader2 } from "lucide-react";
import { getBillingService } from "@/billing/billingService";
import { planGroup } from "@/billing/plan";
import { SettingsPage, SettingsSection } from "@/components/settings/SettingsPage";
import { StatTile } from "@/components/settings/usage/ui";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { FEATURE_FLAGS } from "@/services/flags";
import {
  formatDiscountPercent,
  type GetReferralResponse,
  type MintReferralCodeResponse
} from "@/services/referralsApi";
import { getReferralsService, REFERRAL_QUERY_KEY } from "@/services/referralsService";
import { useFeatureFlag } from "@/services/useFeatureFlag";
import { useBillingState } from "@/state/useLocalState";
import { isWebReferralsSurface } from "@/utils/platform";

const COPIED_RESET_MS = 1600;
const INVITE_URL_DISPLAY_PREFIX = "maple.ai/invite#";
const INVITE_URL_COPY_PREFIX = "https://maple.ai/invite#";
const REFERRAL_TERMS_URL = "https://maple.ai/referral-terms";

const REWARD_USD = 10;
// Softer card outlines in dark mode, where the default border reads heavy.
const CARD_BORDER = "dark:border-border/60";

function subscribedSub(pendingRewards: number, rewardsEarned: number): string {
  if (pendingRewards === 0 && rewardsEarned === 0) {
    return "On a paid Pro or Max plan";
  }
  if (rewardsEarned === 0) {
    return "Waiting on 2nd paid month";
  }
  if (pendingRewards === 0) {
    return `${rewardsEarned} ${rewardsEarned === 1 ? "reward" : "rewards"} earned`;
  }
  return `${rewardsEarned} earned · ${pendingRewards} pending`;
}

function rewardsEarnedSub(pendingRewards: number, rewardsEarned: number, isFree: boolean): string {
  const pending = pendingRewards > 0 ? `+$${pendingRewards * REWARD_USD} pending` : null;
  if (rewardsEarned === 0) {
    return pending ?? `$${REWARD_USD} after their 2nd paid month`;
  }
  if (isFree) {
    return pending ? `Waiting · ${pending}` : "Waiting for a paid plan";
  }
  return pending ?? "Added to your usage balance";
}

function InviteTermsLink() {
  return (
    <a
      href={REFERRAL_TERMS_URL}
      target="_blank"
      rel="noopener noreferrer"
      className="underline underline-offset-4 hover:text-foreground"
    >
      Invite terms
    </a>
  );
}

function InviteLoadingSkeleton() {
  return (
    <div className="space-y-6" role="status" aria-label="Loading invite details">
      <div className="rounded-xl border bg-card p-4 shadow-sm sm:p-6">
        <div className="mb-5 h-5 w-28 animate-pulse rounded-md bg-muted/70" />
        <div className="space-y-4">
          <div className="space-y-2">
            <div className="h-4 w-12 animate-pulse rounded bg-muted/70" />
            <div className="flex flex-col gap-2 sm:flex-row">
              <div className="h-10 flex-1 animate-pulse rounded-md bg-muted/70" />
              <div className="h-10 w-full animate-pulse rounded-md bg-muted/70 sm:w-28" />
            </div>
          </div>
          <div className="h-4 w-44 animate-pulse rounded bg-muted/70" />
        </div>
      </div>
      <div className="grid grid-cols-1 gap-3 sm:grid-cols-3">
        <div className="h-24 animate-pulse rounded-xl border bg-card shadow-sm" />
        <div className="h-24 animate-pulse rounded-xl border bg-card shadow-sm" />
        <div className="h-24 animate-pulse rounded-xl border bg-card shadow-sm" />
      </div>
    </div>
  );
}

export interface InviteSettingsViewProps {
  data: GetReferralResponse | undefined;
  isLoading: boolean;
  isError: boolean;
  isFree: boolean;
  isMinting: boolean;
  mintError: string | null;
  onRetry: () => void;
  onMintCode: () => void;
  onSeePlans: () => void;
  onCopy?: (text: string) => Promise<void> | void;
}

export function InviteSettingsView({
  data,
  isLoading,
  isError,
  isFree,
  isMinting,
  mintError,
  onRetry,
  onMintCode,
  onSeePlans,
  onCopy
}: InviteSettingsViewProps) {
  const [copiedField, setCopiedField] = useState<"link" | "code" | null>(null);
  const copyTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);

  useEffect(() => {
    return () => {
      if (copyTimerRef.current !== null) {
        clearTimeout(copyTimerRef.current);
      }
    };
  }, []);

  const discountLabel = formatDiscountPercent(data?.discount_percent);
  const title = discountLabel
    ? `Give a friend ${discountLabel} off. Get $10 of extra usage.`
    : "Invite a friend to Maple. Get $10 of extra usage.";
  const description = discountLabel
    ? `Your friend gets ${discountLabel} off their first month on Pro or Max. You get $10 of extra usage after their second paid month.`
    : "Share your link. You get $10 of extra usage after their second paid month.";

  // The stat cards would read 0 and $0 before an active link exists, so they stay hidden until there is something to show.
  const hasActivity =
    !!data &&
    ((data.code !== null && !data.disabled) ||
      data.joined > 0 ||
      data.pending_rewards > 0 ||
      data.rewards_earned > 0);
  const showFreeWaitingNotice =
    isFree && !!data && (!data.disabled || data.rewards_earned > 0 || data.pending_rewards > 0);

  const copyText = async (field: "link" | "code", value: string) => {
    try {
      if (onCopy) {
        await onCopy(value);
      } else {
        await navigator.clipboard.writeText(value);
      }
      setCopiedField(field);
      if (copyTimerRef.current !== null) {
        clearTimeout(copyTimerRef.current);
      }
      copyTimerRef.current = setTimeout(() => {
        setCopiedField(null);
        copyTimerRef.current = null;
      }, COPIED_RESET_MS);
    } catch {
      // Ignore clipboard failures in restricted contexts.
    }
  };

  return (
    <SettingsPage title={title} description={description}>
      {isLoading ? (
        <InviteLoadingSkeleton />
      ) : isError || !data ? (
        <div
          role="alert"
          className="flex flex-wrap items-center justify-between gap-3 rounded-xl border bg-card p-4 shadow-sm sm:p-6"
        >
          <p className="text-sm text-muted-foreground">Couldn't load your invite. Try again.</p>
          <Button type="button" variant="ghost" size="sm" onClick={onRetry}>
            Try again
          </Button>
        </div>
      ) : (
        <>
          <SettingsSection title="Your invite" className={CARD_BORDER}>
            {data.disabled ? (
              <p role="status" className="text-sm text-muted-foreground">
                Your invite link is currently disabled. <InviteTermsLink />
              </p>
            ) : data.code === null ? (
              <div className="space-y-3">
                <p className="text-sm text-muted-foreground">
                  Create your permanent invite link and code to share with friends.
                </p>
                <div>
                  <Button
                    type="button"
                    onClick={onMintCode}
                    disabled={isMinting}
                    className="w-full sm:w-auto"
                  >
                    {isMinting ? (
                      <>
                        <Loader2 className="mr-2 h-4 w-4 animate-spin" aria-hidden="true" />
                        Creating link...
                      </>
                    ) : (
                      <>
                        <Gift className="mr-2 h-4 w-4" aria-hidden="true" />
                        Create your invite link
                      </>
                    )}
                  </Button>
                </div>
                {mintError && (
                  <p role="alert" className="text-xs text-destructive">
                    {mintError}
                  </p>
                )}
                <p className="text-xs text-muted-foreground">
                  <InviteTermsLink />
                </p>
              </div>
            ) : (
              <div className="space-y-3">
                <div className="space-y-2">
                  <Label htmlFor="invite-link-input">Link</Label>
                  <div className="flex flex-col gap-2 sm:flex-row">
                    <Input
                      id="invite-link-input"
                      readOnly
                      value={`${INVITE_URL_DISPLAY_PREFIX}${data.code}`}
                      className="min-w-0 flex-1 font-mono text-xs"
                    />
                    <Button
                      type="button"
                      onClick={() => void copyText("link", `${INVITE_URL_COPY_PREFIX}${data.code}`)}
                      className="w-full shrink-0 sm:w-auto"
                    >
                      <Copy className="mr-2 h-4 w-4" aria-hidden="true" />
                      {copiedField === "link" ? "Copied" : "Copy link"}
                    </Button>
                  </div>
                </div>

                <div className="flex items-center gap-1.5 text-xs text-muted-foreground">
                  <span>Or share code</span>
                  <span className="font-mono text-sm font-medium tracking-wide text-foreground">
                    {data.code}
                  </span>
                  <Button
                    type="button"
                    variant="ghost"
                    size="icon"
                    aria-label={copiedField === "code" ? "Code copied" : "Copy code"}
                    onClick={() => void copyText("code", data.code!)}
                    className="h-7 w-7"
                  >
                    {copiedField === "code" ? (
                      <Check className="h-3.5 w-3.5" aria-hidden="true" />
                    ) : (
                      <Copy className="h-3.5 w-3.5" aria-hidden="true" />
                    )}
                  </Button>
                </div>

                <p className="text-xs text-muted-foreground">
                  Friends can also enter your code on the pricing screen. <InviteTermsLink />
                </p>
              </div>
            )}
          </SettingsSection>

          {(hasActivity || showFreeWaitingNotice) && (
            <div className="space-y-3">
              {hasActivity && (
                <div className="grid grid-cols-1 gap-3 sm:grid-cols-3">
                  <StatTile
                    label="Friends joined"
                    value={String(data.joined)}
                    sub={
                      data.joined === 0
                        ? "Share your link to get started"
                        : "Signed up with your link"
                    }
                    className={CARD_BORDER}
                  />
                  <StatTile
                    label="Friends subscribed"
                    value={String(data.pending_rewards + data.rewards_earned)}
                    sub={subscribedSub(data.pending_rewards, data.rewards_earned)}
                    className={CARD_BORDER}
                  />
                  <StatTile
                    label="Extra usage earned"
                    value={`$${data.rewards_earned * REWARD_USD}`}
                    sub={rewardsEarnedSub(data.pending_rewards, data.rewards_earned, isFree)}
                    className={CARD_BORDER}
                  />
                </div>
              )}
              {showFreeWaitingNotice && (
                <div className="flex items-start gap-2.5 rounded-lg border border-border/70 bg-muted/40 px-3.5 py-2.5 text-xs leading-relaxed text-muted-foreground">
                  <Info className="mt-0.5 h-3.5 w-3.5 shrink-0" aria-hidden="true" />
                  <p>
                    <span className="font-medium text-foreground">
                      {data.rewards_earned > 0
                        ? "Your extra usage is waiting for a paid plan."
                        : "Extra usage waits until you're on a paid plan."}
                    </span>{" "}
                    It never expires and unlocks as soon as you subscribe.{" "}
                    <button
                      type="button"
                      onClick={onSeePlans}
                      className="inline-flex items-center gap-1 font-medium text-foreground underline underline-offset-4 hover:no-underline"
                    >
                      See plans
                      <ArrowRight className="h-3 w-3" aria-hidden="true" />
                    </button>
                  </p>
                </div>
              )}
            </div>
          )}
        </>
      )}
    </SettingsPage>
  );
}

export function InviteSettings() {
  const os = useOpenSecret();
  const navigate = useNavigate();
  const queryClient = useQueryClient();
  const userId = os.auth.user?.user.id;
  const referralsEnabled = useFeatureFlag(userId, FEATURE_FLAGS.REFERRALS);
  const webSurface = isWebReferralsSurface();
  const { setBillingStatus } = useBillingState();
  const [mintError, setMintError] = useState<string | null>(null);

  useEffect(() => {
    if (!webSurface || (userId && referralsEnabled === false)) {
      void navigate({ to: "/settings", replace: true });
    }
  }, [webSurface, userId, referralsEnabled, navigate]);

  const enabled = webSurface && !!userId && referralsEnabled === true;

  const statusQuery = useQuery({
    queryKey: ["billingStatus", userId],
    queryFn: async () => {
      const status = await getBillingService().getBillingStatus();
      setBillingStatus(status);
      return status;
    },
    enabled
  });

  const referralQuery = useQuery<GetReferralResponse>({
    queryKey: [...REFERRAL_QUERY_KEY, userId],
    queryFn: () => getReferralsService().getReferral(),
    enabled
  });

  const mintMutation = useMutation<MintReferralCodeResponse>({
    networkMode: "always",
    mutationFn: () => getReferralsService().mintReferralCode(),
    onMutate: () => {
      setMintError(null);
    },
    onSuccess: (minted) => {
      queryClient.setQueryData<GetReferralResponse>([...REFERRAL_QUERY_KEY, userId], (prev) =>
        prev
          ? { ...prev, code: minted.code, disabled: minted.disabled }
          : {
              code: minted.code,
              disabled: minted.disabled,
              joined: 0,
              pending_rewards: 0,
              rewards_earned: 0,
              discount_percent: null,
              incoming_referral: null
            }
      );
      void queryClient.invalidateQueries({ queryKey: REFERRAL_QUERY_KEY });
    },
    onError: () => {
      setMintError("Couldn't create your invite link. Please try again.");
    }
  });

  if (!enabled) {
    return null;
  }

  const isFree = planGroup(statusQuery.data) === "free";

  return (
    <InviteSettingsView
      data={referralQuery.data}
      isLoading={referralQuery.isLoading}
      isError={referralQuery.isError}
      isFree={isFree}
      isMinting={mintMutation.isPending}
      mintError={mintError}
      onRetry={() => void referralQuery.refetch()}
      onMintCode={() => mintMutation.mutate()}
      onSeePlans={() => void navigate({ to: "/pricing" })}
    />
  );
}
