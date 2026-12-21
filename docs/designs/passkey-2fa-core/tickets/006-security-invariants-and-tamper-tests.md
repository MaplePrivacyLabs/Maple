---
id: "006"
status: planned
depends_on:
  - "005"
blockers:
  - "the user's live trial of 001-003"
os: any
workload: heavy
---

# 006 — Security invariants and DB-tamper state-matrix test suite

## Outcome

Every security invariant, DB-tamper scenario, router-isolation boundary, and state-matrix transition in [design.md](../design.md) is locked down with automated regression tests in `services/opensecret/src/security_invariants.rs` and `services/opensecret/src/aead_db_tamper_tests/`.

## Scope

Included:

- Structural and unit invariant tests in `services/opensecret/src/security_invariants.rs`:
  - `/protected/passkeys/*` routes are mounted strictly inside `application_routes()` behind `validate_jwt` and never inside `host_safe_router`.
  - Every new struct holding password verifiers, plaintext seeds, challenges, or step-up secrets wraps sensitive fields in `Zeroizing` and redacts them in `Debug` output.
  - `POST /protected/api-keys` stays accessible to authenticated full-user 2FA sessions without passkey step-up and stays rejected for `managed_work_host` tokens; existing API keys survive passkey enrollment and removal.
- DB-tamper and full state-transition matrix tests in `services/opensecret/src/aead_db_tamper_tests/` (e.g., `services/opensecret/src/aead_db_tamper_tests/passkeys.rs`):
  - **Public-key swap attack:** Mutating `user_passkeys.public_key_data` (or `cose_alg` / `rp_id` / `credential_id`) fails AEAD unwrap on `/login/v2/passkey/finish` and never updates `sign_count`.
  - **Rogue passkey injection before `change_password` or preserving reset:** Inserting an attacker `user_passkeys` row or mutating a non-step-up passkey row causes pre-rewrap 1:1 verification to fail closed with zero wraps modified.
  - **Orphaned wrap / count mismatch:** Extra or missing `password_passkey` wrap relative to `user_passkeys` fails closed.
  - **Standalone `password` wrap replay:** Re-inserting a standalone `password` wrap alongside `user_passkeys` or `password_passkey` wraps fails closed on `/login`, `/login/v2`, and `change_password`.
  - **`users.password_enc` substitution before lost-passkey recovery:** Swapping `users.password_enc` with another user's ciphertext cannot cause `recover_passkeys` to seal the victim's seed to the attacker's password because `new_password` is mandatory and re-hashed fresh.
  - **Cross-user / cross-project row copy:** Copying a `user_passkeys` row or `password_passkey` wrap across users or projects fails AEAD unwrap.
  - **`sign_count` and `backup_eligible` enforcement:** Rejects `stored > 0 -> 0` downgrades, `asserted <= stored`, and any `backup_eligible` flip.
  - **OAuth mutual exclusion:** OAuth accounts cannot enroll passkeys; OAuth login fails closed if passkey state exists.
  - **Enumeration parity and DoS bounds:** Wrong passwords on `/login` and `/login/v2` return identical `401` and charge `login_attempt` regardless of 2FA enrollment; flooding pending challenges hits bounded per-session, per-user, and global caps cleanly.
  - **End-to-end state-matrix coverage:** Every transition from single-factor `password` -> 1st passkey -> 2nd passkey -> delete non-last -> delete last -> password change -> recovery enroll/rotate/disable -> preserving reset -> lost-passkey recovery -> destructive reset.

Left out:

- New production features (only bug fixes if a test exposes an actual invariant violation).
- SDK changes (tickets `007`, `008`, which run in parallel).

## Dependencies and decisions

- Depends on: [005](005-password-and-recovery-lifecycle.md).
- Blocker: awaits the user's live trial of `001`–`003`.
- Design: [design.md](../design.md)
- Decisions: [D-001](../decisions.md#d-001--cryptographic-and-seed-wrapping), [D-002](../decisions.md#d-002--separate-user_passkeys-table-with-explicit-trust-boundary), [D-005](../decisions.md#d-005--recovery-code-optional-at-enrollment-mandatory-new-password-on-lost-passkey-recovery), [D-009](../decisions.md#d-009--enclave-memory-challenges-with-transport-v2v3-session-stickiness), [D-010](../decisions.md#d-010--durable-sessions-and-full-device-revocation-on-security-state-transitions).

## Implementation plan

Likely files:

- `services/opensecret/src/security_invariants.rs`
- `services/opensecret/src/aead_db_tamper_tests.rs` and `services/opensecret/src/aead_db_tamper_tests/passkeys.rs` (proposed)

1. Add structural router-isolation, `Zeroizing`/redacted `Debug`, and API-key boundary assertions to `services/opensecret/src/security_invariants.rs`.
2. Add DB-tamper and full state-transition matrix tests in `services/opensecret/src/aead_db_tamper_tests/passkeys.rs` covering every attack vector and transition listed in Scope.
3. Fix any edge-case gap uncovered by the tests and verify the entire `os-rust`, `deps-opensecret`, `os-recovery-smoke`, and disposable DB suites pass.

## Acceptance criteria

- [ ] `security_invariants.rs` asserts `/protected/passkeys/*` is mounted strictly inside `application_routes()` behind `validate_jwt` and absent from `host_safe_router`, and asserts `Debug` redaction on all passkey/step-up secret structs.
- [ ] Tamper tests prove public-key swap, rogue passkey injection, orphan wrap / count mismatch, standalone `password` wrap replay, `users.password_enc` swap, and cross-user/cross-project row copy all fail closed without issuing tokens or mutating wraps.
- [ ] Tests prove `sign_count` downgrade and `backup_eligible` mutation are rejected, OAuth mutual exclusion holds in both directions, and `POST /protected/api-keys` stays usable for 2FA full-user sessions and blocked for `managed_work_host`.
- [ ] Tests prove wrong-password `401` parity on `/login` and `/login/v2` and bounded challenge-store behavior under saturation.
- [ ] Full `os-rust`, `deps-opensecret`, `os-recovery-smoke`, and disposable DB test suites pass cleanly.

## Validation plan

Inside `nix develop --no-update-lock-file './services/opensecret?submodules=1#ci'` with `OPENSECRET_DEV_POSTGRES=0 OPENSECRET_DEV_ENV=0 OPENSECRET_DEV_CONTAINERS=0 RUSTFLAGS="-D warnings"`:

- `cd services/opensecret && cargo fmt --all -- --check`
- `cd services/opensecret && cargo clippy --locked --all-targets --all-features -- -D warnings`
- `cd services/opensecret && cargo test --locked --all-features --no-run --timings && cargo test --locked --all-features`
- `cargo deny --manifest-path services/opensecret/Cargo.toml --all-features --locked check advisories bans`
- `cd services/opensecret && bash scripts/test-recovery-flow.sh --in-shell`
- `.agents/skills/validate-opensecret/scripts/disposable_db_tests.sh`

## Results

Not started.
