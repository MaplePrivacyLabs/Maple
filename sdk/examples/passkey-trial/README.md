# Passkey trial harness

A throwaway page for trying passkey 2FA on real authenticators against Local
OpenSecret. It is not part of the npm package (`package.json` `files` only ships
`dist` and the notices) and is deleted before the passkey feature merges.

It runs the full ceremony through this checkout's SDK source:
`/login/v2` → `register/start` → `navigator.credentials.create()` →
`register/finish`, then `/login/v2` → `navigator.credentials.get()` →
`/login/v2/passkey/finish`. It shows the algorithm and flags for the
compatibility matrix and never displays passwords, tokens, or challenges.

## 1. Start Local OpenSecret

From the MDE workspace root (the directory with `bin/mde`):

```sh
./bin/mde smoke <workspace>
./bin/mde status <workspace>
```

`status` lists the `opensecret` port; this README calls it `<os-port>`. MDE runs
OpenSecret with `APP_MODE=local`, which uses WebAuthn RP ID `localhost` and
accepts the origins `http://localhost:5173` and `http://localhost:5174`. Leave
`WEBAUTHN_ALLOWED_ORIGINS` unset unless you need another `http://localhost:<port>`.

## 2. Serve the harness

From the repository root:

```sh
nix develop --no-update-lock-file ./sdk --command bash -c '
  cd sdk && bun install --frozen-lockfile &&
  VITE_OPEN_SECRET_API_URL=http://localhost:<os-port> \
    node ./node_modules/vite/bin/vite.js --config examples/passkey-trial/vite.config.ts'
```

The page is at `http://localhost:5173`. If that port is taken, add `--port 5174`.
It must be opened as `localhost`, not `127.0.0.1` or a LAN address, or the
browser refuses the RP ID.

### Browsers on another machine

When OpenSecret and the harness run on a remote dev box, forward both ports so
the browser still sees `localhost`:

```sh
ssh -N -L 5173:localhost:5173 -L <os-port>:localhost:<os-port> <dev-box>
```

For Android, either use the phone as a hybrid (QR code) authenticator from a
desktop browser, or open the page in Chrome on the phone after
`adb reverse tcp:5173 tcp:5173 && adb reverse tcp:<os-port> tcp:<os-port>` on
the machine the phone is plugged into (that machine also needs the SSH forward
above if the services are remote).

## 3. Run the trial

Per authenticator:

1. Enter a fresh email and password and click **Create account** (the account is
   signed in right away; no invite code or email verification is needed).
2. Name the authenticator and click **Sign in and register passkey**. Record
   `cose_alg`, `user_verified`, `backup_eligible`, and `backup_state`.
3. Click **Sign in with password + passkey**. Copy the `matrix_row` line; it
   reads `authenticator | browser | cose_alg | UV at registration | UV at login |
backup_eligible | backup_state`.

Use a new account for each authenticator: adding a second passkey needs the
step-up flow, which this harness does not cover. If a step fails with
`TransportV2PasskeyRestartRequired`, the secure session dropped mid-ceremony;
start that step again.

Expected: `cose_alg` is `es384`, `es256`, or `rs256`; platform authenticators
and password managers report UV `true`; a YubiKey without a FIDO2 PIN may report
UV `false` and still signs in.
