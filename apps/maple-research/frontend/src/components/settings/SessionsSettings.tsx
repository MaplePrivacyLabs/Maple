import { useCallback, useEffect, useRef, useState } from "react";
import type {
  RevokeOtherSessionsRequest,
  RevokeOtherSessionsResponse,
  RevokeSessionResponse,
  SessionListResponse,
  SessionSummary
} from "@mapleai/sdk";
import { ChevronDown, ChevronRight, Laptop, RefreshCw, Server } from "lucide-react";
import { Alert, AlertDescription } from "@/components/ui/alert";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Checkbox } from "@/components/ui/checkbox";
import { Label } from "@/components/ui/label";
import { cn } from "@/utils/utils";
import { SettingsSection } from "./SettingsPage";
import {
  effectiveSessionExpiry,
  formatCalendarDate,
  formatCalendarDateTime,
  formatClientAppLabel,
  formatRelativeSessionTime,
  formatRevocationReason,
  formatRevokeOthersSummary,
  formatSessionCategoryLabel,
  getPreRolloutSessionsDisclaimer,
  partitionSessions
} from "./sessionsFormatting";

export type SessionsApi = {
  fetchSessions: () => Promise<SessionListResponse>;
  revokeSession: (sessionId: string) => Promise<RevokeSessionResponse>;
  revokeOtherSessions: (
    request?: RevokeOtherSessionsRequest
  ) => Promise<RevokeOtherSessionsResponse>;
  refreshAccessToken?: () => Promise<unknown>;
};

type PendingConfirmation = { kind: "session"; sessionId: string } | { kind: "others" } | null;

function isUnauthorizedSessionError(error: unknown): boolean {
  if (!error || typeof error !== "object") return false;
  const candidate = error as { status?: unknown; message?: unknown };
  if (candidate.status === 401) return true;
  if (typeof candidate.message === "string") {
    const message = candidate.message.toLowerCase();
    return (
      message.includes("unauthorized") ||
      message.includes("invalid jwt") ||
      message.includes("no access token available") ||
      message.includes("status 401")
    );
  }
  return false;
}

function isNotFoundSessionError(error: unknown): boolean {
  if (!error || typeof error !== "object") return false;
  const candidate = error as { status?: unknown; message?: unknown };
  if (candidate.status === 404) return true;
  if (typeof candidate.message === "string") {
    const message = candidate.message.toLowerCase();
    return message.includes("status 404") || message.includes("404 not found");
  }
  return false;
}

function SessionIcon({ category }: { category: SessionSummary["category"] }) {
  const Icon = category === "managed_work_host" ? Server : Laptop;
  return (
    <div className="flex h-9 w-9 shrink-0 items-center justify-center rounded-lg bg-muted text-foreground">
      <Icon className="h-4 w-4" aria-hidden />
    </div>
  );
}

