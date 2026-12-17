---
id: "002"
status: planned
depends_on: []
blockers: []
os: any
workload: heavy
---

# 002 — Rust SDK reports `platform=rust`

## Outcome

Every `x-maple-release-verification` report from the Rust SDK ends with `platform=rust`, matching the TypeScript SDK's six-field shape.

## Scope

Included:

- `format_release_verification_header` in `sdk/rust/src/release_verification/mod.rs` appends `; platform=rust` as the last field. Update its doc comment, which currently says the header has five fields.
- Regenerate `sdk/rust/tests/fixtures/release-verification-headers.json` with `UPDATE_RELEASE_VERIFICATION_HEADERS=1`, using the existing fixture test in `sdk/rust/src/release_verification/tests.rs`.
- Update any Rust tests that assert exact header strings, for example in `sdk/rust/src/transport_v2/envelope.rs`, `sdk/rust/src/transport_v2/client.rs` and `sdk/rust/src/client/release_verification_tests.rs`.

Out of scope:

- No new configuration or public API. Don't add per-OS values ([D-002](../decisions.md#d-002--rust-always-reports-platformrust)).
- Leave the TypeScript SDK (001) and OpenSecret (003) alone.
- Don't change apps or `proxy/`, because they pick this up through the SDK.

## Dependencies and decisions

None. Follows the [design](../design.md#rust-sdk) and D-002.

## Implementation plan

1. Append the field in the formatter and fix its doc comment.
2. Regenerate the fixture and update exact-string assertions.

## Acceptance criteria

- [ ] Every header the Rust formatter produces ends in `; platform=rust`.
- [ ] The regenerated fixture comes from the real formatter, and the fixture test fails if the formatter changes without regeneration.
- [ ] No public API change. `cargo doc` and existing consumers compile unchanged.
- [ ] Formatter and clippy are clean, with one concern per commit.

## Validation plan

Inside `nix develop --offline --no-update-lock-file ./sdk`, from `sdk/rust/`:

```sh
cargo fmt --check
cargo clippy --all-targets --locked -- -D warnings
cargo test --lib --locked --no-run --timings
cargo test --lib --locked
```

## Results

Not started.
