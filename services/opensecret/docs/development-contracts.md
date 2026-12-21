# OpenSecret implementation contracts

Read the relevant section for API, provider, persistence, or security work.
Source paths are relative to `services/opensecret/`. Follow the
[component guide](../AGENTS.md) and the matching root skill for commands.

## Ownership

- `src/main.rs`: configuration, shared state, middleware, and router assembly.
- `src/web/`: HTTP boundaries, authentication context, encryption middleware,
  errors, streaming, route orchestration, and Responses/conversation behavior.
- `src/models/`, `src/db.rs`, `migrations/`, and `src/models/schema.rs`:
  persistence and schema evolution.
- `src/encrypt.rs`, `src/seed_wrapping.rs`, `src/jwt.rs`, attestation/session
  code, and `src/security_invariants.rs`: cryptographic and identity boundaries.
- `src/model_config.rs`: public model catalog and capabilities.
- `src/provider_routing.rs`: provider selection and upstream model mapping.
- `src/proxy_config.rs` and `src/provider_client.rs`: provider endpoints,
  credentials, transport, attestation, streaming, and safe retry decisions.
- `src/kagi.rs` and `src/web/web_routes.rs`: Kagi web adapter and
  provider-neutral public web routes.

Keep server-controlled authentication, authorization, encryption, persistence,
provider credentials and routing, entitlement decisions, and usage accounting
in OpenSecret. Keep presentation, device integration, and local interaction in
clients such as Maple. Published OpenSecret SDKs own attestation and encrypted
transport; protected routes are not ordinary plaintext `fetch`, `curl`, or
`reqwest` APIs.

## Durable API and security rules

- Derive route authentication and middleware order from current router
  assembly. An encryption session establishes a protected transport, not user
  identity or authorization. Bodyless protected routes still require a live
  session.
- OpenAI-shaped routes describe decrypted payloads inside the OpenSecret
  protocol. Exercise protected routes through a pinned OpenSecret SDK or Maple.
- JWT and API-key contexts are different. Do not give an API-key path access to
  user-private storage without an explicit key-ownership and authorization
  design.
- Email-backed accounts must complete the email challenge before creating an
  API key or using inference and provider-backed web routes. Check the
  current verification row on each request so an existing JWT or API key cannot
  bypass the gate. Guest accounts have no email challenge and retain their
  separate plan and quota controls. A missing row denies access; a database
  lookup failure must not grant access.
- Validate all client-controlled input before writes or provider side effects.
  Preserve method, status, content type, error shape, streaming order,
  cancellation, usage, encryption, and one terminal condition when changing a
  public contract.
- Return stable, sanitized errors. Do not expose provider bodies, credentials,
  decrypted content, SQL details, or cryptographic internals.
- Treat released SDKs and Maple as protocol consumers. Review both old-client /
  new-server and new-client / old-server behavior when they can update
  independently; gate or stage incompatible changes.

### Durable sessions and managed-host isolation

- User sessions (`category = "user"`) and managed work host grants
  (`category = "managed_work_host"`) are persisted as AEAD-sealed rows in
  `auth_sessions` bound to `(session_id, user_id, project_id, deployment, category)`.
  Authorization checks the authenticated ciphertext rather than mutable SQL
  index columns, which prevents cross-row swapping, tampering, or field forgery.
  **Known storage-integrity limit:** someone with PostgreSQL write access can
  still replay a prior pre-revocation ciphertext for the same `session_id` row
  to un-revoke a session; enclave-side monotonic freshness is tracked as a
  follow-up.
- Durable user refresh tokens enforce RFC 9700 reuse detection with a bounded
  60-second idempotent grace window (`previous_refresh_jti` /
  `previous_refresh_grace_until`) so concurrent multi-tab refreshes converge
  onto the rotated `active_refresh_jti`, while any post-grace or older replay
  revokes the session (`refresh_reuse_detected`).
- Managed-host access tokens use distinct audiences, never carry or construct
  `AuthContext`, and are admitted only on explicitly wired host-safe routes
  (`validate_user_or_managed_host_jwt` and the explicit 6-path allowlist in
  `src/web/openai_auth.rs`, which fails closed on any unknown path). Managed
  host grants intentionally outlive the user session that approved them (up to
  the 30d inactivity / 90d absolute cap) until explicitly revoked or expired so
  cloud sandboxes keep running autonomously when the approving app logs out.
