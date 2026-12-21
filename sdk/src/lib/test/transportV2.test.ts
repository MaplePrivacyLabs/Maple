import { describe, expect, mock, test } from "bun:test";
import { x25519 } from "@noble/curves/ed25519.js";
import { bytesToHex, hexToBytes } from "./utils";
import { mockV3Session } from "../../../test/fixtures/mockV3Session";
import { deriveTransportV2SessionKeysForTesting } from "../../../test/transportV2TestKeys";
import { isLocalDevelopmentApiUrl, type AttestationDocument } from "../attestation";
import { x25519MlKem768 } from "../transportV2/keyExchange";
import { snapshotPcrConfig, type PcrConfig } from "../pcr";
import type { ReleaseEvidenceResult } from "../releaseEvidence/types";
import {
  TransportV2Client,
  authenticateTransportV3AttestationDocumentWithDependencies,
  type TransportV3AttestationVerificationDependencies,
  type TransportV2ClientDependencies
} from "../transportV2/client";
import {
  encryptTransportV2Request,
  encryptTransportV2ResponseForTesting,
  type TransportV2SessionKeys
} from "../transportV2/crypto";
import {
  TransportV2ProtocolError,
  concatBytes,
  decodeResponseRecord,
  decodeUtf8,
  parseV3SessionResponse,
  encodeCanonicalBase64,
  encodeRequestEnvelope,
  uint32,
  utf8
} from "../transportV2/protocol";
import { TransportV2Session, type SerializedTransportV2Session } from "../transportV2/session";
import { withClientAppHeader } from "../clientApp";

const vectorTranscript = {
  challenge: new Uint8Array(32).fill(0x11),
  clientPublicKey: new Uint8Array(32).fill(0x22),
  serverPublicKey: new Uint8Array(32).fill(0x33)
};
const SESSION_LIFETIME_SECONDS = 60 * 60;
const ROUTING_KEY = encodeCanonicalBase64(vectorTranscript.challenge);

function hex(bytes: Uint8Array): string {
  return Array.from(bytes, (byte) => byte.toString(16).padStart(2, "0")).join("");
}

async function vectorKeys(): Promise<TransportV2SessionKeys> {
  return deriveTransportV2SessionKeysForTesting(new Uint8Array(32).fill(0x44), vectorTranscript);
}

function responsePlaintext(
  kind: "start" | "chunk" | "end" | "error",
  value?: Uint8Array | string
): Uint8Array {
  if (kind === "start") {
    return concatBytes(
      new Uint8Array([1]),
      utf8(
        JSON.stringify({
          status: 200,
          headers: [{ name: "content-type", value: "text/event-stream" }]
        })
      )
    );
  }
  if (kind === "chunk") {
    return concatBytes(new Uint8Array([2]), value as Uint8Array);
  }
  if (kind === "end") return new Uint8Array([3]);
  return concatBytes(new Uint8Array([4]), utf8(JSON.stringify({ code: value as string })));
}

async function framedResponse(
  keys: TransportV2SessionKeys,
  requestId: Uint8Array,
  records: Uint8Array[],
  splitEvery = Number.MAX_SAFE_INTEGER
): Promise<Response> {
  const frames: Uint8Array[] = [];
  for (let index = 0; index < records.length; index += 1) {
    const ciphertext = await encryptTransportV2ResponseForTesting(
      keys,
      requestId,
      BigInt(index),
      records[index]
    );
    frames.push(uint32(ciphertext.byteLength), ciphertext);
  }
  const wire = concatBytes(...frames);
  const stream = new ReadableStream<Uint8Array>({
    start(controller) {
      for (let offset = 0; offset < wire.byteLength; offset += splitEvery) {
        controller.enqueue(wire.slice(offset, Math.min(offset + splitEvery, wire.byteLength)));
      }
      controller.close();
    }
  });
  return new Response(stream, {
    status: 200,
    headers: { "content-type": "application/octet-stream" }
  });
}

async function consume(body: ReadableStream<Uint8Array>): Promise<string> {
  return new Response(body).text();
}

function deferred<T>() {
  let resolve!: (value: T) => void;
  return {
    promise: new Promise<T>((fulfill) => {
      resolve = fulfill;
    }),
    resolve
  };
}

const API_URL = "https://enclave.example.test";
const PCR_TRUST = { hash: "41".repeat(48), validation: { isMatch: true, text: "test trust root" } };

// A settled release verification the mocked observer can return. A pass
// opens a fallback session without the legacy PCR0 gate; a fail sends the
// session through that gate, which the fixture mocks as accepting.
const RELEASE_PASS: ReleaseEvidenceResult = {
  outcome: "pass",
  environment: "production",
  pcr0: PCR_TRUST.hash,
  source: "embedded",
  identity: {
    environment: "production",
    pcr0: PCR_TRUST.hash,
    repository: "example/project",
    commit: "0".repeat(40),
    buildRunId: "1",
    buildRunAttempt: 1,
    logIndex: "0"
  }
};
const RELEASE_FAIL: ReleaseEvidenceResult = {
  outcome: "fail",
  environment: "production",
  pcr0: "42".repeat(48),
  category: "bundle-not-found",
  source: "fetched"
};

