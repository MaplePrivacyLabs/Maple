# Sigstore Release Verification Rollout and Opt-In Enforcement

Build bounded enclave observability for Sigstore release verification and add an opt-in per-instance enforcement gate to both SDKs, then enable enforcement on Development targets while Production stays report-only.

Status: accepted direction for implementation; retire this entire `docs/designs/sigstore-rollout/` directory in the final commit before opening the pull request so internal planning files do not land in the public repository. The lasting contract for OpenSecret's diagnostic fields lives in `services/opensecret/docs/transport-v2-diagnostics.md`.

## The problem

Both SDKs already verify Sigstore enclave release bundles in report-only mode and log results locally. Local logs confirm the happy path during manual testing, but Maple ships no third-party telemetry or crash-reporting SDKs, so operators cannot see whether real Production clients across browsers, desktop, and mobile verify bundles cleanly before turning enforcement on.

At the same time, Research web, Research desktop, and Research mobile share the same in-tree TypeScript SDK. A single SDK-wide `environment == development` switch is enough to protect Production during Dev testing, but it cannot roll Production enforcement out one platform at a time (web first for fast rollback, then desktop and proxy, then mobile last).

## What using it looks like

During rollout, a report-only SDK verifies the enclave's Sigstore bundle in the background after `POST /v3/session` just as today. Once that background check settles, the SDK latches a compact inner header onto the next `POST /v2/request` sent on that session:

```text
x-maple-release-verification: outcome=pass; source=embedded; sdk=ts/4.4; app=chat
```

Or on a failure:

```text
x-maple-release-verification: outcome=fail; source=fetched; reason=bundle-fetch-failed; sdk=rust/5.1; app=work
```

OpenSecret decrypts the logical request, strips `x-maple-release-verification` before inner routing, records at most one report for that `SessionId`, maps every value through a fixed allowlist, and flushes bounded 60-second aggregate counts to CloudWatch under `opensecret.transport_v2.diagnostics`.

When an app target is ready to enforce, its config builder passes one boolean on its SDK configuration (pseudocode):

```ts
// TypeScript (apps/maple-research/frontend/src/config/openSecretClientConfig.ts)
pcrConfig: {
  environment,
  requireReleaseVerification: environment === "development",
}
```

```rust
// Rust (apps/maple-agent, apps/maple-research src-tauri, proxy)
OpenSecretClient::new_with_release_verifier(api_url, release_verifier)?
    .with_require_release_verification(pcr0_environment == Pcr0Environment::Development)?
```

When `requireReleaseVerification` is `true`, session establishment awaits Sigstore verification before returning usable session keys. A missing or invalid bundle blocks the session with no fallback to the legacy signed PCR0 history.

## Boundaries and trust

- **What this leaves out:** Production enforcement stays off (report-only) in this feature; flipping Production targets happens later after CloudWatch aggregates look clean. `apps/maple-auth` pins `@mapleai/sdk` from npm and is out of scope until an npm release is published. `ClientApp` (`services/opensecret/src/client_app.rs` and `sdk/src/lib/clientApp.ts`) stays unchanged (`chat | proxy | work`) so SQS usage-attribution schemas are untouched. No unsigned server flag or remote kill switch may disable enforcement. No new user-facing verification UI is added.
- **Who writes inputs and who it holds up against:**
  - `x-maple-release-verification` is **client-supplied, untrusted telemetry** inside an authenticated Transport V2 session. OpenSecret must never trust it for authorization, routing, or billing; must strip it before inner handlers see it; must collapse every unrecognized field or value into fixed allowlisted tokens (`other`) so attackers cannot blow up CloudWatch cardinality or inject log lines; and must enforce a one-way once-per-session latch (`AtomicBool` that transitions only `false -> true`) so a single session cannot flood or double-count aggregates.
  - Release bundles, approval keys, and Sigstore trusted roots remain under the existing untrusted-network threat model: an enforcing SDK defends against a compromised or misconfigured enclave/host trying to serve an unapproved EIF or replay a pre-enforcement cached session or OAuth continuation.
  - Local loopback development servers (`http://127.0.0.1` / `localhost`) keep their existing mock attestation boundary, and `staticAllowlist` remains the explicit path for non-Maple custom enclaves (combining `requireReleaseVerification: true` with `staticAllowlist` fails closed at configuration time).

## Current behavior