- Managed-host PoP requests, handoff grants, tokens, and session records carry
  an explicit `proof_algorithm` (default `"ed25519"`). The `host_public_key`
  column `CHECK` permits `64..=8192` bytes, while PostgreSQL B-tree index
  entries cap around ~2,704 bytes on 8 KB pages — sufficient for Ed25519;
  introducing larger PQ/hybrid public keys later will require switching the two
  `host_public_key` indexes (`auth_sessions_user_host_key` and
  `auth_sessions_host_key_global`) to a fixed-width digest/hash expression.
- Password changes and seed-preserving password resets mark active sessions
  revoked with `RevocationReason::PasswordChanged` (preserving 90-day audit
  history), clear only managed-host relay leases/admissions, and advance
  `users.legacy_tokens_revoked_before` so pre-rollout stateless tokens fail
  closed; destructive password resets wipe `auth_sessions`, `user_api_keys`, and
  all `remote_enrollment_records` in the same transaction.
- `POST /v1/sessions/revoke-others` and legacy stateless `POST /logout` also
  advance `users.legacy_tokens_revoked_before`. `ALLOW_LEGACY_STATELESS_USER_TOKENS`
  controls whether pre-rollout stateless tokens without `sid` are accepted at all
  (default `true`; unrecognized values log a warning and default to `true`
  rather than failing startup; planned to flip to `false` 30–35 days after the
  last pre-M1 enclave stops serving production, once all pre-rollout 30-day
  refresh tokens have naturally expired). Hosted/durable DB auth lookups return
  `503 ServiceUnavailable` on database lookup failure so clients retain saved
  credentials rather than treating a transient outage as logout.

### Request limits

`src/web/rate_limit.rs` holds every request limit. Limits run on the inner
application routes, after the transport has authenticated and decrypted the
logical request: the edge sees only the encrypted Transport V2 carrier and the
backend has no trusted client address, so this is the first point where the
route and the account are known. A rejection is an ordinary application
response. Transport V2 keeps its status, headers and body inside the
authenticated encrypted response.

Each limit is one `Limiter` field of `RateLimits` with a policy written in Rust:
admissions per rolling window, an optional fixed cooldown, and a key capacity.
The key is the account a request acts on:

- An authenticated route charges the verified caller. Mount the `enforce_user`
  route layer inside authentication and transport/body decoding, so a request
  counts only once it is well formed and attributed, and before the handler can
  persist anything or contact a provider.
- An unauthenticated route has no caller identity. Its handler either resolves
  the target account and charges it with `Limiter::check`, or reserves an
  evicting pre-lookup bucket (`TransportSession` or `(project, normalized
  email)` / `(project, guest id)`) with `Limiter::reserve` so missing,
  OAuth-only, and password accounts stay indistinguishable when throttled.
  Decide per route whether a refusal is a 429 or the route's ordinary answer; a
  route that hides whether an account exists must stay indistinguishable when
  throttled.

Non-evicting security budgets (password reset, step-up verification, and
account-deletion confirmation) key only on identities the server resolved: an
account row, or a value matched to one with `Key::scoped`. Pre-lookup unauth
limiters (`register_session`, `register_email`, `login_attempt`) must use
evicting policies (`evict_unblocked_on_full: true`) so random caller-chosen
strings cannot fill the table and lock out newcomers with 503 while actively
blocked targets stay protected. Where a caller can spend a target's allowance,
say what that costs the target.

A generic rejection is logical HTTP 429 with the flat body
`{"status":429,"message":"Too many requests. Try again later."}`, integer
`Retry-After` seconds rounded up, and `x-opensecret-error-code:
rate_limit_exceeded`. It grants no automatic replay and requests neither a new
session nor token refresh. Rejected requests never move a key's deadline.

At most the policy's key capacity is retained, each key with at most its limit
of timestamps. Expired keys are reclaimed via a rate-limited sweep on capacity
pressure. Evicting limiters (inference, catalog, media, web, remote, platform,
signup, login, and operational email/key routes) then evict a sampled
lowest-pressure unblocked bucket—never an actively blocked or at-limit key—so
throwaway-key floods cannot lock out new callers with 503; if every sampled key
is protected, new keys receive 503. Non-evicting security budgets (password
reset, step-up verification, and account-deletion confirmation) never evict
unexpired buckets (even partially spent ones) and fail closed with 503 if full.
Failed-password login and step-up verification reserve slots atomically via
`Limiter::reserve` before hashing and refund them on verified success (or
non-auth infrastructure failure), retaining slots on wrong passwords or
cancelled requests. State is local to the process and resets on restart;
routing across replicas multiplies the allowance. These are best-effort
guardrails, not global quotas.

#### Inference request admission

