#!/usr/bin/env bash
set -euo pipefail

# Run from the Maple root through: nix develop --no-update-lock-file .#apple -c <this script>
source "$(cd "$(dirname "${BASH_SOURCE[0]}")/../../ci" && pwd)/_common.sh"
use_xcode_toolchain
unset LIBRARY_PATH
require_ios_simulator_runtime_for_xcode
verify_ios_onnxruntime_manifest
verify_rust_lockfile

if [[ $# -gt 1 || ( $# -eq 1 && "$1" != --dev ) ]]; then
  echo "Usage: build-simulator.sh [--dev]" >&2
  exit 2
fi

# Tauri regenerates these files even for simulator builds. Restore the caller's
# exact starting bytes, including any uncommitted edits, on every exit.
storekit_build_state="$(mktemp -d)"
for file in Info.plist maple_iOS.entitlements; do
  if [[ -f "${TAURI_DIR}/gen/apple/maple_iOS/${file}" ]]; then
    cp "${TAURI_DIR}/gen/apple/maple_iOS/${file}" "${storekit_build_state}/${file}"
  fi
done
restore_storekit_build_state() {
  if [[ -f "$storekit_build_state/original-paths.json" ]]; then
    python3 "$SCRIPT_DIR/ios-build-profile.py" restore --state-dir "$storekit_build_state"
  fi
  for file in Info.plist maple_iOS.entitlements; do
    if [[ -f "${storekit_build_state}/${file}" ]]; then
      cp "${storekit_build_state}/${file}" "${TAURI_DIR}/gen/apple/maple_iOS/${file}"
    fi
  done
  rm -rf "${storekit_build_state}"
}
trap restore_storekit_build_state EXIT

config='{"build":{"beforeBuildCommand":null}}'
if [[ "${1:-}" == --dev ]]; then
  # The Dev app needs the matching native callback scheme, icons and compiled
  # environment. Reuse the profile builder without signing or uploading an IPA.
  source "$SCRIPT_DIR/ios-variant.sh"
  export MAPLE_IOS_VARIANT=dev
  configure_ios_variant
  export VITE_STOREKIT_EXPERIMENT=1
  install_frontend_deps
  configure_reproducible_build_metadata
  build_frontend_dist
  profile_args=(--variant dev --source-sha "$(git -C "$REPO_ROOT" rev-parse HEAD)" --build-number 1)
  python3 "$SCRIPT_DIR/ios-build-profile.py" prepare "${profile_args[@]}" \
    --frontend-hash "$MAPLE_FRONTEND_DIST_TREE_SHA256" --state-dir "$storekit_build_state"
  config="$storekit_build_state/tauri-build-config.json"
else
  export VITE_STOREKIT_EXPERIMENT=1
  (cd "$FRONTEND_DIR" && bun run build)
fi

(cd "${TAURI_DIR}" && ./scripts/setup-ios-cargo-config.sh)
export ORT_LIB_LOCATION="${TAURI_DIR}/onnxruntime-ios/onnxruntime.xcframework/ios-arm64-simulator"
export ORT_SKIP_DOWNLOAD=true IPHONEOS_DEPLOYMENT_TARGET=16.0
cd "${FRONTEND_DIR}"
rm -rf "${TAURI_DIR}/gen/apple/build/arm64-sim" "${TAURI_DIR}/gen/apple/build/maple_iOS.xcarchive"
bun tauri ios build --debug --target aarch64-sim --ci --config "$config"
if [[ "${1:-}" == --dev ]]; then
  app="$TAURI_DIR/gen/apple/build/arm64-sim/Maple Dev.app"
  require_ios_scene_manifest "$app"
  python3 "$SCRIPT_DIR/ios-build-profile.py" verify-app "$app" "${profile_args[@]}"
  verify_frontend_dist_unchanged
  python3 "$REPO_ROOT/scripts/testing/storekit/prepare-simulator-products.py" --dev
else
  python3 "$REPO_ROOT/scripts/testing/storekit/prepare-simulator-products.py"
  python3 "$REPO_ROOT/scripts/testing/storekit/prepare-xcode.py"
fi
