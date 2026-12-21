# Passkey 2FA (Wave 1) decisions

Significant accepted choices for [passkey-2fa-core](design.md). Decisions D-001 through D-010 carry forward the agreed architecture direction; D-011 through D-015 record the Wave 1 scoping and contract choices made for this implementation.

## D-001 — Cryptographic AND seed wrapping

Accepted: 2026-12-17

**Choice:** When passkey 2FA is enabled, replace the standalone `password` row in `user_seed_wrappings` with composite `password_passkey` wraps (one per enrolled passkey) whose `auth_binding` commits to both the verified password verifier and the verified passkey public key.

**Why:** Neither a stolen password alone nor a DB writer flipping a boolean column can unwrap the user's seed.

**Tradeoff:** Requires pre-rewrap verification of every passkey wrap on password change and preserving password reset, and requires password + passkey step-up on credential/seed-root mutations. Whole-DB/row snapshot rollback remains an existing baseline PostgreSQL storage-integrity gap across OpenSecret.

## D-002 — Separate `user_passkeys` table with explicit trust boundary

Accepted: 2026-12-17

**Choice:** Store WebAuthn credential metadata and mutable login state (`sign_count`, `last_used_at`, `label`, `transports`, `backup_eligible`, `backup_state`) in a dedicated `user_passkeys` table rather than overloading `user_seed_wrappings`.

**Why:** Matches `users.password_enc` and `user_oauth_connections` and separates enclave-authenticated cryptographic identity (`project_id`, `user_id`, `rp_id`, `credential_id`, `cose_alg`, `public_key_data`) from untrusted DB hints.

**Tradeoff:** Requires maintaining a strict 1:1 bijection between `user_passkeys` rows and `password_passkey` wraps inside DB transactions and failing closed on any divergence.

## D-003 — `maple.ai`-only Relying Party ID (with `localhost` for local dev)

Accepted: 2026-12-17

**Choice:** Production and Dev use `rp_id = "maple.ai"` with distinct `rp.name` (`"Maple"` vs `"Maple (Dev)"`) and no `trymaple.ai` compatibility. Local dev uses `rp_id = "localhost"`.

**Why:** Unifies `app.maple.ai` and `auth.maple.ai` under one passkey namespace without legacy domain complexity.

**Tradeoff:** Dev and Prod share the `maple.ai` RP ID namespace (noted for future `#948` resident-key design), and local dev requires `localhost` rather than `127.0.0.1` because browsers reject IP literals for WebAuthn.

## D-004 — Hosted `auth.maple.ai` browser handoff for non-web clients in v1

Accepted: 2026-12-17

**Choice:** In v1, Tauri Desktop/Mobile, Maple Work GPUI, and CLI route passkey login and 2FA Security Settings through `auth.maple.ai` / `app.maple.ai` in the system browser using existing `native-handoff` grants (implemented in Wave 2).

**Why:** Tauri WebViews reject `navigator.credentials` for `rpId = "maple.ai"`, and browser handoff unifies every non-web client without per-OS CTAP2/AASA/assetlinks setup.

**Tradeoff:** Headless/SSH `maple-agent login` cannot complete loopback browser handoff in v1.

## D-005 — Recovery code optional at enrollment; mandatory new password on lost-passkey recovery

Accepted: 2026-12-17

**Choice:** Allow enrolling passkey 2FA without an enrolled recovery code (client UI warns strongly when `backup_state == false` and no recovery code or second passkey exists). Require a fresh `new_password` during lost-passkey recovery.

**Why:** Requiring recovery before 2FA adds enrollment friction; requiring `new_password` on lost-passkey recovery blocks a DB attacker who swapped `users.password_enc` (encrypted without AAD) from having the victim's recovered seed sealed to the attacker's password.

**Tradeoff:** Users who lose their only passkey without a recovery code must use destructive password reset, and lost-passkey recovery always rotates the password.

## D-006 — Pin `webauthn-rs-core = "=0.6.2"` in OpenSecret

Accepted: 2026-12-17

**Choice:** Pin `webauthn-rs-core = "=0.6.2"` in `services/opensecret/Cargo.toml` and update `services/opensecret/deny.toml` ignore justifications for `RUSTSEC-2023-0071` and `RUSTSEC-2026-0387`.

**Why:** `0.6.2` uses pure-Rust RustCrypto (`crypto-glue`, MSRV 1.89 vs pinned 1.91.1) with zero OpenSSL or native C dependencies and passes CI `cargo deny`. Strict pinning avoids signature breaks in `WebauthnCore::new_unsafe_experts_only`.

**Tradeoff:** Adds ~1.55 MB stripped to the release binary and introduces four MPL-2.0 crates (`webauthn-rs-core`, `webauthn-rs-proto`, `webauthn-attestation-ca`, `crypto-glue`; compatible with AGPL-3.0, acknowledged in the PR).

## D-007 — `userVerification = "preferred"` with strict `UP = 1` in v1

Accepted: 2026-12-17

**Choice:** Request `userVerification = "preferred"` and enforce `UP = 1` in v1.

**Why:** Platform authenticators and password managers still perform biometric/PIN verification (`UV = 1`), while YubiKeys without a FIDO2 PIN and non-biometric desktops still work as a second factor after password.

**Tradeoff:** Does not mandate on-device PIN/biometrics for second-factor hardware keys; `"required"` is reserved for passwordless `#948`.

## D-008 — `pubKeyCredParams` order `[ES384, ES256, RS256]` (no `EdDSA` in v1)

Accepted: 2026-12-17

