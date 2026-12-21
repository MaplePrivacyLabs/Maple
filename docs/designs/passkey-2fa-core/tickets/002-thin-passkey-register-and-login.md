---
id: "002"
status: planned
depends_on:
  - "001"
blockers: []
os: any
workload: heavy
---

# 002 — Thin passkey registration and two-step `/login/v2` flow

## Outcome

An authenticated email-and-password user without linked OAuth can enroll their first passkey (`POST /protected/passkeys/register/start` and `/finish`), and then sign in via two-step `POST /login/v2` -> `POST /login/v2/passkey/finish` to receive durable `AuthMethod::PasswordPasskey` tokens, while legacy `POST /login` returns `403 passkey_2fa_required` only after password verification succeeds.

## Scope

Included:

- Bounded enclave-memory `PasskeyChallengeStore` (monotonic `Instant` 5-minute TTL, single-use consumption, bound to Transport `SessionId`, per-`session_id` cap of 1 replacing prior, per-`user_id` cap of 8, global cap of 4,096; `Zeroizing` verified password verifier + `expected_password_enc` CAS; manual redacting `Debug`).
- Passkey challenge/assertion rate limiters in `services/opensecret/src/web/rate_limit.rs`; `/login/v2` shares the existing `login_attempt` limiter.
- `services/opensecret/src/web/passkey_routes.rs` mounted strictly inside `application_routes()` behind `validate_jwt` (never `host_safe_router`) with:
  - `POST /protected/passkeys/register/start` (1st-passkey path: takes `{ current_password, label }`, rejects guests, OAuth-only, hybrid OAuth accounts with `user_oauth_connections` or `oauth` wrap, and accounts that already have a passkey until ticket `004` adds 2nd+ step-up; advertises `[ES384, ES256, RS256]`, `attestation: "none"`, `user.id = user.uuid`, `userVerification: "preferred"`, `excludeCredentials`).
  - `POST /protected/passkeys/register/finish` (verifies `webauthn.create` via `webauthn-rs-core = 0.6.2` on same `TransportSession`, checks `expected_password_enc` CAS under `FOR UPDATE`, inserts `user_passkeys` + `password_passkey` wrap and deletes standalone `password` wrap in one DB transaction, revokes all other `user` and `managed_work_host` sessions with `RevocationReason::PasskeyEnrolled`, bumps `users.legacy_tokens_revoked_before`, and returns fresh durable `PasswordPasskey` tokens recording `passkey_id` in `AuthSessionRecord`).
- `POST /login/v2` and `POST /login/v2/passkey/finish` in `services/opensecret/src/web/login_routes.rs`:
  - `/login/v2` verifies email + password first with normal `401`/timing parity and `login_attempt` rate limiting; fails closed if both standalone `password` wrap and any `user_passkeys`/`password_passkey` wrap exist; returns `{ status: "authenticated", id, email, access_token, refresh_token }` for non-2FA users or `{ status: "passkey_required", challenge_id, public_key_options }` for 2FA users.
  - `/login/v2/passkey/finish` consumes the challenge on the same `TransportSession`, verifies `webauthn.get` (challenge, origin allowlist, `rpIdHash`, `UP = 1`, COSE signature, `sign_count`, `backup_eligible`), verifies the `password_passkey` AEAD seed wrap via composite `auth_binding`, atomically updates `sign_count`, `backup_state`, and `last_used_at` only after AEAD verify succeeds, and issues durable `PasswordPasskey` tokens with `passkey_id`.
- Legacy `POST /login`: verifies password first (`401` parity on wrong password), then returns `403` with `{ "error": "passkey_2fa_required", "message": "..." }` if any `user_passkeys` or `password_passkey` wrap exists.
- Reject OAuth login when the matched account has any `user_passkeys` or `password_passkey` wrap.

Left out:

- Reusable step-up ceremony, 2nd+ passkey registration, `GET`/`PATCH`/`DELETE /protected/passkeys`, and security notification emails (ticket `004`).
- 2FA `change_password`, recovery-code step-up, and `/password-reset/v2/*` updates (ticket `005`).
- SDK and browser harness changes (ticket `003`).

## Dependencies and decisions

