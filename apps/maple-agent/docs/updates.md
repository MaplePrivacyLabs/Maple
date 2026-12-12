# Maple Work updates

Packaged Prod builds check a signed feed per platform; Dev and unpackaged builds
have no updater. `MAPLE_DISABLE_UPDATE_CHECK=1` disables checks.

| Platform | Feed | Manifest format |
| --- | --- | --- |
| macOS arm64 | `https://updates.maple.ai/agent/stable/latest.json` | `maple-agent-update-v1` |
| Linux x86_64 | `https://updates.maple.ai/agent/stable/linux/latest.json` | `maple-agent-update-v2` |
| Windows x64 | `https://updates.maple.ai/agent/stable/windows/latest.json` | `maple-agent-update-v3` |
| Windows ARM64 | `https://updates.maple.ai/agent/stable/windows-arm64/latest.json` | `maple-agent-update-v4` |

Older packages poll the same paths on `updates.trymaple.ai`, so both hosts must
keep routing `/agent/stable/*` and `/download/agent/stable/*` to the Agent Worker
([service](../../../services/agent-updates/README.md)).

## Releasing

A release publishes to production. Obtain the owner's authorization for the
source, version and notes before dispatch. A build or PR request grants no
publication or approval authority.

1. Confirm `master` contains the intended new `[workspace.package]` version in
   `apps/maple-agent/Cargo.toml` and matching `Cargo.lock`. If needed, land a
   version bump through normal PR review. Check the exact source SHA and that
   the version exceeds the live version.
2. Dispatch the release from that `master` revision.

   ```sh
   gh workflow run agent-desktop-build.yml --repo MaplePrivacyLabs/Maple --ref master \
     -f release=true -f notes="What changed"
   ```

   The run builds Prod for all platforms. The `publish` job signs four
   manifests and uploads the packages, versioned manifests and four feed
   pointers to R2 via `services/agent-updates/publish.py`. Published releases
   are immutable. This workflow creates no tag or GitHub Release.

3. Match **Release Maple Work** to the approved SHA and dispatch time. If
   the run ID is unclear, check the run URL and initiator before proceeding.

   ```sh
   gh run list --repo MaplePrivacyLabs/Maple --workflow agent-desktop-build.yml \
     --branch master --event workflow_dispatch --limit 5 \
     --json databaseId,displayTitle,headSha,createdAt,url
   ```

   Set `run_id` to that run's `databaseId` in both shells.
   After platform builds succeed, **Publish Maple Work update**
   waits for a required reviewer on `updates-production`. Report a pending
   approval separately from a build failure. `gh run watch` keeps running at
   the gate, so inspect the pending deployment from a second shell.

   ```sh
   # Shell 1: low-noise monitoring. It will not exit at the approval gate.
   gh run watch "$run_id" --repo MaplePrivacyLabs/Maple --interval 30 --exit-status --compact

   # Shell 2: inspect the pending deployment.
   gh run view "$run_id" --repo MaplePrivacyLabs/Maple \
     --json workflowName,event,headBranch,headSha,status,jobs
   gh api "repos/MaplePrivacyLabs/Maple/actions/runs/$run_id/pending_deployments" \
     --jq '.[] | {environment: .environment.name, can_approve: .current_user_can_approve}'
   ```

   Verify this is the release dispatch on `master` and confirm its exact
   source, version and notes match the owner's authorization. Only an
   authorized reviewer with permission to approve this publication should
   continue. Set `expected_sha` to the full approved commit and `version` to
   the approved version. Stop on a mismatch, missing approval rights or
   unexpected pending deployments. Keep the environment protection in place.

   ```sh
   (
     set -eu
     : "${run_id:?}" "${expected_sha:?}" "${version:?}"
     repo=MaplePrivacyLabs/Maple
     endpoint="repos/$repo/actions/runs/$run_id/pending_deployments"
     run="$(gh run view "$run_id" --repo "$repo" --json workflowName,event,headBranch,headSha)"
     printf '%s\n' "$run" | jq -e --arg sha "$expected_sha" '
         .workflowName == "Maple Agent Desktop Builds" and
         .event == "workflow_dispatch" and .headBranch == "master" and .headSha == $sha'
     pending="$(gh api "$endpoint")"
     environment_id="$(printf '%s\n' "$pending" | jq -er '
       select(length == 1)[] |
       select(.environment.name == "updates-production" and .current_user_can_approve == true) |
       .environment.id | numbers')"
     : "${environment_id:?}"
     gh api --method POST "$endpoint" -F "environment_ids[]=$environment_id" \
       -f state=approved -f comment="Authorized Maple Work $version release from $expected_sha"
   )
   ```

   Wait for the whole run to finish successfully.

