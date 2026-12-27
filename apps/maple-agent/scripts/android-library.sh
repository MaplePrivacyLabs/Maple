#!/usr/bin/env bash
# Generate Kotlin and JNI libraries from the very same locked Rust build.
set -euo pipefail
cd "$(dirname "$0")/.."
lane="${1:?Choose local, relay or dev}"
: "${ANDROID_HOME:?Set ANDROID_HOME to your Android SDK}"
ndk="${ANDROID_NDK_HOME:-$ANDROID_HOME/ndk/27.2.12479018}"
case "$(uname -s)" in
  Darwin) prebuilt=darwin-x86_64 ;;
  Linux) prebuilt=linux-x86_64 ;;
  *) echo "Build on macOS or Linux." >&2; exit 2 ;;
esac
bin="$ndk/toolchains/llvm/prebuilt/$prebuilt/bin"
test -x "$bin/llvm-ar" || { echo "Check ANDROID_NDK_HOME (NDK 27c)." >&2; exit 1; }
unset WORK_SIMULATOR_API WORK_SIMULATOR_PROJECT WORK_SIMULATOR_BILLING WORK_SOURCE_SHA
export WORK_MOBILE_PROFILE="$lane"
case "$lane" in
  local)
    profile=debug
    : "${MAPLE_API_URL:?Source env/maple-agent.sh before entering the Android shell}"
    : "${MAPLE_CLIENT_ID:?Missing Local project}"
    for endpoint in "$MAPLE_API_URL" "${MAPLE_BILLING_API_URL:?Missing Local billing}"; do
      [[ "$endpoint" =~ ^http://127\.0\.0\.1:[1-9][0-9]{0,4}$ ]] && (( ${endpoint##*:} <= 65535 )) || {
        echo "Use only loopback Local services with adb reverse." >&2; exit 1;
      }
    done
    export WORK_SIMULATOR_API="$MAPLE_API_URL" WORK_SIMULATOR_PROJECT="$MAPLE_CLIENT_ID"
    export WORK_SIMULATOR_BILLING="$MAPLE_BILLING_API_URL"
    ;;
  relay)
    profile=debug
    export WORK_MOBILE_PROFILE=dev-relay
    ;;
  dev)
    profile=release
    # Generate bindings before stripping the native symbol table.
    export CARGO_PROFILE_RELEASE_STRIP=none
    WORK_SOURCE_SHA="$(git rev-parse --verify HEAD)"
    export WORK_SOURCE_SHA
    ;;
  *) echo "Choose local, relay or dev." >&2; exit 2 ;;
esac

out="$PWD/target/android/$lane"
mkdir -p "$PWD/target/android"
stage="$(mktemp -d "$PWD/target/android.$lane.XXXXXX")"
trap 'rm -rf "$stage"' EXIT
abis=("${@:2}")
if [[ ${#abis[@]} -eq 0 ]]; then abis=(arm64-v8a x86_64); fi
set --
if [[ "$profile" == release ]]; then set -- --release; fi
phone_python="$(PYTHONHASHSEED=0 python3 scripts/prepare-phone-python.py)"
for abi in "${abis[@]}"; do
  case "$abi" in
    arm64-v8a) triple=aarch64-linux-android ;;
    x86_64) triple=x86_64-linux-android ;;
    *) echo "Unsupported Android ABI." >&2; exit 2 ;;
  esac
  name="${triple//-/_}"
  key="$(printf '%s' "$name" | tr '[:lower:]' '[:upper:]')"
  cc="$bin/${triple}28-clang"
  # Scope cross-compilation settings to the target. The proc macros and
  # UniFFI generator still run natively in the pinned host shell.
  env WORK_PHONE_PYTHON_DIR="$phone_python" "CC_$name=$cc" "CXX_$name=$cc++" "AR_$name=$bin/llvm-ar" \
    "CARGO_TARGET_${key}_LINKER=$cc" \
    "CARGO_TARGET_${key}_RUSTFLAGS=-C link-arg=-Wl,-z,max-page-size=16384" \
    cargo rustc --locked -p maple-work-mobile --lib --crate-type cdylib --target "$triple" "$@"
  source="target/$triple/$profile/libmaple_work_mobile.so"
  mkdir -p "$stage/jniLibs/$abi"
  "$bin/llvm-strip" --strip-unneeded "$source" -o "$stage/jniLibs/$abi/libmaple_work_mobile.so"
  if [[ ! -d "$stage/kotlin" ]]; then
    cargo run --locked -p maple-work-mobile --example mobile-bindings -- \
      "$source" "$stage/kotlin" kotlin
  fi
done
python3 scripts/android-resources.py "$stage"
cargo metadata --locked --format-version=1 --filter-platform aarch64-linux-android | \
  python3 -c '
import json, shutil, sys
from pathlib import Path
pkg, = (p for p in json.load(sys.stdin)["packages"] if p["name"] == "rustls-platform-verifier-android")
aar, = (Path(pkg["manifest_path"]).parent / "maven").rglob("*.aar")
shutil.copyfile(aar, sys.argv[1])
' "$stage/verifier.aar"
rm -rf "$out"
mv "$stage" "$out"
