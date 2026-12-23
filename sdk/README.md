# Maple SDKs

This directory contains the TypeScript/React, Rust and Python clients for
Maple. They establish attested, end-to-end encrypted sessions with an
OpenSecret backend.

The developer/platform API remains part of the TypeScript SDK for internal
OpenSecret workflows. This repository does not maintain or deploy a separate
documentation website; keep behavior documentation close to the exported code
and tests.

## Repository layout

- `src/` — `@mapleai/sdk`, including the React providers, encrypted API
  client, attestation policy, model/conversation APIs, and internal developer
  platform client.
- `rust/` — the `maple-sdk` crate, imported as `maple_sdk` by native clients.
- `python/` — the `maple-sdk` Python distribution, imported as `maple_sdk`.
  Its native extension builds the Rust SDK from `rust/`.
- `docs/PLATFORM.md` — internal developer/platform API notes.
- the `sdk-ts`, `sdk-rust`, `sdk-python` and `deps-sdk` lanes in the root
  `scripts/ci/lanes.py` — SDK and supply-chain validation for
  this directory, run by the root `ci.yml` workflow.

Research native clients, Maple Work and the standalone proxy build `sdk/rust`.
Each Cargo root patches the proxy's compatible registry requirement to that
path so each desktop host and its embedded proxy share one SDK. Research
also uses the Rust SDK for mobile authentication without the proxy.
The Research frontend builds the in-tree TypeScript SDK via `file:` while
Maple Auth pins a published package. See the
[consumer version policy](https://github.com/MaplePrivacyLabs/Maple/blob/master/docs/sdk-publishing.md#consumer-version-policy).

## Client application attribution

First-party clients can identify their host application with `chat`, `proxy`, or
`work`. The TypeScript provider accepts `clientApp`:

```tsx
<OpenSecretProvider apiUrl={apiUrl} clientId={clientId} clientApp="chat">
  {children}
</OpenSecretProvider>
```

The Rust client exposes the same values through `ClientApp`:

```rust,ignore
use maple_sdk::{ClientApp, OpenSecretClient};

let client = OpenSecretClient::new(api_url)?.with_client_app(ClientApp::Work);
```

An embedded proxy retains its host application's identity: Chat uses `chat`,
Work uses `work`, and the standalone proxy uses `proxy`. Each application can
use either account or API-key credentials. Generic SDK clients omit attribution
unless configured; old or unrecognized values remain unattributed.

The SDK sends `x-maple-client-app` inside Transport V2's encrypted logical
headers. A configured identity replaces conflicting caller-provided values.
The backend also records this coarse `client_app` label on durable sessions so
users can distinguish Maple Research (`chat`), Maple Work (`work`), and Maple
Proxy (`proxy`) in session audit lists without storing IP addresses, User-Agent
strings, or geolocation. This is client-reported metadata, independent of
authentication, authorization, pricing, funding pools, and provider selection.

Roll out backend attribution handling and provider-header filtering before
enabling client emission. Older backends accept the logical header but may
forward it to inference providers. No Transport V2 metadata-version change is
required, and changing SDK source does not publish a package or update an
installed application.

The TypeScript provider also accepts `clientPlatform` (`web`, `desktop`, `ios`,
or `android`) for release verification counts:

```tsx
<OpenSecretProvider apiUrl={apiUrl} clientId={clientId} clientApp="chat" clientPlatform="ios">
  {children}
</OpenSecretProvider>
```

`desktop`, `ios`, and `android` are reported as given. With `web` or no hint,
the SDK reports the browser engine from `navigator.userAgent` as `web-chromium`,
`web-safari`, or `web-firefox`, and anything else as `other`. Only that bucket
leaves the SDK, never the `User-Agent` itself. Native shells should pass the
hint, because their web views look like ordinary browsers.

## Package identity migration

The npm and crates.io names are `@mapleai/sdk` and `maple-sdk`, first published at
TypeScript version 3.5.2 and Rust version 3.6.2. Their versions and publication
remain independent of Maple application releases.

The rename preserves the exported API, including `OpenSecretProvider`,
`useOpenSecret`, `OpenSecretDeveloper` and `OpenSecretClient`. OpenSecret remains
the backend name. Backend URLs, configuration variables, signed-PCR verification
and encrypted transport retain their existing contracts. Existing published
`@opensecret/react` and `opensecret` packages remain available to older consumers.

## Version 4 upgrade

The TypeScript and Rust SDKs use Transport V2 starting at `4.0.0`. Version 4
requires a backend with Transport V2 support and does not fall back to V1. Applications
upgrading from V1 must establish a new session and ask existing users to sign in
again. Native authentication and hosted OAuth callbacks must use the matching
V2 flows; updating only one side of that handoff is insufficient.

The TypeScript, Rust and Python SDKs and the Maple app publish independently.
[`package.json`](https://github.com/MaplePrivacyLabs/Maple/blob/master/sdk/package.json) and
[`rust/Cargo.toml`](https://github.com/MaplePrivacyLabs/Maple/blob/master/sdk/rust/Cargo.toml)
declare the in-tree SDK versions. Check each consumer's manifest and lockfile
for the actual source and test registry-pinned consumers against their
selected package. See the [publishing guide](https://github.com/MaplePrivacyLabs/Maple/blob/master/docs/sdk-publishing.md).

## Security model

For non-local endpoints, all three SDKs require HTTPS, verify AWS Nitro attestation,
and enforce an environment-scoped PCR0 trust policy before completing key
exchange. The SDKs bundle environment-specific PCR0 trust roots and the
verification key used to authenticate signed remote history entries.

Mock attestation is limited to exact loopback development endpoints (plus the
documented Android emulator alias in the Rust SDK). Do not weaken attestation,
PCR0 validation, or encrypted transport to accommodate a caller.

Certificate validity is checked against the device clock, as AWS specifies,
after the chain and COSE signatures are verified. `notBefore` gets a
five-minute leeway (`ATTESTATION_NOT_BEFORE_LEEWAY_MS` in both SDKs) because
the enclave leaf certificate is issued without backdating and re-issued about
every 2 h 45 m, so a device clock a few seconds slow used to fail right after
each re-issue. `notAfter` is strict: a fast device clock is bounded by the
leaf's remaining validity (15 minutes to 3 hours), and freshness itself comes
from the per-handshake nonce. A failure raises `AttestationClockSkewError`,
whose message compares the device clock with the document's signed timestamp
and tells the user to check the device's date, time and time zone; the OAuth
handlers rethrow it instead of a generic provider failure.

The SDKs use operating-system or Web Crypto randomness for keys, nonces, and
session material. Never substitute deterministic or convenience randomness in
production paths.

### Transport V2 session recovery

Managed SDK requests can resend the original logical operation once after a
fresh, verified attestation handshake, only on outer HTTP `400` with exactly
`x-opensecret-error-contract: 1` and `x-opensecret-error-code` equal to
`session_not_found` or `request_decryption_failed`. The backend marks only an
actually missing/expired session or failed AEAD authentication of the incoming
request, before application dispatch. The resend uses a new session and request
ID and applies to mutations and inference as well as reads.

These outer hints are unauthenticated. As with V1's best-effort recovery, an
intermediary can forge one after the original operation executed and cause a
duplicate under the new session. Per-session replay protection does not
guarantee cross-session at-most-once execution; use application-level
idempotency when needed.

Response decryption/framing failures, network failures, timeouts, partial
streams, redirects, generic `400`/`503`, and ordinary application errors do not
trigger automatic resend. Prepared native-handoff redemption and session-bound
OAuth callbacks require restarting their flows. There is no V1 fallback, and
credentials remain inside encrypted requests. Token refresh remains proactive
and coalesced; an authenticated expired-access response may refresh credentials
for future operations without resending the failed operation.

## TypeScript/React SDK

Install the published version selected for your application and backend. The
`4.0.0` pin below illustrates the command; it is not a current-version claim:

```sh
bun add --exact @mapleai/sdk@4.0.0
```

Wrap the application with `OpenSecretProvider` and supply the backend URL and
project/client ID from the environment you selected. The SDK requires both
values; it does not select a backend for you.

| Environment | Backend configuration | Authentication for validation |
| --- | --- | --- |
| Local | Actual HTTP loopback URL and port, with the project ID registered in that backend | Local email/password or guest fixtures; ordinary local validation does not require provider OAuth |
| Hosted development | HTTPS development backend, its project ID, and `pcrConfig.environment = "development"` | A valid account in that development backend |
| Production | HTTPS production backend, its project ID, and production PCR policy | Intentionally selected production account and flow |

The client's API URL, PCR policy, browser OAuth origin, and callback scheme are
separate settings. Pointing the API at loopback does not change a consuming
app's hosted OAuth origin. Select a compatible auth flow in that app before
validation. Keep secrets out of public frontend build configuration.

```tsx
import { OpenSecretProvider } from "@mapleai/sdk";
import type { ReactNode } from "react";

export function AppProviders({
  children,
  apiUrl,
  clientId,
  pcrEnvironment
}: {
  children: ReactNode;
  apiUrl: string;
  clientId: string;
  pcrEnvironment: "production" | "development";
}) {
  return (
    <OpenSecretProvider
      apiUrl={apiUrl}
      clientId={clientId}
      pcrConfig={{ environment: pcrEnvironment }}
    >
      {children}
    </OpenSecretProvider>
  );
}
```

Use `useOpenSecret` for authentication, encrypted application APIs,
conversations, inference, and account operations. Internal developer tooling
uses `OpenSecretDeveloper` and `useOpenSecretDeveloper`; preserve that surface
when changing the public exports.

### OAuth callback selection (4.1.0)

The three browser initiation methods accept an optional final callback URL:

```ts
const os = useOpenSecret();
await os.initiateGoogleAuth(inviteCode); // Existing provider default.
await os.initiateGoogleAuth(inviteCode, `${window.location.origin}/auth/google/callback`);
await os.initiateGitHubAuth(inviteCode, `${window.location.origin}/auth/github/callback`);
await os.initiateAppleAuth(inviteCode, `${window.location.origin}/auth/apple/callback`);
```

The SDK forwards a supplied URL unchanged as `redirect_url`. An omitted
argument preserves the request shape. The backend requires an exact match.

- Local platform settings accept `additional_redirect_urls?: string[] | null`.
  When supplying the provider object, omit the field or use `null` to keep
  the list. Use `[]` to clear it.
- Dev and Prod compile the [callback list](https://github.com/MaplePrivacyLabs/Maple/blob/master/services/opensecret/docs/oauth-callbacks.md#hosted-configuration)
  into the enclave. Changes require a release. Hosted OAuth settings are
  read-only.

Register the URL with the provider and verify backend support before
selecting a non-default callback. An older backend ignores
the new field and uses its default; the SDK does not silently retry with a
different callback. Native Apple sign-in and the Rust SDK are unchanged.

### Signup verification (4.5.0)

`signUp`, `signUpGuest`, `handleGitHubCallback`, `handleGoogleCallback`, and
`handleAppleCallback` on `useOpenSecret()` accept a trailing optional
`SignupVerificationOptions` object:

```ts
import {
  SIGNUP_VERIFICATION_FAILED_CODE,
  SIGNUP_VERIFICATION_UNAVAILABLE_CODE,
  useOpenSecret,
  type SignupVerificationOptions
} from "@mapleai/sdk";

const os = useOpenSecret();
const verification: SignupVerificationOptions = {
  turnstileToken: token,
  turnstileClientStatus: "ok"
};

await os.signUp(email, password, inviteCode, name, verification);
await os.signUpGuest(password, inviteCode, verification);
await os.handleGitHubCallback(code, state, inviteCode, verification);
await os.handleGoogleCallback(code, state, inviteCode, verification);
await os.handleAppleCallback(code, state, inviteCode, verification);
```

Each field is serialized (`turnstile_token` and `turnstile_client_status`) only
when it is a non-empty string, so callers that omit `options` or pass empty
strings send the same wire body as before. The SDK does not hold a Turnstile
key, load the widget, or contact Cloudflare itself.

When any of the five calls rejects from a backend response, the thrown `Error`
exposes the HTTP `status` and, when the backend sends `x-opensecret-error-code`,
that value as `code`:

- `SIGNUP_VERIFICATION_FAILED_CODE` (`"signup_verification_failed"`):
  `"We couldn't verify this sign-up. Please try again."`
- `SIGNUP_VERIFICATION_UNAVAILABLE_CODE` (`"signup_verification_unavailable"`):
  `"Sign-up verification is temporarily unavailable. Please try again in a few minutes."`

Existing callback error mappings (`User exists`, `Email already registered`,
`Invalid invite code`, `User not found`, and the generic fallback) keep their
messages and now carry `status` and `code` as well.

### Durable sessions

Signed-in users can audit and revoke durable sessions across devices and
managed hosts via the `/v1/sessions` endpoints. Both standalone exports
(`fetchSessions`, `revokeSession`, `revokeOtherSessions`) and matching methods
on `useOpenSecret()` (automatically bound to the signed-in user) are available:

```ts
import { useOpenSecret, type SessionSummary } from "@mapleai/sdk";

const os = useOpenSecret();

// GET /v1/sessions — active and recent (90-day) user and managed-host sessions
const { sessions } = await os.fetchSessions();

// Prefer server-computed `is_active` when present to avoid local clock skew
const active = sessions.filter((s: SessionSummary) =>
  typeof s.is_active === "boolean"
    ? s.is_active
    : s.revoked_at === null && Math.floor(Date.now() / 1000) < s.inactivity_expires_at
);

// POST /v1/sessions/:session_id/revoke — revoke one user or managed-host session
await os.revokeSession(targetSessionId);

// POST /v1/sessions/revoke-others — sign out all other user sessions (and pre-rollout
// legacy tokens) while keeping the current session; set `include_managed_hosts: true`
// to revoke managed-host sessions as well (defaults to `false`)
await os.revokeOtherSessions({ include_managed_hosts: false });
```

`SessionSummary` exposes `session_id`, `category` (`"user" | "managed_work_host"`),
`is_current`, `is_active` (optional boolean for compatibility with older backends;
prefer it over local timestamp comparisons when defined), `client_app` (populated
from `clientApp` / `x-maple-client-app` on sign-in, or `"managed_work_host"`),
`device_name`, `host_public_key`, `approved_at`, `last_refreshed_at`,
`inactivity_expires_at`, `absolute_expires_at`, `revoked_at`, and
`revocation_reason`.

### System One decisions

`systemOne` answers typed questions (`noul`, `choice`, `score`) about a JSON
state with probabilities instead of text (`POST /v1/systemone`). `model` is
`glm-5-3-flash` by default (Continuum, calibrated, takes `images`) or one of
Tinfoil's `decision-small`, `decision-medium` and `decision-large` (text only,
up to 26 options per choice). It uses the signed-in session, or an API key
through `options.apiKey`; `useOpenSecret().systemOne` is the same function:

```ts
import { systemOne, SystemOneError } from "@mapleai/sdk";

try {
  const { answers } = await systemOne({
    state: { ticket: "Charged twice, need a refund today." },
    questions: {
      is_urgent: { type: "noul", instructions: "Does the customer need help today?" },
      intent: {
        type: "choice",
        instructions: "What does the customer want?",
        criteria: { refund: "money back", question: "information", praise: "thanks" }
      },
      frustration: {
        type: "score",
        instructions: "How frustrated is the customer?",
        criteria: ["Low", "Medium", "High"]
      }
    }
  });
  if (answers.intent.type === "choice") {
    console.log(answers.intent.choice, answers.intent.confidence);
  }
} catch (error) {
  if (error instanceof SystemOneError) console.log(error.status, error.code); // 422, system_one_*
}
```

Choice options are numbered in the order of the `criteria` keys (JavaScript
keeps insertion order for non-integer keys). Optional request fields are
`images` (`data:` URLs shown with the state) and `temperature` (`1` returns
raw probabilities). Rejections carry the backend's status (422 for schema
problems, 413 for size limits, chat's statuses for quota and capacity) and
its `x-opensecret-error-code`.

### Release evidence

Release evidence decides first. The TypeScript SDK ships separate Development and
Production approval keys and each environment’s published bundle. A session waits
for the release check, and only a failed check falls back to the signed PCR0 roots
and history, which then decide whether the session opens; a session that opens that
way reports `outcome=fallback`. Setting `requireReleaseVerification: true` drops the
fallback: the release check alone decides, and a failure blocks the session.
Lookup and verified caches include the local environment; neither key validates
the other environment's releases. Official policies (any `pcrConfig` without
`staticAllowlist`) always run release verification. A deployment that does not
run official Maple releases can instead pass `pcrConfig.staticAllowlist` with
the PCR0 hashes of its own enclaves. The SDK then trusts only those hashes,
never fetches the signed PCR history, and skips Maple release verification, so
sessions make no release-bundle requests and log no release-evidence results. A
static allowlist cannot be combined with `environment`, `pcr0Values`,
`pcr0DevValues`, `remoteAttestationUrls`, or a `remoteAttestation` value other
than `false`.

### Development

Use the pinned Nix shell and Bun version. `bun.lock` is the supported dependency
lockfile; repository installation and updates use Bun. npm is used only to
publish the built tarball, so do not create an npm lockfile.

```sh
nix develop --no-update-lock-file
bun install --frozen-lockfile --ignore-scripts
bun run format:check
bun run build
```

For tests without a configured backend, use the credential-free selection in
[`build-sdk-publish.sh`](https://github.com/MaplePrivacyLabs/Maple/blob/master/scripts/ci/build-sdk-publish.sh), which CI runs as
the `sdk-ts` lane (`just lane sdk-ts` from the repository root).
An unfiltered `bun test` also collects integration tests and requires the
fixtures described below.

Integration tests read the variables documented in `.env.example`. The monorepo
`os-sdk-e2e` lane ([`opensecret-sdk-e2e.sh`](https://github.com/MaplePrivacyLabs/Maple/blob/master/scripts/ci/opensecret-sdk-e2e.sh))
tests both SDKs against the in-tree backend. CI supplies a fresh database.
Use CI unless you have an [isolated host](https://github.com/MaplePrivacyLabs/Maple/blob/master/docs/ci.md#sdk-integration-needs-an-isolated-host).
The script overrides your database URL and writes to a fixed local database.

Tests that spend model/provider capacity are opt-in with `RUN_LIVE_AI=1` and
are not part of the deterministic pull-request gate. Backend contract changes
and SDK changes are validated together against that checkout; released clients
and independently deployed backend versions still need compatibility review.
Both SDKs accept local roots first, then fetch their selected environment's
signed PCR history on a miss from
`MaplePrivacyLabs/Maple/master/services/opensecret/`: `pcrProdHistory.json` for
production and `pcrDevHistory.json` for development. The existing verification
key, custom history URL overrides, and redirect rejection are unchanged.
Embedded roots are versioned with each shipped SDK: editing or pruning in-tree
roots does not replace the roots in published packages. SDKs before 4.0 read the
`OpenSecretCloud/opensecret` URLs instead. Leave the retired copy untouched
unless deploying a build that still serves Transport V1. In that case, publish
its approval there too following the
[signed PCR procedure](https://github.com/MaplePrivacyLabs/Maple/blob/master/services/opensecret/docs/pcr-compatibility.md).

Inspect the publishable npm artifact with:

```sh
bun run pack
```

Only `dist/` is included in the package.

Publishing runs in GitHub Actions. To dispatch validation from `sdk/`, replace
`VERSION` with the exact TypeScript version committed in `package.json` on
`master`:

```sh
just publish-npm VERSION
```

This defaults to a dry run. See the [SDK publishing guide](https://github.com/MaplePrivacyLabs/Maple/blob/master/docs/sdk-publishing.md)
for the protected publish action and the one-time registry setup.

## Rust SDK

Add the selected published SDK version to a Rust application. This example
illustrates an exact `4.0.0` pin rather than declaring the current version:

```toml
[dependencies]
maple-sdk = "=4.0.0"
```

Import the primary entry point with `use maple_sdk::OpenSecretClient`.
See [`rust/README.md`](https://github.com/MaplePrivacyLabs/Maple/blob/master/sdk/rust/README.md) for native
client examples and transport details.

Run the Rust validation from the `sdk/` directory:

```sh
nix develop --no-update-lock-file -c bash -c '
  set -euo pipefail
  cd rust
  cargo fmt --all -- --check
  cargo clippy --locked --all-targets --all-features -- -D warnings
  cargo test --locked --all-features --lib
  cargo doc --locked --no-deps --all-features
'
```

These library checks do not require a backend or account credentials.
Integration tests use explicit backend fixtures and are separate from this
default validation path; see [Rust testing](https://github.com/MaplePrivacyLabs/Maple/blob/master/sdk/rust/README.md#testing) and
[`opensecret-sdk-e2e.sh`](https://github.com/MaplePrivacyLabs/Maple/blob/master/scripts/ci/opensecret-sdk-e2e.sh).

To dispatch validation from `sdk/`, replace `VERSION` with the exact Rust
version committed in `rust/Cargo.toml` on `master`:

```sh
just publish-cargo VERSION
```

This defaults to a dry run. These recipes only dispatch GitHub Actions and do
not build or publish packages locally. Each SDK has its own workflow and
version, independent of Maple application releases. Follow the
[SDK publishing guide](https://github.com/MaplePrivacyLabs/Maple/blob/master/docs/sdk-publishing.md) to publish.

## Python SDK

The [Python SDK](https://github.com/MaplePrivacyLabs/Maple/blob/master/sdk/python/README.md)
provides `MapleClient` for inference requests and streaming responses on CPython
3.11–3.14 with the GIL enabled. PyPI distributes prebuilt wheels only (no sdist);
each wheel includes the native extension and inline type stubs and needs no
additional Python packages. Install it with `python -m pip install maple-sdk`
and import `MapleClient` from `maple_sdk`.

From the repository root, run `nix develop --no-update-lock-file .#ci -c just lane sdk-python`
to build a local wheel and test it against an encrypted loopback peer on the
`.#ci` shell's Python interpreter. From `sdk/`, `just publish-pypi VERSION`
dispatches a dry run for the Python version committed on `master`, building and
testing all seven release wheels on CPython 3.11 and 3.14.

## Release verification header fixtures

OpenSecret's encrypted gateway tests exercise the headers produced by both SDK
formatters. When a wire field, major/minor version, or reported category changes,
update the SDK test cases as needed and regenerate the fixtures from `sdk/`
inside its pinned Nix shell:

```sh
VITE_OPEN_SECRET_API_URL=http://127.0.0.1:3000 VITE_OPEN_SECRET_PCR_ENVIRONMENT=development \
  UPDATE_RELEASE_VERIFICATION_HEADERS=1 bun test src/lib/test/releaseVerificationHeaders.test.ts
(cd rust && UPDATE_RELEASE_VERIFICATION_HEADERS=1 cargo test --locked --lib release_verification_headers_match_wire_fixture)
```

Review the generated JSON and commit it with the change. The SDK suites check
these files on ordinary test runs.

## Change discipline

- Keep the TypeScript and Rust attestation policies aligned intentionally;
  neither SDK's passing tests prove parity with the other.
- Treat API compatibility, authentication state, encrypted retry behavior, and
  PCR policy changes as security-sensitive.
- Update source comments and focused tests with behavior changes instead of
  regenerating a standalone documentation site.
- Validate the built npm package, Rust crate and Python wheels before publishing a
  release.

## License

MIT
