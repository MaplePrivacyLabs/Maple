---
name: release-maple
description: Prepare, publish or verify Maple Research (Chat) releases, signed artifacts, updater and store handoffs. Excludes Work.
---

# Release Maple Research

For Maple Work (`apps/maple-agent`), use
[Agent updates](../../../apps/maple-agent/docs/updates.md) instead of this
Chat/GitHub Release procedure. Work releases are workflow dispatches that
publish signed update feeds, with a required `updates-production` approval.

Treat every release step as a production action. Do not use this workflow for
routine validation. Before a write, state the exact repository, version, tag,
commit, external effect, and authority provided by the user.

## Check authority and effects

Read [triggers and downstream effects](references/triggers.md) before any
release write. Eligible master pushes can sign packages and upload to
TestFlight. GitHub Release creation starts release builds, then separate
updater, Pages and proxy workflows. Keep Research's GitHub latest identity.
Never create a separate proxy release or tag. Store actions are independent.

Before creating a new release, verify that `repo.meta.json` identifies
`MaplePrivacyLabs/Maple` as the canonical repository. Normal releases generate
canonical asset URLs; preserve the legacy updater fallback compiled into
installed clients. Do not republish old-owner metadata to repair a current
release: follow the updater publisher's exact-tag verification and recovery path.

## Prepare the version

1. Prepare the bump on a clean focused branch based on current `origin/master`;
   do not switch another worktree to `master` or force its owning worktree off
   that branch. Compare the checked-in version with the latest release:

   ```bash
   git fetch origin master
   git merge-base --is-ancestor origin/master HEAD
   current_version="$(nix develop --no-update-lock-file .#ci -c just get-version | tail -n 1)"
   released_version="$(gh api repos/MaplePrivacyLabs/Maple/releases/latest --jq '.tag_name | ltrimstr("v")')"
   printf 'current=%s released=%s\n' "$current_version" "$released_version"
   ```

2. Compare as semantic versions. If the checked-in version trails the
   published release, stop and reconcile the source. Keep a newer pending
   version unless the user explicitly replaces it. If versions match, use
   the requested version or bump level. Choose patch only when delegated
   the choice. The target must be newer than the published release.
3. **If the target already matches the pending version, skip all bump helpers
   and the bump PR.** Even updating to the same version increments Android's
   version code. Continue at step 6.
4. Otherwise use exactly one helper on the focused branch. For an explicit
   target, substitute the approved version below. For a delegated increment,
   replace `update-version X.Y.Z` with `bump-patch`, `bump-minor` or
   `bump-major` as chosen above.

   ```bash
   nix develop --no-update-lock-file .#ci -c just update-version X.Y.Z
   ```

5. Review all manifest, Apple project, Android version-code, and
   `apps/maple-research/frontend/src-tauri/Cargo.lock` changes. Run the applicable Maple validation
   gates and submit the isolated bump through normal review when authorized.
   Do not use root `just release VERSION`. It stages all changes, commits and
   tags locally. Work's component `just release` is a local build.
6. Use a clean, authorized release checkout on current `master` after any
   bump merges. If another checkout owns the branch, use an isolated clone
   or the owner's release procedure. Never switch or pull in someone else's
   checkout. Wait for required evidence and run preflight on exact master.

## Run preflight

Run the bundled fail-closed preflight from the repository root:

```bash
preflight="$(.agents/skills/release-maple/scripts/preflight.sh)" || exit 1
printf '%s\n' "$preflight" | jq .
tag="$(printf '%s' "$preflight" | jq -r .tag)"
previous_tag="$(printf '%s' "$preflight" | jq -r .previous_tag)"
head_sha="$(printf '%s' "$preflight" | jq -r .head_sha)"
```

