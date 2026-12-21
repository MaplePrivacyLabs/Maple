# Passkey Two-Factor Authentication (Wave 1: OpenSecret & SDKs)

Status: accepted direction for Wave 1 (`passkey-2fa-core`), starting from `origin/master`. Nothing described here is implemented yet; the wire contract will be frozen after the user's live authenticator trial of tickets `001`–`003`.

**Retirement:** Retire this entire `docs/designs/passkey-2fa-core/` directory in the final commit before opening the PR. Lasting architecture documentation is maintained outside this public repository; the lasting in-repo contract is the OpenSecret database schema, HTTP routes, security invariant tests, and published TypeScript and Rust SDK APIs.

## The problem

Maple email-and-password accounts currently authenticate with a single factor. A stolen password alone is enough to sign in and unwrap the user's encrypted seed. We want opt-in two-factor authentication using passkeys (WebAuthn/FIDO2) rather than TOTP:

- Passkeys bind authentication to the Relying Party ID and origin, blocking phishing, and work across platform authenticators (Touch ID, Face ID, Windows Hello, Android), synced password managers, and hardware security keys (YubiKey).
- Passkeys do not rely on tight wall-clock synchronization between clients and the Nitro Enclave. Freshness comes from 32-byte enclave CSPRNG challenges with a short monotonic (`Instant`) TTL in enclave memory.

This feature (`passkey-2fa-core`) builds Wave 1: the complete OpenSecret backend plus TypeScript and Rust SDKs. Passkey 2FA is opt-in per account, so shipping OpenSecret and both SDKs first is fully backward-compatible for every existing user. It lets us roll out enclave support for `AuthMethod::PasswordPasskey` before any user can enroll, and publish `@mapleai/sdk` to npm before `apps/maple-auth` (which rejects in-tree SDK builds) and the other Wave 2 clients consume it.

## What using it looks like

### Enrolling a first passkey (Web via TypeScript SDK)

```ts
// Pseudocode for the Wave 1 SDK contract (wire schema frozen after trial of 001-003)
const start = await client.startPasskeyRegistration({
  current_password: password,
  label: "MacBook Touch ID"
});
const credential = await navigator.credentials.create({
  publicKey: decodeCreationOptions(start.public_key_options)
});
const enrolled = await client.finishPasskeyRegistration({
  challenge_id: start.challenge_id,
  credential: encodeRegistrationCredential(credential)
});
// OpenSecret replaces the standalone password seed wrap with a composite
// password_passkey wrap, revokes all other sessions (including managed_work_host),
// bumps legacy_tokens_revoked_before, and returns fresh durable PasswordPasskey tokens.
```

### Two-step sign-in (`POST /login/v2` -> `POST /login/v2/passkey/finish`)

1. The client proactively refreshes its Transport V2/V3 session if less than 6 minutes remain on the 1-hour lifetime, then submits email and password to `POST /login/v2`.
2. For accounts without passkeys, OpenSecret returns `{ status: "authenticated", id, email, access_token, refresh_token }` using durable `AuthMethod::Password` sessions.
3. For accounts with passkeys, OpenSecret verifies the password first, stores a single-use enclave-memory challenge bound to the Transport `SessionId`, and returns `{ status: "passkey_required", challenge_id, public_key_options }`.
4. The client completes `navigator.credentials.get()` and posts the assertion to `POST /login/v2/passkey/finish` on the same Transport session.
5. OpenSecret verifies the WebAuthn assertion via `webauthn-rs-core = "=0.6.2"`, derives the composite `auth_binding` from the step-1 verified password snapshot and step-2 verified passkey public key, unwraps the `password_passkey` seed wrap, updates `sign_count`/`backup_state`/`last_used_at`, and issues durable `AuthMethod::PasswordPasskey` tokens.

Legacy clients calling `POST /login` against a 2FA-enabled account still have their password verified first (preserving `401` and rate-limit parity), then receive a structured `403` (`passkey_2fa_required`) directing them to update or sign in on the web.