Authenticated POSTs to `/v1/chat/completions`, `/v1/responses`, `/v1/systemone`,
and `/v1/embeddings` share one account UUID bucket in each backend process.
Both JWT and API-key calls use the verified owner; changing keys, sessions,
models, or endpoints does not give that account a fresh bucket. Requests count
after authentication and transport/body decoding, before handler validation,
provider calls, or Responses persistence. A Responses tool loop counts as one
incoming request; this is not a provider-call, token, or concurrency limit.
Retrieval, cancellation, models, and audio routes do not consume this bucket.

The default is 200 admissions in a rolling 60-second window. The next request
starts a fixed 60-second cooldown; subsequent rejected requests do not extend
it. Rejections carry logical HTTP 429, an OpenAI-shaped `rate_limit_exceeded`
error, and integer `Retry-After` seconds rounded up from the remaining cooldown.
They do not carry the upstream `inference_capacity` or automatic-replay marker.
Clients can inspect the header without a new SDK; this does not promise that
every client automatically waits and retries.

`INFERENCE_RATE_LIMIT_RPM` (1..1000, default 200) and
`INFERENCE_RATE_LIMIT_COOLDOWN_SECONDS` (1..3600, default 60) configure startup.
Invalid values fail startup. At most 10,000 account buckets are retained.

The opt-in SDK test `sdk/src/lib/test/integration/inferenceRateLimit.test.ts`
exercises the default policy through a loopback Local backend. Supply the
ordinary `VITE_TEST_*` Pro fixture inputs plus `VITE_TEST_OTHER_EMAIL` and
`VITE_TEST_OTHER_PASSWORD` for an independent account, then run from `sdk/`:

```sh
RUN_RATE_LIMIT_SMOKE=1 bun test src/lib/test/integration/inferenceRateLimit.test.ts --timeout 120000
```

Use a fresh account window and the default settings. The test deliberately
submits provider-free validation failures across all four endpoints, verifies
the shared JWT/API-key cooldown, independent-account and read access, and waits
for actual cooldown recovery. Keep fixture credentials in private environment
inputs, never in command arguments or logs.

#### Catalog, web and remote access

The authenticated model catalog (`GET /v1/models/catalog`) has its own 60
requests per account per rolling minute. Its existing access policy remains
unchanged. Direct `POST /v1/web/search` and `POST /v1/web/extract` requests
share another 60 per account per rolling minute. Conversation, instruction, and
conversation-project CRUD routes share a 180 per account per rolling minute
`storage_crud` budget, and `/v1/responses/:id*` retrieval/delete/cancel routes
share a 300 per account per rolling minute `responses_read` budget. None of
these buckets consume inference capacity. See [audio limits](transcription.md) and
[remote enrollment and relay admission](remote-enrollment.md) for their
independent budgets and eligibility checks.

#### Password reset

User (`/password-reset/*`) and platform (`/platform/password-reset/*`) accounts
have the same two limits, each with its own state.

Reset requests are limited to 5 per targeted account in a rolling hour. Past
that, the request route returns its ordinary generic answer but creates no
request and sends no email, so a throttled, unknown, OAuth-only and valid
account stay indistinguishable. Because a request lives 24 hours, this also
bounds the reset codes that can be live for one account. Any caller can spend an
account's allowance; the cost to its owner is a delayed reset email, never a
changed credential.

Each reset request allows 5 confirmation attempts for its whole 24-hour life.
The confirm route first matches the submitted secret to a request of that
account. A submission whose secret matches none cannot complete anything and is
refused without being counted. An exhausted budget returns a generic 429 even
with the right code. Only the party that started a request holds its secret,
so nobody else can spend its attempts; the owner of an exhausted request
starts a new one.

User reset proof verification is shared by legacy confirmation and V2 options
and completion. Failed proofs with a matching client secret spend the budget;
valid proofs check availability without spending it. Repeated valid options
checks and a later completion therefore work within the same budget. An
exhausted request returns the same generic 429 on all three paths, even with
the right code. Platform confirmation still counts every admitted attempt,
including a correct one, since successful confirmation consumes its request.

### Responses context scope

Responses compaction must never widen what a model can see. Each request's
active context is the sliding window's own boundary: its newest metadata rows,
model budget, instructions, required current input, and complete tool
relationships. Source outside that boundary stays in canonical storage for
history and retrieval, but it is neither replayed nor summarized. Preserving
database history is not the same requirement as summarizing all of it; recovering
windowed-out history would be a separate feature with its own design and approval.

Compaction summarizes the older part of the active context and keeps a recent
tail verbatim, updating any previous summary in one helper request. Do not fold a
selection through serial batches or fragments: when a selection cannot fit, narrow
it from the old end. A checkpoint records where its gap ends in `active_start`,
because a freed budget must not walk a recomputed window back into archived source.

