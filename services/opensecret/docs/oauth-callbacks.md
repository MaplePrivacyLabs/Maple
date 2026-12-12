# OAuth callback selection

OAuth callbacks are configured per project and provider. This additive API
contract lets browser clients on different origins finish sign-in on the
origin that started it. It does not change the default callback or require
existing clients to send a new field.

## Hosted configuration

Both hosted modes use a snapshot verified before serving requests. Web
authorization, callback exchange, Apple web and native audience checks, and
the platform settings read use that same snapshot. Changes to database
rows cannot replace it. Local integration tests retain dynamic settings.

The release pin is SHA-256 over the following bytes in order.

1. ASCII `opensecret-maple-oauth-v1` and one zero byte.
2. Compact UTF-8 JSON of `[mode, [org_id, org_uuid, project_id, project_uuid, client_id], settings]`.
   Use lowercase `dev` or `prod` and the Rust `OAuthSettings` serialization
   order. Sort additional callback and Apple native audience lists and omit
   empty lists for hashing. Keep the default URL separate and preserve
   exact strings. The typed settings include all enable flags, provider
   client IDs, Apple team ID and key ID.
3. The three 32-byte `pin_v1` digests in Google, GitHub, Apple order,
   decoded from hex. Google and GitHub hash the provider-specific prefix
   `opensecret-oauth-pin-v1:<provider>:` followed by the client secret bytes.
   Apple hashes the P-256 public key in DER SubjectPublicKeyInfo format.

Check the synthetic digest vector when changing serialization. For a planned
rotation, prepare a reviewed release with the approved values and coordinate
the database change before booting a replacement. A previous image will
require its matching configuration if restarted. Never publish raw keys.

## Provider settings

The encrypted route
`/platform/orgs/:org_id/projects/:project_id/settings/oauth` is read-only in
Dev and Prod. Only a currently verified OpenSecret organization owner may
GET the Maple project's settings. Hosted PUT requests are disabled, including
requests from owners. Local retains GET for organization members and PUT for
owners and administrators. The PUT rules below describe Local configuration.

Each Google, GitHub, or Apple settings object keeps `redirect_url` and accepts
an optional `additional_redirect_urls` array. For example, a Google settings
object can contain:

```json
{
  "client_id": "example-provider-client-id",
  "redirect_url": "https://app.example.com/auth/google/callback",
  "additional_redirect_urls": [
    "https://auth.example.com/auth/google/callback"
  ]
}
```

This is a nested provider object, not a complete PUT request. The surrounding
enabled flags and other provider settings retain their existing semantics.

- At most 16 additional URLs are accepted per provider. Each must satisfy
  the existing generic callback URL validation, including its length bound.
  The platform does not restrict this list to one application's hostnames.
- On PUT, omitting the new field or sending `null` preserves that provider's
  stored additional list. An explicit array replaces it; `[]` clears it.
- This preservation applies when the provider settings object is supplied.
  Omitting or clearing the entire provider object retains the existing
  whole-object PUT behavior; it is not a patch API for other fields.
- GET and the PUT response include `additional_redirect_urls` when a list is
  stored, including `[]`. An unset or null stored value omits the field from
  the response; both omission and `[]` mean no additional callbacks on read.
  Existing rows without the field remain readable; no SQL schema migration
  is required.
- URL-list preservation and the settings write are serialized per project,
  so an older writer that omits the field cannot overwrite a concurrently
  committed list with an earlier snapshot.

## Initiation and completion

The decrypted request body for `/auth/github`, `/auth/google`, and
`/auth/apple` accepts an optional `redirect_url` alongside the existing
`client_id`.

When absent or `null`, the provider's default `redirect_url` is used. When
present, the value must exactly match the default or one of that provider's
additional entries for the requested project. There is no wildcard, prefix,
or same-host matching. A rejected selection returns the existing bad-request
error before allocating OAuth state.

The chosen callback is recorded in the server-validated, one-use OAuth state.
The provider authorization request and token exchange use that same callback,
including Apple's token exchange. Changing the default or additional list
does not retarget an already-started flow. Removing a list entry stops new
flows from selecting it; it does not revoke a pending flow. Existing state
expiry, one-use checks, provider checks, and V2 session/PKCE/nonce bindings
continue to apply.

Clients must treat the returned `state` as opaque and return it unchanged.
The callback request does not accept a separate redirect override. Changing
the callback inside the returned state cannot change the server's stored
selection.

## Additional native Apple apps

An Apple provider settings object also accepts `additional_native_client_ids`
when several native apps use the same project:

```json
{
  "client_id": "com.example.app",
  "additional_native_client_ids": ["com.example.app.dev"],
  "redirect_url": "https://app.example.com/auth/apple/callback"
}
```

This is a nested settings example; preserve the other provider settings and
enabled flags when making the whole-object PUT. Only the project's configured
`client_id` and these explicit additions are accepted as audiences at
`/auth/apple/native`. There is no wildcard, prefix, case-insensitive, or
caller-selected audience matching. Signature, issuer, expiry, supplied nonce,
and verified subject checks still apply. The list accepts at most 16 entries;
each must be 1–255 ASCII letters, digits, periods or hyphens, with no empty
period-separated segments.

The existing `client_id` remains the default native audience and still selects
the web flow's Services ID (`client_id` with `.services` appended if needed).
Additional native IDs do not change any web audience, client secret, or OAuth
callback. Leave the existing client ID unchanged when adding a development app.
Absent or null on PUT preserves the stored native list under the same project
lock as additional callbacks; an explicit list replaces it and `[]` clears it.
Existing rows require no SQL migration, and projects without the field retain
their original audience behavior.

Deploy backend support before enabling a new native audience. In Local, an
owner or administrator can add the bundle ID through the encrypted platform
settings API. Hosted deployments require separate configuration approval.
Verify read-back and native sign-in from the actual signed app. Apple
Developer registration and Sign in with Apple capability configuration are
separate prerequisites. An older backend rejects the added native audience
and may discard its settings on PUT. Stop dependent clients before downgrading.

## Compatibility and adoption

Deploy backend support before a client selects a non-default callback.
Register each callback with its OAuth provider as well as in the project's
backend settings; these are separate requirements. Existing clients that
omit the request field continue to use the default.

An older backend ignores the new configuration and request fields and keeps
using its default callback. Therefore a client that depends on a non-default
callback must not remain active during a backend downgrade. Older backend
settings writes may also discard the additional list; preserve configuration
outside the downgraded writer and verify it before re-enabling consumers.
OAuth state is process-local, so restarting or replacing a backend can
invalidate pending sign-ins; the user must start a new attempt.

SDK publication, consumer upgrades, provider registration, and traffic changes
are separate from implementing this backend contract.
