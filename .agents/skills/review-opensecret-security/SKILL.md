---
name: review-opensecret-security
description: Review backend trust boundaries, encryption, identity, provider access, logged data and Nitro, KMS or PCR claims.
---

# Review OpenSecret security

Review source and diffs read-only unless asked to implement changes.
Read the [root guide](../../../AGENTS.md) and [backend guide](../../../services/opensecret/AGENTS.md).
Backend paths are relative to `services/opensecret/`. Use its pinned shell
for backend checks.

## Establish the comparison

Confirm the intended base, revision, submodules and local work. For a PR
against `origin/master` inspect the committed diff and any staged, unstaged
and untracked changes from the monorepo root.

```sh
git status --short --branch --untracked-files=all
git submodule status
git diff origin/master...HEAD --
git diff --cached --
git diff --
git diff --check origin/master...HEAD --
git diff --cached --check
git diff --check
```

Include relevant ignored inputs, generated files, migrations, CI, Nix and
lockfiles without exposing secrets. Trace each changed value through authority,
decryption, persistence, external calls, response encryption, errors and logs.

Base the diff verdict on issues the change introduces, materially worsens
or newly relies on. Label baseline issues separately and include them only
when relevant or requested. Mark uncertain comparisons provisional.

## Map the boundary

Identify every link the change crosses:

- client to the OpenSecret enclave and encrypted session;
- router to user, API-key, OAuth, project, and record authority;
- enclave plaintext to host-visible persistence, metadata, errors, or logs;
- OpenSecret to external model, web, OAuth, email, billing, or flag APIs;
- enclave to its parent over VSOCK for credentials, secrets, and logs;
- source and Nix build to EIF/PCR evidence, KMS policy, and deployment.

Client attestation of OpenSecret and OpenSecret’s attested connection to an
upstream enclave prove different links. Local mock attestation proves protocol
shape, not Nitro or production trust.

## Review end to end

For the changed boundary, answer:

1. What authenticated identity or capability authorizes the operation, and
   where is project/record ownership enforced?
2. Who owns each key, plaintext value, persisted row, provider credential, and
   policy decision? Is that authority ever taken from untrusted input?
3. Where are size, count, time, concurrency, expiry, replay, cancellation, and
   cleanup bounds enforced on success and failure paths?
4. What crosses into host-visible storage, metadata, logs, errors, parent
   services, or external APIs? Is it necessary, bounded, and sanitized?
5. Can client, model, provider, database, or parent-instance data gain URL,
   identity, routing, key, or execution authority?
6. Are ambiguous retries, partial streams, disconnects, and restarts safe for
   persistence, usage, and external side effects?
7. Does the change alter a shared SDK/client protocol, persisted format,
   provider contract, or deployment trust claim? What compatibility and
   rollback path is required?

Apply these OpenSecret-specific invariants:

- An encryption session is transport state, not identity or authorization.
- JWT, API-key, OAuth, user-key, and enclave/system-key domains are not
  interchangeable.
- Ownership checks precede decryption or mutation; query scoping is part of
  authorization.
- Provider and model output is untrusted. Provider choice, credentials, cache
  namespaces, URL provenance, and SSRF policy remain backend-owned.
- Sensitive or user-controlled plaintext must not enter logs or public errors.
  Safe metadata is bounded and allowlisted.
- A changed ciphertext format needs explicit versioning, compatibility,
  rollback, and access to the owning key; ordinary startup lacks user keys.
- Shared protocol changes require coordinated review of the monorepo-root
  `sdk/` source and the dependency actually resolved by each affected Maple
  application path. Its manifest and lockfile select a published SDK or local
  source; do not treat in-tree SDK validation as proof for a consumer pinned
  to different source. Follow the [SDK consumer version policy](../../../docs/sdk-publishing.md#consumer-version-policy)
  when reviewing the selected versions and compatibility boundaries.

Use `$change-opensecret-api` or `$change-opensecret-provider` for the detailed
contract procedure rather than duplicating it here.

## Match claims to proof and authority

Label each claim **source-confirmed**, **test-confirmed**, **build-confirmed**,
**live-confirmed**, **inferred** or **unverified**. Name the evidence and
assumptions. Use `$validate-opensecret` for affected tiers. Rust tests show
local behavior, Nix checks cover build inputs, and EIF comparison establishes
measurements. Claims about deployed code, KMS/IAM, parent services, provider
behavior or client trust require evidence from the actual environment.

### Check EIF approval and cache boundaries

For build, CI or trust changes, follow the [approval rules](../../../services/opensecret/docs/nitro-deploy.md#ci-approval-checks)
and [cache policy](../../../services/opensecret/docs/nitro-deploy.md#binary-caches-and-cold-run-validation).
Check that `scripts/ci/plan.py` and `ci.yml` agree on `os-eif` eligibility.
Distinguish candidate measurements from approval comparisons. Verify event,
ref, head repository and cache provenance for jobs with OIDC access. Missing
head metadata and forks must never qualify for trusted writes.

Check [PCR compatibility](../../../services/opensecret/docs/pcr-compatibility.md)
and [signed statements](../../../services/opensecret/docs/release-statements.md)
separately. A match grants no release authority. Inspect recipe side effects.
Require explicit authorization for PCR or history edits, signing, KMS/IAM
changes, shared or remote migrations, artifact transfer, enclave or remote service
lifecycle, secret writes, staging, deployment and releases.

## Report the review

Lead with the verdict and prioritized diff findings. For each finding, state:

- evidence class and exact file or symbol;
- affected boundary and required preconditions;
- concrete impact without incident language;
- invariant or design change required;
- regression proof and client/deployment coordination still needed.

Then list commands run, omitted or unavailable checks, and residual uncertainty.
If there are no findings, name the boundaries reviewed without implying that
uninspected systems are secure. Keep revision-specific observations in the
review output; promote only durable methods back into repository guidance.