- Depends on: [001](001-data-model-crypto-and-webauthn-config.md).
- Design: [design.md](../design.md)
- Decisions: [D-001](../decisions.md#d-001--cryptographic-and-seed-wrapping), [D-002](../decisions.md#d-002--separate-user_passkeys-table-with-explicit-trust-boundary), [D-007](../decisions.md#d-007--userverification--preferred-with-strict-up--1-in-v1), [D-008](../decisions.md#d-008--pubkeycredparams-order-es384-es256-rs256-no-eddsa-in-v1), [D-009](../decisions.md#d-009--enclave-memory-challenges-with-transport-v2v3-session-stickiness), [D-010](../decisions.md#d-010--durable-sessions-and-full-device-revocation-on-security-state-transitions).

## Implementation plan

Likely files:

- `services/opensecret/src/passkeys.rs` (challenge store + WebAuthn start/finish orchestration)
- `services/opensecret/src/web/passkey_routes.rs` (proposed)
- `services/opensecret/src/web/mod.rs`, `services/opensecret/src/web/login_routes.rs`, `services/opensecret/src/web/rate_limit.rs`, `services/opensecret/src/web/oauth_routes.rs`
- `services/opensecret/src/db.rs`, `services/opensecret/src/jwt.rs`, `services/opensecret/src/main.rs`

1. Implement `PasskeyChallengeStore` with bounded per-session/per-user/global caps, monotonic TTL, atomic consume, and `Zeroizing` + redacting `Debug`; add challenge/assertion rate limiters in `rate_limit.rs`.
2. Add atomic DB transaction helpers in `db.rs` for 1st-passkey enrollment (insert `user_passkeys` + `password_passkey` wrap, delete standalone `password` wrap, CAS `password_enc`, revoke other sessions, bump `legacy_tokens_revoked_before`) and post-AEAD passkey usage updates (`sign_count`, `backup_state`, `last_used_at`).
3. Implement `web/passkey_routes.rs` for `POST /protected/passkeys/register/start` and `/finish` and wire into `application_routes()` behind `validate_jwt`.
4. Implement `POST /login/v2`, `POST /login/v2/passkey/finish`, legacy `POST /login` `403 passkey_2fa_required`, and OAuth 2FA block.
5. Add unit tests (using real software-generated P-256 and P-384 WebAuthn registration/assertion fixtures verified through `webauthn-rs-core`) and disposable-DB end-to-end backend tests.

## Acceptance criteria

- [ ] Software-authenticator tests pass full registration (`ES256` and `ES384`) and `/login/v2` -> `/login/v2/passkey/finish` round trips, minting durable `AuthMethod::PasswordPasskey` tokens that open the user's seed via `decrypt_seed_for_auth_context`.
- [ ] Enrolling the 1st passkey deletes the standalone `password` wrap, revokes all other active `user` and `managed_work_host` sessions, bumps `users.legacy_tokens_revoked_before`, and records `passkey_id` on the new `AuthSessionRecord`.
- [ ] Legacy `POST /login` returns `401` on a wrong password (matching missing/non-2FA accounts) and `403 passkey_2fa_required` only when the password is correct for a 2FA-enabled account.
- [ ] `/login/v2/passkey/finish` and `/protected/passkeys/register/finish` reject replayed challenges, expired challenges, wrong `TransportSession`, wrong origin, `UP = 0`, `sign_count` downgrades, and `backup_eligible` changes.
- [ ] Mixed state (standalone `password` wrap plus any `user_passkeys` row or `password_passkey` wrap) fails closed on `/login` and `/login/v2`.
- [ ] OAuth accounts are rejected from passkey enrollment, and OAuth login fails closed if passkey state exists.
- [ ] `PasskeyChallengeStore` enforces per-session (1, replacing prior), per-user, and global caps without unbounded growth, and `Debug` output redacts all verifier/challenge fields.
- [ ] `cargo fmt --all -- --check`, `cargo clippy --locked --all-targets --all-features -- -D warnings`, `cargo test --locked --all-features`, and disposable DB tests pass.

## Validation plan

Inside `nix develop --no-update-lock-file './services/opensecret?submodules=1#ci'` with `OPENSECRET_DEV_POSTGRES=0 OPENSECRET_DEV_ENV=0 OPENSECRET_DEV_CONTAINERS=0 RUSTFLAGS="-D warnings"`:

- `cd services/opensecret && cargo fmt --all -- --check`
- `cd services/opensecret && cargo clippy --locked --all-targets --all-features -- -D warnings`
- `cd services/opensecret && cargo test --locked --all-features --no-run --timings && cargo test --locked --all-features`
- `.agents/skills/validate-opensecret/scripts/disposable_db_tests.sh`

## Results

Not started.
