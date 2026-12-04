import { beforeEach, expect, test } from "bun:test";
import { createHash } from "node:crypto";
import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { approvalKeyPem } from "../releaseEvidence/approvalKeys";
import { EMBEDDED_BUNDLES, findEmbeddedBundle } from "../releaseEvidence/embedded";
import { observeReleaseEvidence, resetReleaseEvidenceState } from "../releaseEvidence/observe";
import { embeddedTrustedRoot } from "../releaseEvidence/trustedRoot";
import { verifyReleaseBundle, type ExpectedMeasurements } from "../releaseEvidence/verification";

const measurements: ExpectedMeasurements[] = [
  {
    environment: "development",
    pcr0: "9caf0196d84084520477ddb71097be01fedcf2fa9aa18c3864891a6c3b833f549e74720697314986cbe439bffdd3c6ce",
    pcr1: "fd4f3c58b46537910b09bcc0a8de26f7032d166e9cd6d7ed443405981ec1d4216cbdbee32b5447fc2163622e8fa1734b",
    pcr2: "6c717c63612ec1850eb0977a1a95959f4eae0c7fcf80f1e067c1c156677d1e01911f07ae0558176c9ad13cee02d9bb36"
  },
  {
    environment: "production",
    pcr0: "1441e85edceb363a853f1ced82ba9d4576ff4fa35651efd22619da6657769dab71cdacc3062a6327f948e7d39cb8da05",
    pcr1: "e83dc536d4cf82daf0e0821e7fdbddf25cd76090602cb67bef7c9d5ab2914417ee6a94bd0c9c1e7ed15a3c3c3bfcc0a3",
    pcr2: "8ca95eee5f8da7a7d7f8bc806ec3ebc07a23b1aa16fea4074a2214b1a6cf75b07e547bc21a052f887bdd8ad963e33357"
  }
];
const keyCases = [
  { environment: "development", keyEnvironment: "development", accepted: true },
  { environment: "development", keyEnvironment: "production", accepted: false },
  { environment: "production", keyEnvironment: "development", accepted: false },
  { environment: "production", keyEnvironment: "production", accepted: true }
] as const;

beforeEach(resetReleaseEvidenceState);

test.each(keyCases)("$environment bundle under $keyEnvironment key", async (entry) => {
  const expected = measurements.find((value) => value.environment === entry.environment)!;
  const bundle = findEmbeddedBundle(expected.environment, expected.pcr0, EMBEDDED_BUNDLES)!;
  const result = await verifyReleaseBundle(
    bundle.bundleText,
    approvalKeyPem(entry.keyEnvironment),
    embeddedTrustedRoot(),
    expected
  );
  expect(result.ok).toBe(entry.accepted);
});

test.each(measurements)(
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
    const bundle = findEmbeddedBundle(expected.environment, expected.pcr0, EMBEDDED_BUNDLES)!;
    const wrongEnvironment = await verifyReleaseBundle(
      bundle.bundleText,
      approvalKeyPem(expected.environment),
      embeddedTrustedRoot(),
      { ...expected, environment: other }
    );
    expect(wrongEnvironment).toEqual({ ok: false, category: "statement-environment-mismatch" });
    const wrongSession = await observeReleaseEvidence(
      { ...expected, environment: other },
      {
        fetchImpl: async () => new Response(bundle.bundleText, { status: 200 })
      }
    );
    expect(wrongSession.outcome).toBe("fail");
    const path = resolve(
      import.meta.dir,
      "../releaseEvidence/published",
      `${expected.environment}.sigstore.json`
    );
    const pin = readFileSync(`${path}.sha256`, "utf8").split(" ")[0];
    expect(createHash("sha256").update(bundle.bundleText).digest("hex")).toBe(pin);
  }
);
