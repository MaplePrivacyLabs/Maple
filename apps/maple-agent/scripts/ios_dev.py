#!/usr/bin/env python3
"""Build a Work Dev device archive, or check a locally exported internal IPA."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import plistlib
import re
import runpy
import subprocess
import sys
import tempfile


WORK = Path(__file__).resolve().parents[1]
IOS = WORK / "ios"
DEV = json.loads((WORK / "release-profiles.json").read_text())["dev"]
BUNDLE = "cloud.opensecret.maple.agent.dev"
VERSION = re.search(r"^MARKETING_VERSION = (\S+)$", (IOS / "Work.xcconfig").read_text(), re.M)[1]
read_build_info = runpy.run_path(str(WORK / "scripts/macos-build-info.py"))["read_build_info"]
canonical_hash = runpy.run_path(
    str(WORK.parents[1] / "scripts/ci/canonical-ios-app-hash.py")
)["canonical_bundle_hash"]


def require(ok, message):
    if not ok:
        raise ValueError(message)


def source_revision():
    require(not subprocess.check_output(["git", "status", "--porcelain"], cwd=WORK),
            "Build and verify from a clean checkout")
    return subprocess.check_output(["git", "rev-parse", "--verify", "HEAD"], cwd=WORK, text=True).strip()


def archive_path(build, source):
    require(re.fullmatch(r"[1-9][0-9]{0,3}(?:\.[0-9]{1,2}){0,2}", build), "Invalid build number")
    return WORK / "target/ios/dev" / f"{VERSION}-{build}-{source[:12]}" / "MapleWork.xcarchive"


def check_identity(info, metadata, build, source, *, exported):
    expected = {
        "CFBundleIdentifier": BUNDLE,
        "CFBundleDisplayName": "Maple Work Dev",
        "CFBundleExecutable": "MapleWork",
        "CFBundleShortVersionString": VERSION,
        "CFBundleVersion": build,
        "CFBundleSupportedPlatforms": ["iPhoneOS"],
        "UIDeviceFamily": [1],
        "MapleWorkLane": "dev",
        "MapleWorkSource": source,
    }
    for key, value in expected.items():
        require(info.get(key) == value, f"Unexpected {key}")
    require("ITSAppUsesNonExemptEncryption" not in info, "Leave the export answer for App Store Connect")
    if exported:
        require(info.get("TFInternalTestingOnly") is True, "Missing internal-only TestFlight restriction")
    require(DEV["bundle_id"] == BUNDLE and DEV["pcr_environment"] == "development", "Wrong Dev profile")
    runtime = {k: DEV[k] for k in (
        "bundle_id", "api_url", "billing_api_url", "web_url", "client_id", "pcr_environment", "auth_origin",
    )}
    runtime.update(lane="dev", source_sha=source, relay="https://relay-dev.maple.ai/")
    require(metadata == runtime, "Unexpected Rust profile or source revision")


def check_signing(entitlements, profile, team):
    require(re.fullmatch(r"[A-Z0-9]{10}", team), "Set APPLE_TEAM_ID for verification")
    require(profile.get("TeamIdentifier") == [team] and "iOS" in profile["Platform"],
            "Wrong provisioning team or platform")
    require("ProvisionedDevices" not in profile and not profile.get("ProvisionsAllDevices"),
            "Expected App Store provisioning")
    for grants in [entitlements, profile["Entitlements"]]:
        require(grants.get("application-identifier") == f"{team}.{BUNDLE}" and
                grants.get("com.apple.developer.team-identifier") == team and
                grants.get("beta-reports-active") is True and grants.get("get-task-allow") is False,
                "Expected Work Dev distribution entitlements")


def check_app(app, build, source, *, exported):
    info = plistlib.loads((app / "Info.plist").read_bytes())
    binary = app / "MapleWork"
    check_identity(info, read_build_info(binary), build, source, exported=exported)
    require((app / "PrivacyInfo.xcprivacy").is_file(), "Missing iOS privacy manifest")
    platform = subprocess.check_output(["xcrun", "vtool", "-show-build", binary], text=True)
    require(re.findall(r"^\s*platform (\S+)", platform, re.M) == ["IOS"], "Expected an iPhone executable")
    imports = subprocess.check_output(["xcrun", "nm", "-u", binary])
    require(b"SCDynamicStore" not in imports, "Unexpected macOS dynamic store import")


def uuid(path):
    output = subprocess.check_output(["xcrun", "dwarfdump", "--uuid", path], text=True)
    match = re.fullmatch(r"UUID: ([0-9A-F-]{36}) \(arm64\) .+", output.strip())
    require(match, "Missing arm64 debug UUID")
    return match[1]


def archive(path, build, source):
    require(not path.exists(), "Archive already exists. Keep it and choose a new build number.")
    subprocess.run(["./scripts/ios-library.sh", "dev"], cwd=WORK, check=True)
    env = os.environ.copy()
    for key in ("SDKROOT CC CXX LD LDPLUSPLUS CFLAGS CXXFLAGS CPPFLAGS LDFLAGS NIX_LDFLAGS "
                "NIX_CFLAGS_COMPILE MACOSX_DEPLOYMENT_TARGET AR RANLIB STRIP").split():
        env.pop(key, None)
    subprocess.run([
        "xcrun", "xcodebuild", "-project", IOS / "MapleWork.xcodeproj", "-scheme", "MapleWorkDev",
        "-configuration", "Release", "-destination", "generic/platform=iOS",
        "-derivedDataPath", WORK / "target/ios/dev/build", "-archivePath", path,
        f"WORK_SOURCE_SHA={source}", f"CURRENT_PROJECT_VERSION={build}", "CODE_SIGNING_ALLOWED=NO",
        "archive",
    ], cwd=WORK, env=env, check=True)
    require(source_revision() == source, "Source changed during archive")


def verify_export(ipa, original, build, source, team):
    # Check a trusted local Xcode export. Remove the signature only from the
    # temporary copy, after checking it, as in the repository's iOS release lane.
    with tempfile.TemporaryDirectory() as tmp:
        subprocess.run(["ditto", "-x", "-k", ipa, tmp], check=True)
        payload = Path(tmp) / "Payload"
        app = payload / "MapleWork.app"
        require(list(payload.iterdir()) == [app] and not app.is_symlink(), "Unexpected IPA payload")
        subprocess.run(["codesign", "--verify", "--strict", app], check=True)
        grants = subprocess.check_output(["codesign", "-d", "--entitlements", "-", "--xml", app])
        profile = subprocess.check_output(["security", "cms", "-D", "-i", app / "embedded.mobileprovision"])
        check_signing(plistlib.loads(grants), plistlib.loads(profile), team)
        check_app(app, build, source, exported=True)
        require(uuid(app / "MapleWork") == uuid(original / "MapleWork"), "Export changed executable UUID")
        subprocess.run(["codesign", "--remove-signature", app], check=True)
        require(canonical_hash(app) == canonical_hash(original), "IPA does not match the archive")
    with ipa.open("rb") as f:
        print("Verified internal IPA SHA-256", hashlib.file_digest(f, "sha256").hexdigest())


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    commands.add_parser("archive").add_argument("build")
    verify = commands.add_parser("verify")
    verify.add_argument("build")
    verify.add_argument("ipa", type=Path)
    args = parser.parse_args()
    source = source_revision()
    path = archive_path(args.build, source)
    if args.command == "archive":
        archive(path, args.build, source)
    original = path / "Products/Applications/MapleWork.app"
    check_app(original, args.build, source, exported=False)
    require(uuid(original / "MapleWork") == uuid(path / "dSYMs/MapleWork.app.dSYM"),
            "Missing or mismatched dSYM")
    print(f"Maple Work Dev {VERSION} ({args.build}) at {source}", path)
    if args.command == "verify":
        verify_export(args.ipa, original, args.build, source, os.getenv("APPLE_TEAM_ID", ""))


if __name__ == "__main__":
    try:
        main()
    except (KeyError, OSError, ValueError, subprocess.CalledProcessError) as exc:
        sys.exit(f"Work Dev iOS check failed. {exc}")
