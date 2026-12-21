---
id: "003"
status: planned
depends_on:
  - "002"
blockers: []
os: any
workload: heavy
---

# 003 — Minimal TypeScript SDK passkey path and local browser trial harness

## Outcome

The TypeScript SDK supports `/login/v2`, `/login/v2/passkey/finish`, and 1st-passkey registration with Transport V2/V3 session stickiness fixes, and a disposable local-only browser trial page on `http://localhost:<port>` lets the user exercise real `navigator.credentials.create()` and `.get()` flows across Safari, Chrome + 1Password/Bitwarden, Windows Hello, Android, and YubiKey 5 against Local OpenSecret.

## Scope

Included:

- Add minimal TS SDK methods and types in `sdk/src/lib/api.ts` and `sdk/src/lib/index.ts`: `loginV2`, `finishPasskeyLogin`, `startPasskeyRegistration`, `finishPasskeyRegistration`, plus WebAuthn Base64URL/JSON option encoding/decoding helpers and structured detection of legacy `403 passkey_2fa_required`.
- Add `/login/v2` and `/login/v2/passkey/finish` to `anonymousPath()` in `sdk/src/lib/encryptedApi.ts`.
- Add `/login/v2/passkey/finish` and `/protected/passkeys/register/finish` to `NON_REPLAYABLE_AUTH_TARGETS` in `sdk/src/lib/transportV2/runtime.ts` so a transport reset raises a clear restart error instead of silently re-handshaking and dropping enclave challenge state.
- Add proactive Transport V2/V3 session refresh before Step 1 calls (`/login/v2`, `/protected/passkeys/register/start`) whenever fewer than 6 minutes remain before session expiry.
- Add a small disposable local-only browser trial harness under `sdk/examples/passkey-trial/` (excluded from `sdk/package.json` `files` and npm pack output) with clear instructions in `sdk/examples/passkey-trial/README.md` showing how to start it on `http://localhost:<port>` against Local MDE OpenSecret, register a passkey, sign in via `/login/v2`, and print the negotiated COSE algorithm (`cose_alg`), `UV` flag, `backup_eligible`, and `backup_state` for the compatibility matrix.

Left out:

- Step-up helpers, `GET`/`PATCH`/`DELETE /protected/passkeys`, V2 reset/lost-passkey recovery SDK methods, and removal of `sdk/examples/passkey-trial/` (ticket `007`).
- Rust SDK changes (ticket `008`).
- Any changes to `apps/maple-research`, `apps/maple-auth`, or `apps/maple-agent` (Wave 2).

## Dependencies and decisions

- Depends on: [002](002-thin-passkey-register-and-login.md).
- Design: [design.md](../design.md)
- Decisions: [D-007](../decisions.md#d-007--userverification--preferred-with-strict-up--1-in-v1), [D-008](../decisions.md#d-008--pubkeycredparams-order-es384-es256-rs256-no-eddsa-in-v1), [D-009](../decisions.md#d-009--enclave-memory-challenges-with-transport-v2v3-session-stickiness), [D-012](../decisions.md#d-012--thin-live-trial-path-with-disposable-local-browser-harness).

## Implementation plan

Likely files:

- `sdk/src/lib/api.ts`, `sdk/src/lib/index.ts`, `sdk/src/lib/encryptedApi.ts`, `sdk/src/lib/transportV2/runtime.ts`, `sdk/src/lib/transportV2/session.ts`
- `sdk/src/lib/test/passkeyThinPath.test.ts` (proposed)
- `sdk/examples/passkey-trial/` (proposed, temporary until ticket `007`)

1. Update `anonymousPath()` in `sdk/src/lib/encryptedApi.ts` and `NON_REPLAYABLE_AUTH_TARGETS` + proactive `< 6m` pre-Step-1 session refresh in `sdk/src/lib/transportV2/runtime.ts`.
2. Add typed `loginV2`, `finishPasskeyLogin`, `startPasskeyRegistration`, `finishPasskeyRegistration` methods and exports in `sdk/src/lib/api.ts` and `sdk/src/lib/index.ts`.
3. Add unit tests covering anonymous path routing, non-replayable finish error handling, proactive session refresh near expiry, and happy/error JSON serialization.
4. Build the minimal Vite/HTML trial page under `sdk/examples/passkey-trial/` calling `navigator.credentials.create()` and `.get()` through the local SDK build and verify `build-sdk-publish.sh npm` does not pack the example directory.

## Acceptance criteria

- [ ] TS SDK unit tests verify `/login/v2` and `/login/v2/passkey/finish` are treated as anonymous paths and `/login/v2/passkey/finish` + `/protected/passkeys/register/finish` never silently re-handshake on transport session loss.
- [ ] TS SDK unit tests verify Step 1 calls proactively establish a fresh Transport V2/V3 session when fewer than 6 minutes remain before expiry and reuse the existing session when more than 6 minutes remain.
- [ ] TS SDK unit tests verify `loginV2`, `finishPasskeyLogin`, `startPasskeyRegistration`, and `finishPasskeyRegistration` request/response contracts (both `authenticated` and `passkey_required` branches of `loginV2`).
- [ ] `sdk/examples/passkey-trial/` runs on `http://localhost:<port>` against a local OpenSecret URL and exercises `register/start` -> `navigator.credentials.create()` -> `register/finish` and `login/v2` -> `navigator.credentials.get()` -> `login/v2/passkey/finish`, logging the resulting algorithm/flags without logging secrets or tokens.
- [ ] `./scripts/ci/build-sdk-publish.sh npm "$(mktemp -d)"` passes and confirms `sdk/examples/passkey-trial/` is excluded from the packed npm tarball.
- [ ] `bun run format:check`, `bun run build`, and `bun test --timeout 30000` pass inside `sdk/`.

## Validation plan

Inside `nix develop --no-update-lock-file ./sdk`:

- `cd sdk && bun run format:check`
- `cd sdk && bun run build`
- `cd sdk && bun test --timeout 30000`
- `./scripts/ci/build-sdk-publish.sh npm "$(mktemp -d)"`

After this ticket merges, hand off to the user for the live real-authenticator trial across Safari, Chrome + 1Password/Bitwarden, Windows Hello, Android, and YubiKey 5 before unblocking tickets `004`–`008`.

## Results

Not started.
