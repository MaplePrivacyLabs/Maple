# Sigstore fallback and platform field tickets

The ticket plan for [sigstore-platform](../design.md). Each file's frontmatter is canonical over this list. Hamster starts every available ticket once the user approves the plan.

This feature stacks on `feat/sigstore-rollout` (Maple PR #1903). Measure branch size against `origin/feat/sigstore-rollout`, not the default branch. At close-out, with the user's approval, fast-forward `feat/sigstore-rollout` to the reviewed tip instead of opening a new PR. If #1903 has merged by then, rebase onto `master` and open a PR.

Expected size: about 2300 changed lines for the whole feature against `origin/feat/sigstore-rollout`, including about 550 lines of design docs and tickets that close-out retires.

1. [001 — TypeScript SDK reports `platform`, and Research sets its hint](001-ts-sdk-platform.md) — in progress (built; Deslop passed; Ticket QA still to run).
2. [002 — Rust SDK reports `platform=rust`](002-rust-sdk-platform.md) — done.
3. [004 — TypeScript SDK falls back to the legacy PCR0 check](004-ts-sdk-fallback.md) — planned; depends on 001.
4. [005 — Rust SDK falls back to the legacy PCR0 check](005-rust-sdk-fallback.md) — planned; depends on 002.
5. [003 — OpenSecret counts `fallback` and `platform` in release-verification aggregates](003-opensecret-platform-aggregates.md) — planned; depends on 001, 002, 004, 005.
6. [006 — Final-review polish: fallback deadline and stale comments](006-final-review-polish.md) — planned; depends on 003, 004, 005. Added after the first final review.
