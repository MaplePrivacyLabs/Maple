// Release verification on Transport V2 sessions: the one-shot
// x-maple-release-verification report, the opt-in gate that makes a session
// wait for verification to pass, and the fallback to the signed PCR0 roots
// when a non-enforcing session's verification fails. Everything runs offline
// against the release bundles embedded in the SDK.
import { afterEach, beforeEach, describe, expect, mock, spyOn, test } from "bun:test";
import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import type { TrustedRoot } from "@freedomofpress/sigstore-browser";

import { mockV3AttestationDocument, mockV3Session } from "../../../test/fixtures/mockV3Session";
import { setApiUrl } from "../api";
import { isLocalDevelopmentApiUrl, type AttestationDocument } from "../attestation";
import { getReportedPlatform, setReportedPlatform } from "../clientPlatform";
import {
  Pcr0ValidationError,
  requireTrustedPcr0,
  serializePcrConfig,
  snapshotPcrConfig,
  type PcrConfig
} from "../pcr";
import { EMBEDDED_BUNDLES, type EmbeddedBundle } from "../releaseEvidence/embedded";
import { ReleaseVerificationError } from "../releaseEvidence/errors";
import type { FetchBundle } from "../releaseEvidence/fetchBundle";
import {
  observeReleaseEvidence,
  resetReleaseEvidenceState,
  type ReleaseEvidenceObservation,
  type ReleaseEvidenceOptions
} from "../releaseEvidence/observe";
import { formatReleaseVerificationReport } from "../releaseEvidence/reportHeader";
import type { ReleaseEvidenceResult } from "../releaseEvidence/types";
import {
  TransportV2Client,
  authenticateTransportV3AttestationDocumentWithDependencies,
  type TransportV3AttestationVerificationDependencies
} from "../transportV2/client";
import { encryptTransportV2ResponseForTesting, v3AttestationUserData } from "../transportV2/crypto";
import { x25519MlKem768 } from "../transportV2/keyExchange";
import {
  concatBytes,
  uint32,
  utf8,
  type TransportV2Header,
  type TransportV2Request
} from "../transportV2/protocol";
import { TransportV2Session } from "../transportV2/session";
import { SAMPLE_USER_AGENTS } from "./fixtures/userAgents";

const SDK_ROOT = resolve(import.meta.dir, "../../..");
const SDK_PACKAGE = JSON.parse(readFileSync(resolve(SDK_ROOT, "package.json"), "utf8")) as {
  version: string;
};
const [SDK_MAJOR, SDK_MINOR] = SDK_PACKAGE.version.split(".");
const SDK_LABEL = `ts/${SDK_MAJOR}.${SDK_MINOR}`;

// A trusted root that does not know the production Rekor log, so the embedded
// bundles fail as tlog-unknown-log and a trust-root refresh is attempted.
const ROOT_WITHOUT_REKOR_LOG = JSON.parse(
  readFileSync(resolve(SDK_ROOT, "test/fixtures/managed-key/roots/test.json"), "utf8")
) as TrustedRoot;

const REPORT_HEADER = "x-maple-release-verification";
const API_URL = "https://enclave.example.test";
const LOOPBACK_API_URL = "http://127.0.0.1:3000";

