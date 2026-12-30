import { useEffect, useLayoutEffect, useRef, useState } from "react";
import { useQuery } from "@tanstack/react-query";
import { Check, Loader2 } from "lucide-react";
import {
  CREDIT_CONFIRMATION_PENDING,
  appleBillingErrorMessage,
  appleCreditRecoveryError
} from "@/billing/appleBillingLifecycle";
import { appleCreditPacks, creditOffers } from "@/billing/appleCreditPacks";
import { getBillingService } from "@/billing/billingService";
import type { AppleCreditPack, BillingStatus } from "@/billing/billingApi";
import { useAppleBilling } from "@/billing/useAppleBilling";
import { useStoreKitCatalog } from "@/billing/useAppleProducts";
import { assertChatAccountCredential } from "@/services/chatAccountCredential";
import { Button } from "@/components/ui/button";
import { Card } from "@/components/ui/card";

export function AppleCreditPacks({ userId, isGuest }: { userId: string; isGuest: boolean }) {
  const apple = useAppleBilling();
  const status = useQuery({
    queryKey: ["billingStatus", userId],
    enabled: apple.available && apple.ready,
    // ApiSettingsLayout already refreshes this same account-scoped query on entry.
    refetchOnMount: false,
    queryFn: async () => {
      assertChatAccountCredential(userId);
      const current = await getBillingService().getBillingStatus();
      assertChatAccountCredential(userId);
      return current;
    },
    retry: 1
  });
  if (!apple.available || !apple.ready || !apple.ownerKey || status.isError) return null;
  const packs = appleCreditPacks(status.data);
  if (!packs.length) return null;
  return (
    <CreditStore
      key={apple.ownerKey}
      packs={packs}
      sandboxEnabled={status.data?.ios_sandbox_credits_enabled === true}
      isGuest={isGuest}
      refresh={
        status.isFetching
          ? async () => {
              // Join the settings page's existing request only on a deliberate tap.
              // A revoked pack or plan must not reach the payment sheet.
              const latest = await status.refetch({ cancelRefetch: false });
              return latest.isSuccess ? latest.data : undefined;
            }
          : undefined
      }
    />
  );
}

function CreditStore({
  packs,
  sandboxEnabled,
  isGuest,
  refresh
}: {
  packs: AppleCreditPack[];
  sandboxEnabled: boolean;
  isGuest: boolean;
  refresh?: () => Promise<BillingStatus | undefined>;
}) {
  const catalog = useStoreKitCatalog(packs.map((pack) => pack.product_id));
  const offers = creditOffers(packs, catalog.products, sandboxEnabled);
  return (
    <AppleCreditCheckout
      catalog={catalog}
      offers={offers}
      isGuest={isGuest}
      checkOffer={
        refresh
          ? async (productId) => {
              const current = await refresh();
              return creditOffers(
                appleCreditPacks(current),
                catalog.products,
                current?.ios_sandbox_credits_enabled === true
              ).some((pack) => pack.product_id === productId);
            }
          : undefined
      }
    />
  );
}

