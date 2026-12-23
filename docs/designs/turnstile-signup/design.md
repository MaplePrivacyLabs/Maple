# Bot check on account creation

OpenSecret gets a Cloudflare Turnstile check in front of every route that
creates an account: email and guest signup (`POST /register`) and the GitHub,
Google and Apple sign-in callbacks. The page gets a one-time token from
Cloudflare's widget and sends it with the signup. The backend verifies the
token with Cloudflare before it does any of the expensive work of creating an
account, and saves the result with the new account.

Status: accepted direction, nothing built. This feature covers the backend,
the TypeScript SDK and Research web, and ships switched off. The hosted auth
site and native Research signup follow as separate features; see
[Later work](#later-work).

This directory is removed in the last commit before the pull request. The
lasting contract is `services/opensecret/docs/signup-verification.md`, which
ticket 001 creates.

## The problem

A script can create Maple accounts by calling the API directly, with no
browser involved.

`/register` has two request limits: 20 attempts per 10 minutes per transport
session, and 10 per hour per email address. A script gets around both by
opening a new session and using a new address for each account. The OAuth
callbacks have no request limit at all.

The usual fixes do not fit this backend. It has no trusted client address, so
it cannot limit by IP. Every application request travels inside the encrypted
`/v2/request` carrier, so nothing in front of the backend can tell an account
creation from a chat message.

A check that the client completes and the backend verifies works with both
constraints.

## How Turnstile works

[Turnstile](https://developers.cloudflare.com/turnstile/) is Cloudflare's
replacement for a CAPTCHA. There are three pieces:

- **Site key.** Public, like an ID for the widget. It goes in the web page.
  Cloudflare only lets it run on the hostnames listed for it.
- **Secret key.** Private. Only the backend holds it.
- **Token.** A one-time string the widget hands the page once the browser
  passes. It is good for five minutes and one use.

The page loads Cloudflare's script, which runs checks in the browser and
usually finishes without showing anything. The page sends the token to the
backend, and the backend posts the token and the secret key to Cloudflare's
[siteverify](https://developers.cloudflare.com/turnstile/get-started/server-side-validation/)
endpoint. The answer says whether the token is real, which hostname it was
issued on, and which `action` label the page gave it.

It stops scripts that call the API without a real browser. It does not stop a
person creating accounts by hand, or a bot that pays a solving service for
tokens.

## What using it looks like

**Email or guest signup on Research web.** Someone fills in the signup form
and submits. The page runs the widget, which for nearly everyone finishes on
its own and stays hidden; a visitor Cloudflare is unsure about sees a
checkbox. The page then sends the signup with the token attached.

**OAuth on Research web.** Someone clicks "Continue with Google", approves at
Google, and lands back on `/auth/google/callback`. While the page shows that
it is completing the sign-in, it runs the widget, then sends the callback with
the token attached.

What the backend does with the token:

| Who | Backend behavior |
| --- | --- |
| Existing account signing in through OAuth | Signs in as today. The token is dropped without calling Cloudflare. |
| New account, token passes | Creates the account and saves `passed` with it. |
| New account, token missing or rejected | `watch`: creates the account and saves the outcome. `block`: refuses with `403`. |
| New account, Cloudflare unreachable | `watch`: creates the account and saves the outcome. `block`: refuses with `503`. |

A refused OAuth signup has already spent its one-time provider code, so the
person starts the sign-in again. A refused email or guest signup can be
submitted again from the same form.

An operator turns the check on with two backend settings and a restart:

```text
turnstile_secret_key = <the widget's secret key>
turnstile_mode       = watch | block
```

`watch` records what would have happened and never refuses anyone. It runs
first, so the saved outcomes show how many real people would fail the check
before anyone is refused.

## Boundaries and trust

The check covers creating accounts on `POST /register` and the three OAuth
callbacks. Sign-in to an existing account, password reset, and API-key use are
not checked and do not change.

It is expected to stop a script that creates accounts in bulk by calling
`/register` or an OAuth callback without a real browser.

What is taken as honest:

- **Cloudflare's siteverify answer**, once the backend has also compared the
  answer's `hostname` and `action` with what it expects.
- **The operator.** Whoever can write backend settings can turn the check off.
  That is accepted so the check can be turned off quickly if it starts
  refusing real people. A reviewer should not ask for the mode to be compiled
  into the release or for bad settings to stop the backend.
- **Cloudflare as the host of the widget script.** Research web is already
  served through Cloudflare, so this adds no new party.

What is not trusted: everything in the signup request. The token comes from
the client, and a client can leave it out. A client that never sends a token
is exactly the case `block` refuses. The client's own account of why it has no
token (`turnstile_client_status`) is logged for debugging, not saved, and never
changes the outcome.

What this deliberately leaves alone:

- **A person signing up by hand, and paid token-solving services.** Turnstile
  does not stop them and neither does this.
- **Native Apple sign-in on iOS** (`/auth/apple/native`). It has no browser
  page to run the widget in, and it already requires an Apple-signed identity
  token for one of Maple's bundle IDs. Its outcome is saved as `exempt`.
- **Clients that do not send a token yet.** The backend stays compatible with
  every existing client. Their signups are `missing`: allowed in `watch`,
  refused in `block`. That includes the native Research app's signup form and
  the hosted auth site until their own features ship.
- **Creating an account from a third-party origin.** `/register` accepts
  requests from any origin today. In `block` a page on another site has no
  token and cannot get one, so it cannot create an account. That is intended.
- **A flood of made-up tokens.** Each costs one siteverify call, bounded by a
  concurrency limit that turns the overflow into `503`. Protecting real
  signups from that flood in `block` is outside this feature.

## Current behavior

**`/register`.** `register` in `services/opensecret/src/web/login_routes.rs`
checks the password policy, normalizes the email, looks up the project,
applies the two request limits, and then calls `register_user` in
`src/main.rs`, which hashes the password, generates and wraps the account's
seed, and writes the user. `handle_new_user_registration` then sends the
verification and welcome emails. `RegisterCredentials` ignores unknown fields.
Research's `routes/signup.tsx` is the only caller in the Maple apps, and the
same page runs on the web and inside the native app's webview.

**OAuth.** The three callbacks share `oauth_callback` in
`src/web/oauth_routes.rs`. It consumes the one-time state, exchanges the
provider code, and calls `find_or_create_user_from_oauth`. That function signs
in an existing provider connection, refuses an email that already belongs to
an unlinked account, and otherwise generates a seed and creates the user.
Native Apple sign-in reaches the same function. `OAuthCallbackRequest` ignores
unknown fields.

**Two accounts for one email at the same moment.** Both paths look the email
up and then insert. If two requests for the same new email overlap, the second
insert hits the unique constraint and the caller gets a `500`. The window is
small today. A network call between the lookup and the insert makes it wider.

**Settings and outbound calls.** Hosted settings such as the Kagi API key are
stored as encrypted enclave secrets and read at startup by loaders like
`retrieve_kagi_api_key`, which use the decrypted bytes as they are and do not
trim whitespace. The hosted enclave only reaches hosts pinned in
`entrypoint.sh`, each with a loopback address, a traffic forwarder, and a
matching `vsock-proxy` unit documented in `docs/nitro-deploy.md`.
`challenges.cloudflare.com` is not one of them. Only `Local`, `Dev` and `Prod`
are valid application modes.

**Errors.** The backend names each error in the `x-opensecret-error-code`
response header. The SDK's low-level layer (`unwrapApiResponse` in
`sdk/src/lib/encryptedApi.ts`) attaches the status and headers to the error it
throws. `handleGitHubCallback`, `handleGoogleCallback` and
`handleAppleCallback` in `sdk/src/lib/api.ts` catch that error and rethrow a
plain one, so a page loses both.

**Research web.** GitHub and Google sign-in finish on
`routes/auth.$provider.callback.tsx`, which moves to the app with an in-page
`navigate`. Apple sign-in finishes in the popup flow in
`components/AppleAuthProvider.tsx`, which renders only a button. The app runs
under React `StrictMode`. Research web sets no Content-Security-Policy.

## The approach

### Wire contract

The decrypted bodies of `POST /register` and the three OAuth callbacks accept
two more optional fields:

```json
{ "…": "…", "turnstile_token": "…", "turnstile_client_status": "ok" }
```

- `turnstile_token` is the widget's token.
- `turnstile_client_status` is the page's own account of how the widget went:
  `ok`, `not_configured`, `native_webview`, `script_error`, `widget_error`,
  `unsupported` or `timeout`. The backend logs a recognized value as is and
  any other non-empty value as `other`; it is not saved.

An existing client sends neither field and keeps working.

Two new errors can come back, only in `block` and only from a request that
would have created an account. The error code is the value of the
`x-opensecret-error-code` response header.

| Status | `message` | `x-opensecret-error-code` | Meaning |
| --- | --- | --- | --- |
| `403` | `Signup verification failed` | `signup_verification_failed` | Token missing, malformed, rejected by Cloudflare, or issued for a different page. |
| `503` | `Signup verification unavailable` | `signup_verification_unavailable` | Cloudflare could not be reached, it reported a problem with our request, or too many checks were already running. |

The field names, messages and codes are fixed. The backend and SDK tickets are
built in parallel against them.

### The check

A new backend module turns a token into an outcome. It posts `secret` and
`response` to `https://challenges.cloudflare.com/turnstile/v0/siteverify` and
reads the JSON answer. It sends no `remoteip`, because the backend has no
trusted client address.

| Outcome | When |
| --- | --- |
| `passed` | `success: true`, and the answer's `hostname` and `action` are the expected ones. |
| `failed` | `success: false` with only token reasons: `invalid-input-response`, `missing-input-response` or `timeout-or-duplicate`. Also `success: true` with the wrong `hostname` or `action`, and a token longer than Cloudflare's 2048 character limit, which is not sent at all. |
| `missing` | The request carried no token, or an empty one. Decided without calling Cloudflare. |
| `unavailable` | A transport error, a timeout, a status other than 2xx, a body that is not the expected JSON, no free slot under the concurrency limit, or `success: false` with anything other than the token reasons above: `invalid-input-secret`, `missing-input-secret`, `bad-request`, `internal-error`, an unknown code, an empty list, or a mix of token and other reasons. |
| `exempt` | Native Apple sign-in. Decided without calling Cloudflare. |

What each mode does with an outcome:

| Outcome | `watch` | `block` |
| --- | --- | --- |
| `passed`, `exempt` | Create | Create |
| `failed`, `missing` | Create | `403` |
| `unavailable` | Create | `503` |

**Hostname and action.** The page labels each widget with an `action`:
`register` on the signup form and `oauth_callback` on the OAuth pages. The
backend requires the matching action for the route, and requires `hostname` to
be one of the environment's own:

| Mode | Hostnames | Action |
| --- | --- | --- |
| `Prod` | `app.maple.ai`, `auth.maple.ai`, compiled in | Must match |
| `Dev` | `app-dev.maple.ai`, `auth-dev.maple.ai`, compiled in | Must match |
| `Local` | `TURNSTILE_HOSTNAMES`, a comma-separated list. Unset means `localhost` and `example.com`. | Must match when the answer has one. An answer with no `action` is accepted. |

A widget that allows `maple.ai` issues tokens on every `maple.ai` subdomain,
so the hostname check is what keeps a token from some other page from being
spent on signup. The `Local` rule exists because Cloudflare's published
[test keys](https://developers.cloudflare.com/turnstile/troubleshooting/testing/)
always answer with the hostname `example.com` and no `action`. Without it
nobody could exercise `passed` on a developer machine. The same fact means a
test secret left in `Dev` or `Prod` fails every signup's hostname check
instead of quietly passing everyone.

**The request.** One attempt, with a 5 second connect timeout and a 10 second
total timeout. The client follows no redirects, so a redirect cannot carry the
secret key somewhere else. It ignores proxy settings from the environment,
reads at most 16 KiB of response, and keeps the secret key in memory that is
wiped when dropped and left out of `Debug` output.

**The concurrency limit.** At most 16 siteverify calls run at once. A request
that cannot get a slot within 2 seconds is `unavailable`. `/register` needs no
sign-in, so without this a flood of made-up tokens would pile up calls behind
the parent host's proxy. Sixteen stays under the 32 proxy workers that
`docs/nitro-deploy.md` will ask for.

### Where it runs

- In `register`, after the password and email checks, the project lookup and
  both request limits, and before `register_user`. A refused signup costs no
  password hash, no seed generation, no database write and no email.
- In `find_or_create_user_from_oauth`, in the branch that has just found no
  account for the email, before the seed is generated or anything is written.
  Running it there keeps existing accounts off the Cloudflare path entirely.

Because the check adds up to 10 seconds between the lookup and the insert, a
unique-constraint failure on user creation is mapped to what the earlier
lookup would have returned: the existing "email already exists" error on
`/register`, and the existing-account path on OAuth.

### Settings

The mode comes from two settings read once at startup. `Dev` and `Prod` read
the encrypted enclave secrets `turnstile_secret_key` and `turnstile_mode`.
`Local` reads the environment variables `TURNSTILE_SECRET_KEY` and
`TURNSTILE_MODE`. Both values are trimmed, and the mode is lowercased, before
use.

- No `turnstile_mode`, or `off`: the check does not run and nothing is saved.
  A secret key on its own changes nothing, so it can be stored ahead of time.
- `watch` or `block` without a secret key, or any other mode value: the
  backend starts with the check off and logs an `ERROR`.
- Every startup logs the effective mode on one line.

### What is saved

In `watch` and `block`, each new account gets one row in a new table,
`signup_checks`, holding only the outcome:

| Column | Value |
| --- | --- |
| `user_id` | The new account. Primary key, and a foreign key to `users(uuid)` that deletes the row with the account. |
| `outcome` | One of the five outcomes, limited by a `CHECK`. |

Nothing else about the signup is kept against the account: no route, mode,
hostname, error codes, client status, client app, Apple claim or timestamp, and
no token, email, IP address or user agent. No row is written for a signup
refused in `block`, which has no account, or when the mode is off. The insert
is best effort: if it fails, the signup still succeeds and the failure is
logged. That also covers a backend deployed before its migration has been
applied.

The rest of the context goes in the log instead. Each check logs one line with
stable field names, so an alarm can match on a field such as
`outcome=unavailable`:

| Field | Value |
| --- | --- |
| `route` | `register_email`, `register_guest`, `oauth_github`, `oauth_google`, `oauth_apple` or `apple_native`. |
| `mode` | `watch` or `block`. |
| `outcome` | One of the five outcomes. |
| `hostname` | The hostname Cloudflare reported, when it reported one. |
| `error_codes` | Cloudflare's error codes, when there were any, limited to the documented codes. |
| `client_status` | The request's normalized `turnstile_client_status`, when it sent one. |
| `client_app` | The `x-maple-client-app` header value, when present. Self-reported. |
| `apple_real_user_status` | Apple's `real_user_status` claim, on `apple_native` checks. |

The line is anonymous: it carries no user ID, email, token or secret, so it
cannot be tied back to an account. It is also the only record of a signup
refused in `block`. `unavailable` is logged as a warning.

### Outbound host

The enclave gets one new pinned host: a hosts entry and a traffic forwarder
for `challenges.cloudflare.com` in `entrypoint.sh`, on the next unused
loopback address and vsock port, and the matching parent-host unit in
`docs/nitro-deploy.md` with `--num_workers 32`, `Restart=always`,
`RestartSec=15s` and `StartLimitIntervalSec=0`.

### TypeScript SDK

`signUp`, `signUpGuest`, `handleGitHubCallback`, `handleGoogleCallback` and
`handleAppleCallback` take a trailing optional options object:

```ts
signUp(email, password, inviteCode, name?, { turnstileToken, turnstileClientStatus }?)
handleGoogleCallback(code, state, inviteCode, { turnstileToken, turnstileClientStatus }?)
```

The change is made in both places callers reach them: the request functions in
`sdk/src/lib/api.ts` and the `OpenSecretProvider` wrappers in
`sdk/src/lib/main.tsx`. Each field is sent only when it is a non-empty string,
so a caller that passes nothing sends the same body as today.

The SDK holds no site key and no secret key, does not load the widget, and
does not talk to Cloudflare.

An error from any of the five functions carries the HTTP `status` and the
backend's error `code`, so a page can tell "verification failed" from
"verification unavailable" from an unrelated failure. The package version
moves from `4.4.0` to `4.5.0`.

### The widget loader

A small loader in Research adds
`https://challenges.cloudflare.com/turnstile/v0/api.js?render=explicit` to the
page, renders one widget, and resolves with a token or with a
`turnstile_client_status` saying why there is none. Cloudflare requires that
exact URL, so the script cannot be pinned to a hash or bundled.

- **It always has a visible place to draw.** The widget uses
  `appearance: "interaction-only"`, which stays hidden unless Cloudflare wants
  a click. When it does, the checkbox appears inline on the page.
- **It gives up.** It resolves without a token when the site key is not
  configured, when the page runs inside the native webview (`isTauri()` from
  `src/utils/platform.ts`), when the script fails to load, when the widget
  reports an error or an unsupported browser, and after 15 seconds without a
  token unless the widget is waiting on the visitor. Cloudflare's automatic
  retry and refresh are turned off (`retry: "never"`,
  `refresh-timeout: "manual"`).
- **It survives React's development double-mount.** `StrictMode` mounts,
  unmounts and remounts an effect. The loader must still produce one token and
  the page must still make one request.
- **It cleans up.** It removes its widget when it resolves or the page leaves.

A missing token never stops the request. The backend decides what a missing
token means.

The site key is public and comes from `VITE_TURNSTILE_SITE_KEY` at build time.
Without it Research behaves exactly as it does today: no script, no extra
fields, no change in navigation.

### Research web pages

- **Signup form.** The widget renders with the form in `execution: "execute"`
  mode and runs when the form is submitted, so a token is never older than the
  submit. A token is good for one attempt: after a failed submit the widget is
  reset and runs again on the next one.
- **GitHub and Google callback.** The page copies `code` and `state` out of
  the URL and removes them with `history.replaceState` before it loads
  Cloudflare's script, so the script never sees the provider code. It then
  runs the widget and calls the SDK.
- **Apple.** The widget runs after `AppleID.auth.signIn()` returns, in an
  inline container on the page. Starting it when the popup opens would let the
  15 second limit or the token's 5 minute life run out while the person is
  still in Apple's window, and would put a checkbox behind the popup.
- **After any of them succeeds on a page that loaded Cloudflare's script, the
  page does a full page load into the app** (`window.location.assign`) instead
  of an in-page navigation. Cloudflare's script then does not stay loaded in
  the tab that holds the signed-in, end-to-end encrypted chat. Guest signup
  shows the new account's credentials first and does the full load when the
  person continues.

## Tradeoffs

**Cloudflare's script runs on the page where people type a new password.** The
script cannot be pinned, and it runs in the page, not only in its own frame.
It changes without a Maple release. Research web is already served through
Cloudflare, so no new party is trusted.

**Every OAuth sign-in runs the widget, not only new accounts.** The page
cannot know whether an account exists until the provider has answered, and by
then the one-time code is spent. The alternative was a second round trip with
a pending-signup store in the enclave. The simple shape costs existing users a
short wait. See [D-002](decisions.md#d-002--the-widget-runs-on-every-oauth-sign-in).

**A refused OAuth signup starts over.** The check happens after the provider
code is exchanged, so there is nothing to retry with. This only shows up in
`block`.

**`block` refuses new signups when Cloudflare is unreachable.** Existing
accounts are unaffected because they never call Cloudflare. A check that lets
people through whenever its lookup fails would turn itself off on a
misconfiguration without anyone noticing. See
[D-004](decisions.md#d-004--block-refuses-when-cloudflare-cannot-be-reached).

**A bad setting turns the check off instead of stopping the backend.** The
cost is a quiet failure, covered by the `ERROR` line and the effective-mode
line at startup. See
[D-006](decisions.md#d-006--the-mode-is-an-operator-setting-and-bad-settings-mean-off).

**Only the outcome is kept with the account.** The `signup_checks` row holds
the outcome and nothing else, so little client detail sits against an account,
and the row is deleted with the account, which settles retention. The rest of
the context (route, mode, hostname, error codes, client status, client app)
lives only in anonymous log lines. The cost is that this context cannot be
joined to a specific account: the table says how many accounts passed or
failed, and the logs say why, but not for whom. See
[D-014](decisions.md#d-014--only-the-outcome-is-saved-with-the-account).

## Open questions

None that block a ticket. The `Local` rule for hostname and action and the SDK
options object were accepted with the ticket plan; see
[D-008](decisions.md#d-008--the-backend-checks-the-hostname-and-action-cloudflare-reports).

## Later work

These are not ticketed here.

- **Site keys in CI.** The CI build scripts export a fixed set of `VITE_*`
  values per profile, so each environment's public site key has to be added
  there once the Cloudflare widgets exist. A small follow-up change.
- **Hosted auth site.** It pins a published `@mapleai/sdk`, so it can take
  the new options only after `4.5.0` is published. It gets its own copy of the
  loader on the OAuth callback and Apple pages, and messages that fit the new
  errors.
- **Native Research signup.** Undecided. The option under research keeps
  signup in the app: a small widget page on the auth host, embedded as a frame
  in the app's signup screen, hands the token back to the app. The fallback is
  moving the native app's email and guest signup to the hosted auth site in the
  system browser and handing back to the app, the way its OAuth buttons already
  do. Not ticketed. Until it is decided, native signups are `missing`.
- **Turning it on.** Creating the Cloudflare widgets, applying the migration,
  adding the parent-host proxy unit, storing the settings, and switching from
  `watch` to `block` need accounts and access that the build does not have.
  The parts that belong in this repository go into
  `services/opensecret/docs/signup-verification.md` and
  `docs/nitro-deploy.md`.

## Supporting documents

- [Decision log](decisions.md)
- Cloudflare: [server-side validation](https://developers.cloudflare.com/turnstile/get-started/server-side-validation/),
  [client-side rendering](https://developers.cloudflare.com/turnstile/get-started/client-side-rendering/),
  [test keys](https://developers.cloudflare.com/turnstile/troubleshooting/testing/)
- `services/opensecret/docs/oauth-callbacks.md`,
  `services/opensecret/docs/nitro-deploy.md`,
  `services/opensecret/docs/account-deletion.md`
