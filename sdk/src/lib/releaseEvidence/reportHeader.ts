/*
 * The `x-maple-release-verification` report a session sends once, inside its
 * encrypted logical headers, so OpenSecret can count release verification
 * outcomes across clients. It is telemetry: OpenSecret never trusts it, and
 * it carries no measurement, identity or session data.
 */
import { version as packageVersion } from "../../../package.json";
import type { ReportedPlatform } from "../clientPlatform";
import type { ReleaseEvidenceResult } from "./types";

export const RELEASE_VERIFICATION_HEADER = "x-maple-release-verification";

const REPORTED_APPS = new Set(["chat", "proxy", "work"]);
const UNKNOWN_APP = "other";

// Major and minor only: patch releases would add cardinality and no signal.
const [SDK_MAJOR, SDK_MINOR] = packageVersion.split(".");
export const SDK_LABEL = `ts/${SDK_MAJOR}.${SDK_MINOR}`;

/**
 * Formats the report for a settled verification.
 *
 * `outcome` is `pass` or `fallback`, never `fail`: a session that fails
 * both checks never opens, and an enforcing session that fails rejects
 * without reporting, so a failed result here is one the signed PCR0 gate
 * accepted anyway. `reason` names the Sigstore failure that caused the
 * fallback.
 *
 * `app` is the request's own `x-maple-client-app` value, so a caller cannot
 * report an application the SDK does not know; anything else reports as
 * `other`. `platform` is the bucket resolved when the SDK was configured;
 * the `User-Agent` it may have come from never leaves the SDK.
 */
export function formatReleaseVerificationReport(
  result: ReleaseEvidenceResult,
  app: string | undefined,
  platform: ReportedPlatform
): string {
  const reportedApp = app !== undefined && REPORTED_APPS.has(app) ? app : UNKNOWN_APP;
  // Absent on failures that stopped before a bundle was looked up.
  const source = result.source ?? "none";
  const outcome = result.outcome === "pass" ? "pass" : "fallback";

  let reason = "none";
  if (result.outcome === "fail") {
    // Folding this into `reason` saves the header a key; the local log
    // still records the category and the refresh error separately.
    const refreshFailed = result.refreshError === "trust-refresh-failed";
    reason = refreshFailed ? "trust-refresh-failed" : result.category;
  }

  return [
    `outcome=${outcome}`,
    `source=${source}`,
    `reason=${reason}`,
    `sdk=${SDK_LABEL}`,
    `app=${reportedApp}`,
    `platform=${platform}`
  ].join("; ");
}
