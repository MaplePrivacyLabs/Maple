// The report-only observation: bundle lookup, cache and embedded bundles, and
// how the Transport V2 session starts it.
import { afterEach, beforeEach, describe, expect, spyOn, test } from "bun:test";
import { createHash } from "node:crypto";
import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import nacl from "tweetnacl";

import type { AttestationDocument } from "../attestation";
import { requireTrustedPcr0, snapshotPcrConfig, type PcrConfig } from "../pcr";
import { approvalKeyPem } from "../releaseEvidence/approvalKeys";
import { EMBEDDED_BUNDLES, findEmbeddedBundle } from "../releaseEvidence/embedded";
import { fetchReleaseBundle, type FetchBundle } from "../releaseEvidence/fetchBundle";
import {
  getLastReleaseEvidenceResult,
  observeReleaseEvidence,
  resetReleaseEvidenceState,
  type ReleaseEvidenceObservation
} from "../releaseEvidence/observe";
import {
  TransportV2Client,
  verifyTransportV2AttestationDocumentWithDependencies,
  type TransportV2AttestationVerificationDependencies,
  type TransportV2ClientDependencies
} from "../transportV2/client";
import { attestationUserData, deriveTransportV2SessionKeys } from "../transportV2/crypto";

const SDK_ROOT = resolve(import.meta.dir, "../../..");
const REPO_ROOT = resolve(SDK_ROOT, "..");
const PUBLISHED_BUNDLE_PATH = resolve(
  SDK_ROOT,
  "src/lib/releaseEvidence/published/development.sigstore.json"
);
// The reviewed copy the release pipeline signs with. The SDK lane stages it
// next to the SDK.
const REVIEWED_DEV_KEY_PATH = resolve(
  REPO_ROOT,
  "scripts/ci/opensecret-release/dev-signing-key.pem"
);
const PUBLISHED_BUNDLE = readFileSync(PUBLISHED_BUNDLE_PATH, "utf8");

// The measurements the published Dev release statement approves.
const DEV_RELEASE: ReleaseEvidenceObservation = {
  environment: "development",
  pcr0: "9caf0196d84084520477ddb71097be01fedcf2fa9aa18c3864891a6c3b833f549e74720697314986cbe439bffdd3c6ce",
  pcr1: "fd4f3c58b46537910b09bcc0a8de26f7032d166e9cd6d7ed443405981ec1d4216cbdbee32b5447fc2163622e8fa1734b",
  pcr2: "6c717c63612ec1850eb0977a1a95959f4eae0c7fcf80f1e067c1c156677d1e01911f07ae0558176c9ad13cee02d9bb36"
};
// A measurement no bundle approves, so lookups for it miss the embedded bundles.
const UNKNOWN_RELEASE: ReleaseEvidenceObservation = { ...DEV_RELEASE, pcr0: "cd".repeat(48) };
const PRODUCTION_RELEASE: ReleaseEvidenceObservation = {
  ...DEV_RELEASE,
  environment: "production"
};
// A Production enclave pinned by a caller's own PCR0 allowlist. No Maple
// release statement covers it, so observing it would fetch a bundle and warn.
const CUSTOM_RELEASE: ReleaseEvidenceObservation = {
  ...UNKNOWN_RELEASE,
  environment: "production"
};

const REMOTE_API_URL = "https://enclave.example.test";
const LOOPBACK_API_URL = "http://127.0.0.1:3000";

function respondWith(body: BodyInit | null, init: ResponseInit): FetchBundle {
  return async () => new Response(body, init);
}

function countingFetch(respond: () => Response): { fetchImpl: FetchBundle; calls: () => number } {
  let calls = 0;
  const fetchImpl: FetchBundle = async () => {
    calls += 1;
    return respond();
  };
  return { fetchImpl, calls: () => calls };
}

type CapturedRequest = { url: string; init: RequestInit };

function captureFetch(response: Response): {
  fetchImpl: FetchBundle;
  captured: () => CapturedRequest | undefined;
} {
  let captured: CapturedRequest | undefined;
  const fetchImpl: FetchBundle = async (url, init) => {
    captured = { url, init };
    return response;
  };
  return { fetchImpl, captured: () => captured };
}

