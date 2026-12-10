---
id: "002"
status: planned
depends_on: ["001"]
blockers: []
os: any
workload: heavy
---

# 002 — Rust SDK establishes sessions through `POST /v3/session`

## Outcome

`maple-sdk`'s `TransportV2Client::establish` establishes sessions exclusively
via `POST /v3/session` with `X25519MLKEM768`, enforces all five checks from
`transport-v2-protocol.md` §2 in exact order, requires `public_key` to be CBOR
null, never falls back to `/v2/session`, and passes all Rust SDK and Proxy
checks.

## Scope

Included:

- Tightening `public_key` CBOR parsing in `sdk/rust/src/attestation.rs` and
  `parse_mock_attestation` in `sdk/rust/src/transport_v2/client.rs` so non-null,
  non-bytes values (and missing `public_key` in V3 mock documents) are rejected
  rather than silently coerced to `None`.
- Updating `TransportV2Client::establish` in `sdk/rust/src/transport_v2/client.rs`
  to send `POST /v3/session` (`version: 3`, `challenge`, `key_shares`), parse
  the 5-field V3 response and strict `server_hello` JSON (supporting an
  optional `extensions` JSON object), enforce the exact 5-step verification
  order, and remove all `/v2/session` client code and `#[expect(dead_code)]`
  markers left by ticket 001.
- Updating `SessionResponder`, `MeasuredSessionResponder`, and wiremock routes
  in `sdk/rust/src/transport_v2/client.rs`, `sdk/rust/src/client.rs`,
  `sdk/rust/src/client/client_app_tests.rs`, and
  `sdk/rust/src/client/recovery_tests.rs` from `/v2/session` to `/v3/session`.
- Cleaning up unused V2-only handshake helpers in
  `sdk/rust/src/transport_v2/crypto.rs` while keeping V2 record crypto and
  `matches_backend_key_and_record_vectors` intact.

Left out:

- `apps/maple-agent/crates/maple-agent/src/maple_api.rs` (ticket 005).
- TypeScript SDK files (tickets 003 and 004).
- Bumping `maple-sdk` version in `sdk/rust/Cargo.toml`.

## Dependencies and decisions

