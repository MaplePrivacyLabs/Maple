# Sigstore Rollout tickets

The ticket plan for [sigstore-rollout](../design.md). Each file's frontmatter is canonical over this list. Hamster starts every available ticket once the user approves the plan.

Expected size: about 2300 changed lines for the whole feature, tests included.

1. [001 — OpenSecret bounded diagnostics for `x-maple-release-verification`](001-opensecret-release-verification-diagnostics.md) — planned.
2. [002 — TypeScript SDK header latch and opt-in release-verification enforcement](002-ts-sdk-header-latch-and-opt-in-enforcement.md) — planned.
3. [003 — Rust SDK header latch and opt-in release-verification enforcement](003-rust-sdk-header-latch-and-opt-in-enforcement.md) — planned.
4. [004 — Enable Dev release-verification enforcement in first-party apps and proxy](004-enable-dev-enforcement-in-first-party-apps.md) — planned; depends on 002, 003.
5. [005 — End-to-end gateway and SDK wire-contract integration tests](005-gateway-sdk-wire-integration-tests.md) — planned; depends on 001, 002, 003.
6. [006 — Generate the wire-contract headers from the real SDKs, and fix the older CloudWatch queries](006-wire-fixtures-and-diagnostics-queries.md) — planned; depends on 005. Added after the final review.