const notFound = () => new Response("not found", { status: 404 });

// A 404 keeps the fetch on its early-return path, so no bundle fixture is needed.
async function bundleRequestInit(): Promise<RequestInit | undefined> {
  const { fetchImpl, captured } = captureFetch(notFound());
  await fetchReleaseBundle("https://example.invalid", UNKNOWN_RELEASE.pcr0, fetchImpl);
  return captured()?.init;
}

// The published bundle with a UTF-8 byte order mark in front, as a host
// that adds one would serve it.
const BYTE_ORDER_MARK = [0xef, 0xbb, 0xbf];
const PUBLISHED_BUNDLE_WITH_BOM = new Uint8Array([
  ...BYTE_ORDER_MARK,
  ...readFileSync(PUBLISHED_BUNDLE_PATH)
]);

// A response without a readable stream, so the fetch reads the whole body at
// once instead of streaming it.
function responseWithoutStream(body: Uint8Array | string): Response {
  const response = new Response(body, { status: 200 });
  Object.defineProperty(response, "body", { value: null });
  return response;
}

const networkForbidden: FetchBundle = async () => {
  throw new Error("this observation must not use the network");
};

// The session starts the observation without waiting; tests that check its
// outcome poll until it lands, bounded so a stuck observer fails the test.
const POLL_ATTEMPTS = 500;
const POLL_INTERVAL_MS = 2;

async function waitFor(read: () => unknown): Promise<void> {
  for (let attempt = 0; attempt < POLL_ATTEMPTS; attempt += 1) {
    const landed = read() !== undefined;
    if (landed) {
      return;
    }
    await new Promise((resolve) => setTimeout(resolve, POLL_INTERVAL_MS));
  }
}

beforeEach(() => {
  resetReleaseEvidenceState();
});

describe("approval keys", () => {
  test("the Dev key is the reviewed signing key", () => {
    expect(approvalKeyPem("development")).toBe(readFileSync(REVIEWED_DEV_KEY_PATH, "utf8"));
  });

  test("the Production key is the reviewed signing key and differs from Dev", () => {
    expect(approvalKeyPem("production")).toBe(
      readFileSync(resolve(REPO_ROOT, "scripts/ci/opensecret-release/prod-signing-key.pem"), "utf8")
    );
    expect(approvalKeyPem("production")).not.toBe(approvalKeyPem("development"));
  });
});

describe("embedded bundles", () => {
  test("hold the published Dev bundle text exactly, matching its pin", () => {
    const entry = findEmbeddedBundle("development", DEV_RELEASE.pcr0, EMBEDDED_BUNDLES);
    expect(entry?.bundleText).toBe(PUBLISHED_BUNDLE);
    const pinned = readFileSync(`${PUBLISHED_BUNDLE_PATH}.sha256`, "utf8").split(" ")[0];
    const embeddedHash = createHash("sha256")
      .update(entry?.bundleText ?? "")
      .digest("hex");
    expect(embeddedHash).toBe(pinned);
  });

  test("are keyed by environment as well as PCR0", () => {
    expect(findEmbeddedBundle("production", DEV_RELEASE.pcr0, EMBEDDED_BUNDLES)).toBeUndefined();
  });
});

