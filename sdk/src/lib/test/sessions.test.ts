import { afterEach, beforeEach, expect, mock, test } from "bun:test";
import { encodeURLSafe } from "@stablelib/base64";
import type { PcrConfig } from "../pcr";
import {
  fetchSessions,
  getApiClientApp,
  getApiPcrConfig,
  getApiUrl,
  refreshToken,
  revokeOtherSessions,
  revokeSession,
  setApiUrl,
  type RevokeOtherSessionsResponse,
  type RevokeSessionResponse,
  type SessionListResponse
} from "../api";
import { clearTransportV2Credentials, installTransportV2Credentials } from "../transportV2/auth";
import {
  transportV2Runtime,
  type TransportV2RuntimeRequest,
  type TransportV2RuntimeResponse
} from "../transportV2/runtime";

const apiUrl = "https://sessions.example.com";
const pcrConfig: PcrConfig = { environment: "development", remoteAttestation: false };
const userId = "11111111-1111-4111-8111-111111111111";

const originalApiUrl = getApiUrl();
const originalApiPcrConfig = getApiPcrConfig();
const originalApiClientApp = getApiClientApp();
const originalRuntimeRequest = transportV2Runtime.request;

function segment(value: unknown): string {
  return encodeURLSafe(new TextEncoder().encode(JSON.stringify(value))).replace(/=+$/u, "");
}

function token(audience: string, sub = userId): string {
  return `${segment({ alg: "ES256K", typ: "JWT" })}.${segment({
    aud: audience,
    sub,
    exp: 4_000_000_000,
    tf: 2
  })}.${segment("signature")}`;
}

function installUserCredentials(sub = userId): void {
  installTransportV2Credentials(
    apiUrl,
    "user",
    token("urn:opensecret:internal:transport-v2:user:access-token", sub),
    token("urn:opensecret:internal:transport-v2:user:refresh-token", sub)
  );
}

function exchange(response: Response): TransportV2RuntimeResponse {
  return { response, rememberOAuthContinuation: () => {} };
}

function decodeBody(body: Uint8Array | undefined): unknown {
  if (!body) return undefined;
  return JSON.parse(new TextDecoder().decode(body));
}

beforeEach(() => {
  globalThis.localStorage.clear();
  globalThis.sessionStorage.clear();
  clearTransportV2Credentials(apiUrl);
  transportV2Runtime.clear();
  setApiUrl(apiUrl, pcrConfig);
});

afterEach(() => {
  transportV2Runtime.request = originalRuntimeRequest;
  transportV2Runtime.clear();
  clearTransportV2Credentials(apiUrl);
  setApiUrl(originalApiUrl, originalApiPcrConfig, originalApiClientApp);
  globalThis.localStorage.clear();
  globalThis.sessionStorage.clear();
});

test("fetchSessions calls GET /v1/sessions over Transport V2 and returns active and ended sessions", async () => {
  installUserCredentials();
  const payload: SessionListResponse = {
    sessions: [
      {
        session_id: "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa",
        category: "user",
        is_current: true,
        is_active: true,
        client_app: "chat",
        device_name: null,
        host_public_key: null,
        approved_at: 1_770_000_000,
        last_refreshed_at: 1_770_003_600,
        inactivity_expires_at: 1_772_595_600,
        absolute_expires_at: null,
        revoked_at: null,
        revocation_reason: null
      },
      {
        session_id: "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb",
        category: "managed_work_host",
        is_current: false,
        is_active: true,
        client_app: "managed_work_host",
        device_name: "Build Box",
        host_public_key: "a".repeat(64),
        approved_at: 1_769_900_000,
        last_refreshed_at: 1_770_001_000,
        inactivity_expires_at: 1_772_593_000,
        absolute_expires_at: 1_777_676_000,
        revoked_at: null,
        revocation_reason: null
      },
      {
        session_id: "cccccccc-cccc-4ccc-8ccc-cccccccccccc",
        category: "user",
        is_current: false,
        is_active: false,
        client_app: "work",
        device_name: null,
        host_public_key: null,
        approved_at: 1_769_000_000,
        last_refreshed_at: 1_769_500_000,
        inactivity_expires_at: 1_772_092_000,
        absolute_expires_at: null,
        revoked_at: 1_769_600_000,
        revocation_reason: "user_revoked_session"
      },
      {
        session_id: "eeeeeeee-eeee-4eee-8eee-eeeeeeeeeeee",
        category: "user",
        is_current: false,
        is_active: false,
        client_app: "chat",
        device_name: null,
        host_public_key: null,
        approved_at: 1_768_000_000,
        last_refreshed_at: 1_768_500_000,
        inactivity_expires_at: 1_771_092_000,
        absolute_expires_at: null,
        revoked_at: 1_768_600_000,
        revocation_reason: "session_limit_evicted"
      }
    ]
  };

  let seen: TransportV2RuntimeRequest | undefined;
  transportV2Runtime.request = mock(async (input) => {
    seen = input;
    return exchange(Response.json(payload));
  });

  await expect(fetchSessions(userId)).resolves.toEqual(payload);
  expect(seen?.request).toMatchObject({
    method: "GET",
    target: "/v1/sessions",
    credential: { kind: "bearer" },
    body: undefined
  });
});

