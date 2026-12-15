/*
 * Cryptographic verifier for the embedded release bundles.
 *
 * refresh_embedded_release_bundles.py calls this through bun. It applies the
 * same verification the SDKs ship: size cap, no duplicate JSON members, the
 * strict managed-key profile (bundle v0.3, a single Rekor v2 hashedrekord
 * entry with an inclusion proof and signed checkpoint, one RFC 3161
 * timestamp), and the statement policy against the expected environment and
 * PCR triple. The reviewed approval keys and Sigstore trusted root live in
 * scripts/ci/opensecret-release/; the caller passes their paths.
 *
 * Prints one JSON object on success. Exits 0 on success, 1 on a verification
 * failure, 2 on a usage error.
 */
import { readFileSync } from "node:fs";

import { verifyReleaseBundle } from "../../sdk/src/lib/releaseEvidence/verification";

function parseArguments(): {
  bundle: string;
  environment: string;
  key: string;
  trustedRoot: string;
  pcr0: string;
  pcr1: string;
  pcr2: string;
} {
  const values: Record<string, string> = {};
  const names = ["bundle", "environment", "key", "trusted-root", "pcr0", "pcr1", "pcr2"];
  for (const name of names) {
    const index = process.argv.indexOf(`--${name}`);
    const value = index === -1 ? undefined : process.argv[index + 1];
    if (value === undefined || value.startsWith("--")) {
      throw new Error(`missing --${name}`);
    }
    values[name] = value;
  }
  return {
    bundle: values.bundle,
    environment: values.environment,
    key: values.key,
    trustedRoot: values["trusted-root"],
    pcr0: values.pcr0,
    pcr1: values.pcr1,
    pcr2: values.pcr2
  };
}

let args: ReturnType<typeof parseArguments>;
try {
  args = parseArguments();
} catch (error) {
  console.error(error instanceof Error ? error.message : error);
  process.exit(2);
}

if (args.environment !== "development" && args.environment !== "production") {
  console.error("--environment must be development or production");
  process.exit(2);
}

const rawBundle = readFileSync(args.bundle);
if (rawBundle[0] === 0xef && rawBundle[1] === 0xbb && rawBundle[2] === 0xbf) {
  console.error("bundle starts with a byte order mark");
  process.exit(1);
}
let bundleText: string;
try {
  bundleText = new TextDecoder("utf-8", { fatal: true }).decode(rawBundle);
} catch {
  console.error("bundle is not valid UTF-8");
  process.exit(1);
}
const keyPem = readFileSync(args.key, "utf8");
const trustedRoot = JSON.parse(readFileSync(args.trustedRoot, "utf8"));

const result = await verifyReleaseBundle(bundleText, keyPem, trustedRoot, {
  environment: args.environment,
  pcr0: args.pcr0,
  pcr1: args.pcr1,
  pcr2: args.pcr2
});

if (!result.ok) {
  console.error(JSON.stringify({ ok: false, category: result.category }));
  process.exit(1);
}
console.log(
  JSON.stringify({
    ok: true,
    environment: args.environment,
    logIndex: result.logIndex,
    commit: result.source.commit,
    buildRunId: result.source.buildRunId,
    buildRunAttempt: result.source.buildRunAttempt
  })
);
