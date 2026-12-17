---
id: "004"
status: planned
depends_on: ["001"]
blockers: []
os: any
workload: heavy
---

# 004 — TypeScript SDK falls back to the legacy PCR0 check

## Outcome

With `requireReleaseVerification` unset or `false`, a TypeScript SDK session waits for the Sigstore check. On a pass, it proceeds without the legacy check. On a failure, it runs the legacy PCR0 check, and the session proceeds and reports `outcome=fallback` if that passes, or fails if it doesn't. Research runs every target in this mode, Development included.

## Scope

Included:

- In `sdk/src/lib/transportV2/client.ts`, replace the report-only path with fallback mode, following "Three outcomes, two modes" in the [design](../design.md#three-outcomes-two-modes):
  - Don't run `requireTrustedPcr0` before key exchange for an official (non-static-allowlist) policy. After key exchange, await the Sigstore result inside the existing establishment deadline. On `fail`, run `requireTrustedPcr0` (through the existing `dependencies` seam) and let it decide.
  - Remove the background observation path: the `void verification.then(...)` latch and anything that only it uses. The report now always rides the session's first request.
  - Enforced mode (`requireReleaseVerification: true`) and static-allowlist policies behave exactly as before.
  - The deadline running out while Sigstore is pending fails establishment, as enforced mode does today. Don't add a Sigstore timer.
- `formatReleaseVerificationReport` in `sdk/src/lib/releaseEvidence/reportHeader.ts` writes `outcome=fallback` for a failed result, with `reason` as today. It never writes `fail`. Update its doc comment.
- Keep the sanitized local log line for each outcome, and make it say when the session fell back.
- Update JSDoc for `requireReleaseVerification` in `sdk/src/lib/pcr.ts`, and any SDK README text that describes report-only, so `false` reads as fallback.
- Regenerate `sdk/test/fixtures/release-verification-headers/ts.json` with `UPDATE_RELEASE_VERIFICATION_HEADERS=1`. Both `pass` and `fallback` must appear. Keep ticket 001's platform cases and its distinctness check.
- In Research, `openSecretClientConfig()` (`apps/maple-research/frontend/src/config/openSecretClientConfig.ts`) passes `requireReleaseVerification: false` for every environment. Leave a one-line comment that fallback comes first for every target and each target enforces separately later. Update `openSecretClientConfig.test.ts`.

Out of scope:

- The Rust SDK and its consumers (005).
- OpenSecret and its docs (003).
- How the legacy check works, the session-policy version, and stored-session handling.
- Hosted Auth (`apps/maple-auth`).

## Dependencies and decisions

Depends on 001, because both edit `client.ts`, `reportHeader.ts`, `ts.json` and `openSecretClientConfig.ts`. Follows the [design](../design.md), [D-004](../decisions.md#d-004--sigstore-first-legacy-pcr0-check-as-the-fallback) and [D-005](../decisions.md#d-005--false-means-fallback-no-new-mode-option). The design's "Boundaries and trust" says the downgrade from a forced Sigstore failure to the legacy check is accepted; don't add defenses against it.

## Implementation plan

1. Restructure establishment in `client.ts` for fallback mode, and delete the report-only latch.
2. Change the formatter's outcome and regenerate the fixture.
3. Update the Research config and its test.
4. Update the docs and JSDoc.

## Acceptance criteria

- [ ] Unit tests with stubbed dependencies cover each path:
  - Sigstore pass: the session is returned and `requireTrustedPcr0` is never called.
  - Sigstore fail, legacy pass: the session is returned, the legacy check was called once, and the first request carries `outcome=fallback` with the Sigstore category as `reason`.
  - Sigstore fail, legacy fail: establishment rejects with the legacy error, and no session is returned.
  - Sigstore still pending at the deadline: establishment rejects.
- [ ] Enforced mode is unchanged: a Sigstore failure rejects without calling the legacy check. The static-allowlist policy still runs only its allowlist. The existing tests for both still pass.
- [ ] The report goes on the session's first request in both outcomes. No code path latches a report after the session is returned.
- [ ] `ts.json` is regenerated from the real formatter. It contains `outcome=pass` and `outcome=fallback`, never `outcome=fail`, and every header still ends in a `platform=` value.
- [ ] Research's `openSecretClientConfig()` returns `requireReleaseVerification: false` for development and production, with a test for each.
- [ ] Formatter, typecheck and build are clean. The code is readable to a maintainer, with one concern per commit.

## Validation plan

- TS SDK, inside `nix develop --offline --no-update-lock-file ./sdk` from `sdk/`:

  ```sh
  bun run format:check
  bun run build
  bun test --timeout 30000 src/lib/test/*.test.ts
  ```

  `src/lib/test/integration/*` needs live credentials; leave it to cross-OS QA. If the shared Bun cache fails on a stale `tuf-browser` checkout, install with a private cache and delete it afterward, as ticket 001 did.
- Research frontend, inside `nix develop --offline --no-update-lock-file .#ci`: typecheck, and run the `openSecretClientConfig` tests.

## Results

Not started.