test("fetchSessions tolerates older backends that omit is_active on SessionSummary", async () => {
  installUserCredentials();
  const payload: SessionListResponse = {
    sessions: [
      {
        session_id: "dddddddd-dddd-4ddd-8ddd-dddddddddddd",
        category: "user",
        is_current: true,
        client_app: "chat",
        device_name: null,
        host_public_key: null,
        approved_at: 1_770_000_000,
        last_refreshed_at: 1_770_003_600,
        inactivity_expires_at: 1_772_595_600,
        absolute_expires_at: null,
        revoked_at: null,
        revocation_reason: null
      }
    ]
  };

  transportV2Runtime.request = mock(async () => exchange(Response.json(payload)));

  const result = await fetchSessions(userId);
  expect(result).toEqual(payload);
  expect(result.sessions[0].is_active).toBeUndefined();
});

test("fetchSessions requires authentication and rejects mismatched expectedUserId", async () => {
  const request = mock(async () => exchange(Response.json({ sessions: [] })));
  transportV2Runtime.request = request;

  await expect(fetchSessions()).rejects.toThrow("No access token available");
  expect(request).toHaveBeenCalledTimes(0);

  installUserCredentials(userId);
  await expect(fetchSessions("22222222-2222-4222-8222-222222222222")).rejects.toThrow();
  expect(request).toHaveBeenCalledTimes(0);
});

test("revokeSession calls POST /v1/sessions/:session_id/revoke with no body", async () => {
  installUserCredentials();
  const targetId = "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb";
  const payload: RevokeSessionResponse = {
    session_id: targetId,
    category: "managed_work_host",
    revoked_at: 1_770_010_000
  };

  let seen: TransportV2RuntimeRequest | undefined;
  transportV2Runtime.request = mock(async (input) => {
    seen = input;
    return exchange(Response.json(payload));
  });

  await expect(revokeSession(` ${targetId} `, userId)).resolves.toEqual(payload);
  expect(seen?.request).toMatchObject({
    method: "POST",
    target: `/v1/sessions/${targetId}/revoke`,
    credential: { kind: "bearer" },
    body: undefined
  });
});

test("revokeSession rejects an empty session ID before dispatching a request", async () => {
  installUserCredentials();
  const request = mock(async () =>
    exchange(
      Response.json({
        session_id: "unused",
        category: "user",
        revoked_at: 1_770_010_000
      })
    )
  );
  transportV2Runtime.request = request;

  await expect(revokeSession("   ")).rejects.toThrow("Session ID is required");
  expect(request).toHaveBeenCalledTimes(0);
});

test("revokeOtherSessions defaults include_managed_hosts to false and supports explicit false/true", async () => {
  installUserCredentials();
  const responses: RevokeOtherSessionsResponse[] = [
    {
      revoked_count: 2,
      revoked_user_count: 2,
      revoked_managed_host_count: 0,
      revoked_at: 1_770_020_000
    },
    {
      revoked_count: 1,
      revoked_user_count: 1,
      revoked_managed_host_count: 0,
      revoked_at: 1_770_020_100
    },
    {
      revoked_count: 3,
      revoked_user_count: 1,
      revoked_managed_host_count: 2,
      revoked_at: 1_770_020_200
    }
  ];
  const seenRequests: Array<{
    method: string;
    target: string;
    credentialKind?: string;
    body: unknown;
  }> = [];
  let callIndex = 0;

  transportV2Runtime.request = mock(async (input) => {
    seenRequests.push({
      method: input.request.method,
      target: input.request.target,
      credentialKind: input.request.credential?.kind,
      body: decodeBody(input.request.body)
    });
    return exchange(Response.json(responses[callIndex++]));
  });

  await expect(revokeOtherSessions(undefined, userId)).resolves.toEqual(responses[0]);
  await expect(revokeOtherSessions({ include_managed_hosts: false }, userId)).resolves.toEqual(
    responses[1]
  );
  await expect(revokeOtherSessions({ include_managed_hosts: true }, userId)).resolves.toEqual(
    responses[2]
  );

  expect(seenRequests).toHaveLength(3);
  for (const req of seenRequests) {
    expect(req.method).toBe("POST");
    expect(req.target).toBe("/v1/sessions/revoke-others");
    expect(req.credentialKind).toBe("bearer");
  }
  expect(seenRequests[0].body).toEqual({ include_managed_hosts: false });
  expect(seenRequests[1].body).toEqual({ include_managed_hosts: false });
  expect(seenRequests[2].body).toEqual({ include_managed_hosts: true });
});

test("revokeOtherSessions propagates server error messages and respects expectedUserId", async () => {
  installUserCredentials();
  transportV2Runtime.request = mock(async () =>
    exchange(Response.json({ message: "Invalid JWT" }, { status: 401 }))
  );

  await expect(revokeOtherSessions({ include_managed_hosts: false }, userId)).rejects.toThrow(
    "Invalid JWT"
  );
  await expect(
    revokeOtherSessions({ include_managed_hosts: false }, "22222222-2222-4222-8222-222222222222")
  ).rejects.toThrow();
});

test("refreshToken forwards configured x-maple-client-app on POST /refresh for legacy upgrades", async () => {
  setApiUrl(apiUrl, pcrConfig, "chat");
  installUserCredentials();

  const upgradedAccess = token("urn:opensecret:internal:transport-v2:user:access-token", userId);
  const upgradedRefresh = token("urn:opensecret:internal:transport-v2:user:refresh-token", userId);
  let seen: TransportV2RuntimeRequest | undefined;
  transportV2Runtime.request = mock(async (input) => {
    seen = input;
    return exchange(
      Response.json({ access_token: upgradedAccess, refresh_token: upgradedRefresh })
    );
  });

  await expect(refreshToken()).resolves.toEqual({
    access_token: upgradedAccess,
    refresh_token: upgradedRefresh
  });
  expect(seen?.request).toMatchObject({
    method: "POST",
    target: "/refresh",
    headers: [{ name: "x-maple-client-app", value: "chat" }],
    credential: { kind: "resumption" }
  });
});
