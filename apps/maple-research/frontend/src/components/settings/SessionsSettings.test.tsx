import { afterEach, describe, expect, mock, test } from "bun:test";
import { act, create, type ReactTestInstance, type ReactTestRenderer } from "react-test-renderer";
import type { SessionSummary } from "@mapleai/sdk";
import { SessionsSettings, type SessionsApi } from "./SessionsSettings";
import {
  PRE_ROLLOUT_SESSIONS_DISCLAIMER,
  PRE_ROLLOUT_SESSIONS_DISCLAIMER_WITH_PASSWORD,
  formatClientAppLabel,
  formatRelativeSessionTime,
  formatRevocationReason,
  formatRevokeOthersSummary,
  formatSessionCategoryLabel,
  isSessionActive,
  partitionSessions
} from "./sessionsFormatting";

const NOW_SECS = 1_770_000_000;
const NOW_MS = NOW_SECS * 1000;

function makeSession(overrides: Partial<SessionSummary> = {}): SessionSummary {
  return {
    session_id: "11111111-1111-4111-8111-111111111111",
    category: "user",
    is_current: false,
    client_app: "chat",
    device_name: null,
    host_public_key: null,
    approved_at: NOW_SECS - 3 * 86_400,
    last_refreshed_at: NOW_SECS - 1_800,
    inactivity_expires_at: NOW_SECS + 27 * 86_400,
    absolute_expires_at: null,
    revoked_at: null,
    revocation_reason: null,
    ...overrides
  };
}

function text(node: ReactTestInstance): string {
  return node.children
    .map((child) =>
      typeof child === "string" || typeof child === "number" ? String(child) : text(child)
    )
    .join("");
}

function findButton(root: ReactTestInstance, label: string): ReactTestInstance | undefined {
  return root.findAllByType("button").find((btn) => text(btn) === label);
}

let view: ReactTestRenderer | undefined;

afterEach(() => {
  if (view) {
    act(() => view!.unmount());
    view = undefined;
  }
});

function createMockApi(initialSessions: SessionSummary[]): SessionsApi & {
  setNextSessions: (next: SessionSummary[]) => void;
} {
  let current = initialSessions;
  return {
    setNextSessions(next: SessionSummary[]) {
      current = next;
    },
    fetchSessions: mock(async () => ({ sessions: current })),
    revokeSession: mock(async (sessionId: string) => {
      const target = current.find((s) => s.session_id === sessionId);
      current = current.map((s) =>
        s.session_id === sessionId
          ? {
              ...s,
              is_active: false,
              revoked_at: NOW_SECS,
              revocation_reason:
                s.category === "managed_work_host" ? "user_revoked_host" : "user_revoked_session"
            }
          : s
      );
      return {
        session_id: sessionId,
        category: target?.category ?? ("user" as const),
        revoked_at: NOW_SECS
      };
    }),
    revokeOtherSessions: mock(async (request) => {
      const includeHosts = request?.include_managed_hosts === true;
      let revokedUsers = 0;
      let revokedHosts = 0;
      current = current.map((s) => {
        if (s.revoked_at !== null || s.is_current) return s;
        if (s.category === "user") {
          revokedUsers += 1;
          return {
            ...s,
            is_active: false,
            revoked_at: NOW_SECS,
            revocation_reason: "user_revoked_session"
          };
        }
        if (includeHosts && s.category === "managed_work_host") {
          revokedHosts += 1;
          return {
            ...s,
            is_active: false,
            revoked_at: NOW_SECS,
            revocation_reason: "user_revoked_host"
          };
        }
        return s;
      });
      return {
        revoked_count: revokedUsers + revokedHosts,
        revoked_user_count: revokedUsers,
        revoked_managed_host_count: revokedHosts,
        revoked_at: NOW_SECS
      };
    })
  };
}

