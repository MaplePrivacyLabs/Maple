---
id: "005"
status: planned
depends_on: ["004"]
blockers: []
os: any
workload: heavy
---

# 005 — `POST /v3/session` creates a V2 session

## Outcome

A client can open a session with `POST /v3/session` against a running backend
and then use `/v2/request` with it, and the backend's own recovery smoke
client does exactly that.

## Scope

The route handler, the third route on the gateway router, the widened route
invariant, and the recovery smoke client's move to the V3 handshake.

Left out: any change to how `/v2/session` or `/v2/request` behave, a rate
limit or handshake counter, the SDKs under `sdk/`, and the protocol document
(001).

## Dependencies and decisions

Builds on 004 (`answer_client_hello`). Read "What using it looks like",
"Binding the exchange into the attestation", "Checks the enclave makes" and
"Where the code goes" in the [design](../design.md), and decisions
[D-003](../decisions.md#d-003--a-v3-handshake-on-its-own-path),
[D-005](../decisions.md#d-005--the-attestation-carries-a-hash-of-both-messages-as-sent),
[D-010](../decisions.md#d-010--the-backend-ships-first) and
[D-011](../decisions.md#d-011--limits-on-session-creation-live-in-front-of-the-enclave).

## Implementation plan

Likely files, in `services/opensecret`:

- `src/transport_v2/gateway.rs`
- `src/security_invariants.rs`
- `src/recovery_smoke.rs`
- `scripts/test-recovery-flow.sh` and `docs/dev-shell.md`, only where their
  text names the handshake path

1. Add the handler beside `create_session`. Run the same outer checks in the
   same order: JSON content type, forbidden outer headers, no query string,
   the routing key header, the declared-size check and the bounded body read.
   The cap is a new constant of 16 KiB; the V2 constant stays 4 KiB.
2. Call `answer_client_hello` on the body bytes as read. Require the
   challenge it returns to equal the routing key header, as V2 does. Map every
   failure to the `OuterError` that `/v2/session` uses for a malformed
   request.
3. Request the attestation document with `user_data` from the answer,
   `nonce` set to the challenge, and `public_key` unset. Store the session
   with the same lifetime and replay limits as V2.
4. Respond with `version` 3, `server_hello` as Base64 of the answer's bytes,
   `session_id`, `attestation_document` and `expires_in_seconds`.
5. Add `.route("/v3/session", ...)` to the gateway router and widen the
   gateway entry in `security_invariants.rs` to the three routes.
6. Keep the handler's steps on either side of the attestation call testable
   without an `AppState` or a database; the seam is yours to choose. The live
   path through the real router and mock attestation is covered by the smoke
   client.
7. Move the smoke client's `connect` in `recovery_smoke.rs` to the V3
   handshake using the client half from 002. It checks what a real client
   checks: `nonce` equals the challenge, `user_data` equals the value
   recomputed from the body it sent and the `server_hello` it received,
   `public_key` is CBOR null, and the derived session ID equals the one
   returned. The rest of the smoke flow is unchanged and runs over
   `/v2/request` as before.
8. Remove any `#[expect(dead_code)]` markers left from earlier tickets.

## Acceptance criteria

- [ ] The gateway router serves exactly `/v2/session`, `/v2/request` and
      `/v3/session`, and the invariant test in `security_invariants.rs`
      asserts those three.
- [ ] A test proves a body one byte over 16 KiB is refused with the status V2
      uses for an oversized body, both when `Content-Length` declares it and
      when the body is streamed without one.
- [ ] A test proves each outer check refuses the request before the body is
      parsed: wrong content type, a forbidden outer header, a query string, a
      missing routing key, and a routing key that differs from the challenge.
- [ ] A test proves a request `answer_client_hello` rejects gets the same
      status and body as a malformed `/v2/session` request, with no detail
      about why.
- [ ] A test proves the response has exactly the five fields, `version` is 3,
      and `server_hello` decodes to the answer's bytes.
- [ ] A test proves the attestation request carries the 78-byte `user_data`,
      the challenge as `nonce`, and no `public_key`.
- [ ] A session created through the V3 handler is found by `/v2/request` and
      decrypts a request sealed with the client's derived keys.
- [ ] `bash scripts/test-recovery-flow.sh` passes from `services/opensecret`,
      with the smoke client connecting through `/v3/session` and asserting
      `public_key` is CBOR null in the mock attestation document.
- [ ] `/v2/session` source lines are unchanged apart from code shared with the
      new handler, and no existing test was edited to make it pass.
- [ ] No `#[expect(dead_code)]` marker from this feature remains.
- [ ] `just lane os-rust` passes.

## Validation plan

In the pure CI shell, from `services/opensecret`:

```sh
cargo test --locked --all-features transport_v2::gateway
cargo test --locked --all-features security_invariants
```

From the repository root: `just lane os-rust`.

Then the live check, once, when the change is ready. From
`services/opensecret`:

```sh
bash scripts/test-recovery-flow.sh
```

It builds this checkout, migrates a private temporary PostgreSQL cluster,
starts a loopback backend with mock attestation, runs the smoke client and
removes the state it created. It needs no credentials and does not use your
workspace's own stack, so the two cannot collide. If your workspace's guidance
asks for a different way to run a local backend check, follow that and say so
in your report.

## Results

Not started.
