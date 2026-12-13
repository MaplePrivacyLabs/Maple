# Maple remote enrollment and relay admission

The service supplies account-private discovery and admission, not device grants.
`GET /v1/remote/devices` and `POST /v1/remote/admissions` require user JWT
authorization and Transport V2. `POST /v1/remote/devices` and
`POST /v1/remote/admissions/check` accept either a user JWT or a
`managed_work_host` access JWT scoped strictly to that host's own
`host_public_key`. The Rust SDK provides the corresponding typed methods.
Registration additionally proves possession of the endpoint Ed25519 key over a
versioned fixed-schema message. Client and service have matching copies of
`remote_registration_v1.json` with independent fixture tests; they are not a
single shared source file.

All four operations and each new relay admission require a current paid Maple
subscription. Accounts with email also need a current verified address. Guests
without email still need the paid subscription. Purchased API credits do not
qualify a free account, and an exhausted chat allowance does not disable a paid
account's remote access. Hosted Dev also requires internal access. The backend
checks eligibility again on every request, including lease refreshes.

The four JWT operations share a separate allowance of 180 requests per account
in a rolling minute per backend process. Each active device normally renews
once per minute. An unverified or free account receives 403. Missing billing
configuration, an unavailable billing service or a two-second plan lookup
timeout returns 503. The standard application 429 and `Retry-After` apply to
rate-limited requests. None of these calls consume the inference rate limit.

Device leases expire after 15 minutes; active daemons refresh every minute. A
pairing window lasts at most five minutes and repeated registration of the same
window does not extend its saved expiry. Admission handles are random 256-bit
values, stored under their SHA-256 identifier, bound to both endpoints and W,
and expire within two minutes or the window's remaining lifetime. Both endpoints
must have current authenticated registrations in the same channel. The execution
daemon separately validates its own monotonic window and one-attempt budget.

`remote_enrollment_records` is shared PostgreSQL state, not enclave memory.
Writes serialize only the account's enrollment rows and cap devices/windows at
64 and admissions at 128. The current endpoint's window tombstone is retained
when it re-registers, so identical W cannot extend its saved expiry. On window
registration, other endpoints' tombstones with authenticated expiry over 24 hours
old are eligible for cleanup; compare-and-delete preserves a concurrent newer
record. Cleanup does not trust the editable expiry hint. These caps therefore
limit retained records, not lifetime device identities. Controller-side attempted
window history is separate and is not pruned by this service cleanup. Records contain no code, password verifier,
PAKE message or control grant. Encryption derives a dedicated key/domain from
the enclave root; canonical AAD binds the expected authenticated account,
project, deployment, record kind and record identity. Authorization uses encrypted
expiry and endpoint fields, not plaintext indexes. Copying another user's valid
ciphertext together with rewritten lookup columns fails authentication. Deletion
or rollback can still deny service; local endpoint/grant/window authority prevents
cloud state from silently enrolling a controller.

## Stock relay callback

`POST /v1/remote/relay-access` is deliberately outside client Transport V2/JWT.
It accepts only a dedicated relay-to-service bearer credential and the
relay-authenticated endpoint in **`X-Iroh-NodeId`**, the actual header emitted by
`iroh-relay 1.3.0` (that version's nearby documentation names a different header).
The callback requires a current encrypted device lease for that exact key,
an unambiguous owner in the expected project and the same account eligibility
as enrollment. It checks at most 64 candidate records and performs at most one
plan lookup per callback. The two-second callback deadline covers both database
and service lookups. A lease must still be valid when the check finishes.

When the endpoint key appears in any AEAD-authenticated `managed_work_host`
session row in `auth_sessions`, both `POST /v1/remote/devices` (inside the
`users FOR UPDATE` transaction, alongside an active-session TOCTOU recheck for
managed-host callers) and `POST /v1/remote/relay-access` require the lease
owner to hold an active unrevoked `managed_work_host` grant for that key with
no conflicting foreign account ownership. Revoking a managed host atomically
removes its `device`, `window`, and host-targeted `admission` rows unless
another active grant exists for `(user_id, host_public_key)`, and prevents a
stolen host key from re-registering or passing relay admission under another
account.

Each process admits up to 1,200 authenticated relay callbacks per rolling minute,
up to 120 per device owner per rolling minute, with up to 16 checks in flight.
An unauthenticated request cannot spend those allowances. Success is HTTP 200
with the literal body `true`. Denials, including dependency failure, missing
configuration and throttling, return HTTP 403 with the literal body `false`.
Clients never receive the relay credential.

For a future deployment, provision `maple_remote_relay_auth_v1` through the
existing KMS-encrypted enclave-secret mechanism. Its authenticated plaintext is:

```json
{"purpose":"maple-remote-relay-admission-v1","deployment":"dev","token":"<64 random hexadecimal characters>"}
```

Use a distinct production credential with `deployment: "prod"`. Purpose and
deployment are checked inside the decrypted envelope so an attacker cannot move
another valid KMS secret under this database key and have it accepted. Missing
configuration leaves the route disabled; invalid configured credentials fail
startup. Local-only tests can supply `MAPLE_REMOTE_RELAY_AUTH_TOKEN` instead.
Do not provision secrets, DNS or infrastructure as part of an ordinary code PR.

## Prepared relay configuration, not a deployment

Use stock `iroh-relay = 1.3.0`. Choose a Maple-owned Dev hostname/certificate and
OpenSecret URL during the authorized infrastructure rollout. Example access and
receive-bandwidth settings, to combine with that server's TLS/listener config:

```toml
[access.http]
url = "https://<dev-opensecret-host>/v1/remote/relay-access"

[limits.client.rx]
bytes_per_second = 10485760
max_burst_bytes = 20971520
```

Inject the matching credential through the relay's
`IROH_RELAY_HTTP_BEARER_TOKEN`, not TOML checked into Git. Bind metrics privately.
Apply connection/resource limits in the deployment's existing ingress/service
manager. In 1.3.0, `accept_conn_limit` and `accept_conn_burst` are documented in
source as **not implemented**; do not claim those settings protect admission.
The client receive-byte limiter is implemented. Validate actual access failures,
lease refresh and capacity with the exact deployed executable before trial.
Do not advertise Maple's relay as public infrastructure.

No new admission is allowed while the check service is unavailable. Existing
peer grants remain local, and established connections/direct paths can continue;
a network change requiring new relay admission may remain disconnected until
service recovers. There is no custom cache or relay fallback that weakens this.

## Evidence boundaries

Unit tests cover binding and credentials; disposable-DB tests cover migrations,
repeated windows, bounded tombstone cleanup, account/key substitution, valid
foreign-row swaps and relay registration/key checks. They do not establish a
live relay enforcing lease expiry. Two isolated Local daemons additionally exercise real Transport
V2 registration and direct PAKE over public Iroh relays. That public-relay test
does not validate a deployed Maple relay, its TLS/operator setup, or production
enclave/KMS configuration. Those require the separate rollout gate.
