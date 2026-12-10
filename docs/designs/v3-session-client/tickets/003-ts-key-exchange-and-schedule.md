---
id: "003"
status: planned
depends_on: []
blockers: []
os: any
workload: heavy
---

# 003 — TypeScript SDK runs the X25519MLKEM768 key exchange and V3 key schedule

## Outcome

The TypeScript SDK (`@mapleai/sdk`) can run `X25519MLKEM768` using
`@noble/post-quantum@0.8.0` and `tweetnacl`, compute the V3 transcript hash and
78-byte attestation `user_data`, and derive Transport V2 session keys — proven
byte-for-byte against copies of the backend's V3 fixtures while keeping the
Vite ESM/CJS/UMD bundle and Maple Research's frozen frontend install green.

## Scope

Included:

- Adding `"@noble/post-quantum": "0.8.0"` to `sdk/package.json`, updating
  `sdk/bun.lock`, updating `apps/maple-research/frontend/bun.lock` (because
  Research links `@mapleai/sdk` via `file:../../../sdk`), adding `"@noble/post-quantum"`,
  `"@noble/hashes"`, and `"@noble/curves"` to `minimumReleaseAgeExcludes` in
  `sdk/bunfig.toml` and `apps/maple-research/frontend/bunfig.toml` (with a
  review comment citing the pre-design scan), and documenting the bundled
  notices in `sdk/THIRD_PARTY_NOTICES.md`.
- Copying `x25519mlkem768.json` and `v3_session.json` from
  `services/opensecret/src/transport_v2/testdata/` into
  `sdk/test/fixtures/transport-v3/`.
- A new `sdk/src/lib/transportV2/keyExchange.ts` module implementing the
  `KeyExchange` interface and `X25519MLKEM768`.
- Adding `v3TranscriptHash`, `v3AttestationUserData`, and
  `deriveTransportV3SessionKeys` to `sdk/src/lib/transportV2/crypto.ts`.
- A new `sdk/src/lib/test/transportV3Vectors.test.ts` suite pinning the fixture
  SHA-256 digests and verifying keygen, encapsulate, decapsulate, transcript
  hashing, `user_data`, and key derivation against both fixtures.

Left out:

- Switching `TransportV2Client.establish` to `POST /v3/session` and updating
  `client.ts` / `protocol.ts` / `transportV2.test.ts` (ticket 004).
- Bumping `@mapleai/sdk` version in `sdk/package.json` or updating
  `apps/maple-auth/package.json`.
- Any change to `sdk/src/lib/index.ts` public exports, `/v2/request`, or the
  existing V2 record vector test.

## Dependencies and decisions

