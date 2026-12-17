import { expect, test } from "bun:test";
import type { ClientApp } from "../clientApp";
import {
  formatReleaseVerificationReport,
  RELEASE_VERIFICATION_HEADER
} from "../releaseEvidence/reportHeader";
import type {
  ReleaseEvidenceFailureCategory,
  ReleaseEvidenceResult,
  ReleaseEvidenceSource
} from "../releaseEvidence/types";

const sources = [
  "embedded",
  "cache",
  "fetched"
] as const satisfies readonly ReleaseEvidenceSource[];
const apps = ["chat", "work", "proxy", undefined] as const satisfies readonly (
  ClientApp | undefined
)[];

// Every failure category the SDK can report: its own named categories plus
// the sigstore corpus reason codes it passes through unchanged. The
// Record<string, ...> half admits those extra keys to the satisfies check.
const failureSources = {
  "bundle-fetch-failed": "fetched",
  "bundle-timeout": "fetched",
  "bundle-not-found": "fetched",
  "bundle-too-large": "fetched",
  "json-syntax-error": "fetched",
  "tlog-index-mismatch": "fetched",
  "statement-malformed": "fetched",
  "statement-unsupported": "fetched",
  "statement-environment-mismatch": "fetched",
  "statement-measurement-mismatch": undefined,
  "verifier-failed": "fetched",
  "tlog-unknown-log": "fetched",
  "timestamp-untrusted-authority": "fetched",
  "dsse-signature-invalid": "fetched",
  "checkpoint-origin-mismatch": "fetched"
} satisfies Record<ReleaseEvidenceFailureCategory, ReleaseEvidenceSource | undefined> &
  Record<string, ReleaseEvidenceSource | undefined>;

test("release verification headers match the wire fixture", async () => {
  const fixture = new URL(
    "../../../test/fixtures/release-verification-headers/ts.json",
    import.meta.url
  );
  // The formatter reads only outcome, source, category and refreshError;
  // the PCR and identity fields just satisfy the pass variant's type.
  const release = { environment: "development", pcr0: "00".repeat(48) } as const;
  const identity = {
    ...release,
    repository: "example/project",
    commit: "0".repeat(40),
    buildRunId: "1",
    buildRunAttempt: 1,
    logIndex: "0"
  };

  const headers: string[] = [];
  for (const source of sources) {
    for (const app of apps) {
      headers.push(
        formatReleaseVerificationReport({ ...release, outcome: "pass", source, identity }, app)
      );
    }
  }
  for (const [category, source] of Object.entries(failureSources)) {
    headers.push(
      formatReleaseVerificationReport({ ...release, outcome: "fail", category, source }, "work")
    );
  }
  const refreshFailure: ReleaseEvidenceResult = {
    ...release,
    outcome: "fail",
    source: "embedded",
    category: "tlog-unknown-log",
    refreshError: "trust-refresh-failed"
  };
  headers.push(formatReleaseVerificationReport(refreshFailure, "work"));

  const actual = { name: RELEASE_VERIFICATION_HEADER, headers };
  // Regenerate after an intentional format change with
  // UPDATE_RELEASE_VERIFICATION_HEADERS=1 (see sdk/README.md).
  if (process.env.UPDATE_RELEASE_VERIFICATION_HEADERS === "1") {
    await Bun.write(fixture, JSON.stringify(actual, null, 2) + "\n");
  }
  expect(actual).toEqual(await Bun.file(fixture).json());
});
