# Signup verification

OpenSecret can check a Cloudflare Turnstile token before it creates a new
account on `POST /register` (email and guest signup) and on the web OAuth
callbacks (`/auth/github/callback`, `/auth/google/callback`,
`/auth/apple/callback`). Signing in to an existing account is never checked.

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
- `turnstile_client_status` is the client's own report of how the widget went:
  `ok`, `not_configured`, `native_webview`, `script_error`, `widget_error`,
  `unsupported`, or `timeout`. It is for diagnostics only and never changes
  whether the signup is allowed.

When the check is enforced, a request that would create a new account can be
refused with one of two errors. The machine-readable error code is returned in
the `x-opensecret-error-code` response header:

| HTTP status | `message` | `x-opensecret-error-code` | Client action |
| --- | --- | --- | --- |
| `403` | `Signup verification failed` | `signup_verification_failed` | Run the widget again and retry with a new token. |
| `503` | `Signup verification unavailable` | `signup_verification_unavailable` | Verification is temporarily unavailable; retry later. |

A refused OAuth signup has already spent its provider code, so the client
starts the sign-in again.
