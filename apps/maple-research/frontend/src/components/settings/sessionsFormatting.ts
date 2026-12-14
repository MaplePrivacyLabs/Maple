import type { RevokeOtherSessionsResponse, SessionCategory, SessionSummary } from "@mapleai/sdk";

export const PRE_ROLLOUT_SESSIONS_DISCLAIMER =
  'Sessions created before this update don\'t appear individually in this list. Using "Sign out other devices" will still sign them out.';

export const PRE_ROLLOUT_SESSIONS_DISCLAIMER_WITH_PASSWORD =
  'Sessions created before this update don\'t appear individually in this list. Using "Sign out other devices" or changing your password will still sign them out.';

export function getPreRolloutSessionsDisclaimer(canChangePassword: boolean): string {
  return canChangePassword
    ? PRE_ROLLOUT_SESSIONS_DISCLAIMER_WITH_PASSWORD
    : PRE_ROLLOUT_SESSIONS_DISCLAIMER;
}

export function effectiveSessionExpiry(session: SessionSummary): number {
  return session.absolute_expires_at !== null
    ? Math.min(session.inactivity_expires_at, session.absolute_expires_at)
    : session.inactivity_expires_at;
}

export function isSessionActive(session: SessionSummary, nowSecs: number): boolean {
  if (typeof session.is_active === "boolean") {
    return session.is_active;
  }
  return session.revoked_at === null && nowSecs < effectiveSessionExpiry(session);
}

export function partitionSessions(
  sessions: SessionSummary[],
  nowSecs: number
): { active: SessionSummary[]; ended: SessionSummary[] } {
  const active: SessionSummary[] = [];
  const ended: SessionSummary[] = [];

  for (const session of sessions) {
    if (isSessionActive(session, nowSecs)) {
      active.push(session);
    } else {
      ended.push(session);
    }
  }

  active.sort((a, b) => {
    if (a.is_current !== b.is_current) return a.is_current ? -1 : 1;
    if (b.last_refreshed_at !== a.last_refreshed_at) {
      return b.last_refreshed_at - a.last_refreshed_at;
    }
    if (b.approved_at !== a.approved_at) return b.approved_at - a.approved_at;
    return a.session_id.localeCompare(b.session_id);
  });

  ended.sort((a, b) => {
    const aEndedAt = a.revoked_at ?? effectiveSessionExpiry(a);
    const bEndedAt = b.revoked_at ?? effectiveSessionExpiry(b);
    if (bEndedAt !== aEndedAt) return bEndedAt - aEndedAt;
    if (b.last_refreshed_at !== a.last_refreshed_at) {
      return b.last_refreshed_at - a.last_refreshed_at;
    }
    return a.session_id.localeCompare(b.session_id);
  });

  return { active, ended };
}

export function formatClientAppLabel(
  session: Pick<SessionSummary, "client_app" | "category">
): string {
  const normalized = session.client_app?.trim().toLowerCase();
  switch (normalized) {
    case "chat":
      return "Maple Research";
    case "work":
      return "Maple Work";
    case "proxy":
      return "Maple Proxy";
    case "managed_work_host":
      return "Cloud sandbox";
    default:
      return session.category === "managed_work_host" ? "Cloud sandbox" : "Maple session";
  }
}

export function formatSessionCategoryLabel(category: SessionCategory): string {
  return category === "managed_work_host" ? "Cloud sandbox" : "Device";
}

export function formatRevocationReason(
  session: Pick<SessionSummary, "revoked_at" | "revocation_reason">
): string {
  switch (session.revocation_reason) {
    case "logout":
      return "Signed out";
    case "user_revoked_session":
    case "user_revoked_host":
      return "Revoked";
    case "password_changed":
      return "Password changed";
    case "refresh_reuse_detected":
      return "Security revoked";
    case "session_limit_evicted":
      return "Signed out (session limit)";
    case "account_deleted":
      return "Account deleted";
    default:
      return session.revoked_at === null ? "Expired" : "Revoked";
  }
}

export function formatRelativeSessionTime(unixSecs: number, nowMs: number): string {
  const diffSecs = Math.round(unixSecs - nowMs / 1000);

  if (diffSecs <= 0) {
    const elapsed = Math.abs(diffSecs);
    if (elapsed < 60) return "just now";
    if (elapsed < 3600) {
      const minutes = Math.floor(elapsed / 60);
      return minutes === 1 ? "1 minute ago" : `${minutes} minutes ago`;
    }
    if (elapsed < 86400) {
      const hours = Math.floor(elapsed / 3600);
      return hours === 1 ? "1 hour ago" : `${hours} hours ago`;
    }
    const days = Math.floor(elapsed / 86400);
    return days === 1 ? "1 day ago" : `${days} days ago`;
  }

  if (diffSecs < 3600) return "in less than an hour";
  if (diffSecs < 86400) {
    const hours = Math.floor(diffSecs / 3600);
    return hours === 1 ? "in 1 hour" : `in ${hours} hours`;
  }
  const days = Math.floor(diffSecs / 86400);
  return days === 1 ? "in 1 day" : `in ${days} days`;
}

export function formatCalendarDateTime(unixSecs: number): string {
  return new Date(unixSecs * 1000).toLocaleString(undefined, {
    month: "short",
    day: "numeric",
    year: "numeric",
    hour: "numeric",
    minute: "2-digit"
  });
}

export function formatCalendarDate(unixSecs: number): string {
  return new Date(unixSecs * 1000).toLocaleDateString(undefined, {
    month: "short",
    day: "numeric",
    year: "numeric"
  });
}

export function formatRevokeOthersSummary(result: RevokeOtherSessionsResponse): string {
  if (result.revoked_count === 0) {
    return "No other listed active sessions needed to be signed out. Any earlier sessions have been signed out.";
  }

  const parts: string[] = [];
  if (result.revoked_user_count > 0) {
    parts.push(
      `signed out ${result.revoked_user_count} other ${result.revoked_user_count === 1 ? "device" : "devices"}`
    );
  }
  if (result.revoked_managed_host_count > 0) {
    parts.push(
      `revoked ${result.revoked_managed_host_count} ${result.revoked_managed_host_count === 1 ? "cloud sandbox" : "cloud sandboxes"}`
    );
  }

  if (parts.length === 0) {
    return `Signed out ${result.revoked_count} other ${result.revoked_count === 1 ? "session" : "sessions"}.`;
  }

  const joined = parts.join(" and ");
  return `${joined.charAt(0).toUpperCase()}${joined.slice(1)}.`;
}
