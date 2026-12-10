---
id: "004"
status: planned
depends_on: ["003"]
blockers: []
os: any
workload: heavy
---

# 004 — TypeScript SDK establishes sessions through `POST /v3/session`

## Outcome

`@mapleai/sdk`'s `TransportV2Client.establish` establishes sessions exclusively
via `POST /v3/session` with `X25519MLKEM768`, enforces all five checks from
`transport-v2-protocol.md` §2 in exact order, requires `public_key === null`,
wipes all ephemeral secrets on exit, never falls back to `/v2/session`, and
passes `just lane sdk-ts` and `just lane research-web`.

## Scope

Included:

- Adding V3 wire constants and strict response/`server_hello` parsers in
  `sdk/src/lib/transportV2/protocol.ts`.
- Moving `TransportV2Client.establish` and attestation verification helpers in
  `sdk/src/lib/transportV2/client.ts` from `POST /v2/session` to
  `POST /v3/session`, preserving the exact 5-step check order (Nitro
  authentication + PCR policy before `server_hello` decoding or KEM
  decapsulation) and scheduling background release-evidence observation only
  after all five checks pass.
- Updating `sdk/src/lib/test/transportV2.test.ts` and
  `sdk/src/lib/test/releaseEvidenceObservation.test.ts` to test V3 session
  establishment, check ordering, rejections, and single-attempt no-fallback
  behavior.
- Removing obsolete V2-only handshake code from `sdk/src/lib/transportV2/crypto.ts`
  and `client.ts` while keeping V2 record crypto and the V2 record vector test
  intact.

Left out:

- Rust SDK or Maple Agent files (tickets 001, 002, 005).
- `SerializedTransportV2Session` (stays `version: 2`, unchanged).
- `/v2/request` framing, recovery hints, or public exports in
  `sdk/src/lib/index.ts`.
- `sdk/package.json` version bumps or `apps/maple-auth/package.json`.

## Dependencies and decisions

