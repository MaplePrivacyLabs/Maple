# Maple Work on Android

The phone is a remote controller. The native Compose app uses the same
`maple-work-mobile` Rust library as the iPhone. The computer owns its
worktrees, commands, tools, task permissions and billing identity. There is
no agent runtime or background service on the phone.

## Build

Use the Work directory in a managed Maple dev environment. Install the Android
SDK with platform 36, build tools 35.0.0, platform tools, and NDK 27.2.12479018.
Set `ANDROID_HOME` to the SDK directory. The Android dev shell supplies the
Rust targets and JDK 21. The APKs use the developer’s local debug signing
key. Keep that key to install updates over the same app. These builds are
for private testing only.

```sh
# From the workspace directory for Local
. ./env/maple-agent.sh
cd maple/apps/maple-agent
nix develop --no-update-lock-file .#android -c just android-local arm64-v8a

# From apps/maple-agent for packaged Dev
nix develop --no-update-lock-file .#android -c just android-dev
```

Omit the Local ABI to build both arm64-v8a and x86_64. Android 9 (API 28)
or newer is required. The Gradle wrapper builds from the JNI libraries, Kotlin
bindings, verified platform TLS adapter, translations and fonts staged in
`target/android/{local,relay,dev}`. Rerun the recipe after any Rust or catalog
change. Each flavor checks its deployment against the embedded Rust profile.
The APKs are under `android/app/build/outputs/apk/`. Install
`local/debug/app-local-debug.apk` for emulator work or
`dev/internal/app-dev-internal.apk` for private Dev testing. The latter
uses an optimized native library and R8, with debugging disabled. There
is no production variant, distribution key or Play upload in this build.

`just android-dev` checks the APK signature, application ID, Android
versions, both ABIs, native library alignment and the Rust profile in
each packaged library. It compares both copies with the build output
and the current Git revision, then prints the APK path and SHA-256.
Build from a clean commit for a handoff. To recheck a build from the
same checkout, run `python3 scripts/android_dev.py` in the Android shell.

| App | Application ID | Services | Computer |
| --- | --- | --- | --- |
| Work Local | `cloud.opensecret.maple.agent.native_local` | MDE loopback | Local unpackaged |
| Work Relay Test | `cloud.opensecret.maple.agent.native_dev_relay` | Hosted Dev, relay only | Dev unpackaged |
| Maple Work Dev | `cloud.opensecret.maple.agent.dev` | Compiled Dev | Packaged Maple Work Dev |

For Local, reverse the two HTTP ports to the selected emulator. The host
must already have the workspace services running. Keep the ADB serial explicit.

```sh
for url in "$MAPLE_API_URL" "$MAPLE_BILLING_API_URL"; do
    port=${url##*:}
    adb -s "$ANDROID_SERIAL" reverse "tcp:$port" "tcp:$port"
done
adb -s "$ANDROID_SERIAL" install -r android/app/build/outputs/apk/local/debug/app-local-debug.apk
```

Local remote control additionally needs the test computer's loopback UDP
port forwarded from the emulator to the same loopback port on the computer.
ADB's TCP reverse alone only covers the account services. Keep this fixture
isolated to the test host. The Dev build uses the normal authenticated Iroh
connection and needs no port forwarding.

## Sign in or register

Use the same Maple account as the computer. **Create an account** accepts
an email and password. Enter the verification code on the Computers screen.
The account needs an eligible plan before a computer can connect.

