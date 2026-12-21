import { useMemo, useState } from "react";
import { useQueryClient } from "@tanstack/react-query";
import { Link, useBlocker } from "@tanstack/react-router";
import { useOpenSecret } from "@mapleai/sdk";
import {
  AlertCircle,
  Calendar,
  Clock,
  KeyRound,
  Loader2,
  PauseCircle,
  Plus,
  SlidersHorizontal,
  Trash2
} from "lucide-react";
import {
  DEFAULT_CREDITS_PER_USD,
  formatCreditsAsUsdInput,
  formatUsdFromCredits,
  parseUsdInputToCredits,
  type ApiKeyBillingItem
} from "@/billing/apiKeyBillingApi";
import { getBillingService } from "@/billing/billingService";
import { Alert, AlertDescription } from "@/components/ui/alert";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { useSettingsNavigationLock } from "@/contexts/SettingsNavigationLockContext";
import { SettingsSection } from "../SettingsPage";
import { useApiKeyBilling, useApiKeys } from "./useApiKeys";

const API_KEY_DATE_FORMATTER = new Intl.DateTimeFormat("en-US", {
  month: "short",
  day: "numeric",
  year: "numeric",
  hour: "2-digit",
  minute: "2-digit"
});

function formatDate(dateString: string) {
  return API_KEY_DATE_FORMATTER.format(new Date(dateString));
}

function formatCredits(credits: number) {
  return Math.max(0, Math.round(credits)).toLocaleString("en-US");
}

function capStatusBadge(item: ApiKeyBillingItem | undefined) {
  if (!item) {
    return { label: "Uncapped", tone: "neutral" as const };
  }
  const hasCaps = item.caps.total_credits !== null || item.caps.monthly_credits !== null;
  if (!hasCaps) {
    return { label: "Uncapped", tone: "neutral" as const };
  }
  if (item.cap_exceeded_reason === "api_key_paused") {
    return { label: "Paused", tone: "danger" as const };
  }
  if (item.cap_exceeded_reason !== null) {
    return { label: "Cap reached", tone: "danger" as const };
  }
  return { label: "Capped", tone: "active" as const };
}

function CapProgressBar({
  label,
  usedCredits,
  capCredits,
  creditsPerUsd
}: {
  label: string;
  usedCredits: number;
  capCredits: number;
  creditsPerUsd: number;
}) {
  const pct = capCredits === 0 ? 100 : Math.min(100, Math.round((usedCredits / capCredits) * 100));
  const exceeded = usedCredits >= capCredits;
  return (
    <div className="space-y-1">
      <div className="flex items-center justify-between gap-2 text-xs">
        <span className="text-muted-foreground">{label}</span>
        <span className="tabular-nums text-foreground">
          {formatUsdFromCredits(usedCredits, creditsPerUsd)} /{" "}
          {formatUsdFromCredits(capCredits, creditsPerUsd)}
          <span className="ml-1 text-muted-foreground">
            ({formatCredits(usedCredits)} / {formatCredits(capCredits)} credits)
          </span>
        </span>
      </div>
      <div className="h-1.5 w-full overflow-hidden rounded-full bg-muted">
        <div
          className={
            exceeded
              ? "h-full rounded-full bg-destructive"
              : pct >= 80
                ? "h-full rounded-full bg-maple-warning"
                : "h-full rounded-full bg-primary"
          }
          style={{ width: `${pct}%` }}
        />
      </div>
    </div>
  );
}

