#!/usr/bin/env python3
"""ONNX Runtime NuGet extraction works with unzip and falls back to Python 3."""

from __future__ import annotations

import hashlib
import os
from pathlib import Path
import shutil
import stat
import subprocess
import sys
import tempfile
import unittest
import warnings
import zipfile


ROOT = Path(__file__).resolve().parents[2]
NUGET_SCRIPT = ROOT / "apps/maple-research/frontend/src-tauri/scripts/onnxruntime-nuget.sh"
ESSENTIAL_TOOLS = ("chmod", "dirname", "grep", "mkdir", "mktemp", "mv", "rm")


def make_package(path: Path, entries: list[tuple[str, bytes]]) -> str:
    with warnings.catch_warnings():
        warnings.filterwarnings("ignore", message="Duplicate name:", category=UserWarning)
        with zipfile.ZipFile(path, "w", compression=zipfile.ZIP_DEFLATED) as archive:
            for name, data in entries:
                archive.writestr(name, data)
    return hashlib.sha256(path.read_bytes()).hexdigest()


def link_tools(bin_dir: Path, names: tuple[str, ...]) -> None:
    bin_dir.mkdir(parents=True, exist_ok=True)
    for name in names:
        source = shutil.which(name)
        if source is None:
            raise AssertionError(f"Required test tool not found on PATH: {name}")
        (bin_dir / name).symlink_to(source)


def write_executable(path: Path, body: str) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(body)
    path.chmod(0o755)