## Boundaries and trust

### Trusted components

- Nitro Enclave memory, OS CSPRNG, monotonic clock (`Instant`), enclave root keys, and compiled `AppMode`.
- The user's own enrolled authenticator hardware or synced password manager once registered.
- Existing authenticated recovery codes when presented alongside verified email reset proofs.

### Untrusted inputs and adversaries we defend against

- **PostgreSQL read/write attacker:** Can read, modify, copy, or insert rows in `user_passkeys`, `user_seed_wrappings`, `users`, and `auth_sessions`. OpenSecret defends against key swaps (`public_key_data` tampering), rogue passkey injection before password change or preserving reset, standalone `password` wrap replay to bypass 2FA, `users.password_enc` substitution during lost-passkey recovery, and cross-user/cross-project row copies. Whole-DB or same-row ciphertext snapshot rollback remains an acknowledged baseline PostgreSQL storage-integrity gap across OpenSecret and is outside this feature's scope.
- **Network and edge proxy:** Sees only Transport V2/V3 encrypted carriers; cannot read passwords, challenges, WebAuthn assertions, or tokens.
- **Credential-stuffing and enumeration callers:** Cannot distinguish missing accounts, OAuth-only accounts, non-2FA accounts, and 2FA accounts when submitting wrong passwords on `/login` or `/login/v2`, and cannot evict legitimate enclave challenges via unauthenticated flooding.
- **Compromised `managed_work_host` token:** Cannot access `/protected/passkeys/*`, step-up routes, or `POST /protected/api-keys`.
- **Stolen password alone:** Cannot unwrap the user's seed or mint tokens once passkey 2FA is enabled.

### Deliberately out of scope for Wave 1

- **Client application UIs (Wave 2):** `apps/maple-research` Web/Tauri UI, `apps/maple-auth` hosted `password` provider and `localhost:5174` dev change, and `apps/maple-agent` GPUI/CLI browser bounce and `change_password` handoff. (Ticket `003` adds a temporary local-only browser trial harness under `sdk/examples/passkey-trial/` for the real-authenticator trial, which ticket `007` removes before the PR opens.)
- **Passwordless primary sign-in (`#948`), OAuth + passkey hybrid accounts, and TOTP/SMS 2FA.** Passkey enrollment rejects any account with a `user_oauth_connections` row or `oauth` seed wrap, and OAuth login rejects accounts with passkey 2FA enabled.
- **OS-native CTAP2 / passkey APIs** (`AuthenticationServices`, Windows `webauthn.dll`, Android Credential Manager).
- **`trymaple.ai` Relying Party compatibility** and `EdDSA` / `PS256` / `ES521` / `ML-DSA` algorithms in v1.
- **Enclave EIF release signing or PCR approval updates.** Ordinary PRs do not modify PCR approvals.

## Current behavior

Verified against `Maple` `origin/master`:

