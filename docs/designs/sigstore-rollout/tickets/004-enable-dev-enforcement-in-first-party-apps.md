---
id: "004"
status: planned
depends_on: ["002", "003"]
blockers: []
os: any
workload: heavy
---

# 004 — Enable Dev release-verification enforcement in first-party apps and proxy

## Outcome

All in-tree first-party Development targets (Research web/desktop/mobile, Research native OAuth, Maple Work, and `maple-proxy`) opt into `requireReleaseVerification` when configured for Development, while Production builds remain report-only everywhere.

## Scope

Included:

- Wire `requireReleaseVerification: environment === "development"` in `apps/maple-research/frontend/src/config/openSecretClientConfig.ts`.
- Wire `.with_require_release_verification(environment == Pcr0Environment::Development)?` in:
  - `apps/maple-research/frontend/src-tauri/src/native_oauth.rs`
  - `apps/maple-agent/app/src/backend/local.rs`, `apps/maple-agent/app/src/backend/deletion.rs`, and `apps/maple-agent/crates/maple-agent/src/maple_api.rs`
  - `proxy/src/proxy.rs` (for official environment policies; preserve static-allowlist proxy setups if any exist without setting `true`)
- Unit tests at each app's config/builder seam proving Development sets enforcement `true` and Production keeps enforcement `false`.

Out of scope:

- Do not enable Production enforcement in any app.
- Do not modify `apps/maple-auth` (pins `@mapleai/sdk` from npm; will flip after npm publish).
- Do not change user-facing UI.

## Dependencies and decisions

Depends on tickets `002` and `003`. Applies D-004 in [decisions.md](../decisions.md) and [design.md](../design.md).

## Implementation plan

1. **Research frontend (`apps/maple-research/frontend/`):**
   - Update `src/config/openSecretClientConfig.ts` to set `requireReleaseVerification: environment === "development"` inside `pcrConfig`.
   - Update or add tests in `src/config/` verifying `"development"` sets `requireReleaseVerification: true` and `"production"` sets `requireReleaseVerification: false`.
2. **Research native OAuth (`apps/maple-research/frontend/src-tauri/`):**
   - In `src/native_oauth.rs`, pass `.with_require_release_verification(pcr0_environment == Pcr0Environment::Development)?` when building `OpenSecretClient`.
   - Add a unit test verifying the Dev vs Prod mapping helper.
3. **Maple Work (`apps/maple-agent/`):**
   - In `app/src/backend/local.rs`, `app/src/backend/deletion.rs`, and `crates/maple-agent/src/maple_api.rs`, call `.with_require_release_verification(release_verifier.environment() == Pcr0Environment::Development)?` at every official `OpenSecretClient::new_with_release_verifier` call site (including login, guest login, OAuth, authenticated session, and account deletion).
   - Add/extend unit tests proving Development clients enforce and Production clients stay report-only while continuing to share the single `ReleaseVerifier`.
4. **Proxy (`proxy/`):**
   - In `proxy/src/proxy.rs`, call `.with_require_release_verification(pcr0_environment == Pcr0Environment::Development)?` when constructing `OpenSecretClient` for official environments.
   - Add a unit test covering Dev vs Prod configuration.

## Acceptance criteria

- [ ] Research frontend `openSecretClientConfig()` sets `pcrConfig.requireReleaseVerification === true` when `VITE_OPEN_SECRET_PCR_ENVIRONMENT=development` and `false` for `production` / default.
- [ ] Research native OAuth, every `OpenSecretClient::new_with_release_verifier` site in `apps/maple-agent`, and `proxy/src/proxy.rs` enable release-verification enforcement for `Pcr0Environment::Development` and keep it `false` for `Pcr0Environment::Production`.
- [ ] No Production target enforces release verification yet.
- [ ] `apps/maple-auth` is untouched.
- [ ] Targeted unit tests and linters pass for Research frontend, Research Rust, Maple Work, and Proxy.

## Validation plan

Run in each component's pinned Nix shell (compiling Cargo test selections with `--no-run --timings` first):

- Research frontend (`nix develop --offline --no-update-lock-file .#ci`): typecheck and run `openSecretClientConfig` tests.
- Research Rust (`apps/maple-research/frontend/src-tauri`): `cargo fmt --check`, compile + run `native_oauth` / `open_secret_config` tests.
- Maple Work (`nix develop --offline --no-update-lock-file ./apps/maple-agent`): `cargo fmt --check`, clippy on touched crates, compile + run `maple_api`, `local::tests`, and `deletion` tests.
- Proxy (`nix develop --offline --no-update-lock-file ./proxy`): `cargo fmt --check`, clippy `-D warnings`, compile + run proxy unit tests.

## Results

Not started.
