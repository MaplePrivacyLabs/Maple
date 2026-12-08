---
id: "001"
status: planned
depends_on: []
blockers: []
os: any
workload: light
---

# 001 — The protocol document specifies the V3 handshake

## Outcome

Someone implementing a client can build the V3 handshake from
`services/opensecret/docs/transport-v2-protocol.md` alone, without reading the
backend source or this design directory.

## Scope

Documentation only. The protocol document gains the V3 handshake and keeps
everything it says about V2.

Left out: any source change, any SDK documentation under `sdk/`, and any
statement that clients already use V3. The backend serves it; clients move
later.

## Dependencies and decisions

None. The contract to write down is in the [design](../design.md), under "What
using it looks like" and "The approach". Decisions
[D-002](../decisions.md#d-002--rfc-10024-layouts-with-our-transcript-bound-key-schedule)
through
[D-006](../decisions.md#d-006--one-extensions-object-on-each-message),
[D-009](../decisions.md#d-009--v3-names-are-not-limited-to-hybrids) and
[D-010](../decisions.md#d-010--the-backend-ships-first) apply.

This directory is deleted before the pull request, so the protocol document
must not link into `docs/designs/`.

## Implementation plan

Likely file: `services/opensecret/docs/transport-v2-protocol.md`. Search the
repository's Markdown for other places that list the handshake routes and
update those that enumerate them.

1. Add a V3 handshake section beside the existing handshake section: the
   request, the response, what `server_hello` decodes to, and the
   `X25519MLKEM768` share layouts with their byte counts.
2. State the rules: selection from the list, one to four entries with no
   repeated name, the `extensions` member, strict parsing of every other
   field, the 16 KiB body cap, and the single plain `400` for every rejection.
3. Give the transcript hash, the three attested fields and the key schedule
   exactly as the design does, including that `public_key` is CBOR null and
   that the labels in the key schedule keep their V2 names.
4. List the checks a client makes, in order: authenticate the attestation
   document and apply the PCR policy first; decode `server_hello` and require
   a key exchange it offered with a share of the right length; recompute the
   transcript hash from the bytes it sent and the `server_hello` bytes it
   received and require `nonce` and `user_data` to match and `public_key` to
   be null; finish the key exchange and reject an all-zero X25519 result;
   derive the keys and require the returned `session_id`.
5. State that a V3 client never falls back to `/v2/session` and never retries
   with a different list, and why.
6. Update the deployment requirements: anything that matches Transport V2
   traffic by path, such as the load-balancer affinity rule the document
   already describes, has to match `/v3/session` too, and once clients that
   speak only V3 exist, a backend rollback target has to serve `/v3/session`.
7. Say plainly that a session from either handshake is the same V2 session.

## Acceptance criteria

- [ ] The document contains the request and response examples, both share
      layouts, the transcript hash, the attestation table and the key schedule,
      and each matches the design character for character where the design
      gives literal strings (`"opensecret/transport-v3/session/v1"`,
      `"opensecret/transport-v3/session/v1/transcript"`, `X25519MLKEM768`,
      1216, 1120, 78, 16 KiB, one to four entries).
- [ ] The client checks are listed in the order above, with attestation
      authentication before anything else in the response is used.
- [ ] The deployment requirements name `/v3/session` wherever they match
      Transport V2 traffic by path.
- [ ] Every statement about `/v2/session` and `/v2/request` that was true
      before is still there and unchanged in meaning.
- [ ] No link in the document points into `docs/designs/`.
- [ ] `just lane repo` passes.

## Validation plan

From the repository root: `just lane repo`. Check every changed link and
anchor by opening its target. Compare each literal against the design by eye;
there is no code to run for this ticket.

## Results

Not started.
