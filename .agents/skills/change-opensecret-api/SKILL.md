---
name: change-opensecret-api
description: Change OpenSecret HTTP, auth, encrypted requests, Responses, conversations or streaming contracts across clients.
---

# Change the OpenSecret API

Treat OpenSecret, released SDKs, and affected Maple paths as one versioned
protocol. Preserve existing public behavior unless the task deliberately
changes it.

Read the monorepo-root `AGENTS.md` and `services/opensecret/AGENTS.md`. Backend
source paths below are relative to `services/opensecret/`; run backend commands
there through its pinned Nix shell. Client paths use the monorepo root.

Normative rules in this skill govern new or changed code; they do not certify
untouched paths. Re-confirm current behavior from source and tests. If an
unrelated path conflicts with a rule, keep that observation task-local and do
not broaden the change without user approval.

## Trace the live contract

Derive the route from current router assembly in `src/main.rs` and its module in
`src/web/`; do not maintain a copied endpoint table. Trace one request through:

1. method, path, middleware order, and established auth context;
2. decryption and typed or extensible request validation;
3. authorization, storage, provider, and usage side effects;
4. status, headers, body or SSE projection, and error mapping;
5. focused tests, released SDK support, and affected Maple consumers.

Use router assembly as the authority for outer authentication and the route
module as the authority for inner session/decryption middleware. Use
`src/web/openai.rs` for OpenAI-shaped inference routes and
`src/web/responses/` for Responses, conversations, tools, persistence, and
events.

Transport V2 is the only client transport. Trace
`src/transport_v2/gateway.rs` and `src/transport_v2/session.rs` from
`public_routes` in `src/main.rs`: application routes are mounted only inside
the gateway (`transport_v2_application`), never on the listener.
Transport V2 and Router V2 are separate mechanisms, so a transport version
does not establish the selected inference router.

## Preserve transport and identity boundaries

- OpenAI-shaped describes the decrypted payload, not a plaintext wire API.
  Protected routes require the OpenSecret attestation/session protocol and a
  route-appropriate auth context.
- A session protects transport; it does not establish user identity, project
  membership, or storage-key ownership. Bodyless protected routes still
  require a live session.
- JWT and API-key contexts are distinct. Preserve the auth method through
  authorization, persistence eligibility, quota, and usage attribution.
- The gateway encrypts the complete logical response, including every stream
  record and its terminal record. A handler returns ordinary JSON or SSE, and a
  stream must end with an explicit terminal event.
- Validate provider-free input before writes. Pinned clients may recover from
  selected session or auth failures by retrying, so a side-effecting change
  needs explicit idempotency or proof that validation precedes the effect.

Inspect `src/web/encryption_middleware.rs`, `src/transport_v2/session.rs`,
`src/web/openai_auth.rs`, and `src/jwt.rs` when the change reaches those
boundaries. Do not duplicate their policy inside a handler.

Derive errors from the response type actually returned by the route. Handlers
returning `ApiError` use its mapping in `src/main.rs`; route-local error types
may intentionally differ. For a new or intentionally revised contract, use
stable HTTP semantics and sanitized public bodies. Once a changed stream has
started, use its typed encrypted error event rather than introducing an
unauthenticated plaintext data frame.

## Preserve stateful Responses behavior

Read `src/web/responses/handlers.rs`, `constants.rs`, `events.rs`, and
`context_builder.rs` together with the response/conversation models and
schema. Derive supported fields and event names from those files rather than
from upstream API documentation.

Preserve these ordering rules unless the contract change explicitly replaces
them:

- authenticate, authorize ownership, validate payload/model limits, and build
  context before durable writes;
- check ownership before decrypting or mutating user content;
- keep user content in its established user-key encryption domain;
- persist assistant, reasoning, tool, and output items in emitted order;
- keep event names, decrypted `type`, sequence policy, terminal status,
  cancellation, and durable item ordering consistent.

Do not equate a dropped client stream with explicit cancellation. Define and
test the disconnect points affected by the change, and claim background
continuation only after source and tests establish independent task ownership
at those points.

## Coordinate clients

Verify the [SDK consumer policy](../../../docs/sdk-publishing.md#consumer-version-policy)
against affected manifests and lockfiles in the same checkout.

- `apps/maple-research/frontend/` uses Responses and Conversations through the
  in-tree TypeScript SDK. Its native shell also uses the in-tree Rust SDK.
- `apps/maple-agent/` (Maple Work) uses chat completions through Rust.
  It and `proxy/` resolve the in-tree Rust SDK. Check the proxy's registry
  requirement separately for external embedders.
- `apps/maple-auth/` pins a published TypeScript SDK. Test that pin separately.

For shared changes trace request construction, provider handoff, persistence
and usage in both protocols. Report unexercised clients as unverified.

Update SDK types, custom-fetch adaptation, native
transport allowlists, call sites, mocks, and fixtures only where the contract
reaches them. Test old-client/new-server and new-client/old-server behavior.
Prefer server-first rollout for compatible additions; use an explicit
capability/version gate when either direction cannot interoperate.

## Validate the changed boundary

Run focused owning-module tests while iterating, then load
`$validate-opensecret` for the complete gate. Exercise protected contracts
through the affected encrypted client. Plaintext `curl` cannot exercise them.
Cover each affected auth mode and the applicable Maple browser or native path
for a client-facing change.

Label evidence precisely: unit contract, encrypted SDK call, provider-backed
stream, Maple browser, Maple native, or deployed environment. One layer does
not prove the others.