- **Seed wrapping (`services/opensecret/src/seed_wrapping.rs`, `models/user_seed_wrappings.rs`):** Supports `CredentialKind::{Password, OAuth, Recovery}` with domain-separated `CanonicalBytes` HMACs (`auth_binding` and `credential_lookup_hash`) and `decrypt_seed_for_auth_context` in `services/opensecret/src/main.rs`.
- **Durable sessions (`services/opensecret/src/auth_sessions.rs`, `models/auth_sessions.rs`, `jwt.rs`):** `AuthMethod` has `Password` and `OAuth`. `AuthSessionRecord` is AEAD-encrypted JSON with `#[serde(deny_unknown_fields)]` and `RevocationReason::{Logout, UserRevokedSession, UserRevokedHost, PasswordChanged, RefreshReuseDetected, SessionLimitEvicted}`. `issue_durable_user_tokens` creates durable `auth_sessions` rows, and `revoke_other_sessions_atomic` / `revoke_all_for_user_in_tx` cover both `user` and `managed_work_host` categories.
- **Rate limiting (`services/opensecret/src/web/rate_limit.rs`):** Already includes `login_attempt` (15/15m, keyed before DB lookup) and `password_stepup`, plus `recovery_management`. `/login/v2` shares `login_attempt`, and we add dedicated passkey challenge and assertion limiters.
- **Recovery credentials (`services/opensecret/src/web/protected_routes.rs`, `login_routes.rs`, `db.rs`):** Already implemented on `origin/master`: `GET /protected/recovery-code`, `POST /protected/recovery-code/enroll`, `POST /protected/recovery-code/rotate`, `DELETE /protected/recovery-code` (all calling `require_current_password` and `lock_recovery_management_user`), plus `POST /password-reset/v2/options` and `POST /password-reset/v2/complete` (`CompletePasswordResetMode::{Preserve, Destructive}`).
- **Router separation (`services/opensecret/src/main.rs`):** `application_routes()` separates full user routes (`validate_jwt`) from `host_safe_router` (`validate_user_or_managed_host_jwt`), guarded structurally by `services/opensecret/src/security_invariants.rs`.
- **SDK transport stickiness (`sdk/src/lib/encryptedApi.ts`, `sdk/src/lib/transportV2/runtime.ts`, `sdk/rust/src/client.rs`):** Both SDKs track non-replayable auth targets (`NON_REPLAYABLE_AUTH_TARGETS` and `permits_session_recovery()`) and retire transport sessions 30 seconds early (`SESSION_EXPIRY_SKEW_MS` / `SESSION_EXPIRY_SKEW`).

## The approach

### Data model and cryptographic binding

- **New `user_passkeys` table:** Stores `id` (UUID PK), `project_id`, `user_id` (`ON DELETE CASCADE`), `rp_id`, `credential_id` (`UNIQUE (project_id, rp_id, credential_id)`), `cose_alg`, `public_key_data` (`BYTEA`, unbounded for future PQ algorithms), `sign_count`, `transports` (`TEXT[]`), `backup_eligible` (immutable after registration), `backup_state` (updated on login), `label` (1–64 chars), `created_at`, `updated_at`, and `last_used_at`.
  - **Enclave-authenticated columns (in `auth_binding`):** `project_id`, `user_id`, `rp_id`, `credential_id`, `cose_alg`, `public_key_data`.
  - **Untrusted DB hints / defense-in-depth metadata:** `label`, `transports`, `last_used_at`, `backup_eligible`, `backup_state`, `sign_count`.
  - **Per-account bounds:** At most 16 enrolled passkeys per user; trimmed non-empty labels up to 64 UTF-8 characters.
  - **Migration note:** One-way once any user enrolls a passkey; keep standard Diesel `up.sql`/`down.sql` for clean local/test rollbacks before enrollment.
- **Composite `password_passkey` wraps in `user_seed_wrappings`:**
  - Extend the `credential_kind` check constraint to permit `'password_passkey'`.
  - `credential_lookup_hash` is a domain-separated HMAC of `(project_id, user_uuid, rp_id, credential_id)` under the enclave lookup key so multiple passkeys coexist and `DELETE` targets one exact wrap.
  - `auth_binding` commits to both factors via `CanonicalBytes("os.password-passkey-auth-binding.v1")`: `project_id`, `user_uuid`, `login_identifier_kind`, `normalized_login_identifier`, `decrypted_password_verifier`, `rp_id`, `credential_id`, and `canonical_public_key`.
  - `canonical_public_key` is encoded with `CanonicalBytes` directly from the parsed `COSEKey` coordinates that verified the signature (`("es384", x, y)`, `("es256", x, y)`, or `("rs256", n, e)`), avoiding CBOR re-serialization drift across library versions. `public_key_data` stores these canonical bytes.
  - **Strict 1:1 invariant:** A 2FA-enabled account has a strict 1:1 bijection between `user_passkeys` rows and `password_passkey` wraps and zero standalone `password` wraps. Any mixed state fails closed as a storage-integrity error.

