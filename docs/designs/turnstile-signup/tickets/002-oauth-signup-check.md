---
id: "002"
status: planned
depends_on:
  - "001"
blockers: []
os: any
workload: heavy
---

# 002 — OAuth callbacks check a Turnstile token before creating an account

## Outcome

With `turnstile_mode` set to `watch` or `block`, a GitHub, Google or Apple
callback that is about to create an account verifies the request's
`turnstile_token` first, logs the outcome, and in `block` refuses the signup
unless the token passed. Sign-in to an existing account is unchanged and never
calls Cloudflare. Native Apple sign-in on iOS still creates accounts and is
recorded as `exempt`.

## Scope

Included:

- The optional `turnstile_token` field on `OAuthCallbackRequest`.
- The check in the account-creating branch of
  `find_or_create_user_from_oauth`, with the action `oauth_callback`.
- An explicit exempt marker from `handle_apple_native_signin`.
- Mapping a unique-constraint failure on OAuth account creation to the result
  the lookup would have given.
- The OAuth sections of `docs/signup-verification.md`.

Left out:

- `/register` (ticket 001, already merged).
- The `signup_checks` table and `turnstile_client_status` (ticket 003). This
  ticket only logs.
- Any change to how an existing connection signs in or to the
  `UserExistsNotLinked` branch.
- A request limit on the OAuth routes.
- SDK and client changes (tickets 004 to 006).

## Dependencies and decisions

Depends on [001](001-register-signup-check.md), which adds the module, the
settings and the errors this ticket uses. Read "The check" and "Where it runs"
in the [design](../design.md), and decisions
[D-002](../decisions.md#d-002--the-widget-runs-on-every-oauth-sign-in) and
[D-005](../decisions.md#d-005--native-apple-sign-in-on-ios-stays-exempt).

## Implementation plan

Likely files, in `services/opensecret`:

- `src/web/oauth_routes.rs`
- `src/main.rs`
- `docs/signup-verification.md`

1. Add `turnstile_token: Option<String>` with `#[serde(default)]` to
   `OAuthCallbackRequest`. Make sure the token cannot reach a log through a
   derived `Debug`.
2. Pass the token from `oauth_callback` into `find_or_create_user_from_oauth`.
   Pass an explicit exempt marker from `handle_apple_native_signin`, so the
   function cannot mistake "no token" for "exempt".
3. In the branch that found no account for the email, run the check with the
   action `oauth_callback` before `generate_twelve_word_seed` and before any
   write. Log one line with the route (`oauth_github`, `oauth_google`,
   `oauth_apple` or `apple_native`), mode, outcome and error codes. For
   `apple_native`, add Apple's `real_user_status` to the line when the
   identity token had one. Log `unavailable` as a warning. Never log the
   token, the email or the secret.
4. Leave the existing-connection branch and the `UserExistsNotLinked` branch
   untouched. Neither calls the verifier.
5. When `create_user_with_oauth_seed_wrap` fails on the unique email
   constraint, run the lookup once more and return what it gives: a sign-in
   when the connection now matches, `UserExistsNotLinked` otherwise. Keep the
   source checks in `src/security_invariants.rs` passing.
6. Extend `docs/signup-verification.md` with the OAuth routes, the action
   name, and the native Apple exemption.
7. Tests: `#[ignore]` database tests beside the existing `db_oauth_*` tests,
   with the verifier pointed at a stub.

## Acceptance criteria

- [ ] `OAuthCallbackRequest` deserializes with and without `turnstile_token`,
      and its `Debug` output does not contain the token.
- [ ] Database tests show, for a subject with no account: in `block` with no
      token the result is `SignupVerificationFailed`, no user row and no OAuth
      connection row exist afterward, and the stub received no request; in
      `block` with a token the stub passes, the account is created; in `block`
      with the stub unreachable the result is
      `SignupVerificationUnavailable`; in `watch` with no token the account is
      created.
- [ ] A database test shows that in `block` an existing connection signs in
      with no token and the stub receives zero requests.
- [ ] A database test shows that in `block` an email that belongs to an
      unlinked account still returns `UserExistsNotLinked` and the stub
      receives zero requests.
- [ ] A test shows the stub is called with a token only from the
      account-creating branch, and that the answer must carry the action
      `oauth_callback`: an answer with the action `register` is `failed`.
- [ ] A database test shows native Apple sign-in creates an account in
      `block` with no token and makes no request to the stub.
- [ ] A database test shows that an OAuth account creation that hits the
      unique email constraint returns the lookup's result instead of
      `InternalServerError`.
- [ ] The log line for a check contains the route, mode and outcome and does
      not contain the token or the email.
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
cargo test --locked --all-features --no-run --timings oauth
cargo test --locked --all-features oauth
```

From the repository root:

```sh
.agents/skills/validate-opensecret/scripts/disposable_db_tests.sh
just lane os-rust
just lane repo
```

## Results

Not started.
