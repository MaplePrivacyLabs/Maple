// The report-only observation: bundle lookup, cache and embedded bundles, and
// how the Transport V2 session starts it.
import { afterEach, beforeEach, describe, expect, spyOn, test } from "bun:test";
import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { mockV3Session } from "../../../test/fixtures/mockV3Session";

import { isLocalDevelopmentApiUrl, type AttestationDocument } from "../attestation";
import { requireTrustedPcr0, type PcrConfig } from "../pcr";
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
  authenticateTransportV3AttestationDocumentWithDependencies,
  type TransportV3AttestationVerificationDependencies
} from "../transportV2/client";
import { x25519MlKem768 } from "../transportV2/keyExchange";

const SDK_ROOT = resolve(import.meta.dir, "../../..");
const REPO_ROOT = resolve(SDK_ROOT, "..");
// The fixed fixture bundle the sibling suites verify against; the embedded
// bundles are covered separately against whatever they currently hold.
const PUBLISHED_BUNDLE_PATH = resolve(
  SDK_ROOT,
  "test/fixtures/published/dev-b422d5fc.sigstore.json"
);
// The reviewed copy the release pipeline signs with. The SDK lane stages it
// next to the SDK.
const REVIEWED_DEV_KEY_PATH = resolve(
  REPO_ROOT,
  "scripts/ci/opensecret-release/dev-signing-key.pem"
);
const PUBLISHED_BUNDLE = readFileSync(PUBLISHED_BUNDLE_PATH, "utf8");

// The measurements the fixture bundle's Dev release statement approves.
const DEV_RELEASE: ReleaseEvidenceObservation = {
  environment: "development",
  pcr0: "b422d5fcb25929a1b76f0eb8aa10c26a78c635a86a58039b48f22eb0dc4dc6f8ae6e646aa2fbbc57db756e6f06cad3dc",
  pcr1: "e83dc536d4cf82daf0e0821e7fdbddf25cd76090602cb67bef7c9d5ab2914417ee6a94bd0c9c1e7ed15a3c3c3bfcc0a3",
  pcr2: "57b7e86919f571beff7539cb8643baafe81ec9f2ffb3434d683268978675a664e0d043dead3367aba14a5d2814a4be97"
};
// The fixture bundle standing in for an embedded bundle, so the embedded
// code path is exercised without depending on what releases ship today.
const FIXTURE_EMBEDDED = [
  { environment: "development" as const, pcr0: DEV_RELEASE.pcr0, bundleText: PUBLISHED_BUNDLE }
];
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
  const PUBLISHED_DIR = resolve(SDK_ROOT, "src/lib/releaseEvidence/published");

  test.each(["development", "production"] as const)(
    "%s ships the published bytes",
    (environment) => {
      const bundle = readFileSync(resolve(PUBLISHED_DIR, `${environment}.sigstore.json`), "utf8");
      const entry = EMBEDDED_BUNDLES.find((candidate) => candidate.environment === environment);
      expect(entry?.bundleText).toBe(bundle);
    }
  );

  test("are keyed by environment as well as PCR0", () => {
    const development = EMBEDDED_BUNDLES.find((entry) => entry.environment === "development")!;
    expect(findEmbeddedBundle("production", development.pcr0, EMBEDDED_BUNDLES)).toBeUndefined();
  });
});

