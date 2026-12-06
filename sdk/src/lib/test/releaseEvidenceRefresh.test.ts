// Refreshing the Sigstore trusted root when verification fails.
//
// The bundles are real: the published Dev release bundle is the exact text
// the bundle host served, re-wrapped into a synthetic two-leaf log so tests
// can choose which trusted root can see its Rekor entry. The synthetic TUF
// repository is signed by test-only Ed25519 keys generated here; the test
// log's key comes from the public seed in test/fixtures/managed-key. Nothing
// here talks to the network.
import { afterEach, beforeEach, describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { resolve } from "node:path";

import { canonicalizeOLPC, sha256 } from "@freedomofpress/crypto-browser";
import type { TrustedRoot } from "@freedomofpress/sigstore-browser";

import {
  observeReleaseEvidence,
  resetReleaseEvidenceState,
  type ReleaseEvidenceObservation,
  type ReleaseEvidenceOptions
} from "../releaseEvidence/observe";
import { EMBEDDED_BUNDLES } from "../releaseEvidence/embedded";
import {
  currentRootGeneration,
  currentTrustedRoot,
  requestTrustedRootRefresh,
  resetTrustedRootState
} from "../releaseEvidence/trustedRootRefresh";
import { isTrustedRootRefreshable } from "../releaseEvidence/verification";

const SDK_ROOT = resolve(import.meta.dir, "../../..");
const PUBLISHED_BUNDLE = readFileSync(
  resolve(SDK_ROOT, "test/fixtures/published/dev-b422d5fc.sigstore.json"),
  "utf8"
);
const TEST_ROOT = JSON.parse(
  readFileSync(resolve(SDK_ROOT, "test/fixtures/managed-key/roots/test.json"), "utf8")
) as TrustedRoot;

// The measurements the published Dev bundle approves.
const DEV_RELEASE: ReleaseEvidenceObservation = {
  environment: "development",
  pcr0: "b422d5fcb25929a1b76f0eb8aa10c26a78c635a86a58039b48f22eb0dc4dc6f8ae6e646aa2fbbc57db756e6f06cad3dc",
  pcr1: "e83dc536d4cf82daf0e0821e7fdbddf25cd76090602cb67bef7c9d5ab2914417ee6a94bd0c9c1e7ed15a3c3c3bfcc0a3",
  pcr2: "57b7e86919f571beff7539cb8643baafe81ec9f2ffb3434d683268978675a664e0d043dead3367aba14a5d2814a4be97"
};

const EMBEDDED_DEV_RELEASE: ReleaseEvidenceObservation = {
  environment: "development",
  pcr0: "9caf0196d84084520477ddb71097be01fedcf2fa9aa18c3864891a6c3b833f549e74720697314986cbe439bffdd3c6ce",
  pcr1: "fd4f3c58b46537910b09bcc0a8de26f7032d166e9cd6d7ed443405981ec1d4216cbdbee32b5447fc2163622e8fa1734b",
  pcr2: "6c717c63612ec1850eb0977a1a95959f4eae0c7fcf80f1e067c1c156677d1e01911f07ae0558176c9ad13cee02d9bb36"
};

const TUF_BASE = "https://tuf.test/";
const encoder = new TextEncoder();

function b64(bytes: Uint8Array): string {
  return Buffer.from(bytes).toString("base64");
}

function concat(...parts: Uint8Array[]): Uint8Array {
  const total = parts.reduce((sum, part) => sum + part.byteLength, 0);
  const out = new Uint8Array(total);
  let offset = 0;
  for (const part of parts) {
    out.set(part, offset);
    offset += part.byteLength;
  }
  return out;
}

async function sha256Bytes(bytes: Uint8Array): Promise<Uint8Array> {
  return new Uint8Array(await crypto.subtle.digest("SHA-256", bytes));
}

// The synthetic Rekor v2 log used by the re-rooted bundle. The signing key
// derives from a public test-only seed; the private key never existed outside
// this derivation.
const LOG_A_HOST = "test-log-a.rekor.example.com";
const LOG_A_SEED_SOURCE = "sigstore-rust test vectors: test-log-a (test-only key, never trust)";

async function logAKey(): Promise<{ privateKey: CryptoKey; keyId: Uint8Array }> {
  const seed = await sha256Bytes(encoder.encode(LOG_A_SEED_SOURCE));
  const pkcs8 = concat(Buffer.from("302e020100300506032b657004220420", "hex"), seed);
  const privateKey = await crypto.subtle.importKey("pkcs8", pkcs8, { name: "Ed25519" }, true, [
    "sign"
  ]);
  const jwk = await crypto.subtle.exportKey("jwk", privateKey);
  const raw = new Uint8Array(Buffer.from(jwk.x as string, "base64url"));
  const keyId = await sha256Bytes(concat(encoder.encode(`${LOG_A_HOST}\n`), Uint8Array.of(1), raw));
  return { privateKey, keyId };
}

// Wrap the published bundle's hashedrekord entry into a two-leaf tree signed
// by the synthetic test log, so tests choose which trusted root can verify it.
async function reRootedBundle(): Promise<string> {
  const bundle = JSON.parse(PUBLISHED_BUNDLE) as {
    verificationMaterial: {
      tlogEntries: Array<Record<string, unknown> & { canonicalizedBody?: string }>;
    };
  };
  const entry = bundle.verificationMaterial.tlogEntries[0];
  const body = Buffer.from(entry.canonicalizedBody as string, "base64");
  const leaf = await sha256Bytes(concat(Uint8Array.of(0), body));
  const filler = await sha256Bytes(
    concat(Uint8Array.of(0), encoder.encode("maple sdk test filler leaf"))
  );
  const rootHash = await sha256Bytes(concat(Uint8Array.of(1), filler, leaf));
  const note = `${LOG_A_HOST}\n2\n${b64(rootHash)}\n`;
  const { privateKey, keyId } = await logAKey();
  const signature = new Uint8Array(
    await crypto.subtle.sign("Ed25519", privateKey, encoder.encode(note))
  );
  const signatureLine = `— ${LOG_A_HOST} ${b64(concat(keyId.subarray(0, 4), signature))}\n`;
  bundle.verificationMaterial.tlogEntries[0] = {
    ...entry,
    logIndex: "1",
    logId: { keyId: b64(keyId) },
    inclusionProof: {
      logIndex: "1",
      rootHash: b64(rootHash),
      treeSize: "2",
      hashes: [b64(filler)],
      checkpoint: { envelope: `${note}\n${signatureLine}` }
    }
  };
  return JSON.stringify(bundle);
}

function testRootWithoutLogA(): TrustedRoot {
  const root = structuredClone(TEST_ROOT) as unknown as {
    tlogs: Array<{ baseUrl?: string }>;
  };
  return {
    ...TEST_ROOT,
    tlogs: root.tlogs.filter((log) => log.baseUrl !== `https://${LOG_A_HOST}`)
  } as unknown as TrustedRoot;
}

function testRootWithoutTimestampAuthorities(): TrustedRoot {
  return { ...TEST_ROOT, timestampAuthorities: [] } as unknown as TrustedRoot;
}

type RoleName = "root" | "targets" | "snapshot" | "timestamp";

interface SyntheticRepoKeys {
  root: { keyId: string; keyObject: Record<string, unknown>; privateKey: CryptoKey };
  targets: { keyId: string; keyObject: Record<string, unknown>; privateKey: CryptoKey };
  snapshot: { keyId: string; keyObject: Record<string, unknown>; privateKey: CryptoKey };
  timestamp: { keyId: string; keyObject: Record<string, unknown>; privateKey: CryptoKey };
}

const FAR_FUTURE = "2035-06-01T00:00:00Z";

async function makeRoleKey(): Promise<SyntheticRepoKeys[RoleName]> {
  const pair = await crypto.subtle.generateKey({ name: "Ed25519" }, true, ["sign"]);
  const spki = new Uint8Array(await crypto.subtle.exportKey("spki", pair.publicKey));
  const keyObject = {
    keytype: "ed25519",
    scheme: "ed25519",
    keyval: { public: Buffer.from(spki).toString("base64") }
  };
  const keyId = Buffer.from(await sha256(encoder.encode(canonicalizeOLPC(keyObject)))).toString(
    "hex"
  );
  return { keyId, keyObject, privateKey: pair.privateKey };
}

interface SyntheticRepoOptions {
  /** Contents of the served trusted_root.json target. */
  targetText: string;
  keys?: SyntheticRepoKeys;
  timestampVersion?: number;
  timestampExpires?: string;
}

interface SyntheticRepo {
  calls: string[];
  initialRoot: string;
  fetchImpl: (input: string | URL | Request, init?: RequestInit) => Promise<Response>;
  /** Swaps every file at once, e.g. to serve a rolled-back timestamp. */
  setFiles(files: Map<string, Uint8Array>): void;
  buildFiles(options?: SyntheticRepoOptions): Promise<Map<string, Uint8Array>>;
}

async function buildSyntheticRepo(options: SyntheticRepoOptions): Promise<SyntheticRepo> {
  const keys = options.keys ?? {
    root: await makeRoleKey(),
    targets: await makeRoleKey(),
    snapshot: await makeRoleKey(),
    timestamp: await makeRoleKey()
  };
  const keyMap = Object.fromEntries(Object.values(keys).map((key) => [key.keyId, key.keyObject]));
  const sign = async (signed: Record<string, unknown>, role: SyntheticRepoKeys[RoleName]) => {
    const bytes = encoder.encode(canonicalizeOLPC(signed));
    const signature = new Uint8Array(await crypto.subtle.sign("Ed25519", role.privateKey, bytes));
    return { keyid: role.keyId, sig: Buffer.from(signature).toString("hex") };
  };
  const envelope = async (signed: Record<string, unknown>, role: SyntheticRepoKeys[RoleName]) =>
    JSON.stringify({ signatures: [await sign(signed, role)], signed });

  const buildFiles = async (opts: SyntheticRepoOptions): Promise<Map<string, Uint8Array>> => {
    const timestampVersion = opts.timestampVersion ?? 1;
    const timestampExpires = opts.timestampExpires ?? FAR_FUTURE;
    const targetBytes = encoder.encode(opts.targetText);
    const targetHash = Buffer.from(await sha256(targetBytes)).toString("hex");
    const targetsSigned = {
      _type: "targets",
      spec_version: "1.0",
      version: 1,
      expires: FAR_FUTURE,
      targets: {
        "trusted_root.json": {
          hashes: { sha256: targetHash },
          length: targetBytes.byteLength
        }
      }
    };
    const snapshotSigned = {
      _type: "snapshot",
      spec_version: "1.0",
      version: 1,
      expires: FAR_FUTURE,
      meta: { "targets.json": { version: 1 } }
    };
    const timestampSigned = {
      _type: "timestamp",
      spec_version: "1.0",
      version: timestampVersion,
      expires: timestampExpires,
      meta: { "snapshot.json": { version: 1 } }
    };
    const files = new Map<string, Uint8Array>([
      ["timestamp.json", encoder.encode(await envelope(timestampSigned, keys.timestamp))],
      ["1.snapshot.json", encoder.encode(await envelope(snapshotSigned, keys.snapshot))],
      ["1.targets.json", encoder.encode(await envelope(targetsSigned, keys.targets))],
      [`targets/${targetHash}.trusted_root.json`, targetBytes]
    ]);
    return files;
  };

  const rootSigned = {
    _type: "root",
    spec_version: "1.0",
    version: 1,
    expires: FAR_FUTURE,
    consistent_snapshot: true,
    keys: keyMap,
    roles: {
      root: { keyids: [keys.root.keyId], threshold: 1 },
      targets: { keyids: [keys.targets.keyId], threshold: 1 },
      snapshot: { keyids: [keys.snapshot.keyId], threshold: 1 },
      timestamp: { keyids: [keys.timestamp.keyId], threshold: 1 }
    }
  };
  const initialRoot = await envelope(rootSigned, keys.root);
  const files = await buildFiles(options);

  const calls: string[] = [];
  let current = files;
  const fetchImpl = async (input: string | URL | Request): Promise<Response> => {
    const url = typeof input === "string" ? input : input.toString();
    calls.push(url);
    const path = url.startsWith(TUF_BASE) ? url.slice(TUF_BASE.length) : url;
    const body = current.get(path);
    if (!body) {
      return new Response(null, { status: 404, statusText: "Not Found" });
    }
    return new Response(body.slice().buffer as ArrayBuffer, { status: 200, statusText: "OK" });
  };

  return {
    calls,
    initialRoot,
    fetchImpl: fetchImpl as SyntheticRepo["fetchImpl"],
    setFiles: (next: Map<string, Uint8Array>) => {
      current = next;
    },
    buildFiles
  };
}

function tufTestOptions(repo: SyntheticRepo, now?: () => number): ReleaseEvidenceOptions {
  return {
    tufFetchImpl: repo.fetchImpl,
    tufOptions: {
      metadataUrl: TUF_BASE,
      targetBaseUrl: `${TUF_BASE}targets/`,
      namespace: `maple-sigstore-tuf-test-${Math.random().toString(36).slice(2)}`,
      initialRoot: repo.initialRoot
    },
    now
  };
}

const fullTestRoot = JSON.stringify(TEST_ROOT);

// A Map-backed localStorage so TUF's rollback state survives across refreshes.
class MemoryStorage {
  private map = new Map<string, string>();
  get length(): number {
    return this.map.size;
  }
  clear(): void {
    this.map.clear();
  }
  getItem(key: string): string | null {
    return this.map.get(key) ?? null;
  }
  key(index: number): string | null {
    return [...this.map.keys()][index] ?? null;
  }
  removeItem(key: string): void {
    this.map.delete(key);
  }
  setItem(key: string, value: string): void {
    this.map.set(key, String(value));
  }
}

let realLocalStorage: unknown;

beforeEach(() => {
  resetReleaseEvidenceState();
  realLocalStorage = (globalThis as { localStorage?: unknown }).localStorage;
  (globalThis as { localStorage?: unknown }).localStorage = new MemoryStorage();
});

afterEach(() => {
  if (realLocalStorage === undefined) {
    Reflect.deleteProperty(globalThis, "localStorage");
  } else {
    (globalThis as { localStorage?: unknown }).localStorage = realLocalStorage;
  }
});

function networkForbidden(): never {
  throw new Error("this test must not use the network");
}

describe("release evidence with a refreshed trusted root", () => {
  test("the embedded bundle verifies with zero TUF requests", async () => {
    const result = await observeReleaseEvidence(EMBEDDED_DEV_RELEASE, {
      fetchImpl: networkForbidden,
      tufFetchImpl: networkForbidden as unknown as ReleaseEvidenceOptions["tufFetchImpl"]
    });
    expect(result.outcome).toBe("pass");
  });

  test("a bundle logged in a Rekor the root does not know fails once, refreshes, and passes", async () => {
    const bundleText = await reRootedBundle();
    const repo = await buildSyntheticRepo({ targetText: fullTestRoot });
    resetReleaseEvidenceState({ initialTrustedRoot: testRootWithoutLogA() });

    const result = await observeReleaseEvidence(DEV_RELEASE, {
      embeddedBundles: [{ environment: "development", pcr0: DEV_RELEASE.pcr0, bundleText }],
      ...tufTestOptions(repo)
    });

    expect(result).toMatchObject({
      outcome: "pass",
      source: "embedded",
      identity: { logIndex: "1" }
    });
    expect(repo.calls.map((url) => url.slice(TUF_BASE.length))).toEqual([
      "2.root.json",
      "timestamp.json",
      "1.snapshot.json",
      "1.targets.json",
      expect.stringMatching(/^targets\/[0-9a-f]{64}\.trusted_root\.json$/)
    ]);
  });

  test("a root with no usable timestamp authority is cured by the refresh", async () => {
    const bundleText = await reRootedBundle();
    const repo = await buildSyntheticRepo({ targetText: fullTestRoot });
    resetReleaseEvidenceState({ initialTrustedRoot: testRootWithoutTimestampAuthorities() });

    const result = await observeReleaseEvidence(DEV_RELEASE, {
      embeddedBundles: [{ environment: "development", pcr0: DEV_RELEASE.pcr0, bundleText }],
      ...tufTestOptions(repo)
    });

    expect(result).toMatchObject({ outcome: "pass", source: "embedded" });
    expect(repo.calls.length).toBe(5);
  });

  test("the refresh cannot add the Maple approval key: a wrong-key bundle still fails", async () => {
    const bundleText = await reRootedBundle();
    const repo = await buildSyntheticRepo({ targetText: fullTestRoot });
    resetReleaseEvidenceState({ initialTrustedRoot: testRootWithoutLogA() });

    // One refresh installs the new trust root; the approval key check is
    // untouched by it, so the re-rooted bundle keeps failing in production.
    const dev = await observeReleaseEvidence(DEV_RELEASE, {
      embeddedBundles: [{ environment: "development", pcr0: DEV_RELEASE.pcr0, bundleText }],
      ...tufTestOptions(repo)
    });
    expect(dev).toMatchObject({ outcome: "pass", source: "embedded" });
    const callsAfterRefresh = repo.calls.length;

    const production = await observeReleaseEvidence(
      { ...DEV_RELEASE, environment: "production" },
      {
        embeddedBundles: [{ environment: "production", pcr0: DEV_RELEASE.pcr0, bundleText }],
        ...tufTestOptions(repo)
      }
    );

    expect(production.outcome).toBe("fail");
    expect(production.category).toBe("dsse-signature-invalid");
    expect(repo.calls).toHaveLength(callsAfterRefresh);
  });

  test("failures the refresh cannot cure make zero TUF requests", async () => {
    const reRooted = await reRootedBundle();
    const reRootedJson = JSON.parse(reRooted) as {
      verificationMaterial: { tlogEntries: Array<Record<string, unknown>> };
    };
    reRootedJson.verificationMaterial.tlogEntries[0].logIndex = "2";

    const cases: Array<[string, string]> = [
      ["malformed JSON", "{ not json"],
      ["duplicated member", '{ "a": 1, "a": 2 }'],
      ["index mismatch", JSON.stringify(reRootedJson)]
    ];

    for (const [name, bundleText] of cases) {
      const repo = await buildSyntheticRepo({ targetText: fullTestRoot });
      const result = await observeReleaseEvidence(DEV_RELEASE, {
        embeddedBundles: [{ environment: "development", pcr0: DEV_RELEASE.pcr0, bundleText }],
        ...tufTestOptions(repo)
      });
      expect(result.outcome, name).toBe("fail");
      expect(repo.calls, name).toHaveLength(0);
    }
  });

  const embeddedDevelopmentBundle = () => {
    const bundle = EMBEDDED_BUNDLES.find((entry) => entry.environment === "development");
    if (!bundle) {
      throw new Error("the embedded development bundle is missing");
    }
    return bundle.bundleText;
  };

  const embeddedProductionBundle = () => {
    const bundle = EMBEDDED_BUNDLES.find((entry) => entry.environment === "production");
    if (!bundle) {
      throw new Error("the embedded production bundle is missing");
    }
    return bundle.bundleText;
  };

  async function embeddedBundleAttempt(
    repo: SyntheticRepo,
    bundleText: string,
    observation: ReleaseEvidenceObservation = DEV_RELEASE
  ) {
    return observeReleaseEvidence(observation, {
      embeddedBundles: [{ environment: "development", pcr0: observation.pcr0, bundleText }],
      ...tufTestOptions(repo)
    });
  }

  const embeddedBundleTamperCases: Array<{
    name: string;
    category: string;
    tamper: () => { bundleText: string; observation?: ReleaseEvidenceObservation };
  }> = [
    {
      name: "measurement mismatch",
      category: "statement-measurement-mismatch",
      tamper: () => {
        // The signed statement cannot be edited; a wrong measurement comes
        // from the platform, not from the bundle.
        const pcr1 = DEV_RELEASE.pcr1.startsWith("0")
          ? `1${DEV_RELEASE.pcr1.slice(1)}`
          : `0${DEV_RELEASE.pcr1.slice(1)}`;
        return {
          bundleText: embeddedDevelopmentBundle(),
          observation: { ...DEV_RELEASE, pcr1 }
        };
      }
    },
    {
      name: "flipped inclusion hash",
      category: "inclusion-proof-invalid",
      tamper: () => {
        const bundle = JSON.parse(embeddedDevelopmentBundle()) as {
          verificationMaterial: {
            tlogEntries: Array<{ inclusionProof: { hashes: string[] } }>;
          };
        };
        const entry = bundle.verificationMaterial.tlogEntries[0];
        const hash = entry.inclusionProof.hashes[0];
        entry.inclusionProof.hashes[0] = (hash.startsWith("A") ? "B" : "A") + hash.slice(1);
        return { bundleText: JSON.stringify(bundle) };
      }
    },
    {
      name: "swapped timestamp",
      category: "timestamp-message-mismatch",
      tamper: () => {
        const bundle = JSON.parse(embeddedDevelopmentBundle()) as {
          verificationMaterial: {
            timestampVerificationData: {
              rfc3161Timestamps: Array<{ signedTimestamp: string }>;
            };
          };
        };
        const other = JSON.parse(embeddedProductionBundle()) as typeof bundle;
        bundle.verificationMaterial.timestampVerificationData.rfc3161Timestamps[0].signedTimestamp =
          other.verificationMaterial.timestampVerificationData.rfc3161Timestamps[0].signedTimestamp;
        return { bundleText: JSON.stringify(bundle) };
      }
    },
    {
      name: "spoofed checkpoint origin",
      category: "checkpoint-origin-mismatch",
      tamper: () => {
        const bundle = JSON.parse(embeddedDevelopmentBundle()) as {
          verificationMaterial: {
            tlogEntries: Array<{ inclusionProof: { checkpoint: { envelope: string } } }>;
          };
        };
        const envelope =
          bundle.verificationMaterial.tlogEntries[0].inclusionProof.checkpoint.envelope;
        // A log line that borrows the refreshable codes, to prove the
        // classifier matches codes, never bundle text.
        const lines = envelope.split("\n");
        lines[0] = "evil.example.com tlog-unknown-log timestamp-untrusted-authority";
        bundle.verificationMaterial.tlogEntries[0].inclusionProof.checkpoint.envelope =
          lines.join("\n");
        return { bundleText: JSON.stringify(bundle) };
      }
    }
  ];

  for (const { name, category, tamper } of embeddedBundleTamperCases) {
    test(`embedded bundle with ${name} makes zero TUF requests`, async () => {
      const repo = await buildSyntheticRepo({ targetText: fullTestRoot });
      resetReleaseEvidenceState();
      const { bundleText, observation } = tamper();
      const result = await embeddedBundleAttempt(repo, bundleText, observation);
      expect(result.outcome).toBe("fail");
      expect(result.category).toBe(category);
      expect(result.refreshError).toBeUndefined();
      expect(repo.calls).toHaveLength(0);
    });
  }

  test("a checkpoint naming another origin makes zero TUF requests", async () => {
    const reRooted = await reRootedBundle();
    const bundle = JSON.parse(reRooted) as {
      verificationMaterial: {
        tlogEntries: Array<{
          inclusionProof: {
            rootHash: string;
            checkpoint: { envelope: string };
          };
        }>;
      };
    };
    const entry = bundle.verificationMaterial.tlogEntries[0];
    const rootLine = entry.inclusionProof.checkpoint.envelope.split("\n")[2];
    const { privateKey, keyId } = await logAKey();
    const evilOrigin = "evil.example.com";
    // Same tree, honest root hash, signature from the log's own key — only
    // the origin differs from what the trusted root expects.
    const note = `${evilOrigin}\n2\n${rootLine}\n`;
    const signature = new Uint8Array(
      await crypto.subtle.sign("Ed25519", privateKey, encoder.encode(note))
    );
    const line = `— ${evilOrigin} ${b64(concat(keyId.subarray(0, 4), signature))}\n`;
    bundle.verificationMaterial.tlogEntries[0].inclusionProof.checkpoint.envelope = `${note}\n${line}`;
    const repo = await buildSyntheticRepo({ targetText: fullTestRoot });
    resetReleaseEvidenceState({ initialTrustedRoot: TEST_ROOT });
    const result = await observeReleaseEvidence(DEV_RELEASE, {
      embeddedBundles: [
        { environment: "development", pcr0: DEV_RELEASE.pcr0, bundleText: JSON.stringify(bundle) }
      ],
      ...tufTestOptions(repo)
    });
    expect(result).toMatchObject({ outcome: "fail", category: "checkpoint-origin-mismatch" });
    expect(repo.calls).toHaveLength(0);
  });
});

describe("refresh cooldown and single flight", () => {
  const FIFTEEN_MINUTES = 15 * 60 * 1000;
  const T0 = 1_000_000;

  type Observation = Awaited<ReturnType<typeof observeReleaseEvidence>>;

  interface CooldownScenario {
    name: string;
    refreshError: "trust-refresh-failed" | undefined;
    setup: () => Promise<{
      observe: (now: number) => Promise<Observation>;
      /** Absent for scenarios whose attempt may not reach the fetch stub. */
      calls?: () => number;
    }>;
  }

  const cooldownScenarios: CooldownScenario[] = [
    {
      name: "a failed refresh",
      refreshError: "trust-refresh-failed",
      setup: async () => {
        const repo = await buildSyntheticRepo({
          targetText: fullTestRoot,
          timestampExpires: "2020-01-01T00:00:00Z"
        });
        const bundleText = await reRootedBundle();
        return {
          observe: (now) =>
            observeReleaseEvidence(DEV_RELEASE, {
              embeddedBundles: [{ environment: "development", pcr0: DEV_RELEASE.pcr0, bundleText }],
              ...tufTestOptions(repo, () => now)
            }),
          calls: () => repo.calls.length
        };
      }
    },
    {
      name: "a timed-out refresh",
      refreshError: "trust-refresh-failed",
      setup: async () => {
        const hangingFetch = (() =>
          new Promise<Response>(() => {})) as unknown as typeof globalThis.fetch;
        const repoForRoot = await buildSyntheticRepo({ targetText: fullTestRoot });
        const bundleText = await reRootedBundle();
        return {
          observe: (now) =>
            observeReleaseEvidence(DEV_RELEASE, {
              embeddedBundles: [{ environment: "development", pcr0: DEV_RELEASE.pcr0, bundleText }],
              tufFetchImpl: hangingFetch,
              tufOptions: {
                metadataUrl: TUF_BASE,
                targetBaseUrl: `${TUF_BASE}targets/`,
                namespace: "maple-sigstore-tuf-test-timeout",
                initialRoot: repoForRoot.initialRoot,
                timeoutMs: 50
              },
              now: () => now
            })
        };
      }
    },
    {
      name: "an unusable refreshed root",
      refreshError: "trust-refresh-failed",
      setup: async () => {
        const repo = await buildSyntheticRepo({ targetText: "null" });
        const bundleText = await reRootedBundle();
        return {
          observe: (now) =>
            observeReleaseEvidence(DEV_RELEASE, {
              embeddedBundles: [{ environment: "development", pcr0: DEV_RELEASE.pcr0, bundleText }],
              ...tufTestOptions(repo, () => now)
            }),
          calls: () => repo.calls.length
        };
      }
    },
    {
      name: "a succeeded refresh that cannot fix the bundle",
      refreshError: undefined,
      setup: async () => {
        const repo = await buildSyntheticRepo({
          targetText: JSON.stringify(testRootWithoutLogA())
        });
        const bundleText = await reRootedBundle();
        return {
          observe: (now) =>
            observeReleaseEvidence(DEV_RELEASE, {
              embeddedBundles: [{ environment: "development", pcr0: DEV_RELEASE.pcr0, bundleText }],
              ...tufTestOptions(repo, () => now)
            }),
          calls: () => repo.calls.length
        };
      }
    }
  ];

  for (const scenario of cooldownScenarios) {
    test(`the 15-minute cooldown covers ${scenario.name}`, async () => {
      const { observe, calls } = await scenario.setup();
      resetReleaseEvidenceState({ initialTrustedRoot: testRootWithoutLogA() });

      const first = await observe(T0);
      expect(first.outcome).toBe("fail");
      expect(first.category).toBe("tlog-unknown-log");
      // A set refreshError proves an attempt happened and failed; its absence
      // with outcome fail means the refresh succeeded but did not cure the bundle.
      expect(first.refreshError).toBe(scenario.refreshError);
      const callsAfterFirst = calls?.();
      if (callsAfterFirst !== undefined) {
        expect(callsAfterFirst).toBeGreaterThan(0);
      }

      // 15 minutes minus a millisecond: still cooling down, no attempt.
      const skipped = await observe(T0 + FIFTEEN_MINUTES - 1);
      expect(skipped.outcome).toBe("fail");
      expect(skipped.refreshError).toBeUndefined();
      expect(calls?.()).toBe(callsAfterFirst);

      // Exactly 15 minutes: a new attempt is made.
      const again = await observe(T0 + FIFTEEN_MINUTES);
      expect(again.outcome).toBe("fail");
      expect(again.refreshError).toBe(scenario.refreshError);
      if (calls) {
        expect(calls()).toBeGreaterThan(callsAfterFirst!);
      }
    });
  }

  test("a verification that outlives a refresh started mid-flight passes on the new root", async () => {
    // The starting root lacks the log the bundle was submitted to, so the
    // first verification fails with tlog-unknown-log — unless a concurrent
    // refresh lands first, in which case the observation must retry on the
    // new root without a second request.
    //
    // The starting root's tlog list carries a gate: the moment verification
    // enters loadTrustedRoot, the gate lets the test run the refresh to
    // completion, then releases verification to finish on the stale root.
    const bundleText = await reRootedBundle();
    const repo = await buildSyntheticRepo({ targetText: fullTestRoot });
    const starting = testRootWithoutLogA();
    const gatedLogs = [...starting.tlogs] as unknown[];
    let enterVerification!: () => void;
    const entered = new Promise<void>((resolve) => {
      enterVerification = resolve;
    });
    let openGate!: () => void;
    const gate = new Promise<void>((resolve) => {
      openGate = resolve;
    });
    const realMap = gatedLogs.map.bind(gatedLogs);
    (gatedLogs as unknown as { map: unknown }).map = (
      callback: (value: unknown, index: number, array: unknown[]) => unknown,
      thisArg?: unknown
    ) => {
      enterVerification();
      return realMap(callback, thisArg).map((entry) => gate.then(() => entry));
    };
    const gatedRoot = { ...starting, tlogs: gatedLogs } as unknown as TrustedRoot;
    resetReleaseEvidenceState({ initialTrustedRoot: gatedRoot });

    const pending = observeReleaseEvidence(DEV_RELEASE, {
      embeddedBundles: [{ environment: "development", pcr0: DEV_RELEASE.pcr0, bundleText }],
      ...tufTestOptions(repo, () => T0)
    });
    await entered;
    expect(currentRootGeneration()).toBe(0);

    expect(await requestTrustedRootRefresh(tufTestOptions(repo, () => T0))).toBe("refreshed");
    const callsAfterRefresh = repo.calls.length;
    openGate();

    const result = await pending;
    expect(result).toMatchObject({ outcome: "pass", source: "embedded" });
    expect(repo.calls.length).toBe(callsAfterRefresh);
  });

  test("concurrent failures share one refresh and both pass afterwards", async () => {
    const repo = await buildSyntheticRepo({ targetText: fullTestRoot });
    const withoutLogA = testRootWithoutLogA();
    resetReleaseEvidenceState({ initialTrustedRoot: withoutLogA });
    const bundleText = await reRootedBundle();
    const options: ReleaseEvidenceOptions = {
      embeddedBundles: [{ environment: "development", pcr0: DEV_RELEASE.pcr0, bundleText }],
      ...tufTestOptions(repo)
    };

    const [a, b] = await Promise.all([
      observeReleaseEvidence(DEV_RELEASE, options),
      observeReleaseEvidence(DEV_RELEASE, options)
    ]);

    expect(a.outcome).toBe("pass");
    expect(b.outcome).toBe("pass");
    expect(repo.calls).toHaveLength(5);
  });

  test("concurrent failures share a failing refresh and both keep the original error", async () => {
    const repo = await buildSyntheticRepo({ targetText: "null" });
    const withoutLogA = testRootWithoutLogA();
    resetReleaseEvidenceState({ initialTrustedRoot: withoutLogA });
    const bundleText = await reRootedBundle();
    const options: ReleaseEvidenceOptions = {
      embeddedBundles: [{ environment: "development", pcr0: DEV_RELEASE.pcr0, bundleText }],
      ...tufTestOptions(repo)
    };

    const [a, b] = await Promise.all([
      observeReleaseEvidence(DEV_RELEASE, options),
      observeReleaseEvidence(DEV_RELEASE, options)
    ]);

    expect(a).toMatchObject({
      outcome: "fail",
      category: "tlog-unknown-log",
      refreshError: "trust-refresh-failed"
    });
    expect(b).toMatchObject({
      outcome: "fail",
      category: "tlog-unknown-log",
      refreshError: "trust-refresh-failed"
    });
    expect(repo.calls).toHaveLength(5);
  });
});

describe("rollback state", () => {
  function refreshOptions(
    repo: SyntheticRepo,
    namespace: string,
    now: number
  ): ReleaseEvidenceOptions {
    return {
      tufFetchImpl: repo.fetchImpl,
      tufOptions: {
        metadataUrl: TUF_BASE,
        targetBaseUrl: `${TUF_BASE}targets/`,
        namespace,
        initialRoot: repo.initialRoot
      },
      now: () => now
    };
  }

  function storageKeys(): string[] {
    const storage = (globalThis as { localStorage: Storage }).localStorage;
    const keys: string[] = [];
    for (let i = 0; i < storage.length; i += 1) {
      keys.push(storage.key(i) as string);
    }
    return keys;
  }

  test("a rolled-back timestamp fails the refresh and keeps the TUF cache", async () => {
    const keys = {
      root: await makeRoleKey(),
      targets: await makeRoleKey(),
      snapshot: await makeRoleKey(),
      timestamp: await makeRoleKey()
    };
    const namespace = "maple-sigstore-tuf-test-rollback";
    const good = await buildSyntheticRepo({
      targetText: fullTestRoot,
      keys,
      timestampVersion: 2
    });
    const rolledBack = await good.buildFiles({
      targetText: fullTestRoot,
      keys,
      timestampVersion: 1
    });

    resetTrustedRootState(testRootWithoutLogA());
    expect(await requestTrustedRootRefresh(refreshOptions(good, namespace, 1000))).toBe(
      "refreshed"
    );
    const keysAfterSeed = storageKeys();
    expect(keysAfterSeed.some((key) => key.includes("timestamp"))).toBe(true);

    good.setFiles(rolledBack);
    const outcome = await requestTrustedRootRefresh(
      refreshOptions(good, namespace, 1000 + 15 * 60 * 1000)
    );

    expect(outcome).toBe("failed");
    // The cached TUF state survives; nothing was cleared.
    expect(storageKeys()).toEqual(keysAfterSeed);
    // The installed root is still the good one.
    expect(JSON.stringify(currentTrustedRoot())).toBe(fullTestRoot);
  });

  test("an expired timestamp fails the refresh and keeps the TUF cache", async () => {
    const keys = {
      root: await makeRoleKey(),
      targets: await makeRoleKey(),
      snapshot: await makeRoleKey(),
      timestamp: await makeRoleKey()
    };
    const namespace = "maple-sigstore-tuf-test-expiry";
    const good = await buildSyntheticRepo({
      targetText: fullTestRoot,
      keys,
      timestampVersion: 1
    });
    const expired = await good.buildFiles({
      targetText: fullTestRoot,
      keys,
      timestampVersion: 2,
      timestampExpires: "2020-01-01T00:00:00Z"
    });

    resetTrustedRootState(testRootWithoutLogA());
    expect(await requestTrustedRootRefresh(refreshOptions(good, namespace, 1000))).toBe(
      "refreshed"
    );
    const keysAfterSeed = storageKeys();

    good.setFiles(expired);
    const outcome = await requestTrustedRootRefresh(
      refreshOptions(good, namespace, 1000 + 15 * 60 * 1000)
    );

    expect(outcome).toBe("failed");
    expect(storageKeys()).toEqual(keysAfterSeed);
  });
});

describe("refreshable classification", () => {
  test.each([
    ["tlog-unknown-log", true],
    ["timestamp-untrusted-authority", true],
    ["checkpoint-origin-mismatch", false],
    ["checkpoint-signature-invalid", false],
    ["checkpoint-malformed", false],
    ["tlog-log-key-unsupported", false],
    ["tlog-key-mismatch", false],
    ["inclusion-proof-invalid", false],
    ["inclusion-promise-invalid", false],
    ["timestamp-message-mismatch", false],
    ["timestamp-signature-invalid", false],
    ["timestamp-malformed", false],
    ["timestamp-duplicate", false],
    ["dsse-signature-invalid", false],
    ["message-signature-invalid", false],
    ["tlog-index-mismatch", false],
    ["statement-malformed", false],
    ["statement-measurement-mismatch", false],
    ["statement-unsupported", false],
    ["bundle-too-large", false],
    ["json-syntax-error", false],
    ["duplicate-json-key", false],
    ["verifier-failed", false],
    ["", false]
  ])("category %s -> refreshable %s", (category, expected) => {
    expect(isTrustedRootRefreshable(category)).toBe(expected);
  });

  test("resetting the state restores the embedded root", () => {
    resetTrustedRootState(TEST_ROOT);
    expect(currentTrustedRoot()).toBe(TEST_ROOT);
    resetTrustedRootState();
    expect(currentTrustedRoot()).not.toBe(TEST_ROOT);
  });
});