// The measurements the embedded Dev and Production release statements approve.
// Neither PCR0 is among the SDK's signed PCR0 roots.
const DEV_RELEASE: ReleaseEvidenceObservation = {
  environment: "development",
  pcr0: "9caf0196d84084520477ddb71097be01fedcf2fa9aa18c3864891a6c3b833f549e74720697314986cbe439bffdd3c6ce",
  pcr1: "fd4f3c58b46537910b09bcc0a8de26f7032d166e9cd6d7ed443405981ec1d4216cbdbee32b5447fc2163622e8fa1734b",
  pcr2: "6c717c63612ec1850eb0977a1a95959f4eae0c7fcf80f1e067c1c156677d1e01911f07ae0558176c9ad13cee02d9bb36"
};
const PRODUCTION_RELEASE: ReleaseEvidenceObservation = {
  environment: "production",
  pcr0: "1441e85edceb363a853f1ced82ba9d4576ff4fa35651efd22619da6657769dab71cdacc3062a6327f948e7d39cb8da05",
  pcr1: "e83dc536d4cf82daf0e0821e7fdbddf25cd76090602cb67bef7c9d5ab2914417ee6a94bd0c9c1e7ed15a3c3c3bfcc0a3",
  pcr2: "8ca95eee5f8da7a7d7f8bc806ec3ebc07a23b1aa16fea4074a2214b1a6cf75b07e547bc21a052f887bdd8ad963e33357"
};
// A measurement no embedded bundle approves, so its lookup goes to the network.
const UNKNOWN_RELEASE: ReleaseEvidenceObservation = { ...DEV_RELEASE, pcr0: "cd".repeat(48) };

// Only signed PCR0 roots, never the network history, so the legacy gate
// rejects both release measurements above.
const FALLBACK_DEV_POLICY: PcrConfig = { environment: "development", remoteAttestation: false };
const ENFORCING_DEV_POLICY: PcrConfig = {
  ...FALLBACK_DEV_POLICY,
  requireReleaseVerification: true
};

// Untyped so it serves as both the bundle fetch and the TUF fetch.
const networkForbidden = async () => {
  throw new Error("network forbidden in this test");
};
const notFound: FetchBundle = async () => new Response("not found", { status: 404 });

// Sessions report the platform configured for the SDK; pin it so their
// expected headers do not depend on the test runner's own User-Agent.
const configuredPlatform = getReportedPlatform();
beforeEach(() => {
  resetReleaseEvidenceState();
  setReportedPlatform("desktop");
});
afterEach(() => {
  setReportedPlatform(configuredPlatform);
});

function pcrMap(observation: ReleaseEvidenceObservation): Map<number, Uint8Array> {
  return new Map([
    [0, Uint8Array.from(Buffer.from(observation.pcr0, "hex"))],
    [1, Uint8Array.from(Buffer.from(observation.pcr1, "hex"))],
    [2, Uint8Array.from(Buffer.from(observation.pcr2, "hex"))]
  ]);
}

/** The SDK's own observer, kept off the network for bundles and trust-root refreshes. */
function offlineObserver(options: ReleaseEvidenceOptions = {}) {
  return (observation: ReleaseEvidenceObservation) =>
    observeReleaseEvidence(observation, {
      fetchImpl: networkForbidden,
      tufFetchImpl: networkForbidden,
      ...options
    });
}

/** A copy of the embedded Dev bundle after `mutate` edits its parsed JSON. */
function tamperedDevBundles(mutate: (bundle: Record<string, any>) => void): EmbeddedBundle[] {
  const original = EMBEDDED_BUNDLES.find((entry) => entry.pcr0 === DEV_RELEASE.pcr0)!;
  const bundle = JSON.parse(original.bundleText);
  mutate(bundle);
  return [{ ...original, bundleText: JSON.stringify(bundle) }];
}

/** An authenticated, empty 204 response for one sealed request. */
async function emptyResponse(
  keys: Awaited<ReturnType<typeof mockV3Session>>["keys"],
  requestId: Uint8Array
): Promise<Response> {
  const start = concatBytes(
    new Uint8Array([1]),
    utf8(JSON.stringify({ status: 204, headers: [] }))
  );
  const end = new Uint8Array([3]);
  const frames: Uint8Array[] = [];
  for (const [index, record] of [start, end].entries()) {
    const ciphertext = await encryptTransportV2ResponseForTesting(
      keys,
      requestId,
      BigInt(index),
      record
    );
    frames.push(uint32(ciphertext.byteLength), ciphertext);
  }
  return new Response(concatBytes(...frames), {
    status: 200,
    headers: { "content-type": "application/octet-stream" }
  });
}

