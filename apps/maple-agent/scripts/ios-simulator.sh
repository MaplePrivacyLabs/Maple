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
unset WORK_SIMULATOR_BILLING WORK_SIMULATOR_API WORK_SIMULATOR_PROJECT WORK_SIMULATOR_PROFILE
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
        if [[ -n "${MAPLE_BILLING_API_URL:-}" ]]; then
            if [[ ! "$MAPLE_BILLING_API_URL" =~ ^http://127\.0\.0\.1:[1-9][0-9]{0,4}$ ]] ||
                (( ${MAPLE_BILLING_API_URL##*:} > 65535 )); then
                echo "Use the Local billing port on http://127.0.0.1 or leave MAPLE_BILLING_API_URL unset." >&2
                exit 1
            fi
            export WORK_SIMULATOR_BILLING="$MAPLE_BILLING_API_URL"
        fi
        lane=local
        name="Work Local"
        ;;
    --dev-relay)
        lane=dev-relay
        name="Work Dev Relay"
        ;;
    --benchmark)
        lane=benchmark
        name="Work Benchmark"
        ;;
    *) echo "Use --local, --local-test, --benchmark or --dev-relay." >&2; exit 1 ;;
esac
: "${MAPLE_IOS_DNS:?Use the ios-simulator shell}"
target=aarch64-apple-ios-sim
out="$PWD/target/ios"
derived="$out/$lane/build"
app="$derived/Build/Products/Debug-iphonesimulator/MapleWork.app"
bundle="cloud.opensecret.maple.agent.native-$lane-simulator"
if [[ "$mode" == --benchmark ]]; then
    # Only the test creates a capture. It never reads a host or an account.
    mkdir -p "$out/$lane"
    scratch=$(mktemp -d "$out/$lane/transcript.XXXXXX")
    trap 'rm -f "$scratch/input.bin"; rmdir "$scratch"' EXIT
    WORK_TRANSCRIPT_CAPTURE="$scratch/input.bin" cargo test --locked --release \
        -p maple-work-mobile --lib profile_native_transcript -- --ignored --nocapture
    test -s "$scratch/input.bin"
fi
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
    objects="$derived/Build/Intermediates.noindex/MapleWork.build/Debug-iphonesimulator/MapleWork.build/Objects-normal/arm64"
    python3 scripts/check-ios-localization.py "$objects"
    exit
fi
if [[ "$mode" == --benchmark ]]; then
    build+=("SWIFT_ACTIVE_COMPILATION_CONDITIONS=WORK_TRANSCRIPT_BENCHMARK"
        "SWIFT_OPTIMIZATION_LEVEL=-O" "ENABLE_TESTABILITY=NO")
fi
"${build[@]}" build
[[ "$(/usr/bin/plutil -extract CFBundleIdentifier raw "$app/Info.plist")" == "$bundle" ]]
imports="$(xcrun nm -u "$app/MapleWork")"
if grep -Eq ' _(k)?SCDynamicStore|^_(k)?SCDynamicStore' <<<"$imports"; then
    echo "$name imports macOS-only dynamic store APIs." >&2
    exit 1
fi
xcrun simctl install "$udid" "$app"
if [[ "$mode" == --benchmark ]]; then
    directory="$(xcrun simctl get_app_container "$udid" "$bundle" data)/Documents"
    device_id=$(printf '%s' "$udid" | tr '[:lower:]' '[:upper:]')
    [[ -d "$directory" && "$directory" == *"/$device_id/"* ]]
    xcrun simctl terminate "$udid" "$bundle" 2>/dev/null || true
    rm -f "$directory/measures.json" "$directory/failed" "$directory/stage"
    cp "$scratch/input.bin" "$directory/input.bin"
    pid="$(xcrun simctl launch "$udid" "$bundle")"
    pid="${pid##* }"
    [[ "$pid" =~ ^[0-9]+$ ]]
    deadline=$((SECONDS + 180))
    while [[ ! -s "$directory/measures.json" ]]; do
        if [[ -e "$directory/failed" ]] || ((SECONDS > deadline)) || ! kill -0 "$pid" 2>/dev/null; then
            echo "The transcript replay did not complete." >&2
            exit 1
        fi
        sleep 0.25
    done
    cp "$directory/measures.json" "$out/$lane/measures.json"
    cat "$out/$lane/measures.json"
    echo
    exit
fi
developer="$(xcode-select -p)"
hub="$developer/../Applications/DeviceHub.app"
if [[ -d "$hub" ]]; then
    /usr/bin/open -a "$hub" "devices://device/open?id=$udid"
else
    /usr/bin/open "$developer/Applications/Simulator.app" --args -CurrentDeviceUDID "$udid"
fi
xcrun simctl launch --terminate-running-process "$udid" "$bundle"
