import { afterEach, beforeEach, describe, expect, mock, spyOn, test } from "bun:test";
import {
  changePassword,
  disableRecoveryCode,
  enrollRecoveryCode,
  fetchLogin,
  fetchUser,
  finishPasskeyLogin,
  finishPasskeyRegistration,
  finishPasskeyStepUp,
  getApiPcrConfig,
  getApiUrl,
  isPasskey2faRequiredError,
  listPasskeys,
  loginV2,
  renamePasskey,
  deletePasskey,
  rotateRecoveryCode,
  setApiUrl,
  startPasskeyRegistration,
  startPasskeyStepUp
} from "../api";
import type { PcrConfig } from "../pcr";
import { TransportV2Client } from "../transportV2/client";
import type { TransportV2Request } from "../transportV2/protocol";
import {
  clearTransportV2Credentials,
  clearTransportV2CredentialsIfCurrent,
  installTransportV2Credentials,
  readTransportV2Credentials,
  snapshotTransportV2Auth,
  subscribeTransportV2AuthInvalidation,
  TransportV2AuthorityChangedError
} from "../transportV2/auth";
import { isAccountCredentialMismatchError } from "../credentialIdentity";
import {
  TransportV2PasskeyRestartRequired,
  TransportV2Runtime,
  transportV2Runtime,
  type TransportV2RuntimeRequest
} from "../transportV2/runtime";
import { TransportV2UntrustedRecoveryHint } from "../transportV2/session";
import {
  decodePasskeyCreationOptions,
  decodePasskeyRequestOptions,
  encodePasskeyAssertion,
  encodePasskeyRegistration,
  type PasskeyCreationOptionsJSON,
  type PasskeyRequestOptionsJSON
} from "../webauthn";

const API_URL = "https://passkeys.example.test/backend";
const CLIENT_ID = "00000000-0000-4000-8000-000000000001";
const EMAIL = "user@example.test";
const CHALLENGE_ID = "challenge-1";
const MINUTE_MS = 60_000;

// "AQID" is bytes 1, 2, 3; "BAUG" is 4, 5, 6.
const REQUEST_OPTIONS: PasskeyRequestOptionsJSON = {
  challenge: "AQID",
  timeout: 300_000,
  rpId: "localhost",
  allowCredentials: [{ type: "public-key", id: "BAUG", transports: ["usb", "internal"] }],
  userVerification: "preferred"
};

const CREATION_OPTIONS: PasskeyCreationOptionsJSON = {
  rp: { id: "localhost", name: "Maple (Local)" },
  user: { id: "BAUG", name: EMAIL, displayName: EMAIL },
  challenge: "AQID",
  pubKeyCredParams: [
    { type: "public-key", alg: -35 },
    { type: "public-key", alg: -7 },
    { type: "public-key", alg: -257 }
  ],
  timeout: 300_000,
  excludeCredentials: [{ type: "public-key", id: "BAUG" }],
  authenticatorSelection: { userVerification: "preferred", residentKey: "discouraged" },
  attestation: "none"
};

const ASSERTION = {
  id: "BAUG",
  rawId: "BAUG",
  type: "public-key",
  response: { authenticatorData: "AQID", clientDataJSON: "AQID", signature: "AQID" }
};

const ATTESTATION = {
  id: "BAUG",
  rawId: "BAUG",
  type: "public-key",
  response: { attestationObject: "AQID", clientDataJSON: "AQID", transports: ["internal"] }
};

function base64Url(value: string | Uint8Array): string {
  return Buffer.from(value).toString("base64url");
}

