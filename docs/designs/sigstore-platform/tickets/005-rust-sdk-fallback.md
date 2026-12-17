---
id: "005"
status: planned
depends_on: ["002"]
blockers: []
os: any
workload: heavy
---

# 005 — Rust SDK falls back to the legacy PCR0 check

## Outcome

With `with_require_release_verification(false)`, the default, a Rust SDK session waits for the Sigstore check. On a pass, it proceeds without the legacy check. On a failure, it runs the legacy PCR0 check, and the session proceeds and reports `outcome=fallback` if that passes, or fails if it doesn't. Maple Work, the proxy and Research's native OAuth run every target in this mode, Development included.

## Scope

Included:

- In `sdk/rust/src/transport_v2/client.rs`, replace the report-only path with fallback mode, following "Three outcomes, two modes" in the [design](../design.md#three-outcomes-two-modes):
  - For an official (non-static-allowlist) policy, don't call `verify_attested_pcr0` before key exchange. After key exchange, run the Sigstore check and wait for it, reusing what `verify_release_now` does. On a failure, call `verify_attested_pcr0` and let it decide.
  - Remove `observe_authenticated_document`'s background path and anything that only it uses. The report latch is filled before the session is returned, so the report rides the session's first request.
  - Enforced mode, static-allowlist policies and mock attestation behave exactly as before.
  - Use whatever bounds the existing establishment path has. Don't add a Sigstore timer.
- `format_release_verification_header` in `sdk/rust/src/release_verification/mod.rs` writes `outcome=fallback` for a failed result, with `reason` as today. It never writes `fail`. Update its doc comment.
- Keep the sanitized local log line for each outcome, and make it say when the session fell back.
- Update doc comments on `with_require_release_verification` in `sdk/rust/src/client.rs` and `sdk/rust/src/transport_v2/client.rs`, plus any SDK docs that describe report-only, so `false` reads as fallback.
- Regenerate `sdk/rust/tests/fixtures/release-verification-headers.json` with `UPDATE_RELEASE_VERIFICATION_HEADERS=1`. Both `pass` and `fallback` must appear, and every header keeps ending in `; platform=rust`. Update exact-string assertions in the Rust tests.
- Pass `false` for every target where commit `ad9e81a84` computed `== Pcr0Environment::Development`:
  - `apps/maple-agent/crates/maple-agent/src/maple_api.rs`;
  - `apps/maple-agent/app/src/backend/local.rs`;
  - `apps/maple-agent/app/src/backend/deletion.rs`;
  - `apps/maple-research/frontend/src-tauri/src/native_oauth.rs`;
  - `proxy/src/proxy.rs`.

  Keep the plumbing. Leave a one-line comment that fallback comes first for every target and each target enforces separately later. Update the tests `ad9e81a84` added so they assert `false` for both environments.

Out of scope:

- The TypeScript SDK and Research's web config (004).
- OpenSecret and its docs (003).
- How the legacy check works, the session-policy version, and per-OS platform values.

## Dependencies and decisions

Depends on 002, which is merged, for the six-field Rust formatter and fixture. Follows the [design](../design.md), [D-004](../decisions.md#d-004--sigstore-first-legacy-pcr0-check-as-the-fallback) and [D-005](../decisions.md#d-005--false-means-fallback-no-new-mode-option). The design's "Boundaries and trust" says the downgrade from a forced Sigstore failure to the legacy check is accepted; don't add defenses against it.

## Implementation plan

1. Restructure session establishment for fallback mode, and delete the background observer path.
2. Change the formatter's outcome and regenerate the fixture.
3. Flip the app and proxy wiring to `false` and update their tests.
4. Update the doc comments.

## Acceptance criteria

- [ ] Unit tests in `transport_v2/client.rs` cover each path:
  - Sigstore pass: a session is returned and the legacy check isn't consulted.
  - Sigstore fail, legacy pass: a session is returned and its first request carries `outcome=fallback` with the Sigstore failure reason.
  - Sigstore fail, legacy fail: establishment returns the legacy error.
- [ ] Enforced mode is unchanged: a Sigstore failure errors without consulting the legacy check. Static-allowlist and mock-attestation sessions behave as before. The existing tests for them still pass.
- [ ] No background verification task is spawned for any policy, and the report latch is set before the session is returned.
- [ ] The regenerated fixture comes from the real formatter. It contains `outcome=pass` and `outcome=fallback`, never `outcome=fail`, and the fixture test fails if the formatter changes without regeneration.
- [ ] Maple Work, the proxy and Research native OAuth pass `false` in both environments, with tests.
- [ ] No public signature changes. `cargo doc` and every consumer compile.
- [ ] Formatter and clippy are clean, with one concern per commit.

## Validation plan

- SDK, inside `nix develop --offline --no-update-lock-file ./sdk` from `sdk/rust/`:

  ```sh
  cargo fmt --check
  cargo clippy --all-targets --locked -- -D warnings
  cargo test --lib --locked --no-run --timings
  cargo test --lib --locked
  ```

- Consumers: build and run the tests touched by the wiring change in Maple Work (`apps/maple-agent`), the proxy (`proxy/`) and Research's Tauri crate, using each component's documented devshell and recipes (see the root `AGENTS.md` table). Run `--no-run --timings` before each `cargo test`.

## Results

Not started.
