---
name: develop-maple-agent
description: Build or fix Maple Work (Maple Agent, GPUI), ACP, remote tasks or Work updates. For Work releases see its updates guide.
---

# Develop Maple Work

Read the [root guide](../../../AGENTS.md), [Work guide](../../../apps/maple-agent/AGENTS.md)
and affected source and tests. Consult just the relevant sections of the
[README](../../../apps/maple-agent/README.md) for build prerequisites, command
line modes, integrations, service configuration or file locations.

## Build and validate

Use Work's own Cargo and Nix lockfiles. From `apps/maple-agent`, enter
`nix develop --no-update-lock-file` and run `just ci` for formatting,
Clippy across default, headless and single-mode features, workspace builds and
tests. Root `just agent-check` and `just agent-build` enter this environment.
Use the [scenario checklist](../../../apps/maple-agent/docs/scenario-checklist.md)
for the affected behavior.

Work and the embedded `maple-proxy` must resolve one in-tree `maple-sdk`
from `sdk/rust`. Follow [SDK consumer policy](../../../docs/sdk-publishing.md#consumer-version-policy).
Check the Linux Nix source fileset for new dependencies or build-time files.
It includes sibling proxy and SDK sources and assets. Never bypass missing
dependency hashes with unlocked or credential-bearing fetches.

Proxy runtime and Rust SDK build inputs select Work checks. Use
`$change-maple-ci` and [CI](../../../docs/ci.md) for lane selection, platform
checks and packaging labels. Run individual lanes with root `just lane <id>`.

## Launch the exact workspace

Work does not load dotenv files. Preserve the workspace manager's generated
environment and launcher rules. **Check ownership before launching** because
`just run` stops the selected profile's host and tasks first. For metadata,
invoke the exact binary with `--build-info` directly. Check runtime overrides
separately, including `MAPLE_FLAGS_URL` for explicitly local flags.
See [configuration](../../../apps/maple-agent/README.md#configuration) and
[temporary profiles](../../../apps/maple-agent/README.md#launch-with-a-temporary-profile).

For macOS identity checks, source the managed environment before entering
Work's shell, run `just debug-app` and launch the exact printed bundle.
Managed bundles require both XDG roots in `LSEnvironment` and carry only public
configuration. Ad hoc startup proves neither distribution signing nor privacy
grants. Never kill processes by name.

## Task integrations

For composer or provider changes, read [external agents](../../../apps/maple-agent/docs/external-agents.md).
Keep provider metadata in the runtime catalog and pass typed selection kinds
through the UI bridge so MCP names cannot shadow provider IDs. Preserve CUA
backend metadata. New desktop tasks start with all Settings-enabled providers
selected. Existing tasks retain their own choices, including explicit off.
Settings still gates access. Test warm and cold sessions and ACP exclusion.

Preserve attribution for the native Claude transport adapted from Goose.
Keep process ownership in Maple's contained host and share fixture launch and
environment setup with Codex tests. The `claude_native_*` tests use a fake CLI.

## Security and publication

Apply `$review-maple-security`'s method to GPUI source. Its Tauri file list
belongs to Research. Validate account isolation, tool execution, MCP/ACP
inputs, persistence and process ownership at the layer implementing the
effect. A source import or login screen proves neither authenticated chat nor
containment.

For packages see [desktop builds](../../../apps/maple-agent/docs/desktop-builds.md).
Only packaged Prod checks Work's signed platform feeds. For Work releases
follow [Work updates](../../../apps/maple-agent/docs/updates.md#releasing).
Require owner authorization, verify the source SHA and pending
`updates-production` approval, and preserve the installed-client wire contract.
