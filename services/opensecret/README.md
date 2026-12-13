# OpenSecret

OpenSecret is the open-source Rust backend for confidential AI applications
such as [Maple](https://github.com/MaplePrivacyLabs/Maple). Its source lives in
`services/opensecret/` within the Maple monorepo. It owns
authentication, encrypted client sessions and persistence, provider routing,
usage accounting, and OpenAI-shaped/Responses APIs carried inside the
OpenSecret encrypted transport.

Production is designed for AWS Nitro Enclaves. A source checkout or local build
can validate implementation and build invariants, but does not by itself prove
the artifact, PCR, IAM/KMS policy, logging, or network configuration of a
deployed environment.

## Local quick start

Initialize the submodule from the monorepo root. Then work in the backend
component. For managed checkouts, keep the owner's wiring and lifecycle.
Disable stateful hooks before entering the shell.

```sh
git submodule update --init --recursive -- services/opensecret/privatemode-public
cd services/opensecret
OPENSECRET_DEV_POSTGRES=0 OPENSECRET_DEV_ENV=0 OPENSECRET_DEV_CONTAINERS=0 \
  nix develop --no-update-lock-file '.?submodules=1'
```

For standalone setup only, read the [shell controls](docs/dev-shell.md)
before entering without the guards. The default shell can reuse any answering
PostgreSQL listener, start a cluster, create `.env` or configure Linux container
state. [Verify the local database](docs/dev-shell.md#verify-the-local-database)
before `just diesel-migration-run-local`. Use separate state and ports for
concurrent checkouts.

Backend startup does not run Diesel schema migrations;
`src/migrations.rs` is separate application-data migration logic.

### Provider credentials and macOS stack

Tinfoil runs in-process. For the native Continuum proxy, provider secrets
and client wiring, follow [local macOS setup](docs/local-macos-stack.md).

## Configuration and API boundary

Use `.env.sample` for standalone local state. Preserve any managed environment.
Keep provider keys out of files and shell hooks. Resolve them through the
component's explicit SecretSpec check/run recipes. Billing and flags are
external HTTP services. Keep their administrative credentials in the backend.

Protected routes require an attested Transport V2 session. “OpenAI-shaped” describes decrypted payloads, not a plaintext
OpenAI-compatible wire endpoint. Use an OpenSecret SDK or Maple for
protected-route integration tests; plain `curl` is suitable only for public
health probes.

For per-project callback allowlists, optional callback selection, and
old-client compatibility, see [OAuth callback selection](docs/oauth-callbacks.md).

`GET /health-check` returns HTTP 200 with `{"status":"pass","version":"v1"}`
when the server can respond. It does not contact Tinfoil, other providers, or
PostgreSQL; provider outages must not remove responsive enclaves from
load-balancer rotation. Monitor provider availability separately from origin
liveness. `/health-check-extended` has been removed; migrate any remaining
monitors or deployment scripts to `/health-check` before deploying this change.

Contributor and coding-agent standards live in [`AGENTS.md`](AGENTS.md).
Task-specific development, API, provider, security, and validation workflows
live under the monorepo-root [`.agents/skills/`](../../.agents/skills/).

## Validation

The Rust CI gate is formatting, strict all-target/all-feature Clippy, and locked
all-feature tests. Run it through the pinned shell without starting local
services:

```sh
OPENSECRET_DEV_POSTGRES=0 OPENSECRET_DEV_ENV=0 OPENSECRET_DEV_CONTAINERS=0 \
  nix develop --no-update-lock-file '.?submodules=1#ci' -c cargo fmt --all -- --check
OPENSECRET_DEV_POSTGRES=0 OPENSECRET_DEV_ENV=0 OPENSECRET_DEV_CONTAINERS=0 \
  nix develop --no-update-lock-file '.?submodules=1#ci' -c env RUSTFLAGS='-D warnings' \
  cargo clippy --locked --all-targets --all-features -- -D warnings
OPENSECRET_DEV_POSTGRES=0 OPENSECRET_DEV_ENV=0 OPENSECRET_DEV_CONTAINERS=0 \
  nix develop --no-update-lock-file '.?submodules=1#ci' -c env RUSTFLAGS='-D warnings' \
  cargo test --locked --all-features
```

The Rust unit-test job does not run ignored tests. The SDK integration job
also runs the disposable-database helper, including OAuth settings and
encrypted callback-selection checks. Live-provider tests remain separate. Use the
[`validate-opensecret`](../../.agents/skills/validate-opensecret/SKILL.md) workflow
for disposable PostgreSQL tests, authorized provider checks, encrypted-client
smoke tests, Nix checks, and release-only EIF/PCR evidence. Report those layers
separately.

## Nitro builds and deployment

For hosted deployments, build `eif-dev` or `eif-prod` on Linux ARM64. The
flake still exposes `eif-preview`, but the [enclave entrypoint](entrypoint.sh)
rejects preview at startup. Build, PCR comparison, deployment, and live trust
verification are distinct evidence.

The monorepo-root [`ci.yml`](../../.github/workflows/ci.yml) validates Rust,
the component Nix checks and dependency policy, and exercises both SDKs against
the backend in the same checkout (its `os-*` and `deps-opensecret` lanes; see
[CI](../../docs/ci.md)). Its `os-eif` lane builds EIF candidates for review; no
CI lane publishes EIFs or deploys the TEE service. Before an authorized dev or
prod publish/deployment, use the supported Linux/ARM64 release builder to review
and deliberately update/verify the target measurements; never update checked-in
PCRs solely to clear ordinary pull-request CI.

The PCR files retain their existing names and signed format. Follow
[`docs/pcr-compatibility.md`](docs/pcr-compatibility.md) to validate and verify
them. Maple SDKs read the signed histories under
`MaplePrivacyLabs/Maple/master/services/opensecret/`. The copy in
`OpenSecretCloud/opensecret` is retired. Leave it unchanged except when deploying
a build that still serves [Transport V1](docs/pcr-compatibility.md#the-legacy-copy-is-retired).

See [`docs/nitro-deploy.md`](docs/nitro-deploy.md) for operator procedures.
Changing PCR references or KMS policy, copying artifacts, starting or stopping
enclaves, restarting remote services, staging, and deployment require explicit
authorization for the named environment.

## Contributing

Keep changes focused, add regression coverage at the owning boundary, and
follow the relevant repository skill. Before opening a pull request, run every
validation tier reached by the diff and state what remains unverified.