The script requires a clean current `master`, exact manifest version parity, a
newer version and unused tag, and successful executed master CI jobs.
CodeQL must not be red: the newest finished CodeQL run (master push, nightly or
manual) on the release commit or an ancestor must have succeeded. A scan still
running does not block the release. If the newest finished scan failed, fix it
or re-run CodeQL from master before preflight. Other workflows still require
master-push evidence. Research test/build evidence may
come from an ancestor only when the complete Git tree diff contains exclusively
paths accepted by [`unrelated_path`](scripts/ci_evidence.py). Even a
component README may invalidate reuse. Unknown paths and changes to Research, SDK, proxy, shared scripts,
workflows, or Nix require fresh evidence. Skipped builds never count as build
proof; the helper searches a bounded workflow history and rejects newer failures,
pending runs, missing jobs, changed inputs, and non-ancestors. The returned
`ci_evidence` records each actual run, tested SHA, and whether it was reused.
Preflight also rechecks master after collecting evidence. Stop on any failure; correct it through the normal reviewed process.
Never overwrite or move a release tag.

Review the [SDK consumer version policy](../../../docs/sdk-publishing.md#consumer-version-policy)
for the clients being released. Confirm the frontend's manifest/lockfile still
link the in-tree SDK and record each Rust consumer's resolved version/source using
the policy's `cargo metadata --locked` command. Clients ship in-tree SDK source, so
record the exact monorepo commit; this adds no release gate and does not call for
publishing the SDK first.
Publishing changed SDK source requires a new registry version; neither an app
release nor an in-tree edit replaces an already published package.

Bundled PCR roots are a local fast path: on a miss, the SDK verifies the signed
history for the selected environment. Newly signed approvals can therefore
support a new EIF without a client bundle refresh. Refreshing bundles can avoid
that fetch and improve compatibility when fetching is unavailable; it is not
another signing or enclave authorization step. Keep the canonical and legacy
signed histories intact under the
[PCR compatibility procedure](../../../services/opensecret/docs/pcr-compatibility.md).
Check the SDK bundled by each app as well as app-provided roots. Pruning
app roots does not revoke approvals in signed history.

When preparing an enclave trust or PCR rotation change, review both browser
consumers' embedded fallbacks against the approved development and production
histories: `apps/maple-research/frontend/src/config/openSecretClientConfig.ts`
and `apps/maple-auth/src/config/openSecretClientConfig.ts`. Assess each affected
app's combined app-provided and bundled SDK coverage when signed-history fetching
is unavailable, preserving development/production separation. Record whether
the intended measurements are covered locally or rely on signed-history fetching;
refresh only for the intended offline compatibility target. Record affected
artifacts and any pending rollout
in the handoff. Auth owns a separate SDK pin and publisher: refreshing Research
does not update Auth, and an Auth publication remains a separately authorized
operation under [the Pages guide](../../../docs/pages-deployments.md#independent-auth-site).
This is a compatibility review of each consumer, not a requirement to keep their
lists byte-identical or release them together.

Record the proxy version and inspect its own runtime inputs since `previous_tag`:

```bash
proxy_version="$(sed -n 's/^version = "\([^"]*\)"/\1/p' proxy/Cargo.toml | head -n 1)"
git diff --name-only "$previous_tag".."$head_sha" -- proxy
printf 'proxy_version=%s\n' "$proxy_version"
```

Inspect the proxy's manifest and lockfile at both revisions. Include changes
under `sdk/rust` in its runtime comparison when either revision uses that local
SDK. With registry dependencies at both revisions, compare the selected SDK
versions/checksums in `proxy/Cargo.lock`; unrelated `sdk/rust` edits are not
proxy runtime changes. The embedding app's SDK selection is separate from the
standalone proxy's lockfile.

If consumed runtime inputs changed without a proxy version change, stop and
make the version decision explicit before publishing. A normal Maple Release
always builds the checked-in proxy version, but that does not implicitly
authorize a crates.io or GHCR publish.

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
A pending `updates-production` reviewer, a paused Pages publisher and a
failed build require different responses. Never rerun the core release to
repair a downstream publisher.

For an explicitly requested [store or billing handoff](references/store-handoff.md),
verify the source, exact signed artifact, build number, destination and
rollout scope. Use existing authority only for the specified actions. Ask
before additional uploads, submissions, gate changes or rollout decisions.

## Report

Report the Maple version, proxy version, tag, exact commit, release URL, main
workflow URL and attempt count, application and four-proxy-archive verification
results, any required-workflow retry and supporting evidence, authorized
store/API actions, and every boundary that remains unverified. State crates.io
and GHCR status separately. Separate repository release completion from store distribution and
live application availability.