describe("observeReleaseEvidence", () => {
  test("verifies the embedded bundle without the network", async () => {
    const result = await observeReleaseEvidence(DEV_RELEASE, {
      fetchImpl: networkForbidden,
      embeddedBundles: FIXTURE_EMBEDDED
    });
    expect(result).toMatchObject({
      outcome: "pass",
      source: "embedded",
      identity: { buildRunId: "44636648269", buildRunAttempt: 1, logIndex: "207746380" }
    });
  });

  test("logs the signed audit data of a release that passes", async () => {
    const info = spyOn(console, "info").mockImplementation(() => {});
    try {
      await observeReleaseEvidence(DEV_RELEASE, {
        fetchImpl: networkForbidden,
        embeddedBundles: FIXTURE_EMBEDDED
      });
      const line = String(info.mock.calls[0]?.[0]);
      expect(line).toContain("repository=https://github.com/MaplePrivacyLabs/Maple");
      expect(line).toContain("commit=bcf6e84476be2cf08b575c5303f5a83d98adbf40");
      expect(line).toContain("buildRun=44636648269/1");
      expect(line).toContain("logIndex=207746380");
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
    const first = await observeReleaseEvidence(DEV_RELEASE, {
      fetchImpl: networkForbidden,
      embeddedBundles: FIXTURE_EMBEDDED
    });
    expect(first.outcome).toBe("pass");
    const otherPcr1 = { ...DEV_RELEASE, pcr1: "ef".repeat(48) };
    const result = await observeReleaseEvidence(otherPcr1, {
      fetchImpl: networkForbidden,
      embeddedBundles: FIXTURE_EMBEDDED
    });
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
      const result = await observeReleaseEvidence(DEV_RELEASE, {
        embeddedBundles: FIXTURE_EMBEDDED
      });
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

type Observer = TransportV3AttestationVerificationDependencies["observeReleaseEvidence"];

function establishSession(
  apiUrl: string,
  pcrConfig: PcrConfig,
  observer: Observer,
  options: {
    pcrs?: AttestationDocument["pcrs"];
    requireTrustedPcr0?: typeof requireTrustedPcr0;
    establishmentTimeoutMs?: number;
  } = {}
) {
  let document: AttestationDocument;
  const fetchImpl = (async (_input: string | URL | Request, init?: RequestInit) => {
    const reply = await mockV3Session(init?.body as Uint8Array, {
      pcrs: options.pcrs ?? pcrMap(DEV_RELEASE)
    });
    document = reply.document;
    return Response.json(reply.response);
  }) as typeof fetch;
  return TransportV2Client.establish(
    { apiUrl, pcrConfig, fetch: fetchImpl },
    {
      randomBytes: (length) => crypto.getRandomValues(new Uint8Array(length)),
      startKeyExchange: x25519MlKem768.clientStart,
      finishKeyExchange: x25519MlKem768.clientFinish,
      authenticateDocument: (encoded, nonce, url, policy) =>
        authenticateTransportV3AttestationDocumentWithDependencies(encoded, nonce, url, policy, {
          isLocalDevelopmentApiUrl,
          authenticateDocument: async () => document,
          parseLocalDocument: async () => document,
          requireTrustedPcr0:
            options.requireTrustedPcr0 ??
            (async () => ({
              hash: DEV_RELEASE.pcr0,
              validation: { isMatch: true, text: "test trust root" }
            })),
          observeReleaseEvidence: observer
        }),
      establishmentTimeoutMs: options.establishmentTimeoutMs
    }
  );
}

describe("session wiring", () => {
  async function establishAndDispose(
    apiUrl: string,
    pcrConfig: PcrConfig,
    observer: Observer,
    options?: Parameters<typeof establishSession>[3]
  ) {
    const client = await establishSession(apiUrl, pcrConfig, observer, options);
    client.dispose();
  }

  test("an authenticated remote enclave is observed with its PCR tuple", async () => {
    let observed: ReleaseEvidenceObservation | undefined;
    await establishAndDispose(
      REMOTE_API_URL,
      { environment: "development" },
      async (observation) => {
        observed = observation;
      }
    );
    await waitFor(() => observed);
    expect(observed).toEqual(DEV_RELEASE);
  });

  test("the SDK's observer logs a pass for an authenticated Dev enclave", async () => {
    await establishAndDispose(REMOTE_API_URL, { environment: "development" }, (observation) =>
      observeReleaseEvidence(observation, {
        fetchImpl: networkForbidden,
        embeddedBundles: FIXTURE_EMBEDDED
      })
    );
    await waitFor(() => getLastReleaseEvidenceResult());
    expect(getLastReleaseEvidenceResult()).toMatchObject({ outcome: "pass", source: "embedded" });
  });

  test("a Production session cannot use the Dev embedded bundle", async () => {
    await establishAndDispose(REMOTE_API_URL, { environment: "production" }, (observation) =>
      observeReleaseEvidence(observation, {
        fetchImpl: networkForbidden,
        embeddedBundles: FIXTURE_EMBEDDED
      })
    );
    await waitFor(() => getLastReleaseEvidenceResult());
    expect(getLastReleaseEvidenceResult()).toMatchObject({
      outcome: "fail",
      environment: "production",
      category: "bundle-fetch-failed"
    });
  });

  test("a loopback development server is never observed", async () => {
    let observed = false;
    await establishAndDispose(LOOPBACK_API_URL, { environment: "development" }, async () => {
      observed = true;
    });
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
        await establishAndDispose(REMOTE_API_URL, { environment: "development" }, observer);
        await new Promise((resolve) => setTimeout(resolve, 20));
        expect(unhandled).toEqual([]);
      });
    }
  });

  test.each(["production", "development"] as const)(
    "an official %s policy is observed",
    async (environment) => {
      let observed: ReleaseEvidenceObservation | undefined;
      await establishAndDispose(REMOTE_API_URL, { environment }, async (observation) => {
        observed = observation;
      });
      await waitFor(() => observed);
      expect(observed).toEqual({ ...DEV_RELEASE, environment });
    }
  );

  describe("a static PCR0 allowlist", () => {
    const allowlist: PcrConfig = { staticAllowlist: [CUSTOM_RELEASE.pcr0] };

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

    function establishAllowlisted(observer: Observer) {
      return establishAndDispose(REMOTE_API_URL, allowlist, observer, {
        pcrs: pcrMap(CUSTOM_RELEASE),
        requireTrustedPcr0
      });
    }

    test("never calls the observer", async () => {
      let observed = false;
      await establishAllowlisted(async () => {
        observed = true;
      });
      expect(observed).toBe(false);
    });

    test("requests no release bundle", async () => {
      const lookup = countingFetch(notFound);
      const observer = trackedObserver(lookup.fetchImpl);
      await establishAllowlisted(observer.observe);
      await observer.finished();
      expect(lookup.calls()).toBe(0);
    });

    test("logs no release evidence", async () => {
      const warn = spyOn(console, "warn").mockImplementation(() => {});
      const info = spyOn(console, "info").mockImplementation(() => {});
      try {
        const lookup = countingFetch(notFound);
        const observer = trackedObserver(lookup.fetchImpl);
        await establishAllowlisted(observer.observe);
        await observer.finished();
        expect(warn).not.toHaveBeenCalled();
        expect(info).not.toHaveBeenCalled();
      } finally {
        warn.mockRestore();
        info.mockRestore();
      }
    });
  });

  test("a pending observer cannot hold the establishment deadline", async () => {
    let finishObservation!: () => void;
    const pending = new Promise<void>((resolve) => {
      finishObservation = resolve;
    });
    let observerStarted = false;
    const observer = () => {
      observerStarted = true;
      return pending;
    };
    try {
      const client = await Promise.race([
        establishSession(REMOTE_API_URL, { environment: "development" }, observer, {
          establishmentTimeoutMs: 300
        }),
        Bun.sleep(1000).then(() => {
          throw new Error("establishment waited for the observer");
        })
      ]);
      expect(observerStarted).toBe(true);
      expect(client.isUsable()).toBe(true);
      client.dispose();
    } finally {
      finishObservation();
    }
  });
});