### WebAuthn verification and `AppMode` origin policy

- Pin `webauthn-rs-core = "=0.6.2"` in `services/opensecret/Cargo.toml` (pure-Rust `crypto-glue`, zero OpenSSL/native C dependencies) and update `services/opensecret/deny.toml` justifications for `RUSTSEC-2023-0071` and `RUSTSEC-2026-0387` (public-key verification only). Record acknowledgment of the four MPL-2.0 crates (`webauthn-rs-core`, `webauthn-rs-proto`, `webauthn-attestation-ca`, `crypto-glue`; compatible with AGPL-3.0) in the PR notes.
- Configure `pubKeyCredParams` in order `[ES384, ES256, RS256]` (omitting `EdDSA`, which `0.6.2` rejects), `attestation = "none"`, `user.id = user.uuid` (16 bytes), `userVerification = "preferred"` with strict `UP = 1`, and pass all existing `credential_id`s in `excludeCredentials` during registration.
- Enforce WebAuthn L2/L3 `sign_count` monotonicity: `(stored == 0 && asserted == 0) || asserted > stored`. Reject any change to `backup_eligible`. Update `sign_count`, `backup_state`, and `last_used_at` only after AEAD seed-wrap verification succeeds.
- Derive RP ID, RP display name, and allowed origins from `AppState.app_mode`:
  - `AppMode::Prod`: `rp_id = "maple.ai"`, `rp_name = "Maple"`, origins `["https://app.maple.ai", "https://auth.maple.ai"]`.
  - `AppMode::Dev`: `rp_id = "maple.ai"`, `rp_name = "Maple (Dev)"`, origins `["https://app-dev.maple.ai", "https://auth-dev.maple.ai"]`.
  - `AppMode::Local`: `rp_id = "localhost"`, `rp_name = "Maple (Local)"`, origins from comma-separated `WEBAUTHN_ALLOWED_ORIGINS` where every entry must be `http://localhost:<port>` (or `http://localhost`), defaulting to `["http://localhost:5173", "http://localhost:5174"]` when unset.
  - `AppMode::Preview` and `AppMode::Custom(_)`: fail closed (reject WebAuthn operations) unless explicitly extended in a future change. Ignore `WEBAUTHN_ALLOWED_ORIGINS` outside `AppMode::Local`.

### Enclave challenge store, step-up ceremony, and routes

- **Bounded challenge store (`PasskeyChallengeStore`):** Mirrors `OAuthStateStore` with monotonic `Instant` TTL (5 minutes), single-use atomic consumption, Transport `SessionId` binding, per-`session_id` cap of 1 (replacing prior), per-`user_id` cap (8), and global cap (4,096). All verifier/challenge secrets use `Zeroizing` and manual redacting `Debug`.
- **Two-step login:**
  - `POST /login`: verifies password first (`login_attempt` + dummy hash parity); returns `403` with `{ "error": "passkey_2fa_required", "message": "..." }` if any passkey/wrap exists.
  - `POST /login/v2`: verifies password first; returns `{ status: "authenticated", ... }` for non-2FA users or `{ status: "passkey_required", challenge_id, public_key_options }` for 2FA users (caching `Zeroizing` verified password verifier + `expected_password_enc` CAS).
  - `POST /login/v2/passkey/finish`: consumes challenge on the same Transport `SessionId`, verifies assertion and AEAD seed wrap, updates metadata, and issues durable `AuthMethod::PasswordPasskey` tokens with `passkey_id` stored in `AuthSessionRecord`.
