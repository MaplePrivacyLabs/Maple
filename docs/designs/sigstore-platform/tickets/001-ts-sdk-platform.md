---
id: "001"
status: planned
depends_on: []
blockers: []
os: any
workload: heavy
---

# 001 — TypeScript SDK reports `platform`, and Research sets its hint

## Outcome

Every `x-maple-release-verification` report from the TypeScript SDK ends with a sixth field, `platform=<value>`. Research sends `ios`, `android`, `desktop`, or a web bucket that matches where it's running. Hosted Auth and other consumers that pass no hint get a web bucket from `User-Agent`.

## Scope

Included:

- A public `ClientPlatform = "web" | "desktop" | "ios" | "android"` type, exported like `ClientApp`. Add an optional `clientPlatform` prop on `OpenSecretProvider` and pass it through the same plumbing `clientApp` uses: `sdk/src/lib/main.tsx` → `api.setApiUrl` → the transport runtime and client.
  - An invalid value from a JavaScript caller throws at setup, the way `snapshotClientApp` does.
- Resolve the reported value once, at configuration, following "TypeScript SDK" in the [design](../design.md#typescript-sdk):
  - `desktop`, `ios` and `android` report as given.
  - `web` or no hint goes through the `User-Agent` mapping to `web-safari`, `web-firefox`, `web-chromium`, or `other`.
  - No `navigator`, or a non-string UA, reports `other`.
- `formatReleaseVerificationReport` in `sdk/src/lib/releaseEvidence/reportHeader.ts` appends `platform=<value>` as the last field.
- Regenerate `sdk/test/fixtures/release-verification-headers/ts.json` with `UPDATE_RELEASE_VERIFICATION_HEADERS=1` through the existing `sdk/src/lib/test/releaseVerificationHeaders.test.ts`. Extend its inputs with:
  - each hint;
  - for no hint, one real `User-Agent` string per web bucket: desktop Chrome, desktop Firefox, macOS Safari, and iOS Chrome (`CriOS`);
  - one string that matches nothing.
  Keep the existing source, app and failure-category coverage. Cross the new platform cases with a small set of those, not the full product.
- In Research, `openSecretClientConfig()` (`apps/maple-research/frontend/src/config/openSecretClientConfig.ts`) sets `clientPlatform` from `apps/maple-research/frontend/src/utils/platform.ts`:
  - Tauri iOS maps to `ios`.
  - Tauri Android maps to `android`.
  - Tauri desktop maps to `desktop`.
  - Everything else maps to `web`.
- Update the SDK README or JSDoc where `clientApp` is documented, so `clientPlatform` sits next to it.

Out of scope:

- The Rust SDK (002).
- OpenSecret and its docs (003).
- Hosted Auth (`apps/maple-auth`) needs no change.
- No version-number or UA detail beyond the bucket.
- Don't change enforcement, latch timing, or the session format.

## Dependencies and decisions

None. Follows [design](../design.md) and [D-001](../decisions.md#d-001--app-hint-first-user-agent-bucket-as-the-fallback). The gateway already ignores unknown keys, so this works against today's OpenSecret before 003 lands.

## Implementation plan

1. Add `ClientPlatform` and its validator beside `ClientApp` in `sdk/src/lib/clientApp.ts` (or a sibling module), plus a small pure UA-to-bucket function with unit tests.
2. Thread `clientPlatform` alongside `clientApp`, and pass the resolved bucket to `formatReleaseVerificationReport` from `#withReleaseVerificationReport` in `sdk/src/lib/transportV2/client.ts`.
3. Regenerate the fixture and update tests that assert exact header strings.
4. Set `clientPlatform` in Research's `openSecretClientConfig()`, and cover each of the four mappings in `openSecretClientConfig.test.ts`.

## Acceptance criteria

- [ ] Each hint reports as specified. With no hint or `web`, each sample UA lands in the expected bucket, and the unmatched one in `other`. Unit tests cover these, plus no `navigator`.
- [ ] An invalid `clientPlatform` from JavaScript throws at setup.
- [ ] The raw `User-Agent` never appears in any header or log the SDK writes. A test asserts the report contains only the bucket.
- [ ] `ts.json` is regenerated from the real formatter. Every header ends in `platform=<one of the eight values>`, and the fixture test fails if the formatter changes without regeneration.
- [ ] Research's `openSecretClientConfig()` returns `clientPlatform` `ios`, `android`, `desktop` or `web` for the matching runtime, with a test for each.
- [ ] Formatter, typecheck and build are clean. The code is readable to a maintainer, with one concern per commit.

## Validation plan

- TS SDK, inside `nix develop --offline --no-update-lock-file ./sdk` from `sdk/`:

  ```sh
  bun run format:check
  bun run build
  bun test --timeout 30000 src/lib/test
  ```

- Research frontend, inside `nix develop --offline --no-update-lock-file .#ci`: typecheck, and run the `openSecretClientConfig` tests.

## Results

Not started.
