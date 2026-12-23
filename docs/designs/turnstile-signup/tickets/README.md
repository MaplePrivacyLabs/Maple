# Bot check on account creation: tickets

The ticket plan for the [design](../design.md). Each file's frontmatter is
canonical over this list. Hamster starts every available ticket once the user
approves the plan.

Expected size: about 3000 changed lines for the whole feature, tests included.

1. [001 — `/register` checks a Turnstile token before creating an account](001-register-signup-check.md) — planned.
2. [002 — OAuth callbacks check a Turnstile token before creating an account](002-oauth-signup-check.md) — planned; depends on 001.
3. [003 — Each new account gets a saved outcome, and the check's log line gets the full context](003-saved-signup-checks.md) — planned; depends on 002.
4. [004 — TypeScript SDK sends the Turnstile token and keeps error details](004-sdk-token-and-errors.md) — planned.
5. [005 — Research web signup form runs Turnstile](005-research-signup-widget.md) — planned; depends on 004.
6. [006 — Research web OAuth pages run Turnstile](006-research-oauth-widget.md) — planned; depends on 005.
7. [007 — Log Cloudflare's error codes when siteverify answers 4xx](007-log-error-codes-on-4xx.md) — planned; depends on 001. Added after final review.

001 and 004 start in parallel and touch disjoint trees (`services/opensecret`
and `sdk`). The backend tickets run one after another because they share
`src/turnstile.rs`, `src/main.rs` and the signup routes. The Research tickets
run one after another because they share the loader.

## What every ticket shares

Read the repository guides before starting: the root `AGENTS.md`, and the
guide for the component the ticket touches (`services/opensecret/AGENTS.md`,
`sdk/README.md`, or `apps/maple-research/AGENTS.md`). They win over anything
here that disagrees. If the workspace you start in has its own guide that
assigns ports, services or generated files, use its launcher and lifecycle, as
the root `AGENTS.md` says.

The wire contract in the design is fixed: the field names `turnstile_token`
and `turnstile_client_status`, the client status values, the two error
messages, the two error codes, and the two action names. Tickets on both sides
are built against it, so none changes it.

The feature ships switched off. Nothing in these tickets sets a mode, stores a
real secret key, or adds a site key to a build or a CI script. Tests use stubs
and Cloudflare's published
[test keys](https://developers.cloudflare.com/turnstile/troubleshooting/testing/),
never a real widget's keys:

| Kind | Value | Behavior |
| --- | --- | --- |
| Site key | `1x00000000000000000000AA` | Always passes |
| Site key | `3x00000000000000000000FF` | Forces an interactive challenge |
| Secret key | `1x0000000000000000000000000000000AA` | Always passes |
| Secret key | `2x0000000000000000000000000000000AA` | Always fails |
| Secret key | `3x0000000000000000000000000000000AA` | Answers `timeout-or-duplicate` |

Test site keys work on any hostname, including `localhost`, and produce the
token `XXXX.DUMMY.TOKEN.XXXX`. Test secret keys accept only that token, and a
passing answer always has the hostname `example.com` and no `action`.

No ticket changes `pcrDev.json`, `pcrProd.json`, release statements,
`apps/maple-auth`, `apps/maple-agent`, the Rust SDK, `/login`, or the
password-reset routes.

Who the build holds up against is in "Boundaries and trust" in the design. A
hardening idea aimed at someone that section trusts, or at something it leaves
alone, is a note for the pull request and not a change to make.

## Checks for the whole feature

Once all six tickets have merged, the feature branch should pass:

- `just lane os-rust`
- `just lane sdk-ts`
- `just lane research-web`
- `just lane repo`

One end-to-end run on Linux, against a Local backend and Research web's dev
server, both started the way the workspace's guide or
`docs/development-environments.md` says. Apply the new migration to the
identified Local database first.

1. Backend with `TURNSTILE_MODE=block` and
   `TURNSTILE_SECRET_KEY=1x0000000000000000000000000000000AA`; Research web
   with `VITE_TURNSTILE_SITE_KEY=1x00000000000000000000AA`. Sign up by email
   and as a guest. Both succeed, each new account has a `signup_checks` row
   with `outcome = passed`, and the backend logs a check line for each with
   `outcome=passed`, `hostname=example.com` and `client_status=ok`.
2. Restart the backend with
   `TURNSTILE_SECRET_KEY=2x0000000000000000000000000000000AA`. An email signup
   is refused, the form shows the verification-failed message, and no user row
   is created.
3. Research web with no `VITE_TURNSTILE_SITE_KEY`, backend still in `block`
   with the always-pass secret. A signup is refused as `missing`. Switch the
   backend to `TURNSTILE_MODE=watch`: the signup succeeds, its row has
   `outcome = missing`, and its log line has `outcome=missing` and no
   `client_status`, since a build without a site key sends no extra fields.

This run does not cover a real widget's keys, the `Dev` and `Prod` hostname
lists, or the enclave's outbound path. Those are first exercised when the
check is turned on in `watch`.

## Before the pull request

`docs/designs/turnstile-signup/` is removed in the last commit before the pull
request. The lasting contract is
`services/opensecret/docs/signup-verification.md`.
