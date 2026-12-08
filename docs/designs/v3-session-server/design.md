# V3 session handshake: backend

OpenSecret gains `POST /v3/session`, a session handshake that runs X25519 and
ML-KEM-768 together (`X25519MLKEM768`) so that recorded traffic stays private
even if X25519 is later broken. The session it creates is an ordinary Transport
V2 session: `/v2/request`, the record layer, the session lifetime and every
application route stay as they are.

Status: accepted direction, December 8, 2026. Nothing is built. This is the
backend half. The SDKs and the apps move to the new handshake in a later
feature, after the backend is deployed. This directory is a build aid and is
removed in the last commit before the pull request; the lasting contract is
[`transport-v2-protocol.md`](../../../services/opensecret/docs/transport-v2-protocol.md),
which this work updates.

## The problem

Every V2 session's keys come from one ephemeral X25519 exchange. Someone who
records `/v2/session` and `/v2/request` traffic today can decrypt it later if
X25519 is ever broken, and that traffic carries prompts, responses and the
credential inside each envelope.

TLS does not cover it. TLS ends in front of the enclave, at exactly the parties
Transport V2 exists to keep out. The inner handshake is the one place that
protects every client the same way.

This change protects recorded traffic. Who the client is talking to is still
proven by the Nitro attestation chain.

## What using it looks like

A client sends its challenge and a list of key shares, one per key exchange it
is willing to use, in its order of preference:

```http
POST /v3/session
Content-Type: application/json
X-OpenSecret-Routing-Key: <canonical Base64 challenge>

{
  "version": 3,
  "challenge": "<canonical Base64 of 32 bytes>",
  "key_shares": [
    { "key_exchange": "X25519MLKEM768", "key_share": "<canonical Base64 of 1216 bytes>" }
  ]
}
```

The enclave answers:

```json
{
  "version": 3,
  "server_hello": "<Base64 of the JSON bytes below>",
  "session_id": "<32 lowercase hex characters>",
  "attestation_document": "<Base64 Nitro attestation document>",
  "expires_in_seconds": 3600
}
```

`server_hello` is the enclave's half of the handshake, kept as the exact bytes
the enclave produced:

```json
{"key_exchange":"X25519MLKEM768","key_share":"<canonical Base64 of 1120 bytes>"}
```

