---
id: "005"
status: planned
depends_on:
  - "004"
blockers:
  - "the user's live trial of 001-003"
os: any
workload: heavy
---

# 005 — Password change, recovery management, and V2 reset lifecycle for 2FA

## Outcome

Every existing credential-lifecycle route (`POST /protected/change_password`, `POST /protected/recovery-code/enroll|rotate`, `DELETE /protected/recovery-code`, `POST /password-reset/v2/options`, and `POST /password-reset/v2/complete`) enforces passkey 2FA invariants, pre-rewrap 1:1 seed authentication, and lost-passkey recovery with mandatory password rotation while keeping non-2FA accounts backward-compatible.

## Scope

Included:

- **`POST /protected/change_password` (`services/opensecret/src/web/protected_routes.rs`, `main.rs`, `db.rs`):**
  - Extend `ChangePasswordRequest` with optional `step_up_token: Option<String>` (keeping non-2FA callers unchanged).
  - For 2FA accounts: require valid `step_up_token` (`action == change_password`), lock `users` `FOR UPDATE` with CAS on `users.password_enc`, prove a strict 1:1 bijection between `user_passkeys` and `password_passkey` wraps where **every** row unwraps under `(old_password_verifier, rp_id, credential_id, canonical_public_key)` to the **exact same `plaintext_seed`** (byte-for-byte), fail closed on any orphan/mismatch, re-wrap all `password_passkey` rows under the new password verifier in one DB transaction, revoke all other `user` and `managed_work_host` sessions (`RevocationReason::PasswordChanged`), and return fresh durable `AuthMethod::PasswordPasskey` tokens bound to the step-up passkey (`passkey_id`).
- **Recovery-code management (`POST /protected/recovery-code/enroll`, `POST /protected/recovery-code/rotate`, `DELETE /protected/recovery-code`):**
  - Extend request structs with optional `step_up_token: Option<String>`.
  - For 2FA accounts: require action-scoped passkey step-up (`recovery_enroll`, `recovery_rotate`, `recovery_disable`), and extend `lock_recovery_management_user` in `services/opensecret/src/db.rs` to verify credential state under `FOR UPDATE`. Non-2FA accounts continue using current password only.
- **`POST /password-reset/v2/options` (`services/opensecret/src/web/login_routes.rs`):**
  - Add `passkeys_enrolled: bool` to `PasswordResetV2OptionsResponse` (revealed only after email reset proof succeeds).
- **`POST /password-reset/v2/complete` (`services/opensecret/src/web/login_routes.rs`, `main.rs`, `db.rs`):**
  - Update `CompletePasswordResetV2Response` so `access_token` and `refresh_token` are `Option<String>` (`skip_serializing_if = "Option::is_none"`) plus `#[serde(skip_serializing_if = "is_false")] passkey_login_required: bool` (preserving the exact JSON shape for non-2FA accounts).
  - `preserve { recovery_code }` for 2FA accounts: open `recovery` wrap, decrypt `users.password_enc` to recover `old_password_verifier`, verify strict 1:1 unwrap of every `user_passkeys` row against its `password_passkey` wrap matching the recovered seed byte-for-byte, fail closed on any mismatch/orphan, update `users.password_enc`, re-wrap all `password_passkey` rows under `new_password`, revoke all `user` and `managed_work_host` sessions, and return `{ message, passkey_login_required: true }` with **no tokens**.
  - Add `CompletePasswordResetMode::RecoverPasskeys { recovery_code: String }` (`"recover_passkeys"`): requires verified email proof + recovery code + mandatory `new_password` (never reuses existing `users.password_enc`); opens `recovery` wrap, updates `users.password_enc`, deletes all `user_passkeys` rows and `password_passkey` wraps, seals a fresh standalone `password` wrap under `new_password`, revokes all `user` and `managed_work_host` sessions (`RevocationReason::PasskeyRecovered`), and returns `{ message }` with **no tokens**.
  - `destructive { acknowledge_data_loss: true }`: deletes all `user_passkeys` alongside `user_seed_wrappings` and revokes all sessions.

Left out:

