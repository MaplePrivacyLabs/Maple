# V3 session handshake decisions

Significant accepted choices for the [V3 session handshake](design.md).

## D-001 — The client generates the ML-KEM key pair

Accepted: 2026-12-06

**Choice:** The client makes the ML-KEM-768 key pair and sends the public key.
The enclave encapsulates and returns the ciphertext.

**Why:** It keeps the handshake at one round trip and the enclave stateless
while it runs. The other direction needs a second round trip or half-open
sessions that each hold a private key for a caller who has proven nothing.

**Tradeoff:** The request grows to about 1.8 KB.

## D-002 — RFC 10024 layouts with our transcript-bound key schedule

Accepted: 2026-12-06

**Choice:** Key shares use the `X25519MLKEM768` byte layouts and secret order
from RFC 10024. The secrets feed the existing HKDF schedule, with the V3
transcript hash in every `info`.

**Why:** RFC 10024 says its analysis relies on the TLS transcript, and NIST
SP 800-227 §4.6.3 recommends binding both ciphertexts and both public keys. Our
transcript hash covers all of them. X-Wing was the alternative; it is still a
draft and we already bind a transcript.

**Tradeoff:** The construction is ours and not a standard KEM combiner.

## D-003 — A V3 handshake on its own path

Accepted: 2026-12-07

**Choice:** The hybrid handshake is `POST /v3/session` with `version: 3`. It
creates a V2 session. `/v2/session` is not changed.

**Why:** V2's handshake is a closed shape at both ends. A separate path lets
classical and hybrid handshakes be told apart by path, gives the attested label
its own name, and makes retiring the classical handshake the removal of a path.

**Tradeoff:** The route invariant grows to three routes, and anything that
matches Transport V2 by path has to learn `/v3/session`.

## D-004 — The client offers a list of key shares

Accepted: 2026-12-07

**Choice:** `key_shares` is a list of one to four entries with no repeated
name. The enclave uses the first name it implements, skips names it does not
know, and never moves past a bad share for the entry it chose.

**Why:** A later key exchange is one more entry, and a client can offer a new
one ahead of an old one and work against either backend.

**Tradeoff:** A client pays to generate a key pair for every entry it offers.

## D-005 — The attestation carries a hash of both messages as sent

Accepted: 2026-12-07

**Choice:** `user_data` is a label and the SHA-256 of the request body and
`server_hello`, each prefixed by its 4-byte big-endian length. `nonce` is the
challenge. `public_key` is unset.

**Why:** The ML-KEM values do not fit in an attestation field. Hashing the
messages whole binds the offer, the choice, both shares and any field added
later, without redefining the transcript.

**Tradeoff:** The enclave has to hash the exact bytes it received, and nothing
between client and enclave may rewrite the body. `/v2/request` already relies
on the same thing.

## D-006 — One `extensions` object on each message

Accepted: 2026-12-07

**Choice:** The request and `server_hello` may each carry one `extensions`
object. Its members are ignored for now. Every other field is strict. The
enclave does not write `extensions` in its own `server_hello`.

**Why:** Later options have a place to go without a new handshake version, and
the transcript hash already covers them.

**Tradeoff:** One deliberately loose field in an otherwise strict message.

## D-007 — The key exchange sits behind one interface

Accepted: 2026-12-06

**Choice:** A `KeyExchange` trait with a name, share lengths, and
`client_start`, `server_respond` and `client_finish`. The handshake picks an
implementation by name at compile time. There is no registry or runtime
setting.

**Why:** X25519 is written directly into the V2 handshake today. Behind an
interface, a later algorithm is one implementation plus its vectors.

**Tradeoff:** A little indirection for a single implementation today.

## D-008 — `aws-lc-rs` for ML-KEM

Accepted: 2026-12-06

**Choice:** ML-KEM-768 comes from `aws-lc-rs`. RustCrypto `ml-kem` is a
dev-dependency used only to produce deterministic vectors.

**Why:** `aws-lc-rs` is already built into the backend through rustls, so no
new production crate is added.

**Tradeoff:** `aws-lc-rs` cannot run from fixed randomness, so the vectors need
the second implementation.

## D-009 — V3 names are not limited to hybrids

Accepted: 2026-12-07

**Choice:** The list does not restrict what kind of key exchange a name stands
for. That is decided when a name is added. `X25519MLKEM768` is the only name
defined, and V3 defines no name for X25519 alone.

**Why:** A later entry may be a stronger hybrid or ML-KEM alone, and a rule
written now would only have to be undone.

**Tradeoff:** Nothing in the protocol stops a weak name from being added; that
is a review matter.

## D-010 — The backend ships first

Accepted: 2026-12-07

**Choice:** The backend serves `/v3/session` beside `/v2/session` before any
client uses it. Clients move in a later change and then use only `/v3/session`,
with no fallback.

**Why:** A refusal from an older server is unsigned, so a client that fell back
on seeing one could be pushed to X25519 by the party recording the traffic.
With the backend first, no client needs a fallback.

**Tradeoff:** Two changes in order, and released clients stay on X25519 until
they update.

## D-011 — Limits on session creation live in front of the enclave

Accepted: 2026-12-07

**Choice:** This change adds no rate limit or handshake counter inside the
enclave. `/v3/session` gets the same outer checks as `/v2/session` and a
16 KiB body cap.

**Why:** Whatever sits in front of the enclave can already drop every request,
so letting it limit them gives it nothing new, and the two paths can be counted
there by path.

**Tradeoff:** The enclave relies on its deployment for the limit.

## D-012 — The design directory is removed before the pull request

Accepted: 2026-12-08

**Choice:** `docs/designs/v3-session-server/` is deleted in the last commit
before the pull request. The protocol document carries the lasting contract.

**Why:** The repository has no design-doc location, and a second copy of the
wire contract would drift from the protocol document.

**Tradeoff:** The reasoning here does not stay in this repository.