Each `X25519MLKEM768` share is two values joined end to end with no separator,
in the layout [RFC 10024](https://www.rfc-editor.org/rfc/rfc10024.txt) defines:

```text
client key_share (1216 bytes) =
    client ML-KEM-768 public key (1184) || client X25519 public key (32)

server key_share (1120 bytes) =
    ML-KEM-768 ciphertext (1088) || enclave X25519 public key (32)
```

The client checks the attestation document, derives the same keys, and from
then on uses `/v2/request` exactly as a session from `/v2/session` does.

## Current behavior

- [`create_session`](../../../services/opensecret/src/transport_v2/gateway.rs)
  serves `/v2/session`. It parses a strict three-field JSON body under a 4 KiB
  cap, requires `version == 2`, requires the challenge to equal the
  `X-OpenSecret-Routing-Key` header, runs X25519, asks for an attestation
  document, stores the session and returns four fields.
- [`crypto.rs`](../../../services/opensecret/src/transport_v2/crypto.rs) holds
  the transcript and key schedule. `HandshakeTranscript` is built from fixed
  32-byte keys, and `derive_session_secrets` takes a 32-byte secret and rejects
  an all-zero one.
- The attestation carries the handshake: `nonce` is the challenge, `public_key`
  is the enclave's X25519 key, and `user_data` is a label followed by the
  client's X25519 key. In `AppMode::Local` the document is a mock that writes an
  unset field as CBOR null, as the real NSM does.
- [`security_invariants.rs`](../../../services/opensecret/src/security_invariants.rs)
  pins the gateway router to exactly `/v2/session` and `/v2/request`.
- Nothing in the unit tests creates a session over HTTP. The only clients that
  run a handshake against a live backend are the two SDKs in the `os-sdk-e2e`
  lane and the backend's own
  [`recovery_smoke.rs`](../../../services/opensecret/src/recovery_smoke.rs),
  run by `scripts/test-recovery-flow.sh`.

## The approach

### The client makes the ML-KEM key pair

The client generates an ML-KEM-768 key pair and an X25519 key pair and sends
both public keys. The enclave makes its own X25519 key pair, encapsulates to
the client's ML-KEM key, and returns the ciphertext with its X25519 public key.
The handshake stays at one round trip, and the enclave never holds an ML-KEM
private key, so the session store does not change
([D-001](decisions.md#d-001--the-client-generates-the-ml-kem-key-pair)).

### A V3 handshake over the V2 channel

Only the handshake is V3. It produces the same request key, response key and
session ID the V2 handshake does, and the session is a V2 session from there.
`/v2/session` keeps its request, response and attestation bindings, byte for
byte ([D-003](decisions.md#d-003--a-v3-handshake-on-its-own-path)).

### Selecting from the list

The enclave walks `key_shares` in order and uses the first name it implements.
Names it does not know are skipped, and their shares are not decoded.

- One to four entries, and no name twice.
- If the enclave implements none of them, the request is a `400`.
- A bad share for the chosen entry is a `400`. The enclave does not move on to
  the next entry.

`X25519MLKEM768` is the only name defined. The list exists so that a later key
exchange is one more entry
([D-004](decisions.md#d-004--the-client-offers-a-list-of-key-shares)).

The request and `server_hello` may each carry one `extensions` member, which
must be a JSON object. Its members are ignored for now. Every other field is
strict: an unknown or repeated field is a `400`. The enclave leaves
`extensions` out of the `server_hello` it writes
([D-006](decisions.md#d-006--one-extensions-object-on-each-message)).

### Binding the exchange into the attestation

ML-KEM values are too large for a Nitro attestation field, so the attestation
carries a hash of both messages as sent:

```text
transcript_hash = SHA-256(
    "opensecret/transport-v3/session/v1" || 0 ||
    u32(len(request body)) || request body ||
    u32(len(server_hello)) || server_hello
)
```

`request body` is the HTTP body exactly as received. `server_hello` is the JSON
bytes before they are Base64-encoded into the response. `u32` is a 4-byte
big-endian length.

| Nitro field | Value for a V3 session |
| --- | --- |
| `nonce` | the client's 32-byte challenge, as in V2 |
| `public_key` | unset, which the document carries as CBOR null |
| `user_data` | `"opensecret/transport-v3/session/v1/transcript" \|\| 0 \|\| transcript_hash` (78 bytes) |

Because the hash covers the whole request, the untrusted host cannot swap a
key, drop an entry from the offer or reorder it without the client seeing a
`user_data` mismatch. Hashing the bytes as received means the enclave must keep
the body it read and hash those bytes, never a re-serialized copy
([D-005](decisions.md#d-005--the-attestation-carries-a-hash-of-both-messages-as-sent)).

### Key schedule

```text
IKM = mlkem_shared_secret (32) || x25519_shared_secret (32)

PRK = HKDF-Extract-SHA256(salt = challenge, IKM)

request_key  = Expand(PRK, "opensecret/transport-v2/request-key/v1"  || 0 || transcript_hash, 32)
response_key = Expand(PRK, "opensecret/transport-v2/response-key/v1" || 0 || transcript_hash, 32)
session_id   = Expand(PRK, "opensecret/transport-v2/session-id/v1"   || 0 || transcript_hash, 16)
```

This is the V2 schedule with a longer input and the V3 transcript hash. The
ML-KEM secret goes first, as RFC 10024 specifies for this group. The labels
keep their V2 names because they key the V2 channel
([D-002](decisions.md#d-002--rfc-10024-layouts-with-our-transcript-bound-key-schedule)).

### Checks the enclave makes

The outer checks are the ones `/v2/session` already makes: JSON content type,
no forbidden outer headers, no query string, a routing key header that equals
the challenge, and a bounded body read. The cap for `/v3/session` is 16 KiB.

For the chosen entry the enclave decodes the share as canonical Base64 of
exactly 1,216 bytes. It rejects an ML-KEM public key that fails the
encapsulation key check in
[FIPS 203](https://doi.org/10.6028/NIST.FIPS.203) §7.2, and it rejects an
X25519 result that is all zero. The all-zero check applies to the X25519 half
only. Every rejection is the same plain `400` that `/v2/session` returns, with
no code saying why.

### Where the code goes

The key exchange sits behind one small interface so that the handshake code is
written once against it and a later algorithm is one more implementation
([D-007](decisions.md#d-007--the-key-exchange-sits-behind-one-interface)).
These names are proposed; they are the contract between the tickets, so a
ticket that changes one says so in its report.

```rust
// transport_v2/key_exchange.rs (proposed)
pub(crate) trait KeyExchange {
    const NAME: &'static str;            // "X25519MLKEM768"
    const CLIENT_SHARE_BYTES: usize;     // 1216
    const SERVER_SHARE_BYTES: usize;     // 1120
    type ClientState;                    // private keys, wiped on drop

    fn client_start() -> Result<(Vec<u8>, Self::ClientState), KeyExchangeError>;
    fn server_respond(client_share: &[u8]) -> Result<(Vec<u8>, SharedSecret), KeyExchangeError>;
    fn client_finish(state: Self::ClientState, server_share: &[u8])
        -> Result<SharedSecret, KeyExchangeError>;
}

pub(crate) struct X25519MlKem768;
pub(crate) struct SharedSecret(/* 64 bytes here, wiped on drop */);
```

```rust
// transport_v2/crypto.rs (proposed additions)
pub(crate) fn v3_transcript_hash(request_body: &[u8], server_hello: &[u8]) -> [u8; 32];
pub(crate) fn v3_attestation_user_data(transcript_hash: &[u8; 32]) -> Vec<u8>;
pub(crate) fn derive_v3_session(
    challenge: &[u8; HANDSHAKE_CHALLENGE_BYTES],
    shared_secret: &[u8],  // the chosen key exchange's secret; 64 bytes here
    transcript_hash: &[u8; 32],
) -> Result<SessionSecrets, CryptoError>;
```

```rust
// transport_v2/handshake_v3.rs (proposed)
pub(crate) struct HandshakeAnswer {
    pub(crate) challenge: [u8; HANDSHAKE_CHALLENGE_BYTES],
    pub(crate) server_hello: Vec<u8>,          // the JSON bytes that get hashed
    pub(crate) attestation_user_data: Vec<u8>, // 78 bytes
    pub(crate) secrets: SessionSecrets,
}

/// Everything between reading the body and asking for the attestation document.
pub(crate) fn answer_client_hello(request_body: &[u8]) -> Result<HandshakeAnswer, HandshakeError>;
```

The server half of the interface is production code. The client half exists in
the backend for its tests and for the recovery smoke client, which is the only
V3 client until the SDKs move.

The handler in `gateway.rs` then does the outer checks, calls
`answer_client_hello`, requests an attestation document with `public_key`
unset, stores the session and writes the response. The router gains its third
route and the invariant pins all three.

### Libraries

ML-KEM comes from `aws-lc-rs` (`kem::ML_KEM_768`), which is already in the
backend's lockfile through rustls, so the handshake runs the same ML-KEM code
the backend's TLS connections do. `services/opensecret` lists it as a direct
dependency. X25519 stays on `x25519-dalek`
([D-008](decisions.md#d-008--aws-lc-rs-for-ml-kem)).

`aws-lc-rs` cannot generate a key pair or a ciphertext from fixed inputs, so
deterministic test vectors need a second implementation. RustCrypto's `ml-kem`
does that job as a dev-dependency and never ships in the binary.

### Tests and vectors

Two implementations have to agree in the backend build, and a third joins when
the TypeScript SDK moves, so the vectors are files that later tests can read.

- **Key exchange.** A fixture generated from fixed seeds with `ml-kem` and
  X25519 holds both shares and the shared secret. Tests regenerate it and
  compare, check that the `aws-lc-rs` client half reaches the same secret from
  the fixture's ciphertext, and check that the randomized `aws-lc-rs` server
  half interoperates with the `ml-kem` client half.
- **Transcript and keys.** Fixed messages and a fixed secret give a fixed
  transcript hash, `user_data`, session ID and traffic keys.
- **Whole handshake.** One fixture carries the exact request body bytes, the
  exact `server_hello` bytes and every derived value. The SDKs read the same
  file when they move.
- **Rejections.** A table of malformed requests, each ending in the same `400`.
- **Live.** The recovery smoke client connects through `/v3/session` against a
  real backend with mock attestation.

## Tradeoffs

- **A mode on `/v2/session`.** One path and no invariant change, but V2's
  handshake is a closed shape, `version: 2` would cover two handshakes with
  different attestation bindings, and every later key exchange would be another
  mode.
- **One share where V3 takes a list.** Simpler, but each new key exchange would
  need every enclave updated before the first client could ask for it.
- **Hashing parsed fields.** It does not depend on the exact bytes of the JSON,
  but the definition changes every time a field is added.
- **X-Wing.** The same two algorithms with a single combining hash. It is still
  an IETF draft, and we already bind a transcript, so the RFC layout with our
  schedule is the smaller change.
- **RustCrypto `ml-kem` in production.** Pure Rust and deterministic, but it
  adds crates beside an implementation the backend already ships.

## Open questions

None block the build.

## Supporting documents

- [Decisions](decisions.md)
- [Transport V2 protocol](../../../services/opensecret/docs/transport-v2-protocol.md)
- [RFC 10024](https://www.rfc-editor.org/rfc/rfc10024.txt), the
  `X25519MLKEM768` layouts
- [FIPS 203](https://doi.org/10.6028/NIST.FIPS.203), ML-KEM
- [NIST SP 800-227](https://nvlpubs.nist.gov/nistpubs/SpecialPublications/NIST.SP.800-227.pdf)
  §4.6.3, on binding keys and ciphertexts when combining shared secrets