/** Mount with an account-specific key so late responses stay scoped to that account. */
export function SessionsSettings({
  api,
  disabled = false,
  canChangePassword = false,
  onSignOut,
  isSigningOut = false,
  now = Date.now
}: {
  api: SessionsApi;
  disabled?: boolean;
  canChangePassword?: boolean;
  onSignOut?: () => void;
  isSigningOut?: boolean;
  now?: () => number;
}) {
  const [sessions, setSessions] = useState<SessionSummary[] | null>(null);
  const [loading, setLoading] = useState(true);
  const [refreshing, setRefreshing] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [sessionExpired, setSessionExpired] = useState(false);
  const [sessionsUnavailable, setSessionsUnavailable] = useState(false);
  const [notice, setNotice] = useState<string | null>(null);
  const [pendingConfirm, setPendingConfirm] = useState<PendingConfirmation>(null);
  const [revokingSessionId, setRevokingSessionId] = useState<string | null>(null);
  const [revokingOthers, setRevokingOthers] = useState(false);
  const [includeManagedHosts, setIncludeManagedHosts] = useState(false);
  const [showEnded, setShowEnded] = useState(false);

  const alive = useRef(true);
  const apiRef = useRef(api);
  apiRef.current = api;
  const nowRef = useRef(now);
  nowRef.current = now;
  const requestRevision = useRef(0);
  const mutationInFlight = useRef(false);
  const legacyUpgradeAttempted = useRef(false);

  useEffect(() => {
    alive.current = true;
    return () => {
      alive.current = false;
    };
  }, []);

  const loadSessions = useCallback(async (mode: "initial" | "refresh") => {
    const revision = ++requestRevision.current;
    setPendingConfirm(null);
    if (mode === "initial") {
      setLoading(true);
    } else {
      setRefreshing(true);
    }
    try {
      const result = await apiRef.current.fetchSessions();
      if (!alive.current || revision !== requestRevision.current) return;
      let nextSessions = result.sessions;
      const initialActive = partitionSessions(
        nextSessions,
        Math.floor(nowRef.current() / 1000)
      ).active;
      const hasCurrent = initialActive.some((session) => session.is_current);

      if (!hasCurrent && !legacyUpgradeAttempted.current && apiRef.current.refreshAccessToken) {
        legacyUpgradeAttempted.current = true;
        try {
          await apiRef.current.refreshAccessToken();
          if (!alive.current || revision !== requestRevision.current) return;
          const refreshedResult = await apiRef.current.fetchSessions();
          if (!alive.current || revision !== requestRevision.current) return;
          nextSessions = refreshedResult.sessions;
        } catch (upgradeError) {
          if (!alive.current || revision !== requestRevision.current) return;
          console.error("Failed to upgrade legacy session:", upgradeError);
          if (isUnauthorizedSessionError(upgradeError)) {
            setSessionExpired(true);
            setSessionsUnavailable(false);
            setError(null);
            setNotice(null);
            return;
          }
          if (isNotFoundSessionError(upgradeError)) {
            setSessions(null);
            setSessionsUnavailable(true);
            setSessionExpired(false);
            setError(null);
            setNotice(null);
            return;
          }
        }
      }

      setSessions(nextSessions);
      setSessionExpired(false);
      setSessionsUnavailable(false);
      setError(null);
    } catch (fetchError) {
      if (!alive.current || revision !== requestRevision.current) return;
      console.error("Failed to fetch sessions:", fetchError);
      if (isUnauthorizedSessionError(fetchError)) {
        setSessionExpired(true);
        setSessionsUnavailable(false);
        setError(null);
        setNotice(null);
      } else if (isNotFoundSessionError(fetchError)) {
        setSessions(null);
        setSessionsUnavailable(true);
        setSessionExpired(false);
        setError(null);
        setNotice(null);
      } else {
        setSessionsUnavailable(false);
        setError("Unable to load your sessions right now. Please try again.");
      }
    } finally {
      if (alive.current && revision === requestRevision.current) {
        setLoading(false);
        setRefreshing(false);
      }
    }
  }, []);

  useEffect(() => {
    void loadSessions("initial");
  }, [loadSessions]);

  const nowMs = now();
  const nowSecs = Math.floor(nowMs / 1000);
  const { active, ended } = partitionSessions(sessions ?? [], nowSecs);
  const hasCurrentSession = active.some((s) => s.is_current);
  const activeManagedHosts = active.filter((s) => s.category === "managed_work_host");
  const activeManagedHostCount = activeManagedHosts.length;
  const effectiveIncludeManagedHosts = activeManagedHostCount > 0 && includeManagedHosts;
  const anyMutationBusy = revokingSessionId !== null || revokingOthers;
  const showRevokeOthersCard = sessions !== null;
  const isConfirmingOthers = pendingConfirm?.kind === "others";

  useEffect(() => {
    if (activeManagedHostCount === 0) {
      setIncludeManagedHosts(false);
    }
  }, [activeManagedHostCount]);

  useEffect(() => {
    if (!pendingConfirm) return;
    if (
      pendingConfirm.kind === "session" &&
      !active.some((session) => session.session_id === pendingConfirm.sessionId)
    ) {
      setPendingConfirm(null);
    } else if (pendingConfirm.kind === "others" && !showRevokeOthersCard) {
      setPendingConfirm(null);
    }
  }, [active, pendingConfirm, showRevokeOthersCard]);

  const handleRevokeSession = async (session: SessionSummary) => {
    if (session.is_current || mutationInFlight.current) return;
    mutationInFlight.current = true;
    setRevokingSessionId(session.session_id);
    setError(null);
    setNotice(null);

    try {
      await apiRef.current.revokeSession(session.session_id);
      if (!alive.current) return;
      const targetLabel = session.device_name?.trim() || formatClientAppLabel(session);
      setPendingConfirm(null);
      setNotice(`Revoked ${targetLabel}.`);
      await loadSessions("refresh");
    } catch (revokeError) {
      if (!alive.current) return;
      console.error("Failed to revoke session:", revokeError);
      setPendingConfirm(null);
      if (isUnauthorizedSessionError(revokeError)) {
        setSessionExpired(true);
        setSessionsUnavailable(false);
        setError(null);
        setNotice(null);
      } else if (isNotFoundSessionError(revokeError)) {
        setError("That session no longer exists.");
      } else {
        setError("Failed to revoke that session. Please refresh and try again.");
      }
    } finally {
      mutationInFlight.current = false;
      if (alive.current) {
        setRevokingSessionId(null);
      }
    }
  };

  const handleRevokeOtherSessions = async () => {
    if (mutationInFlight.current) return;
    mutationInFlight.current = true;
    setRevokingOthers(true);
    setError(null);
    setNotice(null);

    const includeHosts = activeManagedHostCount > 0 && includeManagedHosts;

    try {
      const result = await apiRef.current.revokeOtherSessions({
        include_managed_hosts: includeHosts
      });
      if (!alive.current) return;
      setIncludeManagedHosts(false);
      setPendingConfirm(null);
      setNotice(formatRevokeOthersSummary(result));
      await loadSessions("refresh");
    } catch (revokeError) {
      if (!alive.current) return;
      console.error("Failed to revoke other sessions:", revokeError);
      setPendingConfirm(null);
      if (isUnauthorizedSessionError(revokeError)) {
        setSessionExpired(true);
        setSessionsUnavailable(false);
        setError(null);
        setNotice(null);
      } else if (isNotFoundSessionError(revokeError)) {
        setSessionsUnavailable(true);
        setSessionExpired(false);
        setError(null);
        setNotice(null);
      } else {
        setError("Failed to sign out other devices. Please try again.");
      }
    } finally {
      mutationInFlight.current = false;
      if (alive.current) {
        setRevokingOthers(false);
      }
    }
  };

  return (
    <SettingsSection
      title="Active & recent sessions"
      description="Review devices and cloud sandboxes signed in to your Maple account."
    >
      <div className="space-y-4">
        {sessionExpired ? (
          <div className="space-y-3">
            <Alert variant="destructive" role="alert">
              <AlertDescription>
                Your session has expired or was signed out. Please sign in again to continue.
              </AlertDescription>
            </Alert>
            {onSignOut && (
              <Button
                type="button"
                variant="outline"
                size="sm"
                disabled={disabled || isSigningOut}
                onClick={onSignOut}
              >
                {isSigningOut ? "Signing out..." : "Sign in again"}
              </Button>
            )}
          </div>
        ) : sessionsUnavailable ? (
          <p
            role="status"
            className="rounded-lg border border-border/70 bg-muted/20 p-4 text-sm text-muted-foreground"
          >
            Session management is not available on this server version yet.
          </p>
        ) : (
          <>
            {error && (
              <Alert variant="destructive" role="alert">
                <AlertDescription>{error}</AlertDescription>
              </Alert>
            )}

            {notice && (
              <Alert role="status">
                <AlertDescription>{notice}</AlertDescription>
              </Alert>
            )}

            {loading ? (
              <p role="status" className="text-sm text-muted-foreground">
                Loading sessions...
              </p>
            ) : sessions === null ? (
              <div className="space-y-3">
                <p className="text-sm text-muted-foreground">
                  Session details are currently unavailable.
                </p>
                <Button
                  type="button"
                  variant="outline"
                  size="sm"
                  disabled={disabled || refreshing}
                  onClick={() => void loadSessions("initial")}
                >
                  Try again
                </Button>
              </div>
            ) : (
              <>
                <div className="flex items-center justify-between gap-2">
                  <p className="text-xs font-medium uppercase tracking-wider text-muted-foreground">
                    Active sessions ({active.length})
                  </p>
                  <Button
                    type="button"
                    variant="ghost"
                    size="sm"
                    disabled={disabled || refreshing || anyMutationBusy}
                    onClick={() => void loadSessions("refresh")}
                    className="h-8 gap-1.5 px-2.5 text-xs text-muted-foreground hover:text-foreground"
                  >
                    <RefreshCw className={cn("h-3.5 w-3.5", refreshing && "animate-spin")} />
                    {refreshing ? "Refreshing..." : "Refresh"}
                  </Button>
                </div>

                {active.length === 0 ? (
                  <p className="rounded-lg border border-border/70 bg-muted/20 p-4 text-sm text-muted-foreground">
                    No active durable sessions found yet.
                  </p>
                ) : (
                  <ul className="space-y-2.5" aria-label="Active sessions">
                    {active.map((session) => {
                      const clientLabel = formatClientAppLabel(session);
                      const deviceName = session.device_name?.trim() || null;
                      const categoryLabel = formatSessionCategoryLabel(session.category);
                      const title = deviceName || clientLabel;
                      const showClientSubtitle =
                        deviceName !== null &&
                        deviceName !== clientLabel &&
                        clientLabel !== categoryLabel;
                      const expirySecs = effectiveSessionExpiry(session);
                      const isRevokingThis = revokingSessionId === session.session_id;
                      const isConfirmingThis =
                        pendingConfirm?.kind === "session" &&
                        pendingConfirm.sessionId === session.session_id;

                      return (
                        <li
                          key={session.session_id}
                          className={cn(
                            "rounded-lg border p-3.5 sm:p-4",
                            session.is_current
                              ? "border-[hsl(var(--maple-primary))]/50 bg-[hsl(var(--maple-primary-container))]/15"
                              : "border-border/70 bg-muted/20"
                          )}
                        >
                          <div className="flex flex-col gap-3 sm:flex-row sm:items-start sm:justify-between">
                            <div className="flex min-w-0 items-start gap-3">
                              <SessionIcon category={session.category} />
                              <div className="min-w-0 space-y-1">
                                <div className="flex flex-wrap items-center gap-2">
                                  <p className="truncate text-sm font-medium text-foreground">
                                    {title}
                                  </p>
                                  {showClientSubtitle && (
                                    <span className="text-xs text-muted-foreground">
                                      {clientLabel}
                                    </span>
                                  )}
                                  <Badge variant="secondary" className="font-medium">
                                    {categoryLabel}
                                  </Badge>
                                  {session.is_current && (
                                    <Badge
                                      variant="default"
                                      className="border-[hsl(var(--maple-primary))]/40 bg-[hsl(var(--maple-primary-container))] text-foreground hover:bg-[hsl(var(--maple-primary-container))]"
                                    >
                                      Current session
                                    </Badge>
                                  )}
                                </div>
                                <div className="flex flex-wrap gap-x-3 gap-y-1 text-xs text-muted-foreground">
                                  <span>
                                    Signed in{" "}
                                    {formatRelativeSessionTime(session.approved_at, nowMs)} (
                                    {formatCalendarDate(session.approved_at)})
                                  </span>
                                  <span>
                                    Last active{" "}
                                    {formatRelativeSessionTime(session.last_refreshed_at, nowMs)} (
                                    {formatCalendarDateTime(session.last_refreshed_at)})
                                  </span>
                                  <span>
                                    Expires {formatRelativeSessionTime(expirySecs, nowMs)} (
                                    {formatCalendarDate(expirySecs)})
                                  </span>
                                </div>
                              </div>
                            </div>

                            <div className="flex shrink-0 items-center justify-end sm:pl-2">
                              {session.is_current ? (
                                onSignOut ? (
                                  <Button
                                    type="button"
                                    variant="outline"
                                    size="sm"
                                    disabled={disabled || isSigningOut || anyMutationBusy}
                                    onClick={() => {
                                      setPendingConfirm(null);
                                      onSignOut();
                                    }}
                                  >
                                    {isSigningOut ? "Signing out..." : "Sign out"}
                                  </Button>
                                ) : null
                              ) : !isConfirmingThis ? (
                                <Button
                                  type="button"
                                  variant="outline"
                                  size="sm"
                                  disabled={disabled || anyMutationBusy}
                                  onClick={() => {
                                    setPendingConfirm({
                                      kind: "session",
                                      sessionId: session.session_id
                                    });
                                    setError(null);
                                    setNotice(null);
                                  }}
                                >
                                  Revoke
                                </Button>
                              ) : null}
                            </div>
                          </div>

                          {isConfirmingThis && (
                            <div className="mt-3 rounded-lg border border-destructive/35 bg-destructive/5 p-3">
                              <p className="text-sm font-medium text-destructive">
                                Revoke {title}?
                              </p>
                              <p className="mt-1 text-xs leading-relaxed text-muted-foreground">
                                {session.category === "managed_work_host"
                                  ? "This cloud sandbox will be disconnected and will need to be re-authorized to access your account."
                                  : "This device will be signed out and will need to sign in again to access your account."}
                              </p>
                              <div className="mt-3 flex flex-col-reverse gap-2 sm:flex-row sm:justify-end">
                                <Button
                                  type="button"
                                  variant="outline"
                                  size="sm"
                                  disabled={disabled || anyMutationBusy}
                                  onClick={() => setPendingConfirm(null)}
                                >
                                  Cancel
                                </Button>
                                <Button
                                  type="button"
                                  variant="destructive"
                                  size="sm"
                                  disabled={disabled || anyMutationBusy}
                                  onClick={() => void handleRevokeSession(session)}
                                >
                                  {isRevokingThis ? "Revoking..." : "Revoke session"}
                                </Button>
                              </div>
                            </div>
                          )}
                        </li>
                      );
                    })}
                  </ul>
                )}

                {showRevokeOthersCard && (
                  <div className="rounded-lg border border-border/70 bg-muted/30 p-3.5 sm:p-4">
                    <div className="flex flex-col gap-3 sm:flex-row sm:items-center sm:justify-between">
                      <div className="space-y-2">
                        <div>
                          <p className="text-sm font-medium text-foreground">
                            {hasCurrentSession ? "Sign out other devices" : "Sign out all devices"}
                          </p>
                          <p className="text-xs leading-relaxed text-muted-foreground">
                            {hasCurrentSession
                              ? activeManagedHostCount > 0
                                ? "Signs out all other signed-in Maple apps and personal computers while keeping your current session signed in. Cloud sandboxes are only revoked if the box below is checked."
                                : "Signs out all other signed-in Maple apps and personal computers while keeping your current session signed in. Cloud sandboxes are not revoked unless you choose to include them."
                              : activeManagedHostCount > 0
                                ? "This device hasn't upgraded to a durable session yet, so this action will sign out this device too along with all other signed-in Maple apps and personal computers. Cloud sandboxes are only revoked if the box below is checked."
                                : "This device hasn't upgraded to a durable session yet, so this action will sign out this device too along with all other signed-in Maple apps and personal computers. Cloud sandboxes are not revoked unless you choose to include them."}
                          </p>
                        </div>
                        {activeManagedHostCount > 0 && (
                          <div className="flex items-center gap-2 pt-0.5">
                            <Checkbox
                              id="sessions-include-managed-hosts"
                              checked={effectiveIncludeManagedHosts}
                              disabled={disabled || anyMutationBusy}
                              onCheckedChange={(checked) =>
                                setIncludeManagedHosts(checked === true)
                              }
                            />
                            <Label
                              htmlFor="sessions-include-managed-hosts"
                              className="cursor-pointer text-xs font-normal text-foreground"
                            >
                              Also revoke cloud sandboxes ({activeManagedHostCount})
                            </Label>
                          </div>
                        )}
                      </div>
                      {!isConfirmingOthers && (
                        <Button
                          type="button"
                          variant="outline"
                          size="sm"
                          className="shrink-0"
                          disabled={disabled || anyMutationBusy}
                          onClick={() => {
                            setPendingConfirm({ kind: "others" });
                            setError(null);
                            setNotice(null);
                          }}
                        >
                          {hasCurrentSession ? "Sign out other devices" : "Sign out all devices"}
                        </Button>
                      )}
                    </div>

                    {isConfirmingOthers && (
                      <div className="mt-3 rounded-lg border border-destructive/35 bg-destructive/5 p-3">
                        <p className="text-sm font-medium text-destructive">
                          {hasCurrentSession
                            ? effectiveIncludeManagedHosts
                              ? "Sign out other devices and revoke cloud sandboxes?"
                              : "Sign out other devices?"
                            : effectiveIncludeManagedHosts
                              ? "Sign out all devices (including this one) and revoke cloud sandboxes?"
                              : "Sign out all devices (including this one)?"}
                        </p>
                        <p className="mt-1 text-xs leading-relaxed text-muted-foreground">
                          {hasCurrentSession
                            ? effectiveIncludeManagedHosts
                              ? "This signs out all other signed-in Maple apps and personal computers and revokes your active cloud sandboxes. Your current session will stay signed in."
                              : activeManagedHostCount > 0
                                ? "This signs out all other signed-in Maple apps and personal computers while keeping your current session signed in. Cloud sandboxes are only revoked if the box above is checked."
                                : "This signs out all other signed-in Maple apps and personal computers while keeping your current session signed in."
                            : effectiveIncludeManagedHosts
                              ? "This device hasn't upgraded to a durable session yet, so this device will also be signed out along with all other signed-in Maple apps, personal computers, and your active cloud sandboxes. You will need to sign in again."
                              : activeManagedHostCount > 0
                                ? "This device hasn't upgraded to a durable session yet, so this device will also be signed out along with all other signed-in Maple apps and personal computers. You will need to sign in again. Cloud sandboxes are only revoked if the box above is checked."
                                : "This device hasn't upgraded to a durable session yet, so this device will also be signed out along with all other signed-in Maple apps and personal computers. You will need to sign in again."}
                        </p>
                        <div className="mt-3 flex flex-col-reverse gap-2 sm:flex-row sm:justify-end">
                          <Button
                            type="button"
                            variant="outline"
                            size="sm"
                            disabled={disabled || anyMutationBusy}
                            onClick={() => setPendingConfirm(null)}
                          >
                            Cancel
                          </Button>
                          <Button
                            type="button"
                            variant="destructive"
                            size="sm"
                            disabled={disabled || anyMutationBusy}
                            onClick={() => void handleRevokeOtherSessions()}
                          >
                            {revokingOthers
                              ? "Signing out..."
                              : effectiveIncludeManagedHosts
                                ? "Confirm sign out & revoke"
                                : hasCurrentSession
                                  ? "Confirm sign out"
                                  : "Confirm sign out all"}
                          </Button>
                        </div>
                      </div>
                    )}
                  </div>
                )}

                {ended.length > 0 && (
                  <div className="rounded-lg border border-border/60">
                    <button
                      type="button"
                      aria-expanded={showEnded}
                      onClick={() => setShowEnded((value) => !value)}
                      className="flex w-full items-center justify-between gap-2 px-3.5 py-3 text-left text-sm font-medium text-foreground transition-colors hover:bg-muted/40"
                    >
                      <span className="flex items-center gap-2">
                        {showEnded ? (
                          <ChevronDown className="h-4 w-4 text-muted-foreground" aria-hidden />
                        ) : (
                          <ChevronRight className="h-4 w-4 text-muted-foreground" aria-hidden />
                        )}
                        <span>Recent / Ended sessions ({ended.length})</span>
                      </span>
                      <span className="text-xs font-normal text-muted-foreground">
                        Last 90 days
                      </span>
                    </button>

                    {showEnded && (
                      <ul
                        className="divide-y divide-border/60 border-t border-border/60"
                        aria-label="Recent and ended sessions"
                      >
                        {ended.map((session) => {
                          const clientLabel = formatClientAppLabel(session);
                          const deviceName = session.device_name?.trim() || null;
                          const categoryLabel = formatSessionCategoryLabel(session.category);
                          const title = deviceName || clientLabel;
                          const showClientSubtitle =
                            deviceName !== null &&
                            deviceName !== clientLabel &&
                            clientLabel !== categoryLabel;
                          const endedAt = session.revoked_at ?? effectiveSessionExpiry(session);
                          const reasonLabel = formatRevocationReason(session);

                          return (
                            <li
                              key={session.session_id}
                              className="flex flex-col gap-2 px-3.5 py-3 sm:flex-row sm:items-center sm:justify-between"
                            >
                              <div className="min-w-0 space-y-1">
                                <div className="flex flex-wrap items-center gap-2">
                                  <p className="truncate text-sm font-medium text-muted-foreground">
                                    {title}
                                  </p>
                                  {showClientSubtitle && (
                                    <span className="text-xs text-muted-foreground">
                                      {clientLabel}
                                    </span>
                                  )}
                                  <Badge variant="outline" className="text-muted-foreground">
                                    {categoryLabel}
                                  </Badge>
                                  <Badge
                                    variant={
                                      session.revocation_reason === "refresh_reuse_detected"
                                        ? "destructive"
                                        : "secondary"
                                    }
                                  >
                                    {reasonLabel}
                                  </Badge>
                                </div>
                                <p className="text-xs text-muted-foreground">
                                  Ended {formatRelativeSessionTime(endedAt, nowMs)} (
                                  {formatCalendarDateTime(endedAt)}) · Signed in on{" "}
                                  {formatCalendarDate(session.approved_at)}
                                </p>
                              </div>
                            </li>
                          );
                        })}
                      </ul>
                    )}
                  </div>
                )}
              </>
            )}

            <p className="rounded-lg border border-border/60 bg-muted/30 px-3.5 py-3 text-xs leading-relaxed text-muted-foreground">
              {getPreRolloutSessionsDisclaimer(canChangePassword)}
            </p>
          </>
        )}
      </div>
    </SettingsSection>
  );
}
