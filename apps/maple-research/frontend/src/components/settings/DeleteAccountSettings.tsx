import { suspendAppleBillingForAccount } from "@/billing/appleBillingLifecycle";
import { useRef, useState } from "react";
import { Link, useBlocker } from "@tanstack/react-router";
import { useQueryClient } from "@tanstack/react-query";
import { generateSecureSecret, hashSecret, useOpenSecret } from "@mapleai/sdk";
import { AlertTriangle, Loader2 } from "lucide-react";
import {
  accountDeletionBillingDescription,
  shouldWarnBeforeAccountDeletion
} from "@/billing/billingAccess";
import { getBillingService } from "@/billing/billingService";
import { clearReferralSessionState } from "@/services/referralCode";
import { getReferralsService } from "@/services/referralsService";
import { Alert, AlertDescription } from "@/components/ui/alert";
import {
  AlertDialog,
  AlertDialogCancel,
  AlertDialogContent,
  AlertDialogDescription,
  AlertDialogFooter,
  AlertDialogHeader,
  AlertDialogTitle
} from "@/components/ui/alert-dialog";
import { Button, buttonVariants } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { useSettingsNavigationLock } from "@/contexts/SettingsNavigationLockContext";
import { useChatRuntimeStore } from "@/contexts/ChatRuntimeContext";
import { useOpenAI } from "@/ai/useOpenAi";
import { beginAllChatRuntimeDeletionFence } from "@/services/chatRuntimeDeletionFence";
import { assertChatAccountCredential } from "@/services/chatAccountCredential";
import { accountDeletionBillingErrorMessage } from "@/services/accountDeletionError";
import {
  cancelChatResponseForHistoryDeletion,
  quiesceChatRuntimeRunsForHistoryDeletion,
  settleChatRuntimeAfterHistoryCancellation
} from "@/services/chatHistoryDeletionQuiescence";
import { useBillingState } from "@/state/useLocalState";
import { SettingsPage, SettingsSection } from "./SettingsPage";

