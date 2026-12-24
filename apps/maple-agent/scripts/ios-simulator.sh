#!/usr/bin/env bash
# Run inside the pinned ios-simulator shell. Xcode owns UI, signing and packaging.
set -euo pipefail
cd "$(dirname "$0")/.."

if [[ "$(uname -sm)" != "Darwin arm64" || $# != 2 ||
      ! "${1:-}" =~ ^[[:xdigit:]]{8}(-[[:xdigit:]]{4}){3}-[[:xdigit:]]{12}$ ]]; then
    echo "Choose a dedicated iPhone simulator UDID on an Apple Silicon Mac." >&2
    exit 1
fi

udid="$1"
mode="$2"
unset WORK_SIMULATOR_API WORK_SIMULATOR_PROJECT
case "$mode" in
    --local|--local-test)
        if [[ ! "${MAPLE_API_URL:-}" =~ ^http://127\.0\.0\.1:[1-9][0-9]{0,4}$ ||
              ! "${MAPLE_CLIENT_ID:-}" =~ ^[[:xdigit:]]{8}(-[[:xdigit:]]{4}){3}-[[:xdigit:]]{12}$ ]]; then
            echo "Set MAPLE_API_URL to http://127.0.0.1:<port> and MAPLE_CLIENT_ID to the Local project UUID." >&2
            exit 1
        fi
        if (( ${MAPLE_API_URL##*:} > 65535 )) || [[ "$MAPLE_CLIENT_ID" == "00000000-0000-0000-0000-000000000000" ]]; then
            echo "Check the Local API port and project UUID." >&2
            exit 1
        fi
        export WORK_SIMULATOR_API="$MAPLE_API_URL" WORK_SIMULATOR_PROJECT="$MAPLE_CLIENT_ID"
        lane=local
        name="Work Local"
        ;;
    --dev-relay)
        lane=dev-relay
        name="Work Dev Relay"
        ;;
    *) echo "Use --local, --local-test or --dev-relay." >&2; exit 1 ;;
esac
: "${MAPLE_IOS_DNS:?Use the ios-simulator shell}"
target=aarch64-apple-ios-sim
out="$PWD/target/ios"
derived="$out/$lane/build"
app="$derived/Build/Products/Debug-iphonesimulator/MapleWork.app"
bundle="cloud.opensecret.maple.agent.native-$lane-simulator"
export WORK_SIMULATOR_PROFILE="$lane" IPHONEOS_DEPLOYMENT_TARGET=18.0
export CARGO_TARGET_AARCH64_APPLE_IOS_SIM_LINKER="$(xcrun --sdk iphonesimulator --find clang)"

mkdir -p "$out/$lane"
cargo --config "paths=['$MAPLE_IOS_DNS']" rustc --locked -p maple-work-mobile \
    --lib --crate-type staticlib --target "$target"
lib="$out/$lane/libmaple_work_mobile.a"
cp "target/$target/debug/libmaple_work_mobile.a" "$lib"
cargo run --locked -p maple-work-mobile --example mobile-bindings -- "$lib" "$out/bindings"

unset SDKROOT CC CXX LD LDPLUSPLUS CFLAGS CXXFLAGS CPPFLAGS LDFLAGS NIX_LDFLAGS NIX_CFLAGS_COMPILE
unset MACOSX_DEPLOYMENT_TARGET AR RANLIB STRIP
xcrun simctl bootstatus "$udid" -b
build=(xcrun xcodebuild -project ios/MapleWork.xcodeproj -scheme MapleWork
    -destination "platform=iOS Simulator,id=$udid" -derivedDataPath "$derived"
    "WORK_LANE=$lane" "WORK_DISPLAY_NAME=$name")
if [[ "$mode" == --local-test ]]; then
    "${build[@]}" test -parallel-testing-enabled NO
    exit
fi
"${build[@]}" build
[[ "$(/usr/bin/plutil -extract CFBundleIdentifier raw "$app/Info.plist")" == "$bundle" ]]
imports="$(xcrun nm -u "$app/MapleWork")"
if grep -Eq ' _(k)?SCDynamicStore|^_(k)?SCDynamicStore' <<<"$imports"; then
    echo "$name imports macOS-only dynamic store APIs." >&2
    exit 1
fi
xcrun simctl install "$udid" "$app"
developer="$(xcode-select -p)"
hub="$developer/../Applications/DeviceHub.app"
if [[ -d "$hub" ]]; then
    /usr/bin/open -a "$hub" "devices://device/open?id=$udid"
else
    /usr/bin/open "$developer/Applications/Simulator.app" --args -CurrentDeviceUDID "$udid"
fi
xcrun simctl launch --terminate-running-process "$udid" "$bundle"
