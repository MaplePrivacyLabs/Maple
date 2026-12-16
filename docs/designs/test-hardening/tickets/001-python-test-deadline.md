---
id: "001"
status: planned
depends_on: []
blockers: []
os: any
workload: heavy
---

# 001 — Python tool tests tolerate a loaded machine

## Outcome

`agent::tools::python::tests` stops timing out on the bundled-Python ready
handshake on a busy machine. The app's 10-second startup deadline doesn't
change.

## Scope

Included: the test-only runtime config in
`apps/maple-agent/crates/maple-agent/src/agent/tools/python.rs`, and the
`waiting_call` admission wait in the same test module.

Out of scope: `maple_code_mode::Config::default()` and its 10-second
`startup_timeout`, the app's `PythonWorkers::bundled` path, any user-facing
setting or environment variable, and the `maple-code-mode` crate's own tests.

## Dependencies and decisions

None. Applies [D-001](../decisions.md#d-001--test-only-python-startup-deadline):
test-only, 60 seconds.

## Implementation plan

1. Let `PythonWorkers::with_bundle` take a `maple_code_mode::Config`, or add an
   equivalent private seam. `bundled` passes `Config::default()`.
2. Have the `#[cfg(test)]` `PythonWorkers::new` pass
   `Config { startup_timeout: Duration::from_secs(60), ..Config::default() }`,
   with the 60 seconds in one named test constant and a short comment on why.
3. Raise the 10-second `tokio::time::timeout` in the test helper `waiting_call`
   to the same constant, since admission includes worker startup.

## Acceptance criteria

- [ ] The only non-test caller of `with_bundle`, `PythonWorkers::bundled`,
      still builds its runtime from `Config::default()`. Check with
      `git diff` and `rg -n 'with_bundle|Config' apps/maple-agent/crates/maple-agent/src/agent/tools/python.rs`.
- [ ] `PythonWorkers::new` (test-only) and `waiting_call` both use one named
      60-second constant.
- [ ] No new public API, setting, or environment variable.
- [ ] `agent::tools::python::tests` passes.
- [ ] Formatter and clippy clean for `maple-agent`, one concern per commit.

## Validation plan

From `apps/maple-agent`, in its Nix shell, after `just python-prepare`:

```sh
cargo test -p maple-agent --no-run --timings agent::tools::python::tests
cargo test -p maple-agent agent::tools::python::tests
```

Then `cargo fmt --all -- --check` and
`cargo clippy -p maple-agent --all-targets --locked -- -D warnings`, or the
full `just ci-lint` (the `agent-lint` lane) from `apps/maple-agent`. Use the
MDE workspace's Maple worktree; no services are needed.
