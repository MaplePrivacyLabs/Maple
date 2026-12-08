# V3 session handshake tickets: backend

The ticket plan for the [V3 session handshake](../design.md). Each file's
frontmatter is canonical over this list. Hamster starts every available ticket
once the plan is approved.

1. [001 — The protocol document specifies the V3 handshake](001-protocol-document.md) — planned.
2. [002 — The backend runs the X25519MLKEM768 key exchange](002-key-exchange.md) — planned.
3. [003 — The backend derives V3 session keys from a transcript](003-transcript-and-keys.md) — planned.
4. [004 — The backend answers a V3 client hello](004-client-hello.md) — planned; depends on 002, 003.
5. [005 — `POST /v3/session` creates a V2 session](005-session-route.md) — planned; depends on 004.

001, 002 and 003 start together and touch different files. 004 and 005 follow
in order because both build on the pieces before them.

## What every ticket shares

Read the repository guides before starting: the root `AGENTS.md`,
`services/opensecret/AGENTS.md`, and for tests the `validate-opensecret` skill
under `.agents/skills/`. They win over anything here that disagrees.

This is a backend change, and the root guide asks for an isolated linked Local
stack for it. Your workspace is expected to be one that was prepared for you:
when it carries generated guidance of its own, such as an `AGENTS.md` above the
repository checkout, read that first and use the stack it describes for any
check that needs a running backend or database. Leave its generated files,
ports and processes to the tool that owns them. The unit tests in these tickets
need no running backend.

Before the first build in a new checkout, from the repository root:

```sh
git submodule update --init services/opensecret/privatemode-public
```

Unit tests and lints run in the backend's pure CI shell, which starts no
PostgreSQL and writes no `.env`. From the repository root:

```sh
nix develop --no-update-lock-file './services/opensecret?submodules=1#ci'
cd services/opensecret
cargo test --locked --all-features <test path filter>
```

Before pushing, run the backend lane exactly as CI does, from the repository
root. It checks formatting, Clippy with warnings denied, and every unit test:

```sh
just lane os-rust
```

Clippy denies dead code. Tickets 002, 003 and 004 add items that nothing in
production calls until 005 lands. Mark those with
`#[expect(dead_code, reason = "used by /v3/session in a later change")]`, and
remove each marker in the ticket that starts using the item. Code only the
tests and the smoke client use is gated `#[cfg(test)]` instead.

No ticket changes `/v2/session` or `/v2/request` behavior, adds a rate limit or
counter, touches the SDKs under `sdk/`, or changes PCR approvals. The existing
vector test `deterministic_key_and_record_vector` in
`transport_v2/crypto.rs` must keep passing with its literals untouched.

## Checks for the whole feature

Once every ticket has merged, the feature branch should pass:

- `just lane os-rust`.
- `just lane deps-opensecret`, because 002 changes `Cargo.toml`.
- `just lane repo`, because 001 changes documentation.
- `just lane os-sdk-e2e`. Both in-tree SDKs still speak only `/v2/session`, so
  this run is the proof that the V2 handshake is untouched. It needs
  PostgreSQL on `127.0.0.1:5432` with the credentials in
  `scripts/ci/opensecret-sdk-e2e.sh`, and binds port 3000, so only one run fits
  on a host at a time.
- `bash scripts/test-recovery-flow.sh` from `services/opensecret`, which 005
  moves onto `/v3/session`.

## Before the pull request

`docs/designs/v3-session-server/` is removed in the last commit before the pull
request ([D-012](../decisions.md#d-012--the-design-directory-is-removed-before-the-pull-request)).
The protocol document from 001 is what stays.