function userToken(
  purpose: "access" | "refresh",
  principalId: string,
  expiresAt: number = 2_000_000_000
): string {
  const audience =
    purpose === "access"
      ? "urn:opensecret:internal:transport-v2:user:access-token"
      : "urn:opensecret:internal:transport-v2:user:refresh-token";
  return [
    base64Url(JSON.stringify({ alg: "ES256K", typ: "JWT" })),
    base64Url(JSON.stringify({ aud: audience, sub: principalId, exp: expiresAt, tf: 2 })),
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

/** Installs credentials whose access token expires within the SDK's refresh skew. */
function signInExpiringSoon(principalId: string): void {
  const soon = Math.floor(Date.now() / 1000) + 5;
  installTransportV2Credentials(
    API_URL,
    "user",
    userToken("access", principalId, soon),
    userToken("refresh", principalId)
  );
}

function jsonResponse(value: unknown, init?: ResponseInit): Response {
  return new Response(JSON.stringify(value), {
    ...init,
    headers: { "content-type": "application/json", ...init?.headers }
  });
}

function bytes(...values: number[]): ArrayBuffer {
  return new Uint8Array(values).buffer;
}

describe("passkey SDK calls", () => {
  type SeenRequest = { request: TransportV2RuntimeRequest["request"]; body: unknown };

  let seen: SeenRequest[];
  let respond: () => Response | Promise<Response>;
  let restoreRequest: () => void;
  let previousApiUrl: string;
  let previousPcrConfig: PcrConfig;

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
    const assertFinish = spyOn(transportV2Runtime, "assertPasskeyFinishSession").mockImplementation(
      () => {}
    );
    restoreRequest = () => {
      request.mockRestore();
      assertFinish.mockRestore();
    };
  });

  afterEach(() => {
    restoreRequest();
    setApiUrl(previousApiUrl, previousPcrConfig);
    globalThis.localStorage.clear();
  });

  describe("loginV2", () => {
    test("an account without passkeys is signed in and its tokens installed", async () => {
      const accessToken = userToken("access", "user-1");
      const refreshToken = userToken("refresh", "user-1");
      respond = () =>
        jsonResponse({
          status: "authenticated",
          id: "user-1",
          email: EMAIL,
          access_token: accessToken,
          refresh_token: refreshToken
        });

      const result = await loginV2(EMAIL, "password", CLIENT_ID);

      expect(result.status).toBe("authenticated");
      expect(seen[0].request).toMatchObject({ method: "POST", target: "/login/v2" });
      expect(seen[0].body).toEqual({ email: EMAIL, password: "password", client_id: CLIENT_ID });
      expect(readTransportV2Credentials(API_URL, "user")).toMatchObject({
        principalId: "user-1",
        accessToken,
        refreshToken
      });
    });

    test("an account with passkeys gets the challenge and no tokens", async () => {
      respond = () =>
        jsonResponse({
          status: "passkey_required",
          challenge_id: CHALLENGE_ID,
          public_key_options: REQUEST_OPTIONS
        });

      const result = await loginV2(EMAIL, "password", CLIENT_ID);

      expect(result.status).toBe("passkey_required");
      if (result.status !== "passkey_required") throw new Error("expected a challenge");
      expect(result.challenge_id).toBe(CHALLENGE_ID);
      expect(result.public_key_options).toEqual(REQUEST_OPTIONS);
      expect(readTransportV2Credentials(API_URL, "user")).toBeNull();
    });

    test("is sent anonymously even while another account is signed in", async () => {
      signIn("user-0");
      respond = () =>
        jsonResponse({
          status: "passkey_required",
          challenge_id: CHALLENGE_ID,
          public_key_options: REQUEST_OPTIONS
        });

      await loginV2(EMAIL, "password", CLIENT_ID);

      expect(seen[0].request.credential).toBeUndefined();
    });
  });

  describe("finishPasskeyLogin", () => {
    async function issueLoginChallenge(challengeId = CHALLENGE_ID) {
      respond = () =>
        jsonResponse({
          status: "passkey_required",
          challenge_id: challengeId,
          public_key_options: REQUEST_OPTIONS
        });
      const challenge = await loginV2(EMAIL, "password", CLIENT_ID);
      if (challenge.status !== "passkey_required") {
        throw new Error("expected the login to start a passkey ceremony");
      }
      return challenge;
    }

    function respondWithLogin(userId: string): void {
      respond = () =>
        jsonResponse({
          status: "authenticated",
          id: userId,
          email: `${userId}@example.test`,
          access_token: userToken("access", userId),
          refresh_token: userToken("refresh", userId)
        });
    }

    function respondWithFinish(userId: string): void {
      respond = () =>
        jsonResponse({
          id: userId,
          email: `${userId}@example.test`,
          access_token: userToken("access", userId),
          refresh_token: userToken("refresh", userId)
        });
    }

    test("posts the assertion anonymously and installs the passkey session", async () => {
      signIn("user-0");
      const accessToken = userToken("access", "user-1");
      const refreshToken = userToken("refresh", "user-1");
      const challenge = await issueLoginChallenge();
      respond = () =>
        jsonResponse({
          id: "user-1",
          email: EMAIL,
          access_token: accessToken,
          refresh_token: refreshToken
        });

      await finishPasskeyLogin(challenge, ASSERTION);

      const finish = seen.find((entry) => entry.request.target === "/login/v2/passkey/finish");
      if (!finish) throw new Error("expected a finish request");
      expect(finish.request).toMatchObject({ method: "POST" });
      expect(finish.request.credential).toBeUndefined();
      expect(finish.body).toEqual({ challenge_id: CHALLENGE_ID, credential: ASSERTION });
      expect(readTransportV2Credentials(API_URL, "user")).toMatchObject({
        principalId: "user-1",
        accessToken
      });
    });

    test("a lost transport session surfaces as a typed restart error", async () => {
      const challenge = await issueLoginChallenge();
      restoreRequest();
      const request = spyOn(transportV2Runtime, "request").mockImplementation(async () => {
        throw new TransportV2PasskeyRestartRequired("session_not_found");
      });
      restoreRequest = () => request.mockRestore();

      await expect(finishPasskeyLogin(challenge, ASSERTION)).rejects.toBeInstanceOf(
        TransportV2PasskeyRestartRequired
      );
    });

    test("the finish request carries a send-time fence that trips once the attempt is superseded", async () => {
      const challenge = await issueLoginChallenge();
      let fence: (() => void) | undefined;
      let fenceOutcome: string | unknown = "fence not called";
      restoreRequest();
      const assertFinish = spyOn(
        transportV2Runtime,
        "assertPasskeyFinishSession"
      ).mockImplementation(() => {});
      const request = spyOn(transportV2Runtime, "request").mockImplementation(async (input) => {
        const body = input.request.body ? new Uint8Array(input.request.body) : undefined;
        if (input.request.target === "/login/v2/passkey/finish") {
          fence = input.beforeSend;
          try {
            input.beforeSend?.();
            fenceOutcome = "ok";
          } catch (error) {
            fenceOutcome = error;
          }
        }
        seen.push({
          request: { ...input.request, body },
          body: body ? JSON.parse(new TextDecoder().decode(body)) : undefined
        });
        return { response: await respond(), rememberOAuthContinuation() {} };
      });
      restoreRequest = () => {
        request.mockRestore();
        assertFinish.mockRestore();
      };
      respond = () =>
        jsonResponse({
          id: "user-1",
          email: EMAIL,
          access_token: userToken("access", "user-1"),
          refresh_token: userToken("refresh", "user-1")
        });

      await finishPasskeyLogin(challenge, ASSERTION);

      // The runtime was offered a fence for the send; it held at send time.
      expect(typeof fence).toBe("function");
      expect(fenceOutcome).toBe("ok");

      // Once a newer anonymous sign-in starts, the same fence must refuse to send.
      respond = () =>
        jsonResponse({
          status: "passkey_required",
          challenge_id: "challenge-newer",
          public_key_options: REQUEST_OPTIONS
        });
      await loginV2(EMAIL, "password", CLIENT_ID);
      expect(() => fence?.()).toThrow(TransportV2AuthorityChangedError);
    });

    test("a sign-out before the send blocks the request and keeps storage untouched", async () => {
      signIn("user-0");
      const challenge = await issueLoginChallenge();
      const finishCount = () =>
        seen.filter((entry) => entry.request.target === "/login/v2/passkey/finish").length;
      let invalidated = 0;
      const unsubscribe = subscribeTransportV2AuthInvalidation(API_URL, "user", () => {
        invalidated += 1;
      });

      clearTransportV2Credentials(API_URL, "user");

      await expect(finishPasskeyLogin(challenge, ASSERTION)).rejects.toBeInstanceOf(
        TransportV2AuthorityChangedError
      );
      unsubscribe();
      expect(finishCount()).toBe(0);
      expect(readTransportV2Credentials(API_URL, "user")).toBeNull();
      expect(invalidated).toBe(1); // the sign-out itself; nothing from the stale attempt
    });

    test("completing another sign-in before the send blocks the stale finish", async () => {
      const challenge = await issueLoginChallenge("challenge-a");
      respondWithLogin("user-2");
      const newer = await loginV2(EMAIL, "password", CLIENT_ID);
      expect(newer.status).toBe("authenticated");

      await expect(finishPasskeyLogin(challenge, ASSERTION)).rejects.toBeInstanceOf(
        TransportV2AuthorityChangedError
      );

      expect(
        seen.filter((entry) => entry.request.target === "/login/v2/passkey/finish")
      ).toHaveLength(0);
      expect(readTransportV2Credentials(API_URL, "user")?.principalId).toBe("user-2");
    });

    test("switching the API origin before the send blocks the stale finish", async () => {
      const challenge = await issueLoginChallenge();
      const otherUrl = "https://passkeys-other.example.test/backend";
      setApiUrl(otherUrl, { environment: "development" });
      try {
        await expect(finishPasskeyLogin(challenge, ASSERTION)).rejects.toBeInstanceOf(
          TransportV2AuthorityChangedError
        );
        expect(
          seen.filter((entry) => entry.request.target === "/login/v2/passkey/finish")
        ).toHaveLength(0);
        expect(readTransportV2Credentials(otherUrl, "user")).toBeNull();
      } finally {
        setApiUrl(API_URL, { environment: "development" });
      }
      expect(readTransportV2Credentials(API_URL, "user")).toBeNull();
    });

    test("a sign-out that lands while the finish is in flight blocks the install", async () => {
      const challenge = await issueLoginChallenge();
      const gate = deferred<Response>();
      let releaseRequest!: () => void;
      const requested = new Promise<void>((resolve) => {
        releaseRequest = resolve;
      });
      respond = () => {
        releaseRequest();
        return gate.promise;
      };

      let invalidated = 0;
      const unsubscribe = subscribeTransportV2AuthInvalidation(API_URL, "user", () => {
        invalidated += 1;
      });
      const pending = finishPasskeyLogin(challenge, ASSERTION);
      await requested;
      clearTransportV2Credentials(API_URL, "user");
      gate.resolve(
        jsonResponse({
          id: "user-1",
          email: EMAIL,
          access_token: userToken("access", "user-1"),
          refresh_token: userToken("refresh", "user-1")
        })
      );
      await expect(pending).rejects.toBeInstanceOf(TransportV2AuthorityChangedError);
      unsubscribe();
      expect(readTransportV2Credentials(API_URL, "user")).toBeNull();
      // No credentials existed to clear, and the stale install fired no callback.
      expect(invalidated).toBe(0);
    });

    test("an API origin switch that lands while the finish is in flight blocks the install", async () => {
      const challenge = await issueLoginChallenge();
      const otherUrl = "https://passkeys-other.example.test/backend";
      const gate = deferred<Response>();
      let sawFinish = false;
      respond = () => {
        sawFinish = true;
        return gate.promise;
      };

      const pending = finishPasskeyLogin(challenge, ASSERTION);
      while (!sawFinish) {
        await new Promise((resolve) => setImmediate(resolve));
      }
      setApiUrl(otherUrl, { environment: "development" });
      try {
        gate.resolve(
          jsonResponse({
            id: "user-1",
            email: EMAIL,
            access_token: userToken("access", "user-1"),
            refresh_token: userToken("refresh", "user-1")
          })
        );
        await expect(pending).rejects.toBeInstanceOf(TransportV2AuthorityChangedError);
        expect(readTransportV2Credentials(API_URL, "user")).toBeNull();
        expect(readTransportV2Credentials(otherUrl, "user")).toBeNull();
      } finally {
        setApiUrl(API_URL, { environment: "development" });
      }
    });

    test("a sign-in B completing while A's finish is in flight blocks A's install", async () => {
      const challenge = await issueLoginChallenge();
      const gate = deferred<Response>();
      let sawFinish = false;
      respond = () => {
        if (!sawFinish) {
          sawFinish = true;
          return gate.promise;
        }
        return jsonResponse({
          status: "authenticated",
          id: "user-2",
          email: "user-2@example.test",
          access_token: userToken("access", "user-2"),
          refresh_token: userToken("refresh", "user-2")
        });
      };

      const pending = finishPasskeyLogin(challenge, ASSERTION);
      // Wait until the finish request reaches the (mocked) transport.
      while (!sawFinish) {
        await new Promise((resolve) => setImmediate(resolve));
      }
      const signedIn = await loginV2(EMAIL, "password", CLIENT_ID);
      expect(signedIn.status).toBe("authenticated");

      gate.resolve(
        jsonResponse({
          id: "user-1",
          email: EMAIL,
          access_token: userToken("access", "user-1"),
          refresh_token: userToken("refresh", "user-1")
        })
      );
      await expect(pending).rejects.toBeInstanceOf(TransportV2AuthorityChangedError);
      expect(readTransportV2Credentials(API_URL, "user")?.principalId).toBe("user-2");
    });

    test("two overlapping anonymous attempts honor only the newer one", async () => {
      const first = await issueLoginChallenge("challenge-old");
      const second = await issueLoginChallenge("challenge-new");

      // The older attempt cannot install even though the newer one is just as incomplete.
      await expect(finishPasskeyLogin(first, ASSERTION)).rejects.toBeInstanceOf(
        TransportV2AuthorityChangedError
      );
      expect(
        seen.filter((entry) => entry.request.target === "/login/v2/passkey/finish")
      ).toHaveLength(0);

      respondWithFinish("user-2");
      await finishPasskeyLogin(second, ASSERTION);
      expect(readTransportV2Credentials(API_URL, "user")?.principalId).toBe("user-2");
    });

    test("an older overlapping authenticated attempt loses to the newer one at install time", async () => {
      const gate = deferred<Response>();
      let first = true;
      respond = () => {
        if (first) {
          first = false;
          return gate.promise;
        }
        return jsonResponse({
          status: "authenticated",
          id: "user-2",
          email: "user-2@example.test",
          access_token: userToken("access", "user-2"),
          refresh_token: userToken("refresh", "user-2")
        });
      };
      const oldAttempt = loginV2(EMAIL, "password", CLIENT_ID);
      const newer = await loginV2(EMAIL, "password", CLIENT_ID);
      expect(newer.status).toBe("authenticated");
      gate.resolve(
        jsonResponse({
          status: "authenticated",
          id: "user-1",
          email: EMAIL,
          access_token: userToken("access", "user-1"),
          refresh_token: userToken("refresh", "user-1")
        })
      );
      await expect(oldAttempt).rejects.toBeInstanceOf(TransportV2AuthorityChangedError);
      expect(readTransportV2Credentials(API_URL, "user")?.principalId).toBe("user-2");
    });

    test("an empty challenge_id fails before any request is sent", async () => {
      const empty = {
        status: "passkey_required" as const,
        challenge_id: "",
        public_key_options: REQUEST_OPTIONS
      };
      await expect(finishPasskeyLogin(empty, ASSERTION)).rejects.toThrow(/non-empty challenge_id/);
      expect(seen).toHaveLength(0);
    });

    test("a challenge that this process did not issue is rejected before any request", async () => {
      const forged = {
        status: "passkey_required" as const,
        challenge_id: CHALLENGE_ID,
        public_key_options: REQUEST_OPTIONS
      };
      await expect(finishPasskeyLogin(forged, ASSERTION)).rejects.toBeInstanceOf(
        TransportV2AuthorityChangedError
      );
      expect(seen).toHaveLength(0);
    });

    test("a server that answers passkey_required without a challenge_id fails closed", async () => {
      respond = () =>
        jsonResponse({
          status: "passkey_required",
          challenge_id: "",
          public_key_options: REQUEST_OPTIONS
        });
      await expect(loginV2(EMAIL, "password", CLIENT_ID)).rejects.toThrow(/challenge/);
      expect(seen).toHaveLength(1);
    });
  });

  describe("passkey registration", () => {
    beforeEach(() => {
      signIn("user-1");
    });

    test("start sends the password and label with the signed-in session", async () => {
      respond = () =>
        jsonResponse({ challenge_id: CHALLENGE_ID, public_key_options: CREATION_OPTIONS });

      const start = await startPasskeyRegistration("current-password", "Laptop");

      expect(start).toEqual({ challenge_id: CHALLENGE_ID, public_key_options: CREATION_OPTIONS });
      expect(seen[0].request).toMatchObject({
        method: "POST",
        target: "/protected/passkeys/register/start",
        credential: { kind: "bearer" }
      });
      expect(seen[0].body).toEqual({ current_password: "current-password", label: "Laptop" });
    });

    test("finish returns the passkey metadata and installs the fresh session", async () => {
      const accessToken = userToken("access", "user-1");
      const refreshToken = userToken("refresh", "user-1");
      const passkey = {
        id: "8f0e7c55-0000-4000-8000-000000000001",
        label: "Laptop",
        cose_alg: "es256",
        created_at: "2026-12-22T00:00:00Z",
        last_used_at: null,
        backup_eligible: true,
        backup_state: true,
        transports: ["internal", "hybrid"]
      };
      respond = () =>
        jsonResponse({
          passkey,
          user_verified: true,
          access_token: accessToken,
          refresh_token: refreshToken
        });

      const result = await finishPasskeyRegistration(CHALLENGE_ID, ATTESTATION);

      expect(result.passkey).toEqual(passkey);
      expect(result.user_verified).toBe(true);
      expect(Object.keys(result).sort()).toEqual(["passkey", "user_verified"]);
      expect(seen[0].request).toMatchObject({
        method: "POST",
        target: "/protected/passkeys/register/finish",
        credential: { kind: "bearer" }
      });
      expect(seen[0].body).toEqual({ challenge_id: CHALLENGE_ID, credential: ATTESTATION });
      expect(readTransportV2Credentials(API_URL, "user")).toMatchObject({
        accessToken,
        refreshToken
      });
    });

    test("a rejected finish keeps the current session", async () => {
      const before = readTransportV2Credentials(API_URL, "user");
      respond = () => jsonResponse({ message: "Invalid passkey" }, { status: 400 });

      await expect(finishPasskeyRegistration(CHALLENGE_ID, ATTESTATION)).rejects.toMatchObject({
        status: 400
      });
      expect(readTransportV2Credentials(API_URL, "user")).toEqual(before);
    });
  });

  describe("legacy /login on a passkey account", () => {
    test("is recognized from its 403 error code", async () => {
      respond = () =>
        jsonResponse(
          { status: 403, error: "passkey_2fa_required", message: "Passkey sign-in required" },
          { status: 403, headers: { "x-opensecret-error-code": "passkey_2fa_required" } }
        );

      const error = await fetchLogin(EMAIL, "password", CLIENT_ID).catch((caught) => caught);

      expect(isPasskey2faRequiredError(error)).toBe(true);
    });

    test("an ordinary 403 is not mistaken for it", async () => {
      respond = () => jsonResponse({ message: "Forbidden" }, { status: 403 });

      const error = await fetchLogin(EMAIL, "password", CLIENT_ID).catch((caught) => caught);

      expect(isPasskey2faRequiredError(error)).toBe(false);
    });
  });
});

