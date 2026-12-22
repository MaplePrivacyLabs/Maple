---
id: "003"
status: planned
depends_on:
  - "002"
blockers: []
os: any
workload: heavy
---

# 003 — Each new account gets a saved signup check

## Outcome

In `watch` and `block`, every account created through `/register`, an OAuth
callback, or native Apple sign-in gets one `signup_checks` row recording the
route, mode, outcome and the context the design lists. An operator can join
that row to the account to see who passed, who failed, and who sent no token.

## Scope

Included:

- A reversible Diesel migration for `signup_checks`, with the schema and model
  code.
- The optional `turnstile_client_status` field on `RegisterCredentials` and
  `OAuthCallbackRequest`.
- A best-effort insert after the account is created, on all account-creating
  paths.
- The saved-outcome section of `docs/signup-verification.md`.

Left out:

- Any row for a refused signup. A refused signup has no account; its log line
  from tickets 001 and 002 is the record.
- Any row when the mode is off.
- A retention job, an admin query, or an API that reads the table.
- Client changes that send `turnstile_client_status` (tickets 004 to 006).

## Dependencies and decisions

Depends on [002](002-oauth-signup-check.md). Read "What is saved" and "Wire
contract" in the [design](../design.md), decision
[D-007](../decisions.md#d-007--the-outcome-is-saved-with-the-account), and
`services/opensecret/docs/account-deletion.md` for the cascade and index rule
every table that hangs off `users` has to meet.

## Implementation plan

Likely files, in `services/opensecret`:

- `migrations/<timestamp>_signup_checks/up.sql` and `down.sql` (proposed, new)
- `src/models/schema.rs` and a new model file beside the existing ones
- `src/db.rs`
- `src/turnstile.rs`
- `src/web/login_routes.rs`
- `src/web/oauth_routes.rs`
- `docs/signup-verification.md`

1. Add the migration, following the newest migrations for naming and style.
   Columns, as in the design's table:
   - `user_id`: primary key, foreign key to `users(uuid)` with
     `ON DELETE CASCADE`.
   - `created_at`: timestamp with time zone, defaulting to now.
   - `route`, `mode`, `outcome`: short text, not null, each with a `CHECK`
     listing its allowed values.
   - `hostname`, `error_codes`, `client_status`, `client_app`: nullable text.
     `error_codes` holds the filtered codes joined with commas.
   - `apple_real_user_status`: nullable integer.

   The primary key is the leading index the account-deletion invariant asks
   for. `down.sql` drops the table.
2. Add `turnstile_client_status: Option<String>` with `#[serde(default)]` to
   both request types. Normalize it once: a recognized value (`ok`,
   `not_configured`, `native_webview`, `script_error`, `widget_error`,
   `unsupported`, `timeout`) is kept, any other non-empty value becomes
   `other`, and an absent or empty value is null. The value never changes the
   outcome or the response.
3. After the user is created on each path, insert the row when the mode is
   `watch` or `block`:
   - `/register`: route `register_email` or `register_guest`.
   - OAuth callbacks: `oauth_github`, `oauth_google` or `oauth_apple`.
   - Native Apple sign-in: `apple_native`, outcome `exempt`, with
     `apple_real_user_status` when the identity token had one.
   - `client_app` comes from `ClientApp::from_headers` where the handler
     already has the headers.
4. The insert is best effort. If it fails for any reason, including the table
   not existing yet, log an error without the email or token and let the
   signup succeed.
5. Extend `docs/signup-verification.md` with the table, what each column
   means, that the migration is applied before the check is turned on, and
   that rows are deleted with the account.
6. Tests: `#[ignore]` database tests with the verifier pointed at a stub.

## Acceptance criteria

- [ ] The migration applies and reverts cleanly on a disposable database:
      `up.sql` then `down.sql` then `up.sql` succeeds.
- [ ] Both request types deserialize with and without
      `turnstile_client_status`.
- [ ] A unit test shows the normalization: each recognized value is kept,
      `something-else` becomes `other`, and an absent or empty value is null.
- [ ] Database tests show one row with the right `route`, `mode` and `outcome`
      for each of: an email signup, a guest signup, an OAuth signup, and a
      native Apple sign-in (`exempt`, with `apple_real_user_status` when
      given).
- [ ] A database test in `watch` shows rows for `passed` (with the stub's
      hostname saved), `missing`, `failed` (with the error code saved) and
      `unavailable`.
- [ ] A database test shows a sign-in to an existing OAuth account adds no
      row, and a signup refused in `block` leaves no row and no user.
- [ ] A database test shows no row is written when the mode is off.
- [ ] A database test shows the signup still succeeds when the insert fails.
      Dropping the table inside the test is one way to force it.
- [ ] A database test shows deleting the user deletes its row, and the
      existing
      `db_users_cascade_foreign_keys_have_valid_leading_indexes` test passes.
- [ ] No row and no log line contains a token or an email.
- [ ] `git diff --stat origin/master -- '**/pcrDev.json' '**/pcrProd.json'`
      is empty.
- [ ] `just lane os-rust` and `just lane repo` pass.

## Validation plan

Follow `services/opensecret/AGENTS.md` and `$validate-opensecret` for the
shell and the disposable database. Identify the database before any write, and
never run the migration against shared or remote state. Compile tests before
running them.

Inside `nix develop --no-update-lock-file './services/opensecret?submodules=1#ci'`
with `OPENSECRET_DEV_POSTGRES=0 OPENSECRET_DEV_ENV=0 OPENSECRET_DEV_CONTAINERS=0`,
from `services/opensecret`:

```sh
cargo test --locked --all-features --no-run --timings signup_check
cargo test --locked --all-features signup_check
```

From the repository root:

```sh
.agents/skills/validate-opensecret/scripts/disposable_db_tests.sh
just lane os-rust
just lane repo
```

## Results

Not started.
