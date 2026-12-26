# Maple Work (GPUI)

Read the repository-root `AGENTS.md` and `$develop-maple-agent`. Keep
`AGENTS.md` here as a symlink to this file.

- `app` (package `maple-agent-app`, executable `maple-agent`) owns GPUI and
  the [local host](app/src/host.rs). The host manages account state and runs
  the [transport-neutral runtime](README.md#layout) in `crates/maple-agent`.
- Keep `crates/pi-*` independent of Maple and unchanged for product work.
  Implement policy and UI behavior through the host, extension and operations
  interfaces in `crates/maple-agent` and `app`. For a critical exception,
  explain why those interfaces are insufficient. Follow [upstream review](crates/UPSTREAM.md).
- For UI changes, read [UI engineering](docs/ui-engineering.md) for popup,
  motion, accessibility, form/Vim, performance and localization requirements.

Packaged Dev and Prod OAuth use compiled Auth origins and a one-attempt
loopback listener shared with mobile in `crates/maple-work-auth`. Unpackaged desktop builds retain the
provider callback paste flow. Keep the listener bound to `127.0.0.1` through
completion, close it on cancellation/deadline/view disposal, and redeem the
original SDK prepared handle only once. Publish through the existing backend
account authority. Never log callback queries or grants. Update profile metadata
and release verification together when changing the compiled Auth destination.

## Remote computers

Ship task operations for local and paired computers in the same change.
Test both sides. For a new remote method, add its capability check and a
translated refusal for older hosts. Desktop preferences, browser and credential
flows, and host administration stay local. Before changing a task operation, follow
[adding task features](docs/remote-access.md#adding-task-features).

## Build, test, run

Run commands from `apps/maple-agent` through `nix develop --no-update-lock-file`.
Use `just build` for debug, `just headless` for ACP and proxy only, and
`just release` here for optimized builds and performance checks. The root
release recipe stages all changes, commits and tags. Run `just ci` before
committing. The hook runs `just ci-lint` and `just ci-test`, plus `just ci-extra`
with `MAPLE_HOOK_FULL=1`. Keep warning denial in workspace, SDK and proxy manifests.

Use `just` or the component shell to share Cargo intermediates across worktrees.
Preserve `CARGO_BUILD_BUILD_DIR`. Leave `CARGO_TARGET_DIR` and
`MAPLE_DISABLE_SHARED_CARGO_BUILD_DIR` alone unless asked. Use `just clean-local`
for cleanup. Raw `cargo clean` can erase the shared cache.

[Check host ownership](README.md#check-host-ownership) before `just run`.
For metadata or to join a host, use the exact binary directly. If ownership
is unclear, use a [fresh profile](README.md#launch-with-a-temporary-profile).
Keep managed XDG roots, bundle identity and proxy reservation. Run only
one proxy on the port. Stop only processes you own.

## Local store

- Only the authoritative host and its bounded read-only integrity-check child
  open production stores. Desktop and ACP use host APIs. Keep raw SQLite
  handles inside `crates/maple-agent/src/store/`.
- Never hold a read transaction across an await, IPC write or UI frame.
  Use `BEGIN IMMEDIATE` for writes and Durable commits for authoritative data.
- Append migrations and preserve released schema steps. Keep the
  [versioned `CHECK` catalog](docs/local-store-encryption.md#integrity-checks-and-versioned-predicates)
  in sync with schema changes. Bump `TIMELINE_FORMAT` when item builders
  change and test plain/keyed parity.
- Use only the fresh `store-v1/`. Never import, use as fallback or clean up
  previous app data. General Markdown instruction resources are the exception.
  See [local storage](docs/local-store.md) for backup rules.

## Logs and freezes

Look under [the profile's data root](README.md#file-locations) at
`store-v1/logs/maple-agent.log`. Logs include panics and also go to stderr
(`info` by default, `RUST_LOG=debug` for more). Host hardening may refuse
debugger attachment. `MAPLE_ALLOW_DEBUG_ATTACH=1` bypasses it only for a debug
build started deliberately for local diagnosis.

For a hang, verify the PID and executable first. Capture all threads locally
and keep dumps private. Use Xcode’s LLDB on macOS or a separately installed
GDB on Linux.

```sh
# macOS
xcrun lldb --batch -p "${pid:?}" -o 'thread backtrace all' -o 'process detach'
# Linux
gdb -batch -p "${pid:?}" -ex 'thread apply all bt' -ex detach
```

The default release build strips symbols. Use `just release-debug` for line tables.
