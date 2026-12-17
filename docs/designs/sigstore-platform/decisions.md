# Sigstore fallback and platform field decisions

Significant accepted choices for [sigstore-platform](design.md).

## D-001 — App hint first, `User-Agent` bucket as the fallback

Accepted: 2026-12-17

**Choice:** The TypeScript SDK takes an optional `clientPlatform` hint (`web`, `desktop`, `ios`, `android`) next to `clientApp`. `desktop`, `ios` and `android` report as given. `web` or no hint maps `navigator.userAgent` to `web-chromium`, `web-safari`, `web-firefox`, or `other`. Only the bucket is sent.

**Why:** The SDK can't tell a Tauri WebView from a browser by itself. The host app already knows, so its answer is the reliable one. The UA fallback still gives hosted Auth and third-party consumers a useful web bucket with no setup.

**Tradeoff:** A Tauri app that forgets the hint reports a web bucket. Research, the only TS Tauri app, sets it.

## D-002 — Rust always reports `platform=rust`

Accepted: 2026-12-17

**Choice:** The Rust SDK reports `rust` with no OS breakdown and no new configuration.

**Why:** `app` already separates Maple Work, the proxy and Research native, and the field list agreed in review ends at `rust`.

**Tradeoff:** Maple Work failures can't be split by desktop OS from these counts alone.

## D-003 — No live trial

Accepted: 2026-12-17

**Choice:** Ship on unit tests and the shared real-producer wire fixtures, with no live-trial blocker.

**Why:** The counts appear only after an enclave image from this branch is approved and deployed. The fixtures already tie both SDK formatters to the real gateway parser. The fallback path is covered by unit tests in each SDK and by the cross-OS end-to-end run. The CloudWatch check rides along with the `sigstore-rollout` enclave deploy.

**Tradeoff:** A mistake that only shows up in real CloudWatch output would surface after the deploy, not before merge.

## D-004 — Sigstore first, legacy PCR0 check as the fallback

Accepted: 2026-12-17

**Choice:** Every official target tries the Sigstore check first. If it fails, the target falls back to the legacy PCR0 check instead of blocking. This replaces report-only for every target, and replaces the hard Development enforcement `sigstore-rollout` turned on. The report says `outcome=pass` or `outcome=fallback`. Each target turns the fallback off later, as a separate change.

**Why:** Clients depend on the new path right away, and real Production results show up in the counts. A bug in the new verifier, a bad bundle or a trust-refresh outage can't lock users out, because the legacy check is proven. The idea came from Anthony's review; Alex accepted it.

**Tradeoff:** While fallback is on, a client is only as safe as the legacy check. Anyone who can make the Sigstore check fail gets judged by the legacy check. The legacy approval must keep being produced for every release until every target enforces.

## D-005 — `false` means fallback; no new mode option

Accepted: 2026-12-17

**Choice:** `requireReleaseVerification` and `with_require_release_verification` keep their names and meaning. `true` is enforced, and `false` (the default) becomes fallback. Report-only and its background latch are removed. App wiring passes `false` for every target but keeps its plumbing.

**Why:** It's the smallest change. There's no new API, and turning a target to enforced later stays a one-line change at its config builder.

**Tradeoff:** Official policies can't choose report-only anymore. Nothing needs it, since fallback reports the same things and only blocks what the legacy check already blocks.

## D-006 — Ship inside PR #1903

Accepted: 2026-12-17

**Choice:** This feature's branch fast-forwards into `feat/sigstore-rollout` at close-out, so one PR carries the rollout, the fallback and the platform field. The report's `fail` outcome is dropped, not kept for compatibility.

**Why:** Alex asked for one PR. The header hasn't shipped in any release, so no client depends on `fail`.

**Tradeoff:** #1903 gets bigger to review.