No earlier ticket. Read "Same shape as the backend", "Libraries and dependency
scan", and "Shared test vectors" in the [design](../design.md), decisions
[D-001](../decisions.md#d-001--noblepost-quantum-080-for-typescript-ml-kem-768)
and [D-004](../decisions.md#d-004--copy-backend-fixtures-into-both-sdks-with-pinned-sha-256),
and [`services/opensecret/docs/transport-v2-protocol.md` §2](../../../../services/opensecret/docs/transport-v2-protocol.md#2-establish-a-session-with-the-v3-handshake).

## Implementation plan

Likely files:

- `sdk/package.json`
- `sdk/bun.lock`
- `sdk/bunfig.toml`
- `sdk/THIRD_PARTY_NOTICES.md`
- `apps/maple-research/frontend/bun.lock`
- `apps/maple-research/frontend/bunfig.toml`
- `sdk/test/fixtures/transport-v3/x25519mlkem768.json` (proposed, verbatim copy)
- `sdk/test/fixtures/transport-v3/v3_session.json` (proposed, verbatim copy)
- `sdk/src/lib/transportV2/keyExchange.ts` (proposed)
- `sdk/src/lib/transportV2/crypto.ts`
- `sdk/src/lib/test/transportV3Vectors.test.ts` (proposed)

1. Pin `"@noble/post-quantum": "0.8.0"` in `sdk/package.json` `dependencies`
   (exact version, no `^`/`~`, matching the rest of `sdk/package.json`). Add
   `"@noble/post-quantum"`, `"@noble/hashes"`, and `"@noble/curves"` to
   `minimumReleaseAgeExcludes` in `sdk/bunfig.toml` and
   `apps/maple-research/frontend/bunfig.toml` with a brief review comment
   citing the pre-design scan (per D-001; if built after `2026-12-15`, the
   excludes are unnecessary and may be omitted). Inside
   `nix develop --no-update-lock-file ./sdk`, update `sdk/bun.lock` with
   `bun install --ignore-scripts --frozen-lockfile=false` (preserving
   `frozenLockfile = true` in `bunfig.toml`), then update
   `apps/maple-research/frontend/bun.lock` the same way so
   `scripts/prepare-frontend-deps.sh`'s `--frozen-lockfile` succeeds. Do not
   bump `@mapleai/sdk`'s version or touch `typescript` (`5.6.3`).
2. Update `sdk/THIRD_PARTY_NOTICES.md` to add MIT license notices for
   `@noble/post-quantum` and `@noble/hashes` (bundled into `dist/maple-sdk.*.js`
   by Vite via `ml-kem.js`).
3. Copy `x25519mlkem768.json` and `v3_session.json` from
   `services/opensecret/src/transport_v2/testdata/` into
   `sdk/test/fixtures/transport-v3/`.
4. Create `sdk/src/lib/transportV2/keyExchange.ts`:
   - Import `ml_kem768` from `"@noble/post-quantum/ml-kem.js"` (subpath import
     for tree-shaking) and `nacl` from `"tweetnacl"`.
   - Export `X25519MLKEM768_NAME = "X25519MLKEM768"`,
     `ML_KEM_768_PUBLIC_KEY_BYTES = 1184`,
     `ML_KEM_768_CIPHERTEXT_BYTES = 1088`,
     `ML_KEM_768_SECRET_KEY_BYTES = 2400`,
     `X25519MLKEM768_CLIENT_SHARE_BYTES = 1216`,
     `X25519MLKEM768_SERVER_SHARE_BYTES = 1120`,
     `X25519MLKEM768_SHARED_SECRET_BYTES = 64`.
   - Implement a `KeyExchange` interface and `x25519MlKem768` implementation
     with `clientStart()` returning `{ clientShare, state }` (where `state`
     holds `mlKemSecretKey`, `x25519SecretKey`, and a `wipe()` method),
     `clientFinish(state, serverShare)` (always wiping `state` in a `finally`
     block, rejecting wrong share length, rejecting an all-zero X25519 shared
     secret, returning `mlkem_ss (32) || x25519_ss (32)`), and
     `serverRespondForTesting(clientShare, options?)` for tests.
   - Keep `@noble/post-quantum` types internal; do not leak them into
     `sdk/src/lib/index.ts` or `dist/index.d.ts`.
5. In `sdk/src/lib/transportV2/crypto.ts`, add:
   - `V3_HANDSHAKE_DOMAIN = utf8("opensecret/transport-v3/session/v1")`
   - `V3_ATTESTATION_USER_DATA_DOMAIN = utf8("opensecret/transport-v3/session/v1/transcript")`
   - `v3TranscriptHash(requestBody: Uint8Array, serverHello: Uint8Array, subtle?): Promise<Uint8Array>`
     validating both lengths fit in `u32` (`<= 0xffff_ffff`) and hashing
     `V3_HANDSHAKE_DOMAIN || 0 || u32_be(requestBody.byteLength) || requestBody || u32_be(serverHello.byteLength) || serverHello`.
   - `v3AttestationUserData(transcriptHash: Uint8Array): Uint8Array`
     (validating 32-byte `transcriptHash`, returning 78 bytes).
   - `deriveTransportV3SessionKeys(sharedSecret: Uint8Array, challenge: Uint8Array, transcriptHash: Uint8Array, subtle?): Promise<TransportV2SessionKeys>`
     rejecting an empty `sharedSecret`, wrong-length `challenge` (must be 32)
     or `transcriptHash` (must be 32), deriving `requestKey`, `responseKey`,
     and `sessionId` with `salt = challenge` and the existing V2 info labels.
6. Add `sdk/src/lib/test/transportV3Vectors.test.ts` testing:
   - Exact SHA-256 digests of both copied fixtures:
     - `x25519mlkem768.json`:
       `eebc70273d44085f80757e132e229841cbdaa8250a293e8a95d964ec4afa2960`
     - `v3_session.json`:
       `5edc6c57f0a53be66336f50571118f64cc11f0af063f6478eff3be6b4dd75362`
   - Deterministic `ml_kem768.keygen(seed)` and `ml_kem768.encapsulate(pk, encSeed)`
     plus `x25519MlKem768.clientFinish` matching `x25519mlkem768.json`.
   - Live randomized `clientStart` + `serverRespondForTesting` + `clientFinish`
     round-trip, and verifying `state` secret arrays are zeroed after
     `clientFinish` (both on success and on failure).
   - Rejections: wrong server share length (1119, 1121), low-order X25519
     peer public keys (both all-zero `[0u8; 32]` and a non-zero order-8 point
     from libsodium's blocklist), 1-bit ML-KEM ciphertext flip yields a
     different shared secret without throwing (implicit rejection), and empty
     `sharedSecret` rejected by `deriveTransportV3SessionKeys`.
   - Full `v3_session.json` fixture: `v3TranscriptHash`, 78-byte
     `v3AttestationUserData`, `clientFinish`, and `deriveTransportV3SessionKeys`
     reproducing `transcript_hash`, `user_data`, `shared_secret`, `session_id`,
     `request_key`, and `response_key` verbatim, plus encrypting/opening a V2
     request/response with the derived keys.

## Acceptance criteria

- [ ] `sdk/package.json` pins `"@noble/post-quantum": "0.8.0"`,
      `sdk/package.json` version is unchanged, `sdk/bun.lock` and
      `apps/maple-research/frontend/bun.lock` are updated, and
      `sdk/THIRD_PARTY_NOTICES.md` includes the bundled `@noble/post-quantum`
      and `@noble/hashes` notices.
- [ ] `sdk/test/fixtures/transport-v3/x25519mlkem768.json` and `v3_session.json`
      match the backend fixtures byte-for-byte, and
      `transportV3Vectors.test.ts` asserts both pinned SHA-256 digests.
- [ ] `transportV3Vectors.test.ts` proves `X25519MLKEM768` and the V3
      transcript/key schedule match every derived value in both fixtures,
      reject wrong share lengths, all-zero and non-zero order-8 X25519 peer
      keys, and empty shared secrets, prove 1-bit ML-KEM ciphertext flip
      produces a different shared secret (implicit rejection), and zero secret
      buffers on exit.
- [ ] Existing `matches the backend key and record vectors` in
      `sdk/src/lib/test/transportV2.test.ts` passes with its literals untouched.
- [ ] `just lane sdk-ts` (which runs `bun audit`, `format:check`, `build`,
      unit tests, `pm pack`, and ESM/CJS/browser-UMD/NodeNext consumer checks)
      and `just lane research-web` pass.

## Validation plan

Inside `nix develop --no-update-lock-file ./sdk`, from `sdk`:

```sh
bun test src/lib/test/transportV3Vectors.test.ts src/lib/test/transportV2.test.ts --timeout 30000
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
