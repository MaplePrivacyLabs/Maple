---
id: "003"
status: planned
depends_on: ["001", "002"]
blockers: []
os: any
workload: heavy
---

# 003 — OpenSecret counts `platform` in release-verification aggregates

## Outcome

`kind="release_verification_aggregate"` lines carry a `platform` field with one of eight allowlisted values. An operator can break release-verification outcomes down by platform in CloudWatch Logs Insights.

## Scope

Included:

- In `services/opensecret/src/transport_v2/diagnostics.rs`, add a `ReleaseVerificationPlatform` enum and wire it in:
  - Values: `web-chromium`, `web-safari`, `web-firefox`, `desktop`, `ios`, `android`, `rust`, `other`.
  - Parse `platform` in `ReleaseVerificationReport::parse` through the existing `FieldSlot` path:
    - A missing key becomes `other`.
    - An unknown value becomes `other`.
    - A duplicate key collapses that field to `other`.
  - Add `platform` to `ReleaseVerificationReport`, `ReleaseVerificationKey`, the aggregate row and the emitted event.
  - `ReleaseVerificationReport::other()` includes `platform: Other`.
- Extend the existing parser unit tests with:
  - every value round-tripping;
  - a missing `platform` reporting `other`, with the other fields still parsed, as from an older client;
  - an unknown value;
  - a duplicate key.
- Extend `services/opensecret/src/transport_v2/release_verification_wire_tests.rs`. For every header in both SDK fixtures, check that the emitted row's `platform` equals the header's `platform` value. Raise the test's session-store capacity if the larger TS fixture needs it.
- Update `services/opensecret/docs/transport-v2-diagnostics.md`:
  - the aggregate field table;
  - the list of header pairs;
  - the allowlist table;
  - the release-verification Logs Insights query, which should also break down by `platform`.
  - Add a note that an older client without `platform` counts as `other`.

Out of scope:

- Leave both SDKs alone; 001 and 002 already changed their formatters and fixtures.
- No change to `sdk` interning, the per-session latch, or header stripping.

## Dependencies and decisions

Depends on 001 and 002, because the wire test reads their regenerated fixtures. Follows the [design](../design.md#opensecret).

## Implementation plan

1. Add the enum, then parse, key, row and emit, mirroring `ReleaseVerificationApp`.
2. Extend the unit and wire tests.
3. Update the diagnostics doc. Check the edited query against a log line produced through the same `tracing_subscriber` fmt setup that `main.rs` uses, as ticket 006 of `sigstore-rollout` did.

## Acceptance criteria

- [ ] Each of the eight values parses and emits as itself. Missing, unknown and duplicate values give `other`, and the rest of the report still parses.
- [ ] The wire test passes on both regenerated fixtures. Every header's `platform` arrives unchanged, the inner handler still never sees the header, and no header collapses fully to `other`.
- [ ] Emitted rows include `platform`. The doc tables and query match the real quoted fmt output.
- [ ] Formatter and clippy are clean, with one concern per commit.

## Validation plan

OpenSecret is a binary-only crate, so use `--bin opensecret`. Work inside `nix develop --offline --no-update-lock-file './services/opensecret?submodules=1'` with `OPENSECRET_DEV_POSTGRES=0 OPENSECRET_DEV_ENV=0 OPENSECRET_DEV_CONTAINERS=0`:

```sh
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked --bin opensecret transport_v2 --no-run --timings
cargo test --locked --bin opensecret transport_v2
```

## Results

Not started.
