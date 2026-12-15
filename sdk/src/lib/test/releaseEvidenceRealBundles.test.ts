// The bundles the SDK currently embeds. They are replaced on every release
// refresh, so these tests read their measurements from the bundles and pin
// nothing about any particular release.
import { beforeEach, expect, test } from "bun:test";
import { createHash } from "node:crypto";
import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { approvalKeyPem } from "../releaseEvidence/approvalKeys";
import { EMBEDDED_BUNDLES, findEmbeddedBundle } from "../releaseEvidence/embedded";
import { observeReleaseEvidence, resetReleaseEvidenceState } from "../releaseEvidence/observe";
import { embeddedTrustedRoot } from "../releaseEvidence/trustedRoot";
import { verifyReleaseBundle } from "../releaseEvidence/verification";
import { embeddedRelease } from "./embeddedBundles";

const SDK_ROOT = resolve(import.meta.dir, "../../..");
const PUBLISHED_DIR = resolve(SDK_ROOT, "src/lib/releaseEvidence/published");
const RUST_ASSETS_DIR = resolve(SDK_ROOT, "rust/assets/release");

const environments = ["development", "production"] as const;
const embedded = environments.map((environment) => embeddedRelease(environment));

const keyCases = [
  { environment: "development", keyEnvironment: "development", accepted: true },
  { environment: "development", keyEnvironment: "production", accepted: false },
  { environment: "production", keyEnvironment: "development", accepted: false },
  { environment: "production", keyEnvironment: "production", accepted: true }
] as const;

beforeEach(resetReleaseEvidenceState);

test.each(keyCases)("$environment bundle under $keyEnvironment key", async (entry) => {
  const expected = embeddedRelease(entry.environment);
  const bundle = findEmbeddedBundle(expected.environment, expected.pcr0, EMBEDDED_BUNDLES)!;
  const result = await verifyReleaseBundle(
    bundle.bundleText,
    approvalKeyPem(entry.keyEnvironment),
    embeddedTrustedRoot(),
    expected
  );
  expect(result.ok).toBe(entry.accepted);
});

test.each(embedded)("$environment statement is bound to its own environment", async (expected) => {
  const other = expected.environment === "development" ? "production" : "development";
  const bundle = findEmbeddedBundle(expected.environment, expected.pcr0, EMBEDDED_BUNDLES)!;
  const result = await verifyReleaseBundle(
    bundle.bundleText,
    approvalKeyPem(expected.environment),
    embeddedTrustedRoot(),
    { ...expected, environment: other }
  );
  expect(result).toEqual({ ok: false, category: "statement-environment-mismatch" });
});

test.each(embedded)(
  "$environment embedded bundle verifies offline and caches in its own environment",
  async (expected) => {
    const fetchImpl = async () => {
      throw new Error("network forbidden");
    };
    const first = await observeReleaseEvidence(expected, { fetchImpl });
    expect(first).toMatchObject({
      outcome: "pass",
      source: "embedded",
      environment: expected.environment
    });
    const second = await observeReleaseEvidence(expected, { fetchImpl });
    expect(second).toMatchObject({
      outcome: "pass",
      source: "cache",
      environment: expected.environment
    });
    const other = expected.environment === "development" ? "production" : "development";
    expect(findEmbeddedBundle(other, expected.pcr0, EMBEDDED_BUNDLES)).toBeUndefined();
  }
);

test.each(embedded)(
  "a $environment bundle served to the other environment fails closed",
  async (expected) => {
    const other = expected.environment === "development" ? "production" : "development";
    const bundle = findEmbeddedBundle(expected.environment, expected.pcr0, EMBEDDED_BUNDLES)!;
    const wrongSession = await observeReleaseEvidence(
      { ...expected, environment: other },
      {
        fetchImpl: async () => new Response(bundle.bundleText, { status: 200 })
      }
    );
    expect(wrongSession.outcome).toBe("fail");
  }
);

test.each(environments)(
  "$environment pin, PCR0 sidecar and bytes match what the Rust SDK embeds",
  (environment) => {
    const tsBundle = readFileSync(resolve(PUBLISHED_DIR, `${environment}.sigstore.json`));
    const rustBundle = readFileSync(
      resolve(RUST_ASSETS_DIR, environment, `${environment}.sigstore.json`)
    );
    expect(tsBundle.equals(rustBundle)).toBe(true);
    const tsPin = readFileSync(`${PUBLISHED_DIR}/${environment}.sigstore.json.sha256`, "utf8");
    const rustPin = readFileSync(
      `${RUST_ASSETS_DIR}/${environment}/${environment}.sigstore.json.sha256`,
      "utf8"
    );
    expect(tsPin).toBe(rustPin);
    expect(createHash("sha256").update(tsBundle).digest("hex")).toBe(tsPin.split(" ")[0]);
    const tsPcr0 = readFileSync(`${PUBLISHED_DIR}/${environment}.pcr0`, "utf8");
    const rustPcr0 = readFileSync(`${RUST_ASSETS_DIR}/${environment}/${environment}.pcr0`, "utf8");
    expect(tsPcr0).toBe(rustPcr0);
    const measurements = embeddedRelease(environment);
    expect(tsPcr0.trim()).toBe(measurements.pcr0);
  }
);
