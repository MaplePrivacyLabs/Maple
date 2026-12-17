# Sigstore Rollout and Opt-In Enforcement Decisions

Significant accepted choices for [sigstore-rollout](design.md).

## D-001 — Inner encrypted `x-maple-release-verification` header logged via `opensecret.transport_v2.diagnostics`

Accepted: 2026-12-17

**Choice:** Send `x-maple-release-verification` as an inner encrypted logical header inside `/v2/request`, strip it at the OpenSecret Transport V2 gateway, enforce a monotonic one-way `AtomicBool` per `Session` (once per `SessionId`, never reset to `false`), and emit bounded allowlisted 60-second aggregates under `opensecret.transport_v2.diagnostics` to CloudWatch.

**Why:** Maple's Cloudflare plans (Pro/Free) do not support custom request-header logging in GraphQL or Enterprise Logpush, and Maple ships no third-party analytics SDKs. OpenSecret's existing bounded diagnostics pipeline already goes to CloudWatch, keeps reports encrypted on the wire, avoids extra browser CORS preflights, and lets the enclave deduplicate by `SessionId`.

**Tradeoff:** Requires deploying an updated OpenSecret EIF before CloudWatch starts seeing header aggregates; Cloudflare GraphQL remains available immediately for `attestations*.maple.ai` fetch counts and `/v3/session` handshake denominators.

## D-002 — Latch the header onto the first `/v2/request` sent after background verification settles

Accepted: 2026-12-17

**Choice:** Keep report-only verification non-blocking after `/v3/session`, and attach `x-maple-release-verification` to the first `/v2/request` sent *after* verification settles (once per session), rather than trying to attach only to the very first `/v2/request`.

**Why:** The first `/v2/request` usually fires before an R2 download (`source=fetched`), TUF refresh, or timeout finishes. Attaching only to the first request would systematically drop fetched-bundle and failure cases — the exact cases operators need to see.

**Tradeoff:** Very short sessions that send only one request before a slow network fetch completes will not report a header.

## D-003 — Five header fields only; fold `trust-refresh-failed` into `reason` and leave `ClientApp` unchanged

Accepted: 2026-12-17

**Choice:** Keep `x-maple-release-verification` to five keys (`outcome`, `source`, `reason`, `sdk`, `app`). Omit a separate `refresh` key by reporting `reason=trust-refresh-failed` when a TUF refresh fails, bucket `sdk` to `major.minor` (`ts/4.4`, `rust/5.1`), and leave `ClientApp` (`chat | proxy | work`) untouched (mapping unset/unknown apps to `other`).

**Why:** A three-value `refresh` key adds noise and cardinality without earning its place, and `ClientApp` feeds OpenSecret's SQS usage-attribution payload (`services/opensecret/src/sqs.rs`), which should not be churned for temporary rollout diagnostics.

**Tradeoff:** When both bundle verification and TUF refresh fail on the same attempt, CloudWatch sees `reason=trust-refresh-failed` rather than the underlying root-curable error code; `apps/maple-auth` reports `app=other` until `ClientApp` or npm publication is updated separately.

## D-004 — Opt-in per-instance enforcement flag defaulting to report-only during rollout, enabled on Dev targets first

Accepted: 2026-12-17

**Choice:** Add an explicit per-instance boolean (`requireReleaseVerification` on TypeScript `PcrConfig`, `with_require_release_verification(bool)` on Rust `OpenSecretClient`), defaulting to `false` during staged rollout, rejected when paired with `staticAllowlist`, and enabled for Development builds across in-tree first-party apps (`maple-research`, `maple-agent`, `proxy`). When enabled, Sigstore verification runs before session acceptance with no legacy signed-PCR0 fallback, and pre-enforcement TypeScript serialized sessions are invalidated.

**Why:** Research web, desktop, and mobile share one TypeScript SDK, so per-target staged rollout (Dev -> Production web -> desktop/proxy -> mobile) needs an explicit per-instance toggle at each app's config builder. Defaulting to report-only keeps Production builds safe while shipping from `master`.

**Tradeoff:** Requires a follow-up cleanup once Production enforcement completes to flip the SDK default to fail-closed and remove the opt-out on official policies.

## D-005 — Retire `docs/designs/sigstore-rollout/` before opening the pull request

Accepted: 2026-12-17

**Choice:** Hamster retires the entire `docs/designs/sigstore-rollout/` directory in its final commit before opening the PR against `MaplePrivacyLabs/Maple`.

**Why:** `Maple` is a public repository; lasting OpenSecret diagnostic contracts belong in `services/opensecret/docs/transport-v2-diagnostics.md` rather than keeping temporary rollout planning docs in tree.

**Tradeoff:** The planning narrative lives in git history rather than a permanent file under `docs/designs/`.
