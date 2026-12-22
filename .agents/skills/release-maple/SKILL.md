---
name: release-maple
description: Prepare, publish or verify Maple Research (Chat) releases, signed artifacts, updater and store handoffs. Excludes Work.
---

# Release Maple Research

For Work releases use [Work updates](../../../apps/maple-agent/docs/updates.md).
Treat Research releases as production actions. Before writing, state the
repository, version, tag, commit, effect and user authorization.

## Check authority and effects

Read [release triggers](references/triggers.md). Eligible master pushes can
sign builds and upload to TestFlight. A GitHub Release starts builds followed
by separate updater, Pages and proxy publishers. Keep Research as the latest
GitHub Release. Never create a proxy release or tag.

Under [release authority](../../../AGENTS.md#release-authority), a request to
release a specific Research version includes its verified `updates-production`
and enabled `pages-production` approvals and opening the next patch PR. Merges,
other approvals, retries, store actions and rollbacks need separate authority.
Verification alone authorizes no writes.

Use canonical asset URLs and preserve the updater fallback in installed
clients. For recovery use the publisher's exact-tag checks. Keep old-owner
metadata retired.

## Prepare the version

1. Compare a clean checkout at current `origin/master` with the latest
   release. Inspect pending Research version changes in open PRs.

   ```bash
   set -euo pipefail
   git fetch origin master
   test "$(git rev-parse HEAD)" = "$(git rev-parse origin/master)" || exit 1
   gh api --paginate 'repos/MaplePrivacyLabs/Maple/pulls?base=master&state=open' \
     --jq '.[] | [.number, .title, .head.ref] | @tsv'
   current_version="$(nix develop --no-update-lock-file .#ci -c just get-version | tail -n 1)"
   released_version="$(gh api repos/MaplePrivacyLabs/Maple/releases/latest --jq '.tag_name | ltrimstr("v")')"
   printf 'current=%s released=%s\n' "$current_version" "$released_version"
   ```

2. Compare as semantic versions. If the checked-in version trails the
   published release, stop and reconcile the source. Preserve a newer pending
   version unless explicitly superseded. If its bump PR is still open, follow
   that PR through review instead of creating a duplicate. When versions
   match, use the requested version or increment. Choose patch if delegated.
   The release target must be newer than the published version.
3. **If the target already matches the pending version, skip all bump helpers
   and the bump PR.** Even updating to the same version increments Android's
   version code. Continue at step 6.
4. Otherwise use exactly one helper on a fresh focused branch. For an explicit
   target, substitute the approved version below. For a delegated increment,
   replace `update-version X.Y.Z` with `bump-patch`, `bump-minor` or
   `bump-major` as chosen above.

   ```bash
   nix develop --no-update-lock-file .#ci -c just update-version X.Y.Z
   ```

5. Review all manifest, Apple project, Android version-code, and
   `apps/maple-research/frontend/src-tauri/Cargo.lock` changes. Run applicable
   validation, then submit the isolated bump for review when authorized.
   Do not use root `just release VERSION`. It stages all changes, commits and
   tags locally. Work's component `just release` is a local build.
6. Use a clean, authorized release checkout on current `master` after any
   bump merges. If another checkout owns the branch, use an isolated clone
   or the owner's release procedure. Never switch or pull in someone else's
   checkout. Wait for required evidence and run preflight on exact master.

## Run preflight

Check the asset URL owner separately from the preflight's remote check.
Run both from the repository root.

```bash
jq -e '.github.owner == "MaplePrivacyLabs" and .github.repository == "Maple"' \
  repo.meta.json >/dev/null || exit 1
preflight="$(.agents/skills/release-maple/scripts/preflight.sh)" || exit 1
printf '%s\n' "$preflight" | jq .
tag="$(printf '%s' "$preflight" | jq -r .tag)"
previous_tag="$(printf '%s' "$preflight" | jq -r .previous_tag)"
head_sha="$(printf '%s' "$preflight" | jq -r .head_sha)"
```

Preflight needs clean current `master`, matching manifests, a newer version,
an unused tag and successful CI. It rechecks master after collecting evidence.
Stop on failure. Never move or overwrite a release tag.

- **CodeQL.** The latest finished scan on master or an ancestor must pass.
  Push, nightly and manual scans qualify. An unfinished scan does not block.
  Resolve failures before preflight.
- **Other workflows.** Check `ci_evidence` for executed master-push jobs,
  tested SHAs and reuse. Skipped jobs provide no evidence. Reusing an
  ancestor requires the entire tree diff to pass
  [`unrelated_path`](scripts/ci_evidence.py). Even a component README can
  invalidate evidence without triggering fresh builds.
- **Missing evidence.** Check the named run and diff its SHA against master.
  A dispatch or a rerun of an incompatible SHA cannot fill the gap.
  [Tell the release owner](../change-maple-ci/references/debugging.md#release-adjacent-signals)
  which jobs are missing. Coordinate the next reviewed Research change
  that triggers them, then rerun preflight on the new master and recheck
  release scope. Never repeat a version bump to generate evidence.

Review the [SDK consumer version policy](../../../docs/sdk-publishing.md#consumer-version-policy)
for the clients being released. Confirm the frontend's manifest/lockfile still
link the in-tree SDK and record each Rust consumer's resolved version/source using
the policy's `cargo metadata --locked` command. Clients ship in-tree SDK source, so
record the exact monorepo commit; this adds no release gate and does not call for
publishing the SDK first.
Publishing changed SDK source requires a new registry version; neither an app
release nor an in-tree edit replaces an already published package.

For trust changes, follow the [SDK and browser fallback review](../../../docs/sdk-publishing.md#rolling-an-sdk-fix-out-to-clients)
for Research and Auth separately. Record which measurements rely on signed
history, which work offline and any pending rollout. Changing bundled roots
does not grant or revoke approvals. Preserve the
[signed histories](../../../services/opensecret/docs/pcr-compatibility.md).
[Auth publication](../../../docs/pages-deployments.md#independent-auth-site)
requires separate authority.

Record the proxy version and inspect its own runtime inputs since `previous_tag`:

```bash
proxy_version="$(sed -n 's/^version = "\([^"]*\)"/\1/p' proxy/Cargo.toml | head -n 1)"
git diff --name-only "$previous_tag".."$head_sha" -- proxy sdk/rust
printf 'proxy_version=%s\n' "$proxy_version"
```

Inspect both revisions of `proxy/Cargo.toml` and `proxy/Cargo.lock`.
Use the publisher's [runtime comparison](../../../scripts/ci/proxy_runtime_diff.py)
to distinguish container inputs from docs and tests. It includes Rust SDK
runtime inputs when either standalone lockfile uses the in-tree SDK. Desktop
hosts currently use the same source with separate lockfiles.

If runtime inputs changed without a proxy version change, stop and resolve
the version before releasing. Confirm authority for the automatic GHCR
publisher and possible crates.io dispatch. Crate approval is separate.

Preview GitHub's generated notes:

```bash
gh api --method POST repos/MaplePrivacyLabs/Maple/releases/generate-notes \
  -f tag_name="$tag" \
  -f target_commitish="$head_sha" \
  -f previous_tag_name="$previous_tag" | jq -r '.name, .body'
```

Confirm the notes span the intended changes and recheck that `head_sha` is
still `origin/master`. GitHub's generated body is changelog input, not a
complete public release description. Draft a concise user-facing summary and
highlights from the exact release diff, place them above the generated notes,
and review the complete Markdown in a temporary `notes_file`. Do not publish a
PR-list-only description when the release has meaningful product changes.
Present the tag, commit, previous tag, and final notes to the user before
creating the release unless the current request already gives unambiguous
authority for that exact release.

## Publish once

Create the GitHub Release exactly once. This creates the tag in the same flow:

```bash
gh release create "$tag" \
  --repo MaplePrivacyLabs/Maple \
  --target "$head_sha" \
  --title "$tag" \
  --notes-file "$notes_file"
```

Do not create or push a local tag first. Record the release URL and confirm the
release and workflow resolve to `head_sha`.

## Monitor and verify

Follow [publication and verification](references/publication.md) through
the exact Release run, downloaded artifacts, signatures, proxy archives,
updater bytes and installer redirects. Record GHCR and crates.io separately.
Approve only the [matching production jobs](references/publication.md#approve-research-publication).
Never rerun the core release to repair a downstream publisher.

For an explicitly requested [store or billing handoff](references/store-handoff.md),
verify the source, exact signed artifact, build number, destination and
rollout scope. Use existing authority only for the specified actions. Ask
before additional uploads, submissions, gate changes or rollout decisions.

## Open the next patch PR

For a release request, once the release, live updater and enabled Pages
publication are verified, open one version-only PR for the next Research
patch. Paused Pages can stay paused. Repeat [step 1](#prepare-the-version)
on fresh `origin/master`. If the release changed, stop. If a newer version
is committed or proposed, report it and skip the bump.

Only when the version on master still equals the release, use a fresh
branch and run `just bump-patch` once in the root `.#ci` shell. Review and
validate as in step 5. Recheck master and pending PRs before opening yours.
Leave it unmerged.

If `maple-proxy` runtime inputs changed and a proxy bump was not yet merged
ahead of the next release, also open a separate `maple-proxy` patch bump PR
updating `proxy/Cargo.toml`, `proxy/Cargo.lock`, `proxy/README.md`,
`apps/maple-agent/Cargo.lock`, and `apps/maple-research/frontend/src-tauri/Cargo.lock`
(verifying `cargo metadata --locked` in all three workspaces) so the next
Research release does not block on `scripts/ci/proxy_runtime_diff.py`.

## Report

Report the Maple version, proxy version, tag, exact commit, release URL, main
workflow URL and attempt count, application and four-proxy-archive verification
results, any required-workflow retry and supporting evidence, authorized
store/API actions and unverified boundaries. Include the next patch PR or
why it was skipped. Report crates.io, GHCR, store distribution and live
application availability separately.
