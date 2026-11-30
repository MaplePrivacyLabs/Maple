"""The Linux package and installer keep the Agent icon in the hicolor directory of its real size."""

import importlib.util
import json
import os
from pathlib import Path
import sys
import tempfile
import unittest

SCRIPTS = Path(__file__).resolve().parent


def load(name, filename):
    spec = importlib.util.spec_from_file_location(name, SCRIPTS / filename)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def png(width, height):
    """Enough of a PNG for code that reads the IHDR size."""
    return (b"\x89PNG\r\n\x1a\n" + (13).to_bytes(4, "big") + b"IHDR"
            + width.to_bytes(4, "big") + height.to_bytes(4, "big") + b"\x08\x06\x00\x00\x00" + b"\x00" * 4)


class AppImageIconTests(unittest.TestCase):
    def setUp(self):
        self.appimage = load("linux_release_appimage", "linux-release-appimage.py")
        self.temporary = tempfile.TemporaryDirectory()
        self.root = Path(self.temporary.name)
        self.component = self.root / "component"
        (self.component / "app/packaging").mkdir(parents=True)
        self.metadata = {"channel": "prod", "bundle_id": "cloud.opensecret.maple.agent", "app_name": "Maple Work"}

    def tearDown(self):
        self.temporary.cleanup()

    def stage(self, width, height):
        (self.component / "app/packaging/maple-agent.png").write_bytes(png(width, height))
        appdir = self.root / "AppDir"
        appdir.mkdir()
        return appdir, self.appimage.stage_metadata(appdir, self.component, self.metadata)[1]

    def test_icon_is_staged_in_the_directory_of_its_size(self):
        appdir, icon = self.stage(512, 512)
        self.assertEqual(icon, appdir / "usr/share/icons/hicolor/512x512/apps/cloud.opensecret.maple.agent.png")
        self.assertEqual((appdir / ".DirIcon").resolve(), icon.resolve())

    def test_non_square_icon_is_rejected(self):
        with self.assertRaises(self.appimage.PackagingError):
            self.stage(512, 256)


@unittest.skipUnless(sys.platform == "linux", "the installer is Linux-only")
class InstallerIconTests(unittest.TestCase):
    BUNDLE_ID = "cloud.opensecret.maple.agent.dev"

    def setUp(self):
        self.install = load("linux_install", "linux-install.py")
        self.temporary = tempfile.TemporaryDirectory()
        self.root = Path(self.temporary.name)
        self.home = self.root / "home"
        self.home.mkdir(mode=0o755)
        os.chmod(self.home, 0o755)

    def tearDown(self):
        self.temporary.cleanup()

    def bundle(self, icon_dir, icon):
        bundle = self.root / "maple-agent-dev.app"
        files = {
            "bundle.json": (json.dumps({
                "format": "maple-agent-linux-bundle-v1", "product": "maple-agent", "profile": "dev",
                "version": "0.0.26", "build": "1", "source_sha": "0" * 40, "bundle_id": self.BUNDLE_ID,
                "entrypoint": "AppRun", "executable": "usr/bin/maple-agent"}).encode(), 0o644),
            "AppRun": (b"#!/bin/sh\n", 0o755),
            "install.sh": (b"#!/bin/sh\n", 0o755),
            "usr/bin/maple-agent": (b"\x7fELF", 0o755),
            "usr/lib/ld-linux-x86-64.so.2": (b"#!/bin/sh\n", 0o755),
            "usr/share/maple-agent/install.py": (b"", 0o644),
            f"usr/share/icons/hicolor/{icon_dir}/apps/{self.BUNDLE_ID}.png": (icon, 0o644),
        }
        for relative, (data, mode) in files.items():
            path = bundle / relative
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_bytes(data)
            os.chmod(path, mode)
        for directory in (bundle, *bundle.rglob("*")):
            if directory.is_dir():
                os.chmod(directory, 0o755)
        return bundle

    def installed_icon(self, size):
        return self.home / f".local/share/icons/hicolor/{size}/apps/{self.BUNDLE_ID}.png"

    def test_512_icon_installs_into_512x512(self):
        paths = self.install.install(self.bundle("512x512", png(512, 512)), self.home)
        self.assertEqual(paths["icon"], self.installed_icon("512x512"))
        self.assertEqual(self.installed_icon("512x512").read_bytes(), png(512, 512))
        self.assertFalse(self.installed_icon("256x256").exists())

    def test_bundle_staged_at_256_still_installs_there(self):
        self.install.install(self.bundle("256x256", png(256, 256)), self.home)
        self.assertTrue(self.installed_icon("256x256").is_file())

    def test_icon_in_the_wrong_size_directory_installs_nothing(self):
        with self.assertRaisesRegex(self.install.InstallError, "does not match"):
            self.install.install(self.bundle("256x256", png(512, 512)), self.home)
        self.assertFalse((self.home / ".local/maple-agent-dev.app").exists())
        self.assertFalse(self.installed_icon("256x256").exists())


if __name__ == "__main__":
    unittest.main()
