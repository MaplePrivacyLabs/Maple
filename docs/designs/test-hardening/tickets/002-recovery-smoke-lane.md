---
id: "002"
status: planned
depends_on: []
blockers: []
os: linux
workload: heavy
---

# 002 — Recovery smoke runs in CI

## Outcome

A PR that changes OpenSecret Rust code runs
`recovery_smoke::encrypted_account_flow` in a new `os-recovery-smoke` lane,
and `just lane os-recovery-smoke` runs the same thing locally.

## Scope

Included: a new `Lane` in `scripts/ci/lanes.py`, and the CI contract and plan
tests that need to know about it.

Out of scope: changes to the smoke test itself or to
`services/opensecret/scripts/test-recovery-flow.sh` unless the lane can't run
it as is (if so, keep the change minimal and explain it in the commit), the
selector logic in `opensecret_change_detection.py`, release checklists, and
the `os-rust` lane's own command.

## Dependencies and decisions

None. Applies [D-002](../decisions.md#d-002--recovery-smoke-runs-as-its-own-ci-lane).
Read the module docstring in `scripts/ci/lanes.py` and the `Lane` fields before
adding the lane.

## Implementation plan

1. Add `Lane("os-recovery-smoke", (), opensecret="rust", ...)` next to `os-rust`:
   `flake=OPENSECRET_SHELL`, `workdir="services/opensecret"`,
   `env=OPENSECRET_ENV`, `submodules=True`, and
   `run="bash scripts/test-recovery-flow.sh --in-shell"`. The script re-execs
   into `nix develop` without `--in-shell`, and the lane is already inside the
   `#ci` shell.
2. Pick the Cargo cache the way existing lanes do. Reuse `os-rust`'s key only
   if `lanes.py` and `ci.yml` treat a shared key safely; otherwise give it its
   own key with the same `workspaces` and `cache_files`. Pick a timeout from a
   measured local run, with headroom.
3. Check that the `#ci` shell provides everything the script checks for
   (`initdb pg_ctl psql createdb diesel cargo python3 curl openssl`). If one is
   missing, say so in the results rather than switching shells silently.
4. Update `scripts/ci/test_contracts.py`, `test_plan.py`, or other tests that
   enumerate lanes, if they fail with the new lane.

## Acceptance criteria

- [ ] `python3 scripts/ci/plan.py explain` selects `os-recovery-smoke` for a
      change under `services/opensecret/src/`, the same as `os-rust`, and
      doesn't select it for an Agent-only change. Prove both with a test in
      `scripts/ci/` or the command's output.
- [ ] `just lane os-recovery-smoke` passes on Linux from a clean MDE Maple
      worktree. Record the wall time.
- [ ] The lane fails when the smoke fails. Show this once by temporarily
      breaking the test locally, for example by planting a lowercase code, and
      don't commit that.
- [ ] The CI script tests pass:
      `python3 -I -m unittest discover -s scripts/ci -p 'test_*.py'` (what
      `.githooks/repo-checks` runs).
- [ ] One concern per commit, readable to a maintainer.

## Validation plan

Run from the MDE workspace's Maple worktree on Linux:

```sh
just lane os-recovery-smoke
python3 -I -m unittest discover -s scripts/ci -p 'test_*.py'
```

The smoke builds OpenSecret and starts a private Postgres under `$TMPDIR`. It
needs no MDE services, secrets, or network beyond Nix fetches. The real CI run
on GitHub happens when Alex opens the PR, not in this ticket.
