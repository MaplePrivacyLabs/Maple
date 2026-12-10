# V3 session handshake (clients) decisions

Significant accepted choices for the
[V3 session handshake client design](design.md). Backend protocol decisions
(D-001 through D-012) live in Git history at commit `bd41f9b7`
(`docs/designs/v3-session-server/decisions.md`); this log records the
client-side choices built on top of them.

## D-001 — `@noble/post-quantum` `0.8.0` for TypeScript ML-KEM-768

Accepted: 2026-12-09

**Choice:** Add `@noble/post-quantum` pinned to `0.8.0` (the latest release) in
`sdk/package.json` and import `ml_kem768` from
`@noble/post-quantum/ml-kem.js`. Add `"@noble/post-quantum"`, `"@noble/hashes"`,
and `"@noble/curves"` to `minimumReleaseAgeExcludes` in `sdk/bunfig.toml` and
`apps/maple-research/frontend/bunfig.toml` (with a review comment citing the
pre-design scan; removable once past the 7-day release-age window on
`2026-12-15`). Keep `tweetnacl` for X25519. Record the bundled notices in
`sdk/THIRD_PARTY_NOTICES.md` and update `apps/maple-research/frontend/bun.lock`
alongside `sdk/bun.lock`.

**Why:** `@noble/post-quantum` is a pure-JS, MIT-licensed, audited FIPS 203
implementation that bundles cleanly into ESM, CJS, and browser UMD outputs with
Vite and matches the backend's `x25519mlkem768.json` vector byte-for-byte.
Version `0.8.0` (published `2026-12-08`, tarball SHA-512 verified, SLSA v1
provenance inspected, static source scan clean across `0.8.0`,
`@noble/hashes@2.5.0`, and `@noble/curves@2.5.0`) drops `@noble/ciphers` and
removes `@noble/curves` from `ml-kem.js`'s import graph. Verified with `sdk`'s
pinned TypeScript `5.6.3` under `tsconfig.build.json` (`skipLibCheck: true`):
type-checking and `.d.ts` emission pass cleanly without a TypeScript upgrade.
Keeping `tweetnacl` for X25519 keeps the diff scoped to V3.

**Tradeoff:** Because `0.8.0` and `@noble/{hashes,curves}@2.5.0` were published
`2026-12-08`, resolving them before `2026-12-15` requires adding those three
packages to `minimumReleaseAgeExcludes` in `sdk/bunfig.toml` and
`apps/maple-research/frontend/bunfig.toml` (the 7-day `minimumReleaseAge`
gate), or waiting out the 7-day window.

## D-002 — Use existing `aws-lc-rs` for Rust ML-KEM-768

Accepted: 2026-12-09

**Choice:** Implement `X25519MLKEM768` in `sdk/rust` with
`aws_lc_rs::kem::ML_KEM_768` and `x25519-dalek` (`EphemeralSecret` on the
production path), holding `kem::DecapsulationKey` directly in
`X25519MlKem768ClientState` without serializing/re-importing raw key bytes.
Add `"alloc"` explicitly to `aws-lc-rs`'s features in `sdk/rust/Cargo.toml`
(adding no new crates). In `apps/maple-agent/crates/maple-agent/Cargo.toml`,
add `aws-lc-rs` to `[dev-dependencies]` only for the `maple_api.rs` test server.

**Why:** `sdk/rust/Cargo.toml` already depends directly on `aws-lc-rs` with
`aws-lc-sys` and `prebuilt-nasm`, and every Rust consumer lockfile already
resolves it (`1.19.0` in `sdk/rust` and `proxy`, `1.18.1` in Research Tauri,
`1.18.0` in Maple Agent). The backend fixtures already include the 2,400-byte
`ml_kem_secret_key`, so `DecapsulationKey::new` verifies the fixture directly
without adding `ml-kem` as a dev-dependency.

**Tradeoff:** `sdk/rust` tests verify decapsulation against the committed
fixtures rather than regenerating ML-KEM keys from fixed seeds; seed
regeneration remains covered by the backend's `ml-kem` test suite and the
TypeScript SDK's `@noble/post-quantum` tests.

## D-003 — Clients speak only `POST /v3/session`, with no fallback

Accepted: 2026-12-09

**Choice:** Both SDKs replace `POST /v2/session` with `POST /v3/session` and
never fall back to `/v2/session` or retry with a modified `key_shares` list on
failure.

**Why:** Follows backend D-010 and `transport-v2-protocol.md` §2. Outer `400`
and `404` responses are unauthenticated, so falling back would let an
intermediary downgrade the session to classical X25519.

**Tradeoff:** Any client built from this change cannot connect to an enclave
that does not yet serve `/v3/session`.

## D-004 — Copy backend fixtures into both SDKs with pinned SHA-256

Accepted: 2026-12-09

**Choice:** Copy `x25519mlkem768.json` and `v3_session.json` from
`services/opensecret/src/transport_v2/testdata/` into
`sdk/rust/tests/fixtures/transport-v3/` and `sdk/test/fixtures/transport-v3/`.
Pin their exact SHA-256 digests in both SDK test suites.

**Why:** Matches the existing `release-statement/vectors.json` pattern in both
SDKs. `scripts/ci/build-sdk-publish.sh` stages only `sdk/` (plus explicit trust
anchors) for npm checks, and `cargo package` packages only files inside
`sdk/rust/`. Self-contained copies keep both packaging pipelines clean while
pinned hashes catch any divergence from the backend.

**Tradeoff:** Updating the backend fixtures requires updating the two copies
and their pinned SHA-256 constants.

## D-005 — Hold merge until production enclaves serve `/v3/session`

Accepted: 2026-12-09

**Choice:** Stack `feat/v3-session-client` directly on
`origin/feat/v3-session-server` (PR #1791, at `40abc6a5d`) so `os-sdk-e2e` runs
against the real V3 backend before PR #1791 merges, and keep PR 2 unmerged
until PR #1791 is merged and every production enclave serves `POST /v3/session`
(rebasing onto `master` before landing). Leave SDK version bumps, npm/crates
publishing, and updating `apps/maple-auth`'s `4.1.1` pin out of this PR.

**Why:** `apps/maple-research`, `apps/maple-agent`, and `proxy` consume the
in-tree SDKs directly from `master`, and pushes to `master` can trigger signed
builds and TestFlight uploads. Keeping version bumps, publishing, and Auth's
pin separate follows `docs/sdk-publishing.md` and keeps each release action
independently reviewable.

**Tradeoff:** The feature branch waits for backend deployment before merging,
and `apps/maple-auth` stays on `/v2/session` until a follow-up SDK publish and
pin bump.

## D-006 — Retire the design directory before the pull request

Accepted: 2026-12-09

**Choice:** Delete `docs/designs/v3-session-client/` in the last commit before
the pull request, matching backend D-012.

**Why:** The repository has no lasting design-doc directory, and
`services/opensecret/docs/transport-v2-protocol.md` §2 already carries the
normative wire contract.

**Tradeoff:** Client-specific design notes live only in Git history after the
feature merges.
