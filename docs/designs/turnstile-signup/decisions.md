# Bot check on account creation: decisions

Significant accepted choices for the [design](design.md). Proposals stay in the
design's open questions until accepted.

## D-001 — Account creation only, on `/register` and the OAuth callbacks

Accepted: 2026-12-22

**Choice:** The check covers every route that creates an account: `POST
/register` for email and guest signup, and the three OAuth callbacks. Sign-in
to an existing account and password reset are left alone.

**Why:** `/register` needs no browser and no third party, so it is the easiest
route for a script. The OAuth callbacks create accounts too. Sign-in happens
in places with no browser page, such as a native password form, so a check
there would need exemptions that a script could claim too. An earlier pick
(2026-12-15) built OAuth first and left `/register` for a second phase; this
replaces it.

**Tradeoff:** Nothing here slows password guessing against `/login`.

## D-002 — The widget runs on every OAuth sign-in

Accepted: 2026-12-15

**Choice:** The page that finishes an OAuth sign-in always gets a token and
sends it with the callback. The backend looks at the token only when it is
about to create an account.

**Why:** The backend cannot tell a new account from an existing one until the
provider has answered, and by then the one-time code is spent. Running the
widget up front is the smallest build that works. The alternative, a second
round trip that challenges only new accounts, needs a pending-signup store in
the enclave, a new endpoint, and a larger SDK change.

**Tradeoff:** Existing users load Cloudflare's script and wait a moment on each
OAuth sign-in. A new account refused in `block` has to start the sign-in over.

## D-003 — Three modes, watch before block

Accepted: 2026-12-15

**Choice:** The check has three positions: `off`, `watch`, and `block`. `watch`
records the outcome for each new account and never refuses anyone. `watch`
runs before `block`, and the backend stays compatible with clients that send
no token.

**Why:** Maple's users lean toward privacy browsers, VPNs, and Tor, which are
the visitors Turnstile is most likely to challenge or fail. Watching first
shows how many real signups would be refused, from numbers instead of from
complaints. It also gives the clients that do not send a token yet time to
catch up.

**Tradeoff:** A little more code, and a second rollout step per environment.

## D-004 — Block refuses when Cloudflare cannot be reached

Accepted: 2026-12-15

**Choice:** In `block`, a new account is refused with `503` when the backend
cannot get an answer from Cloudflare. The siteverify call is made once and is
not retried.

**Why:** A check that lets people through whenever its lookup fails turns
itself off on a misconfiguration without anyone noticing. Sign-in to existing
accounts never calls Cloudflare, so an outage only stops new signups.

**Tradeoff:** A Cloudflare or proxy outage stops new signups in `block`. A
transient failure is not smoothed over by a retry.

## D-005 — Native Apple sign-in on iOS stays exempt

Accepted: 2026-12-15

**Choice:** `/auth/apple/native` creates accounts without a Turnstile check.
Its outcome is saved as `exempt`, with Apple's `real_user_status` claim.

**Why:** There is no browser page to run the widget in. The route already
requires an Apple-signed identity token for one of Maple's bundle IDs, which
is a much higher bar for a script than the web routes.

**Tradeoff:** One account-creating route has no bot check of ours.

## D-006 — The mode is an operator setting, and bad settings mean off

Accepted: 2026-12-22

**Choice:** The mode is read at startup from a backend setting, not compiled
into the release. An unrecognized mode, or `watch`/`block` without a secret
key, starts the backend with the check off and logs an `ERROR`. Setting values
are trimmed before use, and every startup logs the effective mode.

**Why:** Turning the check off in a hurry should not need a measured release.
A typo or a stray newline in a setting should not take an origin down on
restart. The first half was accepted on 2026-12-15 with bad settings failing
startup; the fallback replaces that.

**Tradeoff:** A bad setting quietly disables the check. The startup lines are
how an operator notices.

## D-007 — The outcome is saved with the account

Accepted: 2026-12-22

Superseded by: [D-014](#d-014--only-the-outcome-is-saved-with-the-account)

**Choice:** In `watch` and `block`, each new account gets a row in
`signup_checks` with the route, mode, outcome, Cloudflare's hostname and error
codes, the client's self-reported status and app, and Apple's
`real_user_status` where there is one. The insert is best effort. Each check
also logs one line with no personal data.

**Why:** A stored outcome can be joined against what the account did later,
which is how bots, real people, older clients and frontend bugs get told apart
before switching to `block`. An earlier pick (2026-12-15) kept log lines only;
this replaces it.

**Tradeoff:** A migration and a new table. Refused signups create no account,
so they are still log lines only.

## D-008 — The backend checks the hostname and action Cloudflare reports

Accepted: 2026-12-22

**Choice:** `passed` requires `success: true`, a `hostname` on the
environment's own list, and the `action` for the route (`register` or
`oauth_callback`). The `Dev` and `Prod` lists are compiled in. `Local` reads
its list from `TURNSTILE_HOSTNAMES`, defaulting to `localhost` and
`example.com`, and accepts an answer that has no `action`.

