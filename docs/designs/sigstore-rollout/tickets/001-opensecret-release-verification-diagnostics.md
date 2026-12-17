---
id: "001"
status: planned
depends_on: []
blockers: []
os: any
workload: heavy
---

# 001 — OpenSecret bounded diagnostics for `x-maple-release-verification`

## Outcome

OpenSecret's Transport V2 gateway accepts an optional inner encrypted `x-maple-release-verification` header, strips it before inner dispatch, records at most one report per `SessionId` through a monotonic one-way `AtomicBool`, and emits bounded allowlisted 60-second aggregate counts to CloudWatch under `opensecret.transport_v2.diagnostics`.

## Scope

Included:

- One-way `AtomicBool` latch on `Session` (`false -> true` only, never reset).
- Stripping all `x-maple-release-verification` logical headers at the Transport V2 gateway before dispatching to the inner Axum router.
- Strict allowlist parser for the five semicolon-separated fields (`outcome`, `source`, `reason`, `sdk`, `app`) with bounded cardinality (unknown values collapse to `other`; cap distinct `sdk` version buckets in memory to 32 with overflow collapsing to `other`).
- 60-second aggregate diagnostic events under `opensecret.transport_v2.diagnostics` and docs update in `services/opensecret/docs/transport-v2-diagnostics.md`.

Out of scope:

- Do not modify `services/opensecret/src/client_app.rs` or SQS usage attribution (`sqs.rs`).
- Do not change outer HTTP headers, CORS configuration, or `/v3/session` handshake semantics.
- Do not emit user IDs, session IDs, raw header text, or arbitrary client strings in logs.

## Dependencies and decisions

None. Applies D-001 and D-003 in [decisions.md](../decisions.md) and [design.md](../design.md).

## Implementation plan

1. In `services/opensecret/src/transport_v2/session.rs`:
   - Add `release_verification_recorded: AtomicBool` (initialized `AtomicBool::new(false)`) to `Session`.
   - Expose `pub(crate) fn claim_release_verification_report(&self) -> bool` on `Session` (and forward from `AdmittedRequest`) implemented as `!self.release_verification_recorded.swap(true, Ordering::AcqRel)`. Provide no method that clears it back to `false`.
2. In `services/opensecret/src/transport_v2/diagnostics.rs`:
   - Define fixed allowlist enums/parsers for `x-maple-release-verification`:
     - `outcome`: `pass`, `fail`, `other`
     - `source`: `embedded`, `fetched`, `cache`, `none`, `other`
     - `reason`: `none`, `trust-refresh-failed`, `bundle-fetch-failed`, `bundle-timeout`, `bundle-not-found`, `bundle-too-large`, `observation-timeout`, `json-syntax-error`, `tlog-index-mismatch`, `tlog-unknown-log`, `timestamp-untrusted-authority`, `dsse-signature-invalid`, `checkpoint-origin-mismatch`, `statement-malformed`, `statement-unsupported`, `statement-environment-mismatch`, `statement-measurement-mismatch`, `verifier-failed`, `other`
     - `sdk`: accept `<family>/<major>.<minor>` where `<family>` is `ts` or `rust` and `<major>`/`<minor>` are 1–3 ASCII digits; cap distinct tracked `sdk` strings to 32 entries with any overflow or invalid value collapsed to `other`
     - `app`: `chat`, `work`, `proxy`, `other`
   - Track counts in `Diagnostics` and flush non-zero counts in the existing 60-second maintenance pass under target `opensecret.transport_v2.diagnostics` with `kind="release_verification_aggregate"`, `outcome`, `source`, `reason`, `sdk`, `app`, `window`, and `total`.
3. In `services/opensecret/src/transport_v2/gateway.rs`:
   - During logical request preparation (after decryption and header validation, before inner dispatch), extract all `x-maple-release-verification` headers (case-insensitive) and remove them from the forwarded `HeaderMap`.
   - When at least one header was present and `admitted.claim_release_verification_report()` returns `true`, record the parsed report (if more than one header was sent or the header is non-UTF-8/malformed, collapse fields to `other`). Never reject an otherwise valid request because of this header.
4. Update `services/opensecret/docs/transport-v2-diagnostics.md` with the new `release_verification_aggregate` event fields and a sample CloudWatch Logs Insights query.
5. Add unit and gateway tests covering valid pass/fail parsing, monotonic once-per-session deduplication (second request on same session ignored, concurrent claims race safely), header stripping before inner handlers, invalid/duplicate/oversized/injection values collapsing to `other`, and the 32-bucket `sdk` cardinality cap.

## Acceptance criteria

- [ ] `Session::claim_release_verification_report` returns `true` on the first call and `false` on every subsequent call, with no API able to reset it to `false`.
- [ ] Inner Axum route handlers never see `x-maple-release-verification` even when the client sends one or multiple copies (any casing).
- [ ] A valid `x-maple-release-verification` header increments exactly one aggregate counter per session; subsequent requests on the same session do not increment it again.
- [ ] Unknown keys, oversized/garbage values, newline/log-injection attempts, duplicate headers, and more than 32 distinct `sdk` versions collapse cleanly to bounded allowlisted values (`other`) without failing the request.
- [ ] `services/opensecret/docs/transport-v2-diagnostics.md` documents the new fields and CloudWatch query accurately.
- [ ] `services/opensecret/src/client_app.rs` and `services/opensecret/src/sqs.rs` are untouched.
- [ ] Formatter, Clippy (`-D warnings`), and tests pass cleanly.

## Validation plan

Run inside `nix develop --offline --no-update-lock-file './services/opensecret?submodules=1'` with `OPENSECRET_DEV_POSTGRES=0 OPENSECRET_DEV_ENV=0 OPENSECRET_DEV_CONTAINERS=0` (compiling Cargo test selections with `--no-run --timings` before running them):

```sh
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked --lib transport_v2 --no-run --timings
cargo test --locked --lib transport_v2
```

## Results

Not started.
