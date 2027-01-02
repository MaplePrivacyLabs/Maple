import { afterEach, beforeEach, describe, expect, spyOn, test } from "bun:test";
import {
  completePasswordReset,
  confirmPasswordReset,
  disableRecoveryCode,
  enrollRecoveryCode,
  fetchPasswordResetOptions,
  fetchRecoveryCodeStatus,
  getApiPcrConfig,
  getApiUrl,
  refreshToken,
  rotateRecoveryCode,
  setApiUrl
} from "../api";
import type { PcrConfig } from "../pcr";
import {
  clearTransportV2Credentials,
  clearTransportV2CredentialsIfCurrent,
  installTransportV2Credentials,
  readTransportV2Credentials,
  snapshotTransportV2Auth,
  subscribeTransportV2AuthInvalidation,
  TransportV2AuthorityChangedError
} from "../transportV2/auth";
import { transportV2Runtime, type TransportV2RuntimeRequest } from "../transportV2/runtime";
import { RecoveryCodeFormatError } from "../recoveryCode";
import { PasswordResetSignInChangedError } from "../credentialIdentity";

const API_URL = "https://recovery.example.test/backend";
const CLIENT_ID = "00000000-0000-4000-8000-000000000001";
const EMAIL = "user@example.test";
const RESET_CODE = "ABCD1234";
const RESET_SECRET = "client-reset-secret";
const RECOVERY_CODE =
  "MPLRC1-0000-0000-0000-0000-0000-0000-0000-0000-0000-0000-0000-0000-0000-39YZ-VTQZ";
const PROOF = {
  email: EMAIL,
  alphanumeric_code: RESET_CODE,
  plaintext_secret: RESET_SECRET,
  client_id: CLIENT_ID
};

type SeenRequest = {
  request: TransportV2RuntimeRequest["request"];
  body: unknown;
};

let seen: SeenRequest[];
let respond: (request: TransportV2RuntimeRequest["request"]) => Response | Promise<Response>;
/** Runs where the runtime would establish a session, before sealing the request. */
let handshake: () => void;
let restoreRequest: () => void;
let previousApiUrl: string;
let previousPcrConfig: PcrConfig;

function base64Url(value: string | Uint8Array): string {
  return Buffer.from(value).toString("base64url");
}

/**
 * A refresh keeps the signed-in durable session; any other tag is a sign-in or
 * replacement that the server issues under a new session.
 */
function sessionFor(principalId: string, tag: string): string {
  return `${principalId}:${["", "existing", "refreshed"].includes(tag) ? "signed-in" : tag}`;
}

function userToken(purpose: "access" | "refresh", principalId: string, tag = ""): string {
  const audience =
    purpose === "access"
      ? "urn:opensecret:internal:transport-v2:user:access-token"
      : "urn:opensecret:internal:transport-v2:user:refresh-token";
  return [
    base64Url(JSON.stringify({ alg: "ES256K", typ: "JWT" })),
    base64Url(
      JSON.stringify({
        aud: audience,
        sub: principalId,
        sid: sessionFor(principalId, tag),
        exp: 2_000_000_000,
        tf: 2,
        jti: tag
      })
    ),
    base64Url(new Uint8Array(64).fill(0x5a))
  ].join(".");
}

