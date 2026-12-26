# Maple Work on Android

The phone is a remote controller. The native Compose app uses the same
`maple-work-mobile` Rust library as the iPhone. The computer owns its
worktrees, commands, tools, task permissions and billing identity. There is
no agent runtime or background service on the phone.

## Build

Use the Work directory in a managed Maple dev environment. Install the Android
SDK with platform 36, build tools 35.0.0, platform tools, and NDK 27.2.12479018.
Set `ANDROID_HOME` to the SDK directory. The Android dev shell supplies the
Rust targets and JDK 21. Both APKs are debug signed. Neither is a Play build.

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
`target/android/{local,dev}`. Rerun the recipe after any Rust or catalog
change. Each flavor checks its deployment against the embedded Rust profile.
Use the APK under `android/app/build/outputs/apk/<flavor>/debug/`.

| App | Application ID | Services | Computer |
| --- | --- | --- | --- |
| Work Local | `cloud.opensecret.maple.agent.native_local` | MDE loopback | Local unpackaged |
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

## Lifetime and data

* The application owns one Rust actor. Activity restarts resubscribe. A stop
  invalidates actions and tears down active connections. On return the current
  view stays visible during revalidation. A process restart restores the
  paired computer and last task only after the account and store match.
* Android Keystore holds the AES-GCM key. App-private, backup-excluded
  atomic files hold the encrypted records, with each record bound to its
  logical storage slot. A locked device cannot open the vault. Only display,
  language and voice preferences go in standard shared preferences.
* Dev protects screen captures. Local permits emulator screenshots for design
  review on recent Android versions. Keep customer content, login fields,
  browser returns and pairing codes out of recordings, logs and test output.

## Verification

Install the Local test APK alongside Work Local and run the offline checks.

```sh
adb -s "$ANDROID_SERIAL" install -r android/app/build/outputs/apk/androidTest/local/debug/app-local-debug-androidTest.apk
adb -s "$ANDROID_SERIAL" shell am instrument -w \
    cloud.opensecret.maple.agent.native_local.test/androidx.test.runner.AndroidJUnitRunner
```

The opt-in `LocalControllerTest` live path requires `workLocal=live`, a private
MDE account, and an isolated test computer with a completed “Add two numbers”
task. Supply test input only to its app-private FIFOs. Never pass credentials
in Gradle properties or command-line arguments. It checks login, pairing,
the actual desktop transcript, disabled preview actions, and three resume
cycles. No fixture credentials are included in the app or test APK.
