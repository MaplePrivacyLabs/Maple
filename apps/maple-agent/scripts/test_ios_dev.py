"""Exercise the release checks without an Apple account, Xcode or a signed fixture."""
import plistlib
import unittest

import ios_dev as ios
from mobile_dev import DEV


SOURCE = "a" * 40
TEAM = "A123456789"


class WorkDevTests(unittest.TestCase):
    def setUp(self):
        self.info = dict(
            CFBundleIdentifier="cloud.opensecret.maple.agent.dev",
            CFBundleDisplayName="Maple Work Dev", CFBundleExecutable="MapleWork",
            CFBundleShortVersionString=ios.VERSION, CFBundleVersion="1.1",
            CFBundleSupportedPlatforms=["iPhoneOS"], UIDeviceFamily=[1, 2],
            MapleWorkLane="dev", MapleWorkSource=SOURCE, TFInternalTestingOnly=True,
        )
        self.info["UISupportedInterfaceOrientations~ipad"] = [
            "UIInterfaceOrientationPortrait", "UIInterfaceOrientationPortraitUpsideDown",
            "UIInterfaceOrientationLandscapeLeft", "UIInterfaceOrientationLandscapeRight",
        ]
        self.info["UIApplicationSceneManifest"] = {"UIApplicationSupportsMultipleScenes": False}
        self.rust = {k: DEV[k] for k in (
            "bundle_id", "api_url", "billing_api_url", "web_url", "client_id", "pcr_environment", "auth_origin",
        )}
        self.rust.update(lane="dev", source_sha=SOURCE, relay="https://relay-dev.maple.ai/")
        self.grants = {
            "application-identifier": f"{TEAM}.{ios.BUNDLE}",
            "com.apple.developer.team-identifier": TEAM,
            "beta-reports-active": True,
            "get-task-allow": False,
        }
        self.profile = dict(Entitlements=self.grants, Platform=["iOS"], TeamIdentifier=[TEAM])

    def test_export_options(self):
        options = plistlib.loads((ios.IOS / "DevExportOptions.plist").read_bytes())
        self.assertEqual(options["method"], "app-store-connect")
        self.assertEqual(options["destination"], "export")
        self.assertIs(options["testFlightInternalTestingOnly"], True)
        self.assertIs(options["manageAppVersionAndBuildNumber"], False)

    def test_exact_restriction_only_on_export(self):
        ios.check_identity(self.info, self.rust, "1.1", SOURCE, exported=True)
        self.info.pop("TFInternalTestingOnly")
        ios.check_identity(self.info, self.rust, "1.1", SOURCE, exported=False)
        for change in ({}, {"TFInternalTestingOnly": False}, {"TFInternalTestingOnly": "true"},
                       {"TFInternalTestingOnly": 1}):
            with self.subTest(change=change), self.assertRaises(ValueError):
                ios.check_identity(self.info | change, self.rust, "1.1", SOURCE, exported=True)

    def test_app_identity(self):
        for key, value in [
            ("CFBundleIdentifier", "cloud.opensecret.maple.dev"),
            ("CFBundleIdentifier", "cloud.opensecret.maple.agent"),
            ("CFBundleSupportedPlatforms", ["iPhoneSimulator"]),
            ("UIDeviceFamily", [1]), ("UIDeviceFamily", [2]), ("UIDeviceFamily", [1, 2, 3]),
            ("UIRequiresFullScreen", True),
            ("UISupportedInterfaceOrientations~ipad", ["UIInterfaceOrientationPortrait"]),
            ("UIApplicationSceneManifest", {"UIApplicationSupportsMultipleScenes": True}),
            ("CFBundleVersion", "1.2"), ("MapleWorkSource", "b" * 40),
            ("MapleWorkLane", "dev-relay"), ("ITSAppUsesNonExemptEncryption", False),
        ]:
            with self.subTest(key=key), self.assertRaises(ValueError):
                ios.check_identity(self.info | {key: value}, self.rust, "1.1", SOURCE, exported=True)

    def test_runtime_settings_come_from_binary(self):
        for key in self.rust:
            with self.subTest(key=key), self.assertRaises(ValueError):
                ios.check_identity(self.info, self.rust | {key: "other"}, "1.1", SOURCE, exported=True)

    def test_distribution_grants(self):
        ios.check_signing(self.grants, self.profile, TEAM)
        for key, value in [
            ("get-task-allow", True), ("beta-reports-active", 1),
            ("application-identifier", TEAM + ".*"), ("com.apple.developer.team-identifier", "other"),
        ]:
            invalid = self.grants | {key: value}
            with self.subTest(key=key), self.assertRaises(ValueError):
                ios.check_signing(invalid, self.profile, TEAM)
            with self.subTest(profile=key), self.assertRaises(ValueError):
                ios.check_signing(self.grants, self.profile | {"Entitlements": invalid}, TEAM)
        for change in ({"ProvisionedDevices": []}, {"ProvisionsAllDevices": True}, {"TeamIdentifier": []}):
            with self.subTest(change=change), self.assertRaises(ValueError):
                ios.check_signing(self.grants, self.profile | change, TEAM)

    def test_archive_path(self):
        self.assertIn("1.1", ios.archive_path("1.1", SOURCE).parent.name)
        for build in ("", "../dev", "1.1/other", "1.1.1.1", "1abc"):
            with self.subTest(build=build), self.assertRaises(ValueError):
                ios.archive_path(build, SOURCE)


if __name__ == "__main__":
    unittest.main()