4. Verify all four feeds report the new version, the run's build number and the
   exact source commit. Check the [download redirects and artifacts](../../../services/agent-updates/README.md#routes)
   against the signed sizes and hashes.

   ```sh
   for url in \
     https://updates.maple.ai/agent/stable/latest.json \
     https://updates.maple.ai/agent/stable/linux/latest.json \
     https://updates.maple.ai/agent/stable/windows/latest.json \
     https://updates.maple.ai/agent/stable/windows-arm64/latest.json
   do
     curl -fsSL "$url" | jq -r '.manifest | fromjson |
       [.version, .build, .source_sha] | @tsv'
   done
   ```

To fix a bad release, publish a higher version. Clients never install an older
version, so moving a pointer back does not roll anyone back.

## User behavior

The desktop checks at startup and about hourly. Automatic download is on by
default and can be turned off in Settings. A downloaded update waits for
**Restart to Update**, which asks for confirmation because it stops active work.
A pending update adds a shortcut beside Settings, or above the gear in the
collapsed sidebar. Selecting a ready update opens the same restart confirmation,
and a manual download opens About. After a failure the shortcut opens the
Settings menu instead, whose header says "Update failed" with a Retry button; the
header row itself opens About for the full message. Settings itself still opens
its menu, which leads with the version and action above Usage.
About, the application menu and the tray also offer update actions. Paired computers can
show and request updates for each other through the
[experimental remote update controls](remote-access.md#experimental-remote-updates).

Checks and downloads use the same proxy as the rest of the app:
`HTTPS_PROXY`/`HTTP_PROXY`, or else the system's manual proxy setting. Automatic
proxy configuration (PAC files) is not read. The log records why a check or
download failed.

## Wire contract

Installed clients only accept what they were built to parse, so the publisher
must keep producing exactly this. The client source of truth is
`crates/maple-agent-updater/src/manifest.rs`.

- **Envelope:** `{"manifest": "<signed JSON text>", "signature": "<minisign>"}`,
  no other fields. The signature is prehashed minisign, exactly four lines, made
  by one of the two keys pinned in `release-profiles.json`, with trusted comment
  `product=maple-agent channel=stable version=<version>`.
- **Manifest:** exactly `format`, `product` (`maple-agent`), `channel`
  (`stable`), `version` (stable SemVer), `build` (the producing run's number,
  as a string), `source_sha`, `pub_date` (`YYYY-MM-DDTHH:MM:SSZ`), `notes`,
  `artifacts` and `downloads`. Each file record is exactly `path`
  (`/agent/stable/releases/<version>/<file>`), `size` and `sha256`. Clients
  reject unknown fields, so no field can be added.
- **Targets:** v1 has `artifacts.darwin-aarch64` (`.app.tar.gz`) and
  `downloads.macos` (`.dmg`) only; older macOS clients reject any other
  download key. v2 has `linux-x86_64` and `linux-bundle`, both the same
  `.tar.gz`. v3 has `windows-x86_64` (`.tar.gz`) and `windows` (`-setup.exe`).
  v4 has `windows-aarch64` and `windows-arm64`.
- **Payloads:** the manifest's `build` must equal the package's build number
  (macOS `CFBundleVersion`, Linux `bundle.json`, Windows `bundle-info.json`),
  which is why packages and manifests come from the same run. The macOS archive
  root stays `Maple Agent.app`; older clients reject `Maple Work.app`. The Linux
  bundle keeps the executable shim at `usr/lib/ld-linux-x86-64.so.2` that
  pre-host-glibc releases check before updating.

## Installation

macOS stages the new app beside the installed one and swaps the bundles.
Linux swaps the `maple-agent.app` directory. Windows installs each version to
`versions/<version>-<build>/` and switches `current.json`. The stable
`maple-agent.exe` launcher and uninstaller that NSIS installed are never
replaced by in-app updates, and old launchers check every new generation, so the
Windows generation layout, `.maple` build-info section and Authenticode signer
must stay compatible with them. The previous installation is kept until the new
version starts. When an installation can't be replaced (read-only location, disk
image, missing permissions), the app offers the signed manual download.
