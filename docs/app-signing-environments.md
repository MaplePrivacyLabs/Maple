# App signing environments

App signing and store credentials belong in GitHub **environment secrets**,
not repository or organization secrets available to arbitrary branch workflows.
Branch protection on `master` alone does not protect repository-level secrets.

| Environment | Credentials | Jobs |
| --- | --- | --- |
| `desktop-signing` | `TAURI_SIGNING_PRIVATE_KEY`, `TAURI_SIGNING_PRIVATE_KEY_PASSWORD`, `APPLE_CERTIFICATE`, `APPLE_CERTIFICATE_PASSWORD`, `APPLE_ID`, `APPLE_ID_PASSWORD`, `APPLE_TEAM_ID`, `KEYCHAIN_PASSWORD` | Research macOS/Linux master and release builds; Agent macOS Dev/Prod packages from trusted master |
| `apple-signing` | `APPLE_API_ISSUER`, `APPLE_API_KEY`, `APPLE_API_PRIVATE_KEY`, `APPLE_TEAM_ID` | Shared production iOS and Maple Dev builds and TestFlight submission |
| `android-signing` | `ANDROID_KEYSTORE_BASE64`, `ANDROID_KEY_ALIAS`, `ANDROID_KEY_PASSWORD` | Android master and release builds |
| `windows-signing` | `AZURE_*` signing configuration and both `TAURI_SIGNING_PRIVATE_KEY*` secrets | Research Windows master/release builds; Agent Windows Dev/Prod packages from trusted master |

Configure each environment with **selected branches and tags**: branch `master`
and tags `v*`. The existing branch and release-tag rulesets must continue to
protect those refs. Do not add a branch wildcard or allow PR merge refs.

`desktop-signing`, `android-signing`, and `windows-signing` use the selected-ref
restrictions above without required reviewers. Reviewed code admitted to
protected `master` is trusted to use their production signing credentials, so
ordinary signed CI builds run automatically. These master jobs produce signed
Actions artifacts; they do not publish GitHub Releases or update production
Pages/updater deployments. The same environments also serve owner-controlled
`v*` release tags, so their signing jobs likewise have no separate approval prompt.
Creating a release and controlling its distribution remain separate boundaries.

`Maple Agent Desktop Builds` reuses the existing `desktop-signing` environment
and its five `APPLE_*` secrets for trusted `master` macOS Dev/Prod packaging.
No new Apple credentials, environment, BWS retrieval, or credential migration is
required. Keep that environment's existing secrets and policies unchanged. The
Agent packaging step references only those Apple secrets; sharing the environment
does not isolate it from other credentials authorized to that job's trusted code.
Agent update manifests use an independent Agent key, separate from Research's
Tauri key. The same Developer ID publisher signs distinct Agent bundle identities;
it does not replace Research's identity.
Work compiles the app separately from signing. The macOS packaging job
checks the prebuilt binary's Mach-O profile and revision, signs and notarizes
the packages, then attests them. The Windows packaging job downloads the
binary, logs into Azure, then runs the package script with its PE metadata
checks. It signs the app, NSIS uninstaller and installer and attests the final
packages. Keep the existing `windows-signing` identity. Work does not use
Research's Tauri updater key.

The trusted Work release job checks out source, downloads the Prod packages,
attests the Linux artifacts and runs the repository publisher. The workflow
does not include an independent Windows installation smoke test. Verify
runtime behavior separately. See [Work desktop builds](../apps/maple-agent/docs/desktop-builds.md).

Require release-owner approval for `pages-production` and
`auth-pages-production`, with self-review allowed and administrator bypass
disabled. Preserve the three Pages/updater publishers' `master`-only branch
policy and the existing SDK and PCR signing reviewer gates.
Unsigned PR builds and Pages previews keep their automatic behavior.

Research and Work share the reviewer gate on `updates-production`.
An eligible stable Research release starts its updater workflow automatically.
A trusted Work release dispatch starts its own publisher. Verify the pending
environment, source, version and release authority before any approval.
Keep the master-only restriction and reviewer in place. Manual Research
recovery requires the same successful release proof. See
[Research recovery](../services/updates/README.md#approval-and-recovery) and
[Work publication](../apps/maple-agent/docs/updates.md).

The Work publisher uses the `agent-updates-production` concurrency group
to serialize jobs. It checks the live version for equality before uploading. Confirm the candidate is
newer and unused before dispatch. The pinned BWS action uses
`AGENT_UPDATES_BWS_ACCESS_TOKEN` and Work-specific item IDs to supply the
publication step. Step-scoped outputs do not narrow the credential's grants
or isolate the shared environment. Work has its own keys and bucket.

`apple-signing` remains automatic for now because Maple Dev and production iOS
share its credentials. Gating this environment would also interrupt the
automatic Maple Dev TestFlight workflow, potentially at both its build and upload
jobs. Production iOS therefore remains an explicit exception until the
credentials are separated. A second GitHub environment containing a copy of
the same production-capable key would not close that boundary: the automatic
development workflow must lose access to production-capable credentials first.
Do not switch a workflow to a new environment before its credentials and
policies are ready.

Keep the `windows-signing` name unchanged because Azure's OIDC trust uses that
environment identity. Before approving any reviewer-gated job, inspect its exact
source revision and intended signing or publishing action; a prior source
approval does not authorize every later run.

When migrating credentials, configure the environment restrictions and populate
all destination secrets first, update every consuming job, then remove the
repository-level copies. Preserve existing values and secret names. A failed
or incomplete migration must leave the working source credentials intact.
Rerunning an old workflow revision that predates these environment declarations
will no longer have signing access; use a current reviewed revision instead.

`just lane repo` (the root `nix flake check`) checks workflow syntax and the
signing job boundaries. The manual `Check app signing credentials` workflow
checks credential availability without signing, building, or publishing
anything. None of the environments it checks has required reviewers, so it
runs without an approval prompt. Run it on `master`; a run from a feature
branch should be rejected by the environment policies.

Server-side environment policies and secret placement must also
be verified through GitHub; a source test cannot enforce repository settings.

This boundary prevents a new, unreviewed branch workflow from reading signing
credentials. It does not make code already admitted to a signing job harmless,
prevent an authorized person from publishing a release, or replace the separate
PCR-signing approval policy. Environment approvals guard the jobs that declare
them; they do not remove native GitHub Release or package permissions from
repository/package writers. Those permission paths require separate controls.

The shared iOS release script removes App Store Connect signing inputs from
child-process environments before dependency installation, the frontend build,
and the unsigned archive. It decodes an encoded private key only immediately
before the signed archive/export, into an owned temporary directory with mode
700 and a key file with mode 600. Success, failure, and handled signals remove
that directory; the key is already removed before artifact verification. A
caller-supplied `APPLE_API_KEY_PATH` remains caller-owned and is never modified
or deleted by the script.

This limits accidental inheritance and key-file lifetime within the script. It
does not isolate the signer from code running under the same runner account:
the invoking Nix environment and signed Tauri/native build are still trusted,
and an earlier child could remain running. A caller-supplied key already on disk
also remains accessible to that account. Separate signing infrastructure would
be required to establish that stronger boundary. Hermetic release-script tests
exercise canary environments and cleanup; they do not prove real Apple signing
or TestFlight upload.