describe("observeReleaseEvidence", () => {
  test("verifies the embedded bundle without the network", async () => {
    const result = await observeReleaseEvidence(DEV_RELEASE, { fetchImpl: networkForbidden });
    expect(result).toMatchObject({
      outcome: "pass",
      source: "embedded",
      identity: { buildRunId: "46558988768", buildRunAttempt: 1, logIndex: "225908687" }
    });
  });

  test("logs the signed audit data of a release that passes", async () => {
    const info = spyOn(console, "info").mockImplementation(() => {});
    try {
      await observeReleaseEvidence(DEV_RELEASE, { fetchImpl: networkForbidden });
      const line = String(info.mock.calls[0]?.[0]);
      expect(line).toContain("repository=https://github.com/MaplePrivacyLabs/Maple");
      expect(line).toContain("commit=3c5a3ea9622b7dcce427395752c4f5ae59d4d116");
      expect(line).toContain("buildRun=46558988768/1");
      expect(line).toContain("logIndex=225908687");
    } finally {
      info.mockRestore();
    }
  });

  test("a Production lookup cannot accept a Dev bundle", async () => {
    const lookup = countingFetch(() => new Response(PUBLISHED_BUNDLE, { status: 200 }));
    const result = await observeReleaseEvidence(PRODUCTION_RELEASE, {
      fetchImpl: lookup.fetchImpl
    });
    expect(result).toMatchObject({ outcome: "fail", category: "dsse-signature-invalid" });
    expect(lookup.calls()).toBe(1);
  });

  test("reports a missing or short PCR as statement-measurement-mismatch", async () => {
    const missing = await observeReleaseEvidence({ ...DEV_RELEASE, pcr2: "" });
    const short = await observeReleaseEvidence({ ...DEV_RELEASE, pcr1: "ab" });
    expect(missing).toMatchObject({ outcome: "fail", category: "statement-measurement-mismatch" });
    expect(short).toMatchObject({ outcome: "fail", category: "statement-measurement-mismatch" });
  });

  test("fetches, verifies and caches a bundle missing from the embedded set", async () => {
    const lookup = countingFetch(() => new Response(PUBLISHED_BUNDLE, { status: 200 }));
    const first = await observeReleaseEvidence(DEV_RELEASE, {
      fetchImpl: lookup.fetchImpl,
      embeddedBundles: []
    });
    const second = await observeReleaseEvidence(DEV_RELEASE, {
      fetchImpl: networkForbidden,
      embeddedBundles: []
    });
    expect(first).toMatchObject({ outcome: "pass", source: "fetched" });
    expect(second).toMatchObject({ outcome: "pass", source: "cache" });
    expect(lookup.calls()).toBe(1);
  });

  test("a fetched bundle for other measurements fails closed", async () => {
    const result = await observeReleaseEvidence(UNKNOWN_RELEASE, {
      fetchImpl: respondWith(PUBLISHED_BUNDLE, { status: 200 })
    });
    expect(result).toMatchObject({
      outcome: "fail",
      category: "statement-measurement-mismatch",
      source: "fetched"
    });
  });

  test("a 404 is reported and never cached", async () => {
    const lookup = countingFetch(() => new Response("not found", { status: 404 }));
    const first = await observeReleaseEvidence(UNKNOWN_RELEASE, { fetchImpl: lookup.fetchImpl });
    const second = await observeReleaseEvidence(UNKNOWN_RELEASE, { fetchImpl: lookup.fetchImpl });
    expect(first).toMatchObject({ outcome: "fail", category: "bundle-not-found" });
    expect(second).toMatchObject({ outcome: "fail", category: "bundle-not-found" });
    expect(lookup.calls()).toBe(2);
  });

  test("a server error is bundle-fetch-failed", async () => {
    const result = await observeReleaseEvidence(UNKNOWN_RELEASE, {
      fetchImpl: respondWith("boom", { status: 500 })
    });
    expect(result).toMatchObject({ outcome: "fail", category: "bundle-fetch-failed" });
  });

  test("a network error is bundle-fetch-failed", async () => {
    const failing: FetchBundle = async () => {
      throw new TypeError("fetch failed");
    };
    const result = await observeReleaseEvidence(UNKNOWN_RELEASE, { fetchImpl: failing });
    expect(result).toMatchObject({ outcome: "fail", category: "bundle-fetch-failed" });
  });

  test("an oversized body is bundle-too-large", async () => {
    const oversized = new Uint8Array(300 * 1024);
    const result = await observeReleaseEvidence(UNKNOWN_RELEASE, {
      fetchImpl: respondWith(oversized, { status: 200 })
    });
    expect(result).toMatchObject({ outcome: "fail", category: "bundle-too-large" });
  });

  test("a streamed bundle with a byte order mark in front is rejected", async () => {
    const result = await observeReleaseEvidence(DEV_RELEASE, {
      fetchImpl: respondWith(PUBLISHED_BUNDLE_WITH_BOM, { status: 200 }),
      embeddedBundles: []
    });
    expect(result).toMatchObject({
      outcome: "fail",
      category: "json-syntax-error",
      source: "fetched"
    });
  });

  test("a bundle read without a stream keeps its byte order mark and is rejected", async () => {
    const withBom = await observeReleaseEvidence(DEV_RELEASE, {
      fetchImpl: async () => responseWithoutStream(PUBLISHED_BUNDLE_WITH_BOM),
      embeddedBundles: []
    });
    expect(withBom).toMatchObject({
      outcome: "fail",
      category: "json-syntax-error",
      source: "fetched"
    });

    const withoutBom = await observeReleaseEvidence(DEV_RELEASE, {
      fetchImpl: async () => responseWithoutStream(PUBLISHED_BUNDLE),
      embeddedBundles: []
    });
    expect(withoutBom).toMatchObject({ outcome: "pass", source: "fetched" });
  });

  test("a cached pass is not reused for a different PCR tuple", async () => {
    const first = await observeReleaseEvidence(DEV_RELEASE, { fetchImpl: networkForbidden });
    expect(first.outcome).toBe("pass");
    const otherPcr1 = { ...DEV_RELEASE, pcr1: "ef".repeat(48) };
    const result = await observeReleaseEvidence(otherPcr1, { fetchImpl: networkForbidden });
    expect(result).toMatchObject({ outcome: "fail", category: "statement-measurement-mismatch" });
  });

  test("requests the development host for the development environment", async () => {
    const { fetchImpl, captured } = captureFetch(notFound());
    await observeReleaseEvidence(DEV_RELEASE, { fetchImpl, embeddedBundles: [] });
    expect(captured()?.url).toBe(`https://attestations-dev.maple.ai/${DEV_RELEASE.pcr0}.json`);
  });

  test("requests the production host for the production environment", async () => {
    const { fetchImpl, captured } = captureFetch(notFound());
    await observeReleaseEvidence(PRODUCTION_RELEASE, { fetchImpl, embeddedBundles: [] });
    expect(captured()?.url).toBe(`https://attestations.maple.ai/${PRODUCTION_RELEASE.pcr0}.json`);
  });

  describe("on a host without a global fetch", () => {
    const originalFetch = globalThis.fetch;
    beforeEach(() => {
      Reflect.deleteProperty(globalThis, "fetch");
    });
    afterEach(() => {
      globalThis.fetch = originalFetch;
    });

    test("still verifies the embedded bundle", async () => {
      const result = await observeReleaseEvidence(DEV_RELEASE);
      expect(result).toMatchObject({ outcome: "pass", source: "embedded" });
    });

    test("reports a lookup as bundle-fetch-failed", async () => {
      const result = await observeReleaseEvidence(UNKNOWN_RELEASE);
      expect(result).toMatchObject({ outcome: "fail", category: "bundle-fetch-failed" });
    });
  });
});

