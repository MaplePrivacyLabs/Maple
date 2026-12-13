# Maple Research agent guide

This guide applies to the existing React/Vite/Tauri chat client under
`apps/maple-research/`. Read the
[root guide](../../AGENTS.md); all command/source paths below use the monorepo root.
The directory name does not change shipped application identity.

## Start here

Use `$develop-maple` for setup and implementation. Preserve managed
`.env.local`, `.local/tauri-workspace.json`, ports and processes.
`just dev` is browser-only. `just desktop-dev` includes the native runtime.
Production identities and hosted Auth have separate owners.

## Placement and essential contracts

- Research chat uses the TypeScript SDK and Responses/Conversations APIs on
  every platform; native OAuth uses the Rust SDK. Chat does not route through
  the user-facing local proxy.
- Agent work belongs to Maple Work (`apps/maple-agent/`); Research has no
  agent runtime. On desktop, the `agent_mode` flag shows a sidebar Chat | Agent
  switch whose static Agent page points there. Never read, migrate, or delete
  the local Agent Mode data that page sends users to Maple v3.4.5 for
  ([runtime map](docs/development-contracts.md#product-and-runtime-map));
  sign-out, history clearing, and account deletion leave it in place.
- UI/routes/account-scoped state belong in `frontend/src/`; privileged device
  effects and runtime policy belong in `frontend/src-tauri/src/`. OpenSecret
  owns backend authentication, authorization, persistence, providers, and usage.
- Treat renderer/IPC, deep-link, tool, model, and file input as untrusted.
  Revalidate account, path, URL, size, type, permission, and lifecycle at the
  native boundary. Tauri command registration and plugin capabilities are
  separate exposure paths; read [native contracts](docs/development-contracts.md#code-ownership-and-placement)
  before adding or changing a privileged command.
- Preserve account ownership after every async boundary. Logout/account changes
  must stop/scrub the local proxy, clear billing tokens, and dispose
  account-owned state through established cleanup.
- Preserve CSP, sanitization, external-link confirmation, loopback/CORS-off
  proxy defaults, and fail-closed native validation. Secrets never belong in
  `VITE_*`, renderer logs, native errors, or credential-bearing URLs.
- Clean stream EOF without its terminal event is truncation. Retry cleanup
  removes only that attempt's state. Preserve account/run ownership for late
  completions. Read [implementation contracts](docs/development-contracts.md)
  only for the relevant runtime, security, and concurrency sections.
- Research builds the in-tree SDKs; do not pin them to a published version. Follow
  the [version policy](../../docs/sdk-publishing.md#consumer-version-policy);
  TypeScript/Rust transports and coverage differ.
  Use generators for routes/platform projects and inspect generated deltas.

## Validation and distribution

Use `$validate-maple` for affected checks and `$review-maple-security` when
trust changes. For privileged IPC without an integration harness, exercise
the UI, command, native effect and rejection in the exact app. PR packaging
uses hosted Dev endpoints. For Local smoke verify the actual executable,
listeners, account and API and browser destinations before testing.

The root publication rules apply. See `$release-maple` for Research and the
[Pages guide](../../docs/pages-deployments.md) for independent web publishers.
