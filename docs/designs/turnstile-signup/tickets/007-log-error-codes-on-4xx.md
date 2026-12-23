---
id: "007"
status: planned
depends_on:
  - "001"
blockers: []
os: any
workload: heavy
---

# 007 — Log Cloudflare's error codes when siteverify answers 4xx

## Outcome

When Cloudflare's siteverify answers with a 4xx status and a readable JSON
body, the signup check's log line carries the `error-codes` from that body.
An operator who sets the wrong secret key sees `invalid-input-secret` in the
log instead of a line that looks the same as a Cloudflare outage. The outcome
does not change: a non-2xx answer is still `unavailable`.

## Scope

Included:

- Reading the body of a 4xx siteverify answer, with the existing size limit,
  and keeping its `error-codes` on the verification result.
- A stub test that answers `400` with `invalid-input-secret`, the way real
  Cloudflare answers a made-up secret.
- A line in `services/opensecret/docs/signup-verification.md` saying a 4xx
  answer is `unavailable` and its error codes are logged.

Left out:

- Any change to outcomes, modes, HTTP status codes or the wire contract. A 4xx
  answer stays `unavailable`, which `block` turns into a 503.
- 5xx answers, redirects and transport failures. They keep today's handling.
- Retries, or any handling for undocumented Cloudflare rate-limit markers.

## Dependencies and decisions

Depends on [001](001-register-signup-check.md), which added the verifier in
`src/turnstile.rs`. Read "The check" and "What is saved" in the
[design](../design.md). The log line's fields are set by
[D-014](../decisions.md#d-014--only-the-outcome-is-saved-with-the-account).

## Implementation plan

Likely files, in `services/opensecret`:

- `src/turnstile.rs`
- `docs/signup-verification.md`

1. In the verifier, when the status is a 4xx, read the body through
   `read_body_limited` with `MAX_RESPONSE_BYTES` and try to parse the
   `error-codes` from it. Return `unavailable` with those codes. If the body
   can't be read or parsed, return `unavailable` with no codes, as today.
2. Keep every other non-2xx status on today's path.
3. Make sure the codes reach the existing log line's `error_codes` field
   through the same path a 200 answer's codes take. Don't log the body itself.
4. Add the doc line.

## Acceptance criteria

- [ ] A stub test that answers `400` with
      `{"success":false,"error-codes":["invalid-input-secret"]}` gives
      `unavailable` with the error code `invalid-input-secret`.
- [ ] A stub test that answers `400` with a body that isn't JSON gives
      `unavailable` with no error codes.
- [ ] A stub test that answers `500` still gives `unavailable` with no error
      codes.
- [ ] Existing turnstile tests pass unchanged, including the log-line test.
- [ ] `git diff --stat origin/master -- '**/pcrDev.json' '**/pcrProd.json'`
      is empty.
- [ ] `just lane os-rust` passes.

## Validation plan

Follow `services/opensecret/AGENTS.md` for the shell. Compile tests before
running them.

Inside `nix develop --no-update-lock-file './services/opensecret?submodules=1#ci'`
with `OPENSECRET_DEV_POSTGRES=0 OPENSECRET_DEV_ENV=0 OPENSECRET_DEV_CONTAINERS=0`,
from `services/opensecret`:

```sh
cargo test --locked --all-features --no-run --timings turnstile
cargo test --locked --all-features turnstile
```

From the repository root:

```sh
just lane os-rust
```

## Results

Not started.