describe("passkey transport session handling", () => {
  interface FakeSession {
    client: TransportV2Client;
    targets: string[];
  }

  function okResponse() {
    return {
      requestId: new Uint8Array(16),
      status: 200,
      headers: [],
      body: new ReadableStream<Uint8Array>({
        start(controller) {
          controller.close();
        }
      })
    };
  }

  function fakeSession(
    expiresInMs: number,
    respond: (request: TransportV2Request) => Promise<ReturnType<typeof okResponse>> = async () =>
      okResponse()
  ): FakeSession {
    const targets: string[] = [];
    const expiresAtMs = Date.now() + expiresInMs;
    let disposed = false;
    const client = {
      sessionId: `session-expiring-in-${expiresInMs}`,
      expiresAtMs,
      isUsable(nowMs = Date.now()) {
        return !disposed && nowMs < expiresAtMs;
      },
      request(request: TransportV2Request) {
        targets.push(request.target);
        return respond(request);
      },
      dispose() {
        disposed = true;
      }
    } as unknown as TransportV2Client;
    return { client, targets };
  }

  function runtimeWith(...sessions: FakeSession[]) {
    const queue = [...sessions];
    const establish = mock(async () => {
      const next = queue.shift();
      if (!next) throw new Error("no more fake sessions");
      return next.client;
    });
    const runtime = new TransportV2Runtime({ establish, restore: () => queue[0].client });
    return { runtime, establish };
  }

  async function send(runtime: TransportV2Runtime, target: string) {
    const result = await runtime.request({
      apiUrl: API_URL,
      request: { method: "POST", target }
    });
    await result.response.arrayBuffer();
  }

  describe("Step 1 calls", () => {
    for (const target of [
      "/login/v2",
      "/protected/passkeys/register/start",
      "/protected/passkeys/step-up/start"
    ]) {
      test(`${target} replaces a session with under six minutes left`, async () => {
        const expiring = fakeSession(5 * MINUTE_MS);
        const fresh = fakeSession(60 * MINUTE_MS);
        const { runtime, establish } = runtimeWith(expiring, fresh);
        await send(runtime, "/v1/models");

        await send(runtime, target);

        expect(establish).toHaveBeenCalledTimes(2);
        expect(expiring.targets).toEqual(["/v1/models"]);
        expect(fresh.targets).toEqual([target]);
      });

      test(`${target} reuses a session with more than six minutes left`, async () => {
        const current = fakeSession(7 * MINUTE_MS);
        const { runtime, establish } = runtimeWith(current);
        await send(runtime, "/v1/models");

        await send(runtime, target);

        expect(establish).toHaveBeenCalledTimes(1);
        expect(current.targets).toEqual(["/v1/models", target]);
      });
    }

    test("other calls keep using a session close to expiry", async () => {
      const expiring = fakeSession(5 * MINUTE_MS);
      const { runtime, establish } = runtimeWith(expiring);
      await send(runtime, "/v1/models");

      await send(runtime, "/protected/user");

      expect(establish).toHaveBeenCalledTimes(1);
      expect(expiring.targets).toEqual(["/v1/models", "/protected/user"]);
    });
  });

  describe("finish calls", () => {
    for (const target of [
      "/login/v2/passkey/finish",
      "/protected/passkeys/register/finish",
      "/protected/passkeys/step-up/finish"
    ]) {
      test(`${target} asks for a restart instead of re-handshaking`, async () => {
        const lost = fakeSession(60 * MINUTE_MS, async (request) => {
          if (request.target === target) {
            throw new TransportV2UntrustedRecoveryHint("session_not_found");
          }
          return okResponse();
        });
        const { runtime, establish } = runtimeWith(lost, fakeSession(60 * MINUTE_MS));
        await send(runtime, "/v1/models");

        await expect(send(runtime, target)).rejects.toBeInstanceOf(
          TransportV2PasskeyRestartRequired
        );
        expect(establish).toHaveBeenCalledTimes(1);
        expect(lost.targets).toEqual(["/v1/models", target]);
      });

      test(`${target} without a local session throws instead of handshaking`, async () => {
        const { runtime, establish } = runtimeWith();

        await expect(send(runtime, target)).rejects.toBeInstanceOf(
          TransportV2PasskeyRestartRequired
        );
        expect(establish).not.toHaveBeenCalled();
      });

      test(`${target} with an expired local session throws instead of handshaking`, async () => {
        const expired = fakeSession(-1_000);
        const { runtime, establish } = runtimeWith(expired);
        await send(runtime, "/v1/models");
        expect(establish).toHaveBeenCalledTimes(1);

        await expect(send(runtime, target)).rejects.toBeInstanceOf(
          TransportV2PasskeyRestartRequired
        );
        expect(establish).toHaveBeenCalledTimes(1);
        expect(expired.targets).toEqual(["/v1/models"]);
      });

      test(`${target} after the session was cleared throws instead of handshaking`, async () => {
        const current = fakeSession(60 * MINUTE_MS);
        const { runtime, establish } = runtimeWith(current);
        await send(runtime, "/v1/models");

        runtime.clear();

        await expect(send(runtime, target)).rejects.toBeInstanceOf(
          TransportV2PasskeyRestartRequired
        );
        expect(establish).toHaveBeenCalledTimes(1);
      });
    }
  });
});

