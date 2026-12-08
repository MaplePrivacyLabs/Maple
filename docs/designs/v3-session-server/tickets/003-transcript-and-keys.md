---
id: "003"
status: planned
depends_on: []
blockers: []
os: any
workload: heavy
---

# 003 — The backend derives V3 session keys from a transcript

## Outcome

Given a request body, a `server_hello`, a challenge and a shared secret, the
backend computes the V3 transcript hash, the attestation `user_data` and the
same kind of `SessionSecrets` a V2 session uses, and fixed inputs give fixed
outputs.

## Scope

Three functions in `transport_v2/crypto.rs` and their tests.

Left out: the key exchange (002), JSON and Base64 (004), and the route (005).
The V2 transcript, `attestation_user_data` and `derive_server_session` keep
their behavior and their outputs.

## Dependencies and decisions

No earlier ticket. This ticket takes the shared secret as a byte slice, so it
does not need the key exchange module. Read "Binding the exchange into the
attestation", "Key schedule" and "Where the code goes" in the
[design](../design.md), and decisions
[D-002](../decisions.md#d-002--rfc-10024-layouts-with-our-transcript-bound-key-schedule)
and
[D-005](../decisions.md#d-005--the-attestation-carries-a-hash-of-both-messages-as-sent).

## Implementation plan

Likely file: `services/opensecret/src/transport_v2/crypto.rs`.

1. Add `v3_transcript_hash(request_body, server_hello) -> [u8; 32]`:
   SHA-256 over `"opensecret/transport-v3/session/v1"`, one zero byte, the
   4-byte big-endian length of the request body, the request body, the 4-byte
   big-endian length of `server_hello`, and `server_hello`.
2. Add `v3_attestation_user_data(transcript_hash) -> Vec<u8>`:
   `"opensecret/transport-v3/session/v1/transcript"`, one zero byte, and the
   hash. It is 78 bytes.
3. Add `derive_v3_session(challenge, shared_secret, transcript_hash)`. It runs
   the existing schedule: HKDF-Extract with the challenge as salt and the
   secret as input, then the three existing labels, each followed by a zero
   byte and the transcript hash. Share the HKDF code with
   `derive_session_secrets` so there is one schedule, with the V2 function
   still passing its own transcript digest.
4. The all-zero check stays where it is for V2. `derive_v3_session` rejects an
   empty secret and does not test the secret for zero; the key exchange owns
   that check for its X25519 half.
5. Add a vector test with literal expected values, in the style of
   `deterministic_key_and_record_vector`.

## Acceptance criteria

- [ ] A test with a fixed request body, `server_hello`, challenge and 64-byte
      secret asserts literal hex for the transcript hash, the `user_data`
      bytes, the session ID, the request key and the response key.
- [ ] The transcript hash changes when one byte moves from the end of the
      request body to the start of `server_hello`, which proves the length
      prefixes separate the two.
- [ ] `v3_attestation_user_data` returns 78 bytes that start with the label
      and a zero byte.
- [ ] A session derived with `derive_v3_session` encrypts and decrypts a
      request record and a response record with the existing `SessionSecrets`
      methods.
- [ ] The same inputs with the V2 domain label give a different hash, so a V3
      transcript cannot equal a V2 one.
- [ ] `deterministic_key_and_record_vector` and the other existing tests in
      `crypto.rs` pass with their literals unchanged.
- [ ] `just lane os-rust` passes.

## Validation plan

In the pure CI shell, from `services/opensecret`:

```sh
cargo test --locked --all-features transport_v2::crypto
```

Then from the repository root: `just lane os-rust`.

## Results

Not started.
