import { beforeEach, describe, expect, mock, test } from "bun:test";
import { deriveTransportV2SessionKeysForTesting } from "../../../test/transportV2TestKeys";
import { serializePcrConfig, type PcrConfig } from "../pcr";
import { encryptTransportV2ResponseForTesting } from "../transportV2/crypto";
import {
  TransportV2ProtocolError,
  concatBytes,
  encodeCanonicalBase64,
  uint32,
  utf8,
  type TransportV2Request
} from "../transportV2/protocol";
import {
  TransportV2Runtime,
  getTransportV2PublicAttestation,
  transportV2LogicalTarget,
  type TransportV2RuntimeDependencies
} from "../transportV2/runtime";
import { TransportV2Session, type SerializedTransportV2Session } from "../transportV2/session";
import { TransportV2Client, type TransportV2ClientOptions } from "../transportV2/client";

const API_URL = "https://api.example.test/service";
const ROUTING_KEY = encodeCanonicalBase64(new Uint8Array(32).fill(0x33));
const SESSION_LIFETIME_SECONDS = 60 * 60;
// The default policy exactly as SDKs before the static allowlist serialized
// it, and so as they stored it with OAuth continuations. It embeds the bundled
// production roots, so update those here when they change.
const DEFAULT_PCR0_PROD =
  "21d27bd19cdd02632485a6e8874753e42cf7f098f1335bb62a9c23e7f64da9100c02dba582da17ac68052fa6be16b7a9";
const DEFAULT_POLICY_FROM_EARLIER_SDKS =
  '{"version":"pcr0-environment-v1",' +
  '"environment":"production",' +
  '"verificationKey":"MHYwEAYHKoZIzj0CAQYFK4EEACIDYgAEHiUY9kFWK1GqBGzczohhwEwElXzgWLDZa9R6wBx3JOBocgSt9+UIzZlJbPDjYeGBfDUXh7Z62BG2vVsh2NgclLB5S7A2ucBBtb1wd8vSQHP8jpdPhZX1slauPgbnROIP",' +
  '"defaultPcr0Values":["21d27bd19cdd02632485a6e8874753e42cf7f098f1335bb62a9c23e7f64da9100c02dba582da17ac68052fa6be16b7a9","643b3c293a4eac11ec14ab405d2405e46cb714263a12da6c62f485a0fa395cb3c3d5ef07b18d39a1f9715f25e7943b66"],' +
  '"pcr0Values":[],' +
  '"remoteAttestation":true,' +
  '"remoteAttestationUrl":"https://raw.githubusercontent.com/MaplePrivacyLabs/Maple/master/services/opensecret/pcrProdHistory.json"}';

interface Deferred<T> {
  promise: Promise<T>;
  resolve(value: T): void;
}

function deferred<T>(): Deferred<T> {
  let resolve!: (value: T) => void;
  return {
    promise: new Promise<T>((fulfill) => {
      resolve = fulfill;
    }),
    resolve
  };
}

function logicalResponse(
  status = 200,
  chunks: readonly Uint8Array[] = [utf8("ok")],
  headers: { name: string; value: string }[] = []
) {
  return {
    requestId: new Uint8Array(16),
    status,
    headers,
    body: new ReadableStream<Uint8Array>({
      start(controller) {
        for (const chunk of chunks) controller.enqueue(new Uint8Array(chunk));
        controller.close();
      }
    })
  };
}

function serializedSession(sessionId: string): SerializedTransportV2Session {
  return {
    version: 3,
    session_id: sessionId,
    routing_key: ROUTING_KEY,
    request_key: "ERERERERERERERERERERERERERERERERERERERERERE=",
    response_key: "IiIiIiIiIiIiIiIiIiIiIiIiIiIiIiIiIiIiIiIiIiI=",
    expires_at_ms: Date.now() + 60_000
  };
}