**Choice:** Advertise `[ES384, ES256, RS256]` in that preference order and canonicalize verified public keys from parsed `COSEKey` coordinates into `CanonicalBytes` stored in an unbounded `public_key_data` column.

**Why:** Prefers P-384 where available, preserves mandatory P-256 support for Apple Secure Enclave, keeps `RS256` fallback for legacy TPMs, avoids `webauthn-rs-core 0.6.2`'s broken `EdDSA` validation (`SshPublicKeyEDUnsupported`), and avoids future schema migrations for post-quantum algorithms.

**Tradeoff:** Needs empirical browser/authenticator verification during the live trial of `001`–`003`.

## D-009 — Enclave-memory challenges with Transport V2/V3 session stickiness

Accepted: 2026-12-17

**Choice:** Store pending login, registration, and step-up challenges in bounded enclave memory keyed to Transport `SessionId` with monotonic `Instant` TTLs, paired with SDK non-replayable finish paths and proactive session refresh before Step 1.

**Why:** Enforces single-use replay protection without a DB nonce table and matches the existing `OAuthStateStore` pattern.

**Tradeoff:** Enclave restart or transport session reset mid-ceremony requires restarting the login or step-up prompt.

## D-010 — Durable sessions and full-device revocation on security-state transitions

Accepted: 2026-12-17

**Choice:** Issue all new tokens via `issue_durable_user_tokens`, record optional `passkey_id` inside AEAD-encrypted `AuthSessionRecord`, and revoke all other active sessions across all categories (including `managed_work_host`) plus bump `users.legacy_tokens_revoked_before` on 1st-passkey enrollment and lost-passkey recovery.

**Why:** Keeps Sessions & Devices accurate without zombie sessions and prevents stolen pre-2FA sessions or remote hosts from surviving a security transition.

**Tradeoff:** Users must re-approve remote hosts after enrolling their first passkey or completing lost-passkey recovery.

## D-011 — Split rollout into Wave 1 (Backend + SDKs) and Wave 2 (Clients)

Accepted: 2026-12-21

**Choice:** Scope this Capstan feature (`passkey-2fa-core`) to `services/opensecret/`, `sdk/` (TypeScript), and `sdk/rust/` (Rust). Defer `apps/maple-research`, `apps/maple-auth`, and `apps/maple-agent` to Wave 2.

**Why:** Passkey 2FA is opt-in per account, so OpenSecret must deploy `AuthMethod::PasswordPasskey` support before enrollment is enabled anywhere, and `@mapleai/sdk` must be published to npm before `apps/maple-auth` (which rejects in-tree SDK builds) can compile against it. Splitting here keeps the first PR deployable, publishable, and reviewable while unblocking all Wave 2 clients simultaneously.

**Tradeoff:** End-user UI lands in a follow-up feature PR rather than the same PR.

## D-012 — Thin live-trial path with disposable local browser harness

Accepted: 2026-12-21

**Choice:** Build tickets `001`–`003` first—ending with a minimal local-only browser trial harness under `sdk/examples/passkey-trial/`—and block tickets `004`–`008` on the user's live authenticator trial across Safari, Chrome + 1Password/Bitwarden, Windows Hello, Android, and YubiKey 5. Remove the trial harness in ticket `007` before opening the PR.

**Why:** Workers cannot access physical security keys or real browser WebAuthn stacks. Proving `[ES384, ES256, RS256]` and `UV = Preferred` early prevents reworking step-up, lifecycle re-wrapping, and SDK surfaces if an authenticator quirk shows up.

**Tradeoff:** Adds a small temporary harness in `003` that is deleted in `007`, and pauses Wave 1 midway until the user runs the trial.

## D-013 — `AppMode`-hardcoded Prod/Dev origins; env-configured `localhost` only in `Local`

Accepted: 2026-12-21

**Choice:** Hardcode `rp_id = "maple.ai"` and exact allowed origins for `AppMode::Prod` (`https://app.maple.ai`, `https://auth.maple.ai`) and `AppMode::Dev` (`https://app-dev.maple.ai`, `https://auth-dev.maple.ai`). Allow env-configured `WEBAUTHN_ALLOWED_ORIGINS` (restricted to `http://localhost` / `http://localhost:<port>`) only in `AppMode::Local`, and fail closed in `Preview` and `Custom`.

**Why:** Prevents misconfigured environment variables from widening trusted WebAuthn origins in Dev or Prod while supporting MDE's per-workspace `localhost:<port>` assignments in Local.

**Tradeoff:** Supporting WebAuthn on preview origins later will require an explicit code change.

## D-014 — Per-account cap of 16 passkeys and 64-character labels

Accepted: 2026-12-21

**Choice:** Cap enrolled passkeys at 16 per account and require trimmed non-empty labels of at most 64 UTF-8 characters.

**Why:** Covers multi-device setups and backup hardware keys while bounding `allowCredentials` / `excludeCredentials` payloads, DB rows, and pre-rewrap verification work on password change.

**Tradeoff:** Accounts cannot register a 17th passkey without deleting an existing one.

## D-015 — Retire `docs/designs/passkey-2fa-core/` before opening the PR

Accepted: 2026-12-21

**Choice:** Store Capstan docs as `repo-files` under `docs/designs/passkey-2fa-core/` during development and have Hamster retire the entire directory in the final commit before opening the PR.

**Why:** `Maple` is a public repository whose lasting architecture spec lives outside the repo; retiring the design directory keeps the PR diff focused on code, migrations, and tests.

**Tradeoff:** Historical Capstan design notes live in git history on the feature branch prior to retirement rather than as tracked files on `master`.