describe("WebAuthn JSON encoding", () => {
  test("request options decode their challenge and credential IDs to bytes", () => {
    const options = decodePasskeyRequestOptions(REQUEST_OPTIONS);

    expect(new Uint8Array(options.challenge as ArrayBuffer)).toEqual(new Uint8Array([1, 2, 3]));
    expect(new Uint8Array(options.allowCredentials![0].id as ArrayBuffer)).toEqual(
      new Uint8Array([4, 5, 6])
    );
    expect(options.allowCredentials![0].transports).toEqual(["usb", "internal"]);
    expect(options.rpId).toBe("localhost");
    expect(options.userVerification).toBe("preferred");
  });

  test("request options without allowCredentials decode without a list", () => {
    const { allowCredentials: _omitted, ...withoutCredentials } = REQUEST_OPTIONS;
    const options = decodePasskeyRequestOptions(withoutCredentials);

    expect(options.allowCredentials).toBeUndefined();
    expect(new Uint8Array(options.challenge as ArrayBuffer)).toEqual(new Uint8Array([1, 2, 3]));
  });

  test("creation options decode the challenge, user ID, and excluded credentials", () => {
    const options = decodePasskeyCreationOptions(CREATION_OPTIONS);

    expect(new Uint8Array(options.challenge as ArrayBuffer)).toEqual(new Uint8Array([1, 2, 3]));
    expect(new Uint8Array(options.user.id as ArrayBuffer)).toEqual(new Uint8Array([4, 5, 6]));
    expect(new Uint8Array(options.excludeCredentials![0].id as ArrayBuffer)).toEqual(
      new Uint8Array([4, 5, 6])
    );
    expect(options.pubKeyCredParams.map(({ alg }) => alg)).toEqual([-35, -7, -257]);
  });

  test("a registration credential encodes to unpadded Base64URL", () => {
    const credential = {
      id: "-_8",
      rawId: bytes(0xfb, 0xff),
      type: "public-key",
      response: {
        attestationObject: bytes(1, 2, 3),
        clientDataJSON: bytes(4, 5, 6),
        getTransports: () => ["internal", "hybrid"]
      }
    } as unknown as PublicKeyCredential;

    expect(encodePasskeyRegistration(credential)).toEqual({
      id: "-_8",
      rawId: "-_8",
      type: "public-key",
      response: {
        attestationObject: "AQID",
        clientDataJSON: "BAUG",
        transports: ["internal", "hybrid"]
      }
    });
  });

  test("an assertion without a user handle leaves it out of the JSON body", () => {
    const credential = {
      id: "BAUG",
      rawId: bytes(4, 5, 6),
      type: "public-key",
      response: {
        authenticatorData: bytes(1, 2, 3),
        clientDataJSON: bytes(4, 5, 6),
        signature: bytes(7, 8, 9),
        userHandle: null
      }
    } as unknown as PublicKeyCredential;

    const encoded = JSON.parse(JSON.stringify(encodePasskeyAssertion(credential)));

    expect(encoded).toEqual({
      id: "BAUG",
      rawId: "BAUG",
      type: "public-key",
      response: { authenticatorData: "AQID", clientDataJSON: "BAUG", signature: "BwgJ" }
    });
  });

  test("a zero-length user handle is omitted from the assertion JSON", () => {
    const credential = {
      id: "BAUG",
      rawId: bytes(4, 5, 6),
      type: "public-key",
      response: {
        authenticatorData: bytes(1, 2, 3),
        clientDataJSON: bytes(4, 5, 6),
        signature: bytes(7, 8, 9),
        userHandle: new ArrayBuffer(0)
      }
    } as unknown as PublicKeyCredential;

    const encoded = JSON.parse(JSON.stringify(encodePasskeyAssertion(credential)));

    expect(encoded.response).not.toHaveProperty("userHandle");
  });

  test("a non-empty user handle is kept in the assertion JSON", () => {
    const credential = {
      id: "BAUG",
      rawId: bytes(4, 5, 6),
      type: "public-key",
      response: {
        authenticatorData: bytes(1, 2, 3),
        clientDataJSON: bytes(4, 5, 6),
        signature: bytes(7, 8, 9),
        userHandle: bytes(9, 9)
      }
    } as unknown as PublicKeyCredential;

    const encoded = JSON.parse(JSON.stringify(encodePasskeyAssertion(credential)));

    expect(encoded.response.userHandle).toBe("CQk");
  });
});

