---
id: "001"
status: planned
depends_on: []
blockers: []
os: any
workload: heavy
---

# 001 — Rust SDK runs the X25519MLKEM768 key exchange and V3 key schedule

## Outcome

The Rust SDK (`maple-sdk`) can generate and complete `X25519MLKEM768` key
exchanges using its existing `aws-lc-rs` and `x25519-dalek` dependencies, hash
a V3 handshake transcript, build the 78-byte V3 attestation `user_data`, and
derive Transport V2 session keys — all proven byte-for-byte against copies of
the backend's V3 fixtures.

## Scope

Included:

- Copying `x25519mlkem768.json` and `v3_session.json` from
  `services/opensecret/src/transport_v2/testdata/` into
  `sdk/rust/tests/fixtures/transport-v3/`.
- A new `sdk/rust/src/transport_v2/key_exchange.rs` module implementing the
  `KeyExchange` trait, `X25519MlKem768`, zeroized `SharedSecret` and
  `X25519MlKem768ClientState`, and a `KeyExchangeError` type (with `server_respond`
  and raw-key constructors under `#[cfg(test)]`).
- Adding `v3_transcript_hash`, `v3_attestation_user_data`, and
  `derive_v3_session` to `sdk/rust/src/transport_v2/crypto.rs`.

Left out:

- Switching `TransportV2Client::establish` to `POST /v3/session`, strict
  `server_hello` JSON parsing, attestation parsing changes, and wiremock route
  updates (ticket 002).
- Adding `"alloc"` explicitly to `aws-lc-rs`'s feature list in
  `sdk/rust/Cargo.toml` (no new crates, no `Cargo.lock` change).
- Any changes to `/v2/request`, record encryption/decryption, or the existing
  `matches_backend_key_and_record_vectors` test literals.

## Dependencies and decisions

