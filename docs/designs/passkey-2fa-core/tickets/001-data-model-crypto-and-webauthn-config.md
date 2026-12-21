---
id: "001"
status: planned
depends_on: []
blockers: []
os: any
workload: heavy
---

# 001 — Passkey data model, composite seed wrapping, and WebAuthn config

## Outcome

OpenSecret can store `user_passkeys` rows, seal and unwrap composite `password_passkey` seed wraps tied to canonicalized WebAuthn public keys, represent `AuthMethod::PasswordPasskey` in JWTs and durable `auth_sessions`, and construct fail-closed `webauthn-rs-core = "=0.6.2"` verifiers derived from `AppMode`.

## Scope

Included:

- Add `webauthn-rs-core = "=0.6.2"` to `services/opensecret/Cargo.toml` and `Cargo.lock`, and update `services/opensecret/deny.toml` ignore justifications for `RUSTSEC-2023-0071` and `RUSTSEC-2026-0387` to document the new public-key-verification consumer.
- Add timestamped Diesel migration creating `user_passkeys` (with `UNIQUE (project_id, rp_id, credential_id)` and `user_id` FK `ON DELETE CASCADE`) and updating `user_seed_wrappings` `credential_kind` check constraint to permit `'password_passkey'`, plus `services/opensecret/src/models/schema.rs` update.
- Add `services/opensecret/src/models/user_passkeys.rs` with typed queries, `MAX_PASSKEYS_PER_USER = 16`, and `MAX_PASSKEY_LABEL_CHARS = 64` label validation.
- Add `services/opensecret/src/passkeys.rs` with `WebAuthnConfig::from_app_mode` (hardcoded `maple.ai` origins in `Prod`/`Dev`, env-configured `WEBAUTHN_ALLOWED_ORIGINS` restricted to `http://localhost` / `http://localhost:<port>` only in `Local`, fail-closed in `Preview`/`Custom`), `CanonicalBytes` public-key canonicalization for `ES384`/`ES256`/`RS256` from parsed `COSEKey` coordinates, `sign_count` monotonicity (`(stored == 0 && asserted == 0) || asserted > stored`), and `backup_eligible` immutability checks.
- Extend `services/opensecret/src/seed_wrapping.rs` with `CredentialKind::PasswordPasskey`, `passkey_credential_lookup_hash`, `compute_password_passkey_auth_binding`, and `new_password_passkey_seed_wrapping` / verify helpers.
- Extend `services/opensecret/src/jwt.rs` with `AuthMethod::PasswordPasskey` (`"password_passkey"`), `services/opensecret/src/auth_sessions.rs` with backward-compatible `#[serde(default)] pub passkey_id: Option<Uuid>` on `AuthSessionRecord` and `RevocationReason::{PasskeyEnrolled, PasskeyRemoved, PasskeyRecovered}`, and `services/opensecret/src/main.rs` (`decrypt_seed_for_auth_context` and `AppState` wiring).

Left out:

- HTTP routes, challenge store, rate limiters, and step-up flows (tickets `002`, `004`, `005`).
- SDK changes (tickets `003`, `007`, `008`).
- Any EIF or PCR approval file changes.

## Dependencies and decisions