describe("passkey management SDK calls", () => {
  const PASSKEY = {
    id: "8f0e7c55-0000-4000-8000-000000000001",
    label: "Laptop",
    cose_alg: "es256",
    created_at: "2026-12-22T00:00:00Z",
    last_used_at: null,
    backup_eligible: true,
    backup_state: true,
    transports: ["internal", "hybrid"]
  };

  type SeenRequest = { request: TransportV2RuntimeRequest["request"]; body: unknown };

  let seen: SeenRequest[];
  let respond: () => Response | Promise<Response>;
  let restoreRequest: () => void;
  let previousApiUrl: string;
  let previousPcrConfig: PcrConfig;

  beforeEach(() => {
    globalThis.localStorage.clear();
    previousApiUrl = getApiUrl();
    previousPcrConfig = getApiPcrConfig();
    setApiUrl(API_URL, { environment: "development" });
    signIn("user-1");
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
    const assertFinish = spyOn(transportV2Runtime, "assertPasskeyFinishSession").mockImplementation(
      () => {}
    );
    restoreRequest = () => {
      request.mockRestore();
      assertFinish.mockRestore();
    };
  });

  afterEach(() => {
    restoreRequest();
    setApiUrl(previousApiUrl, previousPcrConfig);
    globalThis.localStorage.clear();
  });

  test("startPasskeyStepUp sends the action and password", async () => {
    respond = () =>
      jsonResponse({ challenge_id: CHALLENGE_ID, public_key_options: REQUEST_OPTIONS });

    const result = await startPasskeyStepUp("delete_passkey", "current-password");

    expect(result).toEqual({ challenge_id: CHALLENGE_ID, public_key_options: REQUEST_OPTIONS });
    expect(seen[0].request).toMatchObject({
      method: "POST",
      target: "/protected/passkeys/step-up/start",
      credential: { kind: "bearer" }
    });
    expect(seen[0].body).toEqual({
      action: "delete_passkey",
      current_password: "current-password"
    });
  });

  test("finishPasskeyStepUp sends the assertion and returns the grant", async () => {
    const grant = {
      step_up_token: "step-up-grant",
      action: "delete_passkey",
      passkey_id: PASSKEY.id,
      expires_in_seconds: 120
    };
    respond = () => jsonResponse(grant);

    const result = await finishPasskeyStepUp(CHALLENGE_ID, ASSERTION);

    expect(result).toEqual(grant);
    expect(seen[0].request).toMatchObject({
      method: "POST",
      target: "/protected/passkeys/step-up/finish",
      credential: { kind: "bearer" }
    });
    expect(seen[0].body).toEqual({ challenge_id: CHALLENGE_ID, credential: ASSERTION });
  });

  test("listPasskeys returns the enrolled passkeys", async () => {
    respond = () => jsonResponse({ passkeys: [PASSKEY] });

    expect(await listPasskeys()).toEqual({ passkeys: [PASSKEY] });
    expect(seen[0].request).toMatchObject({
      method: "GET",
      target: "/protected/passkeys",
      credential: { kind: "bearer" }
    });
    expect(seen[0].body).toBeUndefined();
  });

  test("startPasskeyRegistration enrolls an additional passkey with a step-up token", async () => {
    respond = () =>
      jsonResponse({ challenge_id: CHALLENGE_ID, public_key_options: CREATION_OPTIONS });

    await startPasskeyRegistration({ step_up_token: "step-up-token", label: "Tablet" });

    expect(seen[0].request).toMatchObject({
      method: "POST",
      target: "/protected/passkeys/register/start"
    });
    expect(seen[0].body).toEqual({ step_up_token: "step-up-token", label: "Tablet" });
  });

  test("startPasskeyRegistration still supports the first-passkey password form", async () => {
    respond = () =>
      jsonResponse({ challenge_id: CHALLENGE_ID, public_key_options: CREATION_OPTIONS });

    await startPasskeyRegistration("current-password", "Laptop");

    expect(seen[0].body).toEqual({ current_password: "current-password", label: "Laptop" });
  });

  test("startPasskeyRegistration rejects a missing label in the password form", async () => {
    await expect(
      startPasskeyRegistration("current-password", undefined as unknown as string)
    ).rejects.toThrow("label");
    expect(seen).toHaveLength(0);
  });

  test("finishing an additional-passkey registration keeps the current credentials", async () => {
    const before = readTransportV2Credentials(API_URL, "user");
    respond = () => jsonResponse({ passkey: PASSKEY, user_verified: true });

    const result = await finishPasskeyRegistration(CHALLENGE_ID, ATTESTATION);

    expect(result.passkey).toEqual(PASSKEY);
    expect(result.access_token).toBeUndefined();
    expect(readTransportV2Credentials(API_URL, "user")).toEqual(before);
  });

  test("renamePasskey patches the label and returns the updated passkey", async () => {
    const renamed = { ...PASSKEY, label: "Desk" };
    respond = () => jsonResponse({ passkey: renamed });

    const result = await renamePasskey(PASSKEY.id, "Desk");

    expect(result).toEqual(renamed);
    expect(seen[0].request).toMatchObject({
      method: "PATCH",
      target: `/protected/passkeys/${PASSKEY.id}`,
      credential: { kind: "bearer" }
    });
    expect(seen[0].body).toEqual({ label: "Desk" });
  });

  test("deletePasskey sends the step-up token and returns the outcome", async () => {
    respond = () =>
      jsonResponse({ deleted_id: PASSKEY.id, remaining_passkeys: 1, revoked_sessions: 2 });

    const result = await deletePasskey(PASSKEY.id, "step-up-token");

    expect(result).toEqual({ deleted_id: PASSKEY.id, remaining_passkeys: 1, revoked_sessions: 2 });
    expect(seen[0].request).toMatchObject({
      method: "DELETE",
      target: `/protected/passkeys/${PASSKEY.id}`,
      credential: { kind: "bearer" }
    });
    expect(seen[0].body).toEqual({ step_up_token: "step-up-token" });
  });

  test("deletePasskey installs the fresh password-only credentials issued for the last passkey", async () => {
    const accessToken = userToken("access", "user-1");
    const refreshToken = userToken("refresh", "user-1");
    respond = () =>
      jsonResponse({
        deleted_id: PASSKEY.id,
        remaining_passkeys: 0,
        revoked_sessions: 3,
        access_token: accessToken,
        refresh_token: refreshToken
      });

    const result = await deletePasskey(PASSKEY.id, "step-up-token");

    expect(result).toEqual({ deleted_id: PASSKEY.id, remaining_passkeys: 0, revoked_sessions: 3 });
    expect(readTransportV2Credentials(API_URL, "user")).toMatchObject({
      accessToken,
      refreshToken
    });
  });

  test("2FA changePassword sends the step-up token instead of the password", async () => {
    const accessToken = userToken("access", "user-1");
    const refreshToken = userToken("refresh", "user-1");
    respond = () =>
      jsonResponse({
        message: "Password changed successfully",
        access_token: accessToken,
        refresh_token: refreshToken
      });

    await changePassword(undefined, "new-password", "step-up-token");

    expect(seen[0].request).toMatchObject({ method: "POST", target: "/protected/change_password" });
    expect(seen[0].body).toEqual({ new_password: "new-password", step_up_token: "step-up-token" });
    expect(seen[0].body).not.toHaveProperty("current_password");
    expect(readTransportV2Credentials(API_URL, "user")).toMatchObject({
      accessToken,
      refreshToken
    });
  });

  test("password change without a step-up token keeps the legacy body shape", async () => {
    respond = () =>
      jsonResponse({
        message: "Password changed successfully",
        access_token: userToken("access", "user-1"),
        refresh_token: userToken("refresh", "user-1")
      });

    await changePassword("current-password", "new-password");

    expect(seen[0].body).toEqual({
      current_password: "current-password",
      new_password: "new-password"
    });
  });

  test("changePassword without a password or step-up token fails before any request", async () => {
    await expect(changePassword(undefined, "new-password")).rejects.toThrow(
      "A current password or a passkey step-up token is required"
    );
    expect(seen).toHaveLength(0);
  });

  test.each([
    ["enrollRecoveryCode", enrollRecoveryCode, "/protected/recovery-code/enroll", "POST"],
    ["rotateRecoveryCode", rotateRecoveryCode, "/protected/recovery-code/rotate", "POST"],
    ["disableRecoveryCode", disableRecoveryCode, "/protected/recovery-code", "DELETE"]
  ] as const)(
    "%s sends the step-up token without the password",
    async (_name, fn, target, method) => {
      respond = () => jsonResponse({ recovery_code: "code", message: "ok" });

      await fn(undefined, undefined, "step-up-token");

      expect(seen[0].request).toMatchObject({ method, target });
      expect(seen[0].body).toEqual({ step_up_token: "step-up-token" });
    }
  );

  test.each([
    ["enrollRecoveryCode", enrollRecoveryCode],
    ["rotateRecoveryCode", rotateRecoveryCode],
    ["disableRecoveryCode", disableRecoveryCode]
  ] as const)("%s requires a password or a step-up token", async (_name, fn) => {
    await expect(fn(undefined)).rejects.toThrow(
      "A current password or a passkey step-up token is required"
    );
    expect(seen).toHaveLength(0);
  });

  describe("replacement tokens vs concurrent session changes", () => {
    const replacementBody = (principalId: string) => ({
      access_token: userToken("access", principalId),
      refresh_token: userToken("refresh", principalId)
    });

    test("changePassword installs after the predecessor is auto-cleared mid-flight", async () => {
      const predecessor = snapshotTransportV2Auth(API_URL, "user");
      const gate = deferred<Response>();
      let sawRequest = false;
      respond = () => {
        sawRequest = true;
        return gate.promise;
      };
      const pending = changePassword("current-password", "new-password");
      while (!sawRequest) {
        await new Promise((resolve) => setImmediate(resolve));
      }

      expect(clearTransportV2CredentialsIfCurrent(predecessor)).toBe(true);
      expect(readTransportV2Credentials(API_URL, "user")).toBeNull();

      const replacement = replacementBody("user-1");
      gate.resolve(jsonResponse({ message: "Password changed successfully", ...replacement }));
      await expect(pending).resolves.toBeUndefined();
      expect(readTransportV2Credentials(API_URL, "user")).toMatchObject({
        principalId: "user-1",
        accessToken: replacement.access_token,
        refreshToken: replacement.refresh_token
      });
    });

    test("first-passkey enrollment installs after the predecessor is auto-cleared mid-flight", async () => {
      const predecessor = snapshotTransportV2Auth(API_URL, "user");
      const gate = deferred<Response>();
      let sawRequest = false;
      respond = () => {
        sawRequest = true;
        return gate.promise;
      };
      const passkey = {
        id: "8f0e7c55-0000-4000-8000-000000000001",
        label: "Laptop",
        cose_alg: "es256",
        created_at: "2026-12-22T00:00:00Z",
        last_used_at: null,
        backup_eligible: true,
        backup_state: true,
        transports: ["internal"]
      };
      const pending = finishPasskeyRegistration(CHALLENGE_ID, ATTESTATION);
      while (!sawRequest) {
        await new Promise((resolve) => setImmediate(resolve));
      }

      expect(clearTransportV2CredentialsIfCurrent(predecessor)).toBe(true);

      const replacement = replacementBody("user-1");
      gate.resolve(jsonResponse({ passkey, user_verified: true, ...replacement }));
      await expect(pending).resolves.toMatchObject({ passkey, user_verified: true });
      expect(readTransportV2Credentials(API_URL, "user")).toMatchObject({
        principalId: "user-1",
        accessToken: replacement.access_token
      });
    });

    test("last-key deletion installs after the predecessor is auto-cleared mid-flight", async () => {
      const predecessor = snapshotTransportV2Auth(API_URL, "user");
      const gate = deferred<Response>();
      let sawRequest = false;
      respond = () => {
        sawRequest = true;
        return gate.promise;
      };
      const pending = deletePasskey(PASSKEY.id, "step-up-token");
      while (!sawRequest) {
        await new Promise((resolve) => setImmediate(resolve));
      }

      expect(clearTransportV2CredentialsIfCurrent(predecessor)).toBe(true);

      const replacement = replacementBody("user-1");
      gate.resolve(
        jsonResponse({
          deleted_id: PASSKEY.id,
          remaining_passkeys: 0,
          revoked_sessions: 2,
          ...replacement
        })
      );
      await expect(pending).resolves.toMatchObject({ deleted_id: PASSKEY.id });
      expect(readTransportV2Credentials(API_URL, "user")).toMatchObject({
        principalId: "user-1",
        accessToken: replacement.access_token
      });
    });

    test("an explicit sign-out mid-flight discards the replacement", async () => {
      const gate = deferred<Response>();
      let sawRequest = false;
      respond = () => {
        sawRequest = true;
        return gate.promise;
      };
      const pending = changePassword("current-password", "new-password");
      while (!sawRequest) {
        await new Promise((resolve) => setImmediate(resolve));
      }

      clearTransportV2Credentials(API_URL, "user");

      gate.resolve(
        jsonResponse({ message: "Password changed successfully", ...replacementBody("user-1") })
      );
      const error = await pending.catch((caught) => caught);
      expect(isAccountCredentialMismatchError(error)).toBe(true);
      expect(readTransportV2Credentials(API_URL, "user")).toBeNull();
    });

    test("a completed replacement is never clobbered by a late refresh rejection for the old predecessor", async () => {
      const predecessor = snapshotTransportV2Auth(API_URL, "user");
      respond = () =>
        jsonResponse({
          message: "Password changed successfully",
          ...replacementBody("user-1")
        });

      await changePassword("current-password", "new-password");
      const installed = readTransportV2Credentials(API_URL, "user");
      expect(installed?.accessToken).not.toBe(undefined);

      // The old predecessor's refresh now fails with 401: the SDK clears only
      // when the stored credentials still match it, which they no longer do.
      expect(clearTransportV2CredentialsIfCurrent(predecessor)).toBe(false);
      expect(readTransportV2Credentials(API_URL, "user")?.accessToken).toBe(installed?.accessToken);
    });

    test("a refresh in flight on the same session does not block the replacement", async () => {
      const predecessor = snapshotTransportV2Auth(API_URL, "user");
      const gate = deferred<Response>();
      let sawRequest = false;
      respond = () => {
        sawRequest = true;
        return gate.promise;
      };
      const pending = changePassword("current-password", "new-password");
      while (!sawRequest) {
        await new Promise((resolve) => setImmediate(resolve));
      }

      // The same session refreshes while the password change is in flight.
      installTransportV2Credentials(
        API_URL,
        "user",
        userToken("access", "user-1"),
        userToken("refresh", "user-1"),
        predecessor
      );

      const replacement = replacementBody("user-1");
      gate.resolve(jsonResponse({ message: "Password changed successfully", ...replacement }));
      await expect(pending).resolves.toBeUndefined();
      expect(readTransportV2Credentials(API_URL, "user")).toMatchObject({
        principalId: "user-1",
        accessToken: replacement.access_token
      });
    });

    test("a cross-account refresh rejection cannot smuggle another account into the replacement", async () => {
      const gate = deferred<Response>();
      let sawRequest = false;
      respond = () => {
        sawRequest = true;
        return gate.promise;
      };
      const pending = changePassword("current-password", "new-password");
      while (!sawRequest) {
        await new Promise((resolve) => setImmediate(resolve));
      }

      // Another account signs in, and a 401 takes that session down mid-flight.
      signIn("user-2");
      const otherPredecessor = snapshotTransportV2Auth(API_URL, "user");
      expect(clearTransportV2CredentialsIfCurrent(otherPredecessor)).toBe(true);

      const replacement = replacementBody("user-1");
      gate.resolve(jsonResponse({ message: "Password changed successfully", ...replacement }));
      const error = await pending.catch((caught) => caught);
      expect(isAccountCredentialMismatchError(error)).toBe(true);
      expect(readTransportV2Credentials(API_URL, "user")).toBeNull();
    });

    test("a different account's replacement tokens are rejected even when nothing else changed", async () => {
      respond = () =>
        jsonResponse({
          message: "Password changed successfully",
          ...replacementBody("user-2")
        });

      await expect(changePassword("current-password", "new-password")).rejects.toMatchObject({
        code: "chat_account_credential_mismatch"
      });
      expect(readTransportV2Credentials(API_URL, "user")?.principalId).toBe("user-1");
    });
  });

  describe("expectedUserId fencing", () => {
    // Every mutating passkey call must fail before anything is sent when the
    // signed-in account is not the one the caller expects.
    const mismatched = "user-not-signed-in";

    async function expectFenced(call: () => Promise<unknown>): Promise<void> {
      const error = await call().then(
        () => {
          throw new Error("expected the call to be fenced");
        },
        (caught) => caught
      );
      expect(isAccountCredentialMismatchError(error)).toBe(true);
      expect(seen).toHaveLength(0);
    }

    test("startPasskeyRegistration (password form) is fenced", async () => {
      await expectFenced(() => startPasskeyRegistration("pw", "Laptop", mismatched));
    });

    test("startPasskeyRegistration (step-up form) is fenced", async () => {
      await expectFenced(() =>
        startPasskeyRegistration({ step_up_token: "grant", label: "Laptop" }, mismatched)
      );
    });

    test("finishPasskeyRegistration is fenced", async () => {
      await expectFenced(() => finishPasskeyRegistration(CHALLENGE_ID, ATTESTATION, mismatched));
    });

    test("startPasskeyStepUp is fenced", async () => {
      await expectFenced(() => startPasskeyStepUp("delete_passkey", "pw", mismatched));
    });

    test("finishPasskeyStepUp is fenced", async () => {
      await expectFenced(() => finishPasskeyStepUp(CHALLENGE_ID, ASSERTION, mismatched));
    });

    test("renamePasskey is fenced", async () => {
      await expectFenced(() => renamePasskey(PASSKEY.id, "Desk", mismatched));
    });

    test("deletePasskey is fenced", async () => {
      await expectFenced(() => deletePasskey(PASSKEY.id, "step-up-token", mismatched));
    });

    test("changePassword is fenced", async () => {
      await expectFenced(() =>
        changePassword("current-password", "new-password", undefined, mismatched)
      );
    });

    test("passkey finish calls fail closed on an empty challenge_id", async () => {
      await expect(finishPasskeyRegistration("", ATTESTATION)).rejects.toThrow(
        /non-empty challenge_id/
      );
      await expect(finishPasskeyStepUp("", ASSERTION)).rejects.toThrow(/non-empty challenge_id/);
      expect(seen).toHaveLength(0);
    });

    test("matching expectedUserId proceeds to the wire", async () => {
      respond = () =>
        jsonResponse({ challenge_id: CHALLENGE_ID, public_key_options: CREATION_OPTIONS });

      await startPasskeyRegistration("current-password", "Laptop", "user-1");

      expect(seen).toHaveLength(1);
      expect(seen[0].request.target).toBe("/protected/passkeys/register/start");
    });
  });
});