function fakeClient(
  sessionId: string,
  request: (
    value: TransportV2Request
  ) => ReturnType<typeof logicalResponse> | Promise<ReturnType<typeof logicalResponse>> = () =>
    logicalResponse()
): TransportV2Client {
  let disposed = false;
  const expiresAtMs = Date.now() + 60_000;
  return {
    get sessionId() {
      if (disposed) throw new Error("disposed");
      return sessionId;
    },
    get expiresAtMs() {
      return expiresAtMs;
    },
    isUsable() {
      return !disposed;
    },
    serializeSession() {
      return { ...serializedSession(sessionId), expires_at_ms: expiresAtMs };
    },
    request(value: TransportV2Request, _signal?: AbortSignal | null, beforeSend?: () => void) {
      beforeSend?.();
      return request(value);
    },
    dispose() {
      disposed = true;
    }
  } as unknown as TransportV2Client;
}

function responseRecord(
  kind: "start" | "chunk" | "end",
  value?: { status: number; headers: { name: string; value: string }[] } | Uint8Array
): Uint8Array {
  if (kind === "start") {
    return concatBytes(new Uint8Array([1]), utf8(JSON.stringify(value)));
  }
  if (kind === "chunk") return concatBytes(new Uint8Array([2]), value as Uint8Array);
  return new Uint8Array([3]);
}

async function encryptedFrames(
  keys: Awaited<ReturnType<typeof deriveTransportV2SessionKeysForTesting>>,
  requestId: Uint8Array,
  records: readonly Uint8Array[]
): Promise<Uint8Array[]> {
  const frames: Uint8Array[] = [];
  for (let index = 0; index < records.length; index += 1) {
    const ciphertext = await encryptTransportV2ResponseForTesting(
      keys,
      requestId,
      BigInt(index),
      records[index]
    );
    frames.push(concatBytes(uint32(ciphertext.byteLength), ciphertext));
  }
  return frames;
}

beforeEach(() => {
  globalThis.sessionStorage.clear();
});

// Rewrites the one stored OAuth continuation's policy, as if an earlier SDK
// had saved it.
function replaceStoredContinuationPolicy(policy: string): void {
  const key = globalThis.sessionStorage.key(0);
  expect(key).not.toBeNull();
  const continuation = JSON.parse(globalThis.sessionStorage.getItem(key!)!) as {
    pcr_policy: string;
  };
  continuation.pcr_policy = policy;
  globalThis.sessionStorage.setItem(key!, JSON.stringify(continuation));
}

