# Research publication and verification

Follow [Research release authority](../SKILL.md#check-authority-and-effects).
Set `tag`, `head_sha` and the separate `proxy_version` from the reviewed
release. Run checks from the repository root in Bash and stop on errors.

## Monitor release CI

Select the `Release` run whose `headBranch` equals `$tag` and `headSha`
equals `$head_sha`. Set `release_run_id` to its `databaseId` before watching
or retrying it.

```bash
gh run list --repo MaplePrivacyLabs/Maple --workflow Release --event release \
  --commit "$head_sha" --limit 10 \
  --json databaseId,displayTitle,headBranch,headSha,status,conclusion,url

gh run watch "$release_run_id" \
  --repo MaplePrivacyLabs/Maple --exit-status --compact
```

Stay with every platform build, signature/canonical proof, artifact upload,
the four native proxy builds and their published-asset verification, updater
`latest.json`, aggregate verification, and verification-guide step.
Packaging success alone is not runtime smoke; inspect the workflow's actual
verification and attestation results. Record attestation generation separately
from independent verification of downloaded assets; an overall successful run
does not prove every attestation was generated or cryptographically verified.

## Approve Research publication

After `Release` succeeds, check only the production Pages flag.

```bash
pages_flag="$(gh api --paginate repos/MaplePrivacyLabs/Maple/actions/variables \
  --jq '.variables[] | select(.name == "MAPLE_PAGES_PRODUCTION_ENABLED") | {value}')" || exit 1
printf '%s\n' "${pages_flag:-absent}"
```

A denied or failed read leaves the flag unknown. For an absent or false
flag, report Pages as paused and skip its gate and ref checks.
Never enable it to unblock a release.

Verify each automatic publisher against the **triggering Release run**
(`$release_run_id`, `$tag` and `$head_sha`). The publisher’s trusted `master`
revision can be newer. Pages pins that revision. The updater checks out
`master` after approval, so review current master before approving and
record the actual checkout SHA from the job log afterward.

```bash
for workflow in updates-publish.yml pages-publish.yml; do
  gh run list --repo MaplePrivacyLabs/Maple --workflow "$workflow" \
    --event workflow_run --branch master --limit 10 \
    --json databaseId,status,conclusion,headSha,createdAt,url
done
```

| Workflow | Expected job | Environment |
| --- | --- | --- |
| `Publish updater metadata` | `Publish current release` | `updates-production` |
| `Publish Pages` (when enabled) | `Publish verified production web artifact` | `pages-production` |

For each publisher set `publisher_id` to its own `databaseId`. Inspect the
trigger and job on the run page and check the latest stable release before
approving. Source validation inside the protected job runs **after** approval.

```bash
repo=MaplePrivacyLabs/Maple
gh run view "$publisher_id" --repo "$repo" \
  --json workflowName,event,headBranch,headSha,url,jobs
[[ "$(gh api "repos/$repo/releases/latest" --jq .tag_name)" == "$tag" ]] || exit 1
[[ "$(gh api "repos/$repo/commits/$tag" --jq .sha)" == "$head_sha" ]] || exit 1
gh api "repos/$repo/actions/runs/$publisher_id/pending_deployments" \
  --jq '.[] | {environment: .environment.name, eligible: .current_user_can_approve}'
```

Only a [designated reviewer](../../../../docs/app-signing-environments.md)
with `eligible: true` for the exact pending environment may proceed. In **Review deployments**
select only that environment and approve it. Skip preview jobs. Work shares
`updates-production`, so verify the workflow too. If the trigger, identity or
eligibility is unclear or another environment is pending, leave the gate
untouched and report the blocker. Track each job to completion. See
[updater recovery](../../../../services/updates/README.md#approval-and-recovery).

## Check downstream publication

Check the proxy publisher's plan. It skips stale releases and the missing
`0.3.3` baseline, publishes eligible missing versions and verifies existing
exact tags while reconciling aliases. Only retry with explicit authority.
Never create a proxy tag or Release.

```bash
gh run list --repo MaplePrivacyLabs/Maple --workflow 'Publish proxy container' \
  --limit 10 \
  --json databaseId,status,conclusion,headSha,createdAt,url
```

Check the `crate` job for a separate `Publish Rust SDK` dispatch. Report
crates.io as updated only after `sdk-crates` approval and registry confirmation.

When Pages is enabled, track the `production` job through upload of the
verified release artifact, canonical deployment check and non-forced ref
update. Browser login and chat require separate smoke tests.

Confirm the production ref after that release's publication:

```bash
pages_sha="$(gh api repos/MaplePrivacyLabs/Maple/git/ref/heads/pages-production --jq .object.sha)"
[[ "$pages_sha" == "$head_sha" ]]
```

Inspect the `Publish Pages` production job summary and GitHub deployment. The
summary names the deployment ID and SHA. A failed post-upload freshness/ref/status check can
leave a new CF deployment already active: inspect actual canonical state before
retrying, and follow the deployment guide's hold/rollback procedure.

A raw `curl` from an automated VM may be denied by edge policy. An allowed-browser
smoke is separate application evidence; do not turn an edge-policy 403 into a
release failure. When authorized, manually dispatch `Publish Pages` from master
to retry an eligible source under the
[Pages source contract](../../../../docs/pages-deployments.md#build-and-destination-contract).
An older stable release cannot overwrite a newer published web commit. Recovery
uses a recorded Cloudflare deployment rollback or a reviewed forward fix;
do not rewind `pages-production` or enable native Git builds. Never recreate a
Release or rerun the core release merely to repair Pages.

## Release failures

Inspect the failed steps in the core release run before acting.

```bash
gh run view "$release_run_id" --repo MaplePrivacyLabs/Maple --log-failed
```

Only with separate retry authority, rerun a terminal failure caused by a
confirmed transient infrastructure problem.

```bash
gh run rerun "$release_run_id" --repo MaplePrivacyLabs/Maple --failed
```

Do not classify version/proof mismatches, deterministic builds, signing
failures, missing credentials, or integrity checks as transient. Do not delete
or recreate a published release without separate explicit direction.

## Verify the release

Use the reviewed checkout at `$head_sha` and its pinned updater public key.
Download into a fresh directory. Check updater signatures against the
metadata and sidecars, then the four archives against their manifest. Verify
GitHub attestations for the proxy archives and manifest independently.

```bash
gh release view "$tag" --repo MaplePrivacyLabs/Maple \
  --json tagName,name,isDraft,isPrerelease,publishedAt,targetCommitish,url,assets

artifacts="$(mktemp -d)"
gh release download "$tag" --repo MaplePrivacyLabs/Maple --dir "$artifacts"
nix develop --no-update-lock-file .#ci -c \
  env -u MAPLE_TAURI_UPDATER_PUBLIC_KEY -u MAPLE_TAURI_UPDATER_PUBLIC_KEY_PATH \
  ./scripts/ci/verify-release-artifacts.sh "$artifacts" latest-json proxy
for file in "$artifacts"/maple-proxy-*; do
  gh attestation verify "$file" --repo MaplePrivacyLabs/Maple \
    --signer-workflow MaplePrivacyLabs/Maple/.github/workflows/release.yml \
    --source-ref "refs/tags/$tag" --source-digest "$head_sha" || exit 1
done
```

For GHCR publication or reconciliation, check the exact tag anonymously.
Compare `manifest_digest` and `image_revision` with the publisher’s job
summary. Use that job for new build digests and alias checks. An existing
image can come from an earlier commit with identical runtime inputs. A denied
read leaves publication unverified.

```bash
./scripts/ci/inspect-proxy-container-manifest.sh ghcr.io \
  mapleprivacylabs/maple-proxy "$proxy_version" "$proxy_version" \
  https://github.com/MaplePrivacyLabs/Maple
```

For the current stable release, rebuild the expected installer catalog locally
from the matching release, successful run and downloaded `latest.json`.
`verify-live` checks byte-identical public metadata and the GET and HEAD
redirects for all six installers, including targets and cache headers.

```bash
gh api repos/MaplePrivacyLabs/Maple/releases/latest > "$artifacts/release.json"
jq -e --arg tag "$tag" '.tag_name == $tag and .draft == false and .prerelease == false' \
  "$artifacts/release.json" >/dev/null || exit 1
resolved_sha="$(gh api "repos/MaplePrivacyLabs/Maple/commits/$tag" --jq .sha)" || exit 1
[[ "$resolved_sha" == "$head_sha" ]] || exit 1
gh api "repos/MaplePrivacyLabs/Maple/actions/runs/$release_run_id" \
  --jq '{workflow_runs: [.]}' > "$artifacts/runs.json"
nix develop --no-update-lock-file .#ci -c bash -ec '
  cd services/updates
  bun run prepare:installers prepare "$1/release.json" "$1/latest.json" \
    "$1/runs.json" "$2" "$1/installers.json"
  bun run prepare:installers verify-live https://updates.trymaple.ai \
    "$1/installers.json" "$1/latest.json"
' -- "$artifacts" "$head_sha"
```

Report the core `Release` result, live updater and production Pages separately.
A pending approval is distinct from a failed job.
