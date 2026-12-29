import { useEffect, useRef, useState } from "react";
import { ExternalLink, Gift, X } from "lucide-react";
import { billingPortalReturnOrigin } from "@/billing/returnOrigin";
import { FEATURE_FLAGS } from "@/services/flags";
import { useFeatureFlag } from "@/services/useFeatureFlag";
import { openExternalUrl } from "@/utils/openUrl";
import { isTauriDesktop } from "@/utils/platform";

export function ReferralReminder({ userId }: { userId: string }) {
  const enabled = useFeatureFlag(userId, FEATURE_FLAGS.REFERRALS);
  const desktop = isTauriDesktop();
  return enabled === true ? <ReferralCard userId={userId} desktop={desktop} /> : null;
}

function ReferralCard({ userId, desktop }: { userId: string; desktop: boolean }) {
  const [visible, setVisible] = useState(false);
  const checked = useRef(false);
  useEffect(() => {
    function show() {
      if (typeof document !== "undefined" && document.hidden) return;
      if (checked.current) return;
      checked.current = true;
      const key = `maple:referral-reminder:${userId}`;
      try {
        if (localStorage.getItem(key)) return;
        localStorage.setItem(key, "1");
        setVisible(true);
      } catch {
        // Skip optional reminders when we can't remember showing them.
      }
    }
    if (typeof document !== "undefined" && document.hidden) {
      document.addEventListener("visibilitychange", show);
      return () => document.removeEventListener("visibilitychange", show);
    }
    show();
  }, [userId]);

  if (!visible) return null;
  const content = (
    <>
      <Gift className="size-4 shrink-0" aria-hidden />
      Refer a friend
      <ExternalLink className="size-3" aria-hidden />
    </>
  );
  const action =
    "flex min-w-0 flex-1 items-center gap-2 rounded-md p-2 text-sm font-medium hover:bg-muted";
  return (
    <div className="mx-3 mb-2 flex shrink-0 items-center rounded-xl border bg-card p-1">
      {desktop ? (
        <button
          type="button"
          className={action}
          onClick={() => {
            setVisible(false);
            void openExternalUrl(`${billingPortalReturnOrigin()}/settings/invite`);
          }}
        >
          {content}
        </button>
      ) : (
        <a
          className={action}
          href="/settings/invite"
          target="_blank"
          rel="noopener noreferrer"
          onClick={() => setVisible(false)}
        >
          {content}
        </a>
      )}
      <button
        type="button"
        aria-label="Dismiss referral reminder"
        className="rounded-md p-2 text-muted-foreground hover:bg-muted"
        onClick={() => setVisible(false)}
      >
        <X className="size-4" aria-hidden />
      </button>
    </div>
  );
}