describe("sessionsFormatting", () => {
  test("maps client_app values and categories to friendly labels using Cloud sandbox terminology", () => {
    expect(formatClientAppLabel({ client_app: "chat", category: "user" })).toBe("Maple Research");
    expect(formatClientAppLabel({ client_app: "work", category: "user" })).toBe("Maple Work");
    expect(formatClientAppLabel({ client_app: "proxy", category: "user" })).toBe("Maple Proxy");
    expect(
      formatClientAppLabel({ client_app: "managed_work_host", category: "managed_work_host" })
    ).toBe("Cloud sandbox");
    expect(formatClientAppLabel({ client_app: null, category: "managed_work_host" })).toBe(
      "Cloud sandbox"
    );
    expect(formatClientAppLabel({ client_app: null, category: "user" })).toBe("Maple session");
    expect(formatClientAppLabel({ client_app: "unknown-client", category: "user" })).toBe(
      "Maple session"
    );

    expect(formatSessionCategoryLabel("managed_work_host")).toBe("Cloud sandbox");
    expect(formatSessionCategoryLabel("user")).toBe("Device");
    expect(formatRelativeSessionTime(NOW_SECS - 15, NOW_MS)).toBe("just now");
  });

  test("maps revocation reasons and expired sessions to friendly labels", () => {
    expect(formatRevocationReason({ revoked_at: NOW_SECS, revocation_reason: "logout" })).toBe(
      "Signed out"
    );
    expect(
      formatRevocationReason({ revoked_at: NOW_SECS, revocation_reason: "user_revoked_session" })
    ).toBe("Revoked");
    expect(
      formatRevocationReason({ revoked_at: NOW_SECS, revocation_reason: "user_revoked_host" })
    ).toBe("Revoked");
    expect(
      formatRevocationReason({ revoked_at: NOW_SECS, revocation_reason: "password_changed" })
    ).toBe("Password changed");
    expect(
      formatRevocationReason({ revoked_at: NOW_SECS, revocation_reason: "refresh_reuse_detected" })
    ).toBe("Security revoked");
    expect(
      formatRevocationReason({ revoked_at: NOW_SECS, revocation_reason: "session_limit_evicted" })
    ).toBe("Signed out (session limit)");
    expect(formatRevocationReason({ revoked_at: null, revocation_reason: null })).toBe("Expired");
  });

  test("prefers server-computed is_active over skewed local clock and falls back when undefined", () => {
    // Client clock is far ahead of inactivity_expires_at, but server says active
    const serverActiveWithFastClock = makeSession({
      session_id: "server-active",
      is_active: true,
      inactivity_expires_at: NOW_SECS - 3_600,
      revoked_at: null
    });
    // Client clock is behind inactivity_expires_at, but server says inactive
    const serverEndedWithSlowClock = makeSession({
      session_id: "server-ended",
      is_active: false,
      inactivity_expires_at: NOW_SECS + 3_600,
      revoked_at: null
    });
    // Older backend omits is_active -> fall back to local clock
    const fallbackActive = makeSession({
      session_id: "fallback-active",
      is_active: undefined,
      inactivity_expires_at: NOW_SECS + 3_600,
      revoked_at: null
    });
    const fallbackExpired = makeSession({
      session_id: "fallback-expired",
      is_active: undefined,
      inactivity_expires_at: NOW_SECS - 10,
      revoked_at: null
    });

    expect(isSessionActive(serverActiveWithFastClock, NOW_SECS)).toBe(true);
    expect(isSessionActive(serverEndedWithSlowClock, NOW_SECS)).toBe(false);
    expect(isSessionActive(fallbackActive, NOW_SECS)).toBe(true);
    expect(isSessionActive(fallbackExpired, NOW_SECS)).toBe(false);

    const { active, ended } = partitionSessions(
      [serverActiveWithFastClock, serverEndedWithSlowClock, fallbackActive, fallbackExpired],
      NOW_SECS
    );
    expect(active.map((s) => s.session_id).sort()).toEqual(["fallback-active", "server-active"]);
    expect(ended.map((s) => s.session_id).sort()).toEqual(["fallback-expired", "server-ended"]);
  });

  test("partitions active vs expired/revoked sessions and puts current session first", () => {
    const current = makeSession({
      session_id: "curr",
      is_current: true,
      last_refreshed_at: NOW_SECS - 3_600
    });
    const newerOther = makeSession({
      session_id: "other",
      is_current: false,
      last_refreshed_at: NOW_SECS - 60
    });
    const expiredByAbsolute = makeSession({
      session_id: "expired-abs",
      inactivity_expires_at: NOW_SECS + 10_000,
      absolute_expires_at: NOW_SECS - 10
    });
    const revoked = makeSession({
      session_id: "revoked",
      revoked_at: NOW_SECS - 100,
      revocation_reason: "logout"
    });

    const { active, ended } = partitionSessions(
      [newerOther, expiredByAbsolute, revoked, current],
      NOW_SECS
    );
    expect(active.map((s) => s.session_id)).toEqual(["curr", "other"]);
    expect(ended.map((s) => s.session_id)).toEqual(["expired-abs", "revoked"]);
  });

  test("formats revoke-others summary counts using Cloud sandbox terminology", () => {
    expect(
      formatRevokeOthersSummary({
        revoked_count: 0,
        revoked_user_count: 0,
        revoked_managed_host_count: 0,
        revoked_at: NOW_SECS
      })
    ).toBe(
      "No other listed active sessions needed to be signed out. Any earlier sessions have been signed out."
    );
    expect(
      formatRevokeOthersSummary({
        revoked_count: 2,
        revoked_user_count: 2,
        revoked_managed_host_count: 0,
        revoked_at: NOW_SECS
      })
    ).toBe("Signed out 2 other devices.");
    expect(
      formatRevokeOthersSummary({
        revoked_count: 3,
        revoked_user_count: 1,
        revoked_managed_host_count: 2,
        revoked_at: NOW_SECS
      })
    ).toBe("Signed out 1 other device and revoked 2 cloud sandboxes.");
  });
});