type Observer = NonNullable<
  TransportV3AttestationVerificationDependencies["observeReleaseEvidence"]
>;

interface EnclaveOptions {
  pcrConfig: PcrConfig;
  apiUrl?: string;
  /** The enclave's authenticated measurements; the embedded Dev release by default. */
  pcrs?: AttestationDocument["pcrs"];
  observer?: Observer;
  /** The legacy PCR0 gate; defaults to the real one. */
  requireTrustedPcr0?: TransportV3AttestationVerificationDependencies["requireTrustedPcr0"];
  establishmentTimeoutMs?: number;
}

/**
 * A mock enclave behind the real attestation gate, PCR0 gate and observer.
 * Only the Nitro signature check is stubbed. `outerPaths` records every
 * request the client sends.
 */
function mockEnclave(options: EnclaveOptions) {
  let reply: Awaited<ReturnType<typeof mockV3Session>>;
  const outerPaths: string[] = [];
  const fetchImpl = (async (input: string | URL | Request, init?: RequestInit) => {
    const url = new URL(input.toString());
    outerPaths.push(url.pathname);
    if (url.pathname === "/v3/session") {
      reply = await mockV3Session(init?.body as Uint8Array, {
        pcrs: options.pcrs ?? pcrMap(DEV_RELEASE)
      });
      return Response.json(reply.response);
    }
    const requestId = new Uint8Array(init?.body as Uint8Array).slice(0, 16);
    return emptyResponse(reply.keys, requestId);
  }) as typeof fetch;

  const establish = () =>
    TransportV2Client.establish(
      { apiUrl: options.apiUrl ?? API_URL, pcrConfig: options.pcrConfig, fetch: fetchImpl },
      {
        randomBytes: (length) => crypto.getRandomValues(new Uint8Array(length)),
        startKeyExchange: x25519MlKem768.clientStart,
        finishKeyExchange: x25519MlKem768.clientFinish,
        authenticateDocument: (encoded, nonce, url, policy) =>
          authenticateTransportV3AttestationDocumentWithDependencies(encoded, nonce, url, policy, {
            isLocalDevelopmentApiUrl,
            authenticateDocument: async () => reply.document,
            parseLocalDocument: async () => reply.document,
            requireTrustedPcr0: options.requireTrustedPcr0 ?? requireTrustedPcr0,
            observeReleaseEvidence: options.observer ?? offlineObserver()
          }),
        establishmentTimeoutMs: options.establishmentTimeoutMs
      }
    );
  return { establish, outerPaths };
}

/** Records the logical headers of every request the session seals. */
function recordSealedHeaders() {
  const sealed: TransportV2Header[][] = [];
  const original = TransportV2Session.prototype.sealRequest;
  const spy = spyOn(TransportV2Session.prototype, "sealRequest").mockImplementation(function (
    this: TransportV2Session,
    request: TransportV2Request,
    random?: Crypto
  ) {
    sealed.push([...(request.headers ?? [])]);
    return original.call(this, request, random);
  });
  return { sealed, restore: () => spy.mockRestore() };
}

function reportsIn(headers: readonly TransportV2Header[]): string[] {
  return headers
    .filter((header) => header.name.toLowerCase() === REPORT_HEADER)
    .map((header) => header.value);
}

async function send(client: TransportV2Client, headers: TransportV2Header[] = []) {
  const response = await client.request({ method: "GET", target: "/protected/user", headers });
  await new Response(response.body).arrayBuffer();
}

