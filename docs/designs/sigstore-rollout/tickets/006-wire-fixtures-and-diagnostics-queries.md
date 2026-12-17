---
id: "006"
status: planned
depends_on: ["005"]
blockers: []
os: any
workload: heavy
---

# 006 — Generate the wire-contract headers from the real SDKs, and fix the older CloudWatch queries

## Outcome

OpenSecret's release-verification wire-contract test reads header strings that each SDK's own test suite generates and checks in, so the contract no longer depends on scraping SDK source text. The older CloudWatch Logs Insights queries in `services/opensecret/docs/transport-v2-diagnostics.md` match the quoted log output OpenSecret actually writes.

## Scope

Included:

- Replace the source-scraping in `services/opensecret/src/transport_v2/release_verification_wire_tests.rs` (it hand-parses `.join("` and `format!("` out of `sdk/src/lib/releaseEvidence/reportHeader.ts` and `sdk/rust/src/release_verification/mod.rs`, plus `package.json` / `Cargo.toml`) with checked-in fixtures:
  - One fixture per SDK (suggested: `sdk/test/fixtures/release-verification-headers/ts.json` and `rust.json`; pick a better spot if the repo has a convention). Each lists the exact header strings that SDK's real formatter produces for every source, every app (including unset → `other`), pass, and every failure category the SDK names, including the `trust-refresh-failed` fold.
  - A TS SDK test and a Rust SDK test that run the real formatter (`formatReleaseVerificationReport`, `format_release_verification_header`) over those inputs and assert the output equals the checked-in fixture. Each has a documented way to regenerate the fixture (for example an env var), so a formatter change fails the SDK's own suite until the fixture is regenerated.
  - The OpenSecret wire tests read those fixtures and drive every string through the real encrypted gateway, keeping today's assertions: exact field parse, aggregate count 1, zero `other` collapses, inner handler never sees the header.
- Fix the pre-existing queries in `services/opensecret/docs/transport-v2-diagnostics.md` that filter on `/kind=request/` and `/kind=aggregate/`. The fmt layer quotes string fields (`kind="request"`), so they need to match that, as the new `release_verification_aggregate` query already does. Check any `parse` patterns in those queries the same way.

Out of scope:

- No production code changes in OpenSecret or either SDK.
- Leave `diagnostics.rs` SDK-label interning, the Rust latch shape, and the duplicated digit check alone (user decision).
- No CI lane routing changes.

## Dependencies and decisions

Depends on 005. Comes from the final review of the merged feature (note 1 and note 4); the user chose to fix these two and to keep the TS session/continuation version 3 bump.

## Implementation plan

1. Add the TS fixture test under `sdk/src/lib/test/` and the Rust one under `sdk/rust/src/release_verification/tests.rs` (or the crate's existing fixture-test spot), each generating and checking its fixture.
2. Rewrite `release_verification_wire_tests.rs` to load the fixtures instead of parsing SDK source. Keep the skip-with-note behavior for the standalone enclave build where `sdk/` is absent. Aim for it to be clearly shorter than the current 472 lines.
3. Fix the two older queries in `transport-v2-diagnostics.md`; reproduce one real log line through the same `tracing_subscriber` fmt setup `main.rs` uses and confirm each query matches it.

## Acceptance criteria

- [ ] Changing either SDK's header format, field order, version label, or failure categories fails that SDK's own fixture test until the fixture is regenerated.
- [ ] The OpenSecret wire tests no longer read SDK source files; they read only the checked-in fixtures, and still assert exact parses, zero `other` collapses, one aggregate per report, and header stripping through the real gateway.
- [ ] Every query in `transport-v2-diagnostics.md` matches OpenSecret's real quoted fmt output.
- [ ] No production code changes.
- [ ] Formatter, linters, and the suites below pass offline.

## Validation plan

- OpenSecret, in `nix develop --offline --no-update-lock-file './services/opensecret?submodules=1'` with `OPENSECRET_DEV_POSTGRES=0 OPENSECRET_DEV_ENV=0 OPENSECRET_DEV_CONTAINERS=0` (binary-only crate, so `--bin opensecret`, compiled first):

  ```sh
  cargo fmt --check
  cargo clippy --locked --all-targets -- -D warnings
  cargo test --locked --bin opensecret transport_v2 --no-run --timings
  cargo test --locked --bin opensecret transport_v2
  ```

- TS SDK, in `nix develop --offline --no-update-lock-file ./sdk` from `sdk/`: `bun run format:check`, `bun run build`, and the new fixture test plus `bun test src/lib/test/*.test.ts`.
- Rust SDK, same shell from `sdk/rust/`: `cargo fmt --check`, `cargo clippy --all-targets --locked -- -D warnings`, `cargo test --lib --locked --no-run --timings`, `cargo test --lib --locked`.

## Results

Not started.