- `services/opensecret/src/transport_v2/diagnostics.rs` emits bounded `opensecret.transport_v2.diagnostics` per-request and 60-second aggregate events (`kind=aggregate`) using fixed enum tables and zero user/session identifiers.
- `services/opensecret/src/transport_v2/session.rs` holds `Session` (keys, expiry, replay registry) and `AdmittedRequest`.
- `sdk/src/lib/transportV2/client.ts` runs `observeWithoutWaiting(observer, observation)` after `/v3/session` succeeds and serializes sessions with `version: 2` (`sdk/src/lib/transportV2/session.ts` and `runtime.ts`).
- `sdk/rust/src/transport_v2/client.rs` calls `self.observe_authenticated_document(document)` in a background task after `/v3/session` succeeds; `OpenSecretClient` constructs clients via `new*` methods and attaches `x-maple-client-app` inside logical request headers.
- Every in-tree consumer already resolves `VITE_OPEN_SECRET_PCR_ENVIRONMENT` / `Pcr0Environment` outside the SDK (`apps/maple-research/frontend/src/config/openSecretClientConfig.ts`, `apps/maple-research/frontend/src-tauri/src/native_oauth.rs`, `apps/maple-agent/app/src/backend/{local.rs,deletion.rs}`, `apps/maple-agent/crates/maple-agent/src/maple_api.rs`, `proxy/src/proxy.rs`).

## The approach

### 1. Enclave bounded diagnostics (`services/opensecret/`)

- Add `release_verification_recorded: AtomicBool` (initialized `false`) to `Session` in `services/opensecret/src/transport_v2/session.rs` with a single one-way method `claim_release_verification_report(&self) -> bool` using `swap(true, Ordering::AcqRel)` so it can never return to `false`.
- In `services/opensecret/src/transport_v2/gateway.rs`, after decoding the decrypted logical request and before handing headers to the inner router, extract and strip all `x-maple-release-verification` headers (case-insensitive). If exactly one value is present and `claim_release_verification_report()` returns `true`, parse its semicolon-separated `key=value` pairs into fixed allowlisted enums and record it in `Diagnostics`. Duplicate headers or invalid bytes still get stripped; if multiple headers are sent, treat the value as malformed (`outcome=other`) or omit rather than trusting an arbitrary copy, while still consuming the session's one-shot latch only when a header was actually present.
- Fixed header fields (five keys, no `refresh` key):
  - `outcome`: `pass | fail | other`
  - `source`: `embedded | fetched | cache | none | other` (Rust maps `Remote` to `fetched` and `Unavailable` to `none` on the wire so both SDKs emit identical strings)
  - `reason`: `none` on pass; on fail, `trust-refresh-failed` if a trust-root refresh was attempted and failed, otherwise the allowlisted SDK failure category (`bundle-fetch-failed`, `bundle-timeout`, `bundle-not-found`, `bundle-too-large`, `observation-timeout`, `json-syntax-error`, `tlog-index-mismatch`, `tlog-unknown-log`, `timestamp-untrusted-authority`, `dsse-signature-invalid`, `checkpoint-origin-mismatch`, `statement-malformed`, `statement-unsupported`, `statement-environment-mismatch`, `statement-measurement-mismatch`, `verifier-failed`, plus any other corpus reason mapped to `other`)
  - `sdk`: `ts/<major.minor>` or `rust/<major.minor>` where `<major.minor>` matches up to 3 ASCII digits on each side (bounded set in diagnostics, or collapsed to `ts/other` / `rust/other` / `other` when malformed — cap total distinct `sdk` labels in memory to a small constant such as 32 with overflow collapsing to `other`)
  - `app`: `chat | work | proxy | other` (matching `ClientApp` without modifying `client_app.rs` or SQS schemas)
- Emit bounded 60-second aggregates under `opensecret.transport_v2.diagnostics` (`kind=release_verification_aggregate`) alongside the existing maintenance flush, and document the fields and CloudWatch Logs Insights query in `services/opensecret/docs/transport-v2-diagnostics.md`.

### 2. SDK non-blocking header latch (`sdk/` and `sdk/rust/`)

- Keep report-only observation fire-and-forget after `/v3/session`.
- Give each live session a one-shot report latch holding the settled formatted `x-maple-release-verification` string once verification finishes.
- When building logical headers for a `/v2/request`:
  - Strip any caller-supplied `x-maple-release-verification` header (just like `x-maple-client-app`).
  - If verification has already settled and this session has not yet emitted its report, take the latched string and attach `x-maple-release-verification`.
  - If verification is still running, send the request immediately without waiting; the next request after verification settles will carry the report.
- When a session is established with enforcement enabled (`requireReleaseVerification: true`), verification finishes *before* the session is returned, so the very first `/v2/request` on that session carries `outcome=pass; source=...`.
- On failure with `refreshError === "trust-refresh-failed"` (TS) or `refresh_error == Some("trust-refresh-failed")` (Rust), fold `reason=trust-refresh-failed` into `reason` instead of emitting a separate `refresh` field.
- Format `sdk` from the package's compile-time version (`major.minor`, e.g., `ts/4.4` from `sdk/package.json` and `rust/5.1` from `CARGO_PKG_VERSION`).