describe("the release verification report", () => {
  test("reports a pass from an embedded bundle", async () => {
    const result = await offlineObserver()(DEV_RELEASE);
    expect(formatReleaseVerificationReport(result, "chat", "desktop")).toBe(
      `outcome=pass; source=embedded; reason=none; sdk=${SDK_LABEL}; app=chat; platform=desktop`
    );
  });

  test("reports a pass from the verification cache as source=cache", async () => {
    await offlineObserver()(DEV_RELEASE);
    const cached = await offlineObserver()(DEV_RELEASE);
    expect(formatReleaseVerificationReport(cached, "work", "desktop")).toBe(
      `outcome=pass; source=cache; reason=none; sdk=${SDK_LABEL}; app=work; platform=desktop`
    );
  });

  test("reports a failed bundle fetch as source=fetched with its category", async () => {
    const result = await offlineObserver({ fetchImpl: notFound })(UNKNOWN_RELEASE);
    expect(formatReleaseVerificationReport(result, "proxy", "desktop")).toBe(
      `outcome=fallback; source=fetched; reason=bundle-not-found; sdk=${SDK_LABEL}; app=proxy; platform=desktop`
    );
  });

  test("reports source=none when no bundle was looked up", async () => {
    const result = await offlineObserver()({ ...DEV_RELEASE, pcr1: "" });
    expect(formatReleaseVerificationReport(result, "chat", "desktop")).toBe(
      `outcome=fallback; source=none; reason=statement-measurement-mismatch; sdk=${SDK_LABEL}; app=chat; platform=desktop`
    );
  });

  test("folds a failed trust-root refresh into reason, with no refresh key", async () => {
    resetReleaseEvidenceState({ initialTrustedRoot: ROOT_WITHOUT_REKOR_LOG });
    const result = await offlineObserver()(DEV_RELEASE);
    expect(result).toMatchObject({ category: "tlog-unknown-log" });
    expect(formatReleaseVerificationReport(result, "chat", "desktop")).toBe(
      `outcome=fallback; source=embedded; reason=trust-refresh-failed; sdk=${SDK_LABEL}; app=chat; platform=desktop`
    );
  });

  test.each([undefined, "auth", "CHAT"])("reports app %p as app=other", async (app) => {
    const result = await offlineObserver()(DEV_RELEASE);
    expect(formatReleaseVerificationReport(result, app, "desktop")).toContain("; app=other;");
  });

  test.each(["web-firefox", "ios", "other"] as const)(
    "ends with the configured platform %s",
    async (platform) => {
      const result = await offlineObserver()(DEV_RELEASE);
      expect(formatReleaseVerificationReport(result, "chat", platform)).toEndWith(
        `; app=chat; platform=${platform}`
      );
    }
  );

  test("labels the SDK with the package's major and minor version", () => {
    expect(SDK_LABEL).toMatch(/^ts\/\d+\.\d+$/);
  });
});

