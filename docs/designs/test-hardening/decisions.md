# Test hardening decisions

Significant accepted choices for [test hardening](design.md). Proposals stay in
the design's open questions until accepted.

## D-001 — Test-only Python startup deadline

Accepted: 2026-12-16

**Choice:** The `maple-agent` Python tool tests build their runtime with a
60-second `startup_timeout`. The app's production default stays at 10 seconds.

**Why:** The flakes came from loaded test machines. As far as we know, no user
has hit the production deadline, so changing app behavior isn't justified.

**Tradeoff:** A real startup hang in tests takes longer to report. If users do
start hitting the deadline, the production default gets its own decision.

## D-002 — Recovery smoke runs as its own CI lane

Accepted: 2026-12-16

**Choice:** `recovery_smoke::encrypted_account_flow` runs through
`test-recovery-flow.sh` in a new `os-recovery-smoke` lane, selected with
`os-rust`. A release-checklist step was considered and rejected.

**Why:** The smoke broke at #1552 and stayed broken until #1825 because it
only ran by hand. A checklist step would catch that kind of break at release
time at best. A lane catches it on the PR that causes it. The script needs no
secrets, so it can run as is.

**Tradeoff:** Extra runner time on every OpenSecret Rust PR.

## D-003 — Out of scope: Research flake and Maple trust prompts

Accepted: 2026-12-16

**Choice:** The one-time `SessionsSettings.test.tsx` timeout isn't addressed.
The Maple "Trust this project?" prompt stalling delegated agents becomes its
own feature.

**Why:** The Research case is synchronous with nothing to fix, so we'll watch
for repeats instead. The trust prompt is a trust-model change that spans
Maple, Maple Dev Env, and Capstan, and it needs its own design.

**Tradeoff:** If the Research flake recurs, it needs a new look.
