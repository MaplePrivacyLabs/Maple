import { Link } from "@tanstack/react-router";
import { X } from "lucide-react";
import { useEffect, useState } from "react";
import {
  billingPeriodDate,
  bitcoinRenewalDue,
  RENEWAL_WINDOW_MS
} from "@/billing/subscriptionManagement";
import { isTauriMobile } from "@/utils/platform";

export function BitcoinRenewalNotice({ end }: { end: number }) {
  const [dismissed, setDismissed] = useState(false);
  const [now, setNow] = useState(Date.now);

  useEffect(() => {
    if (dismissed || now >= end) return;
    // Wake at the next boundary even when the sidebar stays mounted for days.
    const boundary = bitcoinRenewalDue(end, now) ? end : end - RENEWAL_WINDOW_MS;
    const timer = setTimeout(() => setNow(Date.now()), Math.min(boundary - now, 2_147_483_647));
    return () => clearTimeout(timer);
  }, [dismissed, end, now]);

  if (dismissed || !bitcoinRenewalDue(end, now)) return null;
  return (
    <div className="mb-2 flex items-start gap-1 rounded-xl border bg-background p-3 text-sm">
      <div className="min-w-0 flex-1">
        Your plan ends on {billingPeriodDate(end / 1000)} and won’t renew automatically.
        {!isTauriMobile() && (
          <>
            {" "}
            After it expires, pay with Bitcoin to renew for a year.
            <Link to="/pricing" className="mt-1 block font-medium underline">
              View plans
            </Link>
          </>
        )}
      </div>
      <button
        type="button"
        aria-label="Dismiss renewal reminder"
        className="rounded-md p-1 hover:bg-muted"
        onClick={() => setDismissed(true)}
      >
        <X className="size-4" />
      </button>
    </div>
  );
}
