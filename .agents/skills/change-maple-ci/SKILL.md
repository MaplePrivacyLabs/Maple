---
name: change-maple-ci
description: Change, select, trigger or debug Maple CI lanes, labels, runners, caches, hooks and workflow checks.
---

# Change Maple CI

Load this skill before you edit `.github/`, `scripts/ci/`, `.githooks/` or
the root flake checks, or when a PR needs a CI result it does not get by
default. [CI](../../../docs/ci.md) is the human reference;
[repository workflows](../../../docs/repository-workflows.md) owns caches,
contracts and the signed builds. Code beats any list here:
`scripts/ci/lanes.py` is the source of truth for lanes, paths, labels,
events, runners and timeouts. Ask the planner instead of guessing:

```sh
python3 scripts/ci/plan.py explain --base origin/master --head HEAD
```

## Hard rules

1. **Keep every PR's `ci-ok` well under 10 minutes.** Path-select a lane on
   PRs only if its warm runs take about 8 minutes or less; slower work runs by
   label, nightly, or as master's real builds. `research-ios`,
   `research-android` and `os-eif` are owner-accepted exceptions, the only PR
   proof for their inputs. Why: slow lanes crept back one selector at a time.
2. **Keep master deployable.** Merge only with `ci-ok` green; when master goes
   red, fix forward or revert first. Why: master pushes start signed builds
   and feed the next release.
3. **Add checks only as lanes in `lanes.py`, each with a `test_plan.py`
   case.** Never add `paths:` to `ci.yml`, a new PR workflow, another required
   check, or a bespoke guard script. Why: one table drives CI, the hook and
   `just lane`, and `ci-ok` must report on every PR.
4. **Never put `[skip ci]` or similar in a commit message or PR title.** Why:
   master plans each push from the previous commit, so a skipped commit is
   never checked.
