# V3 session handshake: clients

Move Maple's TypeScript SDK, Rust SDK, and test harnesses that open a Transport
V2 session from `POST /v2/session` to `POST /v3/session` with `X25519MLKEM768`.
Every session established by the new handshake is an ordinary Transport V2
session, so `/v2/request`, encrypted framing, session serialization, and
recovery rules stay unchanged.

Status: ready for approval, December 10, 2026. Nothing is built yet. The
backend half lives in PR #1791 (`feat/v3-session-server` at `40abc6a5d`, held
open pending local SDK end-to-end verification); its design and decisions are
in that branch's history at commit `6af7afef` (originally `bd41f9b7` before
rebase). This directory is a build aid and is removed in the last commit before
the pull request ([D-006](decisions.md#d-006--retire-the-design-directory-before-the-pull-request)).
The lasting wire contract is
[`services/opensecret/docs/transport-v2-protocol.md`](../../../services/opensecret/docs/transport-v2-protocol.md)
section 2.

## The problem

PR #1791 adds `POST /v3/session` to OpenSecret alongside `POST /v2/session`,
but until clients switch, every real session still derives its keys from
classical X25519 alone. Recorded ciphertext stays exposed to a future break of
X25519 until the SDKs and the applications built on them move to
`X25519MLKEM768`.

Per backend decision D-010, clients switch cleanly to `/v3/session` with no
fallback to `/v2/session`. An outer `400` or `404` is unauthenticated, so any
fallback would let an intermediary force a classical downgrade. That makes
release ordering load-bearing: no client carrying this change may ship before
every production enclave serves `/v3/session`.

## What using it looks like

Nothing in either SDK's public API changes. Callers still use
`OpenSecretProvider` / `OpenSecretDeveloper` (TypeScript) and
`OpenSecretClient::perform_attestation_handshake` (Rust), and every application
call still travels over `/v2/request`.

On the wire, establishing a session changes only the initial `POST`:

```text
Client                                                    OpenSecret enclave
  |-- generate 32B challenge, ML-KEM-768 + X25519 pairs
  |-- serialize exact UTF-8 request body (version: 3, key_shares: [X25519MLKEM768])
  |
  |-- POST /v3/session (Content-Type: application/json, X-OpenSecret-Routing-Key) -->
  |                                                                                 |
  |                                    parse offer, encapsulate ML-KEM-768 + X25519 |
  |                                    hash raw request_body || raw server_hello    |
  |                                    Nitro attest (nonce, user_data, public_key=null)
  |                                                                                 |
  |<-- 200 OK { version: 3, server_hello, session_id, attestation_document, expires_in_seconds }
  |
  |-- 1. authenticate Nitro attestation & apply approved-PCR policy
  |-- 2. canonical Base64-decode server_hello; hash exact sent request_body + raw server_hello;
  |      verify nonce, 78B user_data, and public_key == CBOR null (authenticate before JSON-parsing)
  |-- 3. strictly JSON-parse server_hello (optional extensions object); check offered exchange & share length
  |-- 4. decapsulate ML-KEM-768 + X25519 (reject all-zero X25519), IKM = mlkem_ss || x25519_ss
  |-- 5. derive request_key, response_key, session_id; require derived session_id == response.session_id
  |-- wipe ephemeral keys & secrets; use ordinary /v2/request from here on
```

The exact wire format, field bounds, key share byte layouts, transcript
framing, and HKDF labels are defined in
[`transport-v2-protocol.md` §2](../../../services/opensecret/docs/transport-v2-protocol.md#2-establish-a-session-with-the-v3-handshake).

## Boundaries and trust

- **What this leaves out:** `/v2/request` framing and record encryption,
  `SerializedTransportV2Session` (stays `version: 2`), session recovery hints,
  approved PCR0 values, backend code under `services/opensecret/`, SDK package
  version bumps, npm/crates publishing, and `apps/maple-auth`'s pinned
  `@mapleai/sdk` `4.1.1`.
- **Who it defends against:** an untrusted network path, TLS terminator,
  reverse proxy, load balancer, or enclave host — both a passive recorder
  trying to decrypt captured traffic if X25519 is later broken and an active
  attacker tampering with `key_shares` or `server_hello`, forging outer
  `400`/`404` errors to induce a `/v2/session` downgrade, replaying an old
  attestation document, or supplying small-order X25519 points or malformed
  CBOR/JSON before attestation succeeds.
- **Who and what it trusts:** the local client runtime and its CSPRNG, the AWS
  Nitro attestation chain paired with the caller's configured approved-PCR0
  policy (which authenticates the enclave and the raw V3 transcript bytes
  before `server_hello` JSON is parsed), the attested enclave once its PCR0
  passes, and—on exact HTTP loopback development URLs only—the local mock
  attestation document. Hardening against a compromised local client process
  or an approved enclave is out of scope.

## Current behavior and inventory

An audit of `origin/master` found every place that opens a Transport V2 session
or speaks the session handshake in tests:

- **TypeScript SDK (`sdk/src/lib/transportV2/`):**
  [`client.ts`](../../../sdk/src/lib/transportV2/client.ts) sends `POST /v2/session`
  with an X25519 public key from `tweetnacl`, checks `nonce`, `public_key`, and
  the V2 `user_data` binding inside
  `verifyTransportV2AttestationDocumentWithDependencies`, and derives keys in
  [`crypto.ts`](../../../sdk/src/lib/transportV2/crypto.ts). Its unit tests live
  in [`transportV2.test.ts`](../../../sdk/src/lib/test/transportV2.test.ts) and
  [`releaseEvidenceObservation.test.ts`](../../../sdk/src/lib/test/releaseEvidenceObservation.test.ts).
  `sdk/src/lib/attestation.ts` already parses `public_key` with
  `z.nullable(z.instanceof(Uint8Array))`, which accepts CBOR null and rejects
  missing or wrong-typed values.
- **Rust SDK (`sdk/rust/src/transport_v2/`):**
  [`client.rs`](../../../sdk/rust/src/transport_v2/client.rs) sends
  `POST /v2/session` with an X25519 key from `x25519-dalek`, authenticates the
  Nitro document (or parses mock CBOR on exact loopback), validates `nonce`,
  `user_data`, and `public_key`, and derives keys in
  [`crypto.rs`](../../../sdk/rust/src/transport_v2/crypto.rs). Wiremock session
  helpers and `/v2/session` routes appear in `transport_v2/client.rs`,
  [`client.rs`](../../../sdk/rust/src/client.rs),
  [`client/client_app_tests.rs`](../../../sdk/rust/src/client/client_app_tests.rs),
  and [`client/recovery_tests.rs`](../../../sdk/rust/src/client/recovery_tests.rs).
  One subtle gap in the current Rust parser: both
  `AttestationVerifier::parse_attestation_document` in
  [`sdk/rust/src/attestation.rs`](../../../sdk/rust/src/attestation.rs) and
  `parse_mock_attestation` in `sdk/rust/src/transport_v2/client.rs` coerce any
  non-`Bytes` `public_key` (or an absent key) to `None`. V3 requires
  `public_key` to be CBOR null, so both parsers need to distinguish `CborValue::Null`
  from missing or malformed values.
- **Maple Agent (`apps/maple-agent/`):** production code delegates to
  `maple-sdk` (`path = "../../sdk/rust"`). Its unit-test harness in
  [`apps/maple-agent/crates/maple-agent/src/maple_api.rs`](../../../apps/maple-agent/crates/maple-agent/src/maple_api.rs)
  (`refresh_then_stall_fixture`) runs a local Axum mock server answering
  `POST /v2/session` and `POST /v2/request`. That mock server must move to
  `POST /v3/session` so Agent's tests pass against the V3 `maple-sdk`.
- **Maple Research (`apps/maple-research/`):** the web frontend consumes
  `@mapleai/sdk` via `file:../../../sdk`, and the Tauri shell consumes
  `maple-sdk` via `path = "../../../../sdk/rust"`. Neither implements its own
  handshake or mocks `/v2/session`. Because `sdk/package.json` gains a
  dependency, `apps/maple-research/frontend/bun.lock` must update alongside
  `sdk/bun.lock` so `scripts/prepare-frontend-deps.sh`'s frozen install stays
  green.
- **Maple Proxy (`proxy/`):** delegates to `maple-sdk` via `[patch.crates-io]`
  (`path = "../sdk/rust"`). No handshake code or `/v2/session` mocks of its own.
- **Maple Auth (`apps/maple-auth/`):** pins published `@mapleai/sdk` `4.1.1`
  (per [`docs/sdk-publishing.md`](../../../docs/sdk-publishing.md)). It is
  unaffected by this PR and moves later when a new `@mapleai/sdk` version is
  published and Auth's pin is bumped.
- **Backend smoke client (`services/opensecret/src/recovery_smoke.rs`):**
  already moved to `/v3/session` in PR #1791.

No other code in `apps/`, `proxy/`, `sdk/`, or `services/` opens a Transport V2
session.

## The approach

### Same shape as the backend

Both SDKs mirror the backend's split so the crypto and wire checks are easy to
audit side by side:

- **Key exchange module** (`sdk/rust/src/transport_v2/key_exchange.rs` and
  `sdk/src/lib/transportV2/keyExchange.ts`): a small `KeyExchange` interface
  with `NAME`, `CLIENT_SHARE_BYTES`, `SERVER_SHARE_BYTES`, `clientStart`, and
  `clientFinish` (plus test-only `serverRespond` for mock servers and vector
  tests). `X25519MLKEM768` is the single implementation today, using the RFC
  10024 byte layouts (1,216-byte client share, 1,120-byte server share, 64-byte
  combined secret with ML-KEM first).
- **V3 transcript and key schedule** in each SDK's existing `crypto` module:
  `v3_transcript_hash` / `v3TranscriptHash`, `v3_attestation_user_data` /
  `v3AttestationUserData`, and `derive_v3_session` /
  `deriveTransportV3SessionKeys`. The V2 record encryption, decryption, and
  deterministic record vector tests stay intact because the post-handshake
  channel is still Transport V2.
- **Client handshake in `TransportV2Client`**: sends `POST /v3/session` with
  `version: 3`, the canonical Base64 challenge (matching
  `X-OpenSecret-Routing-Key`), and a single-entry `key_shares` list for
  `X25519MLKEM768`. It retains the exact UTF-8 request body bytes it sent so
  step 3 hashes those exact bytes rather than re-serializing.

### Strict check order and secret cleanup

Both clients follow an authenticate-before-parse five-step order (matching
`transport-v2-protocol.md` §2 and the PR #1791 review clarification) and stop
at the first failure:

1. **Authenticate and gate PCRs first.** On remote URLs, verify the Nitro COSE
   signature, certificate chain, device-clock validity, and configured PCR0
   policy before decoding `server_hello` or running any KEM math. On exact HTTP
   loopback development URLs, parse the mock CBOR document and skip
   signature/PCR checks, exactly as V2 does.
2. **Decode `server_hello` bytes and verify all three attestation bindings.**
   Decode `server_hello` as canonical padded Base64, keeping the raw decoded
   bytes untouched. Recompute `transcript_hash` from the exact sent request
   body bytes and raw decoded `server_hello` bytes (with checked `u32` length
   prefixes). Require `document.nonce` to equal the 32-byte challenge,
   `document.user_data` to equal the 78-byte V3 transcript binding, and
   `document.public_key` to be CBOR null (not bytes, not another CBOR type, and
   not missing). No JSON parser touches `server_hello` until the Nitro
   attestation and transcript hash authenticate those exact bytes.
3. **Parse and validate `server_hello` JSON.** Parse the authenticated
   `server_hello` bytes as strict UTF-8 JSON: require `key_exchange` to name an
   entry offered in the request (`"X25519MLKEM768"`), `key_share` to decode as
   canonical padded Base64 of 1,120 bytes, allow an optional `extensions` JSON
   object (rejecting `null`, arrays, or primitives), and reject unknown or
   duplicate fields.
4. **Finish `X25519MLKEM768`.** Decapsulate the 1,088-byte ML-KEM-768 ciphertext
   and run X25519 on the 32-byte server public key, rejecting an all-zero
   X25519 shared secret (covering both `[0u8; 32]` and non-zero small-order
   points). Concatenate `mlkem_ss || x25519_ss`.
5. **Derive and confirm session ID.** Derive `request_key`, `response_key`, and
   `session_id` with `salt = challenge` and `transcript_hash`. Require the
   derived `session_id` to equal `response.session_id` (which also catches
   ML-KEM implicit rejection on a corrupted ciphertext). Only after all five
   steps succeed, schedule background release-evidence observation (for remote,
   non-static-allowlist enclaves).

In Rust, `X25519MlKem768ClientState` holds `aws_lc_rs::kem::DecapsulationKey`
and `x25519_dalek::EphemeralSecret` directly so the 2,400-byte decapsulation
key is never serialized and re-imported and X25519 keys/secrets inherit
`ZeroizeOnDrop` plus `.was_contributory()` without raw stack copies. Combined
secrets and transcript scratch buffers wipe on drop (`ZeroizeOnDrop` /
`Zeroizing`). In TypeScript, ephemeral ML-KEM decapsulation keys, X25519
private keys, both shared secrets, and transcript/key scratch buffers are wiped
in a `finally` block (`.fill(0)`).

On any non-200 outer response, redirect, wrong content type, timeout, or
verification failure, `establish` fails closed after one request. It never
retries with `/v2/session` or with an altered `key_shares` list.

### Libraries and dependency scan

- **Rust SDK (`sdk/rust`):** ML-KEM-768 comes from `aws-lc-rs`
  (`aws_lc_rs::kem::ML_KEM_768`), matching backend D-008. `sdk/rust/Cargo.toml`
  already lists `aws-lc-rs` with `aws-lc-sys` and `prebuilt-nasm` (locked at
  `1.19.0` in `sdk/rust` and `proxy`, `1.18.1` in Research Tauri, `1.18.0` in
  Maple Agent); ticket 001 adds `"alloc"` explicitly to its feature list so
  `kem` does not rely on transitive feature unification. X25519 stays on
  `x25519-dalek`. Zero new crates are added to `sdk/rust/Cargo.toml`;
  `apps/maple-agent/crates/maple-agent/Cargo.toml` adds `aws-lc-rs` to
  `[dev-dependencies]` only for its `maple_api.rs` test server, reusing the
  `1.18.0` version already in `apps/maple-agent/Cargo.lock`
  ([D-002](decisions.md#d-002--use-existing-aws-lc-rs-for-rust-ml-kem-768)).
- **TypeScript SDK (`sdk`):** ML-KEM-768 comes from `@noble/post-quantum`
  `0.8.0`, imported via `@noble/post-quantum/ml-kem.js` (`ml_kem768`). X25519
  stays on `tweetnacl`
  ([D-001](decisions.md#d-001--noblepost-quantum-080-for-typescript-ml-kem-768)).

Pre-design package scan of `@noble/post-quantum@0.8.0` and its two runtime
dependencies (`@noble/hashes@2.5.0`, `@noble/curves@2.5.0`), run December 9,
2026:

- **Release & provenance:** all three were published `2026-12-08` by
  `paulmillr`, MIT-licensed, with no install or lifecycle scripts. Each
  tarball's SHA-512 matched npm's integrity SRI (`@noble/post-quantum@0.8.0`:
  `sha512-9ce7fJde2iItyW7zUS4GH3d3xhOshmLs9+a7Lv1nKyNELuLs0ylq9+wT6ASuERGjac0wH0MqaNlMcCAJRDYAtw==`).
  npm hosts SLSA v1 provenance attestations for all three pointing to
  `paulmillr/noble-{post-quantum,hashes,curves}` release tags via
  `.github/workflows/release.yml` (commits `1cafc45f...`, `c8d739c1...`,
  `1c5358ee...`; payloads were inspected, Sigstore signatures were not
  independently verified).
- **Source scan:** all packaged `.js` and `src/*.ts` files across all three
  packages were scanned for `eval`, `new Function`, dynamic `import(`,
  `require(`, `fetch`, `http`/`net`, `fs`, `child_process`, and
  `process.env`/`process.exit`. `@noble/post-quantum@0.8.0` and
  `@noble/hashes@2.5.0` had zero hits; `@noble/curves@2.5.0` had only
  polynomial `eval(a, x)` methods in `abstract/{fft,frost}.js` and local
  WebCrypto key-import helpers in `webcrypto.js`. In `0.8.0`, `ml-kem.js`
  imports only `@noble/hashes/sha3.js`, `@noble/hashes/utils.js`, and
  `./utils.js` (dropping the `@noble/ciphers` and `@noble/curves` edges that
  `0.7.1` carried).
- **Toolchain fit & release-age gate:** tested in scratch with `sdk`'s pinned
  TypeScript `5.6.3` (`tsconfig.build.json` has `skipLibCheck: true`);
  `tsc -p tsconfig.build.json` compiled cleanly and emitted `Uint8Array`
  declarations without upgrading TypeScript or leaking `@noble` types. Because
  `sdk/bunfig.toml` and `apps/maple-research/frontend/bunfig.toml` enforce
  `minimumReleaseAge = 604800` (7 days), resolving `0.8.0` / `2.5.0` before
  `2026-12-15` requires adding `"@noble/post-quantum"`, `"@noble/hashes"`, and
  `"@noble/curves"` to `minimumReleaseAgeExcludes` (same pattern as
  `"fast-uri"` in `sdk/bunfig.toml`).
- **Vector check:** `ml_kem768.keygen`, `encapsulate`, and `decapsulate` from
  `0.8.0` reproduced `services/opensecret/src/transport_v2/testdata/x25519mlkem768.json`
  byte-for-byte in Bun `1.3.5`.

Because Vite bundles all non-React dependencies into `dist/maple-sdk.*.js`,
ticket 003 adds `@noble/post-quantum` and `@noble/hashes` to
`sdk/THIRD_PARTY_NOTICES.md`.

### Shared test vectors

Both `scripts/ci/build-sdk-publish.sh` (which stages `sdk/` alone to run npm
tests and packaging) and `cargo package` for `sdk/rust` expect self-contained
SDK trees. Following the existing `release-statement/vectors.json` convention,
we copy `x25519mlkem768.json` and `v3_session.json` from
`services/opensecret/src/transport_v2/testdata/` into:

- `sdk/rust/tests/fixtures/transport-v3/`
- `sdk/test/fixtures/transport-v3/`

Tests in both SDKs pin the exact SHA-256 digests of both files
(`eebc70273d44085f80757e132e229841cbdaa8250a293e8a95d964ec4afa2960` for
`x25519mlkem768.json`,
`5edc6c57f0a53be66336f50571118f64cc11f0af063f6478eff3be6b4dd75362` for
`v3_session.json`) so drift fails loudly, without reaching outside `sdk/`
during packaging ([D-004](decisions.md#d-004--copy-backend-fixtures-into-both-sdks-with-pinned-sha-256)).

### Branching and release ordering

PR #1791 (`feat/v3-session-server`, at `40abc6a5d`) has incorporated all review
fixes — including the authenticate-before-parse order in
`transport-v2-protocol.md` §2 and the vendored Wycheproof/ACVP backend suites —
and is intentionally held open until local end-to-end compatibility with both
SDKs passes on this branch. `feat/v3-session-client` therefore stacks directly
on `origin/feat/v3-session-server` (`40abc6a5d`), giving every worker the exact
protocol doc, fixtures, and live `/v3/session` backend for `os-sdk-e2e` while
keeping the stacked PR diff strictly scoped to client changes.

**Release gate:** once local end-to-end compatibility passes, PR #1791 merges
and deploys first (Dev Nitro NSM smoke, Cloudflare/`os-deploy` updates, and
production enclaves). Because `apps/maple-research`, `apps/maple-agent`, and
`proxy` build the in-tree SDKs directly from `master` — and a push to `master`
can start signed builds and TestFlight uploads — this client PR stays unmerged
until PR #1791 has merged and every production enclave serves `POST /v3/session`
([D-005](decisions.md#d-005--hold-merge-until-production-enclaves-serve-v3session)).
At that point, `feat/v3-session-client` rebases onto `master` (picking up
recent `master` commits such as #1793's shared `ReleaseVerifier`) and merges.
SDK version bumps, npm/crates publication, and updating `apps/maple-auth`'s
`4.1.1` pin happen in separate follow-up PRs after this one lands.

## Tradeoffs

- **Using `@noble/post-quantum@0.8.0` before the 7-day release-age window
  expires.** `0.8.0` (published `2026-12-08`) is the latest release and drops
  both `@noble/ciphers` and the `@noble/curves` import from `ml-kem.js`, but
  resolving it before `2026-12-15` requires adding `@noble/post-quantum`,
  `@noble/hashes`, and `@noble/curves` to `minimumReleaseAgeExcludes` in
  `sdk/bunfig.toml` and `apps/maple-research/frontend/bunfig.toml` (or waiting
  until `2026-12-15`). `sdk/tsconfig.build.json` (`skipLibCheck: true`) already
  compiles `0.8.0` on TypeScript `5.6.3`, so no TypeScript upgrade is forced.
- **Keeping `tweetnacl` for X25519 in TypeScript.** Switching X25519 to
  `@noble/curves` would consolidate crypto libraries, but it adds churn to
  working classical code outside the V3 scope.
- **Copying the two JSON fixtures instead of staging `services/opensecret/` in
  `build-sdk-publish.sh`.** Adds two ~10 KB copies inside `sdk/`, but keeps
  both published packages self-contained and avoids coupling `sdk-ts` and
  `sdk-rust` packaging scripts to backend paths.
- **Updating `maple_api.rs` in its own ticket.** Keeping Agent's test-harness
  change separate from the Rust SDK ticket keeps `sdk-rust` fast and avoids
  compiling the GPUI workspace while iterating on the SDK; Agent's `agent-test`
  lane turns green once ticket 005 merges.

## Open questions

None block the build. Before merging the final client pull request to `master`,
Alex confirms that PR #1791 has merged and every production enclave is serving
`POST /v3/session`.

## Supporting documents

- [Decisions](decisions.md)
- [Transport V2 protocol §2](../../../services/opensecret/docs/transport-v2-protocol.md#2-establish-a-session-with-the-v3-handshake)
- [SDK publishing and consumer version policy](../../../docs/sdk-publishing.md)
- Backend design and decisions in Git history at `bd41f9b7` (`docs/designs/v3-session-server/`)
