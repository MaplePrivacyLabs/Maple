---
id: "001"
status: planned
depends_on: []
blockers: []
os: any
workload: heavy
---

# 001 — `/register` checks a Turnstile token before creating an account

## Outcome

With `turnstile_mode` set to `watch` or `block`, `POST /register` verifies the
request's `turnstile_token` with Cloudflare before it hashes a password or
writes anything, logs the outcome, and in `block` refuses the signup unless
the token passed. With no mode set the backend behaves exactly as it does
today.

## Scope

Included:

- The Turnstile module: modes, the siteverify client, the outcome rules, the
  hostname and action rules, and the concurrency limit, all as the design's
  "The check" section says.
- Reading `turnstile_secret_key` and `turnstile_mode` at startup in `Dev`,
  `Prod` and `Local`, with trimming and the fall-back-to-off rule.
- The optional `turnstile_token` field on `RegisterCredentials` and the check
  in `register`, for both email and guest signup.
- Two new `ApiError` variants and their error codes.
- Mapping a unique-constraint failure on password-account creation to the
  existing "email already exists" error.
- The enclave outbound entry for `challenges.cloudflare.com` and its
  parent-host unit in the deployment guide.
- The lasting contract document.

Left out:

- The OAuth callbacks and native Apple sign-in (ticket 002).
- The `signup_checks` table, the `turnstile_client_status` field, and any
  migration (ticket 003). This ticket only logs.
- Sending `remoteip`, retrying siteverify, and Cloudflare's
  `idempotency_key`.
- `pcrDev.json`, `pcrProd.json`, and any release statement.
- SDK and client changes (tickets 004 to 006).

## Dependencies and decisions

