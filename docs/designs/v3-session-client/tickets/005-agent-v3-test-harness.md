---
id: "005"
status: planned
depends_on: ["002"]
blockers: []
os: any
workload: heavy
---

# 005 — Maple Agent test harness answers `POST /v3/session`

## Outcome

Maple Agent's `maple_api.rs` test fixture (`refresh_then_stall_fixture`) serves
`POST /v3/session` with `X25519MLKEM768` so `apps/maple-agent` compiles and
passes all unit, lint, and supply-chain checks against the V3 `maple-sdk`.

## Scope

Included:

- Adding `aws-lc-rs` to `[dev-dependencies]` in
  `apps/maple-agent/crates/maple-agent/Cargo.toml` (reusing the `1.18.0` crate
  already in `apps/maple-agent/Cargo.lock` via `maple-sdk`, no new external
  crates) and updating `apps/maple-agent/Cargo.lock` for that dev-dependency
  edge.
- Updating `refresh_then_stall_fixture`, `session_handler`, and
  `mock_attestation_document` in
  `apps/maple-agent/crates/maple-agent/src/maple_api.rs` from `/v2/session` to
  `/v3/session`.

Left out:

- Any changes to production code in `apps/maple-agent/` (it delegates session
  establishment to `maple-sdk`).
- Any changes to `/v2/request` handling in `maple_api.rs`.
- Any changes to `sdk/` or `services/`.

## Dependencies and decisions

Depends on [002](002-rust-v3-session-client.md). Read "Current behavior and
inventory" and "Libraries and dependency scan" in the [design](../design.md),
decision
[D-002](../decisions.md#d-002--use-existing-aws-lc-rs-for-rust-ml-kem-768), and
[`services/opensecret/docs/transport-v2-protocol.md` §2](../../../../services/opensecret/docs/transport-v2-protocol.md#2-establish-a-session-with-the-v3-handshake).

## Implementation plan

Likely files, in `apps/maple-agent`:

- `crates/maple-agent/Cargo.toml`
- `Cargo.lock`
- `crates/maple-agent/src/maple_api.rs`

1. Add `aws-lc-rs = { version = "1", default-features = false, features = ["aws-lc-sys", "prebuilt-nasm"] }`
   under `[dev-dependencies]` in `apps/maple-agent/crates/maple-agent/Cargo.toml`
   and update `apps/maple-agent/Cargo.lock` without upgrading or adding any
   external crate version.
2. In `apps/maple-agent/crates/maple-agent/src/maple_api.rs`:
   - Change `session_handler` to accept raw request bytes (`body: Bytes`) on
     `.route("/v3/session", post(session_handler))`.
   - Parse `version == 3`, 32-byte `challenge`, and the `X25519MLKEM768` entry
     from `key_shares` (1,216-byte `client_share` = 1,184-byte ML-KEM-768
     public key || 32-byte client X25519 public key).
   - Encapsulate to the ML-KEM-768 public key with
     `aws_lc_rs::kem::EncapsulationKey::new(&aws_lc_rs::kem::ML_KEM_768, mlkem_pk)`
     and compute the X25519 shared secret with `state.key_pair.secret`.
   - Build `server_hello` JSON bytes
     (`{"key_exchange":"X25519MLKEM768","key_share":"<Base64 of 1120B>"}`),
     compute the V3 transcript hash over the exact raw request `body` and
     `server_hello` bytes, and derive `request_key`, `response_key`, and
     `session_id` from `IKM = mlkem_ss || x25519_ss` with `salt = challenge`.
   - Update `mock_attestation_document` to set `"public_key"` to
     `CborValue::Null`, `"user_data"` to the 78-byte V3 transcript binding, and
     `"nonce"` to `challenge`.
   - Return the 5-field V3 JSON response (`version: 3`, `server_hello`,
     `session_id`, `expires_in_seconds: 3600`, `attestation_document`).
   - Keep `refresh_then_stall_handler` on `/v2/request` unchanged.

## Acceptance criteria

- [ ] `apps/maple-agent/Cargo.lock` adds no new external crate and changes no
      existing crate version (only the `maple-agent` -> `aws-lc-rs`
      dev-dependency edge).
- [ ] `maple_api.rs` test suite (`maple_api::tests`) passes against the V3
      `maple-sdk`, answering `POST /v3/session` with `public_key: CborValue::Null`
      and no `/v2/session` route remaining in `apps/maple-agent/`.
- [ ] `just lane agent-lint`, `just lane agent-test`, and
      `just lane agent-supply-chain` pass.

## Validation plan

In `apps/maple-agent`'s pinned Nix shell, from `apps/maple-agent`:

```sh
cargo test --locked -p maple-agent maple_api --no-run --timings
cargo test --locked -p maple-agent maple_api
```

From the repository root:

```sh
just lane agent-lint
just lane agent-test
just lane agent-supply-chain
```

## Results

Not started.
