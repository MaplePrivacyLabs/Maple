# V3 session handshake tickets: clients

The ticket plan for the [V3 session handshake client design](../design.md).
Each file's frontmatter is canonical over this list. Hamster starts every
available ticket once the user approves the plan.

Expected size: about 3500 changed lines for the whole feature, tests included.

1. [001 — Rust SDK runs the X25519MLKEM768 key exchange and V3 key schedule](001-rust-key-exchange-and-schedule.md) — planned.
2. [002 — Rust SDK establishes sessions through `POST /v3/session`](002-rust-v3-session-client.md) — planned; depends on 001.
3. [003 — TypeScript SDK runs the X25519MLKEM768 key exchange and V3 key schedule](003-ts-key-exchange-and-schedule.md) — planned.
4. [004 — TypeScript SDK establishes sessions through `POST /v3/session`](004-ts-v3-session-client.md) — planned; depends on 003.
5. [005 — Maple Agent test harness answers `POST /v3/session`](005-agent-v3-test-harness.md) — planned; depends on 002.

001 and 003 start in parallel and touch disjoint files (Rust SDK vs TypeScript
SDK). 002 follows 001, 004 follows 003, and 005 follows 002 (running in
parallel with 004).

## Branch base and release gate

This branch is stacked directly on `origin/feat/v3-session-server` (PR #1791 at
`40abc6a5d`), so `services/opensecret/docs/transport-v2-protocol.md` §2,
`services/opensecret/src/transport_v2/testdata/`, and the live `/v3/session`
backend are all present in the checkout. For Hamster's start check, compare
against `origin/feat/v3-session-server` (`git log origin/feat/v3-session-server..HEAD`
holds only the design commit), not `origin/master`.

**Do not merge the resulting PR to `master` until PR #1791 has merged and every
production enclave serves `POST /v3/session`** ([D-005](../decisions.md#d-005--hold-merge-until-production-enclaves-serve-v3session)).
Once local end-to-end compatibility passes, PR #1791 merges and deploys first;
this branch then rebases onto `master` before merging.

## What every ticket shares

Read the repository guides before starting: the root `AGENTS.md`, `sdk/README.md`,
`sdk/rust/README.md`, and (for 005) `apps/maple-agent/AGENTS.md`. They win over
anything here that disagrees.

Run commands inside the owning Nix flake:

- Rust SDK unit tests: `nix develop --no-update-lock-file ./sdk`, then in
  `sdk/rust` compile tests first with
  `cargo test --locked --all-features --lib --no-run --timings` before running
  `cargo test --locked --all-features --lib <filter>`.
- TypeScript SDK unit tests: `nix develop --no-update-lock-file ./sdk`, then in
  `sdk` run `bun test <path> --timeout 30000`.
- Maple Agent unit tests (005): from `apps/maple-agent` in its pinned Nix
  shell, compile tests first with `--no-run --timings`, or run
  `just lane agent-lint` and `just lane agent-test` from the repository root.

Every crate denies warnings (`warnings = "deny"`). In 001, mark production V3
items that are not yet called until 002 lands with
`#[expect(dead_code, reason = "used by /v3/session in a later change")]` and
remove those markers in 002. Keep test-only helpers under `#[cfg(test)]`.

No ticket changes `/v2/request`, the V2 record encryption format, session
serialization (`SerializedTransportV2Session` version `2`), PCR approvals, SDK
package versions (`sdk/package.json` / `sdk/rust/Cargo.toml`), or
`apps/maple-auth/package.json`. Keep the existing V2 record interoperability
vector tests (`matches_backend_key_and_record_vectors` in Rust and
`matches the backend key and record vectors` in TypeScript) passing with their
ciphertext literals untouched.

## Checks for the whole feature

Once all five tickets have merged, the feature branch should pass:

- `just lane sdk-rust` and `just lane deps-sdk`
- `just lane sdk-ts`
- `just lane proxy` and `just lane deps-proxy`
- `just lane research-web`, `just lane research-rust`, and `just lane deps-research`
- `just lane agent-lint`, `just lane agent-test`, and `just lane agent-supply-chain`
- `just lane os-sdk-e2e` (live end-to-end check of both in-tree SDKs against the
  in-tree V3 OpenSecret backend; requires PostgreSQL on `127.0.0.1:5432` with
  the credentials in `scripts/ci/opensecret-sdk-e2e.sh` and binds port 3000, so
  run one at a time on a host)
- `just lane repo`

## Before the pull request

`docs/designs/v3-session-client/` is removed in the last commit before the pull
request ([D-006](../decisions.md#d-006--retire-the-design-directory-before-the-pull-request)).
The lasting contract remains
`services/opensecret/docs/transport-v2-protocol.md` §2.