None to wait on. Read "Wire contract", "The check", "Where it runs",
"Settings" and "Outbound host" in the [design](../design.md), and decisions
[D-003](../decisions.md#d-003--three-modes-watch-before-block),
[D-004](../decisions.md#d-004--block-refuses-when-cloudflare-cannot-be-reached),
[D-006](../decisions.md#d-006--the-mode-is-an-operator-setting-and-bad-settings-mean-off),
[D-008](../decisions.md#d-008--the-backend-checks-the-hostname-and-action-cloudflare-reports) and
[D-009](../decisions.md#d-009--a-hardened-siteverify-client-with-a-concurrency-limit).
Cloudflare's [server-side validation](https://developers.cloudflare.com/turnstile/get-started/server-side-validation/)
page is the reference for the siteverify request and response.

## Implementation plan

Likely files, in `services/opensecret`:

- `src/turnstile.rs` (proposed, new)
- `src/main.rs`
- `src/hosted.rs`
- `src/web/login_routes.rs`
- `entrypoint.sh`
- `docs/signup-verification.md` (proposed, new)
- `docs/nitro-deploy.md`
- `.env.sample`

1. Add `src/turnstile.rs`:
   - A mode with `Off`, `Watch` and `Block`, parsed from a trimmed, lowercased
     string. Anything else is an error the caller turns into `Off`.
   - A verifier holding a `reqwest::Client`, the secret key, the siteverify
     URL, the allowed hostnames, whether a missing `action` is acceptable, and
     a semaphore. The URL defaults to
     `https://challenges.cloudflare.com/turnstile/v0/siteverify` and is
     injectable so tests can point it at a stub. Build the client with a
     5 second connect timeout, a 10 second total timeout, no redirects, and no
     proxy. Read at most 16 KiB of body. Hold the secret key in
     `Zeroizing<String>` and keep it out of `Debug` output. Send `secret` and
     `response` and nothing else.
   - The semaphore allows 16 calls at once. A call that cannot get a permit
     within 2 seconds returns `unavailable` without making a request. Make
     both numbers constructor arguments so tests can use small ones.
   - An outcome type with `passed`, `failed`, `missing`, `unavailable` and
     `exempt`, classified exactly as the design's outcome table says, plus the
     hostname Cloudflare reported and its error codes filtered to the
     documented list. A missing or empty token is `missing`, and a token
     longer than 2048 characters is `failed`; neither makes a request.
   - The expected action is an argument: `register` here, `oauth_callback` in
     ticket 002.
   - A pure function that maps a mode and an outcome to "create the account"
     or one of the two new errors, as the design's mode table says.
2. In `src/hosted.rs`, add the compiled hostname lists: `app.maple.ai` and
   `auth.maple.ai` for `Prod`; `app-dev.maple.ai` and `auth-dev.maple.ai` for
   `Dev`. `Local` reads `TURNSTILE_HOSTNAMES` (comma-separated, trimmed,
   lowercased) and falls back to `localhost` and `example.com`. Only `Local`
   accepts an answer with no `action`.
3. In `src/main.rs`:
   - Add `ApiError::SignupVerificationFailed` (`403`, message
     `Signup verification failed`, error code `signup_verification_failed`)
     and `ApiError::SignupVerificationUnavailable` (`503`, message
     `Signup verification unavailable`, error code
     `signup_verification_unavailable`).
   - Read the two settings at startup: enclave secrets `turnstile_secret_key`
     and `turnstile_mode` outside `Local`, following `retrieve_kagi_api_key`;
     environment variables `TURNSTILE_SECRET_KEY` and `TURNSTILE_MODE` in
     `Local`. Trim both. No mode, or `off`, means the check is off. `watch` or
     `block` without a secret key, or an unrecognized mode, means off plus one
     `ERROR` log line that names the setting at fault and not its value. Log
     the effective mode on one line at every startup. Startup never fails
     because of these settings.
   - Carry the resulting check on `AppState`.
   - Map a unique-constraint failure from `create_user_with_password_seed_wrap`
     to `Error::UserAlreadyExists`, so `register` returns the existing
     `EmailAlreadyExists` response instead of `500`. Keep the source checks in
     `src/security_invariants.rs` passing.
4. In `src/web/login_routes.rs`:
   - Add `turnstile_token: Option<String>` with `#[serde(default)]` to
     `RegisterCredentials`. Make sure the token cannot reach a log through a
     derived `Debug`.
   - In `register`, run the check after both request limits and before
     `register_user`. Log one line with the route (`register_email` or
     `register_guest`), mode, outcome and error codes. Log `unavailable` as a
     warning. Never log the token, the email or the secret.
5. In `entrypoint.sh`, add `challenges.cloudflare.com` to `/etc/hosts` on the
   next unused loopback address and start a traffic forwarder for it on the
   next unused vsock port, matching the neighboring entries. In
   `docs/nitro-deploy.md`, add the matching parent-host allowlist entry and a
   service unit with `--num_workers 32`, `Restart=always`, `RestartSec=15s`
   and `StartLimitIntervalSec=0`.
6. Add the `TURNSTILE_*` variables to `.env.sample`, commented out, with a
   note that Cloudflare's test keys work in `Local`.
7. Write `docs/signup-verification.md`: the wire fields, the two errors, the
   modes and settings, the outcome and mode tables, the hostname and action
   rules, the log line, and how to turn the check on (one widget per
   environment allowing the environment's hostnames, the parent-host unit, the
   two settings, confirming the effective-mode line). Link it from
   `docs/oauth-callbacks.md`. Keep it to what belongs in a public repository:
   no private repository names and no fleet procedures.
8. Tests:
   - Unit tests in `src/turnstile.rs` against an in-process stub server, in
     the style of `spawn_flag_server` in `src/os_flags.rs`, covering each row
     of the outcome table, the hostname and action rules for hosted and
     `Local`, and the concurrency limit.
   - Unit tests for the mode parser, the settings fallback, the
     mode-and-outcome rule, and the two new errors.
   - One `#[ignore]` test against the real siteverify endpoint with
     Cloudflare's test secrets and `XXXX.DUMMY.TOKEN.XXXX`, to confirm the
     response shape the stub assumes.
   - `#[ignore]` database tests using the same disposable-database setup as
     the existing `db_*` tests.

## Acceptance criteria

- [ ] `RegisterCredentials` deserializes with and without `turnstile_token`.
- [ ] Tests against the stub show `passed` for `success: true` with an allowed
      hostname and the expected action; `failed` for `invalid-input-response`,
      `missing-input-response` and `timeout-or-duplicate`, and for
      `success: true` with a hostname off the list or a different action; and
      `unavailable` for `invalid-input-secret`, `missing-input-secret`,
      `bad-request`, `internal-error`, an unknown code, an empty code list, a
      token reason mixed with another reason, a `500` status, a non-JSON body,
      a body over 16 KiB, and a connection that is refused or times out.
- [ ] With hosted rules, `success: true` with no `action` is `failed`. With
      `Local` rules it is `passed`, and a present but different action is
      still `failed`.
- [ ] A missing token, an empty token, and a token over 2048 characters make
      no request to the stub.
- [ ] The request to the stub carries `secret` and `response` and no
      `remoteip`. A `302` from the stub is not followed.
- [ ] With a limit of 1 and a stub that holds its response, a second call
      returns `unavailable` after its wait and makes no request.
- [ ] The mode-and-outcome rule creates the account for every outcome in
      `watch`; in `block` it creates the account for `passed` and `exempt`,
      returns `SignupVerificationFailed` for `failed` and `missing`, and
      returns `SignupVerificationUnavailable` for `unavailable`.
- [ ] `SignupVerificationFailed` responds `403` with message
      `Signup verification failed` and error code
      `signup_verification_failed`; `SignupVerificationUnavailable` responds
      `503` with message `Signup verification unavailable` and error code
      `signup_verification_unavailable`.
- [ ] The mode parser accepts `off`, `watch` and `block` with surrounding
      whitespace and any letter case. A test shows `watch\n` with a secret key
      of `key\n` yields `watch` and the key `key`. An unrecognized mode, and
      `watch` or `block` without a secret key, yield off and do not return an
      error to startup.
- [ ] `Debug` output of the verifier and of `RegisterCredentials` does not
      contain the secret key or the token.
- [ ] Database tests show: in `block` with no token, `/register` is refused
      with `403` for both an email and a guest signup, no user row exists
      afterward, and the stub received no request; in `watch` with no token
      the account is created; in `off` the stub receives no request even when
      a token is sent.
- [ ] A database test shows that creating a password account for an email
      that already exists, past the lookup, surfaces as
      `Error::UserAlreadyExists`.
- [ ] The live `#[ignore]` test passes with the always-pass test secret,
      reports `failed` with the always-fail secret, and reports `failed` with
      the `timeout-or-duplicate` secret.
- [ ] `entrypoint.sh` has a hosts entry and a traffic forwarder for
      `challenges.cloudflare.com`, and neither the loopback address nor the
      vsock port is used by another entry. `docs/nitro-deploy.md` documents
      the matching parent-host unit with the same port and
      `--num_workers 32`.
- [ ] `docs/signup-verification.md` exists, is linked from
      `docs/oauth-callbacks.md`, and names no private repository.
- [ ] `git diff --stat origin/master -- '**/pcrDev.json' '**/pcrProd.json'`
      is empty.
- [ ] `just lane os-rust` and `just lane repo` pass.

## Validation plan

Follow `services/opensecret/AGENTS.md` and `$validate-opensecret` for the
shell and the disposable database. Compile tests before running them.

Inside `nix develop --no-update-lock-file './services/opensecret?submodules=1#ci'`
with `OPENSECRET_DEV_POSTGRES=0 OPENSECRET_DEV_ENV=0 OPENSECRET_DEV_CONTAINERS=0`,
from `services/opensecret`:

```sh
cargo test --locked --all-features --no-run --timings turnstile
cargo test --locked --all-features turnstile
cargo test --locked --all-features signup_verification
cargo test --locked --all-features turnstile_live -- --ignored
```

The last command needs outbound access to `challenges.cloudflare.com`. Run it
once.

From the repository root:

```sh
.agents/skills/validate-opensecret/scripts/disposable_db_tests.sh
just lane os-rust
just lane repo
```

## Results

Not started.