Helper work is advisory. The windowed prompt fits whenever the required input
does, so a failed, stalled, or rejected helper falls back to it and the Response
still answers. Validation needs a successful main Response and a later reuse or recall: a
completed helper or saved checkpoint alone proves neither. Attribute slow helpers
with `responses.compaction.helper_timing`, not total preparation time.

Paid accounts prepare compaction after durable acceptance and stream its progress.
Free accounts prepare before acceptance, so a conversation over the Free token
limit stays an HTTP 403 `free_tier_token_limit_exceeded`, which shipped clients
turn into the upgrade prompt. A failed Response after acceptance would show only
a generic error.

A model's window is not its only limit. Continuum's proxy refuses content past
4,000,000 bytes before forwarding anything, as an HTTP 500, because its shard key
cannot grow further. Helpers measure their request and narrow rather than send
one it would refuse. That exact refusal is an input-size rejection: it can start
reactive compaction, and it never counts against the route's health.

## Client application attribution

Clients may send one `x-maple-client-app` logical header with the canonical value
`chat`, `proxy`, or `work`. Transport V2 carries this header inside its existing
encrypted request envelope; it adds no envelope field or protocol version.
Research, including its local proxy, identifies as `chat`; the Work application
and its local proxy identify as `work`; the standalone proxy identifies as
`proxy`. SDKs omit the header unless their host explicitly configures it.

This is self-reported usage telemetry. It never supplies authentication,
authorization, routing, entitlement, pricing or credit-pool authority. API-key
authentication remains independent of this label. Missing, unrecognized or
repeated values mean unknown and do not reject the request. Plaintext outer
Transport V2 headers cannot supply or replace the encrypted label.

The backend carries the parsed value through completion usage and through
Responses model/tool turns, image descriptions, compaction and background title
generation. Known values serialize as optional `client_app` in the usage event;
unknown values are omitted. The existing event ID remains the idempotency key.
Older clients and historical usage therefore remain unattributed. The header is
removed at the shared provider boundary and is never sent to inference providers.

Roll out the backend's provider-header filtering before enabling client emission.
Older servers accept the logical header, but may forward an unrecognized header
upstream. Request compatibility alone does not establish that privacy boundary.

## Durable provider rules

- Keep canonical public model IDs separate from provider IDs, routing policy,
  feature flags, and credentials. Translate at the provider boundary and
  canonicalize client-visible responses.
- Route from authenticated identity and backend policy, never a caller-supplied
  provider or account identity.
- Review forwarded headers and provider-managed fields explicitly. Provider
  credentials, raw attestation material, and user cache namespaces must not
  cross into client responses or logs.
- Retry only when the failure is known to precede request acceptance. An
  ambiguous POST, response failure, or partial stream is not generally safe to
  replay.
- Treat provider responses, model output, web results, and extracted pages as
  untrusted. Bound data and loops, preserve URL provenance, and enforce the
  current SSRF policy.
- Keep usage tied to the actual provider and canonical public model while
  preserving the established user or API-key attribution.
- The catalog drives how clients present the model picker, so a model ships
  without a client release: each listed model names its `group`, the top-level
  `groups` array gives the sections in display order with an English `label`,
  and `badges` carries marks such as `Popular`. Group ids and badge strings are
  stable keys clients translate; a client shows the served `label` for an id it
  has no translation for. Give every model Maple Work offers a group.
- Reasoning effort is one per-model table (`model_config::ModelReasoning`) that
  feeds the catalog `reasoning` object, request validation and tests. Clients
  choose a level only through OpenAI's `reasoning_effort` (Chat Completions) and
  `reasoning.effort` (Responses); template switches are not a client contract.
  Validate after alias resolution against the model that runs: reject an
  unsupported value on an explicit model with OpenAI's `unsupported_value`
  error, move it to the nearest accepted effort on an `auto:` alias, and never
  forward a thinking-off control to a model whose reasoning is mandatory.
  Reasoning text reaches clients in `reasoning` only; a provider's deprecated
  `reasoning_content` copy is folded into it at the response boundary.
  Re-verify the table live whenever a provider changes its engine build.

## Hosted startup and compatibility

Set `APP_MODE` explicitly. Only the host binary in `local` mode supports
project bootstrap, general platform administration and the six protected
key export, signing and encryption routes. Hosted Dev and Prod require the
existing active Maple client and its OpenSecret organization. Confirm the
deployment has the expected project, a verified owner, and working OAuth
and email configuration before switching images. Existing users keep their
stored seed wraps and signed sessions. The server checks project membership
on authentication and refresh. A missing account returns 401. An unavailable
account lookup returns 503 so clients can retain their saved credentials.

