import { afterEach, beforeEach, describe, expect, mock, spyOn, test } from "bun:test";
import {
  fetchLogin,
  finishPasskeyLogin,
  finishPasskeyRegistration,
  getApiPcrConfig,
  getApiUrl,
  isPasskey2faRequiredError,
  loginV2,
  setApiUrl,
  startPasskeyRegistration
} from "../api";
import type { PcrConfig } from "../pcr";
import type { TransportV2Client } from "../transportV2/client";
import type { TransportV2Request } from "../transportV2/protocol";
import { installTransportV2Credentials, readTransportV2Credentials } from "../transportV2/auth";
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

function signIn(principalId: string): void {
  installTransportV2Credentials(
    API_URL,
    "user",
    userToken("access", principalId),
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
  let respond: () => Response;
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
      return { response: respond(), rememberOAuthContinuation() {} };
    });
    restoreRequest = () => request.mockRestore();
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

      expect(result).toEqual({
        status: "passkey_required",
        challenge_id: CHALLENGE_ID,
        public_key_options: REQUEST_OPTIONS
      });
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
    test("posts the assertion anonymously and installs the passkey session", async () => {
      signIn("user-0");
      const accessToken = userToken("access", "user-1");
      const refreshToken = userToken("refresh", "user-1");
      respond = () =>
        jsonResponse({
          id: "user-1",
          email: EMAIL,
          access_token: accessToken,
          refresh_token: refreshToken
        });

      await finishPasskeyLogin(CHALLENGE_ID, ASSERTION);

      expect(seen[0].request).toMatchObject({
        method: "POST",
        target: "/login/v2/passkey/finish"
      });
      expect(seen[0].request.credential).toBeUndefined();
      expect(seen[0].body).toEqual({ challenge_id: CHALLENGE_ID, credential: ASSERTION });
      expect(readTransportV2Credentials(API_URL, "user")).toMatchObject({
        principalId: "user-1",
        accessToken
      });
    });

    test("a lost transport session surfaces as a typed restart error", async () => {
      restoreRequest();
      const request = spyOn(transportV2Runtime, "request").mockImplementation(async () => {
        throw new TransportV2PasskeyRestartRequired("session_not_found");
      });
      restoreRequest = () => request.mockRestore();

      await expect(finishPasskeyLogin(CHALLENGE_ID, ASSERTION)).rejects.toBeInstanceOf(
        TransportV2PasskeyRestartRequired
      );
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
    respond: () => Promise<ReturnType<typeof okResponse>> = async () => okResponse()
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
        return respond();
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
    for (const target of ["/login/v2/passkey/finish", "/protected/passkeys/register/finish"]) {
      test(`${target} asks for a restart instead of re-handshaking`, async () => {
        const lost = fakeSession(60 * MINUTE_MS, async () => {
          throw new TransportV2UntrustedRecoveryHint("session_not_found");
        });
        const { runtime, establish } = runtimeWith(lost, fakeSession(60 * MINUTE_MS));

        await expect(send(runtime, target)).rejects.toBeInstanceOf(
          TransportV2PasskeyRestartRequired
        );
        expect(establish).toHaveBeenCalledTimes(1);
        expect(lost.targets).toEqual([target]);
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
});
