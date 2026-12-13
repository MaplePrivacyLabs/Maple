import type { ComponentProps } from "react";
import { RecoveryCodeSettings } from "./RecoveryCodeSettings";

/** Mount with an account-specific key, just like the one-time code it contains. */
export function RecoverySettings({
  disabled,
  api,
  onLockChange
}: Pick<ComponentProps<typeof RecoveryCodeSettings>, "api" | "onLockChange"> & {
  disabled: boolean;
}) {
  return (
    <fieldset disabled={disabled} className="min-w-0">
      <RecoveryCodeSettings api={api} onLockChange={onLockChange} />
    </fieldset>
  );
}
