# Signup verification

OpenSecret can verify a Cloudflare Turnstile token before creating an account
on `POST /register` (email and guest signup) and on the web OAuth callbacks
(`/auth/github/callback`, `/auth/google/callback`, `/auth/apple/callback`).
Sign-in to an existing account, password reset, and API-key use are not
checked. Native Apple sign-in (`/auth/apple/native`) is exempt.

## Wire contract

The decrypted JSON body of `POST /register` and the OAuth callback routes
accepts two optional fields:

```json
{
  "turnstile_token": "<one-time widget token>",
  "turnstile_client_status": "ok"
}
```

- `turnstile_token` is the one-time token produced by the Cloudflare Turnstile
  widget. Existing clients omit it and remain wire-compatible.
- `turnstile_client_status` is the client's self-reported widget status for
  diagnostics (`ok`, `not_configured`, `native_webview`, `script_error`,
  `widget_error`, `unsupported`, or `timeout`; any other non-empty value is
  normalized to `other`, and an absent or empty value is omitted). It is logged
  only, never saved with the account, and never changes the verification
  outcome.

Two errors can be returned in `block` mode when a request would create a new
account. The machine-readable error code is returned in the
`x-opensecret-error-code` response header:

| HTTP status | `message` | `x-opensecret-error-code` | Meaning |
| --- | --- | --- | --- |
| `403` | `Signup verification failed` | `signup_verification_failed` | Token missing, malformed, oversized, rejected by Cloudflare, or issued for another hostname or action. |
| `503` | `Signup verification unavailable` | `signup_verification_unavailable` | Cloudflare could not be reached, returned a server/configuration error or unexpected payload, or the concurrency limit timed out. |

## Modes and settings

Settings are read once at startup:

- In `Dev` and `Prod`, OpenSecret reads encrypted rows `turnstile_secret_key`
  and `turnstile_mode` from `enclave_secrets`.
- In `Local`, OpenSecret reads `TURNSTILE_SECRET_KEY` and `TURNSTILE_MODE`
  from the environment, plus optional `TURNSTILE_HOSTNAMES`.

Values are trimmed before use, and the mode is matched case-insensitively:

- Unset, blank, or `off`: verification is disabled. Storing
  `turnstile_secret_key` alone has no effect until `turnstile_mode` is set.
- `watch`: runs verification, logs the check, saves the outcome with the new
  account, and always allows account creation.
- `block`: runs verification and refuses account creation unless the outcome
  is `passed` or `exempt`.
- Unrecognized mode, `watch`/`block` with a missing or blank secret key, or a
  setting read failure: logs one `ERROR` naming the setting at fault (never
  its value) and starts with verification `off`. Startup never fails because
  of these settings.

Every startup logs the effective mode on one `INFO` line
(`Turnstile signup verification mode resolved` with `mode=off|watch|block`).

## Verification check and outcomes

When enabled, the backend sends one `POST` request to
`https://challenges.cloudflare.com/turnstile/v0/siteverify` with `secret` and
`response` (no `remoteip`, no retries, no redirects, no ambient proxy, 5 s
connect timeout, 10 s total timeout, 16 KiB response body cap). At most 16
`siteverify` calls run concurrently; a request that cannot acquire a permit
within 2 seconds resolves as `unavailable` without making a request.

| Outcome | Condition |
| --- | --- |
| `passed` | `success: true` with an allowed `hostname` and the expected `action`. |
| `failed` | `success: false` with only token error codes (`invalid-input-response`, `missing-input-response`, `timeout-or-duplicate`); or `success: true` with a disallowed `hostname` or unexpected `action`; or a token longer than 2048 characters (not sent to Cloudflare). |
| `missing` | No token or an empty token (not sent to Cloudflare). |
| `unavailable` | Transport error, timeout, non-2xx HTTP status, non-JSON or oversized (>16 KiB) body, concurrency permit timeout, or `success: false` with any non-token code (`invalid-input-secret`, `missing-input-secret`, `bad-request`, `internal-error`), an unknown code, an empty code list, or a mix of token and other codes. |
| `exempt` | Native Apple sign-in (not sent to Cloudflare). |

