# Development shell

Run these commands from `services/opensecret/` in the Maple monorepo. The
component retains its own `flake.nix`, `flake.lock`, and Rust toolchain.

In a managed checkout, use the owner's environment and lifecycle. For pure
checks, use `#ci`. The three guards are defensive here and disable stateful
hooks if you switch to the default shell.

```sh
OPENSECRET_DEV_POSTGRES=0 OPENSECRET_DEV_ENV=0 OPENSECRET_DEV_CONTAINERS=0 \
  nix develop --no-update-lock-file '.?submodules=1#ci' -c cargo fmt --all -- --check
```

For the full development toolchain, keep all three guards and omit `#ci`.
Without guards the default shell reuses **any** responding PostgreSQL server
on `localhost:$PGPORT` or starts `$PGDATA`. It can create a missing `.env`
from `.env.sample` and change Linux container configuration.

## Shell-hook controls

| Variable | Effect |
| --- | --- |
| `OPENSECRET_DEV_POSTGRES=0` | Do not inspect, initialize, or start PostgreSQL. |
| `OPENSECRET_DEV_ENV=0` | Do not create `.env`. |
| `OPENSECRET_DEV_CONTAINERS=0` | Do not configure Linux user-level container state. |
| `PGDATA` / `PGSOCKETS` / `PGPORT` | Select local PostgreSQL state, sockets, and listener. |
| `OPENSECRET_DEV_DATABASE_URL` | Set the database URL written into a newly generated `.env`. |
| `OPENSECRET_BIND_ADDR` | Select the backend listener instead of `127.0.0.1:3000`. |

Backend Rust CI and SDK integration use `'.?submodules=1#ci'`. This shell keeps
the same pinned Rust compiler and native build environment, PostgreSQL/Diesel
tools, and Python, without local container, credential, editor, or proxy tools.
It has no database startup, `.env` creation, container configuration, or secret
resolution hooks. Commands run inside the shell may still write to services.
See [SDK integration requirements](../../../docs/ci.md#sdk-integration-needs-an-isolated-host).

## Verify the local database

In managed checkouts, use the owner's database identity and lifecycle.
For concurrent standalone checkouts, choose distinct `PGDATA`, `PGSOCKETS`,
`PGPORT`, `DATABASE_URL` and backend bind addresses.

Before local startup or `just diesel-migration-run-local`, compare the
effective `DATABASE_URL` (host, port, role and database) with the intended
local target. Check for an exported override as well as the component's
`.env`. Keep the URL private. For a standalone TCP cluster, confirm `PGDATA`
belongs to this checkout. Use `lsof` to match its PostgreSQL process to
the loopback listener.

```sh
pg_ctl status -D "${PGDATA:?}" >/dev/null &&
  lsof -nP -a -p "$(head -n 1 "$PGDATA/postmaster.pid")" -iTCP:"${PGPORT:?}" -sTCP:LISTEN
```

Proceed only if the listener matches the URL and the role and database belong
to this checkout. A successful `pg_isready` alone cannot establish ownership.

For destructive tests use the [disposable database helper](../../../.agents/skills/validate-opensecret/references/checks.md#tier-2-prove-migrations-and-database-backed-tests).
It sets and checks the test targets. Tamper tests use
`AEAD_TAMPER_TEST_DATABASE_URL`. Recovery database tests use
`RECOVERY_TEST_DATABASE_URL` with the tamper URL as fallback. The separate
smoke below uses `RECOVERY_SMOKE_DATABASE_URL`. Checking `DATABASE_URL`
alone leaves those targets unverified.

## Recovery credential smoke

From this component, run:

```sh
bash scripts/test-recovery-flow.sh
```

Nix must be installed, but no manual shell setup is needed. The script enters
the pinned component Nix shell with the normal stateful hooks disabled, builds
this checkout, creates and migrates a private PostgreSQL cluster, and starts
the backend on an available loopback port. It runs the encrypted-HTTP client in
`src/recovery_smoke.rs`, preserving existing `.env`, PostgreSQL, and application
processes. Successful runs remove owned temporary state. Failed runs stop owned
processes and report the location of retained private logs and database files.

Coverage includes account creation, enrollment, preserving recovery, code reuse,
rotation, disablement, re-enrollment, destructive reset, legacy compatibility,
token lifecycle, invalid proof/code/payload scenarios, encrypted response
framing, and a scan of owned backend logs for generated secrets. It also injects
invalid stored recovery hash/envelope sizes and checks that recovery lookup and
completion return sanitized server errors without consuming the reset proof or
changing credentials. Restoring the fixture lets the same proof complete.

For an already running **disposable local backend**, set these environment
variables and run `bash scripts/test-recovery-flow.sh --existing`:

| Variable | Requirement |
| --- | --- |
| `RECOVERY_SMOKE_URL` | Backend URL using `http://127.0.0.1` and its port. |
| `RECOVERY_SMOKE_DATABASE_URL` | Fully migrated PostgreSQL database on `127.0.0.1`, named `opensecret_recovery_*`. |
| `ENCLAVE_SECRET_MOCK` | Matching local backend mock enclave secret. |
| `RECOVERY_SMOKE_LOG` | Optional backend log path to enable secret-leak assertions. |

Existing-backend mode modifies and deletes only its newly registered test users;
it does not start or stop that backend/database. Use `--help` for usage.

### Evidence limits

The real `/password-reset/request` route creates each reset row. Without email
credentials, the client replaces only its new test user's reset-code MAC with
a random known email-code fixture. The backend-created secret hash, proof
verification, completion, encryption, and persistence paths are exercised;
email delivery is not tested.

The client uses the backend's transport-v2 crypto/envelope primitives with local
mock attestation and transcript checks. It does not verify Nitro certificates
or exercise SDK/GUI integration. Production attestation/PCRs, external provider
delivery, deployed rate limits, and production log hygiene require separate
evidence. The migration down/up check runs before recovery enrollment; it does
not establish populated rollback safety, since the down migration rejects
existing recovery rows.

## Logging

`APP_MODE=local` writes line-buffered tracing to stdout so redirected `cargo run`
logs appear immediately. When `RUST_LOG` is unset the default is
`opensecret=debug`; set `RUST_LOG` to change it (production uses
`info,opensecret=debug`). Do not log secrets, tokens, decrypted bodies, or raw
provider payloads.

Non-success inference responses add `upstream_diagnostic` to the correlated
`Inference attempt failed` warning. The diagnostic reader retains at most 8 KiB
and waits at most 100 ms in total. It emits only allowlisted error codes/types
and fixed summaries for recognized errors, never a raw message excerpt. Unknown
text is suppressed; empty, truncated, invalid, interrupted, or timed-out bodies
have explicit diagnostic states. HTTP status and safe retry hints remain the
routing contract regardless of diagnostic availability. This applies to both
standard and attested inference transports; it does not add retries.

At INFO level, `Inference routing decision` records V2 alternate Auto choices
and sticky/fallback provider choices after the send-time route claim. Join its
request, execution and attempt IDs with response-start and terminal records;
the decision alone proves neither success nor client receipt. It includes the
selector mode, surface, workload, actual model/provider, reason/source, policy
versions and skipped Auto candidates with their typed reasons and retry hints,
without an account identifier. These are selection-time observations; a retained
sticky choice can have no skipped candidates and does not establish the preferred
model's health. Ordinary primary/weighted routing
remains at DEBUG, so INFO-only logs are not a complete traffic denominator.
