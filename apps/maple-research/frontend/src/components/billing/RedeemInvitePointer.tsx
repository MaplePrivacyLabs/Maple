import { Link } from "@tanstack/react-router";
import { useOpenSecret } from "@mapleai/sdk";
import { FEATURE_FLAGS } from "@/services/flags";
import { useFeatureFlag } from "@/services/useFeatureFlag";
import { isTauriMobile } from "@/utils/platform";

export function RedeemInvitePointerView({ visible }: { visible: boolean }) {
  if (!visible) {
    return null;
  }

  return (
    <p className="mt-4 text-center text-sm text-[hsl(var(--marketing-text-muted))]">
      Have an invite code instead?{" "}
      <Link
        to="/pricing"
        className="underline underline-offset-4 transition-colors hover:text-foreground"
      >
        Enter it on the pricing page.
      </Link>
    </p>
  );
}

export function RedeemInvitePointer() {
  const { auth } = useOpenSecret();
  const referralsEnabled = useFeatureFlag(auth.user?.user.id, FEATURE_FLAGS.REFERRALS);
  const visible = !isTauriMobile() && referralsEnabled === true;

  return <RedeemInvitePointerView visible={visible} />;
}
