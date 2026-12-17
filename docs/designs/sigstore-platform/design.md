# Sigstore platform field

Add one coarse `platform` field to the `x-maple-release-verification` report, so OpenSecret's release-verification counts say which kind of client a pass or failure came from.

Status: accepted direction. This stacks on the `sigstore-rollout` feature (Maple PR #1903, branch `feat/sigstore-rollout`) and builds on the header, gateway latch, and aggregates it added.

## The problem

`sigstore-rollout` moved release-verification reporting off Cloudflare edge logs and into an inner encrypted header that OpenSecret counts in `opensecret.transport_v2.diagnostics`. That was the right move, but it lost `User-Agent`. Today a row says `app=chat`, and `chat` covers Research in Chrome, Safari and Firefox, the Tauri desktop app, the iOS WKWebView, and the Android WebView. They all run the same in-tree TypeScript SDK.

The rollout plan enforces on mobile last, after web and desktop have clean Production history. Before that step we need to see clean passes from iOS and Android on their own. Older WebKit also takes the `@noble/curves` Ed25519 fallback instead of WebCrypto, which is the path most likely to differ. If `app=chat` shows failures, we need to know whether they come from a browser engine, the desktop shell or a mobile web view. We need that without logging raw `User-Agent` strings.

## What using it looks like

A Research build on an iPhone reports:

```text
outcome=pass; source=embedded; reason=none; sdk=ts/4.4; app=chat; platform=ios
```

Research in desktop Firefox reports `platform=web-firefox`. Maple Work, the proxy and Research's native Rust paths report `platform=rust`. In CloudWatch, a `release_verification_aggregate` row gains a `platform` field. A Logs Insights query can break `outcome` down by `app` and `platform`.

The TypeScript SDK takes the hint next to `clientApp` (proposed API):

```tsx
<OpenSecretProvider clientApp="chat" clientPlatform="ios" ... />
```

## Boundaries and trust

The report is self-reported telemetry, exactly as in `sigstore-rollout`. OpenSecret never acts on it. A client can lie about its platform, and the only cost is a wrong count. The gateway's job is to keep the values bounded: an allowlist, collapsing to `other`, and the existing once-per-session latch. Proving where a client really runs is out of scope. Hardening against a client that spoofs its platform is out of scope too.

The field carries no identifiers, OS versions, browser versions, or raw `User-Agent` text. Only one of the eight fixed values leaves the client.

Out of scope:

- host app semver
- per-OS values for Rust
- any change to enforcement behavior
- any change to which apps enforce

## Current behavior

On `feat/sigstore-rollout`:

- **TypeScript SDK:** `formatReleaseVerificationReport` in `sdk/src/lib/releaseEvidence/reportHeader.ts` builds a five-field header (`outcome; source; reason; sdk; app`). `app` comes from the request's own `x-maple-client-app` header, which `OpenSecretProvider`'s `clientApp` prop sets (`sdk/src/lib/clientApp.ts`, `sdk/src/lib/main.tsx`). The transport attaches the report in `#withReleaseVerificationReport` in `sdk/src/lib/transportV2/client.ts`.
- **Rust SDK:** `format_release_verification_header` in `sdk/rust/src/release_verification/mod.rs` builds the same five fields.
- **Fixtures:** both SDKs check their real formatter output against checked-in fixtures:
  - `sdk/test/fixtures/release-verification-headers/ts.json`
  - `sdk/rust/tests/fixtures/release-verification-headers.json`
  - Regenerate them with `UPDATE_RELEASE_VERIFICATION_HEADERS=1`.
- **Gateway:** `ReleaseVerificationReport::parse` in `services/opensecret/src/transport_v2/diagnostics.rs` reads the five keys through allowlists. It ignores unknown keys and collapses duplicates to `other`. It aggregates by the five fields and emits `kind="release_verification_aggregate"` lines every 60 seconds.
- **Wire test:** `services/opensecret/src/transport_v2/release_verification_wire_tests.rs` drives every fixture header through the real gateway.
- **Docs:** `services/opensecret/docs/transport-v2-diagnostics.md` lists the fields, the allowlists and the CloudWatch queries.
- **Research:** Research already knows its runtime. `apps/maple-research/frontend/src/utils/platform.ts` detects web, Tauri desktop, iOS and Android before the app renders. `openSecretClientConfig()` in `apps/maple-research/frontend/src/config/openSecretClientConfig.ts` builds the provider props.
- **Hosted Auth:** `apps/maple-auth` is web only and sets no `clientApp`.

## The approach

### Values

`platform` is one of:

| Value | Meaning |
| --- | --- |
| `web-chromium` | A browser on the Blink engine: Chrome, Edge, Brave, Opera and similar, outside iOS. |
| `web-safari` | A WebKit browser: Safari on macOS, iPadOS and iOS, plus every iOS browser, since all of them run WebKit there. |
| `web-firefox` | Firefox on Gecko, outside iOS. |
| `desktop` | The Tauri desktop app. |
| `ios` | The Tauri iOS app (WKWebView). |
| `android` | The Tauri Android app (Android WebView). |
| `rust` | Any client of the Rust SDK. |
| `other` | Anything else, including an older client that sends no `platform` key. |

The web buckets group browsers by engine rather than brand. The engine decides WebCrypto behavior and whether the Ed25519 fallback runs.

### TypeScript SDK

`OpenSecretProvider` gains an optional `clientPlatform` prop, a sibling of `clientApp`. Its type is `ClientPlatform = "web" | "desktop" | "ios" | "android"`. As with `clientApp`, an invalid value from a JavaScript caller throws at setup. The SDK resolves the reported value once, when the client is configured:

- `desktop`, `ios` and `android` report as given.
- `web`, or no hint, maps `navigator.userAgent` to a web bucket in this order. Treat this as a proposal; the implementer may adjust the token checks if a real UA string needs it.
  1. `CriOS/`, `FxiOS/` or `EdgiOS/` maps to `web-safari`, because those are iOS browsers.
  2. `Firefox/` maps to `web-firefox`.
  3. `Chrome/` or `Chromium/` maps to `web-chromium`.
  4. `AppleWebKit/` together with `Safari/` maps to `web-safari`.
  5. Anything else, including no `navigator`, maps to `other`.

The report formatter appends `platform=<value>` as the sixth field. Only the bucket leaves the SDK; the raw `User-Agent` never does.

### Rust SDK

`format_release_verification_header` appends `platform=rust`. There's no new configuration. `app` already separates Maple Work, the proxy and Research native.

### Research

`openSecretClientConfig()` sets `clientPlatform` from `platform.ts`:

- Tauri iOS maps to `ios`.
- Tauri Android maps to `android`.
- Tauri desktop maps to `desktop`.
- Everything else maps to `web`.

Hosted Auth needs no change. With no hint it reports a web bucket from `User-Agent`.

### OpenSecret

The gateway parses `platform` through the same `FieldSlot` allowlist path as the other fields:

- A missing value or a value outside the allowlist becomes `other`.
- A duplicate key collapses that field to `other`.
- The aggregation key and the emitted row gain `platform`.

A full eight-value field multiplies the possible row count by eight. The per-window rows stay bounded and small because `sdk` interning and the latch are unchanged.

OpenSecret already ignores header keys it doesn't recognize. A client from this branch talking to a gateway from #1903 keeps working; its `platform` just isn't counted. An older client talking to this gateway counts as `platform=other`.

### Fixtures and the wire contract

Each SDK regenerates its fixture from its real formatter:

- **TS fixture:** gains cases for each hint plus one representative `User-Agent` string per web bucket and one unmatched string. Those come from real browser UA strings, not invented ones.
- **Rust fixture:** gains the `platform=rust` field.

The OpenSecret wire test then checks that each fixture header's `platform` survives the real gateway exactly.

### Docs

`services/opensecret/docs/transport-v2-diagnostics.md` adds `platform` to:

- the aggregate field table;
- the header field list;
- the allowlist table;
- the CloudWatch Logs Insights example that breaks outcomes down by `app`.

## Tradeoffs

- **Self-reported hint plus a UA fallback.** The SDK alone can't reliably tell a Tauri WebView from a browser: macOS WKWebView looks like Safari, and WebKitGTK looks like a WebKit browser. The app's hint is authoritative because the app already knows. The UA fallback gives hosted Auth and third-party npm users a sensible web bucket for free. The cost: a Tauri app that forgets the hint reports a web bucket. Research is the only TS Tauri app, and it sets the hint. See D-001.
- **`rust` without an OS.** Per-OS values would help Maple Work a little, but `app` already separates the Rust clients, and the list agreed in review ends at `rust`. See D-002.
- **No live trial.** The counts only appear after an enclave image built from this branch is approved and deployed. Shared fixtures already tie both SDKs to the real gateway parser in one test. The real CloudWatch check rides along with the #1903 enclave deploy. See D-003.

## Open questions

None.

## Stacking

The PR targets `feat/sigstore-rollout`, not `master`. Branch size and review diffs compare against `origin/feat/sigstore-rollout`. If #1903 merges first, rebase this branch onto `master` before review.

## Supporting documents

- [Decision log](decisions.md)
- `services/opensecret/docs/transport-v2-diagnostics.md`
