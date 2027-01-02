import { afterEach, beforeEach, describe, expect, mock, spyOn, test } from "bun:test";
import {
  changePassword,
  completePasswordReset,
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

const SIGNED_IN_SESSION = "signed-in";

/** `sessionId` is the durable session; a refresh keeps it, a new sign-in changes it. */
function userToken(
  purpose: "access" | "refresh",
  principalId: string,
  expiresAt: number = 2_000_000_000,
  sessionId: string = SIGNED_IN_SESSION
): string {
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
        sid: `${principalId}:${sessionId}`,
        exp: expiresAt,
        tf: 2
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
    const assertStepUp = spyOn(transportV2Runtime, "assertPasskeyStepUpSession").mockImplementation(
      () => {}
    );
    restoreRequest = () => {
      request.mockRestore();
      assertFinish.mockRestore();
      assertStepUp.mockRestore();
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
    for (const target of ["/login/v2", "/protected/passkeys/register/start"]) {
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

    test("/protected/passkeys/step-up/start replaces a session with under eight minutes left", async () => {
      const expiring = fakeSession(7 * MINUTE_MS + 59_000);
      const fresh = fakeSession(60 * MINUTE_MS);
      const { runtime, establish } = runtimeWith(expiring, fresh);
      await send(runtime, "/v1/models");

      await send(runtime, "/protected/passkeys/step-up/start");

      expect(establish).toHaveBeenCalledTimes(2);
      expect(expiring.targets).toEqual(["/v1/models"]);
      expect(fresh.targets).toEqual(["/protected/passkeys/step-up/start"]);
    });

    test("/protected/passkeys/step-up/start reuses a session with more than eight minutes left", async () => {
      const current = fakeSession(8 * MINUTE_MS + 1_000);
      const { runtime, establish } = runtimeWith(current);
      await send(runtime, "/v1/models");

      await send(runtime, "/protected/passkeys/step-up/start");

      expect(establish).toHaveBeenCalledTimes(1);
      expect(current.targets).toEqual(["/v1/models", "/protected/passkeys/step-up/start"]);
    });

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
    const assertStepUp = spyOn(transportV2Runtime, "assertPasskeyStepUpSession").mockImplementation(
      () => {}
    );
    restoreRequest = () => {
      request.mockRestore();
      assertFinish.mockRestore();
      assertStepUp.mockRestore();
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
      jsonResponse({
        deleted_id: PASSKEY.id,
        remaining_passkeys: 1,
        revoked_sessions: 2,
        current_session_revoked: false
      });

    const result = await deletePasskey(PASSKEY.id, "step-up-token");

    expect(result).toEqual({
      deleted_id: PASSKEY.id,
      remaining_passkeys: 1,
      revoked_sessions: 2,
      current_session_revoked: false
    });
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
        current_session_revoked: true,
        access_token: accessToken,
        refresh_token: refreshToken
      });

    const result = await deletePasskey(PASSKEY.id, "step-up-token");

    expect(result).toEqual({
      deleted_id: PASSKEY.id,
      remaining_passkeys: 0,
      revoked_sessions: 3,
      current_session_revoked: true
    });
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
      access_token: userToken("access", principalId, undefined, "replacement"),
      refresh_token: userToken("refresh", principalId, undefined, "replacement")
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

    test.each([
      [
        "last-key deletion",
        () => deletePasskey(PASSKEY.id, "step-up-token"),
        { deleted_id: PASSKEY.id, remaining_passkeys: 0, revoked_sessions: 1 }
      ],
      [
        "changePassword",
        () => changePassword("current-password", "new-password"),
        { message: "Password changed successfully" }
      ],
      [
        "first-passkey enrollment",
        () => finishPasskeyRegistration(CHALLENGE_ID, ATTESTATION),
        { passkey: PASSKEY, user_verified: true }
      ]
    ] as const)(
      "%s installs after a same-session refresh and then a rejected refresh",
      async (_name, start, body) => {
        const gate = deferred<Response>();
        let sawRequest = false;
        respond = () => {
          sawRequest = true;
          return gate.promise;
        };
        const pending = start();
        while (!sawRequest) {
          await new Promise((resolve) => setImmediate(resolve));
        }

        // One refresh rotates the same session, then the next one is rejected.
        installTransportV2Credentials(
          API_URL,
          "user",
          userToken("access", "user-1", 2_000_000_050),
          userToken("refresh", "user-1", 2_000_000_050),
          snapshotTransportV2Auth(API_URL, "user")
        );
        const refreshed = snapshotTransportV2Auth(API_URL, "user");
        expect(clearTransportV2CredentialsIfCurrent(refreshed)).toBe(true);

        const replacement = replacementBody("user-1");
        gate.resolve(jsonResponse({ ...body, ...replacement }));
        await pending;
        expect(readTransportV2Credentials(API_URL, "user")).toMatchObject({
          principalId: "user-1",
          accessToken: replacement.access_token
        });
      }
    );

    test("a replacement does not overwrite a newer sign-in of the same account", async () => {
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
      const otherTab = userToken("access", "user-1", undefined, "other-tab");
      installTransportV2Credentials(
        API_URL,
        "user",
        otherTab,
        userToken("refresh", "user-1", undefined, "other-tab")
      );

      gate.resolve(
        jsonResponse({ message: "Password changed successfully", ...replacementBody("user-1") })
      );

      await expect(pending).rejects.toBeInstanceOf(TransportV2AuthorityChangedError);
      expect(readTransportV2Credentials(API_URL, "user")?.accessToken).toBe(otherTab);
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

  describe("deleting a passkey vs concurrent session changes", () => {
    const deleted = (currentSessionRevoked: boolean | undefined) => ({
      deleted_id: PASSKEY.id,
      remaining_passkeys: 1,
      revoked_sessions: 1,
      ...(currentSessionRevoked === undefined
        ? {}
        : { current_session_revoked: currentSessionRevoked })
    });

    /** Starts a deletion, runs `during` while it is in flight, then delivers `body`. */
    async function deleteWhile(during: () => void, body: unknown) {
      const gate = deferred<Response>();
      let sawRequest = false;
      respond = () => {
        sawRequest = true;
        return gate.promise;
      };
      const invalidations = mock(() => {});
      const unsubscribe = subscribeTransportV2AuthInvalidation(API_URL, "user", invalidations);
      const pending = deletePasskey(PASSKEY.id, "step-up-token");
      while (!sawRequest) {
        await new Promise((resolve) => setImmediate(resolve));
      }
      during();
      invalidations.mockClear();
      gate.resolve(jsonResponse(body));
      const outcome = await pending.then(
        (value) => ({ value }),
        (error: unknown) => ({ error })
      );
      unsubscribe();
      return { outcome, invalidations: invalidations.mock.calls.length };
    }

    const refreshSameSession = () => {
      installTransportV2Credentials(
        API_URL,
        "user",
        userToken("access", "user-1"),
        userToken("refresh", "user-1"),
        snapshotTransportV2Auth(API_URL, "user")
      );
    };

    test.each([
      ["nothing else happens", () => {}],
      ["the same session refreshes", refreshSameSession]
    ] as const)(
      "removing this session's key signs this client out when %s",
      async (_case, during) => {
        const { outcome, invalidations } = await deleteWhile(during, deleted(true));

        expect(outcome).toEqual({ value: deleted(true) });
        expect(readTransportV2Credentials(API_URL, "user")).toBeNull();
        expect(invalidations).toBe(1);
      }
    );

    test("a server without current_session_revoked is treated as having revoked this session", async () => {
      const { outcome } = await deleteWhile(() => {}, deleted(undefined));

      expect(outcome).toEqual({ value: deleted(true) });
      expect(readTransportV2Credentials(API_URL, "user")).toBeNull();
    });

    test.each([
      ["nothing else happens", () => {}],
      ["the same session refreshes", refreshSameSession]
    ] as const)("removing another key keeps this session when %s", async (_case, during) => {
      const { outcome, invalidations } = await deleteWhile(() => {
        during();
      }, deleted(false));
      const kept = readTransportV2Credentials(API_URL, "user");

      expect(outcome).toEqual({ value: deleted(false) });
      expect(kept?.principalId).toBe("user-1");
      expect(invalidations).toBe(0);
    });

    test.each([
      ["another account signs in", () => signIn("user-2"), "user-2"],
      ["the same account signs in again", () => signIn("user-1"), "user-1"]
    ] as const)(
      "a self-revoking deletion leaves the new sign-in alone when %s",
      async (_case, during, principalId) => {
        let newer: string | undefined;
        const { outcome, invalidations } = await deleteWhile(() => {
          during();
          newer = readTransportV2Credentials(API_URL, "user")?.accessToken;
        }, deleted(true));

        // The response belongs to a sign-in this client already replaced.
        expect(outcome).toEqual({ error: expect.any(TransportV2AuthorityChangedError) });
        expect(readTransportV2Credentials(API_URL, "user")).toMatchObject({
          principalId,
          accessToken: newer
        });
        expect(invalidations).toBe(0);
      }
    );

    test("a reset that replaced this session mid-flight keeps its new session", async () => {
      const gate = deferred<Response>();
      const resetTokens = {
        access_token: userToken("access", "user-1", undefined, "after-reset"),
        refresh_token: userToken("refresh", "user-1", undefined, "after-reset")
      };
      respond = () =>
        seen[seen.length - 1].request.target === "/password-reset/v2/complete"
          ? jsonResponse({ message: "Password reset.", user_id: "user-1", ...resetTokens })
          : gate.promise;
      const pending = deletePasskey(PASSKEY.id, "step-up-token");
      while (seen.length === 0) {
        await new Promise((resolve) => setImmediate(resolve));
      }
      await completePasswordReset(EMAIL, "ABCD1234", "secret", "new-password", CLIENT_ID, {
        mode: "destructive",
        acknowledgeDataLoss: true
      });

      gate.resolve(jsonResponse(deleted(true)));

      await pending.catch(() => {});
      expect(readTransportV2Credentials(API_URL, "user")?.accessToken).toBe(
        resetTokens.access_token
      );
    });

    test("another tab signing the same account in again keeps that tab's session", async () => {
      const otherTab = {
        access: userToken("access", "user-1", undefined, "other-tab"),
        refresh: userToken("refresh", "user-1", undefined, "other-tab")
      };
      const { outcome, invalidations } = await deleteWhile(() => {
        // Another tab writes the shared slot; this tab's authority is unchanged.
        installTransportV2Credentials(API_URL, "user", otherTab.access, otherTab.refresh);
      }, deleted(true));

      expect(outcome).toEqual({ value: deleted(true) });
      expect(readTransportV2Credentials(API_URL, "user")).toMatchObject({
        accessToken: otherTab.access,
        revision: 2
      });
      expect(invalidations).toBe(0);
    });

    test("a late refresh of the revoked session cannot restore it", async () => {
      const predecessor = snapshotTransportV2Auth(API_URL, "user");
      respond = () => jsonResponse(deleted(true));

      await deletePasskey(PASSKEY.id, "step-up-token");

      expect(() =>
        installTransportV2Credentials(
          API_URL,
          "user",
          userToken("access", "user-1"),
          userToken("refresh", "user-1"),
          predecessor
        )
      ).toThrow(TransportV2AuthorityChangedError);
      expect(readTransportV2Credentials(API_URL, "user")).toBeNull();
    });

    test("a late refresh of the old session cannot overwrite a last-key replacement", async () => {
      const predecessor = snapshotTransportV2Auth(API_URL, "user");
      const replacement = {
        access_token: userToken("access", "user-1", 2_000_000_100),
        refresh_token: userToken("refresh", "user-1", 2_000_000_100)
      };
      respond = () =>
        jsonResponse({
          ...deleted(true),
          remaining_passkeys: 0,
          ...replacement
        });

      await deletePasskey(PASSKEY.id, "step-up-token");

      expect(() =>
        installTransportV2Credentials(
          API_URL,
          "user",
          userToken("access", "user-1"),
          userToken("refresh", "user-1"),
          predecessor
        )
      ).toThrow(TransportV2AuthorityChangedError);
      expect(clearTransportV2CredentialsIfCurrent(predecessor)).toBe(false);
      expect(readTransportV2Credentials(API_URL, "user")?.accessToken).toBe(
        replacement.access_token
      );
    });

    test("an explicit sign-out before a last-key replacement arrives discards it", async () => {
      const { outcome } = await deleteWhile(() => clearTransportV2Credentials(API_URL, "user"), {
        ...deleted(true),
        remaining_passkeys: 0,
        access_token: userToken("access", "user-1"),
        refresh_token: userToken("refresh", "user-1")
      });

      expect("error" in outcome && isAccountCredentialMismatchError(outcome.error)).toBe(true);
      expect(readTransportV2Credentials(API_URL, "user")).toBeNull();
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
    const current = stubTransport(15 * MINUTE_MS, async (request) => {
      if (request.target === "/protected/user") {
        return logicalJson({ user: { id: "user-1" } });
      }
      if (request.target === "/protected/passkeys/step-up/start") {
        return logicalJson({ challenge_id: "step-up-keep", public_key_options: REQUEST_OPTIONS });
      }
      if (request.target === "/protected/passkeys/step-up/finish") {
        return logicalJson({
          step_up_token: "grant-on-current",
          action: "register_passkey",
          passkey_id: PASSKEY.id,
          expires_in_seconds: 120
        });
      }
      if (request.target === "/protected/passkeys/register/start") {
        return logicalJson({ challenge_id: "reg-keep", public_key_options: CREATION_OPTIONS });
      }
      throw new Error(`unexpected target ${request.target}`);
    });
    const establish = stubEstablish(current);

    try {
      await fetchUser();
      const stepUpStart = await startPasskeyStepUp("register_passkey", "current-password");
      nowMs += 9 * MINUTE_MS;
      const stepUp = await finishPasskeyStepUp(stepUpStart.challenge_id, ASSERTION);
      nowMs += MINUTE_MS;
      // Only 5 minutes remain on the transport, below the 6-minute first-key
      // threshold, yet step-up registration must keep the issuing transport.
      const regStart = await startPasskeyRegistration({
        step_up_token: stepUp.step_up_token,
        label: "Backup Key"
      });

      expect(regStart.challenge_id).toBe("reg-keep");
      expect(establish).toHaveBeenCalledTimes(1);
      expect(current.targets).toEqual([
        "/protected/user",
        "/protected/passkeys/step-up/start",
        "/protected/passkeys/step-up/finish",
        "/protected/passkeys/register/start"
      ]);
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

  describe("step-up grant pinning and single-spend enforcement", () => {
    const STEP_UP_SPEND_CASES = [
      {
        name: "POST /protected/passkeys/register/start",
        action: "register_passkey" as const,
        target: "/protected/passkeys/register/start",
        spend: (stepUpToken: string) =>
          startPasskeyRegistration({ step_up_token: stepUpToken, label: "Backup Key" }),
        successBody: () => ({ challenge_id: "reg-pinned", public_key_options: CREATION_OPTIONS })
      },
      {
        name: "DELETE /protected/passkeys/:id",
        action: "delete_passkey" as const,
        target: `/protected/passkeys/${PASSKEY.id}`,
        spend: (stepUpToken: string) => deletePasskey(PASSKEY.id, stepUpToken),
        successBody: () => ({
          deleted_id: PASSKEY.id,
          remaining_passkeys: 1,
          revoked_sessions: 0
        })
      },
      {
        name: "POST /protected/change_password",
        action: "change_password" as const,
        target: "/protected/change_password",
        spend: (stepUpToken: string) => changePassword(undefined, "new-password", stepUpToken),
        successBody: () => ({
          message: "Password changed successfully",
          access_token: userToken("access", "user-1"),
          refresh_token: userToken("refresh", "user-1")
        })
      },
      {
        name: "POST /protected/recovery-code/enroll",
        action: "recovery_enroll" as const,
        target: "/protected/recovery-code/enroll",
        spend: (stepUpToken: string) => enrollRecoveryCode(undefined, undefined, stepUpToken),
        successBody: () => ({ recovery_code: "MPLRC1-ENROLLED" })
      },
      {
        name: "POST /protected/recovery-code/rotate",
        action: "recovery_rotate" as const,
        target: "/protected/recovery-code/rotate",
        spend: (stepUpToken: string) => rotateRecoveryCode(undefined, undefined, stepUpToken),
        successBody: () => ({ recovery_code: "MPLRC1-ROTATED" })
      },
      {
        name: "DELETE /protected/recovery-code",
        action: "recovery_disable" as const,
        target: "/protected/recovery-code",
        spend: (stepUpToken: string) => disableRecoveryCode(undefined, undefined, stepUpToken),
        successBody: () => ({ message: "Recovery disabled successfully" })
      }
    ] as const;

    const NON_REGISTRATION_STEP_UP_CASES = STEP_UP_SPEND_CASES.filter(
      (entry) => entry.action !== "register_passkey"
    );

    let grantSequence = 0;

    function nextGrantToken(prefix: string): string {
      grantSequence += 1;
      return `${prefix}-${grantSequence}`;
    }

    test.each(STEP_UP_SPEND_CASES)(
      "$name rejects with restart required when transport is replaced before send",
      async (entry) => {
        signIn("user-1");
        const grantToken = nextGrantToken("grant-before-loss");
        const first = stubTransport(60 * MINUTE_MS, async (request) => {
          if (request.target === "/protected/passkeys/step-up/start") {
            return logicalJson({
              challenge_id: "ch-before-loss",
              public_key_options: REQUEST_OPTIONS
            });
          }
          if (request.target === "/protected/passkeys/step-up/finish") {
            return logicalJson({
              step_up_token: grantToken,
              action: entry.action,
              passkey_id: PASSKEY.id,
              expires_in_seconds: 120
            });
          }
          if (request.target === "/protected/user") {
            throw new TransportV2UntrustedRecoveryHint("session_not_found");
          }
          throw new Error(`unexpected target on first transport: ${request.target}`);
        });
        const replacement = stubTransport(60 * MINUTE_MS, async (request) => {
          if (request.target === "/protected/user") {
            return logicalJson({ user: { id: "user-1" } });
          }
          throw new Error(`spend must not reach replacement transport: ${request.target}`);
        });
        const establish = stubEstablish(first, replacement);

        try {
          const start = await startPasskeyStepUp(entry.action, "current-password");
          const grant = await finishPasskeyStepUp(start.challenge_id, ASSERTION);

          // An unrelated request repairs onto a replacement transport.
          await fetchUser();

          await expect(entry.spend(grant.step_up_token)).rejects.toBeInstanceOf(
            TransportV2PasskeyRestartRequired
          );
          expect(establish).toHaveBeenCalledTimes(2);
          expect(first.targets.filter((target) => target === entry.target)).toHaveLength(0);
          expect(replacement.targets).toEqual(["/protected/user"]);
        } finally {
          establish.mockRestore();
        }
      }
    );

    test.each(STEP_UP_SPEND_CASES)(
      "$name rejects with restart required on transport loss after send without recovery replay",
      async (entry) => {
        signIn("user-1");
        const grantToken = nextGrantToken("grant-after-loss");
        const first = stubTransport(60 * MINUTE_MS, async (request) => {
          if (request.target === "/protected/passkeys/step-up/start") {
            return logicalJson({
              challenge_id: "ch-after-loss",
              public_key_options: REQUEST_OPTIONS
            });
          }
          if (request.target === "/protected/passkeys/step-up/finish") {
            return logicalJson({
              step_up_token: grantToken,
              action: entry.action,
              passkey_id: PASSKEY.id,
              expires_in_seconds: 120
            });
          }
          if (request.target === entry.target) {
            throw new TransportV2UntrustedRecoveryHint("session_not_found");
          }
          throw new Error(`unexpected target on first transport: ${request.target}`);
        });
        const unexpectedReplacement = stubTransport(60 * MINUTE_MS, async () =>
          logicalJson({ error: "Unauthorized" }, 401)
        );
        const establish = stubEstablish(first, unexpectedReplacement);

        try {
          const start = await startPasskeyStepUp(entry.action, "current-password");
          const grant = await finishPasskeyStepUp(start.challenge_id, ASSERTION);

          await expect(entry.spend(grant.step_up_token)).rejects.toBeInstanceOf(
            TransportV2PasskeyRestartRequired
          );
          expect(establish).toHaveBeenCalledTimes(1);
          expect(first.targets.filter((target) => target === entry.target)).toHaveLength(1);
          expect(unexpectedReplacement.targets).toEqual([]);
        } finally {
          establish.mockRestore();
        }
      }
    );

    test.each(STEP_UP_SPEND_CASES)(
      "$name rejects before send when the account switches after grant issuance",
      async (entry) => {
        signIn("user-1");
        const grantToken = nextGrantToken("grant-switch-before");
        const transport = stubTransport(60 * MINUTE_MS, async (request) => {
          if (request.target === "/protected/passkeys/step-up/start") {
            return logicalJson({
              challenge_id: "ch-switch-before",
              public_key_options: REQUEST_OPTIONS
            });
          }
          if (request.target === "/protected/passkeys/step-up/finish") {
            return logicalJson({
              step_up_token: grantToken,
              action: entry.action,
              passkey_id: PASSKEY.id,
              expires_in_seconds: 120
            });
          }
          throw new Error(`spend must not leave after account switch: ${request.target}`);
        });
        const establish = stubEstablish(transport);

        try {
          const start = await startPasskeyStepUp(entry.action, "current-password");
          const grant = await finishPasskeyStepUp(start.challenge_id, ASSERTION);

          signIn("user-2");

          await expect(entry.spend(grant.step_up_token)).rejects.toBeInstanceOf(
            TransportV2AuthorityChangedError
          );
          expect(transport.targets.filter((target) => target === entry.target)).toHaveLength(0);
          expect(readTransportV2Credentials(API_URL, "user")?.principalId).toBe("user-2");
        } finally {
          establish.mockRestore();
        }
      }
    );

    test.each(STEP_UP_SPEND_CASES)(
      "$name rejects an account switch while the spend is in flight with at most one wire send",
      async (entry) => {
        signIn("user-1");
        const grantToken = nextGrantToken("grant-switch-after");
        const sent = deferred<void>();
        const release = deferred<ReturnType<typeof logicalJson>>();
        const transport = stubTransport(60 * MINUTE_MS, async (request) => {
          if (request.target === "/protected/passkeys/step-up/start") {
            return logicalJson({
              challenge_id: "ch-switch-after",
              public_key_options: REQUEST_OPTIONS
            });
          }
          if (request.target === "/protected/passkeys/step-up/finish") {
            return logicalJson({
              step_up_token: grantToken,
              action: entry.action,
              passkey_id: PASSKEY.id,
              expires_in_seconds: 120
            });
          }
          if (request.target === entry.target) {
            sent.resolve();
            return release.promise;
          }
          throw new Error(`unexpected target: ${request.target}`);
        });
        const establish = stubEstablish(transport);

        try {
          const start = await startPasskeyStepUp(entry.action, "current-password");
          const grant = await finishPasskeyStepUp(start.challenge_id, ASSERTION);

          const pending = entry.spend(grant.step_up_token);
          await sent.promise;
          signIn("user-2");
          release.resolve(logicalJson(entry.successBody()));

          const caught = await pending.catch((error) => error);
          expect(isAccountCredentialMismatchError(caught)).toBe(true);
          expect(transport.targets.filter((target) => target === entry.target)).toHaveLength(1);
          expect(readTransportV2Credentials(API_URL, "user")?.principalId).toBe("user-2");
        } finally {
          establish.mockRestore();
        }
      }
    );

    test.each(STEP_UP_SPEND_CASES)(
      "$name releases a single-use grant after its first spend",
      async (entry) => {
        signIn("user-1");
        const grantToken = nextGrantToken("grant-once");
        const transport = stubTransport(60 * MINUTE_MS, async (request) => {
          if (request.target === "/protected/passkeys/step-up/start") {
            return logicalJson({ challenge_id: "ch-once", public_key_options: REQUEST_OPTIONS });
          }
          if (request.target === "/protected/passkeys/step-up/finish") {
            return logicalJson({
              step_up_token: grantToken,
              action: entry.action,
              passkey_id: PASSKEY.id,
              expires_in_seconds: 120
            });
          }
          if (request.target === entry.target) {
            return logicalJson(entry.successBody());
          }
          throw new Error(`unexpected target: ${request.target}`);
        });
        const establish = stubEstablish(transport);

        try {
          const start = await startPasskeyStepUp(entry.action, "current-password");
          const grant = await finishPasskeyStepUp(start.challenge_id, ASSERTION);

          await entry.spend(grant.step_up_token);
          await expect(entry.spend(grant.step_up_token)).rejects.toBeInstanceOf(
            TransportV2PasskeyRestartRequired
          );
          expect(transport.targets.filter((target) => target === entry.target)).toHaveLength(1);
        } finally {
          establish.mockRestore();
        }
      }
    );

    test.each(STEP_UP_SPEND_CASES)(
      "$name rejects an empty step_up_token before handshaking",
      async (entry) => {
        signIn("user-1");
        const establish = stubEstablish();
        try {
          await expect(entry.spend("")).rejects.toThrow(/non-empty step_up_token/);
          expect(establish).not.toHaveBeenCalled();
        } finally {
          establish.mockRestore();
        }
      }
    );

    test("a proactive token refresh that stays on the issuing transport lets a step-up spend proceed", async () => {
      signIn("user-1");
      const grantToken = nextGrantToken("grant-refresh-same");
      const transport = stubTransport(60 * MINUTE_MS, async (request) => {
        if (request.target === "/protected/passkeys/step-up/start") {
          return logicalJson({
            challenge_id: "ch-refresh-same",
            public_key_options: REQUEST_OPTIONS
          });
        }
        if (request.target === "/protected/passkeys/step-up/finish") {
          return logicalJson({
            step_up_token: grantToken,
            action: "delete_passkey",
            passkey_id: PASSKEY.id,
            expires_in_seconds: 120
          });
        }
        if (request.target === "/refresh") {
          return logicalJson({
            access_token: userToken("access", "user-1"),
            refresh_token: userToken("refresh", "user-1")
          });
        }
        if (request.target === `/protected/passkeys/${PASSKEY.id}`) {
          return logicalJson({
            deleted_id: PASSKEY.id,
            remaining_passkeys: 1,
            revoked_sessions: 0
          });
        }
        throw new Error(`unexpected target: ${request.target}`);
      });
      const establish = stubEstablish(transport);

      try {
        const start = await startPasskeyStepUp("delete_passkey", "current-password");
        const grant = await finishPasskeyStepUp(start.challenge_id, ASSERTION);
        signInExpiringSoon("user-1");

        const result = await deletePasskey(PASSKEY.id, grant.step_up_token);
        expect(result.deleted_id).toBe(PASSKEY.id);
        expect(establish).toHaveBeenCalledTimes(1);
        expect(transport.targets).toEqual([
          "/protected/passkeys/step-up/start",
          "/protected/passkeys/step-up/finish",
          "/refresh",
          `/protected/passkeys/${PASSKEY.id}`
        ]);
      } finally {
        establish.mockRestore();
      }
    });

    test("a spend refused with an expired access token keeps the grant for a retry after refresh", async () => {
      signIn("user-1");
      const grantToken = nextGrantToken("grant-access-expired");
      const spendTarget = `/protected/passkeys/${PASSKEY.id}`;
      const refreshed = deferred<void>();
      let spends = 0;
      const transport = stubTransport(60 * MINUTE_MS, async (request) => {
        if (request.target === "/protected/passkeys/step-up/start") {
          return logicalJson({
            challenge_id: "ch-access-expired",
            public_key_options: REQUEST_OPTIONS
          });
        }
        if (request.target === "/protected/passkeys/step-up/finish") {
          return logicalJson({
            step_up_token: grantToken,
            action: "delete_passkey",
            passkey_id: PASSKEY.id,
            expires_in_seconds: 120
          });
        }
        if (request.target === "/refresh") {
          refreshed.resolve();
          return logicalJson({
            access_token: userToken("access", "user-1"),
            refresh_token: userToken("refresh", "user-1")
          });
        }
        if (request.target === spendTarget) {
          spends += 1;
          if (spends === 1) {
            return logicalJson({ status: 401, message: "Invalid JWT" }, 401, [
              { name: "x-opensecret-error-contract", value: "1" },
              { name: "x-opensecret-error-code", value: "access_token_expired" }
            ]);
          }
          return logicalJson({
            deleted_id: PASSKEY.id,
            remaining_passkeys: 1,
            revoked_sessions: 0
          });
        }
        throw new Error(`unexpected target: ${request.target}`);
      });
      const establish = stubEstablish(transport);

      try {
        const start = await startPasskeyStepUp("delete_passkey", "current-password");
        const grant = await finishPasskeyStepUp(start.challenge_id, ASSERTION);

        // The server rejects the token before it reads the grant, so the
        // grant is still unspent and survives the same-transport refresh.
        await expect(deletePasskey(PASSKEY.id, grant.step_up_token)).rejects.toMatchObject({
          status: 401
        });
        await refreshed.promise;
        await Promise.resolve();

        const result = await deletePasskey(PASSKEY.id, grant.step_up_token);
        expect(result.deleted_id).toBe(PASSKEY.id);
        expect(establish).toHaveBeenCalledTimes(1);
        expect(transport.targets).toEqual([
          "/protected/passkeys/step-up/start",
          "/protected/passkeys/step-up/finish",
          spendTarget,
          "/refresh",
          spendTarget
        ]);
      } finally {
        establish.mockRestore();
      }
    });

    test("a proactive token refresh that repairs onto a new transport blocks the step-up spend", async () => {
      signIn("user-1");
      const grantToken = nextGrantToken("grant-refresh-repair");
      const first = stubTransport(60 * MINUTE_MS, async (request) => {
        if (request.target === "/protected/passkeys/step-up/start") {
          return logicalJson({
            challenge_id: "ch-refresh-repair",
            public_key_options: REQUEST_OPTIONS
          });
        }
        if (request.target === "/protected/passkeys/step-up/finish") {
          return logicalJson({
            step_up_token: grantToken,
            action: "delete_passkey",
            passkey_id: PASSKEY.id,
            expires_in_seconds: 120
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
        throw new Error(`spend must not reach repaired transport: ${request.target}`);
      });
      const establish = stubEstablish(first, repaired);

      try {
        const start = await startPasskeyStepUp("delete_passkey", "current-password");
        const grant = await finishPasskeyStepUp(start.challenge_id, ASSERTION);
        signInExpiringSoon("user-1");

        await expect(deletePasskey(PASSKEY.id, grant.step_up_token)).rejects.toBeInstanceOf(
          TransportV2PasskeyRestartRequired
        );
        expect(establish).toHaveBeenCalledTimes(2);
        expect(repaired.targets).toEqual(["/refresh"]);
      } finally {
        establish.mockRestore();
      }
    });

    test.each(NON_REGISTRATION_STEP_UP_CASES)(
      "$name rotates a session under eight minutes and finishes a full challenge-plus-grant window on the fresh transport",
      async (entry) => {
        signIn("user-1");
        const grantToken = nextGrantToken("grant-8m-rotate");
        const expiring = stubTransport(7 * MINUTE_MS + 59_000, async (request) => {
          if (request.target === "/protected/user") {
            return logicalJson({ user: { id: "user-1" } });
          }
          throw new Error(
            `step-up should rotate before using expiring transport: ${request.target}`
          );
        });
        const fresh = stubTransport(60 * MINUTE_MS, async (request) => {
          if (request.target === "/protected/passkeys/step-up/start") {
            return logicalJson({
              challenge_id: "ch-8m-rotate",
              public_key_options: REQUEST_OPTIONS
            });
          }
          if (request.target === "/protected/passkeys/step-up/finish") {
            return logicalJson({
              step_up_token: grantToken,
              action: entry.action,
              passkey_id: PASSKEY.id,
              expires_in_seconds: 120
            });
          }
          if (request.target === entry.target) {
            return logicalJson(entry.successBody());
          }
          throw new Error(`unexpected target on fresh transport: ${request.target}`);
        });
        const establish = stubEstablish(expiring, fresh);

        try {
          await fetchUser();
          const start = await startPasskeyStepUp(entry.action, "current-password");
          nowMs += 5 * MINUTE_MS;
          const grant = await finishPasskeyStepUp(start.challenge_id, ASSERTION);
          nowMs += 2 * MINUTE_MS - 1_000;
          await entry.spend(grant.step_up_token);

          expect(establish).toHaveBeenCalledTimes(2);
          expect(expiring.targets).toEqual(["/protected/user"]);
          expect(fresh.targets).toEqual([
            "/protected/passkeys/step-up/start",
            "/protected/passkeys/step-up/finish",
            entry.target
          ]);
        } finally {
          establish.mockRestore();
        }
      }
    );

    test.each(NON_REGISTRATION_STEP_UP_CASES)(
      "$name reuses a session with eight minutes left across the full challenge, grant, and skew window",
      async (entry) => {
        signIn("user-1");
        const grantToken = nextGrantToken("grant-8m-reuse");
        const transport = stubTransport(8 * MINUTE_MS + 1_000, async (request) => {
          if (request.target === "/protected/user") {
            return logicalJson({ user: { id: "user-1" } });
          }
          if (request.target === "/protected/passkeys/step-up/start") {
            return logicalJson({
              challenge_id: "ch-8m-reuse",
              public_key_options: REQUEST_OPTIONS
            });
          }
          if (request.target === "/protected/passkeys/step-up/finish") {
            return logicalJson({
              step_up_token: grantToken,
              action: entry.action,
              passkey_id: PASSKEY.id,
              expires_in_seconds: 120
            });
          }
          if (request.target === entry.target) {
            return logicalJson(entry.successBody());
          }
          throw new Error(`unexpected target: ${request.target}`);
        });
        const establish = stubEstablish(transport);

        try {
          await fetchUser();
          const start = await startPasskeyStepUp(entry.action, "current-password");
          // 5m challenge + 1m59s grant leaves > 1m of skew margin on the 8m session.
          nowMs += 5 * MINUTE_MS;
          const grant = await finishPasskeyStepUp(start.challenge_id, ASSERTION);
          nowMs += 2 * MINUTE_MS - 1_000;
          await entry.spend(grant.step_up_token);

          expect(establish).toHaveBeenCalledTimes(1);
          expect(transport.targets).toEqual([
            "/protected/user",
            "/protected/passkeys/step-up/start",
            "/protected/passkeys/step-up/finish",
            entry.target
          ]);
        } finally {
          establish.mockRestore();
        }
      }
    );

    test("clearing the local transport before spending a step-up grant throws restart required without handshaking", async () => {
      signIn("user-1");
      const grantToken = nextGrantToken("grant-cleared");
      const transport = stubTransport(60 * MINUTE_MS, async (request) => {
        if (request.target === "/protected/passkeys/step-up/start") {
          return logicalJson({ challenge_id: "ch-cleared", public_key_options: REQUEST_OPTIONS });
        }
        if (request.target === "/protected/passkeys/step-up/finish") {
          return logicalJson({
            step_up_token: grantToken,
            action: "delete_passkey",
            passkey_id: PASSKEY.id,
            expires_in_seconds: 120
          });
        }
        throw new Error(`unexpected target: ${request.target}`);
      });
      const unexpected = stubTransport(60 * MINUTE_MS, async () =>
        logicalJson({ error: "Unauthorized" }, 401)
      );
      const establish = stubEstablish(transport, unexpected);

      try {
        const start = await startPasskeyStepUp("delete_passkey", "current-password");
        const grant = await finishPasskeyStepUp(start.challenge_id, ASSERTION);

        transportV2Runtime.clear();

        await expect(deletePasskey(PASSKEY.id, grant.step_up_token)).rejects.toBeInstanceOf(
          TransportV2PasskeyRestartRequired
        );
        expect(establish).toHaveBeenCalledTimes(1);
        expect(unexpected.targets).toEqual([]);
      } finally {
        establish.mockRestore();
      }
    });

    test("signing out and signing back into the same account invalidates a prior step-up grant before send", async () => {
      signIn("user-1");
      const grantToken = nextGrantToken("grant-relogin");
      const transport = stubTransport(60 * MINUTE_MS, async (request) => {
        if (request.target === "/protected/passkeys/step-up/start") {
          return logicalJson({ challenge_id: "ch-relogin", public_key_options: REQUEST_OPTIONS });
        }
        if (request.target === "/protected/passkeys/step-up/finish") {
          return logicalJson({
            step_up_token: grantToken,
            action: "change_password",
            passkey_id: PASSKEY.id,
            expires_in_seconds: 120
          });
        }
        throw new Error(`spend must not leave after re-login: ${request.target}`);
      });
      const establish = stubEstablish(transport);

      try {
        const start = await startPasskeyStepUp("change_password", "current-password");
        const grant = await finishPasskeyStepUp(start.challenge_id, ASSERTION);

        clearTransportV2Credentials(API_URL, "user");
        signIn("user-1");

        await expect(
          changePassword(undefined, "new-password", grant.step_up_token)
        ).rejects.toBeInstanceOf(TransportV2AuthorityChangedError);
        expect(transport.targets).toEqual([
          "/protected/passkeys/step-up/start",
          "/protected/passkeys/step-up/finish"
        ]);
      } finally {
        establish.mockRestore();
      }
    });

    test("additional registration rotates a session under 14 minutes before starting step-up", async () => {
      signIn("user-1");
      const grantToken = nextGrantToken("grant-14m-rotate");
      const expiring = stubTransport(13 * MINUTE_MS + 59_000, async (request) => {
        if (request.target === "/protected/user") {
          return logicalJson({ user: { id: "user-1" } });
        }
        throw new Error(
          `register step-up should rotate before using expiring transport: ${request.target}`
        );
      });
      const fresh = stubTransport(60 * MINUTE_MS, async (request) => {
        if (request.target === "/protected/passkeys/step-up/start") {
          return logicalJson({
            challenge_id: "ch-14m-rotate-step-up",
            public_key_options: REQUEST_OPTIONS
          });
        }
        if (request.target === "/protected/passkeys/step-up/finish") {
          return logicalJson({
            step_up_token: grantToken,
            action: "register_passkey",
            passkey_id: PASSKEY.id,
            expires_in_seconds: 120
          });
        }
        if (request.target === "/protected/passkeys/register/start") {
          return logicalJson({
            challenge_id: "ch-14m-rotate-reg",
            public_key_options: CREATION_OPTIONS
          });
        }
        if (request.target === "/protected/passkeys/register/finish") {
          return logicalJson({ passkey: PASSKEY, user_verified: true });
        }
        throw new Error(`unexpected target on fresh transport: ${request.target}`);
      });
      const establish = stubEstablish(expiring, fresh);

      try {
        await fetchUser();
        const stepUpStart = await startPasskeyStepUp("register_passkey", "current-password");
        nowMs += 5 * MINUTE_MS;
        const grant = await finishPasskeyStepUp(stepUpStart.challenge_id, ASSERTION);
        nowMs += 2 * MINUTE_MS - 1_000;
        const regStart = await startPasskeyRegistration({
          step_up_token: grant.step_up_token,
          label: "Backup Key"
        });
        nowMs += 5 * MINUTE_MS;
        const enrolled = await finishPasskeyRegistration(regStart.challenge_id, ATTESTATION);

        expect(enrolled.passkey.id).toBe(PASSKEY.id);
        expect(establish).toHaveBeenCalledTimes(2);
        expect(expiring.targets).toEqual(["/protected/user"]);
        expect(fresh.targets).toEqual([
          "/protected/passkeys/step-up/start",
          "/protected/passkeys/step-up/finish",
          "/protected/passkeys/register/start",
          "/protected/passkeys/register/finish"
        ]);
      } finally {
        establish.mockRestore();
      }
    });

    test("additional registration completes the full two-prompt window on a 14-minute transport without rotation", async () => {
      signIn("user-1");
      const grantToken = nextGrantToken("grant-14m");
      const transport = stubTransport(14 * MINUTE_MS + 1_000, async (request) => {
        if (request.target === "/protected/user") {
          return logicalJson({ user: { id: "user-1" } });
        }
        if (request.target === "/protected/passkeys/step-up/start") {
          return logicalJson({
            challenge_id: "ch-14m-step-up",
            public_key_options: REQUEST_OPTIONS
          });
        }
        if (request.target === "/protected/passkeys/step-up/finish") {
          return logicalJson({
            step_up_token: grantToken,
            action: "register_passkey",
            passkey_id: PASSKEY.id,
            expires_in_seconds: 120
          });
        }
        if (request.target === "/protected/passkeys/register/start") {
          return logicalJson({ challenge_id: "ch-14m-reg", public_key_options: CREATION_OPTIONS });
        }
        if (request.target === "/protected/passkeys/register/finish") {
          return logicalJson({ passkey: PASSKEY, user_verified: true });
        }
        throw new Error(`unexpected target: ${request.target}`);
      });
      const establish = stubEstablish(transport);

      try {
        await fetchUser();
        const stepUpStart = await startPasskeyStepUp("register_passkey", "current-password");
        nowMs += 5 * MINUTE_MS;
        const grant = await finishPasskeyStepUp(stepUpStart.challenge_id, ASSERTION);
        nowMs += 2 * MINUTE_MS - 1_000;
        const regStart = await startPasskeyRegistration({
          step_up_token: grant.step_up_token,
          label: "Backup Key"
        });
        nowMs += 5 * MINUTE_MS;
        const enrolled = await finishPasskeyRegistration(regStart.challenge_id, ATTESTATION);

        expect(enrolled.passkey.id).toBe(PASSKEY.id);
        expect(establish).toHaveBeenCalledTimes(1);
        expect(transport.targets).toEqual([
          "/protected/user",
          "/protected/passkeys/step-up/start",
          "/protected/passkeys/step-up/finish",
          "/protected/passkeys/register/start",
          "/protected/passkeys/register/finish"
        ]);
      } finally {
        establish.mockRestore();
      }
    });

    test.each(STEP_UP_SPEND_CASES)(
      "$name rejects an expired grant locally with zero wire sends",
      async (entry) => {
        signIn("user-1");
        const grantToken = nextGrantToken("grant-expired");
        const transport = stubTransport(60 * MINUTE_MS, async (request) => {
          if (request.target === "/protected/passkeys/step-up/start") {
            return logicalJson({ challenge_id: "ch-expired", public_key_options: REQUEST_OPTIONS });
          }
          if (request.target === "/protected/passkeys/step-up/finish") {
            return logicalJson({
              step_up_token: grantToken,
              action: entry.action,
              passkey_id: PASSKEY.id,
              expires_in_seconds: 120
            });
          }
          throw new Error(`expired grant must not be sent: ${request.target}`);
        });
        const establish = stubEstablish(transport);

        try {
          const start = await startPasskeyStepUp(entry.action, "current-password");
          const grant = await finishPasskeyStepUp(start.challenge_id, ASSERTION);

          nowMs += 2 * MINUTE_MS;

          await expect(entry.spend(grant.step_up_token)).rejects.toBeInstanceOf(
            TransportV2PasskeyRestartRequired
          );
          expect(establish).toHaveBeenCalledTimes(1);
          expect(transport.targets.filter((target) => target === entry.target)).toHaveLength(0);
        } finally {
          establish.mockRestore();
        }
      }
    );
  });
});

describe("shared transport lifecycle guards", () => {
  function okLogical() {
    return {
      requestId: new Uint8Array(16),
      status: 200,
      headers: [{ name: "content-type", value: "application/json" }],
      body: new ReadableStream<Uint8Array>({
        start(controller) {
          controller.enqueue(new TextEncoder().encode(JSON.stringify({ ok: true })));
          controller.close();
        }
      })
    };
  }

  function trackedClient(
    sessionId: string,
    handler: (
      request: TransportV2Request,
      signal?: AbortSignal | null,
      beforeSend?: () => void
    ) => Promise<ReturnType<typeof okLogical>> = async () => okLogical()
  ) {
    const targets: string[] = [];
    const expiresAtMs = Date.now() + 60 * MINUTE_MS;
    let disposed = false;
    const client = {
      sessionId,
      expiresAtMs,
      isUsable(checkMs = Date.now()) {
        return !disposed && checkMs < expiresAtMs;
      },
      request(request: TransportV2Request, signal?: AbortSignal | null, beforeSend?: () => void) {
        signal?.throwIfAborted();
        beforeSend?.();
        targets.push(request.target);
        return handler(request, signal, beforeSend);
      },
      dispose() {
        disposed = true;
      }
    } as unknown as TransportV2Client;
    return {
      client,
      targets,
      isDisposed: () => disposed
    };
  }

  test("a delayed AbortSignal waiter from a retired establishment keeps the replacement client installed", async () => {
    const firstEstablish = deferred<TransportV2Client>();
    const client1 = trackedClient("client-1", (request) => {
      if (request.target === "/v1/driver") {
        // Reject synchronously so retirement and replacement with client2 run
        // before the AbortSignal waiter's extra microtask hop settles.
        throw new TransportV2UntrustedRecoveryHint("session_not_found");
      }
      return Promise.resolve(okLogical());
    });
    const client2 = trackedClient("client-2");
    const establish = mock(async () =>
      establish.mock.calls.length === 1 ? firstEstablish.promise : client2.client
    );
    const runtime = new TransportV2Runtime({
      establish,
      restore: () => {
        throw new Error("unexpected restore");
      }
    });

    const controller = new AbortController();
    const driver = runtime.request({
      apiUrl: API_URL,
      request: { method: "GET", target: "/v1/driver" }
    });
    // Passing an AbortSignal makes this waiter settle one microtask later
    // through waitForSharedEstablishment than the direct driver request.
    const waiter = runtime.request({
      apiUrl: API_URL,
      signal: controller.signal,
      request: { method: "GET", target: "/v1/waiter" }
    });

    firstEstablish.resolve(client1.client);

    const [driverResult, waiterResult] = await Promise.all([driver, waiter]);
    expect(driverResult.response.status).toBe(200);
    expect(waiterResult.response.status).toBe(200);

    const followUp = await runtime.request({
      apiUrl: API_URL,
      request: { method: "GET", target: "/v1/follow-up" }
    });
    expect(followUp.response.status).toBe(200);
    expect(establish).toHaveBeenCalledTimes(2);
    expect(client1.isDisposed()).toBe(true);
    expect(client1.targets).toEqual(["/v1/driver"]);
    expect(client2.isDisposed()).toBe(false);
    expect(client2.targets).toEqual(["/v1/driver", "/v1/waiter", "/v1/follow-up"]);
  });

  test("an AbortError on an unrelated request does not retire the shared client or active ceremony", async () => {
    const inFlight = deferred<void>();
    const client = trackedClient("client-live", async (request, signal) => {
      if (request.target === "/v1/cancellable") {
        return new Promise<ReturnType<typeof okLogical>>((_, reject) => {
          inFlight.resolve();
          signal?.addEventListener(
            "abort",
            () =>
              reject(signal.reason ?? new DOMException("The operation was aborted.", "AbortError")),
            { once: true }
          );
        });
      }
      return okLogical();
    });
    const establish = mock(async () => client.client);
    const runtime = new TransportV2Runtime({
      establish,
      restore: () => {
        throw new Error("unexpected restore");
      }
    });

    const started = await runtime.request({
      apiUrl: API_URL,
      request: { method: "POST", target: "/protected/passkeys/step-up/start" }
    });
    started.rememberPasskeyCeremony?.("step-up-ch-abort");

    const defaultAbort = new AbortController();
    const cancelledDefault = runtime.request({
      apiUrl: API_URL,
      signal: defaultAbort.signal,
      request: { method: "GET", target: "/v1/cancellable" }
    });
    await inFlight.promise;
    defaultAbort.abort();
    await expect(cancelledDefault).rejects.toMatchObject({ name: "AbortError" });

    const customAbort = new AbortController();
    customAbort.abort(new Error("caller cancelled"));
    await expect(
      runtime.request({
        apiUrl: API_URL,
        signal: customAbort.signal,
        request: { method: "GET", target: "/v1/other" }
      })
    ).rejects.toThrow("caller cancelled");

    expect(client.isDisposed()).toBe(false);
    expect(establish).toHaveBeenCalledTimes(1);

    const finished = await runtime.request({
      apiUrl: API_URL,
      passkeyChallengeId: "step-up-ch-abort",
      request: { method: "POST", target: "/protected/passkeys/step-up/finish" }
    });
    expect(finished.response.status).toBe(200);
    expect(establish).toHaveBeenCalledTimes(1);
    expect(client.targets).toEqual([
      "/protected/passkeys/step-up/start",
      "/v1/cancellable",
      "/protected/passkeys/step-up/finish"
    ]);
  });

  test("a TransportV2AuthorityChangedError does not retire the shared client or active ceremony", async () => {
    const client = trackedClient("client-live", async (request) => {
      if (request.target === "/v1/direct-authority-error") {
        throw new TransportV2AuthorityChangedError();
      }
      return okLogical();
    });
    const establish = mock(async () => client.client);
    const runtime = new TransportV2Runtime({
      establish,
      restore: () => {
        throw new Error("unexpected restore");
      }
    });

    const started = await runtime.request({
      apiUrl: API_URL,
      request: { method: "POST", target: "/protected/passkeys/step-up/start" }
    });
    started.rememberPasskeyCeremony?.("step-up-ch-auth");

    await expect(
      runtime.request({
        apiUrl: API_URL,
        request: { method: "GET", target: "/protected/user" },
        beforeSend: () => {
          throw new TransportV2AuthorityChangedError();
        }
      })
    ).rejects.toBeInstanceOf(TransportV2AuthorityChangedError);

    await expect(
      runtime.request({
        apiUrl: API_URL,
        request: { method: "GET", target: "/v1/direct-authority-error" }
      })
    ).rejects.toBeInstanceOf(TransportV2AuthorityChangedError);

    expect(client.isDisposed()).toBe(false);
    expect(establish).toHaveBeenCalledTimes(1);

    const finished = await runtime.request({
      apiUrl: API_URL,
      passkeyChallengeId: "step-up-ch-auth",
      request: { method: "POST", target: "/protected/passkeys/step-up/finish" }
    });
    expect(finished.response.status).toBe(200);
    expect(establish).toHaveBeenCalledTimes(1);
    expect(client.targets).toEqual([
      "/protected/passkeys/step-up/start",
      "/v1/direct-authority-error",
      "/protected/passkeys/step-up/finish"
    ]);
  });
});
