#!/usr/bin/env bash
# Build the offline sign-in example without linking the desktop host.
set -euo pipefail
cd "$(dirname "$0")/.."

if [[ "$(uname -sm)" != "Darwin arm64" ]]; then
    echo "Use an Apple Silicon Mac with Xcode and an iOS Simulator runtime." >&2
    exit 1
fi
if [[ $# -gt 2 || ( $# -eq 2 && "$2" != --test ) ||
      ! "${1:-}" =~ ^[[:xdigit:]]{8}(-[[:xdigit:]]{4}){3}-[[:xdigit:]]{12}$ ]]; then
    echo "Pass a specific iPhone UDID from xcrun simctl list devices available." >&2
    exit 1
fi
udid="$1"
target=aarch64-apple-ios-sim
example=crates/maple-work-ui/examples/ios-sign-in
plist="$example/Info.plist"
bundle_id="$(/usr/bin/plutil -extract CFBundleIdentifier raw "$plist")"
IPHONEOS_DEPLOYMENT_TARGET="$(/usr/bin/plutil -extract MinimumOSVersion raw "$plist")"
CARGO_TARGET_AARCH64_APPLE_IOS_SIM_LINKER="$(xcrun --sdk iphonesimulator --find clang)"
export IPHONEOS_DEPLOYMENT_TARGET CARGO_TARGET_AARCH64_APPLE_IOS_SIM_LINKER
cargo build --locked -p maple-work-ui --example ios-sign-in --target "$target"

out="$PWD/target/$target/debug"
app="$out/MapleWork.app"
mkdir -p "$app"
cp "$out/examples/ios-sign-in" "$app/MapleWork"
cp "$plist" "$app/Info.plist"
xcrun actool "$PWD/app/packaging/icon/dev/MapleAgent.icon" --compile "$app" \
    --platform iphonesimulator --target-device iphone --minimum-deployment-target "$IPHONEOS_DEPLOYMENT_TARGET" \
    --app-icon MapleAgent --output-format human-readable-text --warnings --errors \
    --output-partial-info-plist "$out/icon.plist"
/usr/libexec/PlistBuddy -c "Merge '$out/icon.plist'" "$app/Info.plist"
/usr/bin/codesign --force --sign - "$app"

xcrun simctl bootstatus "$udid" -b
xcrun simctl install "$udid" "$app"
if [[ "${2:-}" == "--test" ]]; then
    # The component shell exports the Mac SDK and a standalone linker.
    # Xcode selects the simulator SDK and uses clang as its link driver.
    unset SDKROOT CC CXX LD LDPLUSPLUS CFLAGS CXXFLAGS CPPFLAGS LDFLAGS NIX_LDFLAGS NIX_CFLAGS_COMPILE
    unset MACOSX_DEPLOYMENT_TARGET AR RANLIB STRIP
    xcrun xcodebuild test -project "$example/tests/SignInHarness.xcodeproj" \
        -scheme MapleSignInUITests -destination "platform=iOS Simulator,id=$udid" \
        -derivedDataPath "$out/UITests-$udid" -parallel-testing-enabled NO
else
    # Open the viewer from the selected Xcode after the device has booted.
    # Xcode 27 moved simulator windows into Device Hub.
    developer="$(xcode-select -p)"
    hub="$developer/../Applications/DeviceHub.app"
    if [[ -d "$hub" ]]; then
        /usr/bin/open -a "$hub" "devices://device/open?id=$udid"
    else
        /usr/bin/open "$developer/Applications/Simulator.app" --args -CurrentDeviceUDID "$udid"
    fi
    xcrun simctl launch --terminate-running-process "$udid" "$bundle_id"
fi