describe("Transport V2 runtime", () => {
  test("keeps the logical path and query inside the exact attested API base", () => {
    expect(
      transportV2LogicalTarget(
        API_URL,
        "https://api.example.test/service/v1/items?tag=a%2Fb&tag=two"
      )
    ).toBe("/v1/items?tag=a%2Fb&tag=two");
    expect(transportV2LogicalTarget(`${API_URL}/`, "v1/items?q=hello+world")).toBe(
      "/v1/items?q=hello+world"
    );

    for (const requestUrl of [
      "https://other.example.test/service/v1/items",
      "https://api.example.test/service-other/v1/items",
      "https://api.example.test/v1/items",
      "https://api.example.test/service/v1/items#fragment",
      "https://user@api.example.test/service/v1/items"
    ]) {
      expect(() => transportV2LogicalTarget(API_URL, requestUrl)).toThrow(TransportV2ProtocolError);
    }
  });

  test("coalesces establishment for each canonical API and PCR policy", async () => {
    const pending = deferred<TransportV2Client>();
    const establish = mock(async () => pending.promise);
    const runtime = new TransportV2Runtime({
      establish,
      restore: () => {
        throw new Error("unexpected restore");
      }
    });
    const firstPolicy: PcrConfig = {
      remoteAttestation: false,
      pcr0Values: ["bbbb", "aaaa"]
    };
    const equivalentPolicy: PcrConfig = {
      pcr0Values: ["aaaa", "bbbb", "aaaa"],
      remoteAttestation: false
    };

    const first = runtime.request({
      apiUrl: `${API_URL}/`,
      pcrConfig: firstPolicy,
      request: { method: "GET", target: "/v1/one" }
    });
    const second = runtime.request({
      apiUrl: API_URL,
      pcrConfig: equivalentPolicy,
      request: { method: "GET", target: "/v1/two" }
    });
    expect(establish).toHaveBeenCalledTimes(1);
    pending.resolve(fakeClient("11111111111111111111111111111111"));
    await Promise.all([first, second]);
    expect(establish).toHaveBeenCalledTimes(1);

    await runtime.request({
      apiUrl: API_URL,
      pcrConfig: { environment: "development", remoteAttestation: false },
      request: { method: "GET", target: "/v1/three" }
    });
    expect(establish).toHaveBeenCalledTimes(2);
  });

  test("never shares a session between an official policy and a static allowlist", async () => {
    let sequence = 0;
    const establish = mock(async () => {
      sequence += 1;
      const sessionId = sequence.toString(16).padStart(32, "0");
      return fakeClient(sessionId);
    });
    const runtime = new TransportV2Runtime({
      establish,
      restore: () => {
        throw new Error("unexpected restore");
      }
    });
    // The static allowlist holds a hash the official policy also trusts.
    const official: PcrConfig = { environment: "production", remoteAttestation: false };
    const allowlist: PcrConfig = { staticAllowlist: [DEFAULT_PCR0_PROD] };

    const officialSession = await runtime.sessionInfo(API_URL, official);
    const staticSession = await runtime.sessionInfo(API_URL, allowlist);

    expect(staticSession.sessionId).not.toBe(officialSession.sessionId);
    expect(establish).toHaveBeenCalledTimes(2);
  });

  test("never shares a session between two different static allowlists", async () => {
    let sequence = 0;
    const establish = mock(async () => {
      sequence += 1;
      const sessionId = sequence.toString(16).padStart(32, "0");
      return fakeClient(sessionId);
    });
    const runtime = new TransportV2Runtime({
      establish,
      restore: () => {
        throw new Error("unexpected restore");
      }
    });
    const first: PcrConfig = { staticAllowlist: ["11".repeat(48)] };
    const second: PcrConfig = { staticAllowlist: ["22".repeat(48)] };
    const equivalentFirst: PcrConfig = {
      staticAllowlist: ["11".repeat(48), "11".repeat(48)],
      remoteAttestation: false
    };

    const firstSession = await runtime.sessionInfo(API_URL, first);
    const equivalentSession = await runtime.sessionInfo(API_URL, equivalentFirst);
    const secondSession = await runtime.sessionInfo(API_URL, second);

    expect(equivalentSession.sessionId).toBe(firstSession.sessionId);
    expect(secondSession.sessionId).not.toBe(firstSession.sessionId);
    expect(establish).toHaveBeenCalledTimes(2);
  });

  test("establishes the session with the caller's static allowlist", async () => {
    const establish = mock(async (_options: TransportV2ClientOptions) =>
      fakeClient("11111111111111111111111111111111")
    );
    const runtime = new TransportV2Runtime({
      establish,
      restore: () => {
        throw new Error("unexpected restore");
      }
    });
    const allowlist: PcrConfig = { staticAllowlist: ["11".repeat(48)] };

    await runtime.sessionInfo(API_URL, allowlist);

    const established = establish.mock.calls[0][0];
    expect(established.pcrConfig?.staticAllowlist).toEqual(["11".repeat(48)]);
  });

  test("snapshots a static allowlist before the handshake starts", async () => {
    const pending = deferred<TransportV2Client>();
    const establish = mock(async () => pending.promise);
    const runtime = new TransportV2Runtime({
      establish,
      restore: () => {
        throw new Error("unexpected restore");
      }
    });
    const allowlist = ["11".repeat(48), "22".repeat(48)];
    const request = runtime.request({
      apiUrl: API_URL,
      pcrConfig: { staticAllowlist: allowlist },
      request: { method: "GET", target: "/v1/one" }
    });
    allowlist.push("33".repeat(48));
    allowlist[0] = "44".repeat(48);
    pending.resolve(fakeClient("11111111111111111111111111111111"));
    await request;

    const established = establish.mock.calls[0][0];
    expect(established.pcrConfig?.staticAllowlist).toEqual(["11".repeat(48), "22".repeat(48)]);
  });

  test("lets an aborted caller detach without cancelling the shared establishment", async () => {
    const pending = deferred<TransportV2Client>();
    const establish = mock(async () => pending.promise);
    const runtime = new TransportV2Runtime({
      establish,
      restore: () => {
        throw new Error("unexpected restore");
      }
    });
    const controller = new AbortController();
    const first = runtime.request({
      apiUrl: API_URL,
      signal: controller.signal,
      request: { method: "GET", target: "/v1/first" }
    });
    const second = runtime.request({
      apiUrl: API_URL,
      request: { method: "GET", target: "/v1/second" }
    });
    expect(establish).toHaveBeenCalledTimes(1);

    controller.abort(new Error("caller cancelled"));
    await expect(first).rejects.toThrow("caller cancelled");
    pending.resolve(fakeClient("11111111111111111111111111111111"));
    await expect(second).resolves.toBeDefined();
    expect(establish).toHaveBeenCalledTimes(1);
  });

  test("force-refresh retirement replaces only the selected attested scope", async () => {
    const disposed: string[] = [];
    let sequence = 0;
    const establish = mock(async () => {
      sequence += 1;
      const sessionId = sequence.toString(16).padStart(32, "0");
      const client = fakeClient(sessionId);
      const dispose = client.dispose.bind(client);
      client.dispose = () => {
        disposed.push(sessionId);
        dispose();
      };
      return client;
    });
    const runtime = new TransportV2Runtime({
      establish,
      restore: () => {
        throw new Error("unexpected restore");
      }
    });
    const policy: PcrConfig = { environment: "development", remoteAttestation: false };

    const initial = await runtime.sessionInfo(API_URL, policy);
    const reused = await runtime.sessionInfo(API_URL, policy);
    expect(reused.sessionId).toBe(initial.sessionId);
    expect(establish).toHaveBeenCalledTimes(1);

    runtime.clearScope(API_URL, policy);
    const refreshed = await runtime.sessionInfo(API_URL, policy);
    expect(refreshed.sessionId).not.toBe(initial.sessionId);
    expect(establish).toHaveBeenCalledTimes(2);
    expect(disposed).toEqual([initial.sessionId]);
  });

  test("force refresh cannot reuse or publish an in-progress establishment", async () => {
    const firstPending = deferred<TransportV2Client>();
    const secondPending = deferred<TransportV2Client>();
    const disposed: string[] = [];
    const firstClient = fakeClient("11111111111111111111111111111111");
    const firstDispose = firstClient.dispose.bind(firstClient);
    firstClient.dispose = () => {
      disposed.push("first");
      firstDispose();
    };
    const secondClient = fakeClient("22222222222222222222222222222222");
    const establish = mock(async () =>
      establish.mock.calls.length === 1 ? firstPending.promise : secondPending.promise
    );
    const runtime = new TransportV2Runtime({
      establish,
      restore: () => {
        throw new Error("unexpected restore");
      }
    });
    const policy: PcrConfig = { environment: "development", remoteAttestation: false };

    const startedBeforeRefresh = runtime.sessionInfo(API_URL, policy);
    expect(establish).toHaveBeenCalledTimes(1);
    runtime.clearScope(API_URL, policy);
    const forced = runtime.sessionInfo(API_URL, policy);
    expect(establish).toHaveBeenCalledTimes(2);

    firstPending.resolve(firstClient);
    secondPending.resolve(secondClient);
    await expect(startedBeforeRefresh).resolves.toMatchObject({
      sessionId: secondClient.sessionId
    });
    await expect(forced).resolves.toMatchObject({ sessionId: secondClient.sessionId });
    expect(disposed).toEqual(["first"]);
    expect(establish).toHaveBeenCalledTimes(2);
  });

  test("preserves the public attestation shape and explicit force-refresh scope", async () => {
    const clearScope = mock(() => {});
    const sessionInfo = mock(async () => ({
      protocolVersion: 2 as const,
      sessionId: "11111111111111111111111111111111",
      expiresAtUnixSeconds: 4_000_000_000
    }));
    const explicitPolicy: PcrConfig = {
      environment: "development",
      remoteAttestation: false,
      pcr0DevValues: ["11".repeat(48)]
    };

    const result = await getTransportV2PublicAttestation(
      { clearScope, sessionInfo },
      API_URL,
      { environment: "production" },
      true,
      "https://override.example.test/api/",
      explicitPolicy
    );
    explicitPolicy.environment = "production";
    explicitPolicy.pcr0DevValues![0] = "22".repeat(48);

    expect(result).toEqual({
      sessionKey: null,
      sessionId: "11111111111111111111111111111111"
    });
    expect(clearScope).toHaveBeenCalledTimes(1);
    expect(sessionInfo).toHaveBeenCalledTimes(1);
    expect(clearScope.mock.calls[0]).toEqual(sessionInfo.mock.calls[0]);
    expect(clearScope.mock.calls[0][0]).toBe("https://override.example.test/api/");
    expect(clearScope.mock.calls[0][1]).toMatchObject({
      environment: "development",
      remoteAttestation: false,
      pcr0DevValues: ["11".repeat(48)]
    });
  });

  test("never resends an ambiguous connection failure and replaces its session only later", async () => {
    let applicationSends = 0;
    let firstDisposed = false;
    const first = fakeClient("11111111111111111111111111111111", async () => {
      applicationSends += 1;
      throw new Error("connection ended after send");
    });
    const originalDispose = first.dispose.bind(first);
    first.dispose = () => {
      firstDisposed = true;
      originalDispose();
    };
    const second = fakeClient("22222222222222222222222222222222", () => {
      applicationSends += 1;
      return logicalResponse();
    });
    const establish = mock(async () => (establish.mock.calls.length === 1 ? first : second));
    const runtime = new TransportV2Runtime({
      establish,
      restore: () => {
        throw new Error("unexpected restore");
      }
    });

    await expect(
      runtime.request({
        apiUrl: API_URL,
        request: { method: "POST", target: "/v1/mutation", body: utf8("once") }
      })
    ).rejects.toThrow("connection ended after send");
    expect(applicationSends).toBe(1);
    expect(establish).toHaveBeenCalledTimes(1);
    expect(firstDisposed).toBe(true);

    const later = await runtime.request({
      apiUrl: API_URL,
      request: { method: "GET", target: "/v1/later" }
    });
    expect(await later.response.text()).toBe("ok");
    expect(applicationSends).toBe(2);
    expect(establish).toHaveBeenCalledTimes(2);
  });

  test("forwards the final pre-send authority fence before dispatch", async () => {
    const dispatch = mock(async () => logicalResponse());
    const runtime = new TransportV2Runtime({
      establish: async () => fakeClient("11111111111111111111111111111111", dispatch),
      restore: () => {
        throw new Error("unexpected restore");
      }
    });

    await expect(
      runtime.request({
        apiUrl: API_URL,
        request: { method: "GET", target: "/protected/user" },
        beforeSend: () => {
          throw new Error("authority changed");
        }
      })
    ).rejects.toThrow("authority changed");
    expect(dispatch).toHaveBeenCalledTimes(0);
  });

  test("reconstructs authenticated incremental Start/Chunk/End bodies and bodyless 204s", async () => {
    const keys = await deriveTransportV2SessionKeysForTesting(new Uint8Array(32).fill(0x44), {
      challenge: new Uint8Array(32).fill(0x11),
      clientPublicKey: new Uint8Array(32).fill(0x22),
      serverPublicKey: new Uint8Array(32).fill(0x33)
    });
    const stored = new TransportV2Session(keys, ROUTING_KEY, SESSION_LIFETIME_SECONDS).serialize();
    const releaseBody = deferred<void>();
    let call = 0;
    const fetchMock = mock(async (_input: string | URL | Request, init?: RequestInit) => {
      call += 1;
      const outer = new Uint8Array(init?.body as Uint8Array);
      const requestId = outer.slice(0, 16);
      const records =
        call === 1
          ? [
              responseRecord("start", {
                status: 200,
                headers: [{ name: "content-type", value: "text/event-stream" }]
              }),
              responseRecord("chunk", utf8("hello ")),
              responseRecord("chunk", utf8("world")),
              responseRecord("end")
            ]
          : [responseRecord("start", { status: 204, headers: [] }), responseRecord("end")];
      const frames = await encryptedFrames(keys, requestId, records);
      let index = 0;
      return new Response(
        new ReadableStream<Uint8Array>({
          async pull(controller) {
            if (index === 0) {
              controller.enqueue(frames[index++]);
              return;
            }
            if (call === 1) await releaseBody.promise;
            while (index < frames.length) controller.enqueue(frames[index++]);
            controller.close();
          }
        }),
        { status: 200, headers: { "content-type": "application/octet-stream" } }
      );
    });
    const runtime = new TransportV2Runtime({
      establish: async (options) =>
        TransportV2Client.restore(
          { apiUrl: options.apiUrl, fetch: fetchMock as typeof fetch },
          stored
        ),
      restore: (options, state) => TransportV2Client.restore(options, state)
    });

    const streamed = await runtime.request({
      apiUrl: API_URL,
      request: { method: "POST", target: "/v1/chat/completions" }
    });
    expect(streamed.response.status).toBe(200);
    expect(streamed.response.headers.get("content-type")).toBe("text/event-stream");
    const bodyPromise = streamed.response.text();
    let completed = false;
    void bodyPromise.then(() => {
      completed = true;
    });
    await Promise.resolve();
    expect(completed).toBe(false);
    releaseBody.resolve();
    expect(await bodyPromise).toBe("hello world");

    const empty = await runtime.request({
      apiUrl: API_URL,
      request: { method: "DELETE", target: "/v1/item" }
    });
    expect(empty.response.status).toBe(204);
    expect(empty.response.body).toBeNull();
  });

  test("reconstructs ordered duplicate logical headers with Fetch append semantics", async () => {
    const runtime = new TransportV2Runtime({
      establish: async () =>
        fakeClient("11111111111111111111111111111111", () =>
          logicalResponse(
            200,
            [utf8("ok")],
            [
              { name: "x-repeated", value: "first" },
              { name: "x-repeated", value: "second" }
            ]
          )
        ),
      restore: () => {
        throw new Error("unexpected restore");
      }
    });

    const exchange = await runtime.request({
      apiUrl: API_URL,
      request: { method: "GET", target: "/v1/models" }
    });
    expect(exchange.response.headers.get("x-repeated")).toBe("first, second");
  });

  test("restores an exact OAuth continuation once and rejects mismatches", async () => {
    const initial = fakeClient("11111111111111111111111111111111");
    const restored = fakeClient("11111111111111111111111111111111");
    const restore = mock(() => restored);
    const runtime = new TransportV2Runtime({ establish: async () => initial, restore });

    const begin = await runtime.request({
      apiUrl: API_URL,
      pcrConfig: { remoteAttestation: false },
      request: { method: "POST", target: "/v1/oauth/github" }
    });
    begin.rememberOAuthContinuation("github", "state-one");
    await runtime.request({
      apiUrl: API_URL,
      pcrConfig: { remoteAttestation: false },
      oauthCallback: { provider: "github", state: "state-one" },
      request: { method: "POST", target: "/v1/oauth/github/callback" }
    });
    expect(restore).toHaveBeenCalledTimes(1);
    expect(restore.mock.calls[0][1]).toEqual(initial.serializeSession());
    await expect(
      runtime.request({
        apiUrl: API_URL,
        pcrConfig: { remoteAttestation: false },
        oauthCallback: { provider: "github", state: "state-one" },
        request: { method: "POST", target: "/v1/oauth/github/callback" }
      })
    ).rejects.toThrow(/continuation is missing/i);

    begin.rememberOAuthContinuation("github", "state-two");
    await expect(
      runtime.request({
        apiUrl: API_URL,
        pcrConfig: { remoteAttestation: false },
        oauthCallback: { provider: "github", state: "wrong-state" },
        request: { method: "POST", target: "/v1/oauth/github/callback" }
      })
    ).rejects.toThrow(/does not match/i);

    begin.rememberOAuthContinuation("github", "state-three");
    await expect(
      runtime.request({
        apiUrl: API_URL,
        pcrConfig: { environment: "development", remoteAttestation: false },
        oauthCallback: { provider: "github", state: "state-three" },
        request: { method: "POST", target: "/v1/oauth/github/callback" }
      })
    ).rejects.toThrow(/does not match/i);

    begin.rememberOAuthContinuation("github", "state-four");
    await expect(
      runtime.request({
        apiUrl: API_URL,
        pcrConfig: { remoteAttestation: false },
        oauthCallback: { provider: "google", state: "state-four" },
        request: { method: "POST", target: "/v1/oauth/google/callback" }
      })
    ).rejects.toThrow(/continuation is missing/i);
  });

  test("serializes the default policy exactly as earlier SDKs did", () => {
    expect(serializePcrConfig()).toBe(DEFAULT_POLICY_FROM_EARLIER_SDKS);
  });

  test("restores an OAuth continuation an earlier SDK saved for the default policy", async () => {
    const initial = fakeClient("11111111111111111111111111111111");
    const restored = fakeClient("11111111111111111111111111111111");
    const restore = mock(() => restored);
    const runtime = new TransportV2Runtime({ establish: async () => initial, restore });
    const begin = await runtime.request({
      apiUrl: API_URL,
      request: { method: "POST", target: "/v1/oauth/github" }
    });
    begin.rememberOAuthContinuation("github", "state-one");
    replaceStoredContinuationPolicy(DEFAULT_POLICY_FROM_EARLIER_SDKS);

    await runtime.request({
      apiUrl: API_URL,
      oauthCallback: { provider: "github", state: "state-one" },
      request: { method: "POST", target: "/v1/oauth/github/callback" }
    });

    expect(restore).toHaveBeenCalledTimes(1);
  });

  test("an earlier SDK's default-policy continuation does not restore under a static allowlist", async () => {
    const initial = fakeClient("11111111111111111111111111111111");
    const restore = mock(() => initial);
    const runtime = new TransportV2Runtime({ establish: async () => initial, restore });
    const begin = await runtime.request({
      apiUrl: API_URL,
      request: { method: "POST", target: "/v1/oauth/github" }
    });
    begin.rememberOAuthContinuation("github", "state-one");
    replaceStoredContinuationPolicy(DEFAULT_POLICY_FROM_EARLIER_SDKS);

    const callback = runtime.request({
      apiUrl: API_URL,
      pcrConfig: { staticAllowlist: [DEFAULT_PCR0_PROD] },
      oauthCallback: { provider: "github", state: "state-one" },
      request: { method: "POST", target: "/v1/oauth/github/callback" }
    });

    await expect(callback).rejects.toThrow(/does not match/i);
    expect(restore).not.toHaveBeenCalled();
  });

  test("a static-allowlist continuation does not restore under the official policy", async () => {
    const initial = fakeClient("11111111111111111111111111111111");
    const restore = mock(() => initial);
    const runtime = new TransportV2Runtime({ establish: async () => initial, restore });
    const begin = await runtime.request({
      apiUrl: API_URL,
      pcrConfig: { staticAllowlist: [DEFAULT_PCR0_PROD] },
      request: { method: "POST", target: "/v1/oauth/github" }
    });
    begin.rememberOAuthContinuation("github", "state-one");

    const callback = runtime.request({
      apiUrl: API_URL,
      oauthCallback: { provider: "github", state: "state-one" },
      request: { method: "POST", target: "/v1/oauth/github/callback" }
    });

    await expect(callback).rejects.toThrow(/does not match/i);
    expect(restore).not.toHaveBeenCalled();
  });

  test("rejects an OAuth continuation saved before release verification could be required", async () => {
    const restore = mock(() => fakeClient("11111111111111111111111111111111"));
    const runtime = new TransportV2Runtime({
      establish: async () => fakeClient("11111111111111111111111111111111"),
      restore
    });
    const begin = await runtime.request({
      apiUrl: API_URL,
      request: { method: "POST", target: "/v1/oauth/github" }
    });
    begin.rememberOAuthContinuation("github", "state-one");
    const key = globalThis.sessionStorage.key(0)!;
    const continuation = JSON.parse(globalThis.sessionStorage.getItem(key)!);
    continuation.version = 2;
    continuation.session.version = 2;
    globalThis.sessionStorage.setItem(key, JSON.stringify(continuation));

    await expect(
      runtime.request({
        apiUrl: API_URL,
        oauthCallback: { provider: "github", state: "state-one" },
        request: { method: "POST", target: "/v1/oauth/github/callback" }
      })
    ).rejects.toThrow(/continuation is invalid/i);
    expect(restore).not.toHaveBeenCalled();
  });

  test("a report-only OAuth continuation does not restore under an enforcing policy", async () => {
    const restore = mock(() => fakeClient("11111111111111111111111111111111"));
    const runtime = new TransportV2Runtime({
      establish: async () => fakeClient("11111111111111111111111111111111"),
      restore
    });
    const begin = await runtime.request({
      apiUrl: API_URL,
      pcrConfig: { requireReleaseVerification: false },
      request: { method: "POST", target: "/v1/oauth/github" }
    });
    begin.rememberOAuthContinuation("github", "state-one");

    await expect(
      runtime.request({
        apiUrl: API_URL,
        pcrConfig: { requireReleaseVerification: true },
        oauthCallback: { provider: "github", state: "state-one" },
        request: { method: "POST", target: "/v1/oauth/github/callback" }
      })
    ).rejects.toThrow(/does not match/i);
    expect(restore).not.toHaveBeenCalled();
  });

  test("rejects OAuth continuations with a missing or malformed routing key", async () => {
    const initial = fakeClient("11111111111111111111111111111111");
    const restore = mock((options, state) => TransportV2Client.restore(options, state));
    const runtime = new TransportV2Runtime({ establish: async () => initial, restore });
    const begin = await runtime.request({
      apiUrl: API_URL,
      request: { method: "POST", target: "/v1/oauth/github" }
    });

    const tamperStoredRoutingKey = (state: string, replacement?: string) => {
      begin.rememberOAuthContinuation("github", state);
      expect(globalThis.sessionStorage.length).toBe(1);
      const key = globalThis.sessionStorage.key(0);
      expect(key).not.toBeNull();
      const continuation = JSON.parse(globalThis.sessionStorage.getItem(key!)!) as {
        session: Record<string, unknown>;
      };
      if (replacement === undefined) {
        delete continuation.session.routing_key;
      } else {
        continuation.session.routing_key = replacement;
      }
      globalThis.sessionStorage.setItem(key!, JSON.stringify(continuation));
    };

    tamperStoredRoutingKey("missing-routing-key");
    await expect(
      runtime.request({
        apiUrl: API_URL,
        oauthCallback: { provider: "github", state: "missing-routing-key" },
        request: { method: "POST", target: "/v1/oauth/github/callback" }
      })
    ).rejects.toThrow(/continuation is invalid/i);
    expect(restore).toHaveBeenCalledTimes(0);

    tamperStoredRoutingKey("malformed-routing-key", "not-base64");
    await expect(
      runtime.request({
        apiUrl: API_URL,
        oauthCallback: { provider: "github", state: "malformed-routing-key" },
        request: { method: "POST", target: "/v1/oauth/github/callback" }
      })
    ).rejects.toThrow(/canonical base64/i);
    expect(restore).toHaveBeenCalledTimes(1);
  });
});