export function DeleteAccountSettings() {
  const os = useOpenSecret();
  const openai = useOpenAI();
  const queryClient = useQueryClient();
  const { billingStatus } = useBillingState();
  const runtimeStore = useChatRuntimeStore<unknown, unknown>();
  const [step, setStep] = useState<"request" | "confirm">("request");
  const [confirmationCode, setConfirmationCode] = useState("");
  const [secret, setSecret] = useState("");
  const [confirmText, setConfirmText] = useState("");
  const [isLoading, setIsLoading] = useState(false);
  const [isAccountDeleted, setIsAccountDeleted] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [showPaidPlanWarning, setShowPaidPlanWarning] = useState(false);
  const allowProgrammaticUnloadRef = useRef(false);
  const paidPlanWarningAcknowledgedRef = useRef(false);
  const isNavigationLocked = isLoading || isAccountDeleted;

  useBlocker({
    shouldBlockFn: () => isNavigationLocked,
    disabled: !isNavigationLocked,
    enableBeforeUnload: () => isNavigationLocked && !allowProgrammaticUnloadRef.current
  });
  useSettingsNavigationLock(isNavigationLocked);

  const handleRequestDeletion = async () => {
    if (confirmText !== "DELETE") {
      setError("Please type DELETE to confirm.");
      return;
    }

    setIsLoading(true);
    setError(null);
    try {
      const expectedUserId = os.auth.user?.user.id;
      assertChatAccountCredential(expectedUserId);
      const generatedSecret = generateSecureSecret();
      const hashedSecret = await hashSecret(generatedSecret);
      assertChatAccountCredential(expectedUserId);
      await os.requestAccountDeletion(hashedSecret);
      setSecret(generatedSecret);
      setStep("confirm");
    } catch (requestError) {
      console.error(requestError);
      setError("Failed to request account deletion. Please try again.");
    } finally {
      setIsLoading(false);
    }
  };

  const handleConfirmDeletion = async () => {
    setIsLoading(true);
    setError(null);
    const releaseChatFence = beginAllChatRuntimeDeletionFence(runtimeStore);
    let releaseAppleBilling = () => {};
    let deletionConfirmed = isAccountDeleted;
    let proxyReset = false;
    const userId = os.auth.user?.user.id;

    try {
      assertChatAccountCredential(userId);
      releaseAppleBilling = suspendAppleBillingForAccount(userId);
      await quiesceChatRuntimeRunsForHistoryDeletion({
        store: runtimeStore,
        responseOwnershipClient: openai,
        cancelResponse: (responseId) => cancelChatResponseForHistoryDeletion(openai, responseId),
        settleCancelledRun: (key, runToken) =>
          settleChatRuntimeAfterHistoryCancellation(runtimeStore, key, runToken)
      });

      // Proxy credential reset is required before remote deletion so a crash
      // cannot leave a deleted account's key on disk.
      const { proxyService } = await import("@/services/proxyService");
      await proxyService.stopAndResetProxy();
      proxyReset = true;

      if (!deletionConfirmed) {
        assertChatAccountCredential(userId);
        await os.confirmAccountDeletion(confirmationCode, secret);
        deletionConfirmed = true;
        setIsAccountDeleted(true);
      }

      // The remote account no longer owns any renderable client state. Clear
      // queued messages and attachment resources before credential cleanup,
      // which can fail independently during a cross-tab account transition.
      runtimeStore.clearAll();

      try {
        getBillingService().clearToken();
      } catch (clearError) {
        console.error("Error clearing billing token:", clearError);
        sessionStorage.removeItem("maple_billing_token");
      }
      try {
        getReferralsService().clearToken();
      } catch (clearError) {
        console.error("Error clearing referrals token:", clearError);
      }

      await os.signOut();
      clearReferralSessionState(userId);
      queryClient.clear();
      allowProgrammaticUnloadRef.current = true;
      window.location.href = "/";
    } catch (confirmError) {
      console.error("Account deletion confirmation or local cleanup failed.");
      // If remote deletion did not happen, the account stays usable after this attempt.
      if (!deletionConfirmed) releaseChatFence();
      setError(
        deletionConfirmed
          ? "Your account data was deleted, but Maple could not finish resetting local credentials or signing out. Please retry."
          : !proxyReset
            ? "Maple could not finish local cleanup before deleting your account. Your account was not deleted; please retry."
            : (accountDeletionBillingErrorMessage(confirmError) ??
              "Account deletion was not confirmed. Verify the code and retry if you still want to delete your account.")
      );
      setIsLoading(false);
    } finally {
      // Keep purchases fenced if remote deletion succeeded but sign-out failed.
      if (!deletionConfirmed) releaseAppleBilling();
    }
  };

  const handleDeleteAccountClick = () => {
    if (step !== "request") {
      void handleConfirmDeletion();
      return;
    }

    // Explain billing consequences without requiring paid time to expire first.
    if (!paidPlanWarningAcknowledgedRef.current && shouldWarnBeforeAccountDeletion(billingStatus)) {
      setShowPaidPlanWarning(true);
      return;
    }

    void handleRequestDeletion();
  };

  const handleContinueDeletion = () => {
    paidPlanWarningAcknowledgedRef.current = true;
    setShowPaidPlanWarning(false);
    void handleRequestDeletion();
  };

  return (
    <SettingsPage
      title={step === "request" ? "Delete account" : "Confirm account deletion"}
      description={
        step === "request"
          ? "Permanently remove your Maple account and all associated data."
          : "Complete the deletion request using the code sent to your email. Submitting it clears local proxy credentials before the final account deletion request, even if the code is rejected."
      }
    >
      <SettingsSection tone="danger">
        <div className="space-y-5">
          <Alert variant="destructive">
            <AlertTriangle className="h-4 w-4" />
            <AlertDescription>
              This action cannot be undone. You will lose access to paid features, chat history, and
              settings.
            </AlertDescription>
          </Alert>

          {error && (
            <Alert variant="destructive">
              <AlertDescription>{error}</AlertDescription>
            </Alert>
          )}

          {step === "request" ? (
            <div className="grid gap-2">
              <Label htmlFor="settings-delete-confirmation">Type DELETE to confirm</Label>
              <Input
                id="settings-delete-confirmation"
                value={confirmText}
                onChange={(event) => setConfirmText(event.target.value)}
                autoComplete="off"
              />
            </div>
          ) : (
            <div className="grid gap-2">
              <Label htmlFor="settings-deletion-code">Confirmation code</Label>
              <Input
                id="settings-deletion-code"
                value={confirmationCode}
                onChange={(event) => setConfirmationCode(event.target.value)}
                placeholder="Enter code from email"
                autoComplete="one-time-code"
              />
            </div>
          )}

          <div className="flex flex-col-reverse gap-2 sm:flex-row sm:justify-end">
            {isNavigationLocked ? (
              <Button type="button" variant="outline" disabled>
                Cancel
              </Button>
            ) : (
              <Button asChild variant="outline">
                <Link to="/settings/account" replace>
                  Cancel
                </Link>
              </Button>
            )}
            <Button
              type="button"
              variant="destructive"
              onClick={handleDeleteAccountClick}
              disabled={
                isLoading ||
                (step === "request"
                  ? confirmText !== "DELETE"
                  : !isAccountDeleted && !confirmationCode.trim())
              }
            >
              {isLoading && <Loader2 className="mr-2 h-4 w-4 animate-spin" />}
              {isLoading
                ? "Processing..."
                : isAccountDeleted
                  ? "Finish cleanup"
                  : step === "request"
                    ? "Delete account"
                    : "Confirm deletion"}
            </Button>
          </div>
        </div>
      </SettingsSection>

      <AlertDialog open={showPaidPlanWarning} onOpenChange={setShowPaidPlanWarning}>
        <AlertDialogContent>
          <AlertDialogHeader>
            <AlertDialogTitle>Before you delete your account</AlertDialogTitle>
            <AlertDialogDescription>
              {accountDeletionBillingDescription(billingStatus)}
            </AlertDialogDescription>
          </AlertDialogHeader>
          <AlertDialogFooter>
            <Button type="button" variant="outline" onClick={handleContinueDeletion}>
              Continue deletion
            </Button>
            <AlertDialogCancel className={buttonVariants()}>Cancel</AlertDialogCancel>
          </AlertDialogFooter>
        </AlertDialogContent>
      </AlertDialog>
    </SettingsPage>
  );
}
