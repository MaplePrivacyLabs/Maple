import { expect, test } from "bun:test";
import type { ClientApp } from "../clientApp";
import { resolveReportedPlatform, type ClientPlatform } from "../clientPlatform";
import {
  formatReleaseVerificationReport,
  RELEASE_VERIFICATION_HEADER
} from "../releaseEvidence/reportHeader";
import type {
  ReleaseEvidenceFailureCategory,
  ReleaseEvidenceResult,
  ReleaseEvidenceSource
} from "../releaseEvidence/types";
import { SAMPLE_USER_AGENTS } from "./fixtures/userAgents";

const sources = [
  "embedded",
  "cache",
  "fetched"
] as const satisfies readonly ReleaseEvidenceSource[];
const apps = ["chat", "work", "proxy", undefined] as const satisfies readonly (
  ClientApp | undefined
)[];

// The OpenSecret wire test counts each header once, so every case below has
// to produce a distinct header. Research always sends a hint; hosted Auth and
// other consumers send none and leave `app` unset.
const platformCases: readonly {
  clientPlatform: ClientPlatform | undefined;
  userAgent: string | undefined;
  app: ClientApp | undefined;
}[] = [
  { clientPlatform: "desktop", userAgent: undefined, app: "chat" },
  { clientPlatform: "ios", userAgent: undefined, app: "chat" },
  { clientPlatform: "android", userAgent: undefined, app: "chat" },
  { clientPlatform: "web", userAgent: SAMPLE_USER_AGENTS.macSafari, app: "chat" },
  { clientPlatform: undefined, userAgent: SAMPLE_USER_AGENTS.desktopChrome, app: undefined },
  { clientPlatform: undefined, userAgent: SAMPLE_USER_AGENTS.desktopFirefox, app: undefined },
  { clientPlatform: undefined, userAgent: SAMPLE_USER_AGENTS.iosChrome, app: undefined }
];
// The source, app and failure-category cases run as a client whose
// User-Agent matches nothing, so they do not multiply with the cases above.
const BASELINE_PLATFORM = resolveReportedPlatform(undefined, SAMPLE_USER_AGENTS.unmatched);

// Every value the gateway accepts, including the Rust SDK's.
const PLATFORM_FIELD =
  /; platform=(web-chromium|web-safari|web-firefox|desktop|ios|android|rust|other)$/;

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
        formatReleaseVerificationReport(
          { ...release, outcome: "pass", source, identity },
          app,
          BASELINE_PLATFORM
        )
      );
    }
  }
  for (const [category, source] of Object.entries(failureSources)) {
    headers.push(
      formatReleaseVerificationReport(
        { ...release, outcome: "fail", category, source },
        "work",
        BASELINE_PLATFORM
      )
    );
  }
  const refreshFailure: ReleaseEvidenceResult = {
    ...release,
    outcome: "fail",
    source: "embedded",
    category: "tlog-unknown-log",
    refreshError: "trust-refresh-failed"
  };
  headers.push(formatReleaseVerificationReport(refreshFailure, "work", BASELINE_PLATFORM));

  const pass: ReleaseEvidenceResult = { ...release, outcome: "pass", source: "embedded", identity };
  const failure: ReleaseEvidenceResult = {
    ...release,
    outcome: "fail",
    source: "fetched",
    category: "bundle-not-found"
  };
  for (const { clientPlatform, userAgent, app } of platformCases) {
    const platform = resolveReportedPlatform(clientPlatform, userAgent);
    headers.push(formatReleaseVerificationReport(pass, app, platform));
    headers.push(formatReleaseVerificationReport(failure, app, platform));
  }

  expect(new Set(headers).size).toBe(headers.length);

  // `fail` is never reported: a session that fails both checks never opens,
  // and an enforcing failure rejects without a session.
  const outcomes = new Set(headers.map((header) => header.split(";", 1)[0]));
  expect(outcomes).toEqual(new Set(["outcome=pass", "outcome=fallback"]));
  for (const header of headers) {
    expect(header).toMatch(PLATFORM_FIELD);
  }

  const actual = { name: RELEASE_VERIFICATION_HEADER, headers };
  // Regenerate after an intentional format change with
  // UPDATE_RELEASE_VERIFICATION_HEADERS=1 (see sdk/README.md).
  if (process.env.UPDATE_RELEASE_VERIFICATION_HEADERS === "1") {
    await Bun.write(fixture, JSON.stringify(actual, null, 2) + "\n");
  }
  expect(actual).toEqual(await Bun.file(fixture).json());
});
