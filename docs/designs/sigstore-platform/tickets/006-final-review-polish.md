---
id: "006"
status: planned
depends_on: ["003", "004", "005"]
blockers: []
os: any
workload: heavy
---

# 006 — Final-review polish: fallback deadline and stale comments

## Outcome

The TypeScript SDK's legacy fallback check respects the session establishment deadline, and no comment or README in either SDK still describes the old report-only behavior.

## Scope

Included:

- In `sdk/src/lib/transportV2/client.ts`, `settleReleaseVerificationWithFallback` (or wherever the legacy PCR0 fallback runs after a Sigstore failure): after the legacy check resolves, check the establishment deadline again (for example `deadline.throwIfAborted()` / `timeoutController.signal.throwIfAborted()`, matching the surrounding code). A legacy check that finishes after the deadline must fail the handshake with the same timeout error the other deadline checks raise, not open a session. Add a unit test: short deadline, legacy check resolving after it, handshake rejects and no session opens.
- `sdk/src/lib/releaseEvidence/observe.ts` lines 2-9: the module comment still says "Report-only observation" and "Nothing here can change whether the session is accepted". Rewrite it to describe fallback mode: Sigstore runs first, a pass skips the legacy check, a failure falls back to it (design "The approach").
- `sdk/src/lib/pcr.ts` lines 97-98: public JSDoc on `PcrConfig` says official policies run release verification "after the PCR gate passes". The order is now the reverse; fix it.
- `sdk/rust/README.md`: the line "neither key falls back to the other" (about environments) now reads confusingly next to the release-verification fallback. Reword it the way the TS README already did.

Out of scope:

- Rust `ReleaseVerificationLatch` `Clone`/`Arc` and `verify_release_now` cleanup (recorded as an open question at close-out).
- Moving `requireWellFormedPcr0` earlier in fallback mode.
- Any change to header format, fixtures, OpenSecret, or apps.

## Dependencies and decisions

Follows the [design](../design.md) and D-004/D-005. Comes from the final review at `4e7182f73` (notes 1, 3 and 6), approved by the user on 2026-12-18.

## Implementation plan

1. Add the deadline check after the legacy fallback plus its test.
2. Fix the two TS comments and the Rust README line.

## Acceptance criteria

- [ ] A legacy fallback check that resolves after the establishment deadline rejects the handshake with the deadline error, proven by a new unit test; a legacy check that resolves in time still opens the session (existing tests).
- [ ] `grep -rn "Report-only\|report-only" sdk/src` finds nothing that describes current behavior.
- [ ] `PcrConfig` JSDoc states the real order: release verification first, legacy PCR0 check only on fallback.
- [ ] `sdk/rust/README.md` no longer says "neither key falls back to the other".
- [ ] Format and tests clean, one concern per commit.

## Validation plan

Inside `nix develop --offline --no-update-lock-file ./sdk`, from `sdk/`, with a private `BUN_INSTALL_CACHE_DIR` (the shared Bun cache on agent-node is stale) and `VITE_OPEN_SECRET_API_URL` set to any dummy value for the test preload:

```sh
bun install --frozen-lockfile
bun run format:check
bun run build
bun test --timeout 30000 src/lib/test/*.test.ts
```

No Rust build is needed for the README-only change. No end-to-end tests.

## Results

Not started.
