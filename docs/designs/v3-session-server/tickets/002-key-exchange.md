---
id: "002"
status: planned
depends_on: []
blockers: []
os: any
workload: heavy
---

# 002 — The backend runs the X25519MLKEM768 key exchange

## Outcome

The backend can run both halves of `X25519MLKEM768` behind a `KeyExchange`
interface, and its results match an independent implementation and a fixture
generated from fixed seeds.

## Scope

A new module with the `KeyExchange` trait, its `X25519MlKem768`
implementation, the `SharedSecret` type and an error type. The server half is
production code. The client half is for tests and the recovery smoke client.

Left out: JSON, Base64, the transcript, the key schedule and any route. Those
are tickets 003 to 005. No change to the V2 handshake's X25519 code.

## Dependencies and decisions

No earlier ticket. Read "The client makes the ML-KEM key pair", "Where the
code goes" and "Libraries" in the [design](../design.md), and decisions
[D-001](../decisions.md#d-001--the-client-generates-the-ml-kem-key-pair),
[D-002](../decisions.md#d-002--rfc-10024-layouts-with-our-transcript-bound-key-schedule),
[D-007](../decisions.md#d-007--the-key-exchange-sits-behind-one-interface) and
[D-008](../decisions.md#d-008--aws-lc-rs-for-ml-kem).

## Implementation plan

Likely files, in `services/opensecret`:

- `src/transport_v2/key_exchange.rs` (proposed, new)
- `src/transport_v2/mod.rs`, one line to declare the module
- `src/transport_v2/testdata/x25519mlkem768.json` (proposed, new)
- `Cargo.toml` and `Cargo.lock`

1. Add `aws-lc-rs` under `[dependencies]` at the version already in
   `Cargo.lock`, with the features the backend's rustls build already turns
   on, so the lockfile gains no new package for it. Add RustCrypto `ml-kem`
   under `[dev-dependencies]` with whatever feature its deterministic key
   generation and encapsulation need. Check both crates' documentation for the
   locked versions; do not assume an API from memory.
2. Define the trait, `SharedSecret` and `KeyExchangeError` as the design
   sketches them. `SharedSecret` and the client state wipe their bytes on
   drop and do not print them in `Debug`.
3. Implement `X25519MlKem768`:
   - `client_start` makes an ML-KEM-768 key pair and an X25519 key pair and
     returns the 1,216-byte share, ML-KEM public key first.
   - `server_respond` requires exactly 1,216 bytes, encapsulates to the
     ML-KEM public key, makes an X25519 key pair, and returns the 1,120-byte
     share (ciphertext first) with the 64-byte secret, ML-KEM secret first.
   - `client_finish` requires exactly 1,120 bytes, decapsulates, computes
     X25519, and returns the same 64-byte secret.
   - Both halves return an error when the X25519 result is all zero. The
     check covers the X25519 half only.
4. Confirm that a malformed ML-KEM public key is refused. FIPS 203 §7.2
   requires rejecting an encapsulation key whose coefficients are not reduced.
   If `aws-lc-rs` refuses it when the key is imported or used, a test proving
   that is enough. If it does not, add the check.
5. Write a test-only generator that builds the fixture from fixed seeds using
   `ml-kem` for the ML-KEM half and the `x25519_dalek::x25519` function for the
   X25519 half: the seeds, both shares, both component secrets and the 64-byte
   combined secret, as hex. Commit the file it produces.

## Acceptance criteria

- [ ] `X25519MlKem768::NAME` is `"X25519MLKEM768"`, `CLIENT_SHARE_BYTES` is
      1216 and `SERVER_SHARE_BYTES` is 1120.
- [ ] A test runs `client_start`, `server_respond` and `client_finish` in turn
      and both sides hold the same 64-byte secret.
- [ ] A test regenerates the fixture from its seeds and gets the committed
      file's values, so the fixture is produced by code and not by hand.
- [ ] A test feeds the fixture's ciphertext and private keys to the
      `aws-lc-rs` client half and gets the fixture's secret.
- [ ] A test pairs the `aws-lc-rs` server half with an `ml-kem` client and
      both reach the same secret.
- [ ] `server_respond` returns an error for a share of 1,215 or 1,217 bytes,
      for a share whose first three bytes are `0xFF` (ML-KEM coefficients out
      of range), and for a share whose last 32 bytes are zero (an X25519 point
      that gives an all-zero result).
- [ ] `client_finish` returns an error for a share of the wrong length and for
      one whose last 32 bytes are zero.
- [ ] `ml-kem` appears only under `[dev-dependencies]`. `Cargo.lock` gains no
      new package for `aws-lc-rs`.
- [ ] `just lane os-rust` and `just lane deps-opensecret` pass.

## Validation plan

In the pure CI shell, from `services/opensecret`:

```sh
cargo test --locked --all-features transport_v2::key_exchange
```

Then from the repository root: `just lane os-rust` and
`just lane deps-opensecret`.

## Results

Not started.
