---
id: "004"
status: planned
depends_on: ["002", "003"]
blockers: []
os: any
workload: heavy
---

# 004 — The backend answers a V3 client hello

## Outcome

One function takes the bytes of a `/v3/session` request body and returns
everything the route needs to finish a session: the `server_hello` bytes, the
attestation `user_data` and the session secrets. A complete handshake has a
committed vector that later SDK work can read.

## Scope

A new module that parses and validates the request, selects a key exchange,
runs the server half, writes `server_hello`, and derives the session. It is a
pure function of the body bytes plus fresh randomness: no HTTP, no attestation
call, no session store.

Left out: headers, the body cap, the routing key comparison, the attestation
document, the session store, the router and the invariant. Those are 005.

## Dependencies and decisions

Builds on 002 (`KeyExchange`, `X25519MlKem768`) and 003 (the transcript and
key functions). Read "Selecting from the list", "Checks the enclave makes" and
"Where the code goes" in the [design](../design.md), and decisions
[D-004](../decisions.md#d-004--the-client-offers-a-list-of-key-shares),
[D-005](../decisions.md#d-005--the-attestation-carries-a-hash-of-both-messages-as-sent),
[D-006](../decisions.md#d-006--one-extensions-object-on-each-message) and
[D-009](../decisions.md#d-009--v3-names-are-not-limited-to-hybrids).

## Implementation plan

Likely files, in `services/opensecret`:

- `src/transport_v2/handshake_v3.rs` (proposed, new)
- `src/transport_v2/mod.rs`, one line to declare the module
- `src/transport_v2/gateway.rs`, only if `decode_canonical_fixed` has to
  become visible to the new module
- `src/transport_v2/testdata/v3_session.json` (proposed, new)

1. Parse the body with strict types. The top level allows exactly `version`,
   `challenge`, `key_shares` and an optional `extensions`. An entry allows
   exactly `key_exchange` and `key_share`, both strings. `extensions` must be
   a JSON object; its members are ignored. An unknown field, a repeated field
   or a wrong type is an error.
2. Validate: `version` is 3; the challenge is canonical Base64 of 32 bytes,
   decoded the way `/v2/session` decodes it; the list has one to four entries;
   no `key_exchange` name appears twice.
3. Select the first entry whose name is implemented. Skip unknown names
   without decoding their shares. If none is implemented, return an error.
4. Decode the chosen share as canonical Base64 of exactly
   `CLIENT_SHARE_BYTES` and call `server_respond`. Any failure is an error;
   never try a later entry.
5. Write `server_hello` as compact JSON with exactly two members in this
   order, `key_exchange` then `key_share`, the share in canonical Base64.
   Keep those bytes; they are what gets hashed and what the route encodes.
6. Compute the transcript hash from the body bytes exactly as received and
   the `server_hello` bytes, then the `user_data` and the session secrets
   through the functions from 003.
7. Return `HandshakeAnswer`. The error type carries no detail to the caller
   that the route could leak; the route turns every error into the same `400`.
8. Remove the `#[expect(dead_code)]` markers on the items from 002 and 003
   that this module now calls.
9. Add the whole-handshake fixture: fixed challenge and seeds in; the exact
   request body bytes, the exact `server_hello` bytes, the transcript hash,
   the `user_data`, both component secrets, the session ID and both traffic
   keys out. Generate it with test code that reuses the deterministic
   generator from 002, and commit the file.

## Acceptance criteria

- [ ] A test builds a request with the client half from 002, calls
      `answer_client_hello`, finishes the exchange on the client side from the
      returned `server_hello`, derives the session from the same transcript,
      and gets the same session ID and working traffic keys in both
      directions.
- [ ] `server_hello` is exactly
      `{"key_exchange":"X25519MLKEM768","key_share":"<Base64>"}` with a share
      that decodes to 1,120 bytes.
- [ ] With the list `[{"key_exchange":"UNKNOWN","key_share":"!!not base64!!"},
      {X25519MLKEM768 entry}]` the handshake succeeds and chooses
      `X25519MLKEM768`.
- [ ] The same request with different whitespace in the body gives a
      different transcript hash, which proves the bytes as received are what
      is hashed.
- [ ] A request carrying `"extensions": {"future": 1}` succeeds. A request
      carrying `"extensions": []` fails.
- [ ] Each of these returns an error: `version` 2; a missing field; an unknown
      top-level field; an unknown field in an entry; a repeated top-level
      field; a challenge of 31 bytes; a challenge in non-canonical Base64; an
      empty list; five entries; the same name twice; only unknown names; a
      chosen share of the wrong length; a chosen share in non-canonical
      Base64; a chosen share whose first three bytes are `0xFF`; a chosen
      share whose last 32 bytes are zero.
- [ ] With a bad `X25519MLKEM768` entry first and nothing else implemented
      after it, the result is an error and no later entry is tried.
- [ ] A test regenerates the fixture from its seeds and matches the committed
      file, and a test recomputes the transcript hash, `user_data`, session ID
      and traffic keys from the fixture's message bytes and secrets with the
      production functions.
- [ ] `just lane os-rust` passes.

## Validation plan

In the pure CI shell, from `services/opensecret`:

```sh
cargo test --locked --all-features transport_v2::handshake_v3
```

Then from the repository root: `just lane os-rust`.

## Results

Not started.
