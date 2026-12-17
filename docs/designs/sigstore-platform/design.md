# Sigstore fallback and platform field

Make the Sigstore release check the first thing every official client tries, with the existing legacy PCR0 check as its fallback. Report which way each session went, and from which kind of client, in the `x-maple-release-verification` report.

Status: accepted direction, December 17, 2026. This builds on the `sigstore-rollout` feature (Maple PR #1903, branch `feat/sigstore-rollout`) and ships inside that PR rather than as a follow-up. It replaces this feature's original platform-only scope; the platform field is still part of it.

## The problem

`sigstore-rollout` gave both SDKs two modes:

- **Report-only** (the default): the legacy PCR0 check decides, and the Sigstore check runs in the background and only reports.
- **Enforced** (`requireReleaseVerification: true`): the legacy check is skipped, and a Sigstore failure blocks the session.

Dev targets in Research, Maple Work, the proxy and Research's native OAuth turn enforcement on.

That's a hard cutoff. A bug in the new verifier, a bad bundle, or a trust-refresh outage locks users out, and report-only never makes clients depend on the new path at all. The team wants clients relying on Sigstore now, with the proven legacy check as a safety net, and per-target enforcement later once the counts are clean.

Separately, the report lost `User-Agent` when it moved off Cloudflare edge logs, so a row that says `app=chat` mixes Research in Chrome, Safari and Firefox, the Tauri desktop app, and the iOS and Android web views. The mobile enforcement step needs per-platform history.

## What using it looks like

A Research build on an iPhone whose Sigstore check passes reports:

```text
outcome=pass; source=embedded; reason=none; sdk=ts/4.4; app=chat; platform=ios
```

The same build talking to an enclave whose bundle is missing from the host still connects. The legacy check approved it, and it reports:

```text
outcome=fallback; source=none; reason=bundle-fetch-failed; sdk=ts/4.4; app=chat; platform=ios
```

An enclave neither check approves gets no session, exactly as today. In CloudWatch, an operator breaks `outcome` down by `app` and `platform` and watches for unexplained `fallback` rows before turning a target's fallback off.

## Boundaries and trust

- **While fallback is on, a client is exactly as safe as today, and no safer.** Anyone who can make the Sigstore check fail, for example by blocking the bundle host or serving a bad bundle, gets judged by the legacy check. That's accepted on purpose for the rollout. Don't add defenses against that downgrade; turning the fallback off per target is the fix, and it's out of scope here.
- **The legacy check is trusted as it is today.** This feature doesn't change how it works or what it accepts.
- **The report is self-reported telemetry.** OpenSecret never acts on it. A client can lie about its outcome or platform, and the only cost is a wrong count. The gateway's job is to keep values bounded: allowlists, collapsing to `other`, and the existing once-per-session latch. Proving where a client really runs, or hardening against spoofed reports, is out of scope.
- **The report carries no identifiers.** No OS or browser versions and no raw `User-Agent`. Only one of a fixed set of values leaves the client for each field.
- **Enforcement stays client-side.** Nothing a server sends can turn the fallback on or off.

Out of scope:

- turning the fallback off for any target, including Dev;
- the session-policy version bump, which belongs to that later enforcement step;
- host app semver, and per-OS values for Rust;
- hosted Auth, which pins a published SDK and picks this up on its next SDK upgrade.

## Current behavior

On `feat/sigstore-rollout`:

- **TypeScript SDK**, in `sdk/src/lib/transportV2/client.ts`:
  - `authenticateTransportV3AttestationDocumentWithDependencies` runs the legacy check, `requireTrustedPcr0`, before key exchange in report-only mode. It skips that check when `pcrConfig.requireReleaseVerification` is set.
  - After key exchange, an enforcing session waits in `requireReleaseVerificationPass`, bounded by the 30-second establishment deadline.
  - A report-only session returns at once and latches its report onto the first request sent after the background check settles.
- **Rust SDK**, in `sdk/rust/src/transport_v2/client.rs`, has the same shape:
  - `verify_attested_pcr0` is the legacy check, skipped when `require_release_verification` is set.
  - `verify_release_now` is the enforcing wait.
  - `observe_authenticated_document` is the report-only background path.
- **Report formatters** write five fields today, with `outcome=pass|fail`:
  - TypeScript: `formatReleaseVerificationReport` in `sdk/src/lib/releaseEvidence/reportHeader.ts`;
  - Rust: `format_release_verification_header` in `sdk/rust/src/release_verification/mod.rs`.
- **Wire fixtures:** each SDK checks its real formatter's output against a checked-in fixture, `sdk/test/fixtures/release-verification-headers/ts.json` and `sdk/rust/tests/fixtures/release-verification-headers.json`. Regenerate them with `UPDATE_RELEASE_VERIFICATION_HEADERS=1`.
- **Gateway:** `services/opensecret/src/transport_v2/diagnostics.rs` parses the report through allowlists, with `ReleaseVerificationOutcome` covering `Pass`, `Fail` and `Other`. It emits `kind="release_verification_aggregate"` lines every 60 seconds.
  - `services/opensecret/src/transport_v2/release_verification_wire_tests.rs` drives every fixture header through the real gateway.
  - `services/opensecret/docs/transport-v2-diagnostics.md` documents the fields and queries.
- **App wiring** from commit `ad9e81a84` turns enforcement on when a target is built for Development:
  - Research: `openSecretClientConfig()` in `apps/maple-research/frontend/src/config/openSecretClientConfig.ts`, plus `apps/maple-research/frontend/src-tauri/src/native_oauth.rs`;
  - Maple Work: `apps/maple-agent/crates/maple-agent/src/maple_api.rs`, `apps/maple-agent/app/src/backend/local.rs` and `apps/maple-agent/app/src/backend/deletion.rs`;
  - the proxy: `proxy/src/proxy.rs`.

On this branch, `feat/sigstore-platform`, ticket 002 has already made the Rust report end in `; platform=rust`. Ticket 001's TypeScript platform work is built and waiting on QA.

## The approach

### Three outcomes, two modes

`requireReleaseVerification` (TypeScript) and `with_require_release_verification` (Rust) keep their names and their meaning: `true` is enforced. What changes is `false`, the default, which goes from report-only to **fallback**. Report-only goes away for official policies. Static-allowlist policies still skip Maple release verification entirely, as today.

In fallback mode, during session establishment:

1. Authenticate the Nitro document as today.
2. After key exchange, run the Sigstore check and wait for it, inside the existing establishment deadline.
3. If it passes, the session proceeds. The legacy check isn't run.
4. If it fails, run the legacy check. If that passes, the session proceeds and reports `outcome=fallback`, with `reason` naming the Sigstore failure. If it fails too, establishment fails with the legacy check's error, as report-only does today.

Run the two checks one after the other, not in parallel. Fallbacks should be rare, so their extra latency doesn't matter. The Sigstore path is already bounded: about 5 seconds for a bundle fetch and 4 for a trust refresh, well inside the 30-second deadline. If the deadline passes while Sigstore is still running, establishment times out, as enforced mode does today. Don't add a separate Sigstore timer.

Enforced mode behaves as it does today. A Sigstore failure blocks the session and nothing is reported.

Because every reporting session now settles its check before the session is returned, the report always goes on the session's **first** request. The report-only background path and its latch-after-settle logic are deleted from both SDKs.

A sanitized local log line still records each outcome, as report-only did.

### The report

`outcome` is now `pass` or `fallback`. A failed Sigstore check in fallback mode reports `fallback`, and a session that fails both checks never opens, so `fail` is never sent. The header hasn't shipped in any release, so there's no older client to stay compatible with. The gateway simply stops accepting `fail`, and anything outside the allowlist counts as `other`.

The report gains a sixth field, `platform`, with one of:

| Value | Meaning |
| --- | --- |
| `web-chromium` | A browser on the Blink engine: Chrome, Edge, Brave, Opera and similar, outside iOS. |
| `web-safari` | A WebKit browser: Safari on macOS, iPadOS and iOS, plus every iOS browser, since all of them run WebKit there. |
| `web-firefox` | Firefox on Gecko, outside iOS. |
| `desktop` | The Tauri desktop app. |
| `ios` | The Tauri iOS app (WKWebView). |
| `android` | The Tauri Android app (Android WebView). |
| `rust` | Any client of the Rust SDK. |
| `other` | Anything else, including a report without the key. |

The web buckets group browsers by engine rather than brand, because the engine decides WebCrypto behavior and whether the `@noble/curves` Ed25519 fallback runs.

**TypeScript SDK.** `OpenSecretProvider` gains an optional `clientPlatform` prop, `"web" | "desktop" | "ios" | "android"`, next to `clientApp`. An invalid value from JavaScript throws at setup. The value is resolved once, at configuration:

- `desktop`, `ios` and `android` report as given.
- `web`, or no hint, maps `navigator.userAgent` to a bucket in this order:
  1. `CriOS/`, `FxiOS/` or `EdgiOS/` maps to `web-safari`.
  2. `Firefox/` maps to `web-firefox`.
  3. `Chrome/` or `Chromium/` maps to `web-chromium`.
  4. `AppleWebKit/` together with `Safari/` maps to `web-safari`.
  5. Anything else, including no `navigator`, maps to `other`.

Only the bucket leaves the SDK. Research sets the hint from `apps/maple-research/frontend/src/utils/platform.ts`.

**Rust SDK.** Always reports `platform=rust`. `app` already separates Maple Work, the proxy and Research native.

### App wiring

Every target runs in fallback mode. Each place `ad9e81a84` computed `environment == Development` now passes `false`, with a short comment that fallback comes first for every target and each target turns enforcement on separately later. Keep the plumbing, so that later step is a one-line change.

### Gateway and docs

OpenSecret's outcome allowlist becomes `pass` and `fallback`. It also parses `platform` through the same `FieldSlot` path as the other fields, so a missing, unknown or duplicate value becomes `other`. The aggregation key and the emitted row gain `platform`.

`services/opensecret/docs/transport-v2-diagnostics.md` is the lasting contract. It documents:

- the two outcomes and what `fallback` means;
- the platform field and its allowlist;
- a Logs Insights query broken down by `app` and `platform`;
- the rule that a target is ready to enforce when its rows show no unexplained `fallback`.

The note `sigstore-rollout` added on the limits of the counts changes too. The once-per-session report now always rides the first request, and enforcing clients report passes only.

### Fixtures and the wire contract

Each SDK regenerates its fixture from its real formatter. The TypeScript fixture covers each platform hint, one real `User-Agent` per web bucket and one unmatched string. Both fixtures cover `pass` and `fallback`. The OpenSecret wire test checks that each fixture header's `outcome` and `platform` survive the real gateway exactly.

## Tradeoffs

- **Fallback instead of a hard cutoff.** Clients depend on Sigstore now and Production results show up in the counts, but the security guarantees only arrive when a target turns its fallback off. See D-004.
- **Reuse the `false` setting instead of a new mode option.** No API change, and the later enforcement step is the same one-line flip. The cost: report-only can no longer be chosen for official policies. See D-005.
- **Sequential checks.** Simpler than running both at once, and fallback is the rare path. A fallback session pays for both checks.
- **Self-reported platform hint with a `User-Agent` fallback.** The SDK can't tell a Tauri web view from a browser by itself, so the app's hint is authoritative. A Tauri app that forgets the hint reports a web bucket. Research is the only TypeScript Tauri app, and it sets the hint. See D-001.
- **`rust` without an OS.** See D-002.
- **No live trial.** See D-003.

## Open questions

None.

## Stacking and close-out

This branch stacks on `feat/sigstore-rollout`. Measure size and review diffs against `origin/feat/sigstore-rollout`. At close-out there's no new PR. With the user's approval, Hamster fast-forwards `feat/sigstore-rollout` to this branch's reviewed tip, so PR #1903 carries the whole change. It updates #1903's description the same way, with approval. If #1903 merges first, rebase onto `master` and open a PR instead.

At close-out, retire this whole `docs/designs/sigstore-platform/` directory. `services/opensecret/docs/transport-v2-diagnostics.md` is the lasting contract.

## Supporting documents

- [Decision log](decisions.md)
- `services/opensecret/docs/transport-v2-diagnostics.md`
