import { afterEach, describe, expect, mock, test } from "bun:test";
import { act, create, type ReactTestInstance, type ReactTestRenderer } from "react-test-renderer";
import type { SessionSummary } from "@mapleai/sdk";
import {
  PRE_ROLLOUT_SESSIONS_DISCLAIMER,
  SessionsSettings,
  type SessionsApi
} from "./SessionsSettings";
import {
  formatClientAppLabel,
  formatRevocationReason,
  formatRevokeOthersSummary,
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
    revokeSession: mock(async (sessionId: string) => ({
      session_id: sessionId,
      category: current.find((s) => s.session_id === sessionId)?.category ?? ("user" as const),
      revoked_at: NOW_SECS
    })),
    revokeOtherSessions: mock(async (request) => {
      const includeHosts = request?.include_managed_hosts === true;
      let revokedUsers = 0;
      let revokedHosts = 0;
      current = current.map((s) => {
        if (s.revoked_at !== null || s.is_current) return s;
        if (s.category === "user") {
          revokedUsers += 1;
          return { ...s, revoked_at: NOW_SECS, revocation_reason: "user_revoked_session" };
        }
        if (includeHosts && s.category === "managed_work_host") {
          revokedHosts += 1;
          return { ...s, revoked_at: NOW_SECS, revocation_reason: "user_revoked_host" };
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
  test("maps client_app values to friendly labels", () => {
    expect(formatClientAppLabel({ client_app: "chat", category: "user" })).toBe("Maple Research");
    expect(formatClientAppLabel({ client_app: "work", category: "user" })).toBe("Maple Work");
    expect(formatClientAppLabel({ client_app: "proxy", category: "user" })).toBe("Maple Proxy");
    expect(
      formatClientAppLabel({ client_app: "managed_work_host", category: "managed_work_host" })
    ).toBe("Remote computer");
    expect(formatClientAppLabel({ client_app: null, category: "user" })).toBe("Maple session");
    expect(formatClientAppLabel({ client_app: "unknown-client", category: "user" })).toBe(
      "Maple session"
    );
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
    expect(formatRevocationReason({ revoked_at: null, revocation_reason: null })).toBe("Expired");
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

  test("formats revoke-others summary counts clearly", () => {
    expect(
      formatRevokeOthersSummary({
        revoked_count: 0,
        revoked_user_count: 0,
        revoked_managed_host_count: 0,
        revoked_at: NOW_SECS
      })
    ).toBe("No other active sessions needed to be signed out.");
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
    ).toBe("Signed out 1 other device and revoked 2 remote computers.");
  });
});

describe("SessionsSettings", () => {
  test("renders active and collapsible ended sessions, current badge, and pre-rollout note", async () => {
    const onSignOut = mock(() => {});
    const api = createMockApi([
      makeSession({
        session_id: "s-current",
        is_current: true,
        client_app: "chat"
      }),
      makeSession({
        session_id: "s-work",
        is_current: false,
        client_app: "work",
        device_name: "Studio Mac"
      }),
      makeSession({
        session_id: "s-host",
        category: "managed_work_host",
        client_app: "managed_work_host",
        device_name: "Build Box",
        host_public_key: "a".repeat(64),
        absolute_expires_at: NOW_SECS + 60 * 86_400
      }),
      makeSession({
        session_id: "s-revoked-logout",
        client_app: "proxy",
        revoked_at: NOW_SECS - 7_200,
        revocation_reason: "logout"
      }),
      makeSession({
        session_id: "s-revoked-security",
        client_app: null,
        revoked_at: NOW_SECS - 86_400,
        revocation_reason: "refresh_reuse_detected"
      }),
      makeSession({
        session_id: "s-expired",
        client_app: "chat",
        inactivity_expires_at: NOW_SECS - 3_600
      })
    ]);

    await act(async () => {
      view = create(<SessionsSettings api={api} onSignOut={onSignOut} now={() => NOW_MS} />);
    });

    const rendered = text(view!.root);
    expect(rendered).toContain("Active sessions (3)");
    expect(rendered).toContain("Current session");
    expect(rendered).toContain("Maple Research");
    expect(rendered).toContain("Studio Mac");
    expect(rendered).toContain("Maple Work");
    expect(rendered).toContain("Build Box");
    expect(rendered).toContain("Remote computer");
    expect(rendered).toContain("Device");
    expect(rendered).toContain(PRE_ROLLOUT_SESSIONS_DISCLAIMER);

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

  test("revokes a single non-current session and refreshes the list", async () => {
    const current = makeSession({ session_id: "s-current", is_current: true, client_app: "chat" });
    const other = makeSession({
      session_id: "s-other",
      is_current: false,
      client_app: "proxy"
    });
    const api = createMockApi([current, other]);

    await act(async () => {
      view = create(<SessionsSettings api={api} now={() => NOW_MS} />);
    });

    api.setNextSessions([
      current,
      {
        ...other,
        revoked_at: NOW_SECS,
        revocation_reason: "user_revoked_session"
      }
    ]);

    const revokeButton = view!.root.findAllByType("button").find((btn) => text(btn) === "Revoke")!;
    await act(async () => {
      await revokeButton.props.onClick();
    });

    expect(api.revokeSession).toHaveBeenCalledWith("s-other");
    expect(api.fetchSessions).toHaveBeenCalledTimes(2);
    const updated = text(view!.root);
    expect(updated).toContain("Revoked Maple Proxy.");
    expect(updated).toContain("Active sessions (1)");
    expect(updated).toContain("Recent / Ended sessions (1)");
  });

  test("revokeOtherSessions defaults include_managed_hosts to false and supports toggling to true", async () => {
    const current = makeSession({ session_id: "s-current", is_current: true, client_app: "chat" });
    const otherUser = makeSession({
      session_id: "s-other-user",
      is_current: false,
      client_app: "work"
    });
    const host = makeSession({
      session_id: "s-host",
      category: "managed_work_host",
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

    // 1. Default unchecked call sends include_managed_hosts: false (leaves remote computer active)
    const signOutOthersBtn = view!.root
      .findAllByType("button")
      .find((btn) => text(btn) === "Sign out other devices")!;
    await act(async () => {
      await signOutOthersBtn.props.onClick();
    });

    expect(api.revokeOtherSessions).toHaveBeenNthCalledWith(1, { include_managed_hosts: false });
    expect(text(view!.root)).toContain("Signed out 1 other device.");
    expect(text(view!.root)).toContain("Active sessions (2)");

    // With only the remote computer remaining, button is disabled until checkbox is checked
    const disabledBtn = view!.root
      .findAllByType("button")
      .find((btn) => text(btn) === "Sign out other devices")!;
    expect(disabledBtn.props.disabled).toBe(true);

    // 2. Toggle checkbox ON and call again -> sends include_managed_hosts: true
    await act(async () => {
      view!.root.findByProps({ id: "sessions-include-managed-hosts" }).props.onCheckedChange(true);
    });
    expect(view!.root.findByProps({ id: "sessions-include-managed-hosts" }).props.checked).toBe(
      true
    );

    const signOutOthersBtn2 = view!.root
      .findAllByType("button")
      .find((btn) => text(btn) === "Sign out other devices")!;
    expect(signOutOthersBtn2.props.disabled).toBe(false);
    await act(async () => {
      await signOutOthersBtn2.props.onClick();
    });

    expect(api.revokeOtherSessions).toHaveBeenNthCalledWith(2, { include_managed_hosts: true });
    expect(text(view!.root)).toContain("Revoked 1 remote computer.");
    expect(text(view!.root)).toContain("Active sessions (1)");
  });

  test("revokeOtherSessions with checkbox toggled true revokes both devices and remote computers", async () => {
    const api = createMockApi([
      makeSession({ session_id: "s-current", is_current: true, client_app: "chat" }),
      makeSession({ session_id: "s-other-user", is_current: false, client_app: "work" }),
      makeSession({
        session_id: "s-host",
        category: "managed_work_host",
        client_app: "managed_work_host",
        device_name: "GPU Server",
        host_public_key: "b".repeat(64)
      })
    ]);

    await act(async () => {
      view = create(<SessionsSettings api={api} now={() => NOW_MS} />);
    });

    await act(async () => {
      view!.root.findByProps({ id: "sessions-include-managed-hosts" }).props.onCheckedChange(true);
    });

    const signOutOthersBtn = view!.root
      .findAllByType("button")
      .find((btn) => text(btn) === "Sign out other devices")!;
    await act(async () => {
      await signOutOthersBtn.props.onClick();
    });

    expect(api.revokeOtherSessions).toHaveBeenCalledWith({ include_managed_hosts: true });
    expect(text(view!.root)).toContain("Signed out 1 other device and revoked 1 remote computer.");
    expect(text(view!.root)).toContain("Active sessions (1)");
  });

  test("omits remote-computer checkbox when no active managed hosts exist", async () => {
    const api = createMockApi([
      makeSession({ session_id: "s-current", is_current: true }),
      makeSession({ session_id: "s-other", is_current: false, client_app: "work" })
    ]);

    await act(async () => {
      view = create(<SessionsSettings api={api} now={() => NOW_MS} />);
    });

    expect(view!.root.findAllByProps({ id: "sessions-include-managed-hosts" })).toHaveLength(0);
    expect(text(view!.root)).toContain("Sign out other devices");
  });

  test("shows error alert and retry button when loading fails", async () => {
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
    const retry = view!.root.findAllByType("button").find((btn) => text(btn) === "Try again")!;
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
});
