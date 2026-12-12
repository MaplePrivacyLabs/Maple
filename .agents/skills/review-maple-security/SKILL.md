---
name: review-maple-security
description: Review client security in Research, Auth, Work, SDKs and proxy, including IPC, secrets, local data, auth and deep links.
---

# Review Maple client security

Keep reviews read-only unless the user authorizes additional work. Read the
root and owning component guides. Record the comparison base, HEAD and local
changes. Review the diff, current callers, privileged receivers and tests.
Distinguish an existing issue from a regression introduced by this change.

## Trace the affected boundary

Identify the asset, who controls each input and where authority is exercised.
Treat rendered and model content, persisted state, paths, deep links, URLs
and environment values as untrusted. Check authorization, account ownership,
cancellation and cleanup at each transition. UI visibility, flags, consent
and sandbox enforcement answer different questions.

| Surface | Where to look |
| --- | --- |
| [Research](../../../apps/maple-research/AGENTS.md) | Trace web state through SDK calls or Tauri IPC. Check command registration and plugin capabilities independently. See [native checks](references/client-checks.md#review-tauri-and-native-authority). |
| [Hosted Auth](../../../apps/maple-auth/AGENTS.md) | Verify the independent published SDK pin, browser origin, pending login, grant destination, replay rejection and safe errors. Include the receiving native client for handoff changes. |
| [Work](../../../apps/maple-agent/AGENTS.md) | Trace GPUI or ACP through host and runtime. Check paired-computer authority, task permissions, provider consent, account storage and cleanup. Verify what an external tool can actually do. |
| [SDKs](../../../docs/sdk-publishing.md#consumer-version-policy) | Resolve the actual client dependency. Review [endpoint and attestation policy](references/client-checks.md#review-endpoints-and-attested-transport) separately for browser and Rust transports. |
| [Proxy](../../../proxy/README.md) | Trace the reusable relay and each affected host. Check [listener exposure, CORS, credentials and lifecycle](references/client-checks.md#review-the-local-openai-proxy). |

Use the [client checklist](references/client-checks.md) for account changes,
local data, callbacks, logs, streaming and representative failure cases.
OpenSecret owns identity, authorization, protected persistence, provider
routing and usage. Use `$review-opensecret-security` for server changes and
preserve compatibility with installed clients. Review billing and flags via
their public contracts. Treat `VITE_*` as public.

## Verify and report

Choose checks with `$validate-maple` or the owning SDK skill. Follow
[environment selection](../../../docs/development-environments.md) for
linked Local integration, including billing. Verify the exact build, account,
origins and listener ownership before runtime tests. Keep credentials and
user data out of evidence. For dependencies, distinguish an advisory from
reachability and record any unavailable advisory data.

Lead with findings ordered by severity. For each, give confidence, exact
source or test evidence, required access and preconditions, impact,
mitigations, the narrowest fix and a regression case. Separate observed
behavior from inference. A build cannot establish runtime behavior and a
source review cannot establish a deployed incident. If there are no supported
findings, say so. Report relevant checks, results and gaps in the task.
