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
  rotateRecoveryCode,
  setApiUrl
} from "../api";
import type { PcrConfig } from "../pcr";
import {
  clearTransportV2CredentialsIfCurrent,
  installTransportV2Credentials,
  readTransportV2Credentials,
  snapshotTransportV2Auth
} from "../transportV2/auth";
import { transportV2Runtime, type TransportV2RuntimeRequest } from "../transportV2/runtime";
import { RecoveryCodeFormatError } from "../recoveryCode";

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
let respond: () => Response | Promise<Response>;
let restoreRequest: () => void;
let previousApiUrl: string;
let previousPcrConfig: PcrConfig;

function base64Url(value: string | Uint8Array): string {
  return Buffer.from(value).toString("base64url");
}

function userToken(purpose: "access" | "refresh", principalId: string): string {
  const audience =
    purpose === "access"
      ? "urn:opensecret:internal:transport-v2:user:access-token"
      : "urn:opensecret:internal:transport-v2:user:refresh-token";
  return [
    base64Url(JSON.stringify({ alg: "ES256K", typ: "JWT" })),
    base64Url(JSON.stringify({ aud: audience, sub: principalId, exp: 2_000_000_000, tf: 2 })),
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
  const request = spyOn(transportV2Runtime, "request").mockImplementation(async (input) => {
    // The encrypted API clears request bytes after the call; keep a copy.
    const body = input.request.body ? new Uint8Array(input.request.body) : undefined;
    seen.push({
      request: { ...input.request, body },
      body: body ? JSON.parse(new TextDecoder().decode(body)) : undefined
    });
    return { response: await respond(), rememberOAuthContinuation() {} };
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
    respond = () => jsonResponse({ message: "Password reset successful." });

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
      jsonResponse({ message: "Password reset successful.", passkey_login_required: true });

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
      return jsonResponse({ message: "Password reset successful.", passkey_login_required: true });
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
      return jsonResponse({ message: "Password reset successful." });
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

  test("a reset rejects a replacement pair minted for a different account", async () => {
    signIn("user-1");
    respond = () =>
      jsonResponse({
        message: "Password reset successful.",
        access_token: userToken("access", "user-2"),
        refresh_token: userToken("refresh", "user-2")
      });

    await expect(
      completePasswordReset(EMAIL, RESET_CODE, RESET_SECRET, "new-password", CLIENT_ID, {
        mode: "preserve",
        recoveryCode: RECOVERY_CODE
      })
    ).rejects.toMatchObject({ code: "chat_account_credential_mismatch" });
    expect(readTransportV2Credentials(API_URL, "user")?.principalId).toBe("user-1");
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
    ).rejects.toMatchObject({ code: "chat_account_credential_mismatch" });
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