describe("fetchReleaseBundle", () => {
  test("requests the bundle with GET and an application/json accept header", async () => {
    const init = await bundleRequestInit();
    expect(init?.method).toBe("GET");
    const headers = new Headers(init?.headers);
    expect(headers.get("accept")).toBe("application/json");
  });

  test("omits credentials on the bundle request", async () => {
    const init = await bundleRequestInit();
    expect(init?.credentials).toBe("omit");
  });

  test("refuses redirects on the bundle request", async () => {
    const init = await bundleRequestInit();
    expect(init?.redirect).toBe("error");
  });

  test("passes an abort signal on the bundle request", async () => {
    const init = await bundleRequestInit();
    expect(init?.signal).toBeInstanceOf(AbortSignal);
  });

  test("stops at its deadline as bundle-timeout", async () => {
    const hanging: FetchBundle = (_url, init) =>
      new Promise<Response>((_resolve, reject) => {
        init.signal?.addEventListener("abort", () => {
          reject(new DOMException("aborted", "AbortError"));
        });
      });
    const result = await fetchReleaseBundle(
      "https://example.invalid",
      UNKNOWN_RELEASE.pcr0,
      hanging,
      20
    );
    expect(result).toEqual({ ok: false, category: "bundle-timeout" });
  });
});

function pcrMap(observation: ReleaseEvidenceObservation): Map<number, Uint8Array> {
  return new Map([
    [0, Uint8Array.from(Buffer.from(observation.pcr0, "hex"))],
    [1, Uint8Array.from(Buffer.from(observation.pcr1, "hex"))],
    [2, Uint8Array.from(Buffer.from(observation.pcr2, "hex"))]
  ]);
}