Hosted third-party tokens use ES256K and an exact per-environment allowlisted
origin: `https://billing-dev.opensecret.cloud` or
`https://referrals-dev.maple.ai` in Dev, and `https://billing.opensecret.cloud`
or `https://referrals.maple.ai` in Prod.
Keep the Maple client ID as the authorized party. Test a saved session,
refresh, profile, reading existing encrypted data, and billing with both a
Free and a Pro account before rollout. The disposable database tests also
exercise the hosted router with the same signing key and pre-existing wraps.

Hosted startup checks the exact Resend provider, sender and verification URL,
and verifies that the stored project Resend credential matches the
environment-specific envelope SHA-256 and decrypts cleanly. A missing,
corrupt or mismatched Resend credential stops startup before the listener
opens, and mail preparation rechecks the envelope hash before every send.
Replacing or re-encrypting that key requires a new pin.

`src/hosted.rs` defines public OAuth settings explicitly for Dev and Prod.
Hosted modes ignore the database OAuth settings row. Startup verifies the
OpenSecret organization and Maple project identities and checks each
provider credential against its own fingerprint. A missing credential or
mismatch stops startup before the listener opens. The server retains the
compiled settings and verified encrypted credentials for the lifetime of the
process. See [OAuth callbacks](oauth-callbacks.md#hosted-configuration).

Record each fingerprint event (environment, project, provider, `source` and
`pin_v1`) alongside the deployment's Git revision and enclave measurement.
The Nix build computes `source` as the SHA-256 digest of the filtered server
source's store basename. This keeps unrelated commits from changing the image
measurement and avoids embedding a Nix reference to the source tree. The
package build rejects the filtered source as a runtime dependency. A non-Nix
build reports `local-build`. Only a successful check emits the fingerprints.

Only Local mounts the handlers that register platform users, create
organizations or projects, or issue and accept invitations. Hosted modes
keep their existing denials, even with a valid code. Ordinary Maple user
registration and login are independent of platform registration.

Only a verified Maple organization owner can use the hosted platform account,
read bounded metadata or update the approved email settings. Public platform
routes share 120 requests per minute per process, including a separate 20
logins per minute limit. Authenticated operations have a 120 per minute
account limit. The existing password reset limits still apply. Test the
owner login, a denied write, recovery, and a verification link in Dev. Plan
any future credential changes through a reviewed enclave release.

## Persistence and migrations

- Add a new timestamped Diesel migration; do not rewrite deployed history.
  Review `up.sql`, `down.sql`, generated schema, model/query changes, scoping,
  and indexes together. Every foreign key reachable from `DELETE FROM users`
  must have a valid leading supporting index; see
  [account deletion and bounded cleanup](account-deletion.md).
- Enforce ownership in database queries. Filtering an unscoped result in a
  handler is not authorization.
- Identify the owning key before changing encrypted data. User-private content
  uses credential-derived user keys; server-owned secrets use their designated
  enclave/system key domain.
- Version ciphertext formats. User-key data normally needs dual-read/new-write
  plus lazy authenticated rewrite after the user's key is available. SQL or
  startup code cannot safely re-encrypt opaque user data without that key.
- Run migration and database-backed security tests only against an identified,
  disposable, fully migrated database.

## Privacy and evidence

- Do not log secrets, tokens, session material, raw headers, OAuth payloads,
  prompts, reasoning, decrypted bodies, response deltas, provider bodies, or
  other sensitive user content. Safe metadata must be bounded and allowlisted;
  `trace` is not a private channel.
- [Account diagnostics](transport-v2-diagnostics.md#authenticated-account-events)
  permit the authenticated local user UUID on one dedicated INFO event per logical
  operation. Bind only after validation succeeds. Keep identities out of ordinary
  transport events, aggregate dimensions and transport sessions.
- Preserve capacity, expiry, one-use/lease, cleanup, cancellation, and failure
  behavior at unauthenticated, cryptographic, streaming, and external-service
  boundaries.
- Treat billing and feature flags only as configurable external HTTP APIs.
  Their server credentials remain backend-only, and each changed call site
  must define its own unavailable, timeout, denial, and success behavior.
- Separate source-confirmed, test-confirmed, build-confirmed, live-confirmed,
  inferred, and unverified claims. Source and local tests do not prove deployed
  PCRs, KMS/IAM policy, artifact identity, network placement, or log retention.

Keep revision-specific findings in the review, not in evergreen repository
guidance.
