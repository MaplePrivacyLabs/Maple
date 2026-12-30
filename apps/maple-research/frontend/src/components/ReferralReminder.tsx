import { useEffect, useRef, useState } from "react";
import { ExternalLink, Users, X } from "lucide-react";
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
      <span
        className="referral-icon mt-[3px] grid size-8 shrink-0 place-items-center rounded-lg bg-[hsl(var(--maple-primary))] text-[#321a12]"
        aria-hidden
      >
        <Users size={18} />
      </span>
      <span className="flex min-w-0 flex-col gap-1 text-left">
        <span className="flex items-center gap-1 font-semibold">
          Refer a friend <ExternalLink className="size-3 text-muted-foreground" aria-hidden />
        </span>
        <span className="text-xs text-muted-foreground">
          Get <strong className="text-foreground">$10 in extra usage</strong> after their second
          paid month.
        </span>
      </span>
    </>
  );
  const action =
    "flex min-w-0 flex-1 items-start gap-2 rounded-md p-2 text-sm font-medium hover:bg-muted";
  return (
    <div className="mx-3 mb-2 flex shrink-0 items-start rounded-xl border border-[hsl(var(--maple-primary)/0.5)] bg-card p-1">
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
        className="mt-0.5 rounded-md p-2 text-muted-foreground hover:bg-muted"
        onClick={() => setVisible(false)}
      >
        <X className="size-4" aria-hidden />
      </button>
    </div>
  );
}