function authenticatedDocument(
  challenge: Uint8Array,
  clientPublicKey: Uint8Array,
  serverPublicKey: Uint8Array
): AttestationDocument {
  return {
    module_id: "release-evidence-test",
    digest: "SHA384",
    timestamp: 1760000000,
    pcrs: pcrMap(DEV_RELEASE),
    certificate: new Uint8Array([1]),
    cabundle: [new Uint8Array([2])],
    public_key: new Uint8Array(serverPublicKey),
    user_data: attestationUserData(clientPublicKey),
    nonce: new Uint8Array(challenge)
  };
}

// The Nitro and PCR checks are stubbed as passing, as in the existing ordering
// tests; the observer is whatever the test supplies.
function sessionDependencies(
  document: AttestationDocument,
  observer: TransportV2AttestationVerificationDependencies["observeReleaseEvidence"]
): TransportV2AttestationVerificationDependencies {
  return {
    isLocalDevelopmentApiUrl: (url) => url === LOOPBACK_API_URL,
    authenticateDocument: async () => document,
    parseLocalDocument: async () => document,
    requireTrustedPcr0: async () => ({
      hash: DEV_RELEASE.pcr0,
      validation: { isMatch: true, text: "test trust root" }
    }),
    observeReleaseEvidence: observer
  };
}