class OnnxRuntimeNugetExtract(unittest.TestCase):
    def setUp(self) -> None:
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name)
        self.out = self.root / "out"
        self.bash = shutil.which("bash")
        self.assertIsNotNone(self.bash)

    def make_bin_dir(self, *, include_unzip: bool, python_name: str | None) -> Path:
        bin_dir = self.root / f"bin-{include_unzip}-{python_name}"
        link_tools(bin_dir, ESSENTIAL_TOOLS)
        if include_unzip:
            link_tools(bin_dir, ("unzip",))
        if python_name is not None:
            (bin_dir / python_name).symlink_to(sys.executable)
        return bin_dir

    def run_extract(
        self,
        package: Path,
        package_sha256: str,
        pairs: list[tuple[str, Path]],
        bin_dir: Path,
    ) -> subprocess.CompletedProcess[str]:
        # Stub curl as a shell function copying the local fixture package so the
        # test runs offline inside the Nix sandbox without touching the network.
        args = " ".join(f'"{entry}" "{dest}"' for entry, dest in pairs)
        script = f"""
set -euo pipefail
source "{NUGET_SCRIPT}"
onnxruntime_nuget_package_url_for_version() {{ printf '%s\\n' "fixture://$1"; }}
onnxruntime_nuget_package_sha256_for_version() {{ printf '%s\\n' "{package_sha256}"; }}
curl() {{
  local output=""
  while [ "$#" -gt 0 ]; do
    if [ "$1" = "--output" ]; then
      output="$2"
      shift 2
    else
      shift
    fi
  done
  cat "{package}" > "${{output}}"
}}
verify_sha256() {{
  local label="$1" path="$2" expected="$3"
  [ "${{expected}}" = "{package_sha256}" ] || return 1
  cmp -s "{package}" "${{path}}"
}}
onnxruntime_nuget_extract_libraries "1.23.2" {args}
"""
        # Add cat and cmp to bin_dir for the test stubs above.
        for helper in ("cat", "cmp"):
            if not (bin_dir / helper).exists():
                link_tools(bin_dir, (helper,))
        env = {
            "PATH": str(bin_dir),
            "TMPDIR": str(self.root),
        }
        return subprocess.run(
            [self.bash, "--noprofile", "--norc", "-c", script],
            env=env,
            text=True,
            capture_output=True,
        )

    def test_extracts_multiple_libraries_with_unzip(self) -> None:
        package = self.root / "ort.nupkg"
        x64_bytes = b"\x7fELF-x64-payload"
        arm64_bytes = b"\x7fELF-arm64-payload"
        digest = make_package(
            package,
            [
                ("runtimes/osx-x64/native/libonnxruntime.dylib", x64_bytes),
                ("runtimes/osx-arm64/native/libonnxruntime.dylib", arm64_bytes),
            ],
        )
        bin_dir = self.make_bin_dir(include_unzip=True, python_name=None)
        dest_x64 = self.out / "x64/libonnxruntime.dylib"
        dest_arm64 = self.out / "arm64/libonnxruntime.dylib"

        result = self.run_extract(
            package,
            digest,
            [
                ("runtimes/osx-x64/native/libonnxruntime.dylib", dest_x64),
                ("runtimes/osx-arm64/native/libonnxruntime.dylib", dest_arm64),
            ],
            bin_dir,
        )
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(dest_x64.read_bytes(), x64_bytes)
        self.assertEqual(dest_arm64.read_bytes(), arm64_bytes)
        self.assertEqual(stat.S_IMODE(dest_x64.stat().st_mode), 0o755)

    def test_falls_back_to_python_when_unzip_is_missing(self) -> None:
        package = self.root / "ort-win.nupkg"
        dll_bytes = b"MZ\x90\x00onnxruntime-dll-bytes"
        digest = make_package(package, [("runtimes/win-x64/native/onnxruntime.dll", dll_bytes)])
        bin_dir = self.make_bin_dir(include_unzip=False, python_name="python")
        # Simulate the Windows Store python3 alias stub that exists on PATH but exits non-zero.
        write_executable(bin_dir / "python3", f"#!{self.bash}\nexit 9009\n")
        dest = self.out / "lib/onnxruntime.dll"

        result = self.run_extract(
            package,
            digest,
            [("runtimes/win-x64/native/onnxruntime.dll", dest)],
            bin_dir,
        )
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(dest.read_bytes(), dll_bytes)
        self.assertEqual(stat.S_IMODE(dest.stat().st_mode), 0o755)

    def test_rejects_missing_and_duplicate_entries_without_unzip(self) -> None:
        entry = "runtimes/win-x64/native/onnxruntime.dll"
        bin_dir = self.make_bin_dir(include_unzip=False, python_name="python3")

        missing_pkg = self.root / "missing.nupkg"
        missing_digest = make_package(missing_pkg, [("other/file.dll", b"nope")])
        missing_dest = self.out / "missing/onnxruntime.dll"
        missing = self.run_extract(missing_pkg, missing_digest, [(entry, missing_dest)], bin_dir)
        self.assertNotEqual(missing.returncode, 0)
        self.assertIn(f"Expected exactly one {entry} in the ONNX Runtime NuGet package; found 0.", missing.stderr)
        self.assertFalse(missing_dest.exists())

        dup_pkg = self.root / "dup.nupkg"
        dup_digest = make_package(dup_pkg, [(entry, b"one"), (entry, b"two")])
        dup_dest = self.out / "dup/onnxruntime.dll"
        dup = self.run_extract(dup_pkg, dup_digest, [(entry, dup_dest)], bin_dir)
        self.assertNotEqual(dup.returncode, 0)
        self.assertIn(f"Expected exactly one {entry} in the ONNX Runtime NuGet package; found 2.", dup.stderr)
        self.assertFalse(dup_dest.exists())

    def test_rejects_missing_and_duplicate_entries_with_unzip(self) -> None:
        entry = "runtimes/linux-x64/native/libonnxruntime.so"
        bin_dir = self.make_bin_dir(include_unzip=True, python_name=None)

        missing_pkg = self.root / "missing-unzip.nupkg"
        missing_digest = make_package(missing_pkg, [("other/file.so", b"nope")])
        missing_dest = self.out / "missing-unzip/libonnxruntime.so"
        missing = self.run_extract(missing_pkg, missing_digest, [(entry, missing_dest)], bin_dir)
        self.assertNotEqual(missing.returncode, 0)
        self.assertIn(f"Expected exactly one {entry} in the ONNX Runtime NuGet package; found 0.", missing.stderr)
        self.assertFalse(missing_dest.exists())

        dup_pkg = self.root / "dup-unzip.nupkg"
        dup_digest = make_package(dup_pkg, [(entry, b"one"), (entry, b"two")])
        dup_dest = self.out / "dup-unzip/libonnxruntime.so"
        dup = self.run_extract(dup_pkg, dup_digest, [(entry, dup_dest)], bin_dir)
        self.assertNotEqual(dup.returncode, 0)
        self.assertIn(f"Expected exactly one {entry} in the ONNX Runtime NuGet package; found 2.", dup.stderr)
        self.assertFalse(dup_dest.exists())

    def test_fails_clearly_when_neither_unzip_nor_python3_is_available(self) -> None:
        package = self.root / "ort-none.nupkg"
        digest = make_package(package, [("runtimes/win-x64/native/onnxruntime.dll", b"data")])
        bin_dir = self.make_bin_dir(include_unzip=False, python_name=None)
        dest = self.out / "none/onnxruntime.dll"

        result = self.run_extract(
            package,
            digest,
            [("runtimes/win-x64/native/onnxruntime.dll", dest)],
            bin_dir,
        )
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("Neither unzip nor Python 3 is available", result.stderr)
        self.assertFalse(dest.exists())


if __name__ == "__main__":
    unittest.main()