- Exhaustive DB-tamper & structural security-invariant regression suite (ticket `006`).
- TypeScript and Rust SDK bindings (tickets `007`, `008`).

## Dependencies and decisions

- Depends on: [004](004-step-up-and-passkey-management.md).
- Blocker: awaits the user's live trial of `001`–`003`.
- Design: [design.md](../design.md)
- Decisions: [D-001](../decisions.md#d-001--cryptographic-and-seed-wrapping), [D-005](../decisions.md#d-005--recovery-code-optional-at-enrollment-mandatory-new-password-on-lost-passkey-recovery), [D-010](../decisions.md#d-010--durable-sessions-and-full-device-revocation-on-security-state-transitions).

## Implementation plan

Likely files:

- `services/opensecret/src/web/protected_routes.rs`
- `services/opensecret/src/web/login_routes.rs`
- `services/opensecret/src/main.rs`
- `services/opensecret/src/db.rs`

1. Implement the shared pre-rewrap 1:1 verification helper that checks count/key bijection and verifies every `user_passkeys` row opens its `password_passkey` wrap to the exact expected `plaintext_seed` under `FOR UPDATE` + `password_enc` CAS.
2. Wire 2FA `change_password` and `recovery_enroll`/`recovery_rotate`/`recovery_disable` step-up requirements and `lock_recovery_management_user` updates.
3. Add `passkeys_enrolled` to `/password-reset/v2/options`, update `preserve` and `destructive` modes on `/password-reset/v2/complete`, and add the `recover_passkeys` mode.
4. Add unit and disposable-DB tests covering 2FA password change, recovery enroll/rotate/disable, preserving reset, lost-passkey recovery, destructive reset, and non-2FA backward compatibility; run `scripts/test-recovery-flow.sh --in-shell`.

## Acceptance criteria

- [ ] 2FA `change_password` rejects requests without a `change_password` step-up token, re-wraps all enrolled passkeys under the new password in one transaction, revokes other `user` and `managed_work_host` sessions, and issues fresh durable `PasswordPasskey` tokens bound to the step-up `passkey_id`.
- [ ] 2FA `POST /protected/recovery-code/enroll`, `POST /protected/recovery-code/rotate`, and `DELETE /protected/recovery-code` require their respective action-scoped step-up tokens, while non-2FA accounts continue working with current password only.
- [ ] `/password-reset/v2/options` returns `passkeys_enrolled: true` for 2FA accounts and `false` otherwise after proof verification.
- [ ] Preserving password reset for a 2FA account re-wraps all passkeys under the new password, revokes all `user` and `managed_work_host` sessions, and returns `passkey_login_required: true` with no `access_token` or `refresh_token`; non-2FA preserving reset keeps returning tokens unchanged.
- [ ] `recover_passkeys` requires email proof, valid recovery code, and mandatory valid `new_password`, removes all `user_passkeys` and `password_passkey` wraps, seals a fresh standalone `password` wrap opening the original seed, revokes all sessions (`RevocationReason::PasskeyRecovered`), and returns no tokens.
- [ ] Destructive reset wipes `user_passkeys` along with `user_seed_wrappings` and revokes all sessions.
- [ ] `cargo fmt --all -- --check`, `cargo clippy --locked --all-targets --all-features -- -D warnings`, `cargo test --locked --all-features`, `bash services/opensecret/scripts/test-recovery-flow.sh --in-shell`, and disposable DB tests pass.

## Validation plan

Inside `nix develop --no-update-lock-file './services/opensecret?submodules=1#ci'` with `OPENSECRET_DEV_POSTGRES=0 OPENSECRET_DEV_ENV=0 OPENSECRET_DEV_CONTAINERS=0 RUSTFLAGS="-D warnings"`:

- `cd services/opensecret && cargo fmt --all -- --check`
- `cd services/opensecret && cargo clippy --locked --all-targets --all-features -- -D warnings`
- `cd services/opensecret && cargo test --locked --all-features --no-run --timings && cargo test --locked --all-features`
- `cd services/opensecret && bash scripts/test-recovery-flow.sh --in-shell`
- `.agents/skills/validate-opensecret/scripts/disposable_db_tests.sh`

## Results

Not started.
