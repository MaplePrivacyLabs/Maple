# Research publication and verification

Use this from [Release Maple Research](../SKILL.md) after publication or
for an authorized verification or recovery. Set `tag`, `head_sha` and the
separate `proxy_version` from the reviewed release. Run the checks from the
repository root in Bash and stop on errors. Approval, retry, upload and
rollback each need release authority.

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

After `Release` succeeds, check updater and Pages publication independently.
Never rerun the core Release to repair either sibling.

```bash
gh run list --repo MaplePrivacyLabs/Maple --workflow 'Publish updater metadata' \
  --limit 10 \
  --json databaseId,status,conclusion,headSha,createdAt,url

gh run list --repo MaplePrivacyLabs/Maple --workflow 'Publish Pages' \
  --limit 10 \
  --json databaseId,status,conclusion,headSha,createdAt,url
```

Both publishers execute trusted master, which can be newer than the release.
Identify the updater run by its validated release tag and source, and the Pages
run by its production job's validated source SHA. Do not filter either by the
workflow checkout SHA; preview publication uses the same Pages workflow name.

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

A waiting `updates-production` job needs reviewer approval. Confirm the
pending environment, source, version and authority before acting. Report the
wait separately from a failure. See [updater recovery](../../../../services/updates/README.md#approval-and-recovery).

Read the production flag without printing other repository variables.

```bash
pages_flag="$(gh api --paginate repos/MaplePrivacyLabs/Maple/actions/variables \
  --jq '.variables[] | select(.name == "MAPLE_PAGES_PRODUCTION_ENABLED") | {value}')" || exit 1
printf '%s\n' "${pages_flag:-absent}"
```

A denied or failed read leaves the flag unknown. For an absent or false
flag, report Pages as paused and skip the production ref comparison.
Do not enable it as recovery. When enabled, track the `production` job
through any `pages-production` approval, upload of the verified release
artifact, canonical deployment check and non-forced ref update. A successful
job does not prove browser login or chat.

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

On failure, read the failed logs before acting:

```bash
gh run view "$release_run_id" --repo MaplePrivacyLabs/Maple --log-failed
```

Retry only a terminal failure proven to be transient infrastructure trouble:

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

Do not call the core repository release complete while its required `Release`
workflow is queued or running. Report updater publication and Pages production
as separate downstream states.
