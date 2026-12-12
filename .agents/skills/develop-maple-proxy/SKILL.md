---
name: develop-maple-proxy
description: Develop, test or publish the maple-proxy crate, standalone relay or container. Research owns its Tauri wrapper.
---

# Develop Maple Proxy

Work from the `MaplePrivacyLabs/Maple` repository root; the component source is
under `proxy/`. Read the repository-root `AGENTS.md`, `proxy/README.md`,
affected source and tests, and the root
`.github/workflows/proxy-*.yml` files relevant to the change.

`proxy/` builds the `maple-proxy` library and standalone binary.

- The standalone binary, Research desktop and Maple Work all build `sdk/rust`.
  Each Cargo root patches the proxy's compatible `maple-sdk` registry
  requirement to that path. Keep each host and its embedded proxy on one SDK
  source/version. Preserve the compatible range for external embedders.
- Research on iOS and Android does not compile the proxy.
- `apps/maple-research/frontend/src-tauri/src/proxy.rs` owns Maple's account-scoped listener,
  configuration, key storage, and lifecycle around the library. Do not move
  that application behavior into the reusable crate incidentally.

For the standalone binary, run the [locked metadata check](../../../docs/sdk-publishing.md#consumer-version-policy)
in the proxy shell with `--manifest-path proxy/Cargo.toml` from the repository
root. Expect one `maple-sdk` with null `source` and the `sdk/rust/Cargo.toml`
manifest. Research and Work need their own checks.

Do not commit, push, open a PR, publish, tag, release, or change live
infrastructure unless the user authorizes that action.

## Keep validation and routing aligned

Run the credential-free proxy checks through its pinned shell:

```sh
nix develop --no-update-lock-file ./proxy -c bash -c '
  set -euo pipefail
  cd proxy
  cargo fmt --all -- --check
  cargo clippy --locked --all-targets --all-features -- -D warnings
  cargo test --locked --all-features
  RUSTDOCFLAGS="-D warnings" cargo doc --locked --no-deps --all-features
  cargo machete
'
```

The repository pre-commit hook runs exactly these commands through
`proxy/.githooks/pre-commit` in the proxy shell when proxy files are staged.

For Rust SDK or dependency-wiring changes, also prove Research resolves one
SDK from its selected source and the in-tree proxy:

```sh
nix develop --no-update-lock-file .#ci -c \
  ./scripts/ci/verify-local-rust-deps.sh
```

The root `ci.yml` lanes `proxy`, `deps-proxy`, and `proxy-container` (both
architectures on `master`) run these checks, cargo-deny, and a non-publishing
container build; `just lane proxy` runs the first locally. `proxy-rust.yml`
rehearses the native release builds, and `ci.yml`'s nightly run re-checks
advisories.
`proxy/src/**`, `proxy/Cargo.toml`, and
unknown proxy build inputs are desktop application inputs; tests, examples,
docs, the standalone lockfile, and container-only files do not by themselves
route expensive Maple app builds. Rust SDK build inputs (`sdk/rust/Cargo.toml`,
`src/`, `build.rs`, `assets/`) select proxy and desktop checks too, because the
proxy and both desktops build `sdk/rust` from the tree. When a new
input changes either graph, update
`scripts/ci/change_detection.py`, `scripts/ci/lanes.py`, and their table-driven
tests in the same change.

## Exercise the right runtime

Run the standalone proxy on a checkout-specific loopback port with an explicit
backend and PCR0 environment. Keep API keys in ignored local configuration or
the invoking process; never print or commit them. Exercise `/health`,
`/v1/models`, streaming and non-streaming chat, embeddings, invalid
authentication, timeout, and cancellation only as relevant to the change.

Container builds require the Maple repository root as context because the
Dockerfile copies both `proxy/` and `sdk/rust`:

```sh
docker build -f proxy/Dockerfile -t maple-proxy:dev .
```

Use the configured container runtime from `proxy/justfile` when Docker is not
the intended local engine. A successful image build is not proof that GHCR was
published or that the service works against a live enclave.

For authentication, CORS, bind exposure, saved-key behavior, backend URL or
PCR0 selection, request forwarding, logging, or timeout changes, load
`$review-maple-security`. Preserve the core loopback and CORS-off defaults;
treat container CORS-on configuration as a separate exposed mode. A configured
default API key is for private/originless clients; browser-facing CORS mode must
require each request's bearer key rather than spending the saved default. Never
assume protections in the Tauri wrapper also exist in the standalone router.
Never log any portion of an API key. Treat raw OpenAI request and response
bodies as untrusted and potentially sensitive.

## Preserve publishing boundaries

Maple's GitHub Release workflow builds, checksums, attests, uploads, and
re-verifies four native proxy archives. Maple v3.3.9 proved this integrated
publication path for macOS arm64, Linux arm64, Linux x86_64, and Windows
x86_64. Never create a proxy GitHub tag or Release; a proxy-only binary fix
ships through a normal Maple patch release.

The crate reaches crates.io through `sdk-publish-rust.yml` with
`package=maple-proxy` and the protected `sdk-crates` environment, never from a
local `cargo publish`. Once the container is verified, `proxy-publish.yml`
starts that publisher if crates.io lacks the version and the crate source
still matches `master`. The run waits for approval. See
[Proxy crate](../../../docs/sdk-publishing.md#proxy-crate). To inspect the exact
package locally:

```sh
cargo package --locked --manifest-path proxy/Cargo.toml
```

If the proxy references a new `maple-sdk` version, publish that SDK crate
first. Do not publish either crate from Maple's application Release workflow.
CI's proxy container lanes build without pushing. After a stable Maple Release,
`proxy-publish.yml` publishes eligible missing versions to
`ghcr.io/mapleprivacylabs/maple-proxy` (Linux AMD64/ARM64), even when the
version is unchanged. It skips the missing `0.3.3` baseline. For an existing
exact tag it verifies the public image and reconciles minor, major and `latest`
aliases without rebuilding. It skips stale releases and rejects rollbacks
or changed runtime inputs without a bump. Retry only the publisher from `master`.
See [release triggers](../release-maple/references/triggers.md) for package setup.
Treat any namespace, trigger, version policy or package-access change
as a separate production-authority decision.

## Report

State the proxy behavior and public contract changed, SDK/application boundary,
exact checks and runtime evidence, container or package inspection performed,
version/publisher state left unchanged or deliberately updated, and every
platform, live backend, registry, or release boundary not exercised.
