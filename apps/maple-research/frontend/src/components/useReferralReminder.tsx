import { useCallback, useState } from "react";
import { isTauriDesktop, isWebReferralsSurface } from "@/utils/platform";
import { ReferralReminder } from "./ReferralReminder";

const SEND_THRESHOLD = 3;

// Only count live, accepted sends. Loading a long transcript must never qualify.
export function useReferralReminder(userId: string | undefined, chat: string) {
  const [activity, setActivity] = useState<{ userId: string; chat: string; count: number }>();
  const onAccepted = useCallback(
    (key: string) => {
      if (!userId) return;
      setActivity((previous) => {
        if (previous?.userId !== userId || previous.chat !== key) {
          return { userId, chat: key, count: 1 };
        }
        return previous.count >= SEND_THRESHOLD
          ? previous
          : { ...previous, count: previous.count + 1 };
      });
    },
    [userId]
  );

  const eligible =
    userId &&
    activity?.userId === userId &&
    activity.chat === chat &&
    activity.count >= SEND_THRESHOLD &&
    (isWebReferralsSurface() || isTauriDesktop());
  return {
    onAccepted,
    reminder: eligible ? <ReferralReminder key={userId} userId={userId} /> : null
  };
}
