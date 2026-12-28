#!/usr/bin/env python3
"""Pure parts of the JustTheTip phone lane: which paths trigger a run, the scenario list, the driver mapping."""
import os
import re
import sys
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
os.environ["HXPL_APP"] = "justthetip"
os.environ.setdefault("HXPL_STATE", "/tmp/hxpl-test-justthetip")
import lane as L          # noqa: E402
import drv_jtt            # noqa: E402

CFG = L.CFG


class Relevant(unittest.TestCase):
    def test_app_paths_trigger(self):
        for p in ("shared/src/commonMain/kotlin/x.kt", "androidApp/build.gradle.kts", "gradle/libs.versions.toml", "build.gradle.kts",
                  "settings.gradle.kts", "gradle.properties", "ci/release-launch-smoke.sh", "ci/emulator-tests.sh"):
            self.assertTrue(L.relevant([p]), p)

    def test_other_paths_do_not(self):
        for p in ("wearApp/src/main/x.kt", "iosApp/a.swift", "store/listing.txt", "README.md", "docs/a.md", ".forgejo/workflows/ci.yml",
                  "CHANGELOG.md", "ci/osv-scan.sh"):
            self.assertFalse(L.relevant([p]), p)


class Config(unittest.TestCase):
    def test_packages_and_tracks(self):
        self.assertEqual(CFG["pkgs"][0], "com.canutethegreat.justthetip")
        self.assertEqual(CFG["pkgs"], ["com.canutethegreat.justthetip", "com.canutethegreat.justthetip.debug",
                                       "com.canutethegreat.justthetip.debug.test"])
        self.assertEqual(CFG["play_pkg"], CFG["pkgs"][0])
        self.assertEqual(tuple(CFG["tracks"]), ("production", "internal"))
        self.assertFalse(CFG["release_needs_bundle"])
        self.assertEqual(CFG["driver"], "drv_jtt")

    def test_scenarios(self):
        names = [s["name"] for s in CFG["scenarios_main"]]
        self.assertEqual(names[0], "release-launch")       # the published artifact comes first
        self.assertEqual(len(names), len(set(names)))
        rel = CFG["scenarios_main"][0]
        self.assertEqual(rel["uninstall"], [CFG["pkgs"][0]])    # debug-signed: cannot update over the Play-signed app
        inst = CFG["scenarios_main"][1]
        self.assertNotIn(CFG["pkgs"][0], inst["uninstall"])
        self.assertGreaterEqual(inst["min_tests"], 26)
        self.assertEqual(inst["apk_remote"], ["app-debug.apk", "app-debug-androidTest.apk"])
        for s in CFG["scenarios_main"] + CFG["scenarios_release"]:
            self.assertIn("kind", s)
            self.assertTrue(os.path.isfile(os.path.join(HERE, "jtt", {"release-launch": "release_launch.sh", "instrumented": "instrumented.sh"}[s["kind"]])))
        self.assertEqual(CFG["scenarios_release"][0]["uninstall"], [])   # Play APK: same signature, installed over the store app

    def test_scenarios_for_release_get_the_apk(self):
        sc = L.scenarios_for_release("/x/50.apk")
        self.assertEqual(sc[0]["apk_file"], "/x/50.apk")

    def test_ship_and_state(self):
        self.assertEqual(CFG["ship"], ["jtt/build.sh"])
        self.assertTrue(os.path.isfile(os.path.join(HERE, CFG["ship"][0])))
        self.assertTrue(CFG["remote_dir"].endswith("/plphone/justthetip"))
        self.assertEqual(CFG["build_lock"], CFG["shared_dir"] + "/build.lock")
        self.assertEqual(CFG["repo_url"], "https://git.canutethegreat.com/CanuteTheGreat/justthetip.git")


class Driver(unittest.TestCase):
    def test_command_kinds(self):
        ctx = {}
        argv, env = drv_jtt.command(ctx, {"kind": "release-launch"}, {})
        self.assertTrue(argv[-1].endswith("jtt/release_launch.sh"))
        argv, env = drv_jtt.command(ctx, {"kind": "instrumented", "min_tests": 26}, {})
        self.assertTrue(argv[-1].endswith("jtt/instrumented.sh"))
        self.assertEqual(env["JTT_MIN_TESTS"], "26")
        with self.assertRaises(L.Infra):
            drv_jtt.command(ctx, {"kind": "nope"}, {})

    def test_up_without_bundle_is_empty(self):
        self.assertEqual(drv_jtt.up({"job": {"kind": "release"}, "out": "/tmp"}), {})


class Classify(unittest.TestCase):
    def test_fail_line_is_red_infra_is_not(self):
        self.assertEqual(L.classify(1, "ok - x\nFAIL the release build crashed on launch\n")[0], "fail")
        self.assertEqual(L.classify(2, "INFRA adb: phone not reachable\n")[0], "inconclusive")


if __name__ == "__main__":
    unittest.main()
