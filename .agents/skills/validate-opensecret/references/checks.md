# OpenSecret validation procedures

Read only the evidence tier needed by the change. Commands and backend paths
use `services/opensecret/` as the base, through its pinned component shell.
Read [shell controls](../../../../services/opensecret/docs/dev-shell.md) before
stateful operations; preserve externally managed environments and processes.

## Tier 0: iterate narrowly

Disable stateful shell hooks for pure checks. For example:

```sh
OPENSECRET_DEV_POSTGRES=0 OPENSECRET_DEV_ENV=0 OPENSECRET_DEV_CONTAINERS=0 \
  nix develop --no-update-lock-file '.?submodules=1' -c \
  cargo test --locked --all-features provider_client::tests
```

Choose a filter from the owning code. Focused success is iteration evidence,
not completion evidence.

## Tier 1: reproduce Rust CI

Initialize submodules when building or testing, then run the exact inner gates
of the `os-rust` lane (`scripts/ci/lanes.py`; `just lane os-rust` from the
monorepo root) through the pinned, side-effect-disabled component Nix environment:

```sh
git -C ../.. submodule update --init --recursive -- services/opensecret/privatemode-public

OPENSECRET_DEV_POSTGRES=0 OPENSECRET_DEV_ENV=0 OPENSECRET_DEV_CONTAINERS=0 \
  nix develop --no-update-lock-file '.?submodules=1#ci' -c cargo fmt --all -- --check

OPENSECRET_DEV_POSTGRES=0 OPENSECRET_DEV_ENV=0 OPENSECRET_DEV_CONTAINERS=0 \
  nix develop --no-update-lock-file '.?submodules=1#ci' -c env RUSTFLAGS='-D warnings' \
  cargo clippy --locked --all-targets --all-features -- -D warnings

OPENSECRET_DEV_POSTGRES=0 OPENSECRET_DEV_ENV=0 OPENSECRET_DEV_CONTAINERS=0 \
  nix develop --no-update-lock-file '.?submodules=1#ci' -c env RUSTFLAGS='-D warnings' \
  cargo test --locked --all-features
```

Report passed, failed, and ignored counts. The Rust unit-test CI job has no
PostgreSQL service and does not execute ignored tests. Do not substitute an aggregate recipe
unless its checked-in definition preserves the same targets, features,
lockfile, and warning policy.

## Tier 2: prove migrations and database-backed tests

For persistence changes that do not add a migration, run the bundled helper
from the backend component in the same `#ci` shell as `os-sdk-e2e`.
The helper creates an isolated loopback PostgreSQL cluster and database,
verifies their identity and empty schema, and runs the full migration chain.
It discovers the selected ignored-test counts, runs each subset serially with
visible output, fails on a skip or count mismatch, and cleans only its guarded
temporary data directory.

```sh
OPENSECRET_DEV_POSTGRES=0 OPENSECRET_DEV_ENV=0 OPENSECRET_DEV_CONTAINERS=0 \
  nix develop --no-update-lock-file '.?submodules=1#ci' -c bash \
  ../../.agents/skills/validate-opensecret/scripts/disposable_db_tests.sh
```

When the diff adds new, unreleased latest reversible migrations, use
`--redo-latest COUNT` instead, where COUNT is the number of trailing migrations
the cycle must walk (at least the number the diff adds). It includes the same
validation and also exercises those down/up cycles inside that disposable
lifecycle, newest first:

```sh
OPENSECRET_DEV_POSTGRES=0 OPENSECRET_DEV_ENV=0 OPENSECRET_DEV_CONTAINERS=0 \
  nix develop --no-update-lock-file '.?submodules=1#ci' -c bash \
  ../../.agents/skills/validate-opensecret/scripts/disposable_db_tests.sh --redo-latest 2
```

The helper proves an empty-database migration and the selected local synthetic
database suites, including OAuth settings preservation, callback selection,
and Google/GitHub callback completion through the real Transport V2 gateway.
Completion tests exchange synthetic credentials only with local mock
token/user-info endpoints, verify the originally selected callback after
settings change, refuse a callback from another session, and reject replay
without another exchange. The recovery subset covers recovery-wrap lifecycle,
management and V2 password-reset routes, and a recovery flow through the real
gateway that also proves the listener serves no recovery route in plaintext;
its reset rows use a known code MAC instead of email delivery.
The `os-sdk-e2e` lane in `ci.yml` runs this helper too. These fixtures do not
prove a live OAuth provider flow, a released SDK or application, or a data
conversion from representative old rows.

