---
id: "003"
status: planned
depends_on: []
blockers: []
os: any
workload: heavy
---

# 003 — Rust SDK header latch and opt-in release-verification enforcement

## Outcome

`maple-sdk` attaches `x-maple-release-verification` as an inner encrypted header on the first `/v2/request` sent after background release verification settles (once per session), and exposes `OpenSecretClient::with_require_release_verification(bool)` (default `false`) to fail closed before session acceptance without legacy PCR0 fallback when enabled.

## Scope

Included:

- Per-session non-blocking `x-maple-release-verification` inner-header latch (`outcome`, `source`, `reason`, `sdk`, `app`; mapping `Remote` -> `fetched` and `Unavailable` -> `none`; folding `refresh_error == Some("trust-refresh-failed")` into `reason=trust-refresh-failed`, omitting any `refresh` key; stripping caller-supplied headers of the same name).
- `OpenSecretClient::with_require_release_verification(self, require: bool) -> crate::Result<Self>` (default `false`; returns `Error::Configuration` when `require == true` on `Pcr0TrustPolicy::from_static_allowlist`).
- Enforcing handshake path in `TransportV2Client::establish_session`: await `verifier.observe(&document)` before returning `TransportV2Session`; reject any non-`Verified` or non-`tlog_verified` outcome with a typed error; skip legacy signed PCR0 history fallback while keeping Nitro attestation and exact-loopback mock boundaries mandatory.

Out of scope:

- Do not flip enforcement on in `apps/maple-agent`, `apps/maple-research`, or `proxy` (ticket 004).
- Do not add a new `ClientApp` variant or touch `services/opensecret/`.
- Do not change default behavior for existing `OpenSecretClient::new*` callers (stays report-only).

## Dependencies and decisions

None. Applies D-001, D-002, D-003, and D-004 in [decisions.md](../decisions.md) and [design.md](../design.md).

## Implementation plan

1. In `sdk/rust/src/release_verification/mod.rs`:
   - Add a small formatter building the `x-maple-release-verification` value matching the TypeScript SDK wire format:
     - `outcome`: `pass` for `Verified` (only when `tlog_verified`), else `fail`.
     - `source`: `Embedded` -> `embedded`, `Cache` -> `cache`, `Remote` -> `fetched`, `Unavailable` -> `none`.
     - `reason`: `none` on pass; `trust-refresh-failed` if `refresh_error == Some("trust-refresh-failed")`, else `result.category`.
     - `sdk`: `rust/<major>.<minor>` derived from `env!("CARGO_PKG_VERSION")` (e.g. `rust/5.1`).
     - `app`: `chat`, `work`, `proxy`, or `other` when no `ClientApp` is configured.
2. In `sdk/rust/src/transport_v2/client.rs` and `sdk/rust/src/error.rs`:
   - Add `require_release_verification: bool` (default `false`) to `TransportV2Client`.
   - Add a per-session one-shot report latch on `TransportV2Session` (for example `Arc<Mutex<Option<String>>>` plus an `AtomicBool` so once taken it is never emitted again for that session).
   - In `establish_session`:
     - When `self.require_release_verification` is `true` and `!self.use_mock_attestation`:
       - Verify full Nitro attestation (COSE signature, cert chain, freshness, transcript binding) without requiring the PCR0 to pass the legacy signed PCR0 allowlist/history gate.
       - Await `verifier.observe(&document)` before returning `TransportV2Session`. Reject with a dedicated `TransportV2Error` variant (mapped into `crate::Error`) if `outcome != Verified || !tlog_verified`.
       - Store the formatted pass header in the new session's latch so the first `/v2/request` carries it.
     - When `self.require_release_verification` is `false`:
       - Preserve existing legacy PCR0 check and background spawned observation; pass the session's latch handle into the spawned task so it populates the header upon settlement without blocking session establishment or requests.
   - In `seal_with_id` / logical request header construction (`client.rs` and `transport_v2/client.rs`):
     - Always strip any caller-supplied `x-maple-release-verification` header (case-insensitive).
     - If the session's latch holds a settled header and has not yet been sent, consume it and attach `x-maple-release-verification` (substituting the client's configured `app` label cleanly).
     - Keep `seal_encoded` / retry-on-new-session clean so a fresh session gets its own latch.
3. In `sdk/rust/src/client.rs` (and `sdk/rust/src/lib.rs` exports if a new error variant is public):
   - Add `pub fn with_require_release_verification(self, require: bool) -> crate::Result<Self>` on `OpenSecretClient`.
   - Reject `require == true` when the client has no official `ReleaseVerifier` (i.e. `Pcr0TrustPolicy::from_static_allowlist`) with `Error::Configuration`.
   - Preserve backwards compatibility on all existing `OpenSecretClient::new*` constructors.
4. Add unit tests in `sdk/rust/src/release_verification/tests.rs`, `sdk/rust/src/transport_v2/client.rs`, and `sdk/rust/src/client/`:
   - Non-blocking report-only latch: request before slow observation settles sends no header; first request after settlement sends it once; next request omits it; caller-supplied headers are stripped.
   - Wire parity with TS format: `Remote` -> `fetched`, `Unavailable` -> `none`, `refresh_error` folded into `reason=trust-refresh-failed`, no `refresh` key, `sdk=rust/5.1`, `app=other` when unconfigured.
   - Enforcing mode: valid bundle passes even when legacy PCR0 history would reject; wrong-key, missing proof/checkpoint/timestamp, tampered PCR, and network failure block `establish_session`; `with_require_release_verification(true)` on a static allowlist returns `Err(Error::Configuration(_))`; exact-loopback mock server still works.

## Acceptance criteria

- [ ] `OpenSecretClient::with_require_release_verification(bool)` defaults to `false` across all constructors and returns `Error::Configuration` when set to `true` on a static PCR0 allowlist client.
- [ ] In report-only mode, `/v2/request` never waits for background verification, attaches `x-maple-release-verification` on the first request sent after verification settles (at most once per session), and strips caller-supplied copies.
- [ ] Header format matches ticket 002 identically (`outcome`, `source`, `reason`, `sdk=rust/<major>.<minor>`, `app`, no `refresh` key, `trust-refresh-failed` folded into `reason`).
- [ ] In enforcing mode, invalid or missing Sigstore evidence blocks `establish_session` before keys are returned, and valid Sigstore evidence succeeds without requiring legacy signed PCR0 history.
- [ ] All Cargo checks pass offline, including `cargo fmt --check`, `cargo clippy --all-targets --locked -- -D warnings`, `cargo test --lib --locked`, `cargo test --doc --locked`, and `RUSTDOCFLAGS="-D warnings" cargo doc --no-deps --locked`.

## Validation plan

Run inside `nix develop --offline --no-update-lock-file ./sdk` (from `sdk/rust/`, compiling every Cargo test selection with `--no-run --timings` first):

```sh
cargo fmt --check
cargo clippy --all-targets --locked -- -D warnings
cargo test --lib --locked --no-run --timings
cargo test --lib --locked
cargo test --doc --locked
RUSTDOCFLAGS="-D warnings" cargo doc --no-deps --locked
```

## Results

Not started.