function deferred<T>(): {
  promise: Promise<T>;
  resolve: (value: T) => void;
  reject: (reason?: unknown) => void;
} {
  let resolve!: (value: T) => void;
  let reject!: (reason?: unknown) => void;
  const promise = new Promise<T>((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

function signIn(principalId: string): void {
  installTransportV2Credentials(
    API_URL,
    "user",
    userToken("access", principalId),
    userToken("refresh", principalId),
    undefined,
    { bumpAuthorityEpoch: true }
  );
}

function jsonResponse(value: unknown, init?: ResponseInit): Response {
  return new Response(JSON.stringify(value), {
    ...init,
    headers: { "content-type": "application/json", ...init?.headers }
  });
}

beforeEach(() => {
  globalThis.localStorage.clear();
  previousApiUrl = getApiUrl();
  previousPcrConfig = getApiPcrConfig();
  setApiUrl(API_URL, { environment: "development" });
  seen = [];
  respond = () => jsonResponse({});
  handshake = () => {};
  const request = spyOn(transportV2Runtime, "request").mockImplementation(async (input) => {
    handshake();
    input.beforeSend?.();
    // The encrypted API clears request bytes after the call; keep a copy.
    const body = input.request.body ? new Uint8Array(input.request.body) : undefined;
    seen.push({
      request: { ...input.request, body },
      body: body ? JSON.parse(new TextDecoder().decode(body)) : undefined
    });
    return { response: await respond(input.request), rememberOAuthContinuation() {} };
  });
  restoreRequest = () => request.mockRestore();
});

afterEach(() => {
  restoreRequest();
  setApiUrl(previousApiUrl, previousPcrConfig);
  globalThis.localStorage.clear();
});

describe("V2 password reset", () => {
  test("options sends the reset proof anonymously", async () => {
    respond = () =>
      jsonResponse({
        recovery_enrolled: true,
        passkeys_enrolled: true,
        destructive_reset_available: true
      });

    const options = await fetchPasswordResetOptions(EMAIL, RESET_CODE, RESET_SECRET, CLIENT_ID);

    expect(options).toEqual({
      recovery_enrolled: true,
      passkeys_enrolled: true,
      destructive_reset_available: true
    });
    expect(seen).toHaveLength(1);
    expect(seen[0].request).toMatchObject({ method: "POST", target: "/password-reset/v2/options" });
    expect(seen[0].request.credential).toBeUndefined();
    expect(seen[0].body).toEqual({ proof: PROOF });
  });

  test("options normalizes a missing passkeys_enrolled field to false", async () => {
    respond = () =>
      jsonResponse({
        recovery_enrolled: true,
        destructive_reset_available: true
      });

    const options = await fetchPasswordResetOptions(EMAIL, RESET_CODE, RESET_SECRET, CLIENT_ID);

    expect(options).toEqual({
      recovery_enrolled: true,
      passkeys_enrolled: false,
      destructive_reset_available: true
    });
    expect(options.passkeys_enrolled).toBe(false);
  });

  test("preserving completion sends the recovery code and installs the new tokens", async () => {
    const accessToken = userToken("access", "user-1");
    const refreshToken = userToken("refresh", "user-1");
    respond = () =>
      jsonResponse({
        message: "Password reset successful.",
        access_token: accessToken,
        refresh_token: refreshToken
      });

    await completePasswordReset(EMAIL, RESET_CODE, RESET_SECRET, "new-password", CLIENT_ID, {
      mode: "preserve",
      recoveryCode: RECOVERY_CODE
    });

    expect(seen[0].request).toMatchObject({
      method: "POST",
      target: "/password-reset/v2/complete"
    });
    expect(seen[0].request.credential).toBeUndefined();
    expect(seen[0].body).toEqual({
      proof: PROOF,
      new_password: "new-password",
      mode: { preserve: { recovery_code: RECOVERY_CODE } }
    });
    expect(readTransportV2Credentials(API_URL, "user")).toMatchObject({
      principalId: "user-1",
      accessToken,
      refreshToken
    });
  });

  test("destructive completion sends the data-loss acknowledgment", async () => {
    respond = () =>
      jsonResponse({
        message: "Password reset successful.",
        access_token: userToken("access", "user-1"),
        refresh_token: userToken("refresh", "user-1")
      });

    await completePasswordReset(EMAIL, RESET_CODE, RESET_SECRET, "new-password", CLIENT_ID, {
      mode: "destructive",
      acknowledgeDataLoss: true
    });

    expect(seen[0].body).toEqual({
      proof: PROOF,
      new_password: "new-password",
      mode: { destructive: { acknowledge_data_loss: true } }
    });
  });

  test("normalizes a standalone recovery code before sending", async () => {
    respond = () =>
      jsonResponse({
        message: "Password reset successful.",
        access_token: userToken("access", "user-1"),
        refresh_token: userToken("refresh", "user-1")
      });
    await completePasswordReset(EMAIL, RESET_CODE, RESET_SECRET, "new-password", CLIENT_ID, {
      mode: "preserve",
      recoveryCode: `${RECOVERY_CODE.toLowerCase().replace(/0/g, "o")}\r\n\t`
    });
    expect(seen[0].body).toEqual({
      proof: PROOF,
      new_password: "new-password",
      mode: { preserve: { recovery_code: RECOVERY_CODE } }
    });
  });

  test("rejects non-code strings before transport and credential installation", async () => {
    for (const recoveryCode of [
      "not a code",
      RECOVERY_CODE.slice(0, -1) + "0",
      RECOVERY_CODE.replace("MPLRC1-0000", "MPLRC1-0001"),
      `Maple recovery code\n\n${RECOVERY_CODE}\n\nKeep this code private.`,
      `${RECOVERY_CODE}\nKeep this code private.`
    ]) {
      await expect(
        completePasswordReset(EMAIL, RESET_CODE, RESET_SECRET, "new-password", CLIENT_ID, {
          mode: "preserve",
          recoveryCode
        })
      ).rejects.toBeInstanceOf(RecoveryCodeFormatError);
    }
    expect(seen).toHaveLength(0);
    expect(readTransportV2Credentials(API_URL, "user")).toBeNull();
  });

  test("a rejected completion keeps its status and installs no credentials", async () => {
    respond = () => jsonResponse({ error: "Bad Request" }, { status: 400 });

    const error = await completePasswordReset(
      EMAIL,
      RESET_CODE,
      RESET_SECRET,
      "new-password",
      CLIENT_ID,
      { mode: "preserve", recoveryCode: RECOVERY_CODE }
    ).catch((caught: unknown) => caught);

    expect(error).toMatchObject({ status: 400 });
    expect(readTransportV2Credentials(API_URL, "user")).toBeNull();
  });

  test("recover_passkeys mode sends the removal mode and installs no credentials", async () => {
    installTransportV2Credentials(
      API_URL,
      "user",
      userToken("access", "user-1"),
      userToken("refresh", "user-1")
    );
    respond = () => jsonResponse({ message: "Password reset successful.", user_id: "user-1" });

    const response = await completePasswordReset(
      EMAIL,
      RESET_CODE,
      RESET_SECRET,
      "new-password",
      CLIENT_ID,
      { mode: "recover_passkeys", recoveryCode: RECOVERY_CODE }
    );

    expect(seen[0].request).toMatchObject({
      method: "POST",
      target: "/password-reset/v2/complete"
    });
    expect(seen[0].body).toEqual({
      allow_tokenless_completion: true,
      proof: PROOF,
      new_password: "new-password",
      mode: { recover_passkeys: { recovery_code: RECOVERY_CODE } }
    });
    expect(response.access_token).toBeUndefined();
    expect(response.passkey_login_required).toBeUndefined();
    expect(readTransportV2Credentials(API_URL, "user")).toBeNull();
  });

  test("preserve on a passkey-protected account clears revoked local credentials and reports passkey_login_required", async () => {
    installTransportV2Credentials(
      API_URL,
      "user",
      userToken("access", "user-1"),
      userToken("refresh", "user-1")
    );
    respond = () =>
      jsonResponse({
        message: "Password reset successful.",
        passkey_login_required: true,
        user_id: "user-1"
      });

    const response = await completePasswordReset(
      EMAIL,
      RESET_CODE,
      RESET_SECRET,
      "new-password",
      CLIENT_ID,
      { mode: "preserve", recoveryCode: RECOVERY_CODE }
    );

    expect(response.passkey_login_required).toBe(true);
    expect(response.access_token).toBeUndefined();
    expect(readTransportV2Credentials(API_URL, "user")).toBeNull();
  });

  test("tokenless reset does not clear credentials installed by a concurrent sign-in for another user", async () => {
    installTransportV2Credentials(
      API_URL,
      "user",
      userToken("access", "user-1"),
      userToken("refresh", "user-1")
    );
    const otherAccess = userToken("access", "user-2");
    const otherRefresh = userToken("refresh", "user-2");
    respond = () => {
      installTransportV2Credentials(API_URL, "user", otherAccess, otherRefresh);
      return jsonResponse({
        message: "Password reset successful.",
        passkey_login_required: true,
        user_id: "user-1"
      });
    };

    await completePasswordReset(EMAIL, RESET_CODE, RESET_SECRET, "new-password", CLIENT_ID, {
      mode: "preserve",
      recoveryCode: RECOVERY_CODE
    });

    expect(readTransportV2Credentials(API_URL, "user")).toMatchObject({
      principalId: "user-2",
      accessToken: otherAccess,
      refreshToken: otherRefresh
    });
  });

  test("tokenless reset still clears local credentials after a same-account refresh while in flight", async () => {
    installTransportV2Credentials(
      API_URL,
      "user",
      userToken("access", "user-1"),
      userToken("refresh", "user-1")
    );
    respond = () => {
      installTransportV2Credentials(
        API_URL,
        "user",
        userToken("access", "user-1"),
        userToken("refresh", "user-1")
      );
      return jsonResponse({ message: "Password reset successful.", user_id: "user-1" });
    };

    await completePasswordReset(EMAIL, RESET_CODE, RESET_SECRET, "new-password", CLIENT_ID, {
      mode: "recover_passkeys",
      recoveryCode: RECOVERY_CODE
    });

    expect(readTransportV2Credentials(API_URL, "user")).toBeNull();
  });

  test("rejects malformed recovery codes for recover_passkeys before sending", async () => {
    await expect(
      completePasswordReset(EMAIL, RESET_CODE, RESET_SECRET, "new-password", CLIENT_ID, {
        mode: "recover_passkeys",
        recoveryCode: "not a code"
      })
    ).rejects.toBeInstanceOf(RecoveryCodeFormatError);
    expect(seen).toHaveLength(0);
  });

  test("the legacy confirm payload carries no recovery field", async () => {
    await confirmPasswordReset(EMAIL, RESET_CODE, RESET_SECRET, "new-password", CLIENT_ID);

    expect(seen[0].request.target).toBe("/password-reset/confirm");
    expect(seen[0].body).not.toHaveProperty("recovery_code");
  });
});

describe("recovery code management", () => {
  beforeEach(() => {
    installTransportV2Credentials(
      API_URL,
      "user",
      userToken("access", "user-1"),
      userToken("refresh", "user-1")
    );
  });

  test("status is an authenticated GET without a body", async () => {
    const status = {
      enrolled: true,
      issued_at: "2026-11-01T00:00:00Z",
      last_used_at: null,
      use_count: 0
    };
    respond = () => jsonResponse(status);

    expect(await fetchRecoveryCodeStatus()).toEqual(status);
    expect(seen[0].request).toMatchObject({
      method: "GET",
      target: "/protected/recovery-code",
      credential: { kind: "bearer" }
    });
    expect(seen[0].body).toBeUndefined();
  });

  test("enroll and rotate send the current password and return the one-time code", async () => {
    respond = () => jsonResponse({ recovery_code: RECOVERY_CODE });

    expect(await enrollRecoveryCode("current-password")).toEqual({ recovery_code: RECOVERY_CODE });
    expect(await rotateRecoveryCode("current-password")).toEqual({ recovery_code: RECOVERY_CODE });

    expect(seen.map(({ request }) => [request.method, request.target])).toEqual([
      ["POST", "/protected/recovery-code/enroll"],
      ["POST", "/protected/recovery-code/rotate"]
    ]);
    for (const { request, body } of seen) {
      expect(request.credential).toMatchObject({ kind: "bearer" });
      expect(body).toEqual({ current_password: "current-password" });
    }
  });

  test("disable sends a DELETE with the current password", async () => {
    respond = () => jsonResponse({ message: "Recovery disabled successfully" });

    await disableRecoveryCode("current-password");

    expect(seen[0].request).toMatchObject({
      method: "DELETE",
      target: "/protected/recovery-code",
      credential: { kind: "bearer" }
    });
    expect(seen[0].body).toEqual({ current_password: "current-password" });
  });

  test("an existing enrollment surfaces as a 409", async () => {
    respond = () => jsonResponse({ error: "Conflict" }, { status: 409 });

    await expect(enrollRecoveryCode("current-password")).rejects.toMatchObject({ status: 409 });
  });

  test("a different signed-in account is rejected before sending", async () => {
    await expect(enrollRecoveryCode("current-password", "user-2")).rejects.toThrow();
    expect(seen).toHaveLength(0);
  });

  test("a token-bearing reset installs when its predecessor was auto-cleared mid-flight", async () => {
    signIn("user-1");
    const predecessor = snapshotTransportV2Auth(API_URL, "user");
    const gate = deferred<Response>();
    let sawRequest = false;
    respond = () => {
      sawRequest = true;
      return gate.promise;
    };
    const pending = completePasswordReset(
      EMAIL,
      RESET_CODE,
      RESET_SECRET,
      "new-password",
      CLIENT_ID,
      { mode: "preserve", recoveryCode: RECOVERY_CODE }
    );
    while (!sawRequest) {
      await new Promise((resolve) => setImmediate(resolve));
    }

    expect(clearTransportV2CredentialsIfCurrent(predecessor)).toBe(true);
    expect(readTransportV2Credentials(API_URL, "user")).toBeNull();

    const accessToken = userToken("access", "user-1");
    const refreshToken = userToken("refresh", "user-1");
    gate.resolve(
      jsonResponse({
        message: "Password reset successful.",
        access_token: accessToken,
        refresh_token: refreshToken,
        user_id: "user-1"
      })
    );
    await expect(pending).resolves.toMatchObject({ message: "Password reset successful." });
    expect(readTransportV2Credentials(API_URL, "user")).toMatchObject({
      principalId: "user-1",
      accessToken
    });
  });

  test("a reset response whose user_id disagrees with the token subject is rejected", async () => {
    signIn("user-1");
    respond = () =>
      jsonResponse({
        message: "Password reset successful.",
        access_token: userToken("access", "user-1"),
        refresh_token: userToken("refresh", "user-1"),
        user_id: "user-2"
      });

    await expect(
      completePasswordReset(EMAIL, RESET_CODE, RESET_SECRET, "new-password", CLIENT_ID, {
        mode: "preserve",
        recoveryCode: RECOVERY_CODE
      })
    ).rejects.toThrow("The server reported a different account than its credentials name.");
    expect(readTransportV2Credentials(API_URL, "user")?.principalId).toBe("user-1");
  });

  test("a late refresh rejection for the pre-reset predecessor leaves the reset session intact", async () => {
    signIn("user-1");
    const predecessor = snapshotTransportV2Auth(API_URL, "user");
    const accessToken = userToken("access", "user-1");
    const refreshToken = userToken("refresh", "user-1");
    respond = () =>
      jsonResponse({
        message: "Password reset successful.",
        access_token: accessToken,
        refresh_token: refreshToken
      });

    await completePasswordReset(EMAIL, RESET_CODE, RESET_SECRET, "new-password", CLIENT_ID, {
      mode: "preserve",
      recoveryCode: RECOVERY_CODE
    });

    // A refresh that was already in flight against the predecessor now fails
    // with 401/403; it must not disturb the freshly installed reset session.
    expect(clearTransportV2CredentialsIfCurrent(predecessor)).toBe(false);
    expect(readTransportV2Credentials(API_URL, "user")).toMatchObject({
      principalId: "user-1",
      accessToken
    });
  });
});

describe("password reset negotiation and sign-in ownership", () => {
  const RESET_TARGET = "/password-reset/v2/complete";
  const OTHER_API_URL = "https://other-recovery.example.test/backend";
  const preserve = { mode: "preserve", recoveryCode: RECOVERY_CODE } as const;
  const resetSends = () => seen.filter((entry) => entry.request.target === RESET_TARGET);

  function upgradeRequired(): Response {
    return jsonResponse(
      { status: 426, error: "passkey_reset_upgrade_required", message: "Update required" },
      { status: 426, headers: { "x-opensecret-error-code": "passkey_reset_upgrade_required" } }
    );
  }

  function tokenlessResponse(userId: string): Response {
    return jsonResponse({
      message: "Password reset successful.",
      passkey_login_required: true,
      user_id: userId
    });
  }

  /** Tokens as a server predating passkey 2FA returns them: no `user_id`. */
  function masterTokenResponse(userId: string, tag: string): Response {
    return jsonResponse({
      message: "Password reset successful.",
      access_token: userToken("access", userId, tag),
      refresh_token: userToken("refresh", userId, tag)
    });
  }

  function candidateTokenResponse(userId: string, tag: string): Response {
    return jsonResponse({
      message: "Password reset successful.",
      access_token: userToken("access", userId, tag),
      refresh_token: userToken("refresh", userId, tag),
      user_id: userId
    });
  }

  function reset(
    completion: Parameters<typeof completePasswordReset>[5] = preserve,
    options?: { passkeys_enrolled: boolean }
  ) {
    return completePasswordReset(
      EMAIL,
      RESET_CODE,
      RESET_SECRET,
      "new-password",
      CLIENT_ID,
      completion,
      options
    );
  }

  function countInvalidations(): () => number {
    let count = 0;
    const unsubscribe = subscribeTransportV2AuthInvalidation(API_URL, "user", () => {
      count += 1;
    });
    cleanups.push(unsubscribe);
    return () => count;
  }

  async function untilSent(target: string): Promise<void> {
    while (!seen.some((entry) => entry.request.target === target)) {
      await new Promise((resolve) => setImmediate(resolve));
    }
  }

  let cleanups: (() => void)[] = [];
  afterEach(() => {
    for (const cleanup of cleanups) cleanup();
    cleanups = [];
  });

  test("ordinary completions omit the tokenless flag and install the token subject", async () => {
    for (const [completion, options] of [
      [preserve, undefined],
      [preserve, { passkeys_enrolled: false }],
      [{ mode: "destructive", acknowledgeDataLoss: true }, undefined]
    ] as const) {
      globalThis.localStorage.clear();
      seen = [];
      respond = () => masterTokenResponse("user-1", "reset");

      await reset(completion, options);

      expect(resetSends()).toHaveLength(1);
      expect(resetSends()[0].body).not.toHaveProperty("allow_tokenless_completion");
      expect(readTransportV2Credentials(API_URL, "user")).toMatchObject({
        principalId: "user-1",
        accessToken: userToken("access", "user-1", "reset")
      });
    }
  });

  test("passkey accounts and lost-passkey recovery send the tokenless flag up front", async () => {
    for (const [completion, options] of [
      [preserve, { passkeys_enrolled: true }],
      [{ mode: "recover_passkeys", recoveryCode: RECOVERY_CODE }, undefined]
    ] as const) {
      seen = [];
      respond = () => tokenlessResponse("user-1");

      await reset(completion, options);

      expect(resetSends()).toHaveLength(1);
      expect(resetSends()[0].body).toMatchObject({ allow_tokenless_completion: true });
    }
  });

  test("an upgrade refusal retries once with the flag when the sign-in is unchanged", async () => {
    signIn("user-1");
    let calls = 0;
    respond = () => (++calls === 1 ? upgradeRequired() : tokenlessResponse("user-1"));

    const response = await reset();

    expect(response.passkey_login_required).toBe(true);
    expect(resetSends().map((entry) => entry.body)).toEqual([
      expect.not.objectContaining({ allow_tokenless_completion: expect.anything() }),
      expect.objectContaining({ allow_tokenless_completion: true })
    ]);
    expect(readTransportV2Credentials(API_URL, "user")).toBeNull();
  });

  test("an upgrade refusal to a request that already sent the flag is not retried", async () => {
    respond = () => upgradeRequired();

    await expect(reset(preserve, { passkeys_enrolled: true })).rejects.toMatchObject({
      status: 426
    });
    expect(resetSends()).toHaveLength(1);
  });

  for (const [name, change, expectedPrincipal] of [
    ["a sign-out", () => clearTransportV2Credentials(API_URL, "user"), null],
    ["a same-account re-login", () => signIn("user-1"), "user-1"],
    ["a switch to another account", () => signIn("user-2"), "user-2"],
    [
      "a same-session refresh",
      () => {
        installTransportV2Credentials(
          API_URL,
          "user",
          userToken("access", "user-1", "refreshed"),
          userToken("refresh", "user-1", "refreshed"),
          snapshotTransportV2Auth(API_URL, "user")
        );
      },
      "user-1"
    ],
    [
      "an API origin change",
      () => setApiUrl(OTHER_API_URL, { environment: "development" }),
      "user-1"
    ]
  ] as const) {
    test(`${name} during an upgrade refusal aborts without retrying`, async () => {
      signIn("user-1");
      respond = () => {
        change();
        return upgradeRequired();
      };

      await expect(reset()).rejects.toBeInstanceOf(TransportV2AuthorityChangedError);

      expect(resetSends()).toHaveLength(1);
      expect(readTransportV2Credentials(API_URL, "user")?.principalId ?? null).toBe(
        expectedPrincipal
      );
    });

    test(`${name} while the retry's session is established aborts before it is sent`, async () => {
      signIn("user-1");
      respond = () => upgradeRequired();
      let handshakes = 0;
      handshake = () => {
        handshakes += 1;
        const establishingRetry = handshakes === 2;
        if (establishingRetry) change();
      };

      await expect(reset()).rejects.toBeInstanceOf(TransportV2AuthorityChangedError);

      expect(resetSends()).toHaveLength(1);
      expect(readTransportV2Credentials(API_URL, "user")?.principalId ?? null).toBe(
        expectedPrincipal
      );
    });
  }

  for (const [name, signedIn, change] of [
    [
      "an API origin change while signed in",
      true,
      () => setApiUrl(OTHER_API_URL, { environment: "development" })
    ],
    [
      "an API origin change while signed out",
      false,
      () => setApiUrl(OTHER_API_URL, { environment: "development" })
    ],
    [
      "a PCR policy change while signed in",
      true,
      () => setApiUrl(API_URL, { environment: "production" })
    ]
  ] as const) {
    test(`a token-bearing reset never installs after ${name}`, async () => {
      if (signedIn) signIn("user-1");
      const before = readTransportV2Credentials(API_URL, "user");
      respond = () => {
        change();
        return candidateTokenResponse("user-1", "reset");
      };

      await expect(reset()).rejects.toBeInstanceOf(TransportV2AuthorityChangedError);

      expect(readTransportV2Credentials(API_URL, "user")).toEqual(before);
    });
  }

  test("a tokenless reset started signed out leaves a sign-in from another tab alone", async () => {
    respond = () => {
      // Another tab writes shared storage without moving this tab's epoch.
      installTransportV2Credentials(
        API_URL,
        "user",
        userToken("access", "user-1", "other-tab"),
        userToken("refresh", "user-1", "other-tab")
      );
      return tokenlessResponse("user-1");
    };

    await reset(preserve, { passkeys_enrolled: true });

    expect(readTransportV2Credentials(API_URL, "user")?.accessToken).toBe(
      userToken("access", "user-1", "other-tab")
    );
  });

  test("a tokenless reset of another account leaves the signed-in account alone", async () => {
    signIn("user-2");
    const before = readTransportV2Credentials(API_URL, "user");
    const invalidations = countInvalidations();
    respond = () => tokenlessResponse("user-1");

    await reset(preserve, { passkeys_enrolled: true });

    expect(readTransportV2Credentials(API_URL, "user")).toEqual(before);
    expect(invalidations()).toBe(0);
  });

  test("a tokenless reset keeps a same-account sign-in made while it was in flight", async () => {
    signIn("user-1");
    respond = () => {
      installTransportV2Credentials(
        API_URL,
        "user",
        userToken("access", "user-1", "newer-login"),
        userToken("refresh", "user-1", "newer-login"),
        undefined,
        { bumpAuthorityEpoch: true }
      );
      return tokenlessResponse("user-1");
    };

    await reset(preserve, { passkeys_enrolled: true });

    expect(readTransportV2Credentials(API_URL, "user")?.accessToken).toBe(
      userToken("access", "user-1", "newer-login")
    );
  });

  for (const [shape, response] of [
    ["an older server", masterTokenResponse],
    ["a current server", candidateTokenResponse]
  ] as const) {
    test(`a token-bearing reset from ${shape} never replaces another signed-in account`, async () => {
      signIn("user-2");
      const before = readTransportV2Credentials(API_URL, "user");
      const invalidations = countInvalidations();
      respond = () => response("user-1", "reset");

      const rejection = reset();
      await expect(rejection).rejects.toBeInstanceOf(PasswordResetSignInChangedError);
      await expect(rejection).rejects.toMatchObject({
        code: "chat_account_credential_mismatch",
        userId: "user-1"
      });

      expect(readTransportV2Credentials(API_URL, "user")).toEqual(before);
      expect(invalidations()).toBe(0);
    });

    test(`another account's rejected refresh never lets a reset from ${shape} install`, async () => {
      signIn("user-2");
      const invalidations = countInvalidations();
      const resetGate = deferred<Response>();
      respond = (request) =>
        request.target === "/refresh"
          ? jsonResponse({ status: 401, message: "Unauthorized" }, { status: 401 })
          : resetGate.promise;
      const pending = reset();
      await untilSent(RESET_TARGET);

      await expect(refreshToken()).rejects.toThrow();
      expect(readTransportV2Credentials(API_URL, "user")).toBeNull();
      resetGate.resolve(response("user-1", "reset"));

      await expect(pending).rejects.toMatchObject({ code: "chat_account_credential_mismatch" });
      expect(readTransportV2Credentials(API_URL, "user")).toBeNull();
      expect(invalidations()).toBe(1);
    });
  }

  describe("token-bearing reset racing a refresh of the same session", () => {
    const resetAccess = userToken("access", "user-1", "reset");
    let resetGate: ReturnType<typeof deferred<Response>>;
    let refreshGate: ReturnType<typeof deferred<Response>>;

    beforeEach(() => {
      signIn("user-1");
      resetGate = deferred<Response>();
      refreshGate = deferred<Response>();
      respond = (request) =>
        request.target === "/refresh" ? refreshGate.promise : resetGate.promise;
    });

    const refreshed = () =>
      jsonResponse({
        access_token: userToken("access", "user-1", "refreshed"),
        refresh_token: userToken("refresh", "user-1", "refreshed")
      });
    const rejected = (status: 401 | 403) =>
      jsonResponse({ status, message: "Unauthorized" }, { status });

    test("a refresh that lands first does not block the reset session", async () => {
      const pendingReset = reset();
      const pendingRefresh = refreshToken();
      await untilSent(RESET_TARGET);
      refreshGate.resolve(refreshed());
      await pendingRefresh;
      resetGate.resolve(candidateTokenResponse("user-1", "reset"));

      await pendingReset;
      expect(readTransportV2Credentials(API_URL, "user")?.accessToken).toBe(resetAccess);
    });

    test("a refresh that lands after the reset cannot overwrite it", async () => {
      const pendingRefresh = refreshToken();
      const pendingReset = reset();
      await untilSent(RESET_TARGET);
      resetGate.resolve(masterTokenResponse("user-1", "reset"));
      await pendingReset;
      refreshGate.resolve(refreshed());

      await expect(pendingRefresh).rejects.toBeInstanceOf(TransportV2AuthorityChangedError);
      expect(readTransportV2Credentials(API_URL, "user")?.accessToken).toBe(resetAccess);
    });

    for (const status of [401, 403] as const) {
      test(`a ${status} refresh rejection before the reset lets the replacement install`, async () => {
        const pendingReset = reset();
        await untilSent(RESET_TARGET);
        refreshGate.resolve(rejected(status));
        await expect(refreshToken()).rejects.toThrow();
        expect(readTransportV2Credentials(API_URL, "user")).toBeNull();
        resetGate.resolve(masterTokenResponse("user-1", "reset"));

        await pendingReset;
        expect(readTransportV2Credentials(API_URL, "user")?.accessToken).toBe(resetAccess);
      });

      test(`a ${status} refresh rejection after the reset leaves the replacement`, async () => {
        const pendingRefresh = refreshToken();
        const pendingReset = reset();
        await untilSent(RESET_TARGET);
        resetGate.resolve(candidateTokenResponse("user-1", "reset"));
        await pendingReset;
        refreshGate.resolve(rejected(status));

        await expect(pendingRefresh).rejects.toThrow();
        expect(readTransportV2Credentials(API_URL, "user")?.accessToken).toBe(resetAccess);
      });
    }

    test("a sign-out between a refresh rejection and the reset keeps the client signed out", async () => {
      const pendingReset = reset();
      await untilSent(RESET_TARGET);
      refreshGate.resolve(rejected(401));
      await expect(refreshToken()).rejects.toThrow();
      clearTransportV2Credentials(API_URL, "user");
      resetGate.resolve(masterTokenResponse("user-1", "reset"));

      await expect(pendingReset).rejects.toBeInstanceOf(TransportV2AuthorityChangedError);
      expect(readTransportV2Credentials(API_URL, "user")).toBeNull();
    });
  });

  test("a refresh rejection is forgotten once the sign-in changes", async () => {
    signIn("user-2");
    respond = () => jsonResponse({ status: 401, message: "Unauthorized" }, { status: 401 });
    await expect(refreshToken()).rejects.toThrow();
    // Storage lost with the slot's revision history, then a new sign-in that
    // lands on the revision the rejected session had.
    globalThis.localStorage.clear();
    signIn("user-1");
    const refreshGate = deferred<Response>();
    respond = (request) =>
      request.target === "/refresh"
        ? refreshGate.promise
        : candidateTokenResponse("user-1", "reset");
    const pendingRefresh = refreshToken();
    await reset();
    refreshGate.resolve(
      jsonResponse({
        access_token: userToken("access", "user-1", "refreshed"),
        refresh_token: userToken("refresh", "user-1", "refreshed")
      })
    );

    await expect(pendingRefresh).rejects.toBeInstanceOf(TransportV2AuthorityChangedError);
    expect(readTransportV2Credentials(API_URL, "user")?.accessToken).toBe(
      userToken("access", "user-1", "reset")
    );
  });

  test("a sign-in and sign-out during a signed-out reset discards the replacement", async () => {
    const resetGate = deferred<Response>();
    respond = () => resetGate.promise;
    const pending = reset();
    await untilSent(RESET_TARGET);
    signIn("user-1");
    clearTransportV2Credentials(API_URL, "user");
    resetGate.resolve(masterTokenResponse("user-1", "reset"));

    await expect(pending).rejects.toBeInstanceOf(TransportV2AuthorityChangedError);
    expect(readTransportV2Credentials(API_URL, "user")).toBeNull();
  });
});