describe("a fallback session", () => {
  let headers: ReturnType<typeof recordSealedHeaders>;
  beforeEach(() => {
    headers = recordSealedHeaders();
  });
  afterEach(() => {
    headers.restore();
  });

  test("opens without the signed PCR0 gate when verification passes", async () => {
    const legacyGate = mock(requireTrustedPcr0);
    const enclave = mockEnclave({
      pcrConfig: FALLBACK_DEV_POLICY,
      requireTrustedPcr0: legacyGate
    });
    const client = await enclave.establish();
    const chat = [{ name: "x-maple-client-app", value: "chat" }];

    await send(client, chat);
    await send(client, chat);

    expect(legacyGate).not.toHaveBeenCalled();
    expect(headers.sealed.map(reportsIn)).toEqual([
      [`outcome=pass; source=embedded; reason=none; sdk=${SDK_LABEL}; app=chat; platform=desktop`],
      []
    ]);
    client.dispose();
  });

  test("falls back to the signed PCR0 gate once and reports outcome=fallback", async () => {
    const legacyGate = mock(requireTrustedPcr0);
    const enclave = mockEnclave({
      pcrConfig: { ...FALLBACK_DEV_POLICY, pcr0DevValues: [UNKNOWN_RELEASE.pcr0] },
      observer: offlineObserver({ fetchImpl: notFound }),
      pcrs: pcrMap(UNKNOWN_RELEASE),
      requireTrustedPcr0: legacyGate
    });
    const client = await enclave.establish();
    const chat = [{ name: "x-maple-client-app", value: "chat" }];

    await send(client, chat);
    await send(client, chat);

    expect(legacyGate).toHaveBeenCalledTimes(1);
    expect(headers.sealed.map(reportsIn)).toEqual([
      [
        `outcome=fallback; source=fetched; reason=bundle-not-found; sdk=${SDK_LABEL}; app=chat; platform=desktop`
      ],
      []
    ]);
    client.dispose();
  });

  test("rejects when verification fails and the signed PCR0 gate rejects too", async () => {
    const enclave = mockEnclave({
      pcrConfig: FALLBACK_DEV_POLICY,
      observer: offlineObserver({ fetchImpl: notFound }),
      pcrs: pcrMap(UNKNOWN_RELEASE)
    });

    const establishing = enclave.establish();

    await expect(establishing).rejects.toBeInstanceOf(Pcr0ValidationError);
    expect(enclave.outerPaths).toEqual(["/v3/session"]);
  });

  test("rejects as observation-timeout when verification outlasts the establishment deadline", async () => {
    const never = new Promise<ReleaseEvidenceResult>(() => {});
    const enclave = mockEnclave({
      pcrConfig: FALLBACK_DEV_POLICY,
      observer: () => never,
      establishmentTimeoutMs: 50
    });

    const establishing = enclave.establish();

    await expect(establishing).rejects.toBeInstanceOf(ReleaseVerificationError);
    await expect(establishing).rejects.toMatchObject({ category: "observation-timeout" });
  });

  test("logs that the session fell back", async () => {
    const warn = spyOn(console, "warn").mockImplementation(() => {});
    let fallbackLine: string | undefined;
    try {
      const enclave = mockEnclave({
        pcrConfig: { ...FALLBACK_DEV_POLICY, pcr0DevValues: [UNKNOWN_RELEASE.pcr0] },
        observer: offlineObserver({ fetchImpl: notFound }),
        pcrs: pcrMap(UNKNOWN_RELEASE)
      });
      const client = await enclave.establish();
      client.dispose();
      const lines = warn.mock.calls.flat().map(String);
      fallbackLine = lines.find((line) => line.startsWith("release evidence: fallback"));
    } finally {
      warn.mockRestore();
    }

    expect(fallbackLine).toBe(
      `release evidence: fallback environment=development pcr0=${UNKNOWN_RELEASE.pcr0} ` +
        `category=bundle-not-found accepted by the signed PCR0 gate`
    );
  });

  test("reports the User-Agent's bucket and never the User-Agent itself", async () => {
    const userAgent = SAMPLE_USER_AGENTS.desktopFirefox;
    const navigator = Object.getOwnPropertyDescriptor(globalThis, "navigator");
    Object.defineProperty(globalThis, "navigator", {
      value: { userAgent },
      configurable: true
    });
    const info = spyOn(console, "info").mockImplementation(() => {});
    const warn = spyOn(console, "warn").mockImplementation(() => {});
    let logged: string[] = [];
    try {
      setApiUrl(LOOPBACK_API_URL, FALLBACK_DEV_POLICY, "chat");
      const enclave = mockEnclave({
        pcrConfig: { ...FALLBACK_DEV_POLICY, pcr0DevValues: [DEV_RELEASE.pcr0] }
      });
      const client = await enclave.establish();
      await send(client, [{ name: "x-maple-client-app", value: "chat" }]);
      client.dispose();
      // Read before mockRestore: restoring a bun spy clears its recorded calls.
      logged = [...info.mock.calls, ...warn.mock.calls].flat().map(String);
    } finally {
      if (navigator) Object.defineProperty(globalThis, "navigator", navigator);
      info.mockRestore();
      warn.mockRestore();
    }

    expect(headers.sealed.map(reportsIn)).toEqual([
      [
        `outcome=pass; source=embedded; reason=none; sdk=${SDK_LABEL}; app=chat; platform=web-firefox`
      ]
    ]);
    const sealedValues = headers.sealed.flat().map((header) => header.value);
    for (const written of [...sealedValues, ...logged]) {
      expect(written).not.toContain(userAgent);
      expect(written).not.toContain("Firefox/");
    }
  });

  test("strips a caller-supplied report whatever its case", async () => {
    const enclave = mockEnclave({
      pcrConfig: { ...FALLBACK_DEV_POLICY, pcr0DevValues: [UNKNOWN_RELEASE.pcr0] },
      observer: offlineObserver({ fetchImpl: notFound }),
      pcrs: pcrMap(UNKNOWN_RELEASE)
    });
    const client = await enclave.establish();
    const forged = [
      { name: "X-Maple-Release-Verification", value: "outcome=pass" },
      { name: REPORT_HEADER, value: "outcome=pass" }
    ];

    await send(client, forged);
    await send(client, forged);

    expect(headers.sealed.map(reportsIn)).toEqual([
      [
        `outcome=fallback; source=fetched; reason=bundle-not-found; sdk=${SDK_LABEL}; app=other; platform=desktop`
      ],
      []
    ]);
    client.dispose();
  });
});

