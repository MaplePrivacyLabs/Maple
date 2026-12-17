import { useOpenSecret } from "@mapleai/sdk";
import { initBillingService } from "@/billing/billingService";
import { initReferralsService } from "@/services/referralsService";

export function BillingServiceProvider({ children }: { children: React.ReactNode }) {
  const os = useOpenSecret();

  // Billing and referrals queries can mount during the same render pass as this
  // provider. Initialize synchronously so both services are available before
  // any route or sidebar query function runs.
  initBillingService(os);
  initReferralsService(os);

  return <>{children}</>;
}
