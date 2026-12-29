import { Link } from "@tanstack/react-router";
import { useOpenSecret } from "@mapleai/sdk";
import { Coins, CreditCard, KeyRound, Sparkles } from "lucide-react";
import { canBuyCredits } from "@/billing/appleCreditPacks";
import { hasFailedRenewal } from "@/billing/billingAccess";
import { billingPeriodDate } from "@/billing/subscriptionManagement";
import { isTeamPlan, planDisplayName, planRank } from "@/billing/plan";
import { useAppleBilling } from "@/billing/useAppleBilling";
import { Button } from "@/components/ui/button";
import { useBillingState } from "@/state/useLocalState";
import { isAndroid, isIOS, isMobile } from "@/utils/platform";
import { SettingsPage, SettingsSection } from "./SettingsPage";
import { BillingSubscriptions } from "./BillingSubscriptions";
import { ApplePurchaseRecovery } from "./ApplePurchaseRecovery";

export function BillingSettings() {
  const { billingStatus } = useBillingState();
  const apple = useAppleBilling();
  const showCreditStore = isIOS() && apple.available && canBuyCredits(billingStatus);
  const CreditIcon = showCreditStore ? Coins : KeyRound;
  const accountId = useOpenSecret().auth.user?.user.id ?? "signed-out";

  const productName = planDisplayName(billingStatus) ?? "";
  // Free and the first paid plan have somewhere to go; Team is managed by seats.
  const showUpgrade =
    !isAndroid() &&
    !hasFailedRenewal(billingStatus) &&
    !isTeamPlan(billingStatus) &&
    (planRank(billingStatus) ?? 0) < 2;

  const periodLabel =
    billingStatus?.payment_provider === "subscription_pass" ||
    billingStatus?.payment_provider === "zaprite"
      ? "Expires"
      : "Current period ends";
  const endDate = billingPeriodDate(billingStatus?.current_period_end ?? null);

  return (
    <SettingsPage title="Billing" description="Review your plan and manage subscription access.">
      <SettingsSection title="Current plan">
        <div className="flex flex-col gap-5 sm:flex-row sm:items-center sm:justify-between">
          <div>
            <div className="flex items-center gap-2">
              <CreditCard className="h-5 w-5 text-muted-foreground" />
              <p className="text-lg font-semibold">
                {billingStatus ? `${productName || "Current"} Plan` : "Loading plan..."}
              </p>
            </div>
            {hasFailedRenewal(billingStatus) && (
              <p className="mt-1.5 text-sm text-destructive">
                Your renewal payment failed. Review your subscription below to restore paid access.
              </p>
            )}
            {endDate && (
              <p className="mt-1.5 text-sm text-muted-foreground">
                {periodLabel} on {endDate}
              </p>
            )}
          </div>
          <div className="flex flex-col gap-2 sm:flex-row">
            {showUpgrade && (
              <Button asChild variant="primary">
                <Link to="/pricing">
                  <Sparkles className="mr-2 h-4 w-4" />
                  Upgrade plan
                </Link>
              </Button>
            )}
          </div>
        </div>
      </SettingsSection>

      <BillingSubscriptions key={`subscriptions:${accountId}`} status={billingStatus} />
      <ApplePurchaseRecovery key={`recovery:${accountId}:${apple.ownerKey}`} apple={apple} />

      <SettingsSection
        title={showCreditStore ? "Extra credits" : "API credits"}
        description={
          showCreditStore
            ? "Buy extra credits for chat and API usage after your plan credits run out."
            : isMobile()
              ? "View your extra credit balance and manage API access."
              : "View your extra credit balance or purchase credits for API and extended plan usage."
        }
      >
        <Button asChild variant="outline">
          <Link to="/settings/api" replace>
            <CreditIcon className="mr-2 h-4 w-4" />
            {showCreditStore ? "View balance and buy credits" : "Manage API and credits"}
          </Link>
        </Button>
      </SettingsSection>
    </SettingsPage>
  );
}