describe("an enforcing session", () => {
  let headers: ReturnType<typeof recordSealedHeaders>;
  beforeEach(() => {
    headers = recordSealedHeaders();
  });
  afterEach(() => {
    headers.restore();
  });

  test.each([
    ["Dev", ENFORCING_DEV_POLICY, DEV_RELEASE],
    [
      "Production",
      { requireReleaseVerification: true, remoteAttestation: false },
      PRODUCTION_RELEASE
    ]
  ] as const)(
    "accepts a verified %s release outside the signed PCR0 roots",
    async (_name, pcrConfig, release) => {
      const enclave = mockEnclave({ pcrConfig, pcrs: pcrMap(release) });
      const client = await enclave.establish();
      await send(client);

      expect(headers.sealed.map(reportsIn)).toEqual([
        [
          `outcome=pass; source=embedded; reason=none; sdk=${SDK_LABEL}; app=other; platform=desktop`
        ]
      ]);
      client.dispose();
    }
  );

  test.each([
    [
      "a bundle signed for another environment's key",
      {
        pcrConfig: { ...ENFORCING_DEV_POLICY, environment: "production" },
        observer: offlineObserver({
          embeddedBundles: [
            {
              ...EMBEDDED_BUNDLES.find((entry) => entry.pcr0 === DEV_RELEASE.pcr0)!,
              environment: "production"
            }
          ]
        })
      },
      "dsse-signature-invalid"
    ],
    [
      "a bundle without its inclusion proof",
      {
        observer: offlineObserver({
          embeddedBundles: tamperedDevBundles((bundle) => {
            delete bundle.verificationMaterial.tlogEntries[0].inclusionProof;
          })
        })
      },
      "inclusion-proof-missing"
    ],
    [
      "a bundle without its checkpoint",
      {
        observer: offlineObserver({
          embeddedBundles: tamperedDevBundles((bundle) => {
            delete bundle.verificationMaterial.tlogEntries[0].inclusionProof.checkpoint;
          })
        })
      },
      "bundle-malformed"
    ],
    [
      "a bundle without its RFC 3161 timestamp",
      {
        observer: offlineObserver({
          embeddedBundles: tamperedDevBundles((bundle) => {
            delete bundle.verificationMaterial.timestampVerificationData;
          })
        })
      },
      "timestamp-count"
    ],
    [
      "measurements that differ from the signed ones",
      { pcrs: pcrMap({ ...DEV_RELEASE, pcr2: "ab".repeat(48) }) },
      "statement-measurement-mismatch"
    ],
    ["a bundle that cannot be fetched", { pcrs: pcrMap(UNKNOWN_RELEASE) }, "bundle-fetch-failed"],
    [
      "an observer that throws",
      {
        observer: () => {
          throw new Error("observer threw");
        }
      },
      "verifier-failed"
    ]
  ] as const)("rejects %s before sending a request", async (_name, options, category) => {
    const enclave = mockEnclave({ pcrConfig: ENFORCING_DEV_POLICY, ...options });

    const establishing = enclave.establish();

    await expect(establishing).rejects.toBeInstanceOf(ReleaseVerificationError);
    await expect(establishing).rejects.toMatchObject({ category });
    expect(enclave.outerPaths).toEqual(["/v3/session"]);
  });

  test("rejects as observation-timeout when verification outlasts the establishment deadline", async () => {
    const never = new Promise<ReleaseEvidenceResult>(() => {});
    const enclave = mockEnclave({
      pcrConfig: ENFORCING_DEV_POLICY,
      observer: () => never,
      establishmentTimeoutMs: 50
    });

    const establishing = enclave.establish();

    await expect(establishing).rejects.toBeInstanceOf(ReleaseVerificationError);
    await expect(establishing).rejects.toMatchObject({ category: "observation-timeout" });
  });

  test("keeps mock attestation for a loopback development server", async () => {
    let observed = false;
    const enclave = mockEnclave({
      apiUrl: LOOPBACK_API_URL,
      pcrConfig: ENFORCING_DEV_POLICY,
      observer: async (observation) => {
        observed = true;
        return offlineObserver()(observation);
      }
    });

    const client = await enclave.establish();
    await send(client);

    expect(observed).toBe(false);
    expect(headers.sealed.map(reportsIn)).toEqual([[]]);
    client.dispose();
  });

  test("fails closed without a release verifier", async () => {
    const challenge = new Uint8Array(32);
    const userData = v3AttestationUserData(new Uint8Array(32));
    const document = mockV3AttestationDocument(challenge, userData, pcrMap(DEV_RELEASE));
    const verifying = authenticateTransportV3AttestationDocumentWithDependencies(
      "document",
      challenge,
      API_URL,
      snapshotPcrConfig(ENFORCING_DEV_POLICY),
      {
        isLocalDevelopmentApiUrl,
        authenticateDocument: async () => document,
        parseLocalDocument: async () => document,
        requireTrustedPcr0
      }
    );
    await expect(verifying).rejects.toThrow(/requires a release verifier/);
  });
});