Dev also offers Apple, Google and GitHub in the system browser. The Dev
site may prompt for Cloudflare Access. Confirm the intended account in
Maple Auth. When **Signed in** appears, close the browser tab with its
close button to return to Work. Android’s Back gesture may take you to
the previous website. Tap **Cancel** in Work if you closed the browser
early. Each attempt expires after 15 minutes and uses
the same [single-use desktop grant](../../maple-auth/README.md#agent-return-contract).
Only the pending sign-in can continue while the browser is open.
Local offers email only.

## Use a computer

Select a paired computer, then open a task or choose **New task**. Use the
last model or pick a new one. Choosing an empty **Maple Workspace** selects
it as the computer’s default folder and creates it if needed, preserving
project trust. Use the project menus to search, reorder, pin, archive and
reopen work. Choosing a folder shows the computer, the full path and the resources affected
by trust. Task permission modes are independent of project trust.

The computer menu shows its tools, integrations and update status. Provider
setup and operating system permissions stay on the computer. **Check again**
reads existing status. **Check for updates** asks for a new release check.
Installing an update requires a separate confirmation of that computer and
offer. Reconnect and check the result after a restart.

From **Settings**, review account and email status, signed-in devices,
plan, usage, voice and display preferences. A supported billing portal
opens in the browser only after confirmation. Signing out another device
and forgetting a computer are separate actions.

## Work in a conversation

Send a draft to see a local preview while the computer accepts it. If you
lose the connection mid-send, use **Check delivery**. A reconnect never
automatically sends the draft again. Scroll up to read without following new
text. Tap the down arrow to follow it again. Code wraps to fit. **Copy
code** preserves the original line breaks. Tables scroll horizontally.
Tap the step count to inspect
thinking and tool calls. Failed actions and pending decisions stay visible.

Use **Review request** for a permission decision or question. Check the
computer and action before allowing a tool. **Skip question** cannot approve
a tool. While a turn is running, type a follow-up to **Steer** it or add the
message to the queue. You can edit, steer or remove a queued message. See
[task controls](iphone-controller.md#work-with-a-task) for the shared
delivery, access and history behavior.

Use the plus button for files, images and commands. Work reads only the
items you choose. Returning from the picker waits for the original draft on
the same verified computer and task. A file is staged for review before
you send. To open an attachment, tap its name.

Tap the microphone to dictate. **Transcribe** puts the result into the
draft for editing. **Read aloud** plays an answer with the voice and speed
you choose in Settings. Audio uses the phone’s Maple account and stays out
of the remote task protocol. Leaving the app stops recording and playback.

## Lifetime and data

* The application owns one Rust actor. Activity restarts resubscribe. A stop
  invalidates actions and tears down active connections. On return the current
  view stays visible during revalidation. Transient connection failures
  retry for a short time without asking for another tap. If the account
  cannot be verified, the previous screen clears. A process restart restores the
  paired computer and last task only after the account and store match.
* Android Keystore holds the AES-GCM key. App-private, backup-excluded
  atomic files hold the encrypted records, with each record bound to its
  logical storage slot. A locked device cannot open the vault. Only display,
  language and voice preferences go in standard shared preferences.
* Dev protects screen captures. Local permits emulator screenshots for design
  review on recent Android versions. Keep customer content, login fields,
  browser returns and pairing codes out of recordings, logs and test output.
* A verified preview lives in app-private cache until the page closes.
  The image and PDF decoder runs in an isolated process with a read-only
  descriptor and a bounded pixel buffer. **Share** gives Android's chooser
  a read grant for that file only. Its separate cache link is removed after
  ten minutes or at next startup. A recipient can keep its own copy.

## Verification

To test the hosted network path on a dedicated emulator, follow
[hosted Dev relay](iphone-controller.md#hosted-dev-relay) for the isolated
Mac profile. Without Local services exported, run
`nix develop --no-update-lock-file .#android -c just android-relay arm64-v8a`
for an ARM emulator. Install `relay/debug/app-relay-debug.apk`, sign in with
the same Dev test account and pair with that profile. This separate debug
app uses the unpackaged channel, ignores direct addresses and has its own
Keystore. It needs no ADB port forwarding. Sign out on both sides, revoke
the test controller and disable remote access on the test Mac after use.

Use a dedicated emulator and a fresh Work Local install for the offline
checks. Install the Local test APK alongside Work Local.

```sh
adb -s "$ANDROID_SERIAL" install -r android/app/build/outputs/apk/androidTest/local/debug/app-local-debug-androidTest.apk
adb -s "$ANDROID_SERIAL" shell am instrument -w \
    cloud.opensecret.maple.agent.native_local.test/androidx.test.runner.AndroidJUnitRunner
```

Use `-e workLocal register` before the runner name on an empty Local install
to create a throwaway MDE account, sign out, sign in and sign out again.

The `panels` option exercises the account, session, billing and voice screens,
folder browser, update status, integrations and task commands. It expects
an already paired Local installation with two test hosts. One must be
named “Maple Work Studio” with the completed “Add two numbers” task.
It reads the computer's reported status without installing an update.

The opt-in `LocalControllerTest` live path requires `workLocal=live`, a private
MDE account, and an isolated test computer with a completed “Add two numbers”
task. Supply test input only to its app-private FIFOs. Never pass credentials
in Gradle properties or command-line arguments. It checks login, pairing,
the actual desktop transcript, rotation with an unsaved draft, disabled
preview actions and repeated resume cycles. No fixture credentials are
included in the app or test APK.

The `voice` option requires a signed-in Local account with voice access.
For a synthetic check, put a mono, 16 kHz, signed 16-bit PCM WAV of “A
bright purple comet moves across the sky. The mountains are covered in
snow.” in the test app’s private `cache/work-test-comet.wav` using
`adb shell run-as cloud.opensecret.maple.agent.native_local`. The test
deletes the fixture, transcribes the sample and checks playback, pause and
resume. It does not use the microphone.