Depends on [003](003-ts-key-exchange-and-schedule.md). Read "Strict check
order and secret cleanup" in the [design](../design.md), decision
[D-003](../decisions.md#d-003--clients-speak-only-post-v3session-with-no-fallback),
and [`services/opensecret/docs/transport-v2-protocol.md` §2](../../../../services/opensecret/docs/transport-v2-protocol.md#2-establish-a-session-with-the-v3-handshake).

## Implementation plan

Likely files, in `sdk`:

- `src/lib/transportV2/protocol.ts`
- `src/lib/transportV2/client.ts`
- `src/lib/transportV2/crypto.ts`
- `src/lib/test/transportV2.test.ts`
- `src/lib/test/releaseEvidenceObservation.test.ts`

1. In `src/lib/transportV2/protocol.ts`:
   - Export `TRANSPORT_V3_VERSION = 3`.
   - Add strict JSON parsing helpers for the V3 handshake:
     - `parseV3SessionResponse(body: Uint8Array)`: exact 5 keys
       `["attestation_document", "expires_in_seconds", "server_hello", "session_id", "version"]`,
       `version === 3`, `expires_in_seconds === 3600`, 32 lowercase hex
       `session_id`, string `server_hello` and `attestation_document`. Reject
       duplicate top-level keys or extra fields.
     - `parseV3ServerHelloBytes(rawServerHello: Uint8Array, offeredKeyExchanges: readonly string[])`:
       parses already-authenticated UTF-8 `server_hello` JSON bytes strictly,
       allows only `"key_exchange"`, `"key_share"`, and optional `"extensions"`,
       rejects duplicate keys or unknown keys, requires `"extensions"` (if
       present) to be a plain non-null non-array JSON object, requires
       `key_exchange` to be in `offeredKeyExchanges`, and decodes `key_share`
       as canonical padded Base64 of the expected length (1,120 bytes for
       `"X25519MLKEM768"`).
2. In `src/lib/transportV2/client.ts`:
   - Update `TransportV2ClientDependencies` so tests can inject `randomBytes`,
     `startKeyExchange` (defaults to `x25519MlKem768.clientStart`),
     `finishKeyExchange` (defaults to `x25519MlKem768.clientFinish`),
     `authenticateDocument` (runs step 1: Nitro auth + PCR policy for remote,
     or local CBOR parse for exact loopback, returning the `AttestationDocument`
     plus whether release observation applies), and `establishmentTimeoutMs`.
   - Serialize the V3 request JSON (`version: 3`, `challenge: routingKey`,
     `key_shares: [{ key_exchange: "X25519MLKEM768", key_share: encodeCanonicalBase64(clientShare) }]`)
     to exact UTF-8 bytes (`utf8(requestBodyJson)`) once, send those exact
     bytes to `POST ${apiUrl}/v3/session` with
     `content-type: application/json`,
     `x-opensecret-routing-key: routingKey`, `credentials: "omit"`,
     `redirect: "error"`, and the 30-second `AbortController`.
   - Enforce the authenticate-before-parse five-step check order:
     1. Authenticate the Nitro attestation document and apply the snapshot
        `PcrConfig` policy (`authenticateTransportV3AttestationDocumentWithDependencies`,
        running Nitro auth + `requireTrustedPcr0` on remote URLs and
        `parseLocalDocument` on exact HTTP loopback) **before** decoding
        `server_hello` or running `clientFinish`.
     2. Decode `sessionResponse.serverHello` as canonical padded Base64 to
        `serverHelloBytes`. Compute
        `transcriptHash = await v3TranscriptHash(requestBodyBytes, serverHelloBytes)`
        and `expectedUserData = v3AttestationUserData(transcriptHash)`. Require
        `document.nonce` to equal `challenge` (constant-time),
        `document.user_data` to equal `expectedUserData` (constant-time), and
        `document.public_key === null` — **before** JSON-parsing
        `serverHelloBytes`.
     3. Call `parseV3ServerHelloBytes(serverHelloBytes, [X25519MLKEM768_NAME])`.
     4. Call `finishKeyExchange(exchangeState, parsedServerHello.keyShare)`.
     5. Derive keys via
        `deriveTransportV3SessionKeys(sharedSecret, challenge, transcriptHash)`
        and require `sessionKeys.sessionId === sessionResponse.sessionId`.
   - Only after step 5 succeeds (on remote, non-static-allowlist enclaves),
     call `observeWithoutWaiting` with the release-evidence observation.
   - In `finally`, wipe `challenge`, `clientShare`, `exchangeState`,
     `serverKeyShare`, `sharedSecret`, `transcriptHash`, `expectedUserData`,
     and any temporary `sessionKeys` copies (after `TransportV2Session` copies
     what it retains).
   - Never retry `/v2/session` or alter `key_shares` on any error.
3. Update `sdk/src/lib/test/transportV2.test.ts` and
   `sdk/src/lib/test/releaseEvidenceObservation.test.ts`:
   - Update session mocks to serve `POST /v3/session` with `server_hello` and
     V3 mock attestation documents (`public_key: null`, 78-byte `user_data`).
   - Add tests proving:
     - Check ordering (authenticate-before-parse): failed Nitro authentication
       or untrusted PCR0 fails before `server_hello` decoding or
       `finishKeyExchange` runs; tampered/unauthenticated `server_hello` bytes
       (even if invalid JSON) fail the attestation transcript check in step 2
       before JSON parsing or `finishKeyExchange` runs; none of those failures
       triggers release-evidence observation.
     - Implicit rejection at handshake boundary: flipping 1 bit of the
       1,088-byte ML-KEM ciphertext (with a matching mock attestation over the
       flipped `server_hello`) causes `finishKeyExchange` to yield a different
       secret and fails step 5 (`session_id` mismatch).
     - `server_hello` strictness: optional `extensions: { foo: 1 }` succeeds
       and its exact bytes enter the transcript hash; non-object `extensions`
       (`null`, `[]`, `"x"`), unknown fields, duplicate keys, non-canonical
       Base64, unoffered `key_exchange`, and wrong `key_share` length are
       rejected.
     - Attestation bindings: non-null `public_key` (`Uint8Array`), wrong
       `nonce`, wrong `user_data` (including mutated `server_hello` bytes or
       request body bytes), and mismatched `session_id` are rejected, and none
       of those failures triggers release-evidence observation.
     - No fallback: an outer `400` or `404` on `/v3/session` makes exactly one
       credential-free `POST` to `/v3/session` and never hits `/v2/session`.
     - Existing `matches the backend key and record vectors` keeps passing with
       its ciphertext literals untouched.
     - Release-evidence observation still runs asynchronously without delaying
       session establishment, and is skipped on static PCR0 allowlists and
       local loopback URLs.
4. Remove now-unused V2 handshake code in `sdk/src/lib/transportV2/crypto.ts`
   (keeping any test helper needed by the V2 record vector test clearly named
   for testing or scoped to record encryption). Confirm no `/v2/session` string
   remains under `sdk/src/`.

## Acceptance criteria

- [ ] `TransportV2Client.establish` sends `POST /v3/session` with `version: 3`,
      `challenge`, `key_shares: [{ key_exchange: "X25519MLKEM768", ... }]`,
      `content-type: application/json`, and `x-opensecret-routing-key`, with
      `credentials: "omit"` and `redirect: "error"`.
- [ ] Tests prove the authenticate-before-parse 5-step check order: Nitro
      authentication and PCR0 policy reject before `server_hello` decoding,
      `nonce`/`public_key`/`user_data` transcript verification rejects
      unauthenticated `server_hello` bytes before JSON parsing or KEM
      decapsulation runs, and release-evidence observation only starts after
      all five steps pass.
- [ ] Tests prove `public_key` must be `null`, `nonce` must equal `challenge`,
      `user_data` must equal the 78-byte transcript binding over exact sent
      request body bytes and raw received `server_hello` bytes, and a 1-bit
      ML-KEM ciphertext flip fails `session_id` verification.
- [ ] Tests prove `server_hello` accepts an optional `extensions` JSON object
      and rejects non-object `extensions`, unknown/duplicate fields,
      non-canonical Base64, unoffered `key_exchange`, and wrong `key_share`
      length.
- [ ] Tests prove an outer `400` or `404` fails closed after one attempt to
      `/v3/session` with no fallback to `/v2/session`.
- [ ] `git grep "/v2/session" sdk/src/` returns no matches.
- [ ] `just lane sdk-ts` and `just lane research-web` pass.

## Validation plan

Inside `nix develop --no-update-lock-file ./sdk`, from `sdk`:

```sh
bun test src/lib/test/transportV2.test.ts src/lib/test/transportV3Vectors.test.ts src/lib/test/releaseEvidenceObservation.test.ts --timeout 30000
bun run format:check
bun run build
```

From the repository root:

```sh
just lane sdk-ts
just lane research-web
```

## Results

Not started.
