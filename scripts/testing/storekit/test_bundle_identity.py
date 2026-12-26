"""Checks for the bundle identity used when preparing and running simulator tests."""

from pathlib import Path
import plistlib
import runpy
import tempfile
import unittest

from run import bundle_digest


class BundleIdentityTests(unittest.TestCase):
    def test_preparation_accepts_only_the_selected_app_on_simulator(self):
        script = Path(__file__).with_name("prepare-simulator-products.py")
        validate = runpy.run_path(str(script))["validate"]
        with tempfile.TemporaryDirectory() as temporary:
            for dev in (False, True):
                bundle = Path(temporary) / ("Maple Dev.app" if dev else "Maple.app")
                bundle.mkdir()
                (bundle / "Maple").touch()
                path = bundle / "Info.plist"
                info = {
                    "CFBundleIdentifier": "cloud.opensecret.maple.dev" if dev else "cloud.opensecret.maple",
                    "CFBundleExecutable": "Maple",
                    "DTPlatformName": "iphonesimulator",
                }
                path.write_bytes(plistlib.dumps(info))
                _, original, updated = validate(bundle, dev=dev)
                self.assertTrue(updated["NSAppTransportSecurity"]["NSAllowsLocalNetworking"])
                with self.assertRaises(ValueError):
                    validate(bundle, dev=not dev)
                self.assertEqual(path.read_bytes(), original)
                path.write_bytes(plistlib.dumps(dict(info, DTPlatformName="iphoneos")))
                with self.assertRaises(ValueError):
                    validate(bundle, dev=dev)

    def test_debug_dylib_and_resources_are_part_of_identity(self):
        with tempfile.TemporaryDirectory() as temporary:
            bundle = Path(temporary) / "Maple.app"
            bundle.mkdir()
            (bundle / "Maple").write_bytes(b"unchanged executable stub")
            dylib = bundle / "Maple.debug.dylib"
            dylib.write_bytes(b"implementation one")
            resource = bundle / "Info.plist"
            resource.write_bytes(b"resource one")
            original = bundle_digest(bundle)
            self.assertEqual(original, bundle_digest(bundle))
            dylib.write_bytes(b"implementation two")
            changed_code = bundle_digest(bundle)
            self.assertNotEqual(original, changed_code)
            resource.write_bytes(b"resource two")
            changed_resource = bundle_digest(bundle)
            self.assertNotEqual(changed_code, changed_resource)
            resource.rename(bundle / "Other.plist")
            self.assertNotEqual(changed_resource, bundle_digest(bundle))

    def test_symlinks_hash_the_reference_without_reading_outside_bundle(self):
        with tempfile.TemporaryDirectory() as temporary:
            directory = Path(temporary)
            bundle = directory / "Maple.app"
            bundle.mkdir()
            external = directory / "outside"
            external.write_bytes(b"outside content")
            link = bundle / "reference"
            link.symlink_to("../outside")
            original = bundle_digest(bundle)
            external.write_bytes(b"unrelated outside change")
            self.assertEqual(original, bundle_digest(bundle))
            link.unlink()
            link.symlink_to("../different-outside")
            self.assertNotEqual(original, bundle_digest(bundle))


if __name__ == "__main__":
    unittest.main()