export function ApiKeysSettings() {
  const { deleteApiKey } = useOpenSecret();
  const queryClient = useQueryClient();
  const { data: apiKeys, isLoading, error, refetch } = useApiKeys();
  const billingQuery = useApiKeyBilling();
  const [pendingDelete, setPendingDelete] = useState<string | null>(null);
  const [isDeleting, setIsDeleting] = useState(false);
  const [deleteError, setDeleteError] = useState<string | null>(null);

  const [editingKeyId, setEditingKeyId] = useState<string | null>(null);
  const [totalCapInput, setTotalCapInput] = useState("");
  const [monthlyCapInput, setMonthlyCapInput] = useState("");
  const [isSavingCaps, setIsSavingCaps] = useState(false);
  const [capsError, setCapsError] = useState<string | null>(null);

  const creditsPerUsd = billingQuery.data?.credits_per_usd ?? DEFAULT_CREDITS_PER_USD;

  const billingById = useMemo(() => {
    const map = new Map<string, ApiKeyBillingItem>();
    for (const item of billingQuery.data?.api_keys ?? []) {
      map.set(item.api_key_id, item);
    }
    return map;
  }, [billingQuery.data]);

  const busy = isDeleting || isSavingCaps;
  useBlocker({
    shouldBlockFn: () => busy,
    disabled: !busy,
    enableBeforeUnload: busy
  });
  useSettingsNavigationLock(busy);

  const handleDelete = async () => {
    if (!pendingDelete) return;
    const deletedPublicId = apiKeys?.find((k) => k.name === pendingDelete)?.public_id;

    setIsDeleting(true);
    setDeleteError(null);
    try {
      await deleteApiKey(pendingDelete);
      if (deletedPublicId) {
        // Best-effort cleanup so revoked keys don't occupy billing cap-config slots;
        // historical spend rollups remain retained.
        await getBillingService()
          .deleteApiKeyCaps(deletedPublicId)
          .catch(() => undefined);
      }
      await Promise.all([
        refetch(),
        queryClient.invalidateQueries({ queryKey: ["apiKeys"] }),
        billingQuery.refetch()
      ]);
      if (deletedPublicId && editingKeyId === deletedPublicId) {
        setEditingKeyId(null);
        setCapsError(null);
      }
      setPendingDelete(null);
    } catch (deleteFailure) {
      console.error("Failed to delete API key:", deleteFailure);
      setDeleteError("Failed to delete this API key. Please try again.");
    } finally {
      setIsDeleting(false);
    }
  };

  const openLimitsEditor = (publicId: string, item: ApiKeyBillingItem | undefined) => {
    if (!billingQuery.isSuccess) return;
    setEditingKeyId(publicId);
    setPendingDelete(null);
    setTotalCapInput(formatCreditsAsUsdInput(item?.caps.total_credits ?? null, creditsPerUsd));
    setMonthlyCapInput(formatCreditsAsUsdInput(item?.caps.monthly_credits ?? null, creditsPerUsd));
    setCapsError(null);
  };

  const handleSaveCaps = async (
    publicId: string,
    override?: { total_credits: number | null; monthly_credits: number | null }
  ) => {
    let payload = override;
    if (!payload) {
      const totalParsed = parseUsdInputToCredits(totalCapInput, creditsPerUsd);
      if (!totalParsed.ok) {
        setCapsError(`Total cap: ${totalParsed.error}`);
        return;
      }
      const monthlyParsed = parseUsdInputToCredits(monthlyCapInput, creditsPerUsd);
      if (!monthlyParsed.ok) {
        setCapsError(`Monthly cap: ${monthlyParsed.error}`);
        return;
      }
      payload = {
        total_credits: totalParsed.credits,
        monthly_credits: monthlyParsed.credits
      };
    }

    setIsSavingCaps(true);
    setCapsError(null);
    try {
      if (payload.total_credits === null && payload.monthly_credits === null) {
        await getBillingService().deleteApiKeyCaps(publicId);
      } else {
        await getBillingService().updateApiKeyCaps(publicId, payload);
      }
      await billingQuery.refetch();
      setEditingKeyId(null);
    } catch (saveFailure) {
      console.error("Failed to update API key limits:", saveFailure);
      setCapsError(
        saveFailure instanceof Error
          ? saveFailure.message
          : "Failed to save spend limits. Please try again."
      );
    } finally {
      setIsSavingCaps(false);
    }
  };

  return (
    <SettingsSection
      title="API keys"
      description="Create and revoke keys for programmatic access to Maple, monitor per-key spend, and set optional spend limits."
    >
      <div className="space-y-4">
        <Button asChild size="sm">
          <Link to="/settings/api/keys/new">
            <Plus className="mr-2 h-4 w-4" />
            Create new API key
          </Link>
        </Button>

        {billingQuery.isError && (
          <Alert>
            <AlertCircle className="h-4 w-4" />
            <AlertDescription className="flex flex-wrap items-center justify-between gap-2">
              <span>Could not load per-key spend and limits right now.</span>
              <Button
                type="button"
                variant="outline"
                size="sm"
                onClick={() => void billingQuery.refetch()}
              >
                Retry
              </Button>
            </AlertDescription>
          </Alert>
        )}

        {isLoading && (
          <div className="flex items-center gap-2 py-6 text-sm text-muted-foreground">
            <Loader2 className="h-4 w-4 animate-spin" />
            Loading API keys...
          </div>
        )}

        {error && (
          <Alert variant="destructive">
            <AlertCircle className="h-4 w-4" />
            <AlertDescription>Failed to load API keys. Please try again.</AlertDescription>
          </Alert>
        )}

        {!isLoading && !error && apiKeys?.length === 0 && (
          <div className="rounded-lg border border-dashed p-6 text-center">
            <KeyRound className="mx-auto h-5 w-5 text-muted-foreground" />
            <p className="mt-2 text-sm font-medium">No API keys yet</p>
            <p className="mt-1 text-xs text-muted-foreground">
              Create a key when you are ready to connect an application or workflow.
            </p>
          </div>
        )}

        {!!apiKeys?.length && (
          <div className="divide-y rounded-lg border border-border/70">
            {apiKeys.map((apiKey) => {
              const isConfirmingDelete = pendingDelete === apiKey.name;
              const billing = apiKey.public_id ? billingById.get(apiKey.public_id) : undefined;
              const isEditingLimits = Boolean(
                apiKey.public_id && editingKeyId === apiKey.public_id
              );
              const badge = capStatusBadge(billing);
              const monthlySpend = billing?.spend.monthly_credits ?? 0;
              const totalSpend = billing?.spend.total_credits ?? 0;

              return (
                <div key={apiKey.public_id ?? apiKey.name} className="space-y-3 p-3 sm:p-4">
                  <div className="flex min-w-0 items-start justify-between gap-3">
                    <div className="min-w-0 flex-1 space-y-1">
                      <div className="flex flex-wrap items-center gap-2">
                        <p className="truncate text-sm font-medium">{apiKey.name}</p>
                        {apiKey.public_id && !billingQuery.isError && !billingQuery.isPending && (
                          <span
                            className={
                              badge.tone === "danger"
                                ? "rounded-full bg-destructive/15 px-2 py-0.5 text-[11px] font-medium text-destructive"
                                : badge.tone === "active"
                                  ? "rounded-full bg-primary/15 px-2 py-0.5 text-[11px] font-medium text-primary"
                                  : "rounded-full bg-muted px-2 py-0.5 text-[11px] font-medium text-muted-foreground"
                            }
                          >
                            {badge.label}
                          </span>
                        )}
                      </div>

                      <div className="flex flex-wrap items-center gap-x-3 gap-y-1 text-xs text-muted-foreground">
                        <span className="inline-flex items-center gap-1">
                          <Calendar className="h-3 w-3" />
                          Created {formatDate(apiKey.created_at)}
                        </span>
                        {apiKey.public_id && !billingQuery.isError && !billingQuery.isPending && (
                          <span className="inline-flex items-center gap-1">
                            <Clock className="h-3 w-3" />
                            {billing?.last_used_at
                              ? `Last used ${formatDate(billing.last_used_at)}`
                              : "No billed use yet"}
                          </span>
                        )}
                      </div>

                      {apiKey.public_id && !billingQuery.isError && !billingQuery.isPending && (
                        <p className="text-xs tabular-nums text-muted-foreground">
                          <span className="font-medium text-foreground">
                            {formatUsdFromCredits(monthlySpend, creditsPerUsd)}
                          </span>{" "}
                          ({formatCredits(monthlySpend)} credits) this month ·{" "}
                          <span className="font-medium text-foreground">
                            {formatUsdFromCredits(totalSpend, creditsPerUsd)}
                          </span>{" "}
                          ({formatCredits(totalSpend)} credits) total
                        </p>
                      )}
                    </div>

                    {!isConfirmingDelete && (
                      <div className="flex shrink-0 items-center gap-1">
                        {apiKey.public_id && (
                          <Button
                            type="button"
                            variant="outline"
                            size="sm"
                            className="h-8 gap-1.5 text-xs"
                            disabled={!billingQuery.isSuccess || isSavingCaps}
                            onClick={() =>
                              isEditingLimits
                                ? setEditingKeyId(null)
                                : openLimitsEditor(apiKey.public_id!, billing)
                            }
                            aria-label={`Edit limits for ${apiKey.name}`}
                          >
                            <SlidersHorizontal className="h-3.5 w-3.5" />
                            Limits
                          </Button>
                        )}
                        <Button
                          type="button"
                          variant="ghost"
                          size="icon"
                          className="h-8 w-8 text-muted-foreground hover:text-destructive"
                          disabled={isSavingCaps}
                          onClick={() => {
                            setPendingDelete(apiKey.name);
                            setEditingKeyId(null);
                            setDeleteError(null);
                          }}
                          aria-label={`Delete API key ${apiKey.name}`}
                        >
                          <Trash2 className="h-4 w-4" />
                        </Button>
                      </div>
                    )}
                  </div>

                  {billing &&
                    (billing.caps.monthly_credits !== null ||
                      billing.caps.total_credits !== null) && (
                      <div className="space-y-2 pt-0.5">
                        {billing.caps.monthly_credits !== null && (
                          <CapProgressBar
                            label="Monthly cap (UTC)"
                            usedCredits={monthlySpend}
                            capCredits={billing.caps.monthly_credits}
                            creditsPerUsd={creditsPerUsd}
                          />
                        )}
                        {billing.caps.total_credits !== null && (
                          <CapProgressBar
                            label="Total cap"
                            usedCredits={totalSpend}
                            capCredits={billing.caps.total_credits}
                            creditsPerUsd={creditsPerUsd}
                          />
                        )}
                      </div>
                    )}

                  {isEditingLimits && apiKey.public_id && (
                    <div className="space-y-3 rounded-lg border border-border bg-muted/20 p-3">
                      <div className="grid gap-3 sm:grid-cols-2">
                        <div className="grid gap-1">
                          <Label htmlFor={`cap-total-${apiKey.public_id}`} className="text-xs">
                            Total cap (USD)
                          </Label>
                          <div className="relative">
                            <span className="pointer-events-none absolute left-3 top-1/2 -translate-y-1/2 text-sm text-muted-foreground">
                              $
                            </span>
                            <Input
                              id={`cap-total-${apiKey.public_id}`}
                              inputMode="decimal"
                              value={totalCapInput}
                              onChange={(event) => {
                                setTotalCapInput(event.target.value);
                                setCapsError(null);
                              }}
                              placeholder="Uncapped"
                              className="h-8 pl-7 text-sm"
                              disabled={isSavingCaps}
                            />
                          </div>
                        </div>
                        <div className="grid gap-1">
                          <Label htmlFor={`cap-monthly-${apiKey.public_id}`} className="text-xs">
                            Monthly cap (USD, resets 1st UTC)
                          </Label>
                          <div className="relative">
                            <span className="pointer-events-none absolute left-3 top-1/2 -translate-y-1/2 text-sm text-muted-foreground">
                              $
                            </span>
                            <Input
                              id={`cap-monthly-${apiKey.public_id}`}
                              inputMode="decimal"
                              value={monthlyCapInput}
                              onChange={(event) => {
                                setMonthlyCapInput(event.target.value);
                                setCapsError(null);
                              }}
                              placeholder="Uncapped"
                              className="h-8 pl-7 text-sm"
                              disabled={isSavingCaps}
                            />
                          </div>
                        </div>
                      </div>

                      <p className="text-[11px] leading-relaxed text-muted-foreground">
                        Leave blank for uncapped ($1.00 = 1,000 credits). Set to $0 to pause this
                        key immediately. Usage settles asynchronously.
                      </p>

                      {capsError && <p className="text-xs text-destructive">{capsError}</p>}

                      <div className="flex flex-wrap items-center justify-between gap-2">
                        <div className="flex flex-wrap items-center gap-2">
                          <Button
                            type="button"
                            variant="outline"
                            size="sm"
                            onClick={() =>
                              void handleSaveCaps(apiKey.public_id!, {
                                total_credits: 0,
                                monthly_credits: billing?.caps.monthly_credits ?? null
                              })
                            }
                            disabled={isSavingCaps}
                          >
                            <PauseCircle className="mr-1.5 h-3.5 w-3.5" />
                            Pause ($0)
                          </Button>
                          {Boolean(
                            billing &&
                            (billing.caps.total_credits !== null ||
                              billing.caps.monthly_credits !== null)
                          ) && (
                            <Button
                              type="button"
                              variant="ghost"
                              size="sm"
                              onClick={() =>
                                void handleSaveCaps(apiKey.public_id!, {
                                  total_credits: null,
                                  monthly_credits: null
                                })
                              }
                              disabled={isSavingCaps}
                            >
                              Remove limits
                            </Button>
                          )}
                        </div>
                        <div className="flex items-center gap-2">
                          <Button
                            type="button"
                            variant="outline"
                            size="sm"
                            onClick={() => {
                              setEditingKeyId(null);
                              setCapsError(null);
                            }}
                            disabled={isSavingCaps}
                          >
                            Cancel
                          </Button>
                          <Button
                            type="button"
                            size="sm"
                            onClick={() => void handleSaveCaps(apiKey.public_id!)}
                            disabled={isSavingCaps}
                          >
                            {isSavingCaps && (
                              <Loader2 className="mr-1.5 h-3.5 w-3.5 animate-spin" />
                            )}
                            Save limits
                          </Button>
                        </div>
                      </div>
                    </div>
                  )}

                  {isConfirmingDelete && (
                    <div className="rounded-lg border border-destructive/35 bg-destructive/5 p-3">
                      <p className="text-sm font-medium text-destructive">Delete this API key?</p>
                      <p className="mt-1 text-xs leading-relaxed text-muted-foreground">
                        Applications using this key will stop working immediately. Historical usage
                        remains on your Usage page.
                      </p>
                      {deleteError && (
                        <p className="mt-2 text-xs text-destructive">{deleteError}</p>
                      )}
                      <div className="mt-3 flex flex-col-reverse gap-2 sm:flex-row sm:justify-end">
                        <Button
                          type="button"
                          variant="outline"
                          size="sm"
                          onClick={() => {
                            setPendingDelete(null);
                            setDeleteError(null);
                          }}
                          disabled={isDeleting}
                        >
                          Cancel
                        </Button>
                        <Button
                          type="button"
                          variant="destructive"
                          size="sm"
                          onClick={handleDelete}
                          disabled={isDeleting}
                        >
                          {isDeleting && <Loader2 className="mr-2 h-4 w-4 animate-spin" />}
                          {isDeleting ? "Deleting..." : "Delete key"}
                        </Button>
                      </div>
                    </div>
                  )}
                </div>
              );
            })}
          </div>
        )}

        <div className="space-y-1.5 text-xs text-muted-foreground">
          <p>API keys allow you to integrate Maple into applications and workflows.</p>
          <p>
            Keep keys secure and never share them publicly. Spend limits are enforced per key in
            addition to your overall account balance.
          </p>
        </div>
      </div>
    </SettingsSection>
  );
}
