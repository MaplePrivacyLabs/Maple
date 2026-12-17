---
id: "005"
status: planned
depends_on: ["001", "002", "003"]
blockers: []
os: any
workload: heavy
---

# 005 — End-to-end gateway and SDK wire-contract integration tests

## Outcome

Automated tests prove the real `x-maple-release-verification` wire string produced by both the Rust and TypeScript SDKs parses cleanly in OpenSecret's real Transport V2 gateway, gets stripped before inner handlers, and increments `opensecret.transport_v2.diagnostics` exactly once per `SessionId` without mock drift.

## Scope

Included:

- Integration tests driving OpenSecret's real Transport V2 gateway + `Diagnostics` with real SDK-formatted `x-maple-release-verification` headers (both pass and fail shapes, including `reason=trust-refresh-failed`), confirming zero `other` fallback on any real SDK-emitted field.
- Contract test asserting every failure category emitted by `sdk/src/lib/releaseEvidence/types.ts` and `sdk/rust/src/release_verification/` is present in OpenSecret's `diagnostics.rs` allowlist (so SDK categories cannot silently collapse to `other`).
- End-to-end check that a second `/v2/request` on the same session carrying a spoofed header does not double-count or overwrite the first recorded aggregate, and that the inner route handler never observes the header.

Out of scope:

- Do not require live AWS CloudWatch, live R2 network access, or live Nitro hardware.
- Do not modify production behavior beyond fixing any genuine wire mismatch uncovered by the integration test.

## Dependencies and decisions

Depends on tickets `001`, `002`, and `003`. Applies D-001, D-002, and D-003 in [decisions.md](../decisions.md) and [design.md](../design.md).

## Implementation plan

1. Add a Rust integration test (in `services/opensecret/src/transport_v2/` or `tests/`) that feeds canonical header strings matching both SDKs' exact `x-maple-release-verification` format (pass embedded/fetched/cache, fail with each failure category, fail with `trust-refresh-failed`, `ts/<major.minor>` and `rust/<major.minor>`, `chat`/`work`/`proxy`/`other`) through the real Transport V2 gateway and asserts:
   - The inner handler sees zero `x-maple-release-verification` headers.
   - `opensecret.transport_v2.diagnostics` emits `kind="release_verification_aggregate"` with exact expected fields and zero unexpected `other` collapses.
   - A second encrypted request on the same `SessionId` does not increment the aggregate again.
2. Add a shared wire-contract test (e.g. checking the allowlist table against the real SDK reason codes / `sdk/src/lib/releaseEvidence/types.ts` and `sdk/rust/src/release_verification/`) so adding a new failure category or changing the format on either side fails fast.
3. Verify `scripts/ci/plan.py lint` passes and every touched component's suite passes offline.

## Acceptance criteria

- [ ] Real OpenSecret gateway + `Diagnostics` tests verify exact pass and fail header strings from both SDK formats with zero unintended `other` collapses.
- [ ] Inner route handlers are verified never to receive `x-maple-release-verification`.
- [ ] Once-per-`SessionId` deduplication is verified through the real gateway on two consecutive encrypted requests under the same session.
- [ ] A contract check fails if a documented SDK failure category is missing from OpenSecret's allowlist.
- [ ] All tests run completely offline and pass cleanly.

## Validation plan

Run inside `nix develop --offline --no-update-lock-file './services/opensecret?submodules=1'` with `OPENSECRET_DEV_POSTGRES=0 OPENSECRET_DEV_ENV=0 OPENSECRET_DEV_CONTAINERS=0` (compile-first with `--no-run --timings`), plus `python3 scripts/ci/plan.py lint`:

```sh
cargo test --locked --lib transport_v2 --no-run --timings
cargo test --locked --lib transport_v2
```

## Results

Not started.
