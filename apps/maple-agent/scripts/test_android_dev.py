"""Exercise the APK verification rules even on a host without the Android SDK."""
import unittest

import android_dev as android


BADGING = """package: name='cloud.opensecret.maple.agent.dev' versionCode='1' versionName='0.1.0'
minSdkVersion:'28'
targetSdkVersion:'36'
application-label:'Maple Work Dev'
launchable-activity: name='cloud.opensecret.maple.work.MainActivity'  label='' icon=''
"""


class WorkAndroidTests(unittest.TestCase):
    def test_only_internal_dev(self):
        android.check_package(BADGING)
        for metadata in (
            "", BADGING.replace("agent.dev", "agent.native_local"),
            BADGING.replace("agent.dev", "agent.native_dev_relay"),
            BADGING.replace("Work Dev", "Work"), BADGING.replace("MainActivity", "OtherActivity"),
            BADGING + "application-debuggable\n", BADGING + "application-testOnly\n",
            BADGING.replace("28", "31"), BADGING.replace("36", "33"),
        ):
            with self.subTest(metadata=metadata), self.assertRaises(ValueError):
                android.check_package(metadata)

    def test_both_native_runtimes_and_jna(self):
        files = [f"lib/{abi}/{lib}" for abi in ("arm64-v8a", "x86_64")
                 for lib in ("libmaple_work_mobile.so", "libjnidispatch.so")]
        android.check_native_files(files)
        for bad in ([files[0]] + files, files + ["lib/x86/libjnidispatch.so"],
                    files[:2], files[1:], files[:-1]):
            with self.subTest(files=bad), self.assertRaises(ValueError):
                android.check_native_files(bad)

    def test_every_load_segment_handles_16k_pages(self):
        line = "    LOAD off 0x00001000 vaddr 0x00001000 paddr 0x00001000 align 2**"
        android.check_alignment("work", line + "14\n" + line + "16")
        for bad in ("", "invalid", line + "14\n" + line + "12"):
            with self.subTest(headers=bad), self.assertRaises(ValueError):
                android.check_alignment("work", bad)


if __name__ == "__main__":
    unittest.main()
