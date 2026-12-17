# Sigstore platform field tickets

The ticket plan for [sigstore-platform](../design.md). Each file's frontmatter is canonical over this list. Hamster starts every available ticket once the user approves the plan.

This feature stacks on `feat/sigstore-rollout` (Maple PR #1903). Measure branch size and open the PR against `origin/feat/sigstore-rollout`, not the default branch. If #1903 has merged by close-out, rebase onto `master` first.

Expected size: about 700 changed lines for the whole feature, tests and fixtures included.

1. [001 — TypeScript SDK reports `platform`, and Research sets its hint](001-ts-sdk-platform.md) — planned.
2. [002 — Rust SDK reports `platform=rust`](002-rust-sdk-platform.md) — planned.
3. [003 — OpenSecret counts `platform` in release-verification aggregates](003-opensecret-platform-aggregates.md) — planned; depends on 001, 002.
