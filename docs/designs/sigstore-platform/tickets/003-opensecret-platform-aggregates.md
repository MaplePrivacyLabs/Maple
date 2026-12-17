---
id: "003"
status: planned
depends_on: ["001", "002", "004", "005"]
blockers: []
os: any
workload: heavy
---

# 003 — OpenSecret counts `fallback` and `platform` in release-verification aggregates

## Outcome

`kind="release_verification_aggregate"` lines carry `outcome` as `pass` or `fallback`, and a new `platform` field with one of eight allowlisted values. An operator can break outcomes down by app and platform in CloudWatch Logs Insights and see which targets still fall back.

## Scope

Included:

- In `services/opensecret/src/transport_v2/diagnostics.rs`:
  - `ReleaseVerificationOutcome` becomes `Pass`, `Fallback` and `Other`. `fail` is no longer accepted; it counts as `other`, like any unknown value.
  - Add a `ReleaseVerificationPlatform` enum with the values `web-chromium`, `web-safari`, `web-firefox`, `desktop`, `ios`, `android`, `rust` and `other`.
  - Parse `platform` in `ReleaseVerificationReport::parse` through the existing `FieldSlot` path. A missing key, an unknown value or a duplicate key all become `other`.
  - Add `platform` to `ReleaseVerificationReport`, `ReleaseVerificationKey`, the aggregate row and the emitted event. `ReleaseVerificationReport::other()` includes `platform: Other`.
- Extend the parser unit tests:
  - every outcome and platform value round-trips;
  - `outcome=fail` reports `other`;
  - a missing `platform` reports `other` while the other fields still parse;
  - an unknown or duplicate `platform` reports `other`.
- Extend `services/opensecret/src/transport_v2/release_verification_wire_tests.rs`. For every header in both SDK fixtures, the emitted row's `outcome` and `platform` must equal the header's values. Raise the test's session-store capacity if the larger fixtures need it.
- Update `services/opensecret/docs/transport-v2-diagnostics.md`:
  - the aggregate field table, the header field list and the allowlist tables, for both `outcome` and `platform`;
  - what `fallback` means: Sigstore failed and the legacy PCR0 check let the session through. Note that a session failing both never reports;
  - the release-verification Logs Insights query, broken down by `app` and `platform`;
  - a sentence that a target is ready to turn its fallback off when its rows show no unexplained `fallback`;
  - the "limits of the counts" note `sigstore-rollout` added. The report now always rides the session's first request, there's no report-only mode, and enforcing clients report passes only.

Out of scope:

- Both SDKs, which 001, 002, 004 and 005 already changed.
- `sdk` interning, the per-session latch and header stripping stay as they are.

## Dependencies and decisions

Depends on 001, 002, 004 and 005, because the wire test reads their regenerated fixtures. Follows the [design](../design.md#gateway-and-docs) and [D-006](../decisions.md#d-006--ship-inside-pr-1903) (`fail` is dropped, with no compatibility kept).

## Implementation plan

1. Change the outcome enum and add the platform enum. Then parse, key, row and emit, mirroring `ReleaseVerificationApp`.
2. Extend the unit and wire tests.
3. Update the diagnostics doc. Check the edited query against a log line produced through the same `tracing_subscriber` fmt setup that `main.rs` uses.

## Acceptance criteria

- [ ] `pass` and `fallback` each parse and emit as themselves, and `fail` and unknown outcomes give `other`. Each of the eight platform values parses and emits as itself. A missing, unknown or duplicate platform gives `other`, and the rest of the report still parses.
- [ ] The wire test passes on both regenerated fixtures. Every header's `outcome` and `platform` arrive unchanged, the inner handler still never sees the header, and no header collapses fully to `other`.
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