describe("the requireReleaseVerification PCR option", () => {
  test("defaults to fallback", () => {
    expect(snapshotPcrConfig().requireReleaseVerification).toBe(false);
    expect(snapshotPcrConfig({ environment: "development" }).requireReleaseVerification).toBe(
      false
    );
  });

  test("must be a boolean", () => {
    const notBoolean = { requireReleaseVerification: "true" } as unknown as PcrConfig;
    expect(() => snapshotPcrConfig(notBoolean)).toThrow(/must be a boolean/);
  });

  test("cannot be required with a static allowlist", () => {
    const config: PcrConfig = {
      staticAllowlist: [UNKNOWN_RELEASE.pcr0],
      requireReleaseVerification: true
    };
    expect(() => snapshotPcrConfig(config)).toThrow(/requireReleaseVerification/);
  });

  test("may be explicitly false with a static allowlist", () => {
    const config: PcrConfig = {
      staticAllowlist: [UNKNOWN_RELEASE.pcr0],
      requireReleaseVerification: false
    };
    expect(snapshotPcrConfig(config).staticAllowlist).toEqual([UNKNOWN_RELEASE.pcr0]);
  });

  test("binds sessions to a different policy only when required", () => {
    const fallback = serializePcrConfig({ requireReleaseVerification: false });
    const enforcing = serializePcrConfig({ requireReleaseVerification: true });
    expect(fallback).toBe(serializePcrConfig());
    expect(enforcing).not.toBe(fallback);
    expect(JSON.parse(enforcing)).toMatchObject({ requireReleaseVerification: true });
  });
});
