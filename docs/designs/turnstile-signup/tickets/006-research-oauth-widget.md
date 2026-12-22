---
id: "006"
status: planned
depends_on:
  - "005"
blockers: []
os: any
workload: heavy
---

# 006 — Research web OAuth pages run Turnstile

## Outcome

On Research web built with a Turnstile site key, the page that finishes a
GitHub, Google or Apple sign-in runs Cloudflare's widget and sends its token,
or the reason there is none, with the callback. Cloudflare's script never sees
the provider's one-time code, and it does not stay loaded in the signed-in
app. A build without a site key behaves exactly as it does today.

## Scope

Included:

- `routes/auth.$provider.callback.tsx`: removing `code` and `state` from the
  URL before the script loads, running the widget, passing the result to the
  SDK, and the full page load after success.
- `components/AppleAuthProvider.tsx`: an inline container, running the widget
  after Apple's popup returns, passing the result to the SDK, and the full
  page load after success.
- Messages for the two new errors on these pages.

Left out:

- The signup form (ticket 005, already merged) and the loader's behavior,
  except for a bug this ticket finds in it.
- The native app's OAuth flow, which finishes on the hosted auth site, and
  `apps/maple-auth` itself.
- The existing `window.location.protocol === "tauri:"` checks in
  `AppleAuthProvider.tsx`. The loader already uses `isTauri()`.
- Adding a site key to any CI script or build profile.

## Dependencies and decisions

Depends on [005](005-research-signup-widget.md) for the loader. Read "Research
web pages" in the [design](../design.md) and decision
[D-002](../decisions.md#d-002--the-widget-runs-on-every-oauth-sign-in).

## Implementation plan

Likely files, in `apps/maple-research/frontend`:

- `src/routes/auth.$provider.callback.tsx`
- `src/components/AppleAuthProvider.tsx`
- `src/components/AppleAuthProvider.test.tsx`
- a test file for the callback route, new if none exists

1. In `routes/auth.$provider.callback.tsx`:
   - Read `code` and `state` (and whatever else the route reads from the URL
     today) into memory first. When a site key is configured, remove the query
     string with `history.replaceState` before the loader is created, so
     Cloudflare's script never sees it. Everything the route does with those
     values afterward, including its error and recovery paths, uses the copies.
   - Render one inline container on the processing view and create the loader
     with the action `oauth_callback`, running at once.
   - Await `run()`, then call `handleGitHubCallback` or `handleGoogleCallback`
     with `{ turnstileToken, turnstileClientStatus }`. A missing token never
     stops the callback.
   - Keep the callback running exactly once per page load under `StrictMode`.
     The existing `processedRef` guard and the loader's cleanup must not leave
     the page with a disposed widget and a callback already marked as handled.
   - After success on a page where the loader added Cloudflare's script, go to
     the same destination as today with `window.location.assign` instead of
     `navigate`. Otherwise navigation is unchanged.
2. In `components/AppleAuthProvider.tsx`:
   - Render an inline container next to the button for the widget.
   - Start the loader only after `AppleID.auth.signIn()` has returned an
     authorization, with the action `oauth_callback`. Await `run()`, then call
     `handleAppleCallback` with the options.
   - Dispose the loader when the flow ends, when the person cancels, and when
     the component unmounts, so a retry starts with a fresh widget.
   - After success on a page where the loader added Cloudflare's script, do
     the same full page load.
3. On both pages, show the SDK's message for `signup_verification_failed` and
   `signup_verification_unavailable`. A refused OAuth signup has spent its
   provider code, so the message leads to starting the sign-in again, the way
   the page's other callback errors do.
4. Tests stub the loader. They do not load Cloudflare's script.

## Acceptance criteria

- [ ] A callback route test with a site key shows `history.replaceState` has
      removed `code` and `state` from the URL before the loader is created,
      and that the SDK callback still receives the original `code` and
      `state`.
- [ ] A callback route test shows the provider's SDK callback is called
      exactly once per page load, including under `StrictMode`, with
      `turnstileToken` and `turnstileClientStatus` from the loader.
- [ ] A callback route test shows that when the loader resolves without a
      token, the SDK callback is still called, with the status and no token.
- [ ] A callback route test shows that after success with the script loaded
      the page calls `window.location.assign` with the destination it used to
      `navigate` to, and that with no site key it still calls `navigate` and
      leaves the URL alone.
- [ ] `AppleAuthProvider.test.tsx` shows the loader is not created before
      `AppleID.auth.signIn()` resolves, that `handleAppleCallback` receives
      the options from the loader, and that its existing cases still pass.
- [ ] An Apple test shows cancelling the popup creates no widget, and that a
      second attempt after a failed one disposes the first loader.
- [ ] Tests show both pages display the verification-failed and
      verification-unavailable messages from the SDK error.
- [ ] `apps/maple-research/frontend/package.json` gains no dependency, and
      `git diff --stat origin/master -- apps/maple-research/frontend/src-tauri apps/maple-auth`
      is empty.
- [ ] `just lane research-web` passes.

## Validation plan

Follow `apps/maple-research/AGENTS.md` and `$validate-maple` for the shell.
From `apps/maple-research/frontend`:

```sh
bun test src/components/AppleAuthProvider.test.tsx
bun test src/routes
bun run typecheck
bun run lint
bun run format:check
```

From the repository root:

```sh
just lane research-web
```

One manual check, in a browser: run the dev server with
`VITE_TURNSTILE_SITE_KEY=1x00000000000000000000AA`, open
`/auth/google/callback?code=x&state=y`, and confirm in the network panel that
the address bar no longer shows `code` or `state` when Cloudflare's script is
requested, and that the widget issues a token before the page reports the
callback error. This does not sign anyone in.

## Results

Not started.