5. **Never cancel master runs or expand PR cache writes.** A cancelled
   master commit goes unverified. PR authors can change the workflow.
   The [EIF exceptions](references/design.md#pull-requests-never-save-caches)
   allow branch-scoped Actions caches and same-repository FlakeHub writes.
6. **A lane saves only into its own runner vendor's cache store, and `ci.yml`
   never writes a key a release restores.** Why: Blacksmith and GitHub cannot
   read each other's caches, and releases restore their keys by prefix.
7. **A failing `test_contracts.py` or `test_workflow_policy.py` means your
   change is wrong.** Never edit release or publisher workflows,
   `ci_evidence.py`, signing environments, `pcr*.json`,
   `opensecret_change_detection.py` or the tests' allowlists to pass. Why:
   releases, update feeds and EIF approvals trust those seams.
8. **Never rename `agent-desktop-build.yml`, `ios-dev-testflight.yml`, or a
   workflow, job or artifact a publisher or the release preflight looks up.**
   Why: run numbers are build numbers; consumers find producers by name.
9. **Never push to `master`, or dispatch or re-run a signing or publishing
   workflow, to try a CI change.** Why: a master push can sign builds and
   upload to TestFlight. Re-running `ci.yml` is fine.
10. **Keep fat LTO for Agent release builds; do not propose thin LTO.** Why:
    the owner chose smaller downloads over a faster master build.
11. **Treat OpenSecret CI as reproducible TEE infrastructure.** Keep every
    FlakeHub EIF builder on one runner class, `os-eif` on same-repository PRs
    to `master`, and OIDC and FlakeHub away from new jobs. Why: PCR
    reproducibility depends on identical, trusted builders.
12. **Test behaviour, or a contract another file consumes.** Assert parsed
    structure and evaluated conditions; never grep prose or comments, and
    never hand-copy lists of names. Why: text tests break on harmless edits.
13. **Do not add process:** no approval steps, required checks or safety
    switches unless the owner asks. Why: a small team wants fast iteration,
    and master's push run plus fixing forward is the backstop.

The reasons in full are in [design](references/design.md).

## Select and trigger checks

Use [CI](../../../docs/ci.md#how-lanes-are-chosen) for event selection, fallback
rules and [labels](../../../docs/ci.md#labels). Inspect `plan` for the actual
selection, then `ci-ok` for the verdict, including [quarantine](../../../docs/ci.md#quarantine).
A green PR does not cover independent workflows or the nightly suites.

Test assumptions against the planner, one path at a time. A top-level guide
can be inert while SDK documentation selects integration tests, a skill
script selects `repo` or a bundled skill selects Work builds.

```sh
for file in AGENTS.md sdk/rust/README.md .agents/skills/release-maple/scripts/ci_evidence.py; do
  printf '%s\n' "$file" | python3 scripts/ci/plan.py explain
done
```

Add a label before the next push or **Re-run all jobs** on a finished PR run.
Labels alone start nothing. **Re-run failed jobs** keeps the earlier plan,
labels and quarantine. Check the new plan before relying on auto-merge.
Remove costly labels after obtaining the evidence.

### Dispatch `ci.yml`

```sh
gh workflow run ci.yml --ref <branch> -f lanes=agent-full-windows,deps-sdk
```

- `lanes` takes comma-separated ids; `all` (the default) runs every dispatch
  lane. So does any id that is not a dispatch lane, a typo or `os-eif`
  included: the plan falls back instead of failing. Check ids in `lanes.py`.
- Dispatch runs never save caches. Their `ci-ok` lands on the branch's head
  commit and may count as an open PR's required check, so never dispatch on
  a branch with an open PR; use labels.

### Master-only builds

Signed builds never run on PRs; never push to `master` to get one.
`agent-desktop-build.yml` builds Agent Prod packages on pushes that change
Agent inputs (`plan.py only agent-desktop`) and Dev packages nightly. For Dev
packages, download the newest nightly run's `maple-agent-dev-*` artifacts
(kept 30 days). With the owner's go,
`gh workflow run agent-desktop-build.yml --ref master` builds and signs Dev
and Prod now; `-f release=true` builds Prod and publishes it as the next
Agent update ([releasing](../../../apps/maple-agent/docs/updates.md#releasing)). Research signed builds
follow `scripts/ci/change_detection.py`. These belong to the release process
([boundary](#production-boundary)).

## Change CI

[Changing CI](references/changing-ci.md) has the field reference, special
jobs, runners, caches and guard tests. In short:

1. Edit one `Lane(...)` in `lanes.py`. `paths` are its own inputs (the hook
   reads only these), `also` is CI-only fan-out to consumers.
2. Add a `test_plan.py` case: which paths and labels select it on a PR and on
   a push, and whether it runs nightly.
3. Prefer the `nix` and `windows` matrices. Keep the work in a script or
   `just` recipe so `just lane <id>` runs it anywhere.
4. Own or mark inert every new path. The OpenSecret selector runs every
   OpenSecret lane for a new top-level directory too.
5. Check a lane's warm duration before path-selecting it on PRs. Over about
   8 minutes, set both `pr_paths=()` and `gate=False`: with `pr_paths=()`
   alone, a CI edit still selects it on PRs. It then runs by label (default
   `ci:full`), on master pushes and nightly; `events=PR_AND_NIGHTLY` also
   drops master pushes.

- **Runners.** Blacksmith for compiles people wait on; free GitHub runners
  for light work; GitHub-hosted for the Agent's signing and attestation,
  `windows-signing`, artifact verifiers, and the Windows updater tests
  ([CI runners](../../../docs/ci.md#runners)).
- **Caches.** rust-cache, prefix `ci-v2`; only master pushes and the nightly
  run save. Never let an action save implicitly on a PR path.
- **Timeouts.** Size them for a cold run on the home runner. The 10-minute
  rule decides PR exposure; it is not a timeout.
- **Comments and docs move with behaviour.** When you change what a lane,
  label, cache or workflow does, fix every comment and doc line that describes
  it in the same PR: search for the lane, label and file names. A docs-only
  follow-up cannot fix comments in workflows and scripts without running their
  lanes, so stale ones linger.

## Validate before pushing

Run from the repository root:

```sh
python3 scripts/ci/plan.py lint                      # every file classified; ci.yml matches the table
python3 scripts/ci/plan.py explain --base origin/master --head HEAD
python3 scripts/ci/plan.py explain --event push --base "$(git merge-base origin/master HEAD)" --head HEAD
just lane <id>    # each selected lane this OS can run
just lane repo    # every root flake check, for .github, scripts/ci, flake, hook or doc edits
```

- Run `just lane repo` locally for all docs and skill edits, even if the
  planner skips it. Check [local prerequisites](references/changing-ci.md#run-lanes-locally)
  first. Leave `os-sdk-e2e` to isolated CI unless you own a disposable database
  and both fixed ports.
- `explain` also reads paths from stdin. It ignores labels and quarantine,
  has no schedule or dispatch event, and lists `os-eif` for any EIF input
  without the same-repository and base-`master` checks.
- `lint` also reads untracked, unignored files: a stray scratch file is an
  unclassified path. Lanes that need macOS, Windows, PostgreSQL or ARM64 are
  listed in [changing CI](references/changing-ci.md#run-lanes-locally).

## Debug a red or slow run

Read `plan`'s summary first, then `ci-ok`'s error, which names the failing
job (for `nix` or `windows`, open the row named after the lane).
[Debugging](references/debugging.md) has the signatures and fail-over steps.

| Symptom | Response |
| --- | --- |
| `plan` failed on a PR | Usually a label read failure: **Re-run all jobs**. A `CI_QUARANTINE` typo fails every run until the variable is fixed |
| Many more lanes than expected | Unclassified path or unusable diff. Classify the path in `lanes.py` |
| The lane you edited did not run | CI edits select gate lanes only. Add its label, then **Re-run all jobs** |
| A lane slower than usual, or queued | Cold cache or a runner pool burst; see [slow runs](references/debugging.md#slow-runs). Do not cut the timeout |
| `repo` fails a policy or contract test | Your change broke a rule or seam. Read the failing assertion and fix the change |
| Any other unexplained failure | Re-run the failed job once (infrastructure faults are common). A repeat is real: fix it |

## Production boundary

CI decides whether a change is safe to merge; it never releases, signs,
publishes or deploys. That work belongs to the release owner and the guides
below, and each step needs the owner's explicit go.

- Check `unrelated_path` in the release skill's `scripts/ci_evidence.py`
  before reusing Research evidence. Changes outside its narrow allowlist
  require fresh evidence. Keep them out of the interval between a bump and
  its release and alert the release owner.
- Review master build selectors separately from the PR plan and Research
  evidence reuse. A nested README or bundled skill can start a signed build.
  Check `scripts/ci/change_detection.py` and `plan.py only agent-desktop`.
- CodeQL is outside `ci-ok`; the release preflight needs its newest finished
  scan to be green.
- An `agent-desktop-build.yml` dispatch or re-run, a signed build or any
  publisher is a production action. Ask the release owner before running one.

Read [`$release-maple`](../release-maple/SKILL.md),
[contracts](../../../docs/repository-workflows.md#contracts),
[signing environments](../../../docs/app-signing-environments.md),
[Pages](../../../docs/pages-deployments.md),
[Agent builds](../../../apps/maple-agent/docs/desktop-builds.md),
[Agent updates](../../../apps/maple-agent/docs/updates.md#releasing),
[SDK publishing](../../../docs/sdk-publishing.md#run-a-release),
[EIF CI](../../../services/opensecret/docs/nitro-deploy.md#ci-approval-checks)
and [PCR compatibility](../../../services/opensecret/docs/pcr-compatibility.md).

## References

- [Design](references/design.md): why CI has this shape.
- [Changing CI](references/changing-ci.md): lane fields, special jobs, runners, caches, the hook, guard tests.
- [Debugging](references/debugging.md): re-run semantics, failure signatures, cold caches, fail-over.