- **Reusable action-scoped step-up ceremony:**
  - `POST /protected/passkeys/step-up/start` takes `{ action, current_password }` where `action` is one of `register_passkey`, `delete_passkey`, `change_password`, `recovery_enroll`, `recovery_rotate`, `recovery_disable`. Verifies current password (`password_stepup` limiter) and returns `{ challenge_id, public_key_options }`.
  - `POST /protected/passkeys/step-up/finish` consumes the challenge on the same Transport `SessionId`, verifies the assertion and AEAD seed wrap, and stores a single-use short-lived (2-minute monotonic TTL) enclave-memory step-up grant returning `{ step_up_token }`.
  - The gated endpoint consumes `step_up_token` atomically, verifying `TransportSession`, `user_id`, `action`, `passkey_id`, and `expected_password_enc` CAS, and reuses the cached `Zeroizing` password verifier when re-wrapping seeds.
- **Protected passkey routes (full user router only, never `host_safe_router`):**
  - `GET /protected/passkeys` — list metadata (`id`, `label`, `created_at`, `last_used_at`, `backup_eligible`, `backup_state`, `transports`).
  - `POST /protected/passkeys/register/start` — for 1st passkey takes `{ current_password, label }`; for 2nd+ passkey takes `{ step_up_token, label }` (action `register_passkey`). Rejects OAuth accounts and accounts already at 16 passkeys.
  - `POST /protected/passkeys/register/finish` — verifies `webauthn.create`, inserts `user_passkeys` + `password_passkey` wrap. On 1st passkey, deletes standalone `password` wrap in the same DB transaction, revokes all other `user` and `managed_work_host` sessions (`RevocationReason::PasskeyEnrolled`), bumps `users.legacy_tokens_revoked_before`, sends a best-effort security email, and returns fresh durable `PasswordPasskey` tokens. On 2nd+ passkey, sends a best-effort security email and keeps existing sessions active.
  - `PATCH /protected/passkeys/:id` — updates `label` (1–64 chars).
  - `DELETE /protected/passkeys/:id` — requires `step_up_token` (`delete_passkey`). Deletes target passkey + its `password_passkey` wrap via `credential_lookup_hash`, revokes `user` sessions whose `AuthSessionRecord.passkey_id` matches (`RevocationReason::PasskeyRemoved`), sends a security email, and if removing the last passkey, atomically re-seals a standalone `password` wrap and returns fresh durable `Password` tokens.
- **Password & recovery lifecycle:**
  - `POST /protected/change_password`: for 2FA accounts, requires `step_up_token` (`change_password`), locks `users` `FOR UPDATE` with CAS on `password_enc`, proves 1:1 unwrap of every `user_passkeys` row against its `password_passkey` wrap yielding the exact same `plaintext_seed`, re-wraps all `password_passkey` rows under the new password verifier, revokes other `user` and `managed_work_host` sessions (`RevocationReason::PasswordChanged`), and returns fresh durable `PasswordPasskey` tokens bound to the step-up passkey.
  - `POST /protected/recovery-code/enroll`, `POST /protected/recovery-code/rotate`, `DELETE /protected/recovery-code`: for 2FA accounts, require action-scoped `step_up_token` (`recovery_enroll` / `recovery_rotate` / `recovery_disable`) and extend `lock_recovery_management_user` to check credential state under `FOR UPDATE`.
  - `POST /password-reset/v2/options`: adds `passkeys_enrolled: bool`.
  - `POST /password-reset/v2/complete`:
    - `preserve` for 2FA accounts: opens `recovery` wrap, decrypts `users.password_enc` to cross-check 1:1 unwrap of every passkey wrap against the recovered seed, updates `users.password_enc`, re-wraps all `password_passkey` rows, revokes all `user` and `managed_work_host` sessions, and returns `{ message, passkey_login_required: true }` with no tokens (`access_token` and `refresh_token` omitted).
    - `recover_passkeys { recovery_code }`: requires email proof + recovery code + mandatory `new_password`; opens `recovery` wrap, updates `users.password_enc`, deletes all `user_passkeys` and `password_passkey` wraps, seals a fresh standalone `password` wrap under `new_password`, revokes all `user` and `managed_work_host` sessions (`RevocationReason::PasskeyRecovered`), and returns `{ message }` with no tokens (user logs in with the new password).
    - `destructive`: wipes `user_passkeys` alongside all `user_seed_wrappings` and revokes all sessions.
  - `POST /protected/api-keys`: stays on authenticated full-user sessions with no passkey step-up (still blocked for `managed_work_host`).