describe("session wiring", () => {
  const challenge = new Uint8Array(32).fill(0x61);
  const clientPublicKey = new Uint8Array(32).fill(0x62);
  const serverPublicKey = new Uint8Array(32).fill(0x63);
  const document = authenticatedDocument(challenge, clientPublicKey, serverPublicKey);

  function verify(
    apiUrl: string,
    environment: "development" | "production",
    dependencies: TransportV2AttestationVerificationDependencies
  ): Promise<Uint8Array> {
    return verifyTransportV2AttestationDocumentWithDependencies(
      "document",
      challenge,
      clientPublicKey,
      apiUrl,
      { environment },
      dependencies
    );
  }

  test("an authenticated remote enclave is observed with its PCR tuple", async () => {
    let observed: ReleaseEvidenceObservation | undefined;
    const dependencies = sessionDependencies(document, async (observation) => {
      observed = observation;
    });
    await verify(REMOTE_API_URL, "development", dependencies);
    await waitFor(() => observed);
    expect(observed).toEqual(DEV_RELEASE);
  });

  test("the SDK's observer logs a pass for an authenticated Dev enclave", async () => {
    const dependencies = sessionDependencies(document, (observation) =>
      observeReleaseEvidence(observation, { fetchImpl: networkForbidden })
    );
    await verify(REMOTE_API_URL, "development", dependencies);
    await waitFor(() => getLastReleaseEvidenceResult());
    expect(getLastReleaseEvidenceResult()).toMatchObject({ outcome: "pass", source: "embedded" });
  });

  test("a Production session cannot use the Dev embedded bundle", async () => {
    const dependencies = sessionDependencies(document, (observation) =>
      observeReleaseEvidence(observation, { fetchImpl: networkForbidden })
    );
    await verify(REMOTE_API_URL, "production", dependencies);
    await waitFor(() => getLastReleaseEvidenceResult());
    expect(getLastReleaseEvidenceResult()).toMatchObject({
      outcome: "fail",
      environment: "production",
      category: "bundle-fetch-failed"
    });
  });

  test("a loopback development server is never observed", async () => {
    let observed = false;
    const dependencies = sessionDependencies(document, async () => {
      observed = true;
    });
    const returned = await verify(LOOPBACK_API_URL, "development", dependencies);
    await new Promise((resolve) => setTimeout(resolve, 20));
    expect(returned).toEqual(serverPublicKey);
    expect(observed).toBe(false);
  });

  test("the observer is not called when the PCR gate rejects", async () => {
    let observed = false;
    const dependencies = {
      ...sessionDependencies(document, async () => {
        observed = true;
      }),
      requireTrustedPcr0: async () => {
        throw new Error("untrusted PCR0");
      }
    };
    await expect(verify(REMOTE_API_URL, "development", dependencies)).rejects.toThrow(
      "untrusted PCR0"
    );
    expect(observed).toBe(false);
  });

  describe("an observer that fails", () => {
    const unhandled: unknown[] = [];
    const recordUnhandled = (reason: unknown) => {
      unhandled.push(reason);
    };
    beforeEach(() => {
      unhandled.length = 0;
      process.on("unhandledRejection", recordUnhandled);
    });
    afterEach(() => {
      process.off("unhandledRejection", recordUnhandled);
    });

    const failingObservers: Array<[string, () => Promise<unknown>]> = [
      [
        "by throwing",
        () => {
          throw new Error("observer threw");
        }
      ],
      ["by rejecting", async () => Promise.reject(new Error("observer rejected"))]
    ];
    for (const [how, observer] of failingObservers) {
      test(`${how} leaves the session accepted with no unhandled rejection`, async () => {
        const returned = await verify(
          REMOTE_API_URL,
          "development",
          sessionDependencies(document, observer)
        );
        await new Promise((resolve) => setTimeout(resolve, 20));
        expect(returned).toEqual(serverPublicKey);
        expect(unhandled).toEqual([]);
      });
    }
  });

  for (const environment of ["production", "development"] as const) {
    test(`a ${environment} policy with release verification on is observed`, async () => {
      let observed: ReleaseEvidenceObservation | undefined;
      const dependencies = sessionDependencies(document, async (observation) => {
        observed = observation;
      });
      const policy = snapshotPcrConfig({ environment, releaseVerification: true });
      await verifyTransportV2AttestationDocumentWithDependencies(
        "document",
        challenge,
        clientPublicKey,
        REMOTE_API_URL,
        policy,
        dependencies
      );
      await waitFor(() => observed);
      expect(observed).toEqual({ ...DEV_RELEASE, environment });
    });
  }

  describe("a custom PCR0 allowlist", () => {
    const customDocument = { ...document, pcrs: pcrMap(CUSTOM_RELEASE) };
    const allowlist: PcrConfig = {
      pcr0Values: [CUSTOM_RELEASE.pcr0],
      remoteAttestation: false
    };
    const optedOut = snapshotPcrConfig({ ...allowlist, releaseVerification: false });

    // The real PCR gate admits the custom enclave from the caller's allowlist.
    function customSessionDependencies(
      observer: TransportV2AttestationVerificationDependencies["observeReleaseEvidence"]
    ): TransportV2AttestationVerificationDependencies {
      return { ...sessionDependencies(customDocument, observer), requireTrustedPcr0 };
    }

    // Wraps the SDK's observer so a test can wait for every observation it
    // started to finish, fetch and log included, instead of for a deadline.
    function trackedObserver(fetchImpl: FetchBundle) {
      const running: Promise<unknown>[] = [];
      const observe = (observation: ReleaseEvidenceObservation) => {
        const observing = observeReleaseEvidence(observation, { fetchImpl });
        running.push(observing);
        return observing;
      };
      const finished = () => Promise.allSettled(running);
      return { observe, finished };
    }

    function verifyCustom(
      policy: PcrConfig,
      dependencies: TransportV2AttestationVerificationDependencies
    ): Promise<Uint8Array> {
      return verifyTransportV2AttestationDocumentWithDependencies(
        "document",
        challenge,
        clientPublicKey,
        REMOTE_API_URL,
        policy,
        dependencies
      );
    }

    test("is still observed without the opt-out", async () => {
      let observed: ReleaseEvidenceObservation | undefined;
      const dependencies = customSessionDependencies(async (observation) => {
        observed = observation;
      });
      await verifyCustom(snapshotPcrConfig(allowlist), dependencies);
      await waitFor(() => observed);
      expect(observed).toEqual(CUSTOM_RELEASE);
    });

    test("with release verification off never calls the observer", async () => {
      let observed = false;
      const dependencies = customSessionDependencies(async () => {
        observed = true;
      });
      // The transport enters the observer on a microtask queued before
      // verification returns, so a call would already have happened here.
      const returned = await verifyCustom(optedOut, dependencies);
      expect(returned).toEqual(serverPublicKey);
      expect(observed).toBe(false);
    });

    test("with release verification off requests no release bundle", async () => {
      const lookup = countingFetch(notFound);
      const observer = trackedObserver(lookup.fetchImpl);
      await verifyCustom(optedOut, customSessionDependencies(observer.observe));
      await observer.finished();
      expect(lookup.calls()).toBe(0);
    });

    test("with release verification off logs no release evidence", async () => {
      const warn = spyOn(console, "warn").mockImplementation(() => {});
      const info = spyOn(console, "info").mockImplementation(() => {});
      try {
        const lookup = countingFetch(notFound);
        const observer = trackedObserver(lookup.fetchImpl);
        await verifyCustom(optedOut, customSessionDependencies(observer.observe));
        await observer.finished();
        expect(warn).not.toHaveBeenCalled();
        expect(info).not.toHaveBeenCalled();
      } finally {
        warn.mockRestore();
        info.mockRestore();
      }
    });
  });

  test("a slow observer cannot hold the establishment deadline", async () => {
    const clientKeys = nacl.box.keyPair();
    const serverKeys = nacl.box.keyPair();
    const sessionDocument = authenticatedDocument(
      challenge,
      clientKeys.publicKey,
      serverKeys.publicKey
    );
    const shared = nacl.scalarMult(serverKeys.secretKey, clientKeys.publicKey);
    const keys = await deriveTransportV2SessionKeys(shared, {
      challenge,
      clientPublicKey: clientKeys.publicKey,
      serverPublicKey: serverKeys.publicKey
    });
    const establishmentDeadlineMs = 300;
    const observerDelayMs = 400;
    let observerFinished = false;
    const slowObserver = async () => {
      await new Promise((resolve) => setTimeout(resolve, observerDelayMs));
      observerFinished = true;
    };
    const dependencies: TransportV2ClientDependencies = {
      randomBytes: () => new Uint8Array(challenge),
      generateKeyPair: () => ({
        publicKey: new Uint8Array(clientKeys.publicKey),
        secretKey: new Uint8Array(clientKeys.secretKey)
      }),
      establishmentTimeoutMs: establishmentDeadlineMs,
      verifyDocument: (encoded, sessionChallenge, clientKey, url, policy) =>
        verifyTransportV2AttestationDocumentWithDependencies(
          encoded,
          sessionChallenge,
          clientKey,
          url,
          policy,
          sessionDependencies(sessionDocument, slowObserver)
        )
    };
    const sessionResponse = (async () =>
      new Response(
        JSON.stringify({
          version: 2,
          session_id: keys.sessionId,
          attestation_document: "document",
          expires_in_seconds: 3600
        }),
        { status: 200, headers: { "content-type": "application/json" } }
      )) as unknown as typeof fetch;
    const started = Date.now();
    const client = await TransportV2Client.establish(
      {
        apiUrl: REMOTE_API_URL,
        pcrConfig: { environment: "development" },
        fetch: sessionResponse
      },
      dependencies
    );
    const elapsed = Date.now() - started;
    expect(elapsed).toBeLessThan(establishmentDeadlineMs);
    expect(observerFinished).toBe(false);
    expect(client.isUsable()).toBe(true);
    client.dispose();
    await new Promise((resolve) => setTimeout(resolve, observerDelayMs + 100));
    expect(observerFinished).toBe(true);
  });
});
