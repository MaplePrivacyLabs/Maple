---
id: "004"
status: planned
depends_on: []
blockers: []
os: any
workload: heavy
---

# 004 — TypeScript SDK sends the Turnstile token and keeps error details

## Outcome

A page using `@mapleai/sdk` can pass a Turnstile token and a client status to
`signUp`, `signUpGuest` and the three OAuth callback functions, and when any
of them fails the page can read the HTTP status and the backend's error code
from the thrown error. A caller that passes nothing new sends exactly the
request it sends today.

## Scope

Included:

- A trailing optional options object on `signUp`, `signUpGuest`,
  `handleGitHubCallback`, `handleGoogleCallback` and `handleAppleCallback`, in
  the request functions and in the `OpenSecretProvider` wrappers.
- `status` and `code` on errors thrown by those five functions.
- Messages for the two new backend errors.
- The version bump to `4.5.0` and the SDK documentation for the five
  functions.

Left out:

- Loading the widget, any site key or secret key, and any call to Cloudflare.
  The SDK only carries what the page hands it.
- The Rust SDK.
- `apps/maple-auth`, which pins a published SDK version and takes this change
  in later work.
- Research call sites (tickets 005 and 006).
- Changing any existing error message.

## Dependencies and decisions

None to wait on. The backend tickets are built in parallel against the same
"Wire contract" in the [design](../design.md); read that section and
"TypeScript SDK", and decision
[D-013](../decisions.md#d-013--the-sdk-moves-to-450-with-the-change).

## Implementation plan

Likely files, in `sdk`:

- `src/lib/api.ts`
- `src/lib/main.tsx`
- `src/lib/index.ts`
- `src/lib/test/signupVerification.test.ts` (proposed, new)
- `package.json`
- `README.md` or the file under `docs/` that documents these functions

1. In `src/lib/api.ts`, add a type such as
   `SignupVerificationOptions = { turnstileToken?: string; turnstileClientStatus?: string }`
   and accept it as the last, optional parameter of `fetchSignUp`,
   `fetchGuestSignUp`, `handleGitHubCallback`, `handleGoogleCallback` and
   `handleAppleCallback`. Add `turnstile_token` and `turnstile_client_status`
   to the request body only when the matching option is a non-empty string, so
   a caller that passes nothing sends the same body as today.
2. In the three callback functions' `catch` blocks, keep the existing message
   mapping and copy `status` and the `x-opensecret-error-code` header value,
   as `code`, from the caught error onto the error that is thrown. The
   low-level layer already attaches `status` and `headers`
   (`unwrapApiResponse` in `src/lib/encryptedApi.ts`); `SystemOneError` in
   `src/lib/systemOne.ts` shows the `status` and `code` shape already used
   elsewhere. Make `fetchSignUp` and `fetchGuestSignUp` expose the same two
   properties.
3. Before the generic fallback in each callback, map:
   - a `code` of `signup_verification_failed` to the message
     `We couldn't verify this sign-up. Please try again.`
   - a `code` of `signup_verification_unavailable` to the message
     `Sign-up verification is temporarily unavailable. Please try again in a few minutes.`

   Use the same two messages for the signup functions. Export the two code
   strings as constants so pages do not retype them.
4. In `src/lib/main.tsx`, add the same optional parameter to the five
   functions on the context type, the default context value, and the provider
   implementations, and pass it through. `signUp` keeps `name` as its fourth
   parameter and takes the options fifth.
5. Export the new type and constants from `src/lib/index.ts`.
6. Set `"version": "4.5.0"` in `package.json`.
7. Add tests in the style of `src/lib/test/oauthInitiation.test.ts`.
8. Update the SDK documentation for the five functions.

## Acceptance criteria

- [ ] For each of the five functions, a test shows the request body contains
      `turnstile_token` and `turnstile_client_status` when non-empty values
      are passed.
- [ ] For each of the five functions, a test shows the request body has
      neither key when the options are omitted, `undefined`, or hold empty
      strings, and is otherwise identical to the body sent before this change.
- [ ] A test shows a client status can be sent without a token.
- [ ] For each of the five functions, a test shows a backend error with status
      `403` and error code `signup_verification_failed` rejects with an error
      whose `status` is `403`, whose `code` is `signup_verification_failed`,
      and whose message is `We couldn't verify this sign-up. Please try again.`;
      and that `503` with `signup_verification_unavailable` rejects with that
      status, that code, and the unavailable message.
- [ ] A test shows an unrelated backend error from a callback function still
      produces its current message and now also carries its `status`.
- [ ] The existing mappings for `User exists`, `Email already registered`,
      `Invalid invite code` and `User not found` still produce their current
      messages.
- [ ] Existing calls still type-check: `apps/maple-research` builds without
      changes to its call sites.
- [ ] `sdk/package.json` has `"version": "4.5.0"`, and
      `git diff --stat origin/master -- apps/maple-auth` is empty.
- [ ] `just lane sdk-ts` and `just lane research-web` pass.

## Validation plan

Inside `nix develop --no-update-lock-file ./sdk`, from `sdk`:

```sh
bun test src/lib/test/signupVerification.test.ts --timeout 30000
bun test --timeout 30000
bun run format:check
bun run build
```

From the repository root:

```sh
just lane sdk-ts
just lane research-web
```

## Results

Not started.
