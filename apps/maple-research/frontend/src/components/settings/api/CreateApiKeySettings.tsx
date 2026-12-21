import { useState } from "react";
import { useBlocker, useNavigate } from "@tanstack/react-router";
import { useQueryClient } from "@tanstack/react-query";
import { useOpenSecret } from "@mapleai/sdk";
import {
  AlertCircle,
  CheckCircle,
  ChevronDown,
  ChevronRight,
  Copy,
  Loader2,
  SlidersHorizontal
} from "lucide-react";
import {
  DEFAULT_CREDITS_PER_USD,
  parseUsdInputToCredits,
  type UpdateApiKeyCapsRequest
} from "@/billing/apiKeyBillingApi";
import { getBillingService } from "@/billing/billingService";
import { Alert, AlertDescription } from "@/components/ui/alert";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { useSettingsNavigationLock } from "@/contexts/SettingsNavigationLockContext";
import { SettingsSection } from "../SettingsPage";

function formatCreditHint(raw: string): { text: string; isError: boolean } {
  const parsed = parseUsdInputToCredits(raw, DEFAULT_CREDITS_PER_USD);
  if (!parsed.ok) {
    return { text: parsed.error, isError: true };
  }
  if (parsed.credits === null) {
    return { text: "Uncapped", isError: false };
  }
  if (parsed.credits === 0) {
    return { text: "0 credits — key will start paused", isError: false };
  }
  return {
    text: `${parsed.credits.toLocaleString("en-US")} credits`,
    isError: false
  };
}