A 4xx siteverify answer is still `unavailable`, but its body's `error-codes`
(filtered to the documented set, read within the 16 KiB cap) reach the check
log line's `error_codes` field, so an operator with the wrong secret key sees
`invalid-input-secret` instead of a line that looks like a Cloudflare outage.
A 4xx body that cannot be read or parsed logs no codes, and other non-2xx
statuses are never read.

Mode handling:

| Outcome | `watch` | `block` |
| --- | --- | --- |
| `passed`, `exempt` | Create account | Create account |
| `failed`, `missing` | Create account | `403` (`signup_verification_failed`) |
| `unavailable` | Create account | `503` (`signup_verification_unavailable`) |

### Hostname and action rules

The client labels each widget with an `action`: `register` on the signup form
and `oauth_callback` on OAuth callback pages.

| Environment | Allowed `hostname` values | `action` requirement |
| --- | --- | --- |
| `Prod` | `app.maple.ai`, `auth.maple.ai` (compiled in) | Must equal the route's expected action |
| `Dev` | `app-dev.maple.ai`, `auth-dev.maple.ai` (compiled in) | Must equal the route's expected action |
| `Local` | `TURNSTILE_HOSTNAMES` (comma-separated, trimmed, lowercased); defaults to `localhost` and `example.com` | Must match when present; an omitted or empty `action` is accepted so Cloudflare's test keys pass |

### Where the check runs

- `POST /register`: after the password, email, project and request-limit
  checks and before the password is hashed or anything is written. Expected
  action: `register`.
- OAuth callbacks: after the provider code is exchanged and the provider
  identity is looked up, and only when no account exists for it yet: no
  connection for the provider subject, and no account with the provider's
  verified email. Expected action: `oauth_callback`. A subject that is already
  connected signs in, and an email that belongs to an unlinked account gets
  the existing `UserExistsNotLinked` error; neither calls Cloudflare, and a
  token sent with them is ignored. A refused OAuth signup has already spent
  its provider code, so the client starts the sign-in again.
- Native Apple sign-in (`/auth/apple/native`) runs no check. It has no browser
  page to run the widget in and already requires an Apple-signed identity
  token for one of the project's bundle IDs. In `watch` and `block` a new
  account there is logged as `exempt`, with Apple's `real_user_status` claim
  when the identity token carries one.

Nothing holds the email between the check and the insert (`/register` checks
before it looks up the email; the OAuth callbacks check after their lookup),
so two signups for the same new email can overlap. When the insert hits the unique
email constraint, `/register` returns the existing `Email already registered`
error and the OAuth callbacks rerun the lookup once and answer with what it
finds: a sign-in when the provider subject is now connected,
`UserExistsNotLinked` otherwise.

### Saved outcome

In `watch` and `block`, each newly created account gets one row in
`signup_checks`:

| Column | Type / constraint | Value |
| --- | --- | --- |
| `user_id` | `UUID PRIMARY KEY REFERENCES users(uuid) ON DELETE CASCADE` | The new account. Deleted automatically when the account is deleted. |
| `outcome` | `TEXT NOT NULL CHECK (outcome IN ('passed', 'failed', 'missing', 'unavailable', 'exempt'))` | The verification outcome for the signup. |

Only the outcome is saved against the account: no route, mode, hostname, error
codes, client status, client app, Apple claim, timestamp, token, or email is
stored in the table. No row is written when the mode is `off`, for a sign-in
to an existing account, or for a signup refused in `block` (which creates no
account).

Apply the `signup_checks` Diesel migration before turning verification on so
outcomes are saved from the first check. The insert is best effort: if it
fails for any reason (including a missing table before the migration is
applied), OpenSecret logs an `ERROR` without the user ID, email, or token and
lets the signup succeed.

### Check log line