- Design: [design.md](../design.md)
- Decisions: [D-001](../decisions.md#d-001--cryptographic-and-seed-wrapping), [D-002](../decisions.md#d-002--separate-user_passkeys-table-with-explicit-trust-boundary), [D-003](../decisions.md#d-003--mapleai-only-relying-party-id-with-localhost-for-local-dev), [D-006](../decisions.md#d-006--pin-webauthn-rs-core-062-in-opensecret), [D-007](../decisions.md#d-007--userverification--preferred-with-strict-up--1-in-v1), [D-008](../decisions.md#d-008--pubkeycredparams-order-es384-es256-rs256-no-eddsa-in-v1), [D-010](../decisions.md#d-010--durable-sessions-and-full-device-revocation-on-security-state-transitions), [D-013](../decisions.md#d-013--appmode-hardcoded-proddev-origins-env-configured-localhost-only-in-local), [D-014](../decisions.md#d-014--per-account-cap-of-16-passkeys-and-64-character-labels).
- No prerequisite tickets.

## Implementation plan

Likely files:

- `services/opensecret/Cargo.toml`, `services/opensecret/Cargo.lock`, `services/opensecret/deny.toml`
- `services/opensecret/migrations/<timestamp>_passkey_2fa/up.sql` and `down.sql` (proposed)
- `services/opensecret/src/models/schema.rs`, `services/opensecret/src/models/mod.rs`, `services/opensecret/src/models/user_passkeys.rs` (proposed), `services/opensecret/src/models/user_seed_wrappings.rs`
- `services/opensecret/src/passkeys.rs` (proposed)
- `services/opensecret/src/seed_wrapping.rs`, `services/opensecret/src/jwt.rs`, `services/opensecret/src/auth_sessions.rs`, `services/opensecret/src/db.rs`, `services/opensecret/src/main.rs`

1. Pin `webauthn-rs-core = "=0.6.2"` in `services/opensecret/Cargo.toml`, regenerate `Cargo.lock`, verify zero `openssl-sys` normal/build dependency, and update `services/opensecret/deny.toml` ignore reasons.
2. Add the Diesel migration for `user_passkeys` and the `user_seed_wrappings` `credential_kind` check constraint; update `schema.rs` and add `models/user_passkeys.rs` plus `db.rs` trait methods.
3. Implement `src/passkeys.rs` for `AppMode`-derived RP/origin policy, `CanonicalBytes` public-key canonicalization (`ES384`, `ES256`, `RS256`), `sign_count` monotonicity, `backup_eligible` immutability, and label validation.
4. Add `CredentialKind::PasswordPasskey`, lookup hash, composite `auth_binding`, `AuthMethod::PasswordPasskey`, `AuthSessionRecord.passkey_id`, new `RevocationReason` variants, and `decrypt_seed_for_auth_context` dispatch.
5. Add unit tests covering every crypto/config/model invariant and verify migrations against a disposable Postgres DB.

## Acceptance criteria

- [ ] `cargo tree --manifest-path services/opensecret/Cargo.toml -i openssl-sys -e normal,build` reports nothing, and `cargo deny --manifest-path services/opensecret/Cargo.toml --all-features --locked check advisories bans` passes.
- [ ] Unit tests verify `compute_password_passkey_auth_binding` changes when any of `project_id`, `user_uuid`, `login_identifier`, `decrypted_password_verifier`, `rp_id`, `credential_id`, or `canonical_public_key` changes, and verify domain separation against `Password`, `OAuth`, and `Recovery` wraps.
- [ ] Unit tests verify `CanonicalBytes` canonicalization for `ES384`, `ES256`, and `RS256` keys and rejection of unsupported algorithms (`EdDSA`, `PS256`, `ES521`).
- [ ] Unit tests verify `WebAuthnConfig::from_app_mode` hardcodes exact `maple.ai` origins in `Prod`/`Dev` (ignoring `WEBAUTHN_ALLOWED_ORIGINS`), rejects non-`http://localhost` origins in `Local`, and fails closed in `Preview`/`Custom`.
- [ ] Unit tests verify `sign_count` allows `(0, 0)` and `asserted > stored`, rejects `stored > 0 -> 0` and `asserted <= stored`, and rejects any change to `backup_eligible`.
- [ ] Unit tests verify `AuthSessionRecord` deserializes existing JSON records without `passkey_id` and round-trips records with `passkey_id` and the new `RevocationReason` variants.
- [ ] Disposable DB test applies the migration (`up.sql`), exercises `user_passkeys` uniqueness and `user_seed_wrappings` `'password_passkey'` constraint, and confirms existing tests pass.
- [ ] `cargo fmt --all -- --check`, `cargo clippy --locked --all-targets --all-features -- -D warnings`, and `cargo test --locked --all-features` pass cleanly.

## Validation plan

Inside `nix develop --no-update-lock-file './services/opensecret?submodules=1#ci'` with `OPENSECRET_DEV_POSTGRES=0 OPENSECRET_DEV_ENV=0 OPENSECRET_DEV_CONTAINERS=0 RUSTFLAGS="-D warnings"`:

- `cd services/opensecret && cargo fmt --all -- --check`
- `cd services/opensecret && cargo clippy --locked --all-targets --all-features -- -D warnings`
- `cd services/opensecret && cargo test --locked --all-features --no-run --timings && cargo test --locked --all-features`
- `cargo deny --manifest-path services/opensecret/Cargo.toml --all-features --locked check advisories bans`
- `cargo tree --manifest-path services/opensecret/Cargo.toml -i openssl-sys -e normal,build`
- `.agents/skills/validate-opensecret/scripts/disposable_db_tests.sh` (or targeted disposable DB migration + passkey model test)

## Results

Not started.