export function CreateApiKeySettings() {
  const { createApiKey } = useOpenSecret();
  const queryClient = useQueryClient();
  const navigate = useNavigate();
  const [keyName, setKeyName] = useState("");
  const [showLimits, setShowLimits] = useState(false);
  const [totalCapInput, setTotalCapInput] = useState("");
  const [monthlyCapInput, setMonthlyCapInput] = useState("");
  const [createdKey, setCreatedKey] = useState<string | null>(null);
  const [createdPublicId, setCreatedPublicId] = useState<string | null>(null);
  const [pendingCaps, setPendingCaps] = useState<UpdateApiKeyCapsRequest | null>(null);
  const [capsError, setCapsError] = useState<string | null>(null);
  const [isSavingCaps, setIsSavingCaps] = useState(false);
  const [isCreating, setIsCreating] = useState(false);
  const [copied, setCopied] = useState(false);
  const [error, setError] = useState<string | null>(null);

  useBlocker({
    shouldBlockFn: () => isCreating || isSavingCaps || createdKey !== null,
    disabled: !isCreating && !isSavingCaps && createdKey === null,
    enableBeforeUnload: isCreating || isSavingCaps || createdKey !== null
  });
  useSettingsNavigationLock(isCreating || isSavingCaps || createdKey !== null);

  const totalHint = formatCreditHint(totalCapInput);
  const monthlyHint = formatCreditHint(monthlyCapInput);

  const handleCreate = async () => {
    const trimmedName = keyName.trim();

    if (!trimmedName) {
      setError("Please enter a name for your API key");
      return;
    }

    if (trimmedName.length > 100) {
      setError("API key name must be 100 characters or less");
      return;
    }

    const totalParsed = parseUsdInputToCredits(totalCapInput, DEFAULT_CREDITS_PER_USD);
    if (!totalParsed.ok) {
      setError(`Total cap: ${totalParsed.error}`);
      return;
    }
    const monthlyParsed = parseUsdInputToCredits(monthlyCapInput, DEFAULT_CREDITS_PER_USD);
    if (!monthlyParsed.ok) {
      setError(`Monthly cap: ${monthlyParsed.error}`);
      return;
    }

    const requestedCaps: UpdateApiKeyCapsRequest | null =
      totalParsed.credits !== null || monthlyParsed.credits !== null
        ? {
            total_credits: totalParsed.credits,
            monthly_credits: monthlyParsed.credits
          }
        : null;

    setIsCreating(true);
    setError(null);
    setCapsError(null);
    try {
      const response = await createApiKey(trimmedName);

      // Save requested caps before revealing the one-time secret so the user
      // cannot copy/dismiss the key while cap persistence is still in flight.
      if (requestedCaps) {
        if (!response.public_id) {
          setPendingCaps(requestedCaps);
          setCapsError(
            "Your key was created, but this server version does not support spend limits yet."
          );
        } else {
          setIsSavingCaps(true);
          try {
            await getBillingService().updateApiKeyCaps(response.public_id, requestedCaps);
            setPendingCaps(null);
          } catch (capFailure) {
            console.error("Failed to save API key spend limits:", capFailure);
            setPendingCaps(requestedCaps);
            const detail =
              capFailure instanceof Error && capFailure.message ? ` ${capFailure.message}` : "";
            setCapsError(
              `Your API key was created, but its spend limits could not be saved.${detail} Retry saving limits before using this key.`
            );
          } finally {
            setIsSavingCaps(false);
          }
        }
      }

      setCreatedPublicId(response.public_id ?? null);
      setCreatedKey(response.key);
    } catch (createFailure) {
      console.error("Failed to create API key:", createFailure);
      const apiError = createFailure as { status?: number; message?: string };
      if (apiError.status === 409 || apiError.message?.toLowerCase().includes("conflict")) {
        setError(`An API key named "${trimmedName}" already exists. Choose a different name.`);
      } else if (apiError.status === 400 || apiError.message?.toLowerCase().includes("invalid")) {
        setError(
          "Invalid API key name. Use only letters, numbers, spaces, hyphens, and underscores."
        );
      } else if (
        apiError.status === 401 ||
        apiError.message?.toLowerCase().includes("unauthorized")
      ) {
        setError("You are not authorized to create API keys. Check your subscription plan.");
      } else if (apiError.status === 429 || apiError.message?.toLowerCase().includes("limit")) {
        setError("You have reached the API key limit. Delete an existing key first.");
      } else {
        setError(apiError.message || "Failed to create API key. Please try again.");
      }
    } finally {
      setIsCreating(false);
    }
  };

  const handleRetryCaps = async () => {
    if (!createdPublicId || !pendingCaps) return;
    setIsSavingCaps(true);
    setCapsError(null);
    try {
      await getBillingService().updateApiKeyCaps(createdPublicId, pendingCaps);
      setPendingCaps(null);
    } catch (capFailure) {
      console.error("Failed to retry saving API key spend limits:", capFailure);
      const detail =
        capFailure instanceof Error && capFailure.message ? ` ${capFailure.message}` : "";
      setCapsError(
        `Still could not save spend limits.${detail} Please try again or edit limits from the API keys page.`
      );
    } finally {
      setIsSavingCaps(false);
    }
  };

  const handleCopy = async () => {
    if (!createdKey) return;

    try {
      await navigator.clipboard.writeText(createdKey);
      setCopied(true);
      setTimeout(() => setCopied(false), 2000);
    } catch (copyFailure) {
      console.error("Failed to copy API key:", copyFailure);
    }
  };

  const handleDone = async () => {
    await Promise.all([
      queryClient.invalidateQueries({ queryKey: ["apiKeys"] }),
      queryClient.invalidateQueries({ queryKey: ["apiKeyBilling"] })
    ]);
    await navigate({ to: "/settings/api/keys", replace: true, ignoreBlocker: true });
  };

  return (
    <SettingsSection
      title={createdKey ? "Save your API key" : "Create API key"}
      description={
        createdKey
          ? "This is the only time Maple will show the complete key. Copy it before selecting Done."
          : "Name the application or workflow that will use this key."
      }
    >
      {!createdKey ? (
        <div className="space-y-4">
          {error && (
            <Alert variant="destructive">
              <AlertCircle className="h-4 w-4" />
              <AlertDescription>{error}</AlertDescription>
            </Alert>
          )}

          <div className="grid gap-2">
            <Label htmlFor="settings-api-key-name">Key name</Label>
            <Input
              id="settings-api-key-name"
              value={keyName}
              onChange={(event) => {
                setKeyName(event.target.value);
                setError(null);
              }}
              onKeyDown={(event) => {
                if (event.key === "Enter" && !isCreating) {
                  event.preventDefault();
                  void handleCreate();
                }
              }}
              placeholder="e.g. Production App, Development"
              maxLength={100}
              disabled={isCreating}
              autoFocus
            />
            <span className="text-xs text-muted-foreground">
              {keyName.trim().length}/100 characters
            </span>
          </div>

          <div className="rounded-lg border border-border/70">
            <button
              type="button"
              className="flex w-full items-center justify-between gap-2 px-3 py-2.5 text-left text-sm font-medium hover:bg-muted/40"
              onClick={() => setShowLimits((open) => !open)}
              aria-expanded={showLimits}
            >
              <span className="inline-flex items-center gap-2">
                <SlidersHorizontal className="h-4 w-4 text-muted-foreground" />
                Spend limits (optional)
              </span>
              <span className="inline-flex items-center gap-1 text-xs font-normal text-muted-foreground">
                {totalCapInput.trim() || monthlyCapInput.trim() ? "Custom" : "Uncapped"}
                {showLimits ? (
                  <ChevronDown className="h-4 w-4" />
                ) : (
                  <ChevronRight className="h-4 w-4" />
                )}
              </span>
            </button>

            {showLimits && (
              <div className="space-y-4 border-t border-border/70 p-3 sm:p-4">
                <div className="grid gap-4 sm:grid-cols-2">
                  <div className="grid gap-1.5">
                    <Label htmlFor="settings-api-key-total-cap">Total cap (USD)</Label>
                    <div className="relative">
                      <span className="pointer-events-none absolute left-3 top-1/2 -translate-y-1/2 text-sm text-muted-foreground">
                        $
                      </span>
                      <Input
                        id="settings-api-key-total-cap"
                        inputMode="decimal"
                        value={totalCapInput}
                        onChange={(event) => {
                          setTotalCapInput(event.target.value);
                          setError(null);
                        }}
                        placeholder="Uncapped"
                        className="pl-7"
                        disabled={isCreating}
                      />
                    </div>
                    <span
                      className={
                        totalHint.isError
                          ? "text-xs text-destructive"
                          : "text-xs text-muted-foreground"
                      }
                    >
                      {totalHint.text}
                    </span>
                  </div>

                  <div className="grid gap-1.5">
                    <Label htmlFor="settings-api-key-monthly-cap">Monthly cap (USD)</Label>
                    <div className="relative">
                      <span className="pointer-events-none absolute left-3 top-1/2 -translate-y-1/2 text-sm text-muted-foreground">
                        $
                      </span>
                      <Input
                        id="settings-api-key-monthly-cap"
                        inputMode="decimal"
                        value={monthlyCapInput}
                        onChange={(event) => {
                          setMonthlyCapInput(event.target.value);
                          setError(null);
                        }}
                        placeholder="Uncapped"
                        className="pl-7"
                        disabled={isCreating}
                      />
                    </div>
                    <span
                      className={
                        monthlyHint.isError
                          ? "text-xs text-destructive"
                          : "text-xs text-muted-foreground"
                      }
                    >
                      {monthlyHint.text}
                    </span>
                  </div>
                </div>

                <p className="text-xs leading-relaxed text-muted-foreground">
                  1,000 credits = $1.00. Monthly caps reset on the 1st of each month (UTC). Set a
                  cap to $0 to start paused. Usage settles asynchronously, so concurrent requests
                  may briefly exceed a limit. Your account balance always remains the outer limit.
                </p>
              </div>
            )}
          </div>

          <div className="flex flex-col-reverse gap-2 sm:flex-row sm:justify-end">
            <Button
              type="button"
              variant="outline"
              onClick={() => navigate({ to: "/settings/api/keys" })}
              disabled={isCreating}
            >
              Cancel
            </Button>
            <Button type="button" onClick={handleCreate} disabled={isCreating || !keyName.trim()}>
              {isCreating && <Loader2 className="mr-2 h-4 w-4 animate-spin" />}
              {isCreating ? "Creating..." : "Create API key"}
            </Button>
          </div>
        </div>
      ) : (
        <div className="space-y-4">
          <Alert className="border-maple-warning/40 bg-maple-warning/10">
            <AlertCircle className="h-4 w-4 text-maple-warning" />
            <AlertDescription>
              Copy this key now. You will not be able to view it again after selecting Done.
            </AlertDescription>
          </Alert>

          {capsError && (
            <Alert variant="destructive">
              <AlertCircle className="h-4 w-4" />
              <AlertDescription className="flex flex-wrap items-center justify-between gap-2">
                <span>{capsError}</span>
                {createdPublicId && pendingCaps && (
                  <Button
                    type="button"
                    size="sm"
                    variant="outline"
                    onClick={handleRetryCaps}
                    disabled={isSavingCaps}
                  >
                    {isSavingCaps && <Loader2 className="mr-2 h-3.5 w-3.5 animate-spin" />}
                    Retry limits
                  </Button>
                )}
              </AlertDescription>
            </Alert>
          )}

          <div className="grid gap-2">
            <Label htmlFor="settings-created-api-key">Your API key</Label>
            <div className="flex gap-2">
              <Input
                id="settings-created-api-key"
                value={createdKey}
                readOnly
                className="min-w-0 font-mono text-xs"
                onClick={(event) => event.currentTarget.select()}
              />
              <Button
                type="button"
                size="icon"
                variant="outline"
                onClick={handleCopy}
                className="shrink-0"
                aria-label={copied ? "API key copied" : "Copy API key"}
              >
                {copied ? (
                  <CheckCircle className="h-4 w-4 text-maple-success" />
                ) : (
                  <Copy className="h-4 w-4" />
                )}
              </Button>
            </div>
          </div>

          <div className="flex justify-end">
            <Button type="button" onClick={handleDone} disabled={isSavingCaps}>
              Done
            </Button>
          </div>
        </div>
      )}
    </SettingsSection>
  );
}