### 3. Opt-in per-instance enforcement (`sdk/` and `sdk/rust/`)

- **TypeScript (`sdk/`):**
  - Add `requireReleaseVerification?: boolean` (default `false`) to `PcrConfig` (official policy only; `snapshotPcrConfig` rejects `requireReleaseVerification: true` combined with `staticAllowlist`).
  - When `requireReleaseVerification` is `true`, `TransportV2Client.establish` awaits the release-evidence verification after Nitro attestation and transcript verification succeed, before returning the `TransportV2Client`. Any non-pass outcome throws a typed error (no fallback to the legacy signed PCR0 allowlist/history for acceptance, while keeping Nitro attestation and loopback mock boundaries intact).
  - Wait on legacy PCR0 validation behavior when enforcing: when `requireReleaseVerification` is `true`, do not require the enclave's PCR0 to appear in the legacy embedded/GitHub-raw signed PCR0 history — Sigstore release verification is the approval gate, while full Nitro COSE/cert-chain/freshness/transcript checks remain mandatory.
  - Include `requireReleaseVerification` in the canonical `pcr_policy` key and bump persisted `SerializedTransportV2Session` / `OAuthContinuation` version from `2` to `3` so any pre-enforcement session stored in `sessionStorage` is rejected and re-established under the enforcing policy.
- **Rust (`sdk/rust/`):**
  - Add `with_require_release_verification(self, require: bool) -> crate::Result<Self>` on `OpenSecretClient` (and plumbing into `TransportV2Client`), defaulting to `false`. Reject `require == true` when the client uses `Pcr0TrustPolicy::from_static_allowlist` with `Error::Configuration`.
  - When `require` is `true`, `establish_session` awaits `verifier.observe(&document)` before returning `TransportV2Session`; any `Rejected` outcome or non-`tlog_verified` result fails closed with a dedicated `TransportV2Error` / `Error` variant (and skips the legacy signed PCR0 history gate while keeping full Nitro attestation and loopback mock checks mandatory).

### 4. Dev target flips (`apps/maple-research`, `apps/maple-agent`, `proxy`)

- Flip enforcement on for Development builds only in each in-tree app's config builder:
  - `apps/maple-research/frontend/src/config/openSecretClientConfig.ts`: set `requireReleaseVerification: environment === "development"`.
  - `apps/maple-research/frontend/src-tauri/src/native_oauth.rs`: call `.with_require_release_verification(pcr0_env == Pcr0Environment::Development)?`.
  - `apps/maple-agent/app/src/backend/local.rs`, `deletion.rs`, and `apps/maple-agent/crates/maple-agent/src/maple_api.rs`: call `.with_require_release_verification(release_verifier.environment() == Pcr0Environment::Development)?`.
  - `proxy/src/proxy.rs`: call `.with_require_release_verification(pcr0_environment == Pcr0Environment::Development)?`.
- Production builds stay report-only everywhere (`false`).

## Tradeoffs

- **Inner encrypted header + CloudWatch instead of outer HTTP header + Cloudflare:** Maple's Cloudflare plans (Pro/Free) do not expose custom request headers in GraphQL or Enterprise Logpush. Using OpenSecret's existing `opensecret.transport_v2.diagnostics` costs one enclave release to start collecting, but gives encrypted transit, zero extra CORS preflights, once-per-`SessionId` deduplication, and bounded allowlisted cardinality in CloudWatch. See D-001.
- **Latching onto the first `/v2/request` after settlement:** A single-request session whose only request fires before an R2 download finishes will not emit a header. Blocking `/v2/request` in report-only mode would add latency to every uncached session, which defeats report-only's zero-impact promise. See D-002.
- **Dropping the `refresh` key and folding `trust-refresh-failed` into `reason`:** Keeps the header compact (5 keys) and avoids a low-signal field that is `none` on almost every request, at the small cost of masking the underlying root-curable error code when TUF refresh itself also fails. See D-003.
- **Temporary per-instance boolean during rollout:** Lets web, desktop, proxy, and mobile flip on independently even when sharing one SDK, at the cost of a follow-up cleanup PR after Production rollout to flip defaults to fail-closed and remove the opt-out for official policies. See D-004.

## Open questions

None blocking implementation. Production target flips, `apps/maple-auth` (after publishing `@mapleai/sdk` to npm), and removing the temporary report-only default for official policies are deliberate follow-up work once CloudWatch aggregates confirm clean Production behavior.

## Supporting documents

- [Decision log](decisions.md)
- `services/opensecret/docs/transport-v2-diagnostics.md`
- `services/opensecret/docs/release-statements.md`
