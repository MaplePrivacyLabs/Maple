#!/usr/bin/env bash
# Native distribution packaging; this helper never builds source or publishes.
set +x
set -euo pipefail
umask 077

# Absolute native tools preserve the Xcode/keychain boundary. Tests can source
# this file and replace this function without exposing a production test switch.
macos_native() {
    local tool="$1"
    shift
    case "$tool" in
        spctl) /usr/sbin/spctl "$@" ;;
        /*) "$tool" "$@" ;;
        *) "/usr/bin/$tool" "$@" ;;
    esac
}

# Apple's timestamp server sometimes returns nothing ("A timestamp was expected
# but was not found"). --force makes a repeated signature replace the failed one.
macos_codesign() {
    local attempt
    for attempt in 1 2 3 4; do
        macos_native codesign "$@" && return 0
        ((attempt == 4)) || sleep $((attempt * 15))
    done
    return 1
}

# GitHub's macOS runners sometimes refuse a new image with "hdiutil: create
# failed - Resource busy" (release run 42441283859). Retry only the image step
# and remove any partial image before trying again.
macos_create_dmg() {
    local image="$1" component="$2" app="$3" volume="$4" attempt
    for attempt in 1 2 3 4; do
        # Share Chat's Finder layout. dmgbuild sizes the writable image from
        # the payload plus 128 MiB and writes .DS_Store without launching Finder.
        (umask 022
         dmgbuild -s "$component/../../scripts/ci/dmg-settings.py" \
             -D app="$app" -D background="$component/app/packaging/dmg-background.tiff" \
             -D volume_icon="$app/Contents/Resources/MapleAgent.icns" \
             "$volume" "$image") && return 0
        echo "dmgbuild failed (attempt $attempt of 4)" >&2
        rm -f -- "$image"
        ((attempt == 4)) || sleep $((attempt * 10))
    done
    return 1
}

macos_embed_dylibs() {
    local component="$1" binary="$2" app="$3"
    python3 "$component/scripts/macos-release-dylibs.py" "$binary" "$app"
}

# The CPython the python tool runs, prepared from its hash pin.
macos_bundle_python() {
    local component="$1" app="$2" staging="$3"
    python3 "$component/scripts/prepare-python.py" --distribution pbs \
        --destination "$staging/python-runtime/python"
    cp -R "$staging/python-runtime/python" "$app/Contents/Resources/python"
}

# Sign the bundled CPython inside-out: every Mach-O, then the interpreter with
# its own entitlements. Library validation stays off for the interpreter alone,
# so the python tool can load native extensions of the wheels it installs.
macos_sign_python() {
    local component="$1" app="$2" identity="$3" timestamp="$4" options="$5"
    shift 5
    local root="$app/Contents/Resources/python" executable code
    executable="$root/$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["executable"])' "$root/runtime.json")"
    [[ -f "$executable" && ! -L "$executable" ]] || { echo "bundled Python interpreter is missing" >&2; return 1; }
    while IFS= read -r -d '' code; do
        [[ "$code" != "$executable" ]] || continue
        if macos_native file -b "$code" | grep -q 'Mach-O'; then
            macos_codesign --force --sign "$identity" "$timestamp" --options runtime "$@" "$code"
        fi
    done < <(find "$root" -type f -print0)
    macos_codesign --force --sign "$identity" "$timestamp" --options "$options" \
        --entitlements "$component/app/packaging/macos-python-entitlements.plist" "$@" "$executable"
}

macos_archive_app() {
    local staging="$1" app_name="$2" archive="$3"
    # COPYFILE_DISABLE alone still permits BSDtar PAX xattrs and file flags.
    # Keep signed file bytes, public modes and links, but omit host metadata the
    # installer's fail-closed archive scanner intentionally rejects.
    COPYFILE_DISABLE=1 macos_native tar --no-xattrs --no-fflags --no-acls --no-mac-metadata \
        -czf "$archive" -C "$staging" "$app_name.app"
}

macos_release_cleanup() {
    local status=$?
    trap - EXIT INT TERM HUP
    if [[ "${macos_release_restore_search_list:-false}" == true ]]; then
        if ! macos_native security list-keychains -d user -s \
            ${macos_release_search_list[@]+"${macos_release_search_list[@]}"} >/dev/null; then
            echo "failed to restore the original macOS keychain search list" >&2
            [[ "$status" != 0 ]] || status=1
        fi
    fi
    if [[ -n "${macos_release_keychain:-}" ]]; then
        macos_native security delete-keychain "$macos_release_keychain" >/dev/null 2>&1 || true
    fi
    if [[ -n "${macos_release_mount:-}" ]]; then
        macos_native hdiutil detach "$macos_release_mount" -quiet >/dev/null 2>&1 || true
    fi
    [[ -z "${macos_release_staging:-}" ]] || rm -rf -- "$macos_release_staging"
    exit "$status"
}

macos_release_main() {
    if [[ $# -lt 3 || $# -gt 4 || ( $# == 4 && "$4" != --unsigned ) ]]; then
        echo "usage: macos-release-app.sh BINARY ARTIFACT_DIRECTORY BASENAME [--unsigned]" >&2
        return 2
    fi
    local binary="$1" output_dir="$2" basename="$3" unsigned=false
    [[ $# != 4 ]] || unsigned=true
    [[ "$basename" =~ ^[A-Za-z0-9._-]+$ ]] || { echo "invalid package basename" >&2; return 1; }
    [[ "$(uname -s)-$(uname -m)" == Darwin-arm64 ]] || { echo "macOS release packaging requires Apple Silicon" >&2; return 1; }
    local component
    component="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
    for name in APPLE_CERTIFICATE APPLE_CERTIFICATE_PASSWORD APPLE_ID APPLE_ID_PASSWORD APPLE_PASSWORD APPLE_TEAM_ID; do
        export -n "$name" 2>/dev/null || true
    done
    local app_name="${MAPLE_PACKAGE_APP_NAME:?}" bundle_id="${MAPLE_PACKAGE_BUNDLE_ID:?}"
    local profile="${MAPLE_PACKAGE_CHANNEL:?}" build_number="${MAPLE_PACKAGE_BUILD_NUMBER:-1}"
    local bundle_name
    bundle_name="$(python3 "$component/scripts/release-info.py" bundle-name "$profile" "$output_dir/build-info.json")"

    macos_release_staging="$(mktemp -d "$output_dir/.macos-release.XXXXXX")"
    macos_release_keychain=""
    macos_release_search_list=()
    macos_release_restore_search_list=false
    macos_release_mount=""
    trap macos_release_cleanup EXIT
    trap 'exit 130' INT
    trap 'exit 143' TERM
    trap 'exit 129' HUP
    local app="$macos_release_staging/$bundle_name.app"
    local frameworks="$app/Contents/Frameworks" executable="$app/Contents/MacOS/maple-agent"
    mkdir -p "$frameworks" "$app/Contents/MacOS" "$app/Contents/Resources"
    cp "$binary" "$executable"
    chmod 0755 "$executable"
    local icon=maple-agent
    [[ "$profile" != dev ]] || icon=maple-agent-dev
    # The asset catalog draws the icon in every macOS 26 style, with flat
    # copies for macOS 15. The .icns is the CFBundleIconFile fallback.
    cp "$component/app/packaging/$icon.car" "$app/Contents/Resources/Assets.car"
    cp "$component/app/packaging/$icon.icns" "$app/Contents/Resources/MapleAgent.icns"
    python3 "$component/scripts/release-info.py" plist "$profile" "$output_dir/build-info.json" \
        --build-number "$build_number" --output "$app/Contents/Info.plist"
    macos_embed_dylibs "$component" "$binary" "$app"

    local swift_tool
    swift_tool="$(macos_native xcrun --find swift-stdlib-tool)"
    macos_native "$swift_tool" --copy --scan-executable "$executable" --scan-folder "$frameworks" \
        --platform macosx --destination "$frameworks"
    macos_bundle_python "$component" "$app" "$macos_release_staging"
    # Public bundle contents must remain readable/executable after a CI runner's
    # private umask and ownership are encoded into the DMG and tar archive.
    chmod -R a+rX "$app"

    # Ad-hoc previews have no Team ID. Hardened-runtime library validation
    # would reject their bundled dylibs before main can run.
    local identity="-" timestamp=--timestamp=none app_options=0
    if [[ "$unsigned" == false ]]; then
        [[ -n "${APPLE_CERTIFICATE:-}" && -n "${APPLE_CERTIFICATE_PASSWORD:-}" \
           && -n "${APPLE_ID:-}" && -n "${APPLE_ID_PASSWORD:-}" && -n "${APPLE_TEAM_ID:-}" ]] || {
            echo "signed macOS packaging requires the desktop-signing credentials" >&2; return 1;
        }
        local certificate="$macos_release_staging/signing.p12" keychain_password cert_info
        macos_release_keychain="$macos_release_staging/signing.keychain-db"
        # codesign still consults the user's search list for identity/chain
        # resolution, even with --keychain. Private keychain creation does not
        # add it there. Preserve every existing quoted path and the default.
        local search_list search_path
        search_list="$(macos_native security list-keychains -d user)"
        printf '%s\n' "$search_list" | python3 -c '
import sys
for line in sys.stdin:
    value=line.strip()
    if not value: continue
    if len(value) < 3 or value[0] != "\"" or value[-1] != "\"" or not value[1:-1].startswith("/") or "\0" in value:
        raise SystemExit("invalid quoted macOS keychain search-list path")
    path=value[1:-1]
    sys.stdout.buffer.write(path.encode()+b"\0")' > "$macos_release_staging/search-list.paths"
        while IFS= read -r -d '' search_path; do
            macos_release_search_list+=("$search_path")
        done < "$macos_release_staging/search-list.paths"
        # Set this before any keychain operation: a failed mutation must also
        # restore the snapshot, including failures and signals during setup.
        macos_release_restore_search_list=true
        keychain_password="$(python3 -c 'import secrets; print(secrets.token_hex(24))')"
        printf '%s' "$APPLE_CERTIFICATE" | macos_native base64 -D > "$certificate"
        macos_native security create-keychain -p "$keychain_password" "$macos_release_keychain" >/dev/null
        macos_native security list-keychains -d user -s \
            ${macos_release_search_list[@]+"${macos_release_search_list[@]}"} \
            "$macos_release_keychain" >/dev/null
        macos_native security unlock-keychain -p "$keychain_password" "$macos_release_keychain" >/dev/null
        # The job owns this temporary keychain and deletes it on every exit.
        # Do not lock it during a long notarization wait; the password is discarded.
        macos_native security set-keychain-settings "$macos_release_keychain" >/dev/null
        macos_native security import "$certificate" -k "$macos_release_keychain" \
            -P "$APPLE_CERTIFICATE_PASSWORD" -T /usr/bin/codesign >/dev/null
        macos_native security set-key-partition-list -S apple-tool:,apple:,codesign: -s \
            -k "$keychain_password" "$macos_release_keychain" >/dev/null
        rm -f "$certificate"
        unset APPLE_CERTIFICATE APPLE_CERTIFICATE_PASSWORD keychain_password
        cert_info="$(macos_native security find-identity -v -p codesigning "$macos_release_keychain")"
        identity="$(printf '%s\n' "$cert_info" | python3 -c '
import re,sys
team=sys.argv[1]
matches=[m.group(1) for line in sys.stdin for m in [re.search(r"\b([0-9A-Fa-f]{40})\s+\"Developer ID Application:.*\("+re.escape(team)+r"\)\"",line)] if m]
if len(matches) != 1: raise SystemExit("expected exactly one Developer ID Application identity for the configured team")
print(matches[0])' "$APPLE_TEAM_ID")"
        timestamp=--timestamp
        app_options=runtime
    fi
    local keychain_args=()
    [[ -z "$macos_release_keychain" ]] || keychain_args=(--keychain "$macos_release_keychain")
    local library
    while IFS= read -r -d '' library; do
        macos_codesign --force --sign "$identity" "$timestamp" --options runtime \
            "${keychain_args[@]}" "$library"
    done < <(find "$frameworks" -type f -name '*.dylib' -print0)
    macos_sign_python "$component" "$app" "$identity" "$timestamp" "$app_options" "${keychain_args[@]}"
    macos_codesign --force --sign "$identity" "$timestamp" --options "$app_options" \
        --identifier "$bundle_id" --entitlements "$component/app/packaging/macos-entitlements.plist" \
        "${keychain_args[@]}" "$app"

    if [[ "$unsigned" == false ]]; then
        # Notary credentials live only in this temporary keychain. The default
        # keychain is unchanged and cleanup restores its original search list.
        macos_native xcrun notarytool store-credentials maple-agent-release \
            --keychain "$macos_release_keychain" --apple-id "$APPLE_ID" \
            --team-id "$APPLE_TEAM_ID" --password "$APPLE_ID_PASSWORD" >/dev/null
        unset APPLE_ID APPLE_ID_PASSWORD APPLE_TEAM_ID
        macos_native ditto -c -k --keepParent "$app" "$macos_release_staging/notarize.zip"
        macos_native xcrun notarytool submit "$macos_release_staging/notarize.zip" \
            --keychain "$macos_release_keychain" --keychain-profile maple-agent-release \
            --wait
        macos_native xcrun stapler staple "$app"
    fi
    # Stapling can create a new ticket file after signing under the private
    # process umask. Make every final public app member readable again.
    chmod -R a+rX "$app"

    local image="$output_dir/$basename.dmg"
    if ! macos_create_dmg "$image" "$component" "$app" "$app_name"; then
        macos_native /bin/df -h "$output_dir" "${TMPDIR:-/tmp}" >&2 || true
        return 1
    fi

    # dmgbuild does not propagate ditto failures. Check the mounted copy
    # before signing the image, including for ad hoc package rehearsals.
    macos_release_mount="$macos_release_staging/mount"
    mkdir "$macos_release_mount"
    macos_native hdiutil attach -readonly -nobrowse -noautoopen -mountpoint "$macos_release_mount" "$image" >/dev/null
    macos_native codesign --verify --deep "$macos_release_mount/$bundle_name.app"
    [[ -s "$macos_release_mount/.DS_Store" && -s "$macos_release_mount/.background.tiff" &&
        "$(readlink "$macos_release_mount/Applications")" == /Applications ]] || {
        echo "Incomplete Maple Work installer layout" >&2
        return 1
    }
    macos_native hdiutil detach "$macos_release_mount" -quiet
    macos_release_mount=""
    macos_codesign --force --sign "$identity" "$timestamp" "${keychain_args[@]}" "$output_dir/$basename.dmg"
    if [[ "$unsigned" == false ]]; then
        macos_native xcrun notarytool submit "$output_dir/$basename.dmg" \
            --keychain "$macos_release_keychain" --keychain-profile maple-agent-release \
            --wait
        macos_native xcrun stapler staple "$output_dir/$basename.dmg"
    fi
    macos_archive_app "$macos_release_staging" "$bundle_name" "$output_dir/$basename.app.tar.gz"
    chmod 0644 "$output_dir/$basename.dmg" "$output_dir/$basename.app.tar.gz"
}

if [[ "${BASH_SOURCE[0]}" == "$0" ]]; then
    macos_release_main "$@"
fi
