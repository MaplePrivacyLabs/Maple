# Passkey 2FA (Wave 1) tickets

The ticket plan for [passkey-2fa-core](../design.md). Each file's frontmatter is canonical over this list. Hamster starts every available ticket once the user approves the plan.

Expected size: about 10000 changed lines for the whole feature, tests included (including `services/opensecret/Cargo.lock` updates for `webauthn-rs-core = "=0.6.2"`).

1. [001 — Passkey data model, composite seed wrapping, and WebAuthn config](001-data-model-crypto-and-webauthn-config.md) — planned.
2. [002 — Thin passkey registration and two-step `/login/v2` flow](002-thin-passkey-register-and-login.md) — planned; depends on 001.
3. [003 — Minimal TypeScript SDK passkey path and local browser trial harness](003-ts-sdk-thin-path-and-trial-harness.md) — planned; depends on 002.
4. [004 — Reusable step-up ceremony and full passkey management CRUD](004-step-up-and-passkey-management.md) — planned; depends on 002, and waits on the user's live trial of 001–003.
5. [005 — Password change, recovery management, and V2 reset lifecycle for 2FA](005-password-and-recovery-lifecycle.md) — planned; depends on 004, and waits on the user's live trial of 001–003.
6. [006 — Security invariants and DB-tamper state-matrix test suite](006-security-invariants-and-tamper-tests.md) — planned; depends on 005, and waits on the user's live trial of 001–003.
7. [007 — Complete TypeScript SDK passkey APIs and remove trial harness](007-ts-sdk-full-and-cleanup.md) — planned; depends on 003 and 005, and waits on the user's live trial of 001–003.
8. [008 — Complete Rust SDK passkey APIs and transport stickiness](008-rust-sdk-passkey-and-stickiness.md) — planned; depends on 005, and waits on the user's live trial of 001–003.
