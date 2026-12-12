# SDK publishing

Publish each SDK independently through a manual GitHub Actions workflow:

| Package | Version source | Workflow | Protected environment |
| --- | --- | --- | --- |
| `@mapleai/sdk` | `sdk/package.json` | [`sdk-publish-npm.yml`](../.github/workflows/sdk-publish-npm.yml) | `sdk-npm` |
| `maple-sdk` | `sdk/rust/Cargo.toml` | [`sdk-publish-rust.yml`](../.github/workflows/sdk-publish-rust.yml) | `sdk-crates` |
| `maple-proxy` | `proxy/Cargo.toml` | [`sdk-publish-rust.yml`](../.github/workflows/sdk-publish-rust.yml) with `package=maple-proxy` | `sdk-crates` |

The `maple-proxy` crate is not an SDK, but it publishes through the Rust SDK's
workflow and follows the same rules; see [Proxy crate](#proxy-crate).

One run handles one SDK. Publishing both means starting both workflows. These
workflows never create GitHub Releases or tags, so they do not affect the
GitHub `/releases/latest` endpoint used by older desktop clients. npm's `latest`
dist-tag belongs to `@mapleai/sdk` in the npm registry and is independent of
GitHub Releases and Maple app updates.

The initial workflow supports stable `X.Y.Z` versions only. It publishes the
version already committed on protected `master`; it does not bump versions,
commit files, or release the Maple application. Prepare subsequent SDK version
changes in a normal PR, including the SDK's lockfile. Consumer upgrades are
separate choices; publishing does not update application dependencies.

## Consumer version policy

Maple's client apps build the in-tree SDK and stay there; do not pin them to a
published version (decided 2026-11-03). The Research frontend takes
`@mapleai/sdk` from `file:../../../sdk`, and frontend preparation builds it.
`proxy`, `apps/maple-agent` and the Research native shell take `maple-sdk` from
`sdk/rust` through a `path` dependency plus a root `[patch.crates-io]` entry (so
the embedded proxy's registry requirement resolves to the same source) and commit
the resulting lockfiles. SDK changes are usable in this repository as soon as they
merge, and an SDK change selects Research's checks in CI. Publication serves
external SDK users and does not gate in-repo consumers. A local package version
does not freeze its source, so read the monorepo commit, not the SDK version, to
identify what a client shipped.

The reusable proxy library keeps a compatible SDK requirement so an external
embedding application can choose a published version. Auth is the one exception:
it is deployed separately and
[pins an exact published version](pages-deployments.md), upgraded only through
its own manifest and lockfile. An SDK publication does not automatically upgrade
it, and an older published pin is not a reason to block an unrelated client
release.

Research and Auth resolve transitive `zod` dependencies to `4.6.7` for
[GHSA-mrhx-c7xc-m3w5](https://github.com/advisories/GHSA-mrhx-c7xc-m3w5).
This removes Zod 3 from their installed dependency graphs, but older published
`@mapleai/sdk` versions also embed Zod 3 in their JavaScript bundles. A
consumer resolution cannot replace that embedded code. A clean Bun audit
therefore proves only the resolved graph; complete remediation requires
rebuilding and publishing the SDK with the patched dependency, then updating
Auth's pin.

Before releasing a client, proxy, or CLI, inspect what that consumer will
actually ship. For Research's frontend, confirm the `@mapleai/sdk` entry in both
`apps/maple-research/frontend/package.json` and its adjacent `bun.lock` is the
local link. For a Rust consumer, run this in its pinned environment, substituting
its manifest path:

```sh
cargo metadata --locked --format-version 1 --manifest-path PATH/TO/Cargo.toml \
  | jq '.packages[] | select(.name == "maple-sdk") | {version, source, manifest_path}'
```

A registry source and locked version identify the published crate; a null
source and the in-repository manifest identify local source. Inspect overrides
as well as direct dependencies. A local SDK can have unpublished changes even
when its version matches the registry. Compare the relevant published source
commit/provenance or package contents when deciding whether SDK runtime changes
will ship.

A client release with unpublished SDK source is normal; record the exact monorepo
commit in the release handoff. Registry publishing keeps its existing protected
workflow and authorization requirements below. Ordinary client work does not
authorize an SDK publication.

Validate the selected dependency mode and lockfile. SDK source and backend
integration checks continue to exercise the in-tree SDK; passing an Auth build
that consumes a registry version does not validate unpublished SDK source.

## Rolling an SDK fix out to clients

Use this order when an SDK change must reach shipped clients. Each step is a
separate reviewed PR or a separate protected action; none of them implies the
next.

1. **SDK PR on `master`.** Land the fix and, for each SDK being published, its
   next version and affected lockfile. The publish workflows use the version
   committed on `master`; an in-tree edit does not replace a published package.
   For enclave trust changes, review the affected embedded PCR0 roots in
   `sdk/src/lib/pcr.ts` and `sdk/rust/src/pcr.rs` against the signed environment
   histories. Bundle refreshes are optional fast-path/offline compatibility
   updates, separate from approving an EIF. Preserve the
   [signed histories](../services/opensecret/docs/pcr-compatibility.md).
2. **Publish the affected SDKs** when the fix must reach external users or
   Auth. From `sdk/` on merged `master`, use
   `just publish-npm VERSION trusted false` for TypeScript or
   `just publish-cargo VERSION trusted false` for Rust, with each SDK's own
   version. Publish both only when both need the update. Each run validates,
   then waits for its protected environment approval. A client building the
   in-tree SDK can ship the fix without registry publication.
3. **Consumer PR, for Auth only.** Research and the in-repo Rust consumers
   (`proxy`, `apps/maple-agent`) already build the in-tree SDK and need nothing
   here. Auth updates its exact `@mapleai/sdk` version in its own manifest and
   lockfile. When the SDK adds a
   user-facing condition, surface it through each client's own safe message
   (native clients keep SDK error details private). For enclave trust changes,
   review both apps' embedded PCR0 fallback lists against the approved
   `services/opensecret/pcrDevHistory.json` and `pcrProdHistory.json`:
   `apps/maple-research/frontend/src/config/openSecretClientConfig.ts` and
   `apps/maple-auth/src/config/openSecretClientConfig.ts`. Review each app's
   combined app-provided and pinned-SDK coverage when signed-history fetching is
   unavailable, keeping development and production policies separate. Record
   whether the intended measurements rely on fetching or are covered locally.
   If the intended offline compatibility target needs a bundle refresh, update
   and validate the affected app; identical lists or SDK pins are not required.
   Record Auth's independently authorized build/publication
   when its fallback changes; a Research release does not publish Auth.
4. **Prepare the client release version** following `.agents/skills/release-maple/`.
   Retain an already prepared version newer than the published release, or make
   the isolated bump with the repository helper when needed.
5. **Release** through the release skill when the team decides to ship. If the
   proxy's consumed SDK runtime inputs changed, decide the proxy version
   explicitly before the release preflight asks.

## Run a release

After the publishing environment and registry trust are configured:

1. Open [Maple Actions](https://github.com/MaplePrivacyLabs/Maple/actions) and
   select the npm or Rust SDK publishing workflow. Choose **Run workflow** on
   `master`.
2. Enter the exact version committed for that SDK, keep `mode=trusted`, and
   set `dry_run=false`. This single run builds and validates the package before
   requesting publishing approval.
3. An authorized reviewer checks that run's package and source commit, then approves the
   pending `sdk-npm` or `sdk-crates` environment. Check the completed run's
   registry verification and package URL.

A separate dry run is optional. Leaving the default `dry_run=true` builds and
validates without publishing or requesting environment approval. If you use
one, review the actual publish run's commit and artifact too: `master` may
have changed between runs.

From `sdk/` on a clean, current `master`, enter the pinned SDK shell
(`nix develop --no-update-lock-file`). Choose the [recipe](../sdk/justfile)
for the package you want to validate. A trusted dry run requires a committed,
unpublished version newer than the registry’s latest stable version.

```sh
# npm dry run
version="$(jq -er '.version' package.json)" &&
  just publish-npm "$version" trusted true
```

```sh
# Rust SDK dry run
version="$(cargo metadata --locked --no-deps --format-version 1 --manifest-path rust/Cargo.toml |
  jq -er '.packages[] | select(.name == "maple-sdk") | .version')" &&
  just publish-cargo "$version" trusted true
```

The recipes accept `VERSION MODE DRY_RUN`. Only for an authorized publication,
use `just publish-npm VERSION trusted false` or
`just publish-cargo VERSION trusted false`. Registry credentials and
publication stay in GitHub Actions.

GitHub also exposes the same workflow inputs through its workflow-dispatch API.
See [manually running a workflow](https://docs.github.com/en/actions/how-tos/manage-workflow-runs/manually-run-a-workflow).

## Proxy crate

`maple-proxy` reaches crates.io through `sdk-publish-rust.yml` with
`package=maple-proxy`. crates.io trusts a workflow file and environment per
crate, so the proxy crate uses the SDK's workflow and `sdk-crates` environment
instead of a workflow of its own. Its Trusted Publishing settings on crates.io
must list the same publisher as `maple-sdk`: repository `MaplePrivacyLabs/Maple`,
workflow `sdk-publish-rust.yml`, environment `sdk-crates`. Without that entry
the upload is refused and nothing is published.

The crate follows Maple releases. After a stable Maple Release,
[`proxy-publish.yml`](../.github/workflows/proxy-publish.yml) verifies that
release's proxy container and then starts the publisher for the same proxy
version when both hold:

- crates.io does not have that version yet;
- the code the crate is packed from (`proxy/src`, `examples`, `tests`, the
  manifest and the lockfile) is the same on `master` as in the release.

The run it starts builds and checks the crate from `master`, then waits for
`sdk-crates` approval like any other publication. If that code has already
changed on `master`, the handoff fails and names the release; decide the next
proxy version instead of publishing a crate the release did not ship. The two
crates serialize separately, so a proxy run waiting for approval does not hold
back an SDK publication.

To start it by hand, for example to retry:

```sh
gh workflow run sdk-publish-rust.yml --repo MaplePrivacyLabs/Maple --ref master \
  --raw-field package=maple-proxy --raw-field version=0.5.1 \
  --raw-field mode=trusted --raw-field dry_run=true
```

The build verifies the packed crate against `maple-sdk` from crates.io, not the
in-tree SDK. A proxy that needs SDK source newer than the registry's fails
there until that SDK version is published, so publish `maple-sdk` first.

## Publishing modes

Normal publication uses `mode=trusted` with the registry's configured GitHub
identity and the protected `sdk-npm` or `sdk-crates` environment. No long-lived
registry publishing token is needed for that mode. Administrators configure
registry trust, environment protections, and any bootstrap credentials through
their separate operating procedure.

`mode=bootstrap` is restricted to a package that does not yet exist in its
registry. It cannot publish later versions or replace an existing publication.
The workflow validates this distinction; a dry run is not proof of registry
trust or permission to publish.

## Publishing trust boundary

Pull requests cannot publish. Manual releases require the canonical repository,
protected `master`, an exact committed package version, and the SDK environment
approval. Both workflows reject prereleases and previously published versions;
stable releases must advance the registry's existing stable version.

Build and package validation run without publishing secrets or OIDC permission.
The publisher uses a fresh runner, validates the same run's artifact against
its expected identity, version, source commit, and digest, and publishes those
exact bytes. It does not run package lifecycle scripts or Rust build scripts
with registry credentials. Rust uses the registry upload API for the prepared
`.crate`; npm uploads the prepared `.tgz` with lifecycle scripts disabled.

A dry run provides build and package evidence; it does not prove the registry
trust or a real upload works. npm's
[publish-time scanning](https://github.blog/changelog/2026-07-28-npm-publish-time-malware-scanning-and-dual-use-metadata/)
usually delays availability by about 5–15 minutes and can take longer. After
upload, Actions checks the registry read-only for up to 20 minutes for npm or
2 minutes for crates.io; it never retries the upload. A longer delay can leave
the run failed with publication unconfirmed even if the upload was accepted.

Check the registry before any retry. If a fresh attempt is needed, start a new
dispatch or choose **Re-run all jobs**. **Re-run failed jobs** cannot reuse a
package artifact from an earlier run attempt. Published versions are immutable;
the workflow will not overwrite one or move npm's `latest` backwards.