**Why:** A widget that allows a domain issues tokens on all of its
subdomains, so without this a token from any other page on the domain could be
spent on signup. It also catches a Cloudflare test secret left in a real
environment, because test secrets answer with `example.com`. The `Local`
exception exists because Cloudflare's test keys always answer with
`example.com` and no `action`; without it a passing result could not be
exercised on a developer machine.

**Tradeoff:** A new hostname that serves signup needs a backend release before
its tokens pass. `Local` is weaker than the hosted modes by design.

## D-009 — A hardened siteverify client with a concurrency limit

Accepted: 2026-12-22

**Choice:** The siteverify client follows no redirects, ignores proxy
settings, caps the response at 16 KiB, wipes the secret key on drop, and runs
at most 16 calls at once. A request that waits more than 2 seconds for a slot
is `unavailable`. Anything Cloudflare says that is not clearly about the token
is `unavailable`, not `failed`.

**Why:** `/register` needs no sign-in, so anyone can make the backend call
Cloudflare. The limit keeps a flood of made-up tokens from piling up calls
behind the parent host's proxy. Mapping unclear answers to `unavailable` keeps
our own faults from being reported to people as a failed verification.

**Tradeoff:** In `block`, a flood can crowd real signups out with `503`. That
is still cheaper than today, where each such request gets a password hash, a
seed, and a database row.

## D-010 — Account creation from third-party origins is not supported

Accepted: 2026-12-22

**Choice:** In `block`, a page on another site cannot create a Maple account
through `/register`. Nothing is built to keep that path working.

**Why:** The site key only runs on Maple's hostnames, so a third-party page
cannot get a token. Maple does not want accounts created from other origins.

**Tradeoff:** Anyone who was doing it stops being able to. `watch` shows them
as `missing` rows first.

## D-011 — Built without a live-trial gate

Accepted: 2026-12-22

**Choice:** All tickets are planned up front and none waits on a live trial.
Tests use stubs and Cloudflare's published test keys, which exercise the real
siteverify endpoint and the real widget script.

**Why:** The feature ships switched off, and its first real run is `watch`,
which refuses nobody. What workers cannot reach, a real widget's keys and the
hosted enclave's outbound path, is first exercised there.

**Tradeoff:** A surprise in the enclave's outbound path or in a real widget
shows up after the build, during rollout, instead of after the first ticket.

## D-012 — Site keys reach CI in a follow-up change

Accepted: 2026-12-22

**Choice:** This feature reads `VITE_TURNSTILE_SITE_KEY` when it is set and
does nothing without it. Adding each environment's public site key to the CI
build scripts is a separate small change once the Cloudflare widgets exist.

**Why:** The widgets do not exist yet, and waiting for them would hold up the
build.

**Tradeoff:** A released Research web build has no widget until that change
lands.

## D-013 — The SDK moves to 4.5.0 with the change

Accepted: 2026-12-22

**Choice:** `sdk/package.json` moves from `4.4.0` to `4.5.0` in the same pull
request as the SDK change.

**Why:** Maple's apps are the only consumers, and the hosted auth site can pin
the new version as soon as it is published.

**Tradeoff:** None beyond the usual: `4.5.0` also carries whatever else has
landed in `sdk/` since `4.4.0` was published.

## D-014 — Only the outcome is saved with the account

Accepted: 2026-12-23

Supersedes: [D-007](#d-007--the-outcome-is-saved-with-the-account)

**Choice:** In `watch` and `block`, each new account gets a `signup_checks` row
with two columns: `user_id` and `outcome`. The route, mode, Cloudflare's
hostname and error codes, the client's self-reported status and app, and
Apple's `real_user_status` go in the per-check log line instead. That line has
stable field names and carries no user ID, email or token. The insert stays
best effort, and `turnstile_client_status` is still accepted and normalized on
the wire; it is logged, not stored.

**Why:** Less client and device detail is held against user accounts.
Retention is settled too, because the row lives and dies with the account.

**Tradeoff:** The log context cannot be joined to a specific account. The table
gives outcome counts per account; the reasons behind them are only in
anonymous logs.
