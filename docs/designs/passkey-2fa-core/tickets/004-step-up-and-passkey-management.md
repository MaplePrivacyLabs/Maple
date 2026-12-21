---
id: "004"
status: planned
depends_on:
  - "002"
blockers:
  - "the user's live trial of 001-003"
os: any
workload: heavy
---

# 004 — Reusable step-up ceremony and full passkey management CRUD

## Outcome

A 2FA-enabled user can complete an action-scoped passkey step-up ceremony (`POST /protected/passkeys/step-up/start` and `/finish`), list and rename enrolled passkeys, enroll up to 16 passkeys, delete individual passkeys with accurate per-`passkey_id` session revocation, and safely disable 2FA by deleting their last passkey (atomically re-sealing a standalone `password` wrap and issuing fresh durable `Password` tokens).

## Scope

Included:

- Reusable enclave-memory, action-scoped step-up ceremony in `services/opensecret/src/passkeys.rs` and `services/opensecret/src/web/passkey_routes.rs`:
  - `POST /protected/passkeys/step-up/start` taking `{ action, current_password }` (`action` in `register_passkey | delete_passkey | change_password | recovery_enroll | recovery_rotate | recovery_disable`), verifying current password via `password_stepup` limiter, and returning `{ challenge_id, public_key_options }`.
  - `POST /protected/passkeys/step-up/finish` consuming the challenge on the same `TransportSession`, verifying the assertion and AEAD seed wrap, updating passkey usage metadata, and issuing a single-use short-lived (2-minute monotonic TTL) enclave-memory `step_up_token` bound to `TransportSession`, `user_id`, `action`, `passkey_id`, `Zeroizing` verified password verifier, and `expected_password_enc` CAS.
- Complete `/protected/passkeys` CRUD on the full user router (never `host_safe_router`):
  - `GET /protected/passkeys` returning metadata only (`id`, `label`, `created_at`, `last_used_at`, `backup_eligible`, `backup_state`, `transports`).
  - Extend `POST /protected/passkeys/register/start` and `/finish` for 2nd+ passkey enrollment: require `step_up_token` (`action == register_passkey`), include all existing `credential_id`s in `excludeCredentials`, enforce the 16-passkey cap, keep existing sessions active, and verify 1:1 wrap consistency.
  - `PATCH /protected/passkeys/:id` to rename `label` (trimmed, 1–64 UTF-8 characters, no wrap mutation).
  - `DELETE /protected/passkeys/:id` requiring `step_up_token` (`action == delete_passkey`): deletes target `user_passkeys` row and exact `password_passkey` wrap via `credential_lookup_hash`, revokes `user` sessions whose `AuthSessionRecord.passkey_id` matches (`RevocationReason::PasskeyRemoved`), keeps other passkeys' sessions and `managed_work_host` alive when passkeys remain (revoking caller's session if deleting their own session's passkey), and when deleting the last passkey, atomically re-seals a standalone `password` wrap and returns fresh durable `AuthMethod::Password` tokens.
- Best-effort account security notification emails (`send_account_security_email` in `services/opensecret/src/email.rs`) on passkey enrollment and removal.

Left out:

- Password change, recovery-code management step-up, and `/password-reset/v2/*` updates (ticket `005`).
- Comprehensive tamper/invariant test matrix (ticket `006`).
- SDK changes (tickets `007`, `008`).

## Dependencies and decisions

- Depends on: [002](002-thin-passkey-register-and-login.md).
- Blocker: awaits the user's live trial of `001`–`003` (incorporating any algorithm or `UV` adjustments discovered during the trial).
- Design: [design.md](../design.md)
- Decisions: [D-001](../decisions.md#d-001--cryptographic-and-seed-wrapping), [D-002](../decisions.md#d-002--separate-user_passkeys-table-with-explicit-trust-boundary), [D-009](../decisions.md#d-009--enclave-memory-challenges-with-transport-v2v3-session-stickiness), [D-010](../decisions.md#d-010--durable-sessions-and-full-device-revocation-on-security-state-transitions), [D-014](../decisions.md#d-014--per-account-cap-of-16-passkeys-and-64-character-labels).

## Implementation plan

Likely files:

- `services/opensecret/src/passkeys.rs`
- `services/opensecret/src/web/passkey_routes.rs`
- `services/opensecret/src/models/auth_sessions.rs` (selective revocation by `passkey_id`)
- `services/opensecret/src/db.rs`, `services/opensecret/src/email.rs`

1. Add the bounded enclave-memory `StepUpGrantStore` (2-minute monotonic TTL, single-use consume, bound to `TransportSession`, `user_id`, `action`, `passkey_id`, `expected_password_enc`, `Zeroizing` verifier, manual redacting `Debug`) and `/protected/passkeys/step-up/start` + `/finish` handlers.
2. Add selective session revocation helper in `models/auth_sessions.rs` that decrypts a user's active `user`-category `AuthSessionRecord` rows under `FOR UPDATE` and revokes only those matching the deleted `passkey_id` with `RevocationReason::PasskeyRemoved`.
3. Extend `register/start` and `register/finish` for 2nd+ passkey enrollment (with `excludeCredentials` and 16-passkey cap) and add `GET /protected/passkeys`, `PATCH /protected/passkeys/:id`, and `DELETE /protected/passkeys/:id` (both multi-passkey and last-passkey re-seal branches).
4. Add best-effort passkey enrollment/removal security emails via `send_account_security_email`.
5. Add unit and disposable-DB tests covering step-up binding, multi-passkey registration, rename validation, selective session revocation, and last-passkey re-seal.

## Acceptance criteria

- [ ] Step-up tokens are single-use and rejected when replayed, expired, used for a different `action`, used on a different `TransportSession`, used by another user, or after `users.password_enc` changes.
- [ ] Enrolling a 2nd+ passkey requires `register_passkey` step-up, includes all existing `credential_id`s in `excludeCredentials`, leaves existing sessions active, and rejects a 17th passkey (`400`/`409`).
- [ ] `GET /protected/passkeys` returns only safe metadata (never public-key wrap secrets or verifier material), and `PATCH /protected/passkeys/:id` rejects empty or `> 64`-char labels without touching `user_seed_wrappings`.
- [ ] `DELETE /protected/passkeys/:id` with 2+ passkeys removes only the target passkey and its exact `password_passkey` wrap, revokes only `user` sessions matching that `passkey_id` (leaving other passkey sessions and `managed_work_host` alive), and logs out the caller if they deleted their current session's passkey.
- [ ] `DELETE /protected/passkeys/:id` on the last passkey atomically deletes the final wrap, re-seals a standalone `password` wrap opening the exact same seed, revokes old `PasswordPasskey` sessions, and returns fresh durable `AuthMethod::Password` tokens.
- [ ] `cargo fmt --all -- --check`, `cargo clippy --locked --all-targets --all-features -- -D warnings`, `cargo test --locked --all-features`, and disposable DB tests pass.

## Validation plan

Inside `nix develop --no-update-lock-file './services/opensecret?submodules=1#ci'` with `OPENSECRET_DEV_POSTGRES=0 OPENSECRET_DEV_ENV=0 OPENSECRET_DEV_CONTAINERS=0 RUSTFLAGS="-D warnings"`:

- `cd services/opensecret && cargo fmt --all -- --check`
- `cd services/opensecret && cargo clippy --locked --all-targets --all-features -- -D warnings`
- `cd services/opensecret && cargo test --locked --all-features --no-run --timings && cargo test --locked --all-features`
- `.agents/skills/validate-opensecret/scripts/disposable_db_tests.sh`

## Results

Not started.