### SDKs and Transport V2/V3 stickiness

- Both `sdk/` (TypeScript) and `sdk/rust/` expose `/login/v2`, `/login/v2/passkey/finish`, step-up, passkey management, and updated V2 password reset / lost-passkey recovery methods.
- Add `/login/v2` and `/login/v2/passkey/finish` to `anonymousPath()` in `sdk/src/lib/encryptedApi.ts`.
- Mark `/login/v2/passkey/finish`, `/protected/passkeys/register/finish`, and `/protected/passkeys/step-up/finish` non-replayable in `NON_REPLAYABLE_AUTH_TARGETS` (`sdk/src/lib/transportV2/runtime.ts`) and `permits_session_recovery()` (`sdk/rust/src/client.rs`), surfacing a clear "restart sign-in/action" error instead of silently re-handshaking and dropping enclave challenge state.
- Proactively refresh the Transport V2/V3 session before Step 1 (`/login/v2`, `register/start`, `step-up/start`) if fewer than 6 minutes remain before expiry, preventing the 30-second early-retirement skew from rotating sessions mid-biometric prompt.

## Tradeoffs

- **Wave 1 (OpenSecret + SDKs) before Wave 2 (Clients):** Adds one extra PR cycle before end users see UI, in exchange for deploying backward-compatible enclave support first, publishing `@mapleai/sdk` for `apps/maple-auth`'s strict build boundary, and keeping PR size reviewable. See [D-011](decisions.md#d-011--split-rollout-into-wave-1-backend--sdks-and-wave-2-clients).
- **Thin live-trial path (`001`–`003`) + disposable browser harness:** Adds a small temporary harness in `003` that `007` deletes, in exchange for verifying real Safari, Chrome + 1Password/Bitwarden, Windows Hello, Android, and YubiKey 5 behavior against `webauthn-rs-core = 0.6.2` before building step-up, lifecycle re-wrapping, and full SDK surfaces. See [D-012](decisions.md#d-012--thin-live-trial-path-with-disposable-local-browser-harness).
- **Two-step action-scoped `step_up_token` ceremony:** Adds two generic endpoints (`/protected/passkeys/step-up/start` and `/finish`) instead of per-endpoint start/finish pairs for `change_password`, `delete`, and three recovery routes. Keeps gated endpoints uniform while preserving strict action, `TransportSession`, and `expected_password_enc` CAS binding.
- **No tokens returned on 2FA preserving reset or lost-passkey recovery:** Forces one clean login after reset/recovery, avoiding minting `PasswordPasskey` tokens without a live assertion or leaving an unconfirmed post-recovery session.

## Open questions

- **Empirical authenticator compatibility (blocks `004`–`008`):** Confirm during the live trial of `001`–`003` that `pubKeyCredParams = [ES384, ES256, RS256]` and `webauthn-rs-core = 0.6.2` `userVerification = "preferred"` work cleanly across Safari, Chrome + 1Password/Bitwarden, Windows Hello, Android, and YubiKey 5 (including when a credential enrolled with `UV = 1` later authenticates from a non-UV path). If any authenticator misbehaves on `ES384`-first or `UV = Preferred`, adjust the contract before unblocking `004`.

## Supporting documents

- [Decision log](decisions.md)
- Existing contracts in this repository: `services/opensecret/src/seed_wrapping.rs`, `services/opensecret/src/auth_sessions.rs`, `services/opensecret/src/jwt.rs`, `services/opensecret/src/security_invariants.rs`, `services/opensecret/AGENTS.md`, `sdk/README.md`, `apps/maple-auth/AGENTS.md`