describe("SessionsSettings", () => {
  test("renders active and collapsible ended sessions, Cloud sandbox copy, and OAuth-safe disclaimer", async () => {
    const onSignOut = mock(() => {});
    const api = createMockApi([
      makeSession({
        session_id: "s-current",
        is_current: true,
        is_active: true,
        client_app: "chat"
      }),
      makeSession({
        session_id: "s-work",
        is_current: false,
        is_active: true,
        client_app: "work",
        device_name: "Studio Mac"
      }),
      makeSession({
        session_id: "s-host",
        category: "managed_work_host",
        is_active: true,
        client_app: "managed_work_host",
        device_name: "Build Box",
        host_public_key: "a".repeat(64),
        absolute_expires_at: NOW_SECS + 60 * 86_400
      }),
      makeSession({
        session_id: "s-revoked-logout",
        is_active: false,
        client_app: "proxy",
        revoked_at: NOW_SECS - 7_200,
        revocation_reason: "logout"
      }),
      makeSession({
        session_id: "s-revoked-security",
        is_active: false,
        client_app: null,
        revoked_at: NOW_SECS - 86_400,
        revocation_reason: "refresh_reuse_detected"
      }),
      makeSession({
        session_id: "s-expired",
        is_active: false,
        client_app: "chat",
        inactivity_expires_at: NOW_SECS - 3_600
      })
    ]);

    await act(async () => {
      view = create(
        <SessionsSettings
          api={api}
          canChangePassword={false}
          onSignOut={onSignOut}
          now={() => NOW_MS}
        />
      );
    });

    const rendered = text(view!.root);
    expect(rendered).toContain("Active sessions (3)");
    expect(rendered).toContain("Current session");
    expect(rendered).toContain("Maple Research");
    expect(rendered).toContain("Studio Mac");
    expect(rendered).toContain("Maple Work");
    expect(rendered).toContain("Build Box");
    expect(rendered).toContain("Cloud sandbox");
    // Named cloud sandboxes shouldn't repeat "Cloud sandbox" as a muted subtitle next to the badge.
    expect(rendered).not.toContain("Build BoxCloud sandboxCloud sandbox");
    expect(rendered).toContain("Also revoke cloud sandboxes (1)");
    expect(rendered).toContain("all other signed-in Maple apps and personal computers");
    expect(rendered).not.toMatch(/remote computer/i);
    expect(rendered).toContain("Device");
    expect(rendered).toContain(PRE_ROLLOUT_SESSIONS_DISCLAIMER);
    expect(rendered).not.toMatch(/password/i);

    // Current session exposes Sign out (not a duplicate Revoke button); non-current sessions have Revoke
    const buttons = view!.root.findAllByType("button");
    const revokeButtons = buttons.filter((btn) => text(btn) === "Revoke");
    const signOutButtons = buttons.filter((btn) => text(btn) === "Sign out");
    expect(revokeButtons).toHaveLength(2);
    expect(signOutButtons).toHaveLength(1);

    await act(async () => {
      signOutButtons[0].props.onClick();
    });
    expect(onSignOut).toHaveBeenCalledTimes(1);

    // Ended sessions start collapsed
    expect(rendered).toContain("Recent / Ended sessions (3)");
    expect(rendered).not.toContain("Security revoked");
    expect(rendered).not.toContain("Maple Proxy");

    // Expand ended sessions
    const toggle = buttons.find((btn) => text(btn).includes("Recent / Ended sessions (3)"))!;
    expect(toggle.props["aria-expanded"]).toBe(false);
    await act(async () => {
      toggle.props.onClick();
    });

    const expanded = text(view!.root);
    expect(expanded).toContain("Maple Proxy");
    expect(expanded).toContain("Signed out");
    expect(expanded).toContain("Maple session");
    expect(expanded).toContain("Security revoked");
    expect(expanded).toContain("Expired");
  });

  test("shows password-aware pre-rollout disclaimer for email/password accounts", async () => {
    const api = createMockApi([
      makeSession({ session_id: "s-current", is_current: true, is_active: true })
    ]);

    await act(async () => {
      view = create(<SessionsSettings api={api} canChangePassword={true} now={() => NOW_MS} />);
    });

    const rendered = text(view!.root);
    expect(rendered).toContain(PRE_ROLLOUT_SESSIONS_DISCLAIMER_WITH_PASSWORD);
    expect(rendered).toContain("changing your password");
  });

  test("requires two-step inline confirmation to revoke a single session and clears on cancel, refresh, or switching actions", async () => {
    const current = makeSession({
      session_id: "s-current",
      is_current: true,
      is_active: true,
      client_app: "chat"
    });
    const other = makeSession({
      session_id: "s-other",
      is_current: false,
      is_active: true,
      client_app: "proxy"
    });
    const api = createMockApi([current, other]);

    await act(async () => {
      view = create(<SessionsSettings api={api} now={() => NOW_MS} />);
    });

    // Step 1: clicking Revoke opens inline confirmation without calling API
    await act(async () => {
      findButton(view!.root, "Revoke")!.props.onClick();
    });
    expect(api.revokeSession).toHaveBeenCalledTimes(0);
    expect(text(view!.root)).toContain("Revoke Maple Proxy?");
    expect(findButton(view!.root, "Cancel")).toBeDefined();
    expect(findButton(view!.root, "Revoke session")).toBeDefined();

    // Cancel clears confirmation cleanly
    await act(async () => {
      findButton(view!.root, "Cancel")!.props.onClick();
    });
    expect(text(view!.root)).not.toContain("Revoke Maple Proxy?");
    expect(api.revokeSession).toHaveBeenCalledTimes(0);

    // Re-open confirmation, then Refresh -> clears confirmation cleanly
    await act(async () => {
      findButton(view!.root, "Revoke")!.props.onClick();
    });
    expect(text(view!.root)).toContain("Revoke Maple Proxy?");
    await act(async () => {
      await findButton(view!.root, "Refresh")!.props.onClick();
    });
    expect(text(view!.root)).not.toContain("Revoke Maple Proxy?");

    // Re-open single-session confirmation, then click Sign out other devices -> switches confirmation cleanly
    await act(async () => {
      findButton(view!.root, "Revoke")!.props.onClick();
    });
    expect(text(view!.root)).toContain("Revoke Maple Proxy?");
    await act(async () => {
      findButton(view!.root, "Sign out other devices")!.props.onClick();
    });
    expect(text(view!.root)).not.toContain("Revoke Maple Proxy?");
    expect(text(view!.root)).toContain("Sign out other devices?");

    // Now confirm single-session revoke via two-step flow
    await act(async () => {
      findButton(view!.root, "Revoke")!.props.onClick();
    });
    await act(async () => {
      await findButton(view!.root, "Revoke session")!.props.onClick();
    });

    expect(api.revokeSession).toHaveBeenCalledTimes(1);
    expect(api.revokeSession).toHaveBeenCalledWith("s-other");
    const updated = text(view!.root);
    expect(updated).toContain("Revoked Maple Proxy.");
    expect(updated).toContain("Active sessions (1)");
    expect(updated).toContain("Recent / Ended sessions (1)");
  });

  test("requires two-step inline confirmation for Sign out other devices and respects checkbox state", async () => {
    const current = makeSession({
      session_id: "s-current",
      is_current: true,
      is_active: true,
      client_app: "chat"
    });
    const otherUser = makeSession({
      session_id: "s-other-user",
      is_current: false,
      is_active: true,
      client_app: "work"
    });
    const host = makeSession({
      session_id: "s-host",
      category: "managed_work_host",
      is_active: true,
      client_app: "managed_work_host",
      device_name: "GPU Server",
      host_public_key: "b".repeat(64)
    });
    const api = createMockApi([current, otherUser, host]);

    await act(async () => {
      view = create(<SessionsSettings api={api} now={() => NOW_MS} />);
    });

    const checkbox = view!.root.findByProps({ id: "sessions-include-managed-hosts" });
    expect(checkbox.props.checked).toBe(false);

    // 1. Clicking Sign out other devices opens inline confirm without calling API
    await act(async () => {
      findButton(view!.root, "Sign out other devices")!.props.onClick();
    });
    expect(api.revokeOtherSessions).toHaveBeenCalledTimes(0);
    expect(text(view!.root)).toContain("Sign out other devices?");
    expect(text(view!.root)).toContain(
      "Cloud sandboxes are only revoked if the box above is checked"
    );

    // Cancel aborts
    await act(async () => {
      findButton(view!.root, "Cancel")!.props.onClick();
    });
    expect(api.revokeOtherSessions).toHaveBeenCalledTimes(0);

    // Re-open and confirm with checkbox unchecked -> include_managed_hosts: false
    await act(async () => {
      findButton(view!.root, "Sign out other devices")!.props.onClick();
    });
    await act(async () => {
      await findButton(view!.root, "Confirm sign out")!.props.onClick();
    });

    expect(api.revokeOtherSessions).toHaveBeenNthCalledWith(1, { include_managed_hosts: false });
    expect(text(view!.root)).toContain("Signed out 1 other device.");
    expect(text(view!.root)).toContain("Active sessions (2)");

    // 2. Toggle checkbox ON and confirm -> sends include_managed_hosts: true
    await act(async () => {
      view!.root.findByProps({ id: "sessions-include-managed-hosts" }).props.onCheckedChange(true);
    });
    expect(view!.root.findByProps({ id: "sessions-include-managed-hosts" }).props.checked).toBe(
      true
    );

    await act(async () => {
      findButton(view!.root, "Sign out other devices")!.props.onClick();
    });
    expect(text(view!.root)).toContain("Sign out other devices and revoke cloud sandboxes?");
    await act(async () => {
      await findButton(view!.root, "Confirm sign out & revoke")!.props.onClick();
    });

    expect(api.revokeOtherSessions).toHaveBeenNthCalledWith(2, { include_managed_hosts: true });
    expect(text(view!.root)).toContain("Revoked 1 cloud sandbox.");
    expect(text(view!.root)).toContain("Active sessions (1)");
  });

  test("resets hidden includeManagedHosts state and gates payload when active cloud sandboxes drop to zero", async () => {
    const current = makeSession({
      session_id: "s-current",
      is_current: true,
      is_active: true,
      client_app: "chat"
    });
    const otherUser = makeSession({
      session_id: "s-other-user",
      is_current: false,
      is_active: true,
      client_app: "work"
    });
    const host = makeSession({
      session_id: "s-host",
      category: "managed_work_host",
      is_active: true,
      client_app: "managed_work_host",
      device_name: "GPU Server",
      host_public_key: "b".repeat(64)
    });
    const api = createMockApi([current, otherUser, host]);

    await act(async () => {
      view = create(<SessionsSettings api={api} now={() => NOW_MS} />);
    });

    // Check the cloud sandboxes box while one is active
    await act(async () => {
      view!.root.findByProps({ id: "sessions-include-managed-hosts" }).props.onCheckedChange(true);
    });
    expect(view!.root.findByProps({ id: "sessions-include-managed-hosts" }).props.checked).toBe(
      true
    );

    // Individually revoke the only cloud sandbox so active managed hosts drop to 0
    const revokeButtons = view!.root
      .findAllByType("button")
      .filter((btn) => text(btn) === "Revoke");
    // Host is the second non-current active session (after otherUser; same timestamps -> id order "s-host" before "s-other-user")
    await act(async () => {
      revokeButtons[0].props.onClick();
    });
    expect(text(view!.root)).toContain("Revoke GPU Server?");
    await act(async () => {
      await findButton(view!.root, "Revoke session")!.props.onClick();
    });

    // Checkbox is now hidden
    expect(view!.root.findAllByProps({ id: "sessions-include-managed-hosts" })).toHaveLength(0);

    // Clicking Sign out other devices must send include_managed_hosts: false
    await act(async () => {
      findButton(view!.root, "Sign out other devices")!.props.onClick();
    });
    expect(text(view!.root)).not.toContain("Sign out other devices and revoke cloud sandboxes?");
    await act(async () => {
      await findButton(view!.root, "Confirm sign out")!.props.onClick();
    });
    expect(api.revokeOtherSessions).toHaveBeenCalledWith({ include_managed_hosts: false });

    // If a new cloud sandbox appears later on refresh, checkbox must remain unchecked
    api.setNextSessions([
      current,
      makeSession({
        session_id: "s-host-2",
        category: "managed_work_host",
        is_active: true,
        client_app: "managed_work_host",
        device_name: "Fresh Sandbox",
        host_public_key: "c".repeat(64)
      })
    ]);
    await act(async () => {
      await findButton(view!.root, "Refresh")!.props.onClick();
    });
    expect(view!.root.findByProps({ id: "sessions-include-managed-hosts" }).props.checked).toBe(
      false
    );
  });

  test("omits cloud sandbox checkbox when no active managed hosts exist", async () => {
    const api = createMockApi([
      makeSession({ session_id: "s-current", is_current: true, is_active: true }),
      makeSession({ session_id: "s-other", is_current: false, is_active: true, client_app: "work" })
    ]);

    await act(async () => {
      view = create(<SessionsSettings api={api} now={() => NOW_MS} />);
    });

    expect(view!.root.findAllByProps({ id: "sessions-include-managed-hosts" })).toHaveLength(0);
    expect(text(view!.root)).toContain("Sign out other devices");
  });

  test("shows session-expired state with Sign in again CTA instead of Try again on 401 load", async () => {
    const onSignOut = mock(() => {});
    const api = createMockApi([]);
    api.fetchSessions = mock(async () => {
      throw Object.assign(new Error("Invalid JWT"), { status: 401 });
    });

    await act(async () => {
      view = create(<SessionsSettings api={api} onSignOut={onSignOut} now={() => NOW_MS} />);
    });

    const rendered = text(view!.root);
    expect(rendered).toContain("Your session has expired or was signed out");
    expect(findButton(view!.root, "Try again")).toBeUndefined();

    const signInAgain = findButton(view!.root, "Sign in again");
    expect(signInAgain).toBeDefined();
    await act(async () => {
      signInAgain!.props.onClick();
    });
    expect(onSignOut).toHaveBeenCalledTimes(1);
  });

  test("shows session-expired state with Sign in again CTA on 401 when revoking a session or revoking others", async () => {
    const onSignOut = mock(() => {});
    const api = createMockApi([
      makeSession({ session_id: "s-current", is_current: true, is_active: true }),
      makeSession({ session_id: "s-other", is_current: false, is_active: true, client_app: "work" })
    ]);
    api.revokeSession = mock(async () => {
      throw Object.assign(new Error("Unauthorized"), { status: 401 });
    });

    await act(async () => {
      view = create(<SessionsSettings api={api} onSignOut={onSignOut} now={() => NOW_MS} />);
    });

    await act(async () => {
      findButton(view!.root, "Revoke")!.props.onClick();
    });
    await act(async () => {
      await findButton(view!.root, "Revoke session")!.props.onClick();
    });

    expect(text(view!.root)).toContain("Your session has expired or was signed out");
    expect(findButton(view!.root, "Try again")).toBeUndefined();
    const signInAgainBtn = findButton(view!.root, "Sign in again");
    expect(signInAgainBtn).toBeDefined();
    await act(async () => {
      signInAgainBtn!.props.onClick();
    });
    expect(onSignOut).toHaveBeenCalledTimes(1);

    // Also verify 401 on revokeOtherSessions
    act(() => view!.unmount());
    view = undefined;

    const onSignOut2 = mock(() => {});
    const api2 = createMockApi([
      makeSession({ session_id: "s-current", is_current: true, is_active: true }),
      makeSession({ session_id: "s-other", is_current: false, is_active: true, client_app: "work" })
    ]);
    api2.revokeOtherSessions = mock(async () => {
      throw Object.assign(new Error("Invalid JWT"), { status: 401 });
    });

    await act(async () => {
      view = create(<SessionsSettings api={api2} onSignOut={onSignOut2} now={() => NOW_MS} />);
    });

    await act(async () => {
      findButton(view!.root, "Sign out other devices")!.props.onClick();
    });
    await act(async () => {
      await findButton(view!.root, "Confirm sign out")!.props.onClick();
    });

    expect(text(view!.root)).toContain("Your session has expired or was signed out");
    const signInAgainBtn2 = findButton(view!.root, "Sign in again");
    expect(signInAgainBtn2).toBeDefined();
    await act(async () => {
      signInAgainBtn2!.props.onClick();
    });
    expect(onSignOut2).toHaveBeenCalledTimes(1);
  });

  test("shows error alert and retry button when loading fails with non-401 error", async () => {
    const api = createMockApi([]);
    let attempts = 0;
    api.fetchSessions = mock(async () => {
      attempts += 1;
      if (attempts === 1) throw new Error("network down");
      return { sessions: [makeSession({ session_id: "s-current", is_current: true })] };
    });

    await act(async () => {
      view = create(<SessionsSettings api={api} now={() => NOW_MS} />);
    });

    expect(text(view!.root)).toContain("Unable to load your sessions right now");
    const retry = findButton(view!.root, "Try again")!;
    await act(async () => {
      await retry.props.onClick();
    });

    expect(text(view!.root)).toContain("Active sessions (1)");
  });

  test("does not re-fetch sessions when parent re-renders with a fresh api object reference", async () => {
    const baseApi = createMockApi([
      makeSession({ session_id: "s-current", is_current: true, client_app: "chat" })
    ]);

    await act(async () => {
      view = create(<SessionsSettings api={{ ...baseApi }} now={() => NOW_MS} />);
    });
    expect(baseApi.fetchSessions).toHaveBeenCalledTimes(1);
    expect(text(view!.root)).toContain("Active sessions (1)");

    // Simulate OpenSecretProvider creating a new context object on re-render
    await act(async () => {
      view!.update(<SessionsSettings api={{ ...baseApi }} now={() => NOW_MS} />);
    });
    expect(baseApi.fetchSessions).toHaveBeenCalledTimes(1);
    expect(text(view!.root)).toContain("Active sessions (1)");
    expect(text(view!.root)).not.toContain("Loading sessions...");
  });

  test("renders session_limit_evicted reason badge in ended sessions", async () => {
    const api = createMockApi([
      makeSession({ session_id: "s-current", is_current: true, is_active: true }),
      makeSession({
        session_id: "s-evicted",
        is_current: false,
        is_active: false,
        client_app: "work",
        revoked_at: NOW_SECS - 3_600,
        revocation_reason: "session_limit_evicted"
      })
    ]);

    await act(async () => {
      view = create(<SessionsSettings api={api} now={() => NOW_MS} />);
    });

    const toggle = view!.root
      .findAllByType("button")
      .find((btn) => text(btn).includes("Recent / Ended sessions (1)"))!;
    await act(async () => {
      toggle.props.onClick();
    });

    expect(text(view!.root)).toContain("Signed out (session limit)");
  });

  test("handles zero durable rows without upgrade by warning that this device will also be signed out", async () => {
    const api = createMockApi([]);

    await act(async () => {
      view = create(<SessionsSettings api={api} now={() => NOW_MS} />);
    });

    const rendered = text(view!.root);
    expect(rendered).toContain("Active sessions (0)");
    expect(rendered).toContain("No active durable sessions found yet.");
    expect(rendered).toContain("Sign out all devices");
    expect(rendered).toContain("This device hasn't upgraded to a durable session yet");
    expect(rendered).not.toMatch(/keeping your current session signed in|stay signed in/i);

    await act(async () => {
      findButton(view!.root, "Sign out all devices")!.props.onClick();
    });

    const confirming = text(view!.root);
    expect(confirming).toContain("Sign out all devices (including this one)?");
    expect(confirming).toContain("this device will also be signed out");
    expect(confirming).not.toMatch(/keeping your current session signed in|stay signed in/i);

    await act(async () => {
      await findButton(view!.root, "Confirm sign out all")!.props.onClick();
    });
    expect(api.revokeOtherSessions).toHaveBeenCalledWith({ include_managed_hosts: false });
  });

  test("silently upgrades a zero-durable-rows legacy caller once when refreshAccessToken is available", async () => {
    const api = createMockApi([]);
    const upgradedCurrent = makeSession({
      session_id: "s-upgraded",
      is_current: true,
      is_active: true,
      client_app: "chat"
    });
    const refreshAccessToken = mock(async () => {
      api.setNextSessions([upgradedCurrent]);
      return { access_token: "new-access", refresh_token: "new-refresh" };
    });
    api.refreshAccessToken = refreshAccessToken;

    await act(async () => {
      view = create(<SessionsSettings api={api} now={() => NOW_MS} />);
    });

    expect(refreshAccessToken).toHaveBeenCalledTimes(1);
    expect(api.fetchSessions).toHaveBeenCalledTimes(2);
    const rendered = text(view!.root);
    expect(rendered).toContain("Active sessions (1)");
    expect(rendered).toContain("Current session");
    expect(rendered).toContain("Sign out other devices");
    expect(rendered).toContain("keeping your current session signed in");
  });

  test("warns when one other durable row exists and caller is not is_current (legacy session cannot upgrade)", async () => {
    const other = makeSession({
      session_id: "s-other",
      is_current: false,
      is_active: true,
      client_app: "work",
      device_name: "Other Mac"
    });
    const api = createMockApi([other]);
    const refreshAccessToken = mock(async () => {
      // Simulate server still returning no is_current row after refresh
      return { access_token: "still-legacy", refresh_token: "still-legacy" };
    });
    api.refreshAccessToken = refreshAccessToken;

    await act(async () => {
      view = create(<SessionsSettings api={api} now={() => NOW_MS} />);
    });

    expect(refreshAccessToken).toHaveBeenCalledTimes(1);
    expect(api.fetchSessions).toHaveBeenCalledTimes(2);

    const rendered = text(view!.root);
    expect(rendered).toContain("Active sessions (1)");
    expect(rendered).toContain("Other Mac");
    expect(rendered).not.toContain("Current session");
    expect(rendered).toContain("Sign out all devices");
    expect(rendered).toContain("This device hasn't upgraded to a durable session yet");
    expect(rendered).not.toMatch(/keeping your current session signed in|stay signed in/i);
    expect(findButton(view!.root, "Sign out other devices")).toBeUndefined();

    // Opening confirmation warns explicitly about this device too
    await act(async () => {
      findButton(view!.root, "Sign out all devices")!.props.onClick();
    });
    const confirming = text(view!.root);
    expect(confirming).toContain("Sign out all devices (including this one)?");
    expect(confirming).toContain("this device will also be signed out");
    expect(confirming).not.toMatch(/keeping your current session signed in|stay signed in/i);

    await act(async () => {
      await findButton(view!.root, "Confirm sign out all")!.props.onClick();
    });
    expect(api.revokeOtherSessions).toHaveBeenCalledWith({ include_managed_hosts: false });
    // Refresh after revoke does not re-attempt legacy upgrade
    expect(refreshAccessToken).toHaveBeenCalledTimes(1);
  });

  test("upgrades a legacy caller with an existing other durable row to a durable current session before confirming", async () => {
    const other = makeSession({
      session_id: "s-other",
      is_current: false,
      is_active: true,
      client_app: "work",
      device_name: "Studio Mac"
    });
    const upgradedCurrent = makeSession({
      session_id: "s-current-upgraded",
      is_current: true,
      is_active: true,
      client_app: "chat"
    });
    const api = createMockApi([other]);
    const refreshAccessToken = mock(async () => {
      api.setNextSessions([upgradedCurrent, other]);
      return { access_token: "upgraded-access", refresh_token: "upgraded-refresh" };
    });
    api.refreshAccessToken = refreshAccessToken;

    await act(async () => {
      view = create(<SessionsSettings api={api} now={() => NOW_MS} />);
    });

    expect(refreshAccessToken).toHaveBeenCalledTimes(1);
    expect(api.fetchSessions).toHaveBeenCalledTimes(2);

    const rendered = text(view!.root);
    expect(rendered).toContain("Active sessions (2)");
    expect(rendered).toContain("Current session");
    expect(rendered).toContain("Sign out other devices");
    expect(rendered).toContain("keeping your current session signed in");

    await act(async () => {
      findButton(view!.root, "Sign out other devices")!.props.onClick();
    });
    expect(text(view!.root)).toContain("Sign out other devices?");
    await act(async () => {
      await findButton(view!.root, "Confirm sign out")!.props.onClick();
    });
    expect(api.revokeOtherSessions).toHaveBeenCalledWith({ include_managed_hosts: false });
    expect(refreshAccessToken).toHaveBeenCalledTimes(1);
  });

  test("handles cloud sandbox opt-in cleanly for a non-upgraded legacy caller", async () => {
    const host = makeSession({
      session_id: "s-host",
      category: "managed_work_host",
      is_current: false,
      is_active: true,
      client_app: "managed_work_host",
      device_name: "Cloud Runner",
      host_public_key: "d".repeat(64)
    });
    const api = createMockApi([host]);

    await act(async () => {
      view = create(<SessionsSettings api={api} now={() => NOW_MS} />);
    });

    expect(text(view!.root)).toContain("Also revoke cloud sandboxes (1)");
    expect(text(view!.root)).toContain("This device hasn't upgraded to a durable session yet");
    expect(text(view!.root)).not.toMatch(/keeping your current session signed in|stay signed in/i);

    await act(async () => {
      view!.root.findByProps({ id: "sessions-include-managed-hosts" }).props.onCheckedChange(true);
    });
    await act(async () => {
      findButton(view!.root, "Sign out all devices")!.props.onClick();
    });

    const confirming = text(view!.root);
    expect(confirming).toContain(
      "Sign out all devices (including this one) and revoke cloud sandboxes?"
    );
    expect(confirming).toContain("this device will also be signed out");
    expect(confirming).not.toMatch(/keeping your current session signed in|stay signed in/i);

    await act(async () => {
      await findButton(view!.root, "Confirm sign out & revoke")!.props.onClick();
    });
    expect(api.revokeOtherSessions).toHaveBeenCalledWith({ include_managed_hosts: true });
  });

  test("distinguishes collection 404 (server unavailable) from single-session 404 (session no longer exists)", async () => {
    // 1. Collection 404 on fetchSessions -> clear unavailable message, no Try again button
    const apiLoad404 = createMockApi([]);
    apiLoad404.fetchSessions = mock(async () => {
      throw Object.assign(new Error("Not Found"), { status: 404 });
    });

    await act(async () => {
      view = create(<SessionsSettings api={apiLoad404} now={() => NOW_MS} />);
    });

    expect(text(view!.root)).toContain(
      "Session management is not available on this server version yet."
    );
    expect(text(view!.root)).not.toContain("Unable to load your sessions right now");
    expect(findButton(view!.root, "Try again")).toBeUndefined();

    // 2. Collection 404 on revokeOtherSessions -> clear unavailable message
    act(() => view!.unmount());
    view = undefined;

    const apiRevokeOthers404 = createMockApi([
      makeSession({ session_id: "s-current", is_current: true, is_active: true }),
      makeSession({ session_id: "s-other", is_current: false, is_active: true, client_app: "work" })
    ]);
    apiRevokeOthers404.revokeOtherSessions = mock(async () => {
      throw Object.assign(new Error("Not Found"), { status: 404 });
    });

    await act(async () => {
      view = create(<SessionsSettings api={apiRevokeOthers404} now={() => NOW_MS} />);
    });

    await act(async () => {
      findButton(view!.root, "Sign out other devices")!.props.onClick();
    });
    await act(async () => {
      await findButton(view!.root, "Confirm sign out")!.props.onClick();
    });

    expect(text(view!.root)).toContain(
      "Session management is not available on this server version yet."
    );
    expect(text(view!.root)).not.toContain("Failed to sign out other devices");

    // 3. Single-session 404 on revokeSession -> "That session no longer exists."
    act(() => view!.unmount());
    view = undefined;

    const apiRevokeOne404 = createMockApi([
      makeSession({ session_id: "s-current", is_current: true, is_active: true }),
      makeSession({ session_id: "s-other", is_current: false, is_active: true, client_app: "work" })
    ]);
    apiRevokeOne404.revokeSession = mock(async () => {
      throw Object.assign(new Error("Not Found"), { status: 404 });
    });

    await act(async () => {
      view = create(<SessionsSettings api={apiRevokeOne404} now={() => NOW_MS} />);
    });

    await act(async () => {
      findButton(view!.root, "Revoke")!.props.onClick();
    });
    await act(async () => {
      await findButton(view!.root, "Revoke session")!.props.onClick();
    });

    const single404Text = text(view!.root);
    expect(single404Text).toContain("That session no longer exists.");
    expect(single404Text).not.toContain(
      "Session management is not available on this server version yet."
    );
    expect(single404Text).toContain("Active sessions (2)");
  });
});