describe("passkey ceremony transport stickiness", () => {
  const PASSKEY = {
    id: "8f0e7c55-0000-4000-8000-000000000001",
    label: "Laptop",
    cose_alg: "es256",
    created_at: "2026-12-22T00:00:00Z",
    last_used_at: null,
    backup_eligible: true,
    backup_state: true,
    transports: ["internal", "hybrid"]
  };

  interface StubTransport {
    client: TransportV2Client;
    sessionId: string;
    targets: string[];
  }

  let nextSessionNumber = 0;
  let nowMs: number;
  let restoreNow: () => void;
  let previousApiUrl: string;
  let previousPcrConfig: PcrConfig;

  function logicalJson(
    value: unknown,
    status = 200,
    headers: Array<{ name: string; value: string }> = []
  ) {
    const encoded = new TextEncoder().encode(JSON.stringify(value));
    return {
      requestId: new Uint8Array(16),
      status,
      headers: [{ name: "content-type", value: "application/json" }, ...headers],
      body: new ReadableStream<Uint8Array>({
        start(controller) {
          controller.enqueue(encoded);
          controller.close();
        }
      })
    };
  }

  function stubTransport(
    expiresInMs: number,
    handler: (request: TransportV2Request) => Promise<ReturnType<typeof logicalJson>>
  ): StubTransport {
    nextSessionNumber += 1;
    const sessionId = `session-${nextSessionNumber}`;
    const targets: string[] = [];
    const expiresAtMs = nowMs + expiresInMs;
    let disposed = false;
    const client = {
      sessionId,
      expiresAtMs,
      isUsable(checkMs = Date.now()) {
        return !disposed && checkMs < expiresAtMs;
      },
      request(request: TransportV2Request) {
        targets.push(request.target);
        return handler(request);
      },
      dispose() {
        disposed = true;
      }
    } as unknown as TransportV2Client;
    return { client, sessionId, targets };
  }

  function stubEstablish(...transports: StubTransport[]) {
    const queue = [...transports];
    return spyOn(TransportV2Client, "establish").mockImplementation(async () => {
      const next = queue.shift();
      if (!next) throw new Error("unexpected transport handshake");
      return next.client;
    });
  }

  beforeEach(() => {
    globalThis.localStorage.clear();
    transportV2Runtime.clear();
    previousApiUrl = getApiUrl();
    previousPcrConfig = getApiPcrConfig();
    setApiUrl(API_URL, { environment: "development" });
    nowMs = Date.now();
    const dateNow = spyOn(Date, "now").mockImplementation(() => nowMs);
    restoreNow = () => dateNow.mockRestore();
  });

  afterEach(() => {
    transportV2Runtime.clear();
    restoreNow();
    setApiUrl(previousApiUrl, previousPcrConfig);
    globalThis.localStorage.clear();
  });

  test("adding a second passkey budgets both prompts up front so step-up and registration share a transport", async () => {
    signIn("user-1");
    let grantSessionId: string | undefined;

    const handle = (sessionId: string) => async (request: TransportV2Request) => {
      if (request.target === "/protected/user") {
        return logicalJson({ user: { id: "user-1" } });
      }
      if (request.target === "/protected/passkeys/step-up/start") {
        return logicalJson({ challenge_id: "step-up-ch", public_key_options: REQUEST_OPTIONS });
      }
      if (request.target === "/protected/passkeys/step-up/finish") {
        grantSessionId = sessionId;
        return logicalJson({
          step_up_token: "grant-1",
          action: "register_passkey",
          passkey_id: PASSKEY.id,
          expires_in_seconds: 120
        });
      }
      if (request.target === "/protected/passkeys/register/start") {
        if (grantSessionId !== sessionId) {
          return logicalJson({ error: "Unauthorized" }, 401);
        }
        return logicalJson({ challenge_id: "reg-ch", public_key_options: CREATION_OPTIONS });
      }
      throw new Error(`unexpected target ${request.target}`);
    };

    // Start with 6m06s left on the active transport: past the 6m single-prompt
    // threshold, but too short to cover step-up plus registration.
    const expiring = stubTransport(6 * MINUTE_MS + 6_000, (req) => handle(expiring.sessionId)(req));
    const fresh = stubTransport(60 * MINUTE_MS, (req) => handle(fresh.sessionId)(req));
    const establish = stubEstablish(expiring, fresh);

    try {
      await fetchUser();

      const stepUpStart = await startPasskeyStepUp("register_passkey", "current-password");
      nowMs += 15_000;
      const stepUp = await finishPasskeyStepUp(stepUpStart.challenge_id, ASSERTION);
      const regStart = await startPasskeyRegistration({
        step_up_token: stepUp.step_up_token,
        label: "Backup Key"
      });

      expect(regStart.challenge_id).toBe("reg-ch");
      expect(establish).toHaveBeenCalledTimes(2);
      expect(expiring.targets).toEqual(["/protected/user"]);
      expect(fresh.targets).toEqual([
        "/protected/passkeys/step-up/start",
        "/protected/passkeys/step-up/finish",
        "/protected/passkeys/register/start"
      ]);
    } finally {
      establish.mockRestore();
    }
  });

  test("adding a second passkey reuses a session that can cover both prompts", async () => {
    signIn("user-1");
    const longLived = stubTransport(15 * MINUTE_MS, async (request) => {
      if (request.target === "/protected/user") {
        return logicalJson({ user: { id: "user-1" } });
      }
      if (request.target === "/protected/passkeys/step-up/start") {
        return logicalJson({ challenge_id: "step-up-long", public_key_options: REQUEST_OPTIONS });
      }
      if (request.target === "/protected/passkeys/step-up/finish") {
        return logicalJson({
          step_up_token: "grant-long",
          action: "register_passkey",
          passkey_id: PASSKEY.id,
          expires_in_seconds: 120
        });
      }
      if (request.target === "/protected/passkeys/register/start") {
        return logicalJson({ challenge_id: "reg-long", public_key_options: CREATION_OPTIONS });
      }
      throw new Error(`unexpected target ${request.target}`);
    });
    const establish = stubEstablish(longLived);

    try {
      await fetchUser();
      const stepUpStart = await startPasskeyStepUp("register_passkey", "current-password");
      nowMs += 5 * MINUTE_MS;
      const stepUp = await finishPasskeyStepUp(stepUpStart.challenge_id, ASSERTION);
      const regStart = await startPasskeyRegistration({
        step_up_token: stepUp.step_up_token,
        label: "Backup Key"
      });

      expect(regStart.challenge_id).toBe("reg-long");
      expect(establish).toHaveBeenCalledTimes(1);
      expect(longLived.targets).toEqual([
        "/protected/user",
        "/protected/passkeys/step-up/start",
        "/protected/passkeys/step-up/finish",
        "/protected/passkeys/register/start"
      ]);
    } finally {
      establish.mockRestore();
    }
  });

  test("step-up registration start keeps its transport even with under six minutes left", async () => {
    signIn("user-1");
    const current = stubTransport(5 * MINUTE_MS, async (request) => {
      if (request.target === "/protected/user") {
        return logicalJson({ user: { id: "user-1" } });
      }
      if (request.target === "/protected/passkeys/register/start") {
        return logicalJson({ challenge_id: "reg-keep", public_key_options: CREATION_OPTIONS });
      }
      throw new Error(`unexpected target ${request.target}`);
    });
    const establish = stubEstablish(current);

    try {
      await fetchUser();
      const regStart = await startPasskeyRegistration({
        step_up_token: "grant-on-current",
        label: "Backup Key"
      });

      expect(regStart.challenge_id).toBe("reg-keep");
      expect(establish).toHaveBeenCalledTimes(1);
      expect(current.targets).toEqual(["/protected/user", "/protected/passkeys/register/start"]);
    } finally {
      establish.mockRestore();
    }
  });

  test("first-passkey registration start still refreshes a transport with under six minutes left", async () => {
    signIn("user-1");
    const expiring = stubTransport(5 * MINUTE_MS, async (request) => {
      if (request.target === "/protected/user") {
        return logicalJson({ user: { id: "user-1" } });
      }
      throw new Error(`unexpected target on expiring transport: ${request.target}`);
    });
    const fresh = stubTransport(60 * MINUTE_MS, async (request) => {
      if (request.target === "/protected/passkeys/register/start") {
        return logicalJson({ challenge_id: "reg-first", public_key_options: CREATION_OPTIONS });
      }
      throw new Error(`unexpected target on fresh transport: ${request.target}`);
    });
    const establish = stubEstablish(expiring, fresh);

    try {
      await fetchUser();
      const regStart = await startPasskeyRegistration("current-password", "Laptop");

      expect(regStart.challenge_id).toBe("reg-first");
      expect(establish).toHaveBeenCalledTimes(2);
      expect(expiring.targets).toEqual(["/protected/user"]);
      expect(fresh.targets).toEqual(["/protected/passkeys/register/start"]);
    } finally {
      establish.mockRestore();
    }
  });

  test("register finish rejects with restart required when a background 401 refresh replaced the transport", async () => {
    signIn("user-1");
    let resolveBackgroundRefresh!: () => void;
    const backgroundRefreshDone = new Promise<void>((resolve) => {
      resolveBackgroundRefresh = resolve;
    });

    const first = stubTransport(60 * MINUTE_MS, async (request) => {
      if (request.target === "/protected/passkeys/register/start") {
        return logicalJson({ challenge_id: "reg-ch-bg", public_key_options: CREATION_OPTIONS });
      }
      if (request.target === "/protected/user") {
        return logicalJson({ error: "access_token_expired" }, 401, [
          { name: "x-opensecret-error-contract", value: "1" },
          { name: "x-opensecret-error-code", value: "access_token_expired" }
        ]);
      }
      if (request.target === "/refresh") {
        throw new TransportV2UntrustedRecoveryHint("session_not_found");
      }
      throw new Error(`unexpected target on first transport: ${request.target}`);
    });
    const replacement = stubTransport(60 * MINUTE_MS, async (request) => {
      if (request.target === "/refresh") {
        resolveBackgroundRefresh();
        return logicalJson({
          access_token: userToken("access", "user-1"),
          refresh_token: userToken("refresh", "user-1")
        });
      }
      if (request.target === "/protected/passkeys/register/finish") {
        return logicalJson({ error: "Bad Request" }, 400);
      }
      throw new Error(`unexpected target on replacement transport: ${request.target}`);
    });
    const establish = stubEstablish(first, replacement);

    try {
      const start = await startPasskeyRegistration("current-password", "Laptop");
      await expect(fetchUser()).rejects.toMatchObject({ status: 401 });
      await backgroundRefreshDone;
      await Promise.resolve();

      await expect(
        finishPasskeyRegistration(start.challenge_id, ATTESTATION)
      ).rejects.toBeInstanceOf(TransportV2PasskeyRestartRequired);
      expect(establish).toHaveBeenCalledTimes(2);
      expect(replacement.targets).toEqual(["/refresh"]);
    } finally {
      establish.mockRestore();
    }
  });

  test("step-up finish rejects with restart required when a background 401 refresh replaced the transport", async () => {
    signIn("user-1");
    let resolveBackgroundRefresh!: () => void;
    const backgroundRefreshDone = new Promise<void>((resolve) => {
      resolveBackgroundRefresh = resolve;
    });

    const first = stubTransport(60 * MINUTE_MS, async (request) => {
      if (request.target === "/protected/passkeys/step-up/start") {
        return logicalJson({ challenge_id: "step-up-ch-bg", public_key_options: REQUEST_OPTIONS });
      }
      if (request.target === "/protected/user") {
        return logicalJson({ error: "access_token_expired" }, 401, [
          { name: "x-opensecret-error-contract", value: "1" },
          { name: "x-opensecret-error-code", value: "access_token_expired" }
        ]);
      }
      if (request.target === "/refresh") {
        throw new TransportV2UntrustedRecoveryHint("session_not_found");
      }
      throw new Error(`unexpected target on first transport: ${request.target}`);
    });
    const replacement = stubTransport(60 * MINUTE_MS, async (request) => {
      if (request.target === "/refresh") {
        resolveBackgroundRefresh();
        return logicalJson({
          access_token: userToken("access", "user-1"),
          refresh_token: userToken("refresh", "user-1")
        });
      }
      if (request.target === "/protected/passkeys/step-up/finish") {
        return logicalJson({ error: "Bad Request" }, 400);
      }
      throw new Error(`unexpected target on replacement transport: ${request.target}`);
    });
    const establish = stubEstablish(first, replacement);

    try {
      const start = await startPasskeyStepUp("delete_passkey", "current-password");
      await expect(fetchUser()).rejects.toMatchObject({ status: 401 });
      await backgroundRefreshDone;
      await Promise.resolve();

      await expect(finishPasskeyStepUp(start.challenge_id, ASSERTION)).rejects.toBeInstanceOf(
        TransportV2PasskeyRestartRequired
      );
      expect(establish).toHaveBeenCalledTimes(2);
      expect(replacement.targets).toEqual(["/refresh"]);
    } finally {
      establish.mockRestore();
    }
  });

  test("login finish rejects with restart required when an unrelated request replaced the transport", async () => {
    signIn("user-0");
    const first = stubTransport(60 * MINUTE_MS, async (request) => {
      if (request.target === "/login/v2") {
        return logicalJson({
          status: "passkey_required",
          challenge_id: "login-ch-bg",
          public_key_options: REQUEST_OPTIONS
        });
      }
      if (request.target === "/protected/user") {
        throw new TransportV2UntrustedRecoveryHint("session_not_found");
      }
      throw new Error(`unexpected target on first transport: ${request.target}`);
    });
    const replacement = stubTransport(60 * MINUTE_MS, async (request) => {
      if (request.target === "/protected/user") {
        return logicalJson({ user: { id: "user-0" } });
      }
      if (request.target === "/login/v2/passkey/finish") {
        return logicalJson({ error: "Bad Request" }, 400);
      }
      throw new Error(`unexpected target on replacement transport: ${request.target}`);
    });
    const establish = stubEstablish(first, replacement);

    try {
      const start = await loginV2(EMAIL, "password", CLIENT_ID);
      expect(start.status).toBe("passkey_required");
      if (start.status !== "passkey_required") throw new Error("expected passkey_required");

      await fetchUser();

      await expect(finishPasskeyLogin(start, ASSERTION)).rejects.toBeInstanceOf(
        TransportV2PasskeyRestartRequired
      );
      expect(establish).toHaveBeenCalledTimes(2);
      expect(replacement.targets).toEqual(["/protected/user"]);
    } finally {
      establish.mockRestore();
    }
  });

  test("register finish with a cleared transport and expiring access token throws without handshaking", async () => {
    signIn("user-1");
    const first = stubTransport(60 * MINUTE_MS, async (request) => {
      if (request.target === "/protected/passkeys/register/start") {
        return logicalJson({ challenge_id: "reg-ch-gone", public_key_options: CREATION_OPTIONS });
      }
      throw new Error(`unexpected target on first transport: ${request.target}`);
    });
    const unexpected = stubTransport(60 * MINUTE_MS, async () =>
      logicalJson({ error: "Bad Request" }, 400)
    );
    const establish = stubEstablish(first, unexpected);

    try {
      const start = await startPasskeyRegistration("current-password", "Laptop");
      transportV2Runtime.clear();
      signInExpiringSoon("user-1");

      await expect(
        finishPasskeyRegistration(start.challenge_id, ATTESTATION)
      ).rejects.toBeInstanceOf(TransportV2PasskeyRestartRequired);
      expect(establish).toHaveBeenCalledTimes(1);
      expect(unexpected.targets).toEqual([]);
    } finally {
      establish.mockRestore();
    }
  });

  test("register finish with an expired transport and expiring access token throws without handshaking", async () => {
    signIn("user-1");
    const first = stubTransport(10 * MINUTE_MS, async (request) => {
      if (request.target === "/protected/passkeys/register/start") {
        return logicalJson({ challenge_id: "reg-ch-exp", public_key_options: CREATION_OPTIONS });
      }
      throw new Error(`unexpected target on first transport: ${request.target}`);
    });
    const unexpected = stubTransport(60 * MINUTE_MS, async () =>
      logicalJson({ error: "Bad Request" }, 400)
    );
    const establish = stubEstablish(first, unexpected);

    try {
      const start = await startPasskeyRegistration("current-password", "Laptop");
      nowMs += 11 * MINUTE_MS;
      signInExpiringSoon("user-1");

      await expect(
        finishPasskeyRegistration(start.challenge_id, ATTESTATION)
      ).rejects.toBeInstanceOf(TransportV2PasskeyRestartRequired);
      expect(establish).toHaveBeenCalledTimes(1);
      expect(unexpected.targets).toEqual([]);
    } finally {
      establish.mockRestore();
    }
  });

  test("step-up finish with a cleared transport and expiring access token throws without handshaking", async () => {
    signIn("user-1");
    const first = stubTransport(60 * MINUTE_MS, async (request) => {
      if (request.target === "/protected/passkeys/step-up/start") {
        return logicalJson({
          challenge_id: "step-up-ch-gone",
          public_key_options: REQUEST_OPTIONS
        });
      }
      throw new Error(`unexpected target on first transport: ${request.target}`);
    });
    const unexpected = stubTransport(60 * MINUTE_MS, async () =>
      logicalJson({ error: "Bad Request" }, 400)
    );
    const establish = stubEstablish(first, unexpected);

    try {
      const start = await startPasskeyStepUp("delete_passkey", "current-password");
      transportV2Runtime.clear();
      signInExpiringSoon("user-1");

      await expect(finishPasskeyStepUp(start.challenge_id, ASSERTION)).rejects.toBeInstanceOf(
        TransportV2PasskeyRestartRequired
      );
      expect(establish).toHaveBeenCalledTimes(1);
      expect(unexpected.targets).toEqual([]);
    } finally {
      establish.mockRestore();
    }
  });

  test("register finish rejects when an expiring-token refresh repairs the transport after an enclave reset", async () => {
    signIn("user-1");
    const first = stubTransport(60 * MINUTE_MS, async (request) => {
      if (request.target === "/protected/passkeys/register/start") {
        return logicalJson({
          challenge_id: "reg-ch-refresh-repair",
          public_key_options: CREATION_OPTIONS
        });
      }
      if (request.target === "/refresh") {
        throw new TransportV2UntrustedRecoveryHint("session_not_found");
      }
      throw new Error(`unexpected target on first transport: ${request.target}`);
    });
    const repaired = stubTransport(60 * MINUTE_MS, async (request) => {
      if (request.target === "/refresh") {
        return logicalJson({
          access_token: userToken("access", "user-1"),
          refresh_token: userToken("refresh", "user-1")
        });
      }
      throw new Error(`unexpected target on repaired transport: ${request.target}`);
    });
    const establish = stubEstablish(first, repaired);

    try {
      const start = await startPasskeyRegistration("current-password", "Laptop");
      signInExpiringSoon("user-1");

      await expect(
        finishPasskeyRegistration(start.challenge_id, ATTESTATION)
      ).rejects.toBeInstanceOf(TransportV2PasskeyRestartRequired);
      expect(establish).toHaveBeenCalledTimes(2);
      expect(repaired.targets).toEqual(["/refresh"]);
    } finally {
      establish.mockRestore();
    }
  });

  test("step-up finish rejects when an expiring-token refresh repairs the transport after an enclave reset", async () => {
    signIn("user-1");
    const first = stubTransport(60 * MINUTE_MS, async (request) => {
      if (request.target === "/protected/passkeys/step-up/start") {
        return logicalJson({
          challenge_id: "step-up-ch-refresh-repair",
          public_key_options: REQUEST_OPTIONS
        });
      }
      if (request.target === "/refresh") {
        throw new TransportV2UntrustedRecoveryHint("session_not_found");
      }
      throw new Error(`unexpected target on first transport: ${request.target}`);
    });
    const repaired = stubTransport(60 * MINUTE_MS, async (request) => {
      if (request.target === "/refresh") {
        return logicalJson({
          access_token: userToken("access", "user-1"),
          refresh_token: userToken("refresh", "user-1")
        });
      }
      throw new Error(`unexpected target on repaired transport: ${request.target}`);
    });
    const establish = stubEstablish(first, repaired);

    try {
      const start = await startPasskeyStepUp("delete_passkey", "current-password");
      signInExpiringSoon("user-1");

      await expect(finishPasskeyStepUp(start.challenge_id, ASSERTION)).rejects.toBeInstanceOf(
        TransportV2PasskeyRestartRequired
      );
      expect(establish).toHaveBeenCalledTimes(2);
      expect(repaired.targets).toEqual(["/refresh"]);
    } finally {
      establish.mockRestore();
    }
  });

  test("a 401 on the anonymous passkey finish expires the challenge; a fresh start is required", async () => {
    const transport = stubTransport(60 * MINUTE_MS, async (request) => {
      if (request.target === "/login/v2") {
        return logicalJson({
          status: "passkey_required",
          challenge_id: "login-ch-401",
          public_key_options: REQUEST_OPTIONS
        });
      }
      if (request.target === "/login/v2/passkey/finish") {
        return logicalJson({ error: "Challenge expired or already used" }, 401);
      }
      throw new Error(`unexpected target ${request.target}`);
    });
    const establish = stubEstablish(transport);

    try {
      const start = await loginV2(EMAIL, "password", CLIENT_ID);
      if (start.status !== "passkey_required") throw new Error("expected passkey_required");

      await expect(finishPasskeyLogin(start, ASSERTION)).rejects.toMatchObject({ status: 401 });

      // The one-time challenge is spent: retrying must fail before any bytes
      // go out, and the caller must start a fresh sign-in.
      await expect(finishPasskeyLogin(start, ASSERTION)).rejects.toBeInstanceOf(
        TransportV2PasskeyRestartRequired
      );
      expect(transport.targets).toEqual(["/login/v2", "/login/v2/passkey/finish"]);
    } finally {
      establish.mockRestore();
    }
  });

  test("an expiring-token refresh that stays on the starting transport lets finish proceed", async () => {
    signIn("user-1");
    const transport = stubTransport(60 * MINUTE_MS, async (request) => {
      if (request.target === "/protected/passkeys/step-up/start") {
        return logicalJson({
          challenge_id: "step-up-ch-same",
          public_key_options: REQUEST_OPTIONS
        });
      }
      if (request.target === "/refresh") {
        return logicalJson({
          access_token: userToken("access", "user-1"),
          refresh_token: userToken("refresh", "user-1")
        });
      }
      if (request.target === "/protected/passkeys/step-up/finish") {
        return logicalJson({
          step_up_token: "step-up-grant",
          action: "delete_passkey",
          passkey_id: PASSKEY.id,
          expires_in_seconds: 120
        });
      }
      throw new Error(`unexpected target ${request.target}`);
    });
    const establish = stubEstablish(transport);

    try {
      const start = await startPasskeyStepUp("delete_passkey", "current-password");
      signInExpiringSoon("user-1");

      const result = await finishPasskeyStepUp(start.challenge_id, ASSERTION);

      expect(result.step_up_token).toBe("step-up-grant");
      expect(establish).toHaveBeenCalledTimes(1);
      expect(transport.targets).toEqual([
        "/protected/passkeys/step-up/start",
        "/refresh",
        "/protected/passkeys/step-up/finish"
      ]);
    } finally {
      establish.mockRestore();
    }
  });
});
