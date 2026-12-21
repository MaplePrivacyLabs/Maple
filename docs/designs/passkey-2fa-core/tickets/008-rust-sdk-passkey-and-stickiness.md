---
id: "008"
status: planned
depends_on:
  - "005"
blockers:
  - "the user's live trial of 001-003"
os: any
workload: heavy
---

# 008 — Complete Rust SDK passkey APIs and transport stickiness

## Outcome

The Rust SDK (`maple-sdk` under `sdk/rust/`) supports `/login/v2`, `/login/v2/passkey/finish`, structured `Passkey2faRequired` error detection on legacy `/login`, action-scoped step-up, passkey CRUD, 2FA password/recovery lifecycle updates, non-replayable finish enforcement in `permits_session_recovery()`, and proactive Transport V2/V3 session refresh before Step 1.

## Scope

Included:

- Add Rust SDK client methods and typed request/response structs in `sdk/rust/src/`:
  - `login_v2` (enum response: `Authenticated(LoginResponse)` vs `PasskeyRequired { challenge_id, public_key_options }`) and `finish_passkey_login`.
  - Structured error mapping (e.g., `Error::Passkey2faRequired`) when legacy `login()` receives `403` with `{ "error": "passkey_2fa_required" }`, enabling Wave 2 `apps/maple-agent` to bounce 2FA users cleanly to `auth.maple.ai`.
  - Step-up (`start_passkey_step_up`, `finish_passkey_step_up`) and passkey CRUD (`list_passkeys`, `start_passkey_registration`, `finish_passkey_registration`, `rename_passkey`, `delete_passkey`).
  - Optional `step_up_token` support on `change_password` and recovery-code management methods (`enroll_recovery_code`, `rotate_recovery_code`, `disable_recovery_code`) without breaking existing callers.
  - Updated V2 password reset types: `passkeys_enrolled: bool` on options response, `RecoverPasskeys { recovery_code }` mode, and optional tokens + `passkey_login_required` on completion response (preserving non-2FA behavior).
  - Updated `RevocationReason` enum with `PasskeyEnrolled`, `PasskeyRemoved`, `PasskeyRecovered` (with forward-compatible unknown handling if already used).
- Update `permits_session_recovery()` in `sdk/rust/src/client.rs` to return `false` for `/login/v2/passkey/finish`, `/protected/passkeys/register/finish`, and `/protected/passkeys/step-up/finish`.
- Add proactive Transport V2/V3 session refresh before Step 1 calls (`/login/v2`, `/protected/passkeys/register/start`, `/protected/passkeys/step-up/start`) when fewer than 6 minutes remain before session expiry.
- Unit tests in `sdk/rust/` covering serialization, error mapping, non-replayable recovery handling, and proactive session refresh.

Left out:

- Bumping `sdk/rust/Cargo.toml` version or publishing to crates.io (handled by the SDK release workflow after PR merge).
- `apps/maple-agent` GPUI/CLI changes (Wave 2).
- TypeScript SDK changes (ticket `007`, which runs in parallel).

## Dependencies and decisions

- Depends on: [005](005-password-and-recovery-lifecycle.md).
- Blocker: awaits the user's live trial of `001`–`003`.
- Design: [design.md](../design.md)
- Decisions: [D-009](../decisions.md#d-009--enclave-memory-challenges-with-transport-v2v3-session-stickiness), [D-011](../decisions.md#d-011--split-rollout-into-wave-1-backend--sdks-and-wave-2-clients).

## Implementation plan

Likely files:

- `sdk/rust/src/client.rs`
- `sdk/rust/src/transport_v2/client.rs`
- `sdk/rust/src/error.rs` and `sdk/rust/src/types.rs` (or the existing request/response modules in `sdk/rust/src/`)

1. Update `permits_session_recovery()` in `sdk/rust/src/client.rs` and add proactive `< 6m` pre-Step-1 session refresh in `sdk/rust/src/transport_v2/client.rs` + `client.rs`.
2. Add `Passkey2faRequired` error parsing for legacy `403 passkey_2fa_required`, plus `login_v2`, `finish_passkey_login`, step-up, passkey CRUD, optional `step_up_token` on password/recovery calls, and updated V2 reset / `RevocationReason` types.
3. Add unit tests covering all new methods, error variants, `permits_session_recovery()`, and proactive refresh near expiry, and ensure downstream consumers (`apps/maple-agent` / `apps/maple-research` Tauri) remain source-compatible without breaking existing signatures.

## Acceptance criteria

- [ ] Unit tests verify `permits_session_recovery()` returns `false` for `/login/v2/passkey/finish`, `/protected/passkeys/register/finish`, and `/protected/passkeys/step-up/finish`.
- [ ] Unit tests verify Step 1 calls proactively refresh a Transport V2/V3 session with fewer than 6 minutes remaining and reuse a session with more than 6 minutes remaining.
- [ ] Unit tests verify legacy `login()` maps `403 passkey_2fa_required` to the structured `Passkey2faRequired` error without breaking `401` handling.
- [ ] Unit tests verify wire serialization/deserialization for `login_v2` (both branches), `finish_passkey_login`, step-up, passkey CRUD, 2FA password/recovery calls, `password_reset_v2_options`, and `password_reset_v2_complete` (both with and without tokens).
- [ ] `cargo fmt --check`, `cargo clippy --all-targets --locked -- -D warnings`, `cargo test --locked`, and `cargo deny --manifest-path sdk/rust/Cargo.toml --all-features --locked check advisories bans` pass cleanly.

## Validation plan

Inside `nix develop --no-update-lock-file ./sdk`:

- `cd sdk/rust && cargo fmt --check`
- `cd sdk/rust && cargo clippy --all-targets --locked -- -D warnings`
- `cd sdk/rust && cargo test --locked --no-run --timings && cargo test --locked`
- `cargo deny --manifest-path sdk/rust/Cargo.toml --all-features --locked check advisories bans`

## Results

Not started.
