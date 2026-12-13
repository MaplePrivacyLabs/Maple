# Research release effects

Read before changing master, creating a release or recovering a publisher.
Follow the authority rules in [Release Maple Research](../SKILL.md).

## Know the triggers

- An eligible push to `master` can start desktop, Android, iOS, web,
  frontend, and Rust workflows. When selected, the iOS master workflow uploads its verified
  IPA to TestFlight automatically.
- `Mobile App CI` serializes production iOS build/export, verification, and
  upload so concurrent master pushes cannot reuse an export-assigned build
  number. Its master-only manual dispatch forces a fresh build even without
  app changes. After a duplicate-build rejection, dispatch this full workflow
  from master; retrying only submission reuses the rejected IPA's build number.
- The independent `Maple Dev TestFlight` workflow builds master pushes that
  change Research web or iOS inputs, and every master dispatch, and uploads the
  distinct `cloud.opensecret.maple.dev` application for
  internal testing against the existing development services. Manual dispatch
  accepts master only. Its app identity, credentials, artifact verification,
  internal group setup, and retry contract are documented in
  [Maple Dev on TestFlight](../../../../docs/ios-dev-testflight.md).
- Creating a GitHub Release starts the cross-platform release workflow. A
  successful release workflow starts separate updater-metadata and Pages
  workflows. These siblings never gate or change the core Maple release. With repository variable `MAPLE_PAGES_PRODUCTION_ENABLED=true`,
  `Publish Pages` uploads the verified existing release web artifact. A missing
  or false flag pauses production publication; Cloudflare native Git builds
  remain disabled. Read
  [the Pages publisher architecture](../../../../docs/pages-deployments.md) for
  its source contract. Publisher activation, environment administration, and
  Cloudflare build controls belong to a separately authorized operator procedure.
- The same Maple GitHub Release receives four native `maple-proxy` archives and
  their checksum manifest. Never create a separate proxy Release or proxy tag;
  `/releases/latest` must continue to identify the Maple application release.
- Maple GitHub Releases do not publish `maple-sdk` to crates.io. A successful
  stable release starts a non-gating GHCR sibling that
  builds only for a new or missing non-baseline proxy version. It treats exact
  version tags as immutable, checks release proofs and container inputs,
  and repairs minor, major, and `latest` aliases without rebuilding an existing
  exact image. Version `0.3.3` is the explicit unbackfilled migration baseline.
  The container remains separately versioned at
  `ghcr.io/mapleprivacylabs/maple-proxy`.
- After that sibling verifies the container, its `crate` job starts the
  `maple-proxy` crates.io publisher for the same proxy version when the registry
  lacks it and the crate's source on `master` still matches the release. That run
  publishes only after `sdk-crates` approval; see
  [Proxy crate](../../../../docs/sdk-publishing.md#proxy-crate).
- GitHub Release creation does not itself submit the release IPA or AAB to
  Apple App Store review or Google Play.

Never push or merge `master`, create a release, retry a workflow, upload to a
store, submit for review, or alter a rollout merely to see whether it works.

## First-time proxy package setup

Only when initializing a package that does not yet exist, use a manual
`Publish proxy container` run to initialize `ghcr.io/mapleprivacylabs/maple-proxy`
from `master` with `bootstrap_only=true`. This validates the current release
and uploads only content-addressed images, without version or alias tags. It
does not treat failed package enumeration as an empty inventory. GitHub creates
new packages privately; make that package public in its settings, retain Maple
Actions write access, then rerun only the proxy publisher with both manual
inputs disabled. For read-only API diagnosis, use `diagnostics_only=true`;
its success reports completed observations, not publication readiness. Do
not create another release, change proxy versions, or overwrite exact tags to
repair package visibility. An existing public package uses the normal publisher
to verify or recover the eligible version and reconcile aliases; bootstrap is
not a routine release step. Existing old-namespace images receive no updates.