Each check in `watch` or `block` emits one structured log line
(`Turnstile signup verification check completed`) with stable field names:

- `route`: `register_email`, `register_guest`, `oauth_github`, `oauth_google`,
  `oauth_apple`, or `apple_native`
- `mode`: `watch` or `block`
- `outcome`: `passed`, `failed`, `missing`, `unavailable`, or `exempt`
- `hostname`: Cloudflare's reported hostname when present; omitted otherwise
- `error_codes`: comma-separated Cloudflare error codes filtered to the
  documented set (`missing-input-secret`, `invalid-input-secret`,
  `missing-input-response`, `invalid-input-response`, `bad-request`,
  `timeout-or-duplicate`, `internal-error`); empty when there were none
- `client_status`: normalized `turnstile_client_status` value when the request
  carried a non-empty value; omitted otherwise
- `client_app`: canonical `x-maple-client-app` header value (`chat`, `proxy`,
  or `work`) when present; omitted otherwise (self-reported)
- `apple_real_user_status`: Apple's `real_user_status` claim on `apple_native`
  lines when the identity token carried it; omitted on the other routes or
  when absent

`unavailable` is logged at `WARN`; other outcomes are logged at `INFO`. The
line carries nothing that identifies the account: tokens, emails, secrets, and
user IDs are never logged.

## Turning verification on

1. Apply the `signup_checks` Diesel migration (`diesel migration run`) to the
   target database before enabling verification.
2. Create one Turnstile widget per environment in Cloudflare, configured with
   that environment's hostnames (`app-dev.maple.ai` and `auth-dev.maple.ai`
   for `Dev`; `app.maple.ai` and `auth.maple.ai` for `Prod`).
3. Add `challenges.cloudflare.com:443` to `/etc/nitro_enclaves/vsock-proxy.yaml`
   and start `vsock-turnstile-proxy.service` on the parent host as documented
   in [Nitro deployment](nitro-deploy.md#vsock-cloudflare-turnstile-proxy).
4. Encrypt and store `turnstile_secret_key` and `turnstile_mode` (starting
   with `watch`) in `enclave_secrets`, as described in
   [Nitro deployment](nitro-deploy.md#turnstile-signup-verification-optional).
5. Restart the enclave and confirm the startup log line reports the expected
   effective mode (`mode=watch`) with no `ERROR` line for `turnstile_mode` or
   `turnstile_secret_key`.
6. Review outcomes in `watch` mode before updating `turnstile_mode` to `block`
   and restarting.

## Known gaps

- Research web strips the provider `code` and `state` from the callback URL
  before Cloudflare's script loads, but the browser's navigation-timing entry
  still holds the original URL. A script on the page can read it. Cloudflare's
  script is trusted on these pages, so this is accepted rather than defended.
- Research web does a full page load after a successful signup, so
  Cloudflare's script does not stay in the signed-in tab. Other ways out of
  the signup and callback pages (the in-page "Log in" link, "Try Again" on the
  callback error view, the native handoff confirmation) navigate in place, and
  the script stays loaded. Whether those paths also need a full load is open.
- If another script already put a tag for Cloudflare's Turnstile script on the
  page and that tag failed to load, the Research loader waits for it and the
  signup never gets a token. This fails closed (`missing` in `block`).
- Not yet exercised against real widget keys: the `Dev` and `Prod` hostname
  lists, the enclave's outbound path through the parent-host proxy, and
  whether Cloudflare ever answers a bad token with a non-2xx status (which
  would make it `unavailable` and a `503` in `block` instead of a `403`).

## Later work

- Each environment's public site key has to be added to the CI build scripts'
  `VITE_*` values once the Cloudflare widgets exist.
- The hosted auth site pins a published `@mapleai/sdk`, so it can send tokens
  only after SDK `4.5.0` is published. It needs its own loader on its OAuth
  callback and Apple pages.
- Native Research signup is undecided. Until it is, native email and guest
  signups are `missing`, so `block` refuses them.
