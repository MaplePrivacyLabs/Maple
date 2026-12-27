#!/usr/bin/env bash
# The Swift wrappers must be generated from the exact static library we link.
set -euo pipefail
cd "$(dirname "$0")/.."
: "${MAPLE_IOS_DNS:?Use the pinned ios shell}"
lane="${1:?Choose a Work iOS build}"
export IPHONEOS_DEPLOYMENT_TARGET=18.0
set --
case "$lane" in
    local|dev-relay|benchmark|dev-simulator)
        target=aarch64-apple-ios-sim
        export CARGO_TARGET_AARCH64_APPLE_IOS_SIM_LINKER="$(xcrun --sdk iphonesimulator --find clang)"
        ;;
    dev)
        target=aarch64-apple-ios
        export CARGO_TARGET_AARCH64_APPLE_IOS_LINKER="$(xcrun --sdk iphoneos --find clang)"
        ;;
    *) echo "Unknown iPhone build." >&2; exit 2 ;;
esac

case "$lane" in
    dev|dev-simulator)
        unset WORK_SIMULATOR_API WORK_SIMULATOR_BILLING WORK_SIMULATOR_PROJECT
        WORK_SOURCE_SHA="$(git rev-parse --verify HEAD)"
        export WORK_SOURCE_SHA WORK_MOBILE_PROFILE=dev
        # Keep Rust symbols until Xcode has generated the archive's dSYM.
        export CARGO_PROFILE_RELEASE_STRIP=none CARGO_PROFILE_RELEASE_DEBUG=line-tables-only
        set -- --release
        profile=release
        ;;
    *)
        unset WORK_SOURCE_SHA
        export WORK_MOBILE_PROFILE="$lane"
        profile=debug
        ;;
esac

out="$PWD/target/ios/$lane"
mkdir -p "$out"
phone_python="$(PYTHONHASHSEED=0 python3 scripts/prepare-phone-python.py)"
WORK_PHONE_PYTHON_DIR="$phone_python" cargo --config "paths=['$MAPLE_IOS_DNS']" rustc --locked -p maple-work-mobile \
    --lib --crate-type staticlib --target "$target" "$@"
lib="$out/libmaple_work_mobile.a"
cp "target/$target/$profile/libmaple_work_mobile.a" "$lib"
cargo run --locked -p maple-work-mobile --example mobile-bindings -- "$lib" "$out/bindings"
