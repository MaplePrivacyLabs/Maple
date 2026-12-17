# Sigstore platform field decisions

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

**Why:** The counts appear only after an enclave image from this branch is approved and deployed. The fixtures already tie both SDK formatters to the real gateway parser. The CloudWatch check rides along with the `sigstore-rollout` enclave deploy.

**Tradeoff:** A mistake that only shows up in real CloudWatch output would surface after the deploy, not before merge.
