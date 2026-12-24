#!/usr/bin/env bash
# The preview is offline. Local and Dev relay are separate simulator clients.
set -euo pipefail
cd "$(dirname "$0")/.."

if [[ "$(uname -sm)" != "Darwin arm64" ]]; then
    echo "Use an Apple Silicon Mac with Xcode and an iOS Simulator runtime." >&2
    exit 1
fi
if [[ $# -gt 2 || ( $# -eq 2 && "$2" != --test && "$2" != --local && "$2" != --local-test && "$2" != --dev-relay ) ||
      ! "${1:-}" =~ ^[[:xdigit:]]{8}(-[[:xdigit:]]{4}){3}-[[:xdigit:]]{12}$ ]]; then
    echo "Pass a specific iPhone UDID from xcrun simctl list devices available." >&2
    exit 1
fi
udid="$1"
target=aarch64-apple-ios-sim
example=crates/maple-work-ui/examples/ios-sign-in
plist="$example/Info.plist"
bundle_id="$(/usr/bin/plutil -extract CFBundleIdentifier raw "$plist")"
package=maple-work-ui
binary=ios-sign-in
app_name=MapleWork
test_class=MapleSignInUITests
if [[ "${2:-}" == "--local" || "${2:-}" == "--local-test" ]]; then
    if [[ ! "${MAPLE_API_URL:-}" =~ ^http://127\.0\.0\.1:[1-9][0-9]{0,4}$ ||
          ! "${MAPLE_CLIENT_ID:-}" =~ ^[[:xdigit:]]{8}(-[[:xdigit:]]{4}){3}-[[:xdigit:]]{12}$ ]]; then
        echo "Set MAPLE_API_URL to http://127.0.0.1:<port> and MAPLE_CLIENT_ID to the Local project UUID." >&2
        exit 1
    fi
    if (( ${MAPLE_API_URL##*:} > 65535 )) || [[ "$MAPLE_CLIENT_ID" == "00000000-0000-0000-0000-000000000000" ]]; then
        echo "Check the Local API port and project UUID." >&2
        exit 1
    fi
    test_class=MapleWorkLocalUITests
    export WORK_SIMULATOR_API="$MAPLE_API_URL" WORK_SIMULATOR_PROJECT="$MAPLE_CLIENT_ID"
    package=maple-work-mobile
    binary=ios-local
    bundle_id=cloud.opensecret.maple.agent.local-simulator
    app_name=MapleWorkLocal
    display_name="Work Local"
elif [[ "${2:-}" == "--dev-relay" ]]; then
    package=maple-work-mobile
    binary=ios-dev-relay
    bundle_id=cloud.opensecret.maple.agent.dev-relay-simulator
    app_name=MapleWorkDevRelay
    display_name="Work Dev Relay"
fi
IPHONEOS_DEPLOYMENT_TARGET="$(/usr/bin/plutil -extract MinimumOSVersion raw "$plist")"
CARGO_TARGET_AARCH64_APPLE_IOS_SIM_LINKER="$(xcrun --sdk iphonesimulator --find clang)"
export IPHONEOS_DEPLOYMENT_TARGET CARGO_TARGET_AARCH64_APPLE_IOS_SIM_LINKER
out="$PWD/target/$target/debug"
if [[ "$package" == maple-work-mobile ]]; then
    # As in an Xcode simulator build, embed the simulated app identity in
    # Mach-O sections. Nothing here grants device signing or a shared group.
    mkdir -p "$out"
    xml="$out/$app_name.xcent"
    cat >"$xml" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0">
<dict>
    <key>application-identifier</key>
    <string>FAKETEAMID.$bundle_id</string>
    <key>keychain-access-groups</key>
    <array><string>FAKETEAMID.$bundle_id</string></array>
</dict>
</plist>
PLIST
    /usr/bin/derq query -f xml -i "$xml" -o "$xml.der" --raw
    # Cargo's paths override keeps the locked dependency graph intact.
    : "${MAPLE_IOS_DNS:?Use the ios-simulator shell for the iPhone client}"
    cargo --config "paths=['$MAPLE_IOS_DNS']" rustc --locked -p "$package" --example "$binary" --target "$target" -- \
        -C link-arg="-Wl,-sectcreate,__TEXT,__entitlements,$xml" \
        -C link-arg="-Wl,-sectcreate,__TEXT,__ents_der,$xml.der"
    imports="$(xcrun nm -u "$out/examples/$binary")"
    if grep -Eq ' _(k)?SCDynamicStore|^_(k)?SCDynamicStore' <<<"$imports"; then
        echo "$display_name imports macOS-only dynamic store APIs." >&2
        exit 1
    fi
else
    cargo build --locked -p "$package" --example "$binary" --target "$target"
fi

app="$out/$app_name.app"
mkdir -p "$app"
cp "$out/examples/$binary" "$app/MapleWork"
cp "$plist" "$app/Info.plist"
if [[ "$package" == maple-work-mobile ]]; then
    /usr/bin/plutil -replace CFBundleIdentifier -string "$bundle_id" "$app/Info.plist"
    /usr/bin/plutil -replace CFBundleName -string "$display_name" "$app/Info.plist"
fi
xcrun actool "$PWD/app/packaging/icon/dev/MapleAgent.icon" --compile "$app" \
    --platform iphonesimulator --target-device iphone --minimum-deployment-target "$IPHONEOS_DEPLOYMENT_TARGET" \
    --app-icon MapleAgent --output-format human-readable-text --warnings --errors \
    --output-partial-info-plist "$out/$app_name-icon.plist"
/usr/libexec/PlistBuddy -c "Merge '$out/$app_name-icon.plist'" "$app/Info.plist"
/usr/bin/codesign --force --sign - --timestamp=none --generate-entitlement-der "$app"

xcrun simctl bootstatus "$udid" -b
xcrun simctl install "$udid" "$app"
if [[ "${2:-}" == "--test" || "${2:-}" == "--local-test" ]]; then
    # The component shell exports the Mac SDK and a standalone linker.
    # Xcode selects the simulator SDK and uses clang as its link driver.
    unset SDKROOT CC CXX LD LDPLUSPLUS CFLAGS CXXFLAGS CPPFLAGS LDFLAGS NIX_LDFLAGS NIX_CFLAGS_COMPILE
    unset MACOSX_DEPLOYMENT_TARGET AR RANLIB STRIP
    xcrun xcodebuild test -project "$example/tests/SignInHarness.xcodeproj" \
        -scheme MapleSignInUITests -destination "platform=iOS Simulator,id=$udid" \
        -only-testing:"MapleSignInUITests/$test_class" \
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
