# Maple development

Check the branch, diff and owning source and tests. Preserve unrelated work and
history. Never switch or rewrite a dirty checkout. Resolve conflicting examples
against the current implementation.

If an enclosing workspace guide assigns ports, services or generated environment
files, use its launcher, shell guards and lifecycle. A Cargo or Bun workspace
alone doesn’t imply managed services.

## Find the owner

Read the component guide and use the skill for the task.

| Area | Start here |
| --- | --- |
| Research (Chat), React and Tauri | [Research](apps/maple-research/AGENTS.md) · `$develop-maple` |
| Maple Work (Agent), GPUI, ACP and remote tasks | [Work](apps/maple-agent/AGENTS.md) · `$develop-maple-agent` |
| Hosted native sign-in | [Auth](apps/maple-auth/AGENTS.md) · independent publisher and exact published SDK pin |
| SDKs and standalone relay | [SDK](sdk/README.md) · `$develop-opensecret-sdk` or [proxy](proxy/README.md) · `$develop-maple-proxy` |
| OpenSecret | [Backend](services/opensecret/AGENTS.md) · `$develop-opensecret` and applicable API or provider skill |
| Distribution | [Research updates](services/updates/README.md), [Work updates](apps/maple-agent/docs/updates.md), [Work delivery](services/agent-updates/README.md), [download tracking](services/download-tracking/README.md), [SDK publishing and consumer policy](docs/sdk-publishing.md) |

## Work safely

Use the owning pinned Nix flake with `--no-update-lock-file` and frozen or locked
installs. Run shared recipes from the root, component recipes in their documented
directory. Use component `just clean-local` where available. Raw Cargo cleanup can
wipe shared intermediates. Inspect generator output and keep changes visible to
Git.

Choose a [development environment](docs/development-environments.md).

- Use linked Local services for backend changes, substantial features,
  integration, backend logs and billing. Use encrypted password fixtures for
  routine Local sign-in.
- Hosted Dev fits small frontend changes with a valid Dev account. For OAuth
  or native handoff changes, test the real hosted callback path separately.
  Prod requires explicit authority.
- Verify the effective API, project, browser auth, billing, flags and account.
- Work’s `just agent-dev` (root) and `just run` (Work) call `host stop` on
  the selected profile. Check ownership or use a
  [temporary profile](apps/maple-agent/README.md#launch-with-a-temporary-profile).

OpenSecret owns authorization, encrypted persistence, model policy, provider
routing and usage. Validate at privileged boundaries. Preserve account isolation,
cancellation, process ownership and fail-closed permissions. Never log secrets,
plaintext user data, prompts, responses or sensitive URLs. Treat `VITE_*` as
public. Preserve shipped identities, protocols, updater contracts and installed
clients.

## Verify the result

Use `$validate-maple` or `$validate-opensecret` for relevant evidence. For trust
changes use `$review-maple-security` on clients and the proxy, or
`$review-opensecret-security` on the backend. Identify commands, results, actual
runtime and gaps. Verify database ownership before tests. The `os-sdk-e2e` lane
writes to local PostgreSQL on 5432 and uses API port 3000. Run it only in a
dedicated disposable environment.

Load `$change-maple-ci` to change, trigger or debug CI. Use [the planner and
labels](docs/ci.md) and run selected lanes safely before pushing. Keep `ci-ok` as
the single required check and unlabelled PRs well under ten minutes, subject to
the documented exceptions. Use `ci:*` labels for platform and packaging risks the
paths miss. Add checks through `scripts/ci/lanes.py` with a `test_plan.py` case.
Avoid new PR workflows, one-off guard scripts and tests that match prose.
Never skip CI, cancel master runs or weaken release gates. Keep PR cache
writes limited to the [EIF exceptions](docs/repository-workflows.md#caches).

## Pre-commit hook

`./setup-hooks.sh` enables [component
checks](docs/repository-workflows.md#pre-commit-hook). Run `just lane repo` for
docs, workflows, CI scripts, release configuration and flake changes.

## Release authority

A master push can start signed builds and TestFlight uploads. A GitHub Release
starts publication. Signing, publishing, store uploads and live changes need
explicit authority. Use `$release-maple` for Research and the Work updates guide
for Work. Keep [PCR comparison](services/opensecret/docs/pcr-compatibility.md),
[approval](services/opensecret/docs/release-statements.md) and deployment
separate. Never update approvals to clear PR checks. Keep private procedures
outside this public repository. Update the owning guide when changing a workflow.
