---
id: "005"
status: planned
depends_on:
  - "004"
blockers: []
os: any
workload: heavy
---

# 005 — Research web signup form runs Turnstile

## Outcome

On Research web built with a Turnstile site key, submitting the email or guest
signup form runs Cloudflare's widget and sends its token, or the reason there
is none, with the signup. A build without a site key, and the native app's
webview, behave exactly as they do today.

## Scope

Included:

- The widget loader and its tests.
- The email and guest forms in `routes/signup.tsx`: running the widget on
  submit, passing the result to the SDK, resetting after a failed submit, and
  the full page load after success.
- Messages for the two new errors on the signup form.
- `VITE_TURNSTILE_SITE_KEY` in the environment type declarations, the example
  environment file, and Research's list of build settings.

Left out:

- The OAuth callback route and the Apple flow (ticket 006). The OAuth buttons
  on the signup page are not touched.
- Adding a site key to any CI script or build profile.
- The native app. Inside the webview the loader does nothing; moving native
  signup elsewhere is later work.
- The sign-in page.
- Any new npm dependency. The widget comes from Cloudflare's script.

## Dependencies and decisions

Depends on [004](004-sdk-token-and-errors.md) for the SDK options and error
codes. Read "The widget loader" and "Research web pages" in the
[design](../design.md), and decision
[D-012](../decisions.md#d-012--site-keys-reach-ci-in-a-follow-up-change).
Cloudflare's [client-side rendering](https://developers.cloudflare.com/turnstile/get-started/client-side-rendering/)
page is the reference for `turnstile.render`, `execute`, `reset` and `remove`
and their options.

## Implementation plan

Likely files, in `apps/maple-research/frontend`:

- `src/services/turnstile.ts` (proposed, new)
- `src/services/turnstile.test.ts` (proposed, new)
- `src/routes/signup.tsx`
- `src/vite-env.d.ts`
- `.env.example`
- the Research document that lists build settings

1. Write the loader as a function that takes a container element and options
   (`action`, and whether to run at once or wait for `execute`) and returns a
   handle with `run()`, `reset()` and `dispose()`. `run()` resolves to
   `{ token?: string; status: string }` where `status` is one of the design's
   client status values:
   - `not_configured`, at once and without touching the network, when
     `import.meta.env.VITE_TURNSTILE_SITE_KEY` is empty.
   - `native_webview`, at once and without touching the network, when
     `isTauri()` from `src/utils/platform.ts` is true.
   - Otherwise add one script tag for
     `https://challenges.cloudflare.com/turnstile/v0/api.js?render=explicit`,
     from that exact URL, once per page.
   - Render with the site key, the action, `appearance: "interaction-only"`,
     `retry: "never"` and `refresh-timeout: "manual"`. `callback` resolves
     `ok` with the token; `error-callback` resolves `widget_error` and
     returns `true`; `unsupported-callback` resolves `unsupported`;
     `timeout-callback` resolves `timeout`; `before-interactive-callback`
     records that the widget is waiting on the visitor.
   - `script_error` if the script fails to load.
   - `timeout` after 15 seconds with no token, unless
     `before-interactive-callback` has fired. Once it has, wait for a token,
     an error, or the widget's own timeout.
   - Each `run()` resolves exactly once. `reset()` clears the spent token so
     the next `run()` gets a fresh one. `dispose()` calls
     `turnstile.remove(widgetId)` and makes any later callback a no-op.
   - Expose whether the loader added Cloudflare's script to the page.
2. In `routes/signup.tsx`:
   - Render one inline container for the widget inside the visible form area,
     so a checkbox Cloudflare decides to show is on the page and not hidden.
   - Create the loader with the action `register` in `execute` mode when the
     email or guest form is shown, and dispose it on unmount. It has to
     survive `StrictMode`'s mount, unmount and remount with one working
     widget.
   - On submit, await `run()`, then call `os.signUp` or `os.signUpGuest` with
     `{ turnstileToken, turnstileClientStatus }` from the result. A missing
     token never stops the submit.
   - After a failed submit, call `reset()` so the next submit gets a new
     token.
   - Show the SDK's message for `signup_verification_failed` and
     `signup_verification_unavailable` on the form like any other signup
     error.
   - After a successful signup on a page where the loader added Cloudflare's
     script, go to the same destination as today with
     `window.location.assign` instead of the in-page `navigate`. Guest signup
     shows the credentials dialog first and does the full load when the person
     continues. When the script was never added, navigation is unchanged.
3. Add `readonly VITE_TURNSTILE_SITE_KEY?: string;` to `src/vite-env.d.ts`.
   Add `VITE_TURNSTILE_SITE_KEY=` to `.env.example` with a comment that it is
   a public Turnstile site key, that leaving it empty turns the widget off,
   and that Cloudflare's always-pass test key works locally. Document it
   wherever Research lists its build settings.
4. Loader tests stub `window.turnstile` and the script element. They do not
   load Cloudflare's script.

## Acceptance criteria

- [ ] With no site key, `run()` resolves `not_configured` with no token and
      adds no script element.
- [ ] With `isTauri()` true, `run()` resolves `native_webview` with no token
      and adds no script element.
- [ ] With a site key, the loader adds exactly one script element whose `src`
      is `https://challenges.cloudflare.com/turnstile/v0/api.js?render=explicit`,
      even when two loaders are created.
- [ ] The options passed to `turnstile.render` include the site key, the
      action it was given, `appearance: "interaction-only"`,
      `retry: "never"` and `refresh-timeout: "manual"`.
- [ ] Tests show `run()` resolves `ok` with the token passed to `callback`,
      `script_error` on script load failure, `widget_error` on
      `error-callback`, `unsupported` on `unsupported-callback`, and
      `timeout` on `timeout-callback`.
- [ ] A test with fake timers shows `run()` resolves `timeout` at 15 seconds
      when no callback has fired, and does not resolve at 15 seconds when
      `before-interactive-callback` has fired.
- [ ] A test shows that after `reset()` a second `run()` resolves with a
      second, different token from the stub.
- [ ] A test shows `dispose()` calls `turnstile.remove` with the widget id,
      and that a `callback` arriving afterward does not resolve a token.
- [ ] A test shows creating a loader, disposing it, and creating it again on
      the same container yields one working widget and one script element.
- [ ] A signup route test shows `os.signUp` is called once per submit with
      `turnstileToken` and `turnstileClientStatus` from the loader, and
      `os.signUpGuest` likewise.
- [ ] A signup route test shows that when the loader resolves without a
      token, the SDK is still called, with the status and no token.
- [ ] A signup route test shows that with no site key the SDK call and the
      navigation after success are the same as before this change.
- [ ] `apps/maple-research/frontend/package.json` gains no dependency, and
      `git diff --stat origin/master -- apps/maple-research/frontend/src-tauri apps/maple-auth`
      is empty.
- [ ] `just lane research-web` passes.

## Validation plan

Follow `apps/maple-research/AGENTS.md` and `$validate-maple` for the shell.
From `apps/maple-research/frontend`:

```sh
bun test src/services/turnstile.test.ts
bun run typecheck
bun run lint
bun run format:check
```

From the repository root:

```sh
just lane research-web
```

One manual check, in a browser: run the dev server with
`VITE_TURNSTILE_SITE_KEY=1x00000000000000000000AA`, Cloudflare's published
always-pass test key, open `/signup`, submit the email form, and confirm in
the network panel that Cloudflare's script loaded from the exact URL above.
Then repeat with `3x00000000000000000000FF` and confirm a checkbox appears
inline in the form and the submit waits for it. This checks the real script
against what the stubs assume; it needs no backend changes.

## Results

Not started.