For a data migration, separately build an upgrade-shaped disposable database
with representative pre-change rows and verify restart, rollback, and retry
behavior. A user-key ciphertext change needs versioned dual-read/new-write and
authenticated lazy rewrite; SQL/startup cannot prove re-encryption without the
owning user key.

## Tier 3: isolate live-provider proof

Run a live check only with explicit authorization for the credential, network
egress, likely cost, and named provider. Keep it separate from default tests.
For the checked-in Tinfoil boundary test, configure the normal protected secret
source and run:

```sh
OPENSECRET_DEV_POSTGRES=0 OPENSECRET_DEV_ENV=0 OPENSECRET_DEV_CONTAINERS=0 \
  nix develop --no-update-lock-file '.?submodules=1' -c cargo test --locked --all-features \
  provider_client::tests::live_tinfoil_models_and_completions_match_the_legacy_api_contract \
  -- --ignored --exact
```

This proves only the named provider boundary at that time. Follow
`docs/tinfoil-rust-sdk-parity.md` for its contract and evidence controls. If a
provider has no live harness, report live behavior unverified rather than
borrowing another provider's result.

## Tier 4: smoke the encrypted application

Probe the verified origin from the workspace. This example assumes a
standalone backend on its default port.

```sh
curl --fail --silent --show-error http://127.0.0.1:3000/health-check
```

This reports process liveness with `status` and `version` JSON. It does not call
a provider or probe PostgreSQL, and does not prove provider availability, auth,
encryption, persistence, routing, billing, flags, or a user flow. Provider
availability checks belong to separate diagnostics, not load-balancer origin
health.

Exercise protected routes through the monorepo-root `sdk/` directory or through
the corresponding Maple application client:

1. Start an isolated migrated backend with the authorized external services.
2. Exercise the exact changed success and failure paths with route-appropriate
   auth and a live encrypted session.
3. Verify persistence after reload/re-entry when data changes.
4. For streams, verify decrypted order, cancellation/disconnect behavior,
   usage when promised, and one terminal condition.
5. Inspect bounded logs for accidental sensitive content.

Verify the [SDK consumer policy](../../../../docs/sdk-publishing.md#consumer-version-policy)
against each manifest and lockfile. Research and Work build in-tree SDKs.
Hosted Auth pins a published version. The `os-sdk-e2e` lane checks both SDKs
against the same checkout, independently of application and provider flows.
It migrates and seeds PostgreSQL on 5432 before running the disposable helper
and uses API port 3000. [Require exclusive disposable resources](../../../../docs/ci.md#sdk-integration-needs-an-isolated-host)
or use isolated CI. Test affected web and native clients separately.

Configure billing or feature-flag API URLs/keys only when their public backend
outcome is in scope. Treat them as external HTTP dependencies and test the
changed success, denial, timeout, and unavailable behavior.

## Tier 5: validate Nix and release artifacts

For current-host flake or packaging changes:

```sh
nix flake show --all-systems --no-update-lock-file '.?submodules=1'
nix flake check --no-update-lock-file --print-build-logs '.?submodules=1'
nix build --no-link --no-update-lock-file '.?submodules=1#default'
```

Compare candidate measurements without editing approvals. A mismatch can
indicate pending approval. Distinguish it from a build failure using the
[CI approval checks](../../../../services/opensecret/docs/nitro-deploy.md#ci-approval-checks).
`opensecret-eif-release.yml` builds and attests a candidate. Only an
authorized, environment-specific [release statement](../../../../services/opensecret/docs/release-statements.md)
workflow signs and publishes approvals. Follow [PCR compatibility](../../../../services/opensecret/docs/pcr-compatibility.md)
for signed history. Deployment requires separate authorization.

For EIF cache/workflow changes, follow
`docs/nitro-deploy.md#binary-caches-and-cold-run-validation`: preserve
FlakeHub OIDC for master and same-repository PRs, with forks and other manual
refs on the unprivileged GitHub cache path. Verify actual authentication,
custom-kernel substitution, and timing on fresh hosted ARM64 master and
same-repository PR runs, and check fork runs separately for cache misses and
cold-build duration; master does not guarantee a warm cache for forks.
Local store hits and skipped PR jobs cannot establish hosted cache performance
or cross-organization access.

Follow the [operator runbook](../../../../services/opensecret/docs/nitro-deploy.md)
for authorized release work on the supported Linux/ARM64 builder. PCR
mutation, signing, artifact transfer, KMS changes, enclave lifecycle, staging
and deployment each require explicit authority.