function sessionFixture(
  options: Parameters<typeof mockV3Session>[1] = {},
  changeReply?: (reply: Awaited<ReturnType<typeof mockV3Session>>) => void
) {
  let document: AttestationDocument;
  const challenge = new Uint8Array(32).fill(0x81);
  const authenticatedNonces: Uint8Array[] = [];
  const exchange = x25519MlKem768.clientStart();
  const observe = mock(async () => RELEASE_PASS);
  const attestation = {
    isLocalDevelopmentApiUrl,
    parseLocalDocument: mock(async () => document),
    authenticateDocument: mock(async (_encoded: string, _root: Uint8Array, nonce: Uint8Array) => {
      authenticatedNonces.push(new Uint8Array(nonce));
      return document;
    }),
    requireTrustedPcr0: mock(
      async (_pcrs: AttestationDocument["pcrs"], _policy: PcrConfig) => PCR_TRUST
    ),
    observeReleaseEvidence: observe
  } satisfies TransportV3AttestationVerificationDependencies;
  const dependencies = {
    randomBytes: () => challenge,
    startKeyExchange: () => exchange,
    finishKeyExchange: mock(x25519MlKem768.clientFinish),
    authenticateDocument: (encoded: string, nonce: Uint8Array, url: string, policy: PcrConfig) =>
      authenticateTransportV3AttestationDocumentWithDependencies(
        encoded,
        nonce,
        url,
        policy,
        attestation
      )
  } satisfies TransportV2ClientDependencies;
  const fetchImpl = mock(async (_url: string | URL | Request, init?: RequestInit) => {
    const reply = await mockV3Session(init?.body as Uint8Array, options);
    changeReply?.(reply);
    document = reply.document;
    return Response.json(reply.response);
  });
  const establish = (apiUrl = API_URL, pcrConfig?: PcrConfig) =>
    TransportV2Client.establish(
      { apiUrl, pcrConfig, fetch: fetchImpl as typeof fetch },
      dependencies
    );
  return {
    establish,
    attestation,
    authenticatedNonces,
    dependencies,
    fetchImpl,
    exchange,
    challenge,
    observe
  };
}

