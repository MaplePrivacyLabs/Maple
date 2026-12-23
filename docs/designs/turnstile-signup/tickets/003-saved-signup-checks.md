---
id: "003"
status: planned
depends_on:
  - "002"
blockers: []
os: any
workload: heavy
---

# 003 — Each new account gets a saved outcome, and the check's log line gets the full context

## Outcome

In `watch` and `block`, every account created through `/register`, an OAuth
callback, or native Apple sign-in gets one `signup_checks` row holding only its
outcome. The per-check log line carries the rest of the context the design
lists, with stable field names and nothing that identifies the account. An
operator can count outcomes per account from the table and read the reasons
from the logs.

## Scope

Included:

- A reversible Diesel migration for a two-column `signup_checks` table, with
  the schema and model code.
- The optional `turnstile_client_status` field on `RegisterCredentials` and
  `OAuthCallbackRequest`, normalized once.
- A best-effort insert after the account is created, on all account-creating
  paths.
- Completing the per-check log line from tickets 001 and 002 with `hostname`,
  `client_status` and `client_app`, alongside the fields it already has.
- The saved-outcome and log-line sections of `docs/signup-verification.md`.

Left out:

- Any column other than `user_id` and `outcome`. In particular no
  `created_at`, `route`, `mode`, `hostname`, `error_codes`, `client_status`,
  `client_app` or `apple_real_user_status` column.
- Any row for a refused signup. A refused signup has no account; its log line
  is the record.
- Any row when the mode is off.
- A retention job, an admin query, or an API that reads the table.
- Handling for any Cloudflare rate-limit marker the siteverify documentation
  does not list.
- Client changes that send `turnstile_client_status` (tickets 004 to 006).

## Dependencies and decisions

Depends on [002](002-oauth-signup-check.md). Read "What is saved" and "Wire
contract" in the [design](../design.md), decision
[D-014](../decisions.md#d-014--only-the-outcome-is-saved-with-the-account)
(which supersedes D-007), and `services/opensecret/docs/account-deletion.md`
for the cascade and index rule every table that hangs off `users` has to meet.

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
   Two columns:
   - `user_id`: primary key, foreign key to `users(uuid)` with
     `ON DELETE CASCADE`.
   - `outcome`: short text, not null, with a `CHECK` allowing `passed`,
     `failed`, `missing`, `unavailable` and `exempt`.

   The primary key is the leading index the account-deletion invariant asks
   for. `down.sql` drops the table.
2. Add `turnstile_client_status: Option<String>` with `#[serde(default)]` to
   both request types. Normalize it once: a recognized value (`ok`,
   `not_configured`, `native_webview`, `script_error`, `widget_error`,
   `unsupported`, `timeout`) is kept, any other non-empty value becomes
   `other`, and an absent or empty value is none. The value never changes the
   outcome or the response.
3. Complete the per-check log line (`log_check` and the exempt path in
   `src/turnstile.rs`) so every check emits exactly one line with these fields
   and these names: `route`, `mode`, `outcome`, `hostname`, `error_codes`,
   `client_status`, `client_app`, and `apple_real_user_status` on
   `apple_native` checks. `client_app` comes from `ClientApp::from_headers`
   where the handler already has the headers. The line carries no user ID,
   email, token or secret. Keep `unavailable` at `WARN`.
4. After the user is created on each path, insert the row with its outcome
   when the mode is `watch` or `block`: email and guest `/register`, the three
   OAuth callbacks, and native Apple sign-in (`exempt`).
5. The insert is best effort. If it fails for any reason, including the table
   not existing yet, log an error without the email, token or user ID and let
   the signup succeed.
6. Extend `docs/signup-verification.md`: the two-column table, that it holds
   only the outcome, that the migration is applied before the check is turned
   on, and that rows are deleted with the account; and the log line's fields,
   their names, and that it carries nothing that identifies the account.
7. Tests: `#[ignore]` database tests with the verifier pointed at a stub, and
   unit tests for the normalization and the log line.

## Acceptance criteria

- [ ] The migration applies and reverts cleanly on a disposable database:
      `up.sql` then `down.sql` then `up.sql` succeeds. The table has exactly
      the columns `user_id` and `outcome`.
- [ ] Inserting an `outcome` outside the five allowed values is rejected by
      the `CHECK`.
- [ ] Both request types deserialize with and without
      `turnstile_client_status`.
- [ ] A unit test shows the normalization: each recognized value is kept,
      `something-else` becomes `other`, and an absent or empty value is none.
- [ ] Database tests show one row with the right `outcome` for each of: an
      email signup, a guest signup, an OAuth signup, and a native Apple
      sign-in (`exempt`).
- [ ] A database test in `watch` shows rows for `passed`, `missing`, `failed`
      and `unavailable`.
- [ ] A database test shows a sign-in to an existing OAuth account adds no
      row, and a signup refused in `block` leaves no row and no user.
- [ ] A database test shows no row is written when the mode is off.
- [ ] A database test shows the signup still succeeds when the insert fails.
      Dropping the table inside the test is one way to force it.
- [ ] A database test shows deleting the user deletes its row, and the
      existing
      `db_users_cascade_foreign_keys_have_valid_leading_indexes` test passes.
- [ ] A test shows a check emits one log line with `route`, `mode`,
      `outcome`, `hostname`, `error_codes`, `client_status` and `client_app`
      under those names, and `apple_real_user_status` on an `apple_native`
      check; for example a `watch` `passed` check carries the stub's hostname
      and `client_status=ok`, and a `failed` check carries its error code.
- [ ] A test shows the log line, and the insert-failure error line, contain no
      user ID, email or token.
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
cargo test --locked --all-features turnstile
```

From the repository root:

```sh
.agents/skills/validate-opensecret/scripts/disposable_db_tests.sh
just lane os-rust
just lane repo
```

## Results

Not started.
