---
id: "002"
status: planned
depends_on: []
blockers: []
os: any
workload: heavy
---

# 002 — TypeScript SDK header latch and opt-in release-verification enforcement

## Outcome

`@mapleai/sdk` attaches `x-maple-release-verification` as an inner encrypted header on the first `/v2/request` sent after background release verification settles (once per session), and accepts `pcrConfig.requireReleaseVerification` (default `false`) to fail closed before session acceptance without legacy PCR0 fallback when enabled.

## Scope

Included:

- Per-session non-blocking `x-maple-release-verification` inner-header latch (`outcome`, `source`, `reason`, `sdk`, `app`; folding `refreshError === "trust-refresh-failed"` into `reason=trust-refresh-failed`, omitting any `refresh` key; stripping caller-supplied headers of the same name).
- `requireReleaseVerification?: boolean` on `PcrConfig` (official Maple policy only; rejected when combined with `staticAllowlist`).
- Enforcing handshake path: await Sigstore release verification before returning `TransportV2Client`; reject on any non-pass outcome with a typed error; skip legacy signed PCR0 history fallback while keeping Nitro attestation and loopback mock checks mandatory.
- Session-policy binding and persisted session version bump (`version: 2` -> `3` in `SerializedTransportV2Session` and `OAuthContinuation`) so pre-enforcement cached/restored sessions and OAuth continuations cannot bypass enforcement.

Out of scope:

- Do not flip `requireReleaseVerification` on in any app (`apps/` is ticket 004).
- Do not modify `ClientApp` (`sdk/src/lib/clientApp.ts` stays `"chat" | "proxy" | "work"`).
- Do not change default behavior for callers that omit `requireReleaseVerification` (stays report-only).

## Dependencies and decisions

None. Applies D-001, D-002, D-003, and D-004 in [decisions.md](../decisions.md) and [design.md](../design.md).

## Implementation plan

1. In `sdk/src/lib/pcr.ts`:
   - Add `requireReleaseVerification?: boolean` to `PcrConfig` (default `false`).
   - Update `snapshotPcrConfig` to validate that `requireReleaseVerification` is a boolean if provided, reject `requireReleaseVerification: true` combined with `staticAllowlist`, and include `requireReleaseVerification` in the canonical policy snapshot / policy key.
2. In `sdk/src/lib/releaseEvidence/` (e.g. a small `reportHeader.ts` helper and `observe.ts`):
   - Format `x-maple-release-verification` as `outcome=<pass|fail>; source=<embedded|fetched|cache|none>; reason=<none|category>; sdk=ts/<major.minor>; app=<chat|work|proxy|other>`:
     - On pass: `outcome=pass`, `source=result.source`, `reason=none`.
     - On fail: `outcome=fail`, `source=result.source ?? "none"`, `reason=result.refreshError === "trust-refresh-failed" ? "trust-refresh-failed" : result.category`.
     - Derive `sdk=ts/<major.minor>` from `sdk/package.json` version (e.g. `ts/4.4`).
     - Derive `app` from the configured `ClientApp` (`chat | work | proxy`, or `other` when omitted).
3. In `sdk/src/lib/transportV2/client.ts`, `session.ts`, `runtime.ts`, and `authRuntime.ts`:
   - In `TransportV2Client.establish`:
     - When `policy.requireReleaseVerification` is `true` (and not a loopback local development URL):
       - Skip the legacy signed PCR0 allowlist/history approval check as an acceptance gate while retaining full AWS Nitro attestation verification, freshness, and transcript binding.
       - Await the release-evidence verifier *before* returning the `TransportV2Client`; throw a typed error (exported from `sdk/src/lib/index.ts`) on any non-pass outcome (missing bundle, wrong key, missing Rekor v2 proof/checkpoint/RFC 3161 timestamp, measurement mismatch, timeout).
       - Pre-populate the session's one-shot report latch with the pass header so the first `/v2/request` emits it.
     - When `policy.requireReleaseVerification` is `false` (default):
       - Keep the existing legacy PCR0 check and fire-and-forget `observeWithoutWaiting` behavior.
       - When the background promise settles, store the formatted report string in the `TransportV2Client` instance's one-shot latch.
   - In `TransportV2Client.request` (before `sealRequest`):
     - Always strip any caller-provided `x-maple-release-verification` header (case-insensitive).
     - If the one-shot latch holds a settled report and has not yet been consumed for this session, atomically take it and append `{ name: "x-maple-release-verification", value }` to the logical headers.
     - If background verification has not settled yet, send immediately without waiting; the next request after settlement carries the header.
   - Bump `SerializedTransportV2Session` and `OAuthContinuation` `version` from `2` to `3` in `session.ts` and `runtime.ts` so stored version-2 sessions are rejected on restore.
4. Ensure `api.ts`, `platformApi.ts`, and `OpenSecretProvider` pass `clientApp` and `pcrConfig.requireReleaseVerification` cleanly through to `TransportV2Runtime` / `TransportV2Client`.
5. Add thorough offline tests in `sdk/src/lib/test/`:
   - Report-only mode: request sent before slow verification settles sends no header and does not block; the next request after verification settles sends the header once; a third request does not repeat it; caller-supplied `x-maple-release-verification` headers are stripped.
   - Failure formatting: `source=embedded` vs `source=fetched` vs `source=none`, `reason=trust-refresh-failed` when TUF refresh fails, no `refresh` key emitted, `sdk=ts/<major.minor>`, `app=other` when `clientApp` is unset.
   - Enforcement mode (`requireReleaseVerification: true`): valid Dev/Prod bundle passes even when the PCR0 is absent from legacy PCR0 allowlists; wrong-key, missing inclusion proof/checkpoint/timestamp, tampered PCR, and fetch failures block session establishment before returning a client; `staticAllowlist` + `requireReleaseVerification: true` fails closed; loopback local dev URL retains mock behavior; version-2 serialized sessions and OAuth continuations are rejected; policy mismatch between report-only and enforcing continuations is rejected.

## Acceptance criteria

- [ ] `pcrConfig.requireReleaseVerification` defaults to `false` (report-only) and combining `requireReleaseVerification: true` with `staticAllowlist` throws at config snapshot time.
- [ ] In report-only mode, `/v2/request` never blocks on background verification, attaches `x-maple-release-verification` on the first `/v2/request` sent after verification settles, sends it at most once per session, and strips caller-supplied headers of that name.
- [ ] `x-maple-release-verification` uses the five keys `outcome`, `source`, `reason`, `sdk`, `app` (no `refresh` key), folding `trust-refresh-failed` into `reason`.
- [ ] In enforcing mode (`requireReleaseVerification: true`), invalid or missing Sigstore evidence blocks session establishment before keys are used, valid Sigstore evidence succeeds without requiring legacy signed PCR0 history, and version-2 persisted sessions / OAuth continuations are rejected.
- [ ] `sdk/src/lib/clientApp.ts` is untouched and normal SDK test suites remain 100% offline.
- [ ] `bun run format:check`, `bun run build`, full SDK unit suite, and packed-package checks pass.

## Validation plan

Run inside `nix develop --offline --no-update-lock-file ./sdk` (from `sdk/`):

```sh
bun run format:check
bun run build
bun test --timeout 30000 src/lib/test
```

Also verify packed exports/evidence via `bun pm pack` + `scripts/ci/check-sdk-packed-release-evidence.py` and `scripts/ci/check-sdk-package-consumers.py` (or `scripts/ci/build-sdk-publish.sh npm`).

## Results

Not started.
