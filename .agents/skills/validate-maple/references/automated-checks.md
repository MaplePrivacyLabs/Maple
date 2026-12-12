# Maple automated and platform checks

## Select checks

Run from the repository root. On macOS and Linux use the pinned shell
(`nix develop --no-update-lock-file .#ci`). Choose the relevant comparison.

```bash
# Committed PR changes
python3 scripts/ci/plan.py explain --base origin/master --head HEAD
# Staged paths only
git diff --cached --name-only | python3 scripts/ci/plan.py explain
```

Run `just lane <id>` for a selected lane with a local command on a compatible
host. [The lane table](../../../../scripts/ci/lanes.py) supplies the working
directory, environment and command. Check prerequisites and side effects
first. See [CI](../../../../docs/ci.md) for platform and workflow-only jobs.
Use the selected [environment](../../../../docs/development-environments.md)
for runtime evidence.

### Maple Work

Use `just lane agent-lint` and `just lane agent-test` plus applicable platform
lanes. For full local checks use `just ci` in
[Work’s shell](../../develop-maple-agent/SKILL.md#build-and-validate).
Follow the [scenario checklist](../../../../apps/maple-agent/docs/scenario-checklist.md).
Before launching, confirm the target profile and active host or use a
[temporary profile](../../../../apps/maple-agent/README.md#launch-with-a-temporary-profile).

### SDKs

Use `just lane sdk-ts` or `just lane sdk-rust` and check the
[consumer’s resolved dependency](../../develop-opensecret-sdk/SKILL.md).
For backend integration use `$validate-opensecret`. Leave `os-sdk-e2e` to CI
unless you have a dedicated disposable environment. It migrates and seeds
PostgreSQL on port 5432 and uses API port 3000.

### Standalone hosted Auth

Use `just lane auth` for standalone checks. Reproduce the Dev artifact from
`auth-pages-ci.yml` with this additional command.

```bash
MAPLE_AUTH_ENVIRONMENT=dev nix develop --no-update-lock-file .#ci -c bash scripts/ci/auth-web.sh
```

Auth owns its package, registry SDK pin, frozen lockfile, tests, assets, and
`dist` build. Do not install Research dependencies or run its web/native
packaging merely to validate Auth. Shared publisher/workflow changes still
require the repository checks. Real provider callbacks, retained sessions,
manual/native opening, and live edge behavior require separate rehearsal;
a local artifact does not establish those results. Browser smoke must serve
Auth's built `dist` with its own preview command and record its origin.

### Focused Research frontend test

```bash
nix develop --no-update-lock-file .#ci -c bash -c \
  'cd apps/maple-research/frontend && bun --no-env-file test ./src/path/to/changed.test.ts'
```

Use `--no-env-file` to disable Bun's automatic dotenv loading. Variables
already exported by the calling shell still apply.

### Web production build

Run `just lane research-web` for Research formatting, lint, type checks, tests
and the PR web build. Do not run it alongside `just dev` or another frontend
job in this checkout. Both `frontend.sh` and `web.sh` replace `node_modules`
and temporarily move local dotenv files. The PR build uses hosted Dev.
Record compiled OpenSecret, billing and flag endpoints when relevant.

For browser smoke, serve the built `apps/maple-research/frontend/dist`
with the preview command and open the printed origin.

```bash
nix develop --no-update-lock-file .#ci -c bash -c \
  'cd apps/maple-research/frontend && bun --no-env-file run preview'
```

Record the preview origin, server PID and checkout, compiled endpoints, browser
storage/profile, and account/data scope. Use a disposable account only when
sign-in or user data is required. Opening `just dev` is configured
development-runtime evidence, not smoke evidence for the built artifact.

### Research Rust checks

Run `just lane research-rust` for formatting, `verify-local-rust-deps.sh` and
locked all-target tests. The hook runs formatting and tests. Neither runs
Clippy. Use `just rust-lint` for optional strict diagnostics and report
unrelated dependency warnings separately.

### Proxy checks and selected dependency graph

Use `just lane proxy` for component checks, strict docs and `cargo machete`.
Check the [standalone binary’s SDK](../../develop-maple-proxy/SKILL.md)
against `proxy/Cargo.toml`.

For proxy dependency-wiring or Rust SDK runtime changes, also prove Research
resolves one SDK from its selected source and the in-tree proxy:

```bash
nix develop --no-update-lock-file .#ci -c \
  ./scripts/ci/verify-local-rust-deps.sh
```

The container build uses the Maple root as context because it copies
`proxy/` and `sdk/rust/`:

```bash
docker build -f proxy/Dockerfile -t maple-proxy:validation .
```

A component check or image build is not runtime evidence.

### Repository configuration checks

Run `just lane repo` for documentation, flake, workflow, CI script and release
configuration changes. It runs root flake checks including pinned tools,
workflow policy and release contracts. Verify examples and product behavior
separately.

## Build the affected platform

Use `just lane <id>` on the corresponding host. These Research builds hide
local dotenv files and compile fixed PR endpoints. Verify packaging and
attestation results separately, then launch and smoke the actual artifact.

| Target | Lane | Host and coverage |
| --- | --- | --- |
| macOS | `research-desktop-macos` | Supported Xcode |
| Linux | `research-desktop-linux` | Uses fake updater signing |
| Windows | `research-desktop-windows` | Windows with Git Bash. Includes proof verification |
| Android | `research-android` | x86_64 Linux, one debug ABI |
| iOS | `research-ios` | macOS with supported Xcode. Includes ONNX Runtime setup |

Native mobile inputs can select iOS and Android lanes automatically.
Use [CI labels](../../../../docs/ci.md#labels) for desktop packaging.

For the four-ABI Android release build, rehearse with fake signing on
x86_64 Linux.

```bash
MAPLE_ANDROID_FAKE_SIGNING=1 MAPLE_ANDROID_WEB_ENVIRONMENT=pr \
  nix develop --no-update-lock-file .#android -c ./scripts/ci/android-release.sh
```