describe("Transport V2 protocol engine", () => {
  test("matches the backend key and record vectors", async () => {
    const keys = await vectorKeys();
    expect(keys.sessionId).toBe("f7258fb103137c612baab47ced4a5a02");
    expect(hex(keys.requestKey)).toBe(
      "00f898a5f2dcd40a703f42221f2a2b842b7e97ed5a555caa362c4153a5e1c491"
    );
    expect(hex(keys.responseKey)).toBe(
      "e4fb003c5c829f5385531eebfdbd0ee3d8430a0bd71322e9f3e41ace915c3190"
    );

    const request = await encryptTransportV2Request(
      keys,
      new Uint8Array(16).fill(0x55),
      utf8("vector plaintext")
    );
    expect(hex(request)).toBe(
      "55555555555555555555555555555555671f5c411205cb00f769e6b2705052b795e91f44516fc6165e16a152e686b209"
    );
    const response = await encryptTransportV2ResponseForTesting(
      keys,
      new Uint8Array(16).fill(0x66),
      0n,
      utf8("vector response")
    );
    expect(hex(response)).toBe("25a2d5ed89864bd7b5e13c83eb49b1f314a70abf8bd7e871b706bb6768c9e1");
  });

  test("puts credential, cache root, target, headers, and raw body inside one record", async () => {
    const keys = await vectorKeys();
    const session = new TransportV2Session(keys, ROUTING_KEY, SESSION_LIFETIME_SECONDS);
    let next = 0;
    const random = {
      getRandomValues<T extends ArrayBufferView | null>(array: T): T {
        if (array instanceof Uint8Array) array.fill(++next);
        return array;
      }
    } as Crypto;

    const request = {
      credential: { kind: "bearer" as const, value: "header.payload.signature" },
      cacheNamespaceRoot: new Uint8Array(32).fill(0x77),
      method: "POST",
      target: "/v1/chat/completions?stream=true",
      headers: [
        { name: "content-type", value: "application/json" },
        { name: "x-example", value: "first" },
        { name: "x-example", value: "second" }
      ],
      body: new Uint8Array([0, 1, 2, 0xff])
    };
    const envelope = encodeRequestEnvelope(request);
    const metadataLength = new DataView(envelope.buffer).getUint32(0, false);
    const metadata = JSON.parse(
      new TextDecoder().decode(envelope.subarray(4, 4 + metadataLength))
    ) as Record<string, unknown>;
    expect(metadata).toMatchObject({
      version: 2,
      credential: request.credential,
      cache_namespace_root: encodeCanonicalBase64(request.cacheNamespaceRoot),
      method: request.method,
      target: request.target,
      headers: request.headers,
      body_present: true
    });
    expect(envelope.subarray(4 + metadataLength)).toEqual(request.body);

    const sealed = await session.sealRequest(request, random);

    expect(sealed.path).toBe("/v2/request");
    expect(Object.keys(sealed.init.headers as Record<string, string>).sort()).toEqual([
      "content-type",
      "x-opensecret-routing-key",
      "x-session-id"
    ]);
    expect((sealed.init.headers as Record<string, string>)["x-opensecret-routing-key"]).toBe(
      ROUTING_KEY
    );
    expect((sealed.init.headers as Record<string, string>).authorization).toBeUndefined();
    expect(sealed.init.credentials).toBe("omit");
    expect(sealed.init.redirect).toBe("error");
    expect((sealed.init.body as Uint8Array).subarray(0, 16)).toEqual(new Uint8Array(16).fill(1));

    expect(() =>
      encodeRequestEnvelope({
        method: "GET",
        target: "/v1/models",
        headers: [{ name: "x-opensecret-routing-key", value: ROUTING_KEY }]
      })
    ).toThrow(/logical header is invalid/i);
  });

  test("application reporting stays inside encrypted headers without extending V2 metadata", async () => {
    const session = new TransportV2Session(
      await vectorKeys(),
      ROUTING_KEY,
      SESSION_LIFETIME_SECONDS
    );
    const request = {
      method: "POST",
      target: "/v1/responses",
      headers: withClientAppHeader([{ name: "x-maple-client-app", value: "proxy" }], "chat"),
      body: utf8("{}")
    };
    const envelope = encodeRequestEnvelope(request);
    const metadataLength = new DataView(envelope.buffer).getUint32(0, false);
    const metadata = JSON.parse(new TextDecoder().decode(envelope.subarray(4, 4 + metadataLength)));
    expect(metadata.headers).toEqual([{ name: "x-maple-client-app", value: "chat" }]);
    expect(metadata).not.toHaveProperty("client_app");
    const sealed = await session.sealRequest(request);
    expect(new Headers(sealed.init.headers).has("x-maple-client-app")).toBe(false);
    expect(new TextDecoder().decode(sealed.init.body as Uint8Array)).not.toContain(
      "x-maple-client-app"
    );
  });

  test("strictly persists the public routing key with the attested session", async () => {
    const keys = await vectorKeys();
    const session = new TransportV2Session(keys, ROUTING_KEY, SESSION_LIFETIME_SECONDS);
    const serialized = session.serialize();
    expect(serialized.routing_key).toBe(ROUTING_KEY);

    const restored = TransportV2Session.restore(serialized);
    const sealed = await restored.sealRequest({ method: "GET", target: "/v1/models" });
    expect((sealed.init.headers as Record<string, string>)["x-opensecret-routing-key"]).toBe(
      ROUTING_KEY
    );

    const missingRoutingKey = { ...serialized } as Partial<SerializedTransportV2Session>;
    delete missingRoutingKey.routing_key;
    expect(() =>
      TransportV2Session.restore(missingRoutingKey as unknown as SerializedTransportV2Session)
    ).toThrow(/stored session is invalid/i);

    for (const routingKey of [
      "not-base64",
      ROUTING_KEY.replace(/=$/u, ""),
      encodeCanonicalBase64(new Uint8Array(31).fill(0x11))
    ]) {
      expect(() => TransportV2Session.restore({ ...serialized, routing_key: routingKey })).toThrow(
        /canonical base64/i
      );
    }

    restored.dispose();
    session.dispose();
  });

  test("rejects a session stored before release verification could be required", async () => {
    const session = new TransportV2Session(
      await vectorKeys(),
      ROUTING_KEY,
      SESSION_LIFETIME_SECONDS
    );
    const stored = { ...session.serialize(), version: 2 };

    expect(stored.version).toBe(2);
    expect(() =>
      TransportV2Session.restore(stored as unknown as SerializedTransportV2Session)
    ).toThrow(/stored session is invalid/i);
    session.dispose();
  });

  test("preserves ordered duplicate logical response headers", () => {
    const record = decodeResponseRecord(
      concatBytes(
        new Uint8Array([1]),
        utf8(
          JSON.stringify({
            status: 200,
            headers: [
              { name: "x-example", value: "first" },
              { name: "x-example", value: "second" }
            ]
          })
        )
      )
    );

    expect(record).toEqual({
      kind: "start",
      status: 200,
      headers: [
        { name: "x-example", value: "first" },
        { name: "x-example", value: "second" }
      ]
    });
  });

  test("streams ordered chunks and requires one authenticated terminal record", async () => {
    const keys = await vectorKeys();
    const session = new TransportV2Session(keys, ROUTING_KEY, SESSION_LIFETIME_SECONDS);
    const requestId = new Uint8Array(16).fill(0x71);
    const response = await framedResponse(
      keys,
      requestId,
      [
        responsePlaintext("start"),
        responsePlaintext("chunk", utf8("hello ")),
        responsePlaintext("chunk", utf8("world")),
        responsePlaintext("end")
      ],
      3
    );
    const logical = await session.openResponse(response, requestId);
    expect(logical.status).toBe(200);
    expect(logical.headers).toEqual([{ name: "content-type", value: "text/event-stream" }]);
    // The admitted stream owns its derived response opener. Retiring the
    // session must not corrupt an in-flight response.
    session.dispose();
    expect(await consume(logical.body)).toBe("hello world");
  });

  test("rejects EOF, post-terminal frames, response transplants, and sequence reordering", async () => {
    const keys = await vectorKeys();
    const session = new TransportV2Session(keys, ROUTING_KEY, SESSION_LIFETIME_SECONDS);
    const requestId = new Uint8Array(16).fill(0x72);

    const truncated = await session.openResponse(
      await framedResponse(keys, requestId, [
        responsePlaintext("start"),
        responsePlaintext("chunk", utf8("partial"))
      ]),
      requestId
    );
    await expect(consume(truncated.body)).rejects.toThrow(/terminal/i);

    const extra = await session.openResponse(
      await framedResponse(keys, requestId, [
        responsePlaintext("start"),
        responsePlaintext("end"),
        responsePlaintext("chunk", utf8("late"))
      ]),
      requestId
    );
    await expect(consume(extra.body)).rejects.toThrow(/continued after/i);

    await expect(
      session.openResponse(
        await framedResponse(keys, requestId, [
          responsePlaintext("start"),
          responsePlaintext("end")
        ]),
        new Uint8Array(16).fill(0x73)
      )
    ).rejects.toThrow(/authentication/i);

    const otherSessionId = new Uint8Array(keys.sessionIdBytes);
    otherSessionId[0] ^= 0xff;
    const otherSessionKeys: TransportV2SessionKeys = {
      ...keys,
      sessionId: hex(otherSessionId),
      sessionIdBytes: otherSessionId
    };
    await expect(
      session.openResponse(
        await framedResponse(otherSessionKeys, requestId, [
          responsePlaintext("start"),
          responsePlaintext("end")
        ]),
        requestId
      )
    ).rejects.toThrow(/authentication/i);

    const first = await encryptTransportV2ResponseForTesting(
      keys,
      requestId,
      1n,
      responsePlaintext("start")
    );
    const reordered = new Response(concatBytes(uint32(first.byteLength), first), {
      status: 200,
      headers: { "content-type": "application/octet-stream" }
    });
    await expect(session.openResponse(reordered, requestId)).rejects.toThrow(/authentication/i);
  });

  test("sends one credential-free V3 offer and verifies the snapshotted PCR policy", async () => {
    const pcrConfig: PcrConfig = {
      environment: "development",
      remoteAttestation: false,
      pcr0DevValues: ["11".repeat(48)]
    };
    const expectedPolicy = snapshotPcrConfig(pcrConfig);
    const fixture = sessionFixture({}, () => {
      pcrConfig.environment = "production";
      pcrConfig.remoteAttestation = true;
      pcrConfig.pcr0DevValues![0] = "22".repeat(48);
    });
    const expectedChallenge = new Uint8Array(fixture.challenge);
    const challenge = encodeCanonicalBase64(fixture.challenge);
    const clientShare = encodeCanonicalBase64(fixture.exchange.clientShare);
    // A failed verification sends this fallback session through the legacy
    // PCR0 gate, which is what the snapshotted policy below reaches.
    fixture.observe.mockReturnValueOnce(Promise.resolve(RELEASE_FAIL));
    const client = await TransportV2Client.establish(
      { apiUrl: API_URL, pcrConfig, fetch: fixture.fetchImpl as typeof fetch },
      fixture.dependencies
    );

    expect(fixture.fetchImpl).toHaveBeenCalledTimes(1);
    const [url, init] = fixture.fetchImpl.mock.calls[0];
    expect(url).toBe(`${API_URL}/v3/session`);
    expect(init).toMatchObject({
      method: "POST",
      headers: {
        "content-type": "application/json",
        "x-opensecret-routing-key": challenge
      },
      credentials: "omit",
      redirect: "error"
    });
    expect(Object.keys(init?.headers as Record<string, string>)).toHaveLength(2);
    expect(init?.body).toBeInstanceOf(Uint8Array);
    expect(JSON.parse(decodeUtf8(init?.body as Uint8Array))).toEqual({
      version: 3,
      challenge,
      key_shares: [{ key_exchange: x25519MlKem768.NAME, key_share: clientShare }]
    });
    expect(fixture.authenticatedNonces).toEqual([expectedChallenge]);
    expect(fixture.attestation.requireTrustedPcr0.mock.calls[0][1]).toEqual(expectedPolicy);
    expect(client.isUsable()).toBe(true);
    client.dispose();
  });

  test.each([
    ["establish", "global"],
    ["restore", "global"],
    ["establish", "injected"],
    ["restore", "injected"]
  ] as const)("preserves the fetch receiver for %s with %s fetch", async (mode, fetchSource) => {
    let keys = await vectorKeys();
    const fixture =
      mode === "establish"
        ? sessionFixture({}, (reply) => {
            keys = reply.keys;
          })
        : undefined;
    const originalFetch = globalThis.fetch;
    const injectedReceiver = {};
    const controller = new AbortController();
    const requests: string[] = [];
    const fetchImplementation = mock(async function (
      this: unknown,
      input: string | URL | Request,
      init?: RequestInit
    ) {
      // Native browser fetch accepts a detached/global call, but rejects a
      // client object as its receiver. Arrow-function mocks cannot detect this.
      if (fetchSource === "global" && this !== undefined && this !== globalThis) {
        throw new TypeError("Can only call Window.fetch on instances of Window");
      }
      if (fetchSource === "injected") expect(this).toBe(injectedReceiver);
      const url = input.toString();
      requests.push(url);
      expect(init?.credentials).toBe("omit");
      expect(init?.redirect).toBe("error");
      if (fixture && url === `${API_URL}/v3/session`) {
        expect(init?.signal).toBeInstanceOf(AbortSignal);
        return fixture.fetchImpl(input, init);
      }
      expect(url).toBe("https://enclave.example.test/v2/request");
      expect(init?.signal).toBe(controller.signal);
      return framedResponse(keys, new Uint8Array(init?.body as Uint8Array).slice(0, 16), [
        responsePlaintext("start"),
        responsePlaintext("chunk", utf8("receiver preserved")),
        responsePlaintext("end")
      ]);
    });
    let client: TransportV2Client | undefined;
    try {
      globalThis.fetch = (
        fetchSource === "global"
          ? fetchImplementation
          : () => {
              throw new Error("global fetch must not replace an injected implementation");
            }
      ) as typeof fetch;
      const options = {
        apiUrl: "https://enclave.example.test",
        ...(fetchSource === "injected"
          ? { fetch: fetchImplementation.bind(injectedReceiver) as typeof fetch }
          : {})
      };
      client = fixture
        ? await TransportV2Client.establish(options, fixture.dependencies)
        : TransportV2Client.restore(options, {
            version: 3,
            session_id: keys.sessionId,
            routing_key: ROUTING_KEY,
            request_key: encodeCanonicalBase64(keys.requestKey),
            response_key: encodeCanonicalBase64(keys.responseKey),
            expires_at_ms: Date.now() + 60_000
          });

      const response = await client.request(
        { method: "GET", target: "/protected/user" },
        controller.signal
      );
      expect(await consume(response.body)).toBe("receiver preserved");
      expect(requests).toEqual(
        (mode === "establish" ? ["/v3/session", "/v2/request"] : ["/v2/request"]).map(
          (path) => `https://enclave.example.test${path}`
        )
      );
    } finally {
      globalThis.fetch = originalFetch;
      client?.dispose();
    }
  });

  test("rejects a failed Nitro signature check before decoding malformed server hello Base64", async () => {
    const fixture = sessionFixture({}, ({ response }) => {
      response.server_hello = "invalid!";
    });
    const failure = new Error("rejected Nitro signature");
    fixture.attestation.authenticateDocument.mockRejectedValueOnce(failure);

    await expect(fixture.establish()).rejects.toThrow(failure.message);
    expect(fixture.attestation.authenticateDocument).toHaveBeenCalledTimes(1);
    expect(fixture.attestation.requireTrustedPcr0).not.toHaveBeenCalled();
    expect(fixture.dependencies.finishKeyExchange).not.toHaveBeenCalled();
    expect(fixture.observe).not.toHaveBeenCalled();
    expect(fixture.challenge).toEqual(new Uint8Array(32));
    expect(fixture.exchange.clientShare).toEqual(new Uint8Array(x25519MlKem768.CLIENT_SHARE_BYTES));
    expect(fixture.exchange.state.mlKemSecretKey.every((byte) => byte === 0)).toBe(true);
    expect(fixture.exchange.state.x25519SecretKey.every((byte) => byte === 0)).toBe(true);
  });

  test("rejects a fallback session when the legacy PCR0 gate fails after key exchange", async () => {
    const fixture = sessionFixture();
    const failure = new Error("rejected PCR0");
    fixture.attestation.requireTrustedPcr0.mockRejectedValueOnce(failure);
    fixture.observe.mockReturnValueOnce(Promise.resolve(RELEASE_FAIL));

    await expect(fixture.establish()).rejects.toThrow(failure.message);
    expect(fixture.dependencies.finishKeyExchange).toHaveBeenCalledTimes(1);
    expect(fixture.attestation.requireTrustedPcr0).toHaveBeenCalledTimes(1);
    expect(fixture.observe).toHaveBeenCalledTimes(1);
  });

  test("rejects when the legacy PCR0 gate resolves after the establishment deadline", async () => {
    const fixture = sessionFixture();
    fixture.attestation.requireTrustedPcr0.mockImplementation(
      () =>
        new Promise<typeof PCR_TRUST>((resolve) => {
          setTimeout(() => resolve(PCR_TRUST), 400);
        })
    );
    fixture.observe.mockReturnValueOnce(Promise.resolve(RELEASE_FAIL));
    const dependencies = { ...fixture.dependencies, establishmentTimeoutMs: 200 };

    await expect(
      TransportV2Client.establish(
        { apiUrl: API_URL, fetch: fixture.fetchImpl as typeof fetch },
        dependencies
      )
    ).rejects.toThrow("session establishment timed out");
    expect(fixture.attestation.requireTrustedPcr0).toHaveBeenCalledTimes(1);
  });

  test("stops waiting for a legacy PCR0 gate that never settles at the establishment deadline", async () => {
    const fixture = sessionFixture();
    fixture.attestation.requireTrustedPcr0.mockImplementation(
      () => new Promise<typeof PCR_TRUST>(() => {})
    );
    fixture.observe.mockReturnValueOnce(Promise.resolve(RELEASE_FAIL));
    const dependencies = { ...fixture.dependencies, establishmentTimeoutMs: 200 };

    await expect(
      TransportV2Client.establish(
        { apiUrl: API_URL, fetch: fixture.fetchImpl as typeof fetch },
        dependencies
      )
    ).rejects.toThrow("session establishment timed out");
    expect(fixture.attestation.requireTrustedPcr0).toHaveBeenCalledTimes(1);
  });

  test("still runs the PCR0 gate for a static allowlist before decoding the server hello", async () => {
    const fixture = sessionFixture({}, ({ response }) => {
      response.server_hello = "invalid!";
    });
    const failure = new Error("rejected PCR0");
    fixture.attestation.requireTrustedPcr0.mockRejectedValueOnce(failure);

    await expect(
      fixture.establish(API_URL, { staticAllowlist: ["11".repeat(48)] })
    ).rejects.toThrow(failure.message);
    expect(fixture.attestation.requireTrustedPcr0).toHaveBeenCalledTimes(1);
    expect(fixture.dependencies.finishKeyExchange).not.toHaveBeenCalled();
    expect(fixture.observe).not.toHaveBeenCalled();
  });

  test.each(["http://localhost:3000", "https://localhost:3000"])(
    "uses mock attestation only on exact HTTP loopback (%s)",
    async (apiUrl) => {
      const fixture = sessionFixture();
      const client = await fixture.establish(apiUrl);
      const local = apiUrl.startsWith("http:");
      expect(fixture.attestation.parseLocalDocument).toHaveBeenCalledTimes(local ? 1 : 0);
      expect(fixture.attestation.authenticateDocument).toHaveBeenCalledTimes(local ? 0 : 1);
      // A fallback session passes release verification here, so the legacy
      // PCR0 gate never runs.
      expect(fixture.attestation.requireTrustedPcr0).not.toHaveBeenCalled();
      expect(fixture.observe).toHaveBeenCalledTimes(local ? 0 : 1);
      client.dispose();
    }
  );

  test("rejects unauthenticated hello bytes before parsing their invalid JSON", async () => {
    const fixture = sessionFixture({}, ({ response }) => {
      response.server_hello = encodeCanonicalBase64(utf8("{"));
    });
    await expect(fixture.establish()).rejects.toThrow(/transcript binding/i);
    expect(fixture.attestation.requireTrustedPcr0).not.toHaveBeenCalled();
    expect(fixture.dependencies.finishKeyExchange).not.toHaveBeenCalled();
    expect(fixture.observe).not.toHaveBeenCalled();
  });

  test("rejects non-canonical server hello Base64 before parsing it", async () => {
    const fixture = sessionFixture({}, ({ response }) => {
      response.server_hello += "=";
    });
    await expect(fixture.establish()).rejects.toThrow(/canonical base64/i);
    expect(fixture.attestation.requireTrustedPcr0).not.toHaveBeenCalled();
    expect(fixture.dependencies.finishKeyExchange).not.toHaveBeenCalled();
    expect(fixture.observe).not.toHaveBeenCalled();
  });

  test.each([
    ["a wrong nonce", { nonce: new Uint8Array(32) }, /challenge does not match/i],
    ["wrong user data", { user_data: new Uint8Array(78) }, /transcript binding/i],
    ["a non-null public key", { public_key: new Uint8Array(32) }, /public key must be null/i]
  ] as const)("rejects %s before finishing key exchange", async (_name, fields, error) => {
    const fixture = sessionFixture({}, ({ document }) => {
      expect(document.user_data).toHaveLength(78);
      Object.assign(document, fields);
    });
    await expect(fixture.establish()).rejects.toThrow(error);
    expect(fixture.dependencies.finishKeyExchange).not.toHaveBeenCalled();
    expect(fixture.observe).not.toHaveBeenCalled();
  });

  test("checks the transcript against the exact request bytes sent", async () => {
    const fixture = sessionFixture({
      attestedRequestBody: (body) => concatBytes(body, utf8("\n"))
    });
    await expect(fixture.establish()).rejects.toThrow(/transcript binding/i);
    expect(fixture.dependencies.finishKeyExchange).not.toHaveBeenCalled();
    expect(fixture.observe).not.toHaveBeenCalled();
  });

  test("accepts an extensions object and binds the server hello's exact bytes", async () => {
    const fixture = sessionFixture({
      encodeServerHello: (serverShare) =>
        utf8(`{
        "extensions": { "foo": 1 },
        "key_share": "${encodeCanonicalBase64(serverShare)}",
        "key_exchange": "${x25519MlKem768.NAME}"
      }`)
    });
    const client = await fixture.establish();
    expect(fixture.dependencies.finishKeyExchange).toHaveBeenCalledTimes(1);
    expect(fixture.observe).toHaveBeenCalledTimes(1);
    client.dispose();
  });

  test.each([
    ["null extensions", ',"extensions":null', /extensions must be an object/],
    ["array extensions", ',"extensions":[]', /extensions must be an object/],
    ["string extensions", ',"extensions":"x"', /extensions must be an object/],
    ["unknown field", ',"other":true', /unexpected shape/],
    ["duplicate field", ',"key_\\u0073hare":"unused"', /duplicate fields/]
  ] as const)("rejects authenticated hello JSON with %s", async (_name, extra, error) => {
    const fixture = sessionFixture({
      encodeServerHello: (serverShare) =>
        utf8(
          `{"key_exchange":"${x25519MlKem768.NAME}","key_share":"${encodeCanonicalBase64(serverShare)}"${extra}}`
        )
    });
    await expect(fixture.establish()).rejects.toThrow(error);
    expect(fixture.dependencies.finishKeyExchange).not.toHaveBeenCalled();
    expect(fixture.observe).not.toHaveBeenCalled();
  });

  test.each([
    ["non-canonical Base64", { key_share: "bad!" }, /canonical base64/],
    ["wrong key share length", { key_share: "AAAA" }, /canonical base64/],
    ["an unoffered key exchange", { key_exchange: "X25519" }, /unsupported key exchange/]
  ] as const)("rejects authenticated hello with %s", async (_name, fields, error) => {
    const fixture = sessionFixture({
      encodeServerHello: (serverShare) =>
        utf8(
          JSON.stringify({
            key_exchange: x25519MlKem768.NAME,
            key_share: encodeCanonicalBase64(serverShare),
            ...fields
          })
        )
    });
    await expect(fixture.establish()).rejects.toThrow(error);
    expect(fixture.dependencies.finishKeyExchange).not.toHaveBeenCalled();
    expect(fixture.observe).not.toHaveBeenCalled();
  });

  test("confirms the derived session ID before observing release evidence", async () => {
    const fixture = sessionFixture({}, ({ response }) => {
      response.session_id = "00".repeat(16);
    });
    await expect(fixture.establish()).rejects.toThrow(/derived session ID does not match/i);
    expect(fixture.dependencies.finishKeyExchange).toHaveBeenCalledTimes(1);
    expect(fixture.observe).not.toHaveBeenCalled();
  });

  test("detects ML-KEM implicit rejection through session ID confirmation", async () => {
    // Attest the flipped ciphertext but keep the server's original KEM secret.
    const fixture = sessionFixture({
      encodeServerHello: (serverShare) => {
        serverShare[0] ^= 1;
        return utf8(
          JSON.stringify({
            key_exchange: x25519MlKem768.NAME,
            key_share: encodeCanonicalBase64(serverShare)
          })
        );
      }
    });
    await expect(fixture.establish()).rejects.toThrow(/derived session ID does not match/i);
    const finish = fixture.dependencies.finishKeyExchange;
    expect(finish).toHaveBeenCalledTimes(1);
    expect(finish.mock.results[0].type).toBe("return");
    // These records verify the finally block wipes the shared secret and server share.
    expect(finish.mock.results[0].value).toEqual(new Uint8Array(64));
    expect(finish.mock.calls[0][1]).toEqual(new Uint8Array(x25519MlKem768.SERVER_SHARE_BYTES));
    expect(fixture.observe).not.toHaveBeenCalled();
  });

  test("rejects duplicate and extra session response fields", () => {
    const valid =
      '{"version":3,"session_id":"' +
      "ab".repeat(16) +
      '","expires_in_seconds":3600,"attestation_document":"mock","server_hello":"mock"';
    expect(() => parseV3SessionResponse(utf8(valid + ',"version":3}'))).toThrow(/duplicate fields/);
    expect(() => parseV3SessionResponse(utf8(valid + ',"extra":true}'))).toThrow(
      /unexpected shape/
    );
  });

  test("bounds session establishment with an independent timeout", async () => {
    const fixture = sessionFixture();
    const dependencies = { ...fixture.dependencies, establishmentTimeoutMs: 5 };
    const fetchMock = mock(
      async (_input: string | URL | Request, init?: RequestInit): Promise<Response> =>
        new Promise((_resolve, reject) => {
          init?.signal?.addEventListener(
            "abort",
            () => reject(init.signal?.reason ?? new DOMException("aborted", "AbortError")),
            { once: true }
          );
        })
    );

    await expect(
      TransportV2Client.establish(
        { apiUrl: "https://enclave.example.test", fetch: fetchMock as typeof fetch },
        dependencies
      )
    ).rejects.toThrow("session establishment timed out");
    expect(fetchMock).toHaveBeenCalledTimes(1);
  });

  test("rejects an untrusted lifetime and expires conservatively from handshake start", async () => {
    const fixture = sessionFixture({}, ({ response }) => {
      response.expires_in_seconds = SESSION_LIFETIME_SECONDS + 1;
    });
    await expect(fixture.establish()).rejects.toThrow(/session response is invalid/i);
    expect(fixture.attestation.authenticateDocument).not.toHaveBeenCalled();

    const keys = await vectorKeys();
    expect(
      () =>
        new TransportV2Session(
          keys,
          ROUTING_KEY,
          SESSION_LIFETIME_SECONDS,
          Date.now() - (SESSION_LIFETIME_SECONDS * 1000 - 29_000)
        )
    ).toThrow(/expired during establishment/i);
  });

  test("fails closed on an unauthenticated outer response without a V1 fallback", async () => {
    const keys = await vectorKeys();
    const session = new TransportV2Session(keys, ROUTING_KEY, SESSION_LIFETIME_SECONDS);
    await expect(
      session.openResponse(
        new Response("legacy plaintext", {
          status: 404,
          headers: { "content-type": "text/plain" }
        }),
        new Uint8Array(16).fill(0xa1)
      )
    ).rejects.toBeInstanceOf(TransportV2ProtocolError);
  });

  test.each([400, 404])("HTTP %i gets one credential-free V3 attempt", async (status) => {
    const requests: Array<{ url: string; init?: RequestInit }> = [];
    const fetchMock = mock(async (input: string | URL | Request, init?: RequestInit) => {
      requests.push({ url: input.toString(), init });
      return new Response("rejected", {
        status,
        headers: { "content-type": "text/plain" }
      });
    });

    await expect(
      TransportV2Client.establish({
        apiUrl: "https://old-server.example.test",
        fetch: fetchMock as typeof fetch
      })
    ).rejects.toThrow(/unauthenticated outer response/i);
    expect(requests).toHaveLength(1);
    expect(requests[0].url).toBe("https://old-server.example.test/v3/session");
    expect(requests[0].init?.method).toBe("POST");
    expect(requests[0].init?.credentials).toBe("omit");
    expect(Object.keys(requests[0].init?.headers as Record<string, string>)).toEqual([
      "content-type",
      "x-opensecret-routing-key"
    ]);
  });

  test("checks current authority after sealing and immediately before the outer fetch", async () => {
    const keys = await vectorKeys();
    const fetchMock = mock(async () => {
      throw new Error("outer fetch must not run");
    });
    const client = TransportV2Client.restore(
      { apiUrl: "https://enclave.example.test", fetch: fetchMock as typeof fetch },
      {
        version: 3,
        session_id: keys.sessionId,
        routing_key: ROUTING_KEY,
        request_key: encodeCanonicalBase64(keys.requestKey),
        response_key: encodeCanonicalBase64(keys.responseKey),
        expires_at_ms: Date.now() + 60_000
      }
    );

    let fenceCalls = 0;
    const request = client.request({ method: "GET", target: "/protected/user" }, undefined, () => {
      fenceCalls += 1;
      throw new Error("authority changed");
    });
    // Sealing is asynchronous; a fence moved before it would run synchronously.
    expect(fenceCalls).toBe(0);
    await expect(request).rejects.toThrow("authority changed");
    expect(fenceCalls).toBe(1);
    expect(fetchMock).toHaveBeenCalledTimes(0);
    client.dispose();
  });

  test("does not fetch when a session expires during asynchronous request sealing", async () => {
    const keys = await vectorKeys();
    let nowMs = 1_000_000;
    const expiresAtMs = nowMs + 1;
    const fetchMock = mock(async () => {
      throw new Error("outer fetch must not run");
    });
    const client = TransportV2Client.restore(
      { apiUrl: "https://enclave.example.test", fetch: fetchMock as typeof fetch },
      {
        version: 3,
        session_id: keys.sessionId,
        routing_key: ROUTING_KEY,
        request_key: encodeCanonicalBase64(keys.requestKey),
        response_key: encodeCanonicalBase64(keys.responseKey),
        expires_at_ms: expiresAtMs
      },
      () => nowMs
    );

    // The request reaches WebCrypto's asynchronous key-derivation boundary
    // before this synchronous clock advance. The post-seal lifetime fence must
    // reject the completed ciphertext without putting it on the wire.
    const request = client.request({ method: "GET", target: "/protected/user" });
    nowMs = expiresAtMs;

    await expect(request).rejects.toThrow(/session is expired/i);
    expect(fetchMock).toHaveBeenCalledTimes(0);
  });

  test("preserves an admitted response when a concurrent new send observes expiry", async () => {
    const keys = await vectorKeys();
    let nowMs = 2_000_000;
    const expiresAtMs = nowMs + 1_000;
    const responseReady = deferred<void>();
    const releaseResponse = deferred<void>();
    const fetchMock = mock(async (_input: string | URL | Request, init?: RequestInit) => {
      const requestId = new Uint8Array(init?.body as Uint8Array).slice(0, 16);
      const response = await framedResponse(keys, requestId, [
        responsePlaintext("start"),
        responsePlaintext("chunk", utf8("slow but valid")),
        responsePlaintext("end")
      ]);
      const wire = new Uint8Array(await response.arrayBuffer());
      const delayed = new Response(
        new ReadableStream<Uint8Array>({
          async pull(controller) {
            await releaseResponse.promise;
            controller.enqueue(wire);
            controller.close();
          }
        }),
        { status: 200, headers: { "content-type": "application/octet-stream" } }
      );
      responseReady.resolve();
      return delayed;
    });
    const client = TransportV2Client.restore(
      { apiUrl: "https://enclave.example.test", fetch: fetchMock as typeof fetch },
      {
        version: 3,
        session_id: keys.sessionId,
        routing_key: ROUTING_KEY,
        request_key: encodeCanonicalBase64(keys.requestKey),
        response_key: encodeCanonicalBase64(keys.responseKey),
        expires_at_ms: expiresAtMs
      },
      () => nowMs
    );

    const admitted = client.request({ method: "GET", target: "/protected/user" });
    await responseReady.promise;

    // A second request starts while the session is usable but finishes its
    // asynchronous seal after expiry. Rejecting it must not zero the keys that
    // the admitted first request still needs to open its response.
    const rejected = client.request({ method: "GET", target: "/protected/second" });
    nowMs = expiresAtMs;
    await expect(rejected).rejects.toThrow(/session is expired/i);
    expect(fetchMock).toHaveBeenCalledTimes(1);

    releaseResponse.resolve();

    const logical = await admitted;
    expect(await consume(logical.body)).toBe("slow but valid");
    expect(fetchMock).toHaveBeenCalledTimes(1);
    client.dispose();
  });

  test("rejects plaintext SSE even when the outer status is successful", async () => {
    const keys = await vectorKeys();
    const session = new TransportV2Session(keys, ROUTING_KEY, SESSION_LIFETIME_SECONDS);
    await expect(
      session.openResponse(
        new Response("data: plaintext\n\n", {
          status: 200,
          headers: { "content-type": "text/event-stream" }
        }),
        new Uint8Array(16).fill(0xa2)
      )
    ).rejects.toBeInstanceOf(TransportV2ProtocolError);
  });

  test("X25519 matches RFC 7748 section 6.1 test vectors", () => {
    const alicePriv = hexToBytes(
      "77076d0a7318a57d3c16c17251b26645df4c2f87ebc0992ab177fba51db92c2a"
    );
    const alicePubHex = "8520f0098930a754748b7ddcb43ef75a0dbf3a0d26381af4eba4a98eaa9b4e6a";
    const bobPriv = hexToBytes("5dab087e624a8a4b79e17f8b83800ee66f3bb1292618b6fd1c2f8b27ff88e0eb");
    const bobPubHex = "de9edb7d7b7dc1b4d35b61c2ece435373f8343c85b78674dadfc7e146f882b4f";
    const expectedShared = "4a5d9d5ba4ce2de1728e3bf480350f25e07e21c947d19e3376f09b3c1e161742";

    expect(bytesToHex(x25519.getPublicKey(alicePriv))).toBe(alicePubHex);
    expect(bytesToHex(x25519.getPublicKey(bobPriv))).toBe(bobPubHex);
    expect(bytesToHex(x25519.getSharedSecret(alicePriv, hexToBytes(bobPubHex)))).toBe(
      expectedShared
    );
    expect(bytesToHex(x25519.getSharedSecret(bobPriv, hexToBytes(alicePubHex)))).toBe(
      expectedShared
    );
  });
});
