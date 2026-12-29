# Maple Work Dev on TestFlight

This manual lane builds **Maple Work Dev** for iPhone and iPad
(iOS or iPadOS 18 or later).
It uses the Work Dev account service, development attestation, billing
service and remote relay. Its bundle ID is `cloud.opensecret.maple.agent.dev`.
The [Research iOS pipeline](../../../docs/ios-dev-testflight.md) has a separate
bundle ID, signing workflow and TestFlight groups. Work has no production
iOS target or automatic upload.

## Try the build

1. Install the internal build from TestFlight. [Sign in](iphone-controller.md#sign-in-or-register)
   with your Dev account. If Work restores a paired computer, go back to
   **Workspaces** and tap **+** beside [This iPhone or This iPad](iphone-controller.md#chat-on-this-device).
   Try a web search. Use **+** in the composer to select a few sample
   documents and [try Code Mode](phone-code-mode.md). Leave a follow-up
   in the composer and reopen Work. Check the answer, documents and
   unsent text. You can do this without a computer.
2. On an iPad or an open iPhone Duo, switch chats in the
   [sidebar](iphone-controller.md#workspaces-on-a-wide-screen). Hide it and
   reopen the app. Check the draft before showing the sidebar again.
   Try narrowing the window or closing the Duo while typing.
3. To try remote control, sign in on **Maple Work Dev** on the Mac with the
   same eligible Dev account. Enable **Settings → Remote computers** there.
   In Workspaces choose **Remote computers**, tap
   **Find computers**, check the endpoint suffix and [pair](iphone-controller.md#pair-and-switch-computers).
   A packaged phone lists only accepting Dev computers on the Dev relay.
   Local source builds and production belong to separate channels.
4. Open a project or task. Leave Work and return. Confirm the task stays
   visible. Quit and reopen the app to check the saved pairing. The computer must
   stay online. **Sign out** ends the phone session. To remove the pairing,
   forget the computer on the phone and revoke the phone on the computer.

## Prepare an unsigned archive

Use Apple Silicon with full Xcode. From a clean checkout in
`apps/maple-agent`, choose an unused build number for the version in
[`Work.xcconfig`](../ios/Work.xcconfig). Keep credentials out of the build
shell. For example, for the first build of a new version run

```sh
nix develop --no-update-lock-file .#ios -c just ios-dev-archive 1.1
```

The command prepares the physical-device Rust library and UniFFI interface,
then archives the `MapleWorkDev` scheme with signing disabled. It checks the
bundle, embedded Rust profile, source revision, iOS platform, privacy manifest
and debug symbols. Keep the printed archive path and its matching dSYM.
Each version, build and commit has a separate directory under
`target/ios/dev/`. A [simulator rehearsal](../README.md#control-a-mac-from-maple-work-dev-on-iphone-or-ipad)
uses the same profile and a separate library.

## Check a local export

Use Xcode's App Store Connect distribution signing on the unsigned archive.
Use [the Dev export options](../ios/DevExportOptions.plist) with the signing
team selected in a private copy. The destination is a **local export**.
Keep the test build internal only and retain its original build number.

Return to the same clean commit with only the team identifier
(`APPLE_TEAM_ID`) available to the verifier. For a trusted local export run

```sh
nix develop --no-update-lock-file .#ios -c just ios-dev-verify 1.1 "$ipa"
```

Verification checks the Apple signature, profile and entitlements, the
`TFInternalTestingOnly` boolean, the runtime's exact Dev settings, the source
revision and the match to the unsigned archive. It prints the SHA-256 digest
of the IPA. A mismatch stops verification.

Upload is a separate, authorized step. Validate and upload only the verified
file to the Work Dev app. After processing, complete the build’s encryption
questions in App Store Connect. Check the membership and automatic
distribution setting of the internal testing group before adding the build.
