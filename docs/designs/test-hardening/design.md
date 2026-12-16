# Test hardening after the v3 session handshake

Two test-infrastructure gaps showed up while building the v3 session handshake
(#1791, #1821). The bundled-Python tool tests in `maple-agent` time out under
load, and the OpenSecret recovery smoke can break without anyone noticing,
because it never runs in CI. This feature fixes both without changing app or
server behavior.

Status: accepted direction, 2026-12-16.

## The problem

**Python tool tests flake under load.** `agent::tools::python::tests` in
`apps/maple-agent/crates/maple-agent/src/agent/tools/python.rs` timed out
waiting for the bundled-Python ready handshake in two separate lane runs. The
same tests pass 9/9 when run alone. The deadline is
`maple_code_mode::Config::default().startup_timeout`, 10 seconds
(`apps/maple-agent/crates/maple-code-mode/src/lib.rs`). A machine busy
compiling and running other suites can take longer than that to spawn CPython.
The app uses the same 10 seconds, and as far as we know no user has ever hit
it, so the problem is the loaded test machine.

**The recovery smoke has no CI lane.** `recovery_smoke::encrypted_account_flow`
in `services/opensecret` is `#[ignore]` and only runs when someone invokes
`services/opensecret/scripts/test-recovery-flow.sh` by hand. #1552 made the
server uppercase reset codes before computing the MAC. The smoke still planted
a lowercase UUID code, so it failed from #1552 until #1825 fixed it with
`generate_alphanumeric_code()`. Nobody noticed in between.

## What using it looks like

A developer runs the `maple-agent` tests on a loaded machine and the Python
tool tests wait long enough for CPython to start. A real hang still fails, just
later.

A pull request that touches OpenSecret's Rust code gets a new lane,
`os-recovery-smoke`, next to `os-rust`. Locally, `just lane os-recovery-smoke`
runs the same thing. If a change like #1552 breaks recovery again, that PR goes
red.

## Boundaries and trust

This feature changes tests and CI only. The production Python startup deadline
stays at 10 seconds, and OpenSecret's recovery behavior doesn't change.

The inputs are our own test code, CI configuration, and the in-tree OpenSecret
backend. They're all trusted. The lane runs on our CI runners with mock
attestation and a throwaway Postgres cluster. It uses no secrets, sends no
email, and talks to no provider. A reviewer shouldn't ask for secret-scanning,
network sandboxing, or adversarial-input hardening of the smoke. The script
already has its own cleanup and leak checks, and they're out of scope here.

Left out on purpose:

- The flaky Research test
  (`SessionsSettings.test.tsx`, "prefers server-computed is_active…"). It's a
  synchronous pure-function test that timed out once, so the Bun process must
  have stalled. There's nothing in the test to fix. We'll watch for repeats.
- Maple's "Trust this project?" prompt stalling delegated agents. It will be
  designed separately because it touches Maple, Maple Dev Env, and Capstan.

## Current behavior

- `PythonWorkers::with_bundle` builds `Runtime::new(Default::default())`. The
  app reaches it through `PythonWorkers::bundled` (`agent/runtime.rs`), and the
  tests reach it through the `#[cfg(test)]` `PythonWorkers::new(fixture())`.
  The worker breaks with "Bundled Python did not complete its ready handshake
  before the startup deadline" (`maple-code-mode/src/worker.rs`) when
  `startup_timeout` passes before the handshake.
- The tests' `waiting_call` helper also waits a fixed 10 seconds for the cell
  to be admitted, and that wait includes the same startup. Under load it can
  fail with "the waiting cell was not admitted" for the same reason.
- `test-recovery-flow.sh` with no arguments re-execs itself inside
  `nix develop '.?submodules=1'` with `OPENSECRET_DEV_POSTGRES=0`. It builds,
  initializes a private Postgres under `$TMPDIR`, migrates it, starts a
  loopback backend, runs the ignored test, and removes its state on success.
  The `--in-shell` form skips the re-exec.
- OpenSecret lanes in `scripts/ci/lanes.py` are selected through
  `opensecret_change_detection.py` outputs. `os-rust` uses the `rust` output
  and the `#ci` dev shell (`OPENSECRET_SHELL`).

## The approach

### Python tests get their own deadline

The test constructor `PythonWorkers::new` builds its runtime with a longer
`startup_timeout`, 60 seconds, and otherwise takes `Config::default()`. The
`waiting_call` admission wait goes up to match. The app's `bundled` path keeps
`Config::default()`.

That's a small refactor so `with_bundle` takes a `Config`, or an equivalent
seam. Whichever seam the worker picks, it shouldn't add a public or
user-reachable knob.

### A recovery smoke lane

Add `os-recovery-smoke` to `scripts/ci/lanes.py`. It's selected by the same
`rust` output as `os-rust`, uses the OpenSecret `#ci` shell, sets
`OPENSECRET_ENV`, and runs the script with `--in-shell` so it doesn't nest a
second `nix develop`. It follows `os-rust` for submodules, timeout, and Cargo
caching. If `lanes.py` lets two lanes share a cache key safely, it reuses
`os-rust`'s cache; otherwise it gets its own key. Anything `lanes.py` needs for
a new lane, such as contract tests in `scripts/ci/test_contracts.py` or
`test_plan.py`, gets updated with it.

A separate lane keeps the failure obvious ("recovery smoke failed", not a line
deep in `os-rust`) and runs in parallel with `os-rust`.

## Tradeoffs

- A 60-second test deadline means a genuinely hung Python startup fails 50
  seconds later in tests. That's worth it to stop the flakes. See
  [D-001](decisions.md#d-001--test-only-python-startup-deadline).
- The smoke lane adds a full OpenSecret build and one end-to-end test to every
  PR that touches OpenSecret Rust code. We accept that runner time to catch
  regressions like #1552 on the PR that causes them. See
  [D-002](decisions.md#d-002--recovery-smoke-runs-as-its-own-ci-lane).

## Open questions

None blocking. If the lane proves too slow, a later change can narrow its
selector to the auth and recovery paths.

## Retirement

This feature leaves no lasting design. Hamster removes the whole
`docs/designs/test-hardening/` directory, including this design and the
decision log, in the last commit before the PR. The lasting record is the
code, the `os-recovery-smoke` lane, and the PR description.

## Supporting documents

- [Decision log](decisions.md)
- `scripts/ci/lanes.py` module docstring, which covers lane selection
- `services/opensecret/scripts/test-recovery-flow.sh --help`