No earlier ticket. Read "Same shape as the backend", "Libraries and dependency
scan", and "Shared test vectors" in the [design](../design.md), decisions
[D-002](../decisions.md#d-002--use-existing-aws-lc-rs-for-rust-ml-kem-768) and
[D-004](../decisions.md#d-004--copy-backend-fixtures-into-both-sdks-with-pinned-sha-256),
and [`services/opensecret/docs/transport-v2-protocol.md` §2](../../../../services/opensecret/docs/transport-v2-protocol.md#2-establish-a-session-with-the-v3-handshake).
For the reference Rust implementation on the backend, see
`services/opensecret/src/transport_v2/key_exchange.rs` and
`services/opensecret/src/transport_v2/crypto.rs`.

## Implementation plan

Likely files, in `sdk/rust`:

- `Cargo.toml` (add `"alloc"` to existing `aws-lc-rs` features only)
- `tests/fixtures/transport-v3/x25519mlkem768.json` (proposed, copied verbatim
  from `services/opensecret/src/transport_v2/testdata/x25519mlkem768.json`)
- `tests/fixtures/transport-v3/v3_session.json` (proposed, copied verbatim
  from `services/opensecret/src/transport_v2/testdata/v3_session.json`)
- `src/transport_v2/key_exchange.rs` (proposed)
- `src/transport_v2/crypto.rs`
- `src/transport_v2/mod.rs`

1. Add `"alloc"` explicitly to `aws-lc-rs`'s features in `sdk/rust/Cargo.toml`
   (`features = ["alloc", "aws-lc-sys", "prebuilt-nasm"]`) so `aws_lc_rs::kem`
   does not depend on transitive feature unification. Verify `sdk/rust/Cargo.lock`
   is unchanged.
2. Copy both JSON fixtures from
   `services/opensecret/src/transport_v2/testdata/` into
   `sdk/rust/tests/fixtures/transport-v3/`. Add unit tests that assert their
   exact SHA-256 digests:
   - `x25519mlkem768.json`:
     `eebc70273d44085f80757e132e229841cbdaa8250a293e8a95d964ec4afa2960`
   - `v3_session.json`:
     `5edc6c57f0a53be66336f50571118f64cc11f0af063f6478eff3be6b4dd75362`
3. Add `src/transport_v2/key_exchange.rs` and wire `pub(super) mod key_exchange;`
   in `src/transport_v2/mod.rs`. Implement:
   - `KeyExchange` trait with `NAME = "X25519MLKEM768"`,
     `CLIENT_SHARE_BYTES = 1216`, `SERVER_SHARE_BYTES = 1120`,
     `type ClientState`, `client_start`, `client_finish`, and
     `#[cfg(test)] fn server_respond`.
   - `X25519MlKem768` using `aws_lc_rs::kem::ML_KEM_768` and `x25519_dalek`
     with RFC 10024 layouts (`mlkem_pk (1184) || x25519_pk (32)`,
     `mlkem_ct (1088) || x25519_pk (32)`, `mlkem_ss (32) || x25519_ss (32)`).
   - Hold `kem::DecapsulationKey` directly in `X25519MlKem768ClientState`
     (avoiding serializing and re-importing 2,400 secret bytes) and use
     `x25519_dalek::EphemeralSecret` on the production path so both the
     private key and shared secret inherit `ZeroizeOnDrop` plus
     `.was_contributory()` with no un-zeroized stack copies. Under `#[cfg(test)]`,
     support building `ClientState` from raw fixture keys (`StaticSecret` +
     `DecapsulationKey::new`).
   - `SharedSecret` wiped on drop (`ZeroizeOnDrop`) and redacting `Debug` for
     both `SharedSecret` and `X25519MlKem768ClientState`.
   - Mark production items not yet called until ticket 002 with
     `#[expect(dead_code, reason = "used by /v3/session in a later change")]`.
4. In `src/transport_v2/crypto.rs`, add:
   - `v3_transcript_hash(request_body: &[u8], server_hello: &[u8]) -> Result<[u8; 32]>`
     using `u32::try_from` for both length prefixes and hashing
     `"opensecret/transport-v3/session/v1" || 0 || u32_be(len(request_body)) || request_body || u32_be(len(server_hello)) || server_hello`.
   - `v3_attestation_user_data(transcript_hash: &[u8; 32]) -> Vec<u8>`
     using `"opensecret/transport-v3/session/v1/transcript" || 0 || transcript_hash`
     (78 bytes).
   - `derive_v3_session(challenge: &[u8; HANDSHAKE_CHALLENGE_BYTES], shared_secret: &[u8], transcript_hash: &[u8; 32]) -> Result<SessionSecrets>`
     rejecting an empty shared secret and deriving `request_key`, `response_key`,
     and `session_id` with the existing V2 HKDF info labels.
5. Add unit tests verifying:
   - Fixture SHA-256 pins for both files.
   - `X25519MlKem768::client_finish` with the fixture's `ml_kem_secret_key` and
     `client_x25519_secret` recovers the exact 64-byte `shared_secret` from
     `x25519mlkem768.json`.
   - Fresh `client_start` + `server_respond` + `client_finish` round-trip
     agrees on a 64-byte secret.
   - Rejections: wrong `server_share` length (1119 and 1121 bytes), low-order
     X25519 peer public keys (both all-zero `[0u8; 32]` and a non-zero order-8
     point from libsodium's blocklist, e.g. `0xe0, 0xeb, 0x7a, 0x7c, ...`),
     1-bit ML-KEM ciphertext flip produces `Ok` with a different shared secret
     (FIPS 203 §7.3 implicit rejection), and empty `shared_secret` rejected by
     `derive_v3_session`.
   - Full `v3_session.json` fixture: `v3_transcript_hash`, 78-byte
     `v3_attestation_user_data`, `client_finish`, and `derive_v3_session`
     reproduce `transcript_hash`, `user_data`, `shared_secret`, `session_id`,
     `request_key`, and `response_key` verbatim, and the derived
     `SessionSecrets` encrypt/open V2 request and response records.
   - Redacted `Debug` output for `SharedSecret` and `X25519MlKem768ClientState`
     contains no key bytes.

## Acceptance criteria

- [ ] `sdk/rust/Cargo.toml` adds only `"alloc"` to existing `aws-lc-rs`
      features, and `sdk/rust/Cargo.lock` is unchanged.
- [ ] `sdk/rust/tests/fixtures/transport-v3/x25519mlkem768.json` and
      `v3_session.json` match the backend fixtures byte-for-byte, and tests
      assert both pinned SHA-256 digests.
- [ ] Tests prove `X25519MlKem768::client_finish` reproduces `shared_secret`
      from `x25519mlkem768.json` and round-trips against `server_respond`,
      while `X25519MlKem768ClientState` holds `kem::DecapsulationKey` and
      `EphemeralSecret` directly on the production path.
- [ ] Tests prove `X25519MlKem768::client_finish` rejects wrong share lengths,
      all-zero `[0u8; 32]`, and a non-zero order-8 X25519 peer point; a 1-bit
      ML-KEM ciphertext flip returns a different shared secret (implicit
      rejection); and `derive_v3_session` rejects an empty secret.
- [ ] Tests prove `v3_transcript_hash`, `v3_attestation_user_data`, and
      `derive_v3_session` match every derived field of `v3_session.json`
      (`transcript_hash`, 78-byte `user_data`, `session_id`, `request_key`,
      `response_key`).
- [ ] Existing `matches_backend_key_and_record_vectors` passes with its
      literals untouched.
- [ ] `just lane sdk-rust` passes (includes `cargo fmt --check`, `clippy -D warnings`,
      `cargo test --lib`, `cargo doc`, and `cargo package --locked --all-features`).

## Validation plan

Inside `nix develop --no-update-lock-file ./sdk`, from `sdk/rust`:

```sh
cargo test --locked --all-features --lib transport_v2 --no-run --timings
cargo test --locked --all-features --lib transport_v2
```

From the repository root:

```sh
just lane sdk-rust
```

## Results

Not started.
