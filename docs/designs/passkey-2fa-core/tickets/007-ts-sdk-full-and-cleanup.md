---
id: "007"
status: planned
depends_on:
  - "003"
  - "005"
blockers:
  - "the user's live trial of 001-003"
os: any
workload: heavy
---

# 007 — Complete TypeScript SDK passkey APIs and remove trial harness

## Outcome

`@mapleai/sdk` exposes the full Wave 1 passkey 2FA surface (login, step-up, passkey CRUD, 2FA password change, 2FA recovery management, and V2 reset / lost-passkey recovery) with full transport stickiness guarantees, ready to publish to npm for Wave 2 clients, and the temporary local browser trial harness from ticket `003` is removed cleanly.

## Scope

Included:

- Complete TypeScript SDK APIs and exported types in `sdk/src/lib/api.ts`, `sdk/src/lib/index.ts`, and `sdk/src/lib/main.tsx` (if provider hooks expose them):
  - Step-up helpers: `startPasskeyStepUp`, `finishPasskeyStepUp`.
  - Passkey management: `listPasskeys`, 2nd+ passkey registration via `startPasskeyRegistration({ step_up_token, label })`, `renamePasskey`, `deletePasskey`.
  - Update `changePassword` and recovery-code methods (`enrollRecoveryCode`, `rotateRecoveryCode`, `disableRecoveryCode`) to accept an optional `stepUpToken` without breaking existing call signatures.
  - Update `passwordResetV2Options` (`passkeys_enrolled: boolean`) and `passwordResetV2Complete` (add `recover_passkeys` mode; make `access_token`/`refresh_token` optional and expose `passkey_login_required?: boolean` while preserving behavior for non-2FA resets).
  - Add `/protected/passkeys/step-up/finish` to `NON_REPLAYABLE_AUTH_TARGETS` and `/protected/passkeys/step-up/start` to proactive `< 6m` pre-Step-1 session refresh in `sdk/src/lib/transportV2/runtime.ts`.
  - Update `RevocationReason` union type in `sdk/src/lib/api.ts` with `"passkey_enrolled" | "passkey_removed" | "passkey_recovered"`.
- Delete `sdk/examples/passkey-trial/` added in ticket `003` and verify no stale references remain.
- Comprehensive unit tests in `sdk/src/lib/test/` covering all new/updated endpoints, transport stickiness, and backward-compatible signatures.

Left out:

- Bumping `sdk/package.json` version or publishing to npm (handled by the SDK release workflow after PR merge).
- Rust SDK changes (ticket `008`, which runs in parallel).
- Client app UI changes (`apps/maple-research`, `apps/maple-auth`, `apps/maple-agent` — Wave 2).

## Dependencies and decisions

- Depends on: [003](003-ts-sdk-thin-path-and-trial-harness.md), [005](005-password-and-recovery-lifecycle.md).
- Blocker: awaits the user's live trial of `001`–`003`.
- Design: [design.md](../design.md)
- Decisions: [D-009](../decisions.md#d-009--enclave-memory-challenges-with-transport-v2v3-session-stickiness), [D-011](../decisions.md#d-011--split-rollout-into-wave-1-backend--sdks-and-wave-2-clients), [D-012](../decisions.md#d-012--thin-live-trial-path-with-disposable-local-browser-harness).

## Implementation plan

Likely files:

- `sdk/src/lib/api.ts`, `sdk/src/lib/index.ts`, `sdk/src/lib/encryptedApi.ts`, `sdk/src/lib/transportV2/runtime.ts`
- `sdk/src/lib/test/passkeyThinPath.test.ts` (expand/rename to `sdk/src/lib/test/passkeys.test.ts`), `sdk/src/lib/test/recoveryCredentials.test.ts`
- Remove `sdk/examples/passkey-trial/`

1. Add `/protected/passkeys/step-up/finish` to `NON_REPLAYABLE_AUTH_TARGETS` and `/protected/passkeys/step-up/start` to proactive pre-Step-1 refresh.
2. Add step-up, passkey CRUD, updated `RevocationReason`, optional `stepUpToken` on password change and recovery management, and updated V2 reset / `recover_passkeys` methods and exported types.
3. Remove `sdk/examples/passkey-trial/` cleanly.
4. Expand TS SDK unit tests and run format, build, test, and `build-sdk-publish.sh npm` validation.

## Acceptance criteria

- [ ] Unit tests cover `startPasskeyStepUp`, `finishPasskeyStepUp`, `listPasskeys`, `startPasskeyRegistration` (1st and 2nd+), `finishPasskeyRegistration`, `renamePasskey`, `deletePasskey`, 2FA `changePassword`, 2FA recovery enroll/rotate/disable, `passwordResetV2Options` (`passkeys_enrolled`), and `passwordResetV2Complete` (`preserve` without tokens, `recover_passkeys`, and non-2FA backward compatibility).
- [ ] Unit tests confirm `/login/v2/passkey/finish`, `/protected/passkeys/register/finish`, and `/protected/passkeys/step-up/finish` are all non-replayable, and Step 1 paths proactively refresh sessions with `< 6m` remaining.
- [ ] Existing TypeScript SDK tests (including `recoveryCredentials.test.ts`) pass with zero breaking changes for non-2FA callers.
- [ ] `sdk/examples/passkey-trial/` is completely removed from the working tree.
- [ ] `bun run format:check`, `bun run build`, `bun test --timeout 30000`, and `./scripts/ci/build-sdk-publish.sh npm "$(mktemp -d)"` pass cleanly.

## Validation plan

Inside `nix develop --no-update-lock-file ./sdk`:

- `cd sdk && bun run format:check`
- `cd sdk && bun run build`
- `cd sdk && bun test --timeout 30000`
- `./scripts/ci/build-sdk-publish.sh npm "$(mktemp -d)"`

## Results

Not started.