Depends on [001](001-rust-key-exchange-and-schedule.md). Read "Strict check
order and secret cleanup" in the [design](../design.md), decision
[D-003](../decisions.md#d-003--clients-speak-only-post-v3session-with-no-fallback),
and [`services/opensecret/docs/transport-v2-protocol.md` §2](../../../../services/opensecret/docs/transport-v2-protocol.md#2-establish-a-session-with-the-v3-handshake).

## Implementation plan

Likely files, in `sdk/rust`:

- `src/attestation.rs`
- `src/transport_v2/client.rs`
- `src/transport_v2/crypto.rs`
- `src/client.rs`
- `src/client/client_app_tests.rs`
- `src/client/recovery_tests.rs`

1. In `src/attestation.rs` (`parse_attestation_document`), match `"public_key"`
   strictly: `CborValue::Bytes(b) => Some(b.clone())`, `CborValue::Null => None`,
   and return `Error::AttestationVerificationFailed` for any other CBOR type.
   Track whether `"public_key"` appeared in the map (all real AWS Nitro
   documents and mock documents include it; verify existing
   `nitro_attestation_document_2024-10-28.b64` and `create_mock_attestation_document`
   tests pass). Do not change `AttestationDocument`'s public struct fields.
2. In `src/transport_v2/client.rs`:
   - Serialize the V3 client hello (`version: 3`, canonical Base64 `challenge`,
     `key_shares: [{ key_exchange: "X25519MLKEM768", key_share: <canonical Base64 of 1216B> }]`)
     to exact UTF-8 bytes (`Vec<u8>`) before sending, and pass those exact
     bytes as the HTTP body of `POST {base_url}/v3/session` with
     `Content-Type: application/json` and `X-OpenSecret-Routing-Key`.
   - Parse the outer response strictly (`#[serde(deny_unknown_fields)]`):
     exact five fields `version` (`3`), `server_hello`, `session_id`,
     `attestation_document`, `expires_in_seconds` (`3600`).
   - Enforce the authenticate-before-parse five-step check order:
     1. Authenticate the Nitro attestation document and apply `Pcr0TrustPolicy`
        (or `parse_mock_attestation` on exact HTTP loopback, requiring
        `"public_key"` to be explicitly present as `CborValue::Null`) **before**
        decoding `server_hello` or touching its share.
     2. Decode `server_hello` as canonical padded Base64 (keeping exact raw
        decoded bytes for hashing), recompute
        `v3_transcript_hash(&request_body, &server_hello_bytes)?` and
        `v3_attestation_user_data(&transcript_hash)`, and require
        `document.nonce` to equal `challenge`, `document.user_data` to equal
        the 78-byte expected value, and `document.public_key.is_none()` —
        **before** JSON-parsing `server_hello`.
     3. Parse the authenticated `server_hello` bytes as strict JSON
        (`#[serde(deny_unknown_fields)]`): `key_exchange` must equal an
        offered name (`"X25519MLKEM768"`), `key_share` must decode as canonical
        padded Base64 of 1,120 bytes, and optional `extensions` (if present)
        must be a JSON object (`serde_json::Map<String, Value>`). Reject any
        unknown field, duplicate field, or non-object `extensions`.
     4. Call `X25519MlKem768::client_finish(client_state, &server_share)`,
        rejecting an all-zero X25519 shared secret.
     5. Call `derive_v3_session(&challenge, shared_secret.as_bytes(), &transcript_hash)`
        and require `secrets.session_id() == SessionId::from_str(&response.session_id)?`.
   - Schedule `observe_authenticated_document` only after all five steps pass
     on the remote authenticated branch.
   - Ensure `establish` makes exactly one HTTP request to `/v3/session` and
     never retries `/v2/session` on `400`, `404`, or any other error.
3. Update `SessionResponder` and `MeasuredSessionResponder` in
   `src/transport_v2/client.rs` to answer V3 client hellos using
   `X25519MlKem768::server_respond`, hashing the raw request bytes and raw
   `server_hello` bytes, and writing `public_key: CborValue::Null` and the
   78-byte `user_data` into the mock CBOR attestation document.
4. Update wiremock routes and path assertions in `src/transport_v2/client.rs`,
   `src/client.rs`, `src/client/client_app_tests.rs`, and
   `src/client/recovery_tests.rs` from `/v2/session` to `/v3/session`.
5. Remove V2-only handshake dead code in `src/transport_v2/crypto.rs` (keeping
   record encryption/decryption and `matches_backend_key_and_record_vectors`
   passing with untouched literals) and remove every `#[expect(dead_code)]`
   marker added in ticket 001.
6. Add focused unit tests in `src/transport_v2/client.rs` proving:
   - Check ordering (authenticate-before-parse): an invalid PCR0 or failed
     attestation rejects before `server_hello` is decoded; unauthenticated /
     tampered `server_hello` bytes (even if invalid JSON) fail the attestation
     transcript check in step 2 (`AttestationRejected`) before JSON parsing or
     KEM decapsulation runs; none of those failures schedules release
     observation.
   - Implicit rejection at handshake boundary: flipping 1 bit of the 1,088-byte
     ML-KEM ciphertext (with a matching mock attestation over the flipped
     `server_hello`) causes `client_finish` to yield a different secret and
     fails step 5 (`session_id` mismatch).
   - `server_hello` handling: accepts an optional `extensions: {}` or
     `extensions: {"future": 1}` JSON object and hashes the exact received
     `server_hello` bytes; rejects non-object `extensions` (`null`, `[]`, `1`),
     unknown fields, non-canonical Base64, an unoffered `key_exchange`, and a
     wrong-length `key_share`.
   - Attestation bindings: rejects non-null `public_key` (bytes or integer),
     missing `public_key` in mock document, wrong `nonce`, wrong `user_data`
     (including a tampered request body or `server_hello` whitespace delta),
     and mismatched `session_id`.
   - No fallback: an outer `400` or `404` from `/v3/session` fails closed after
     exactly one request and never hits `/v2/session`.
   - No `/v2/session` string remains anywhere under `sdk/rust/src/`.

## Acceptance criteria

- [ ] `TransportV2Client::establish` sends `POST /v3/session` with exact
      `version: 3`, `challenge`, `key_shares: [{ key_exchange: "X25519MLKEM768", ... }]`,
      and `X-OpenSecret-Routing-Key`, with no outer credentials or redirects.
- [ ] Unit tests prove the authenticate-before-parse 5-step check order: Nitro
      authentication + PCR policy run before `server_hello` decoding, and
      `nonce`/`public_key`/`user_data` transcript binding rejects unauthenticated
      `server_hello` bytes before JSON parsing or KEM decapsulation.
- [ ] Unit tests prove `public_key` must be CBOR null (bytes, non-null types,
      and missing `public_key` are rejected), `nonce` must equal `challenge`,
      `user_data` must equal the 78-byte transcript binding computed over exact
      sent request body bytes and raw received `server_hello` bytes, and a
      1-bit ML-KEM ciphertext flip fails `session_id` verification.
- [ ] Unit tests prove `server_hello` accepts an optional `extensions` JSON
      object and rejects non-object `extensions`, unknown fields, unoffered
      `key_exchange`, wrong `key_share` length, and non-canonical Base64.
- [ ] Unit tests prove a `400` or `404` on `/v3/session` fails closed after one
      attempt with no fallback to `/v2/session`.
- [ ] No `#[expect(dead_code)]` marker from ticket 001 remains, and
      `git grep "/v2/session" sdk/rust/src/` returns no matches.
- [ ] `just lane sdk-rust`, `just lane deps-sdk`, and `just lane proxy` pass.

## Validation plan

Inside `nix develop --no-update-lock-file ./sdk`, from `sdk/rust`:

```sh
cargo test --locked --all-features --lib --no-run --timings
cargo test --locked --all-features --lib
```

From the repository root:

```sh
just lane sdk-rust
just lane deps-sdk
just lane proxy
```

## Results

Not started.