export function AppleCreditCheckout({
  catalog,
  offers,
  isGuest,
  checkOffer
}: {
  catalog: Pick<ReturnType<typeof useStoreKitCatalog>, "loading" | "error" | "retry">;
  offers: ReturnType<typeof creditOffers>;
  isGuest: boolean;
  checkOffer?: (productId: string) => Promise<boolean>;
}) {
  const apple = useAppleBilling();
  const [selectedId, setSelectedId] = useState<string | null>(null);
  const [feedback, setFeedback] = useState<string | { pendingProduct: string } | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [purchasing, setPurchasing] = useState(false);
  const inFlight = useRef<AbortController | null>(null);
  useEffect(() => {
    if (!apple.creditRecoveryError) setError(null);
  }, [apple.creditRecoveryError]);
  // Ask to Buy returns no transaction ID. Clear the pending message on a
  // matching account confirmation without attributing a specific order to it.
  useEffect(() => {
    const pack = apple.lastCreditPurchase;
    if (!pack) return;
    setFeedback((current) =>
      current && typeof current !== "string" && current.pendingProduct === pack.product_id
        ? "Your extra credit balance has been updated."
        : current
    );
  }, [apple.lastCreditPurchase]);
  const selected =
    selectedId === null ? offers[0] : offers.find((offer) => offer.product_id === selectedId);
  // Cancel a deferred tap on navigation, a price or owner change, or a late
  // approval of an earlier order. Never cancel delivery of a paid receipt.
  useLayoutEffect(
    () => () => inFlight.current?.abort(),
    [selected?.product_id, selected?.price, apple.lastCreditPurchase, apple.creditRecoveryError]
  );
  const issue = apple.creditRecoveryError ?? error;
  const confirming = issue === CREDIT_CONFIRMATION_PENDING;
  const disabled =
    purchasing ||
    (apple.creditBusy && !apple.creditScan) ||
    !apple.ready ||
    !selected ||
    !!apple.creditRecoveryError;
  const purchase = async () => {
    if (disabled || !selected || inFlight.current) return;
    const tap = new AbortController();
    inFlight.current = tap;
    setPurchasing(true);
    setFeedback(null);
    setError(null);
    try {
      if (apple.creditScan || checkOffer) {
        const [clear, allowed] = await Promise.all([
          apple.creditScan ?? true,
          checkOffer?.(selected.product_id) ?? true
        ]);
        if (!clear || !allowed) return;
      }
      if (tap.signal.aborted) return;
      const result = await apple.purchase(selected.product_id, tap.signal);
      if (result.status === "pending") {
        setFeedback({ pendingProduct: selected.product_id });
      } else if (result.status === "reconciled") {
        setFeedback("Apple purchases checked. Your balance is shown above.");
      } else if (result.status === "success") {
        const grant = result.acknowledgement.credit_purchase;
        if (!grant || grant.product_id !== selected.product_id)
          throw new Error("unexpected_credit_purchase");
        setFeedback(
          grant.credits === 0
            ? "This purchase was refunded."
            : `${grant.credits.toLocaleString()} credits added to your account.`
        );
      }
    } catch (failure) {
      setError(appleBillingErrorMessage(failure));
    } finally {
      inFlight.current = null;
      setPurchasing(false);
    }
  };
  const retry = async () => {
    setError(null);
    try {
      await apple.retry();
      setFeedback("Apple purchases checked. Your balance is shown above.");
    } catch (failure) {
      const message = appleCreditRecoveryError(failure);
      if (message) setError(message);
      else setFeedback("Credit purchases checked. Your balance is shown above.");
    }
  };
  return (
    <Card className="space-y-4 p-4">
      <div>
        <h3 className="font-medium">Buy extra credits</h3>
        <p className="mt-1 text-sm text-muted-foreground">
          One-time purchase. Your plan stays the same.
        </p>
      </div>
      {isGuest && (
        <p className="text-sm">
          Save your Maple Account ID and password. Credits stay with this account.
        </p>
      )}
      {catalog.loading ? (
        <p role="status" className="text-sm text-muted-foreground">
          Loading App Store prices…
        </p>
      ) : offers.length ? (
        <>
          <div role="group" aria-label="Credit packs" className="space-y-2">
            {offers.map((offer) => {
              const chosen = selected?.product_id === offer.product_id;
              return (
                <button
                  key={offer.product_id}
                  type="button"
                  aria-pressed={chosen}
                  disabled={purchasing}
                  className={`flex min-h-12 w-full items-center justify-between gap-2 rounded-lg border px-3 py-2 text-left text-sm transition-colors disabled:opacity-60 ${chosen ? "border-primary bg-primary/10 font-medium" : "border-border"}`}
                  onClick={() => {
                    setSelectedId(offer.product_id);
                    setFeedback(null);
                  }}
                >
                  <span>
                    {offer.credits.toLocaleString()} credits for {offer.price}
                  </span>
                  {chosen && <Check className="h-4 w-4 shrink-0" aria-hidden />}
                </button>
              );
            })}
          </div>
          <Button
            type="button"
            variant="primary"
            className="min-h-11 w-full"
            disabled={disabled}
            onClick={() => void purchase()}
          >
            {purchasing && <Loader2 className="mr-2 h-4 w-4 animate-spin" aria-hidden />}
            {selected ? `Buy for ${selected.price}` : "Select a credit pack"}
          </Button>
        </>
      ) : (
        <div className="space-y-2">
          <p role="alert" className="text-sm">
            {catalog.error ?? "Credit packs are currently unavailable in the App Store."}
          </p>
          <Button type="button" variant="outline" onClick={catalog.retry}>
            Reload prices
          </Button>
        </div>
      )}
      {feedback && !issue && (
        <p role="status" className="text-sm">
          {typeof feedback === "string"
            ? feedback
            : "Purchase pending. If Apple approves it, credits will be added automatically."}
        </p>
      )}
      {issue && (
        <div className="space-y-2">
          <p
            role={confirming ? "status" : "alert"}
            className={confirming ? "text-sm" : "text-sm text-destructive"}
          >
            {issue}
          </p>
          <Button
            type="button"
            variant="outline"
            disabled={purchasing || apple.busy}
            onClick={() => void retry()}
          >
            Retry confirmation
          </Button>
        </div>
      )}
    </Card>
  );
}
