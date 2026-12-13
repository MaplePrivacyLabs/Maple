---
name: develop-maple
description: Build or fix Maple Research (React, Vite and Tauri) on web, desktop or mobile, including its proxy wrapper.
---

# Develop Maple Research

Start at the monorepo root with the [Research guide](../../../apps/maple-research/AGENTS.md)
for placement, ownership and account lifecycle. Check the affected source,
tests and manifests. Work owns agent features and Auth owns hosted native sign-in.

## Choose environment and runtime

Use the [environment contract](../../../docs/development-environments.md).
Keep generated state under its owner's lifecycle. For standalone setup,
follow [Research quick start](../../../apps/maple-research/README.md#quick-start).
Never replace an existing env file.

Choose the smallest runtime exercising the change: `just dev` for web;
`just desktop-dev` for native desktop. These consume existing configuration;
for hosted Dev browser work, use the
[explicit Dev profile loop](../../../docs/development-environments.md#research-hosted-dev-browser-loop).
For Research iOS, follow
[the ONNX/runtime guide](../../../apps/maple-research/docs/ios-onnxruntime-local-development.md)
and select the simulator/device explicitly. These are Tauri commands, not a
setup workflow for a new native Swift client. Debug/simulator does not imply
Local. Local baseline login uses encrypted password/account fixtures; native
OAuth is an intentional hosted/provider check with separate browser origin.

Read only the relevant [implementation contracts](../../../apps/maple-research/docs/development-contracts.md).
Use the dedicated SDK or proxy skill when changing those dependencies.
Preserve the [consumer policy](../../../docs/sdk-publishing.md#consumer-version-policy)
and generator ownership. Keep cryptography and authorization in OpenSecret.

## Focused loop and handoff

Reproduce the changed behavior, add focused behavior tests where they provide
useful proof, and run affected complete component gates before handoff using
`$validate-maple`. Frontend Bun commands use `apps/maple-research/frontend/`;
Rust commands use its `src-tauri/`. There is no root `just test`. The hook runs
selected frontend checks plus Research Rust formatting/tests; strict Clippy
is a separate optional diagnostic, not current Research CI/hook.

Review the full diff, run `git diff --check` and report the affected
behavior, checks, actual runtime and gaps.
