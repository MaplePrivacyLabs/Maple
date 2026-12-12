# Research publication and verification

Use this from [Release Maple Research](../SKILL.md) after publication or
for an authorized verification or recovery. Establish the exact `tag` and
`head_sha` from the reviewed release. Verify the matching run before using
its ID. Approval, retry, upload and rollback each need release authority.

## Monitor release CI

Find and watch the new `Release` run:

```bash
gh run list --repo MaplePrivacyLabs/Maple --workflow Release --event release \
  --commit "$head_sha" --limit 10 \
  --json databaseId,displayTitle,headSha,status,conclusion,url

gh run watch RELEASE_RUN_ID \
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

Also inspect the independent proxy-container publisher. It should either prove
the expected immutable proxy version, public AMD64/ARM64 manifest, image labels,
build digests, linked provenance descriptors, and aliases; publish a missing
eligible version; or explicitly skip the unbackfilled `0.3.3` baseline.
Its `crate` job reports whether it started the crates.io publisher; that
separate `Publish Rust SDK` run waits for `sdk-crates` approval.
Only retry an eligible publisher with explicit authority. Never create a
proxy tag or Release and never rerun the core Release to repair it:

```bash
gh run list --repo MaplePrivacyLabs/Maple --workflow 'Publish proxy container' \
  --limit 10 \
  --json databaseId,status,conclusion,headSha,createdAt,url
```

The updater workflow must publish the original verified `latest.json` and its
matching Research installer catalog before reporting distribution current.
Its public check proves byte-identical Tauri metadata and all six GET/HEAD
installer redirects; marketing follows the stable URLs without a redeploy.
Treat incomplete assets, provenance failures and blocked download routes as
publication failures, not reasons to alter updater metadata or weaken checks.
A waiting `updates-production` job needs reviewer approval. Confirm the
pending environment, source, version and authority before acting. Report the
wait separately from a failure. See [updater recovery](../../../../services/updates/README.md#approval-and-recovery).

Check `MAPLE_PAGES_PRODUCTION_ENABLED`. When absent or false, report Pages as
paused and skip the production ref comparison. Do not enable it as recovery.
When enabled, track the `production` job through any `pages-production`
approval, upload of the verified release artifact, canonical deployment check
and non-forced ref update. A waiting approval is pending. A successful job
does not prove browser login or chat.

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
gh run view RELEASE_RUN_ID --repo MaplePrivacyLabs/Maple --log-failed
```

Retry only a terminal failure proven to be transient infrastructure trouble:

```bash
gh run rerun RELEASE_RUN_ID --repo MaplePrivacyLabs/Maple --failed
```

Do not classify version/proof mismatches, deterministic builds, signing
failures, missing credentials, or integrity checks as transient. Do not delete
or recreate a published release without separate explicit direction.

## Verify the release

Verify the published release and its assets:

```bash
gh release view "$tag" --repo MaplePrivacyLabs/Maple \
  --json tagName,name,isDraft,isPrerelease,publishedAt,targetCommitish,url,assets

mkdir -p artifacts
gh release download "$tag" --repo MaplePrivacyLabs/Maple --dir artifacts
nix develop --no-update-lock-file .#ci -c \
  ./scripts/ci/verify-release-artifacts.sh artifacts proxy
```

Confirm the release contains all four stable proxy archives and
`maple-proxy-release-final.sha256`, and that their attestations and the
published-asset verification job succeeded. Report the embedded proxy version
separately from the Maple application version. Do not report crates.io as
updated unless its protected publisher run was approved and its registry
confirmation succeeded. Report GHCR as published only after its sibling workflow and anonymous
manifest verification succeed; otherwise report the unchanged-version skip or
failure separately.

Verify that the hosted updater serves the same metadata as the GitHub Release:

```bash
updater_dir="$(mktemp -d)"
version="${tag#v}"

gh release download "$tag" --repo MaplePrivacyLabs/Maple \
  --pattern latest.json --dir "$updater_dir/release"
curl --fail --silent --show-error --location --max-time 20 \
  https://updates.trymaple.ai/latest.json >"$updater_dir/hosted.json"

jq -e --arg version "$version" '.version == $version' \
  "$updater_dir/hosted.json" "$updater_dir/release/latest.json"
cmp "$updater_dir/hosted.json" "$updater_dir/release/latest.json"
```

Do not report updater publication complete from workflow status alone: require
the public endpoint to return the intended version and content.

Do not call the core repository release complete while its required `Release`
workflow is queued or running. Report updater publication and Pages production
as separate downstream states.
