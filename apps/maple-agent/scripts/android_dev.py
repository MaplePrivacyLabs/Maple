#!/usr/bin/env python3
"""Check the signed, internal Work Dev APK built by just android-dev."""
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile
from zipfile import ZipFile

from mobile_dev import BUNDLE, DEV, WORK, check_runtime, require


APK = WORK / "android/app/build/outputs/apk/dev/internal/app-dev-internal.apk"
ABIS = {"arm64-v8a", "x86_64"}
RUST = "libmaple_work_mobile.so"


def check_package(badging):
    fields = badging.splitlines()
    require(fields and fields[0].startswith(f"package: name='{BUNDLE}' "), "Wrong application ID")
    require(f"application-label:'{DEV['display_name']}'" in fields, "Wrong app label")
    require("application-debuggable" not in fields and "application-testOnly" not in fields
            and "testOnly='true'" not in fields[0],
            "Expected the internal, non-debuggable app")
    require("minSdkVersion:'28'" in fields and "targetSdkVersion:'36'" in fields, "Unexpected SDK range")
    require(any(line.startswith("launchable-activity: name='cloud.opensecret.maple.work.MainActivity'")
                for line in fields), "Missing Work launcher")


def check_native_files(files):
    require(len(files) == len(set(files)), "Repeated JNI library")
    require({name.split("/")[1] for name in files} == ABIS, "Unexpected Android ABI set")
    for abi in ABIS:
        for library in (RUST, "libjnidispatch.so"):
            require(f"lib/{abi}/{library}" in files, f"{abi} missing {library}")


def check_alignment(name, headers):
    alignments = re.findall(r"(?m)^\s*LOAD\s+.*?align 2\*\*(\d+)", headers)
    require(alignments and all(int(n) >= 14 for n in alignments), f"{name} needs 16 KB alignment")


def check_libraries(tools, source):
    with ZipFile(APK) as package, tempfile.TemporaryDirectory() as folder:
        files = [name for name in package.namelist() if name.startswith("lib/") and name.endswith(".so")]
        check_native_files(files)
        image = Path(folder) / "library.so"
        for name in files:
            image.write_bytes(package.read(name))
            headers = subprocess.check_output([tools / "llvm-objdump", "-p", image], text=True)
            check_alignment(name, headers)
        for abi in ABIS:
            runtime = package.read(f"lib/{abi}/{RUST}")
            staged = WORK / "target/android/dev/jniLibs" / abi / RUST
            require(staged.read_bytes() == runtime, f"{abi} contains a stale Rust library")
            image.write_bytes(runtime)
            info = Path(folder) / f"{abi}.json"
            subprocess.run([tools / "llvm-objcopy", "--dump-section", f".maple_info={info}", image], check=True)
            check_runtime(json.loads(info.read_bytes()), source)


def main():
    sdk = Path(os.environ["ANDROID_HOME"])
    ndk = Path(os.environ.get("ANDROID_NDK_HOME", sdk / "ndk/27.2.12479018"))
    tools = sdk / "build-tools/35.0.0"
    host = "darwin-x86_64" if sys.platform == "darwin" else "linux-x86_64"
    source = subprocess.check_output(["git", "rev-parse", "--verify", "HEAD"], cwd=WORK, text=True).strip()
    subprocess.run([tools / "apksigner", "verify", APK], check=True)
    subprocess.run([tools / "zipalign", "-c", "-P", "16", "4", APK], check=True)
    check_package(subprocess.check_output([tools / "aapt2", "dump", "badging", APK], text=True))
    check_libraries(ndk / "toolchains/llvm/prebuilt" / host / "bin", source)
    print(f"Maple Work Dev Android at {source}\n{APK}\nSHA-256 {hashlib.sha256(APK.read_bytes()).hexdigest()}")


if __name__ == "__main__":
    main()
