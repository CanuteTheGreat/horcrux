#!/usr/bin/env python3
"""Pure parts of the SSHerpa lane config: trigger paths, scenario list sanity."""
import os
import re
import sys
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
import apps_ssherpa as A   # noqa: E402

C = A.CFG


def relevant(paths):
    return any(re.search(p, f) for f in paths for p in C["relevant"])


class Relevant(unittest.TestCase):
    def test_app_paths_trigger(self):
        for f in ("android/app/src/main/kotlin/X.kt", "shared/src/A.kt", "plugin-sdk/x", "sshj-patched/a", "terminal-view-patched/b",
                  "terminal-emulator-patched/c", "dev-scripts/qa-device-evidence.py", "build.gradle.kts", "settings.gradle.kts",
                  "gradle/libs.versions.toml", "gradle.properties"):
            self.assertTrue(relevant([f]), f)

    def test_other_paths_do_not(self):
        for f in ("site/index.html", "backend/src/x.kt", "README.md", "dev-scripts/blackscreen-soak.py", "docs/a.md", "androidx/x"):
            self.assertFalse(relevant([f]), f)


class Config(unittest.TestCase):
    def test_basics(self):
        self.assertEqual(C["branch"], "master")
        self.assertEqual(C["pkgs"][0], "app.ssherpa")
        self.assertEqual(set(C["pkgs"]), {"app.ssherpa", "app.ssherpa.debug", "app.ssherpa.debug.test", "app.ssherpa.sessionstest"})
        self.assertEqual(C["tracks"], ("production", "internal"))
        self.assertFalse(C["release_needs_bundle"])
        self.assertTrue(C["repo_url"].endswith("/CanuteTheGreat/SSHerpa.git"))

    def test_scenarios(self):
        for group in ("scenarios_main", "scenarios_release"):
            names = [s["name"] for s in C[group]]
            self.assertEqual(len(names), len(set(names)))
            for s in C[group]:
                self.assertIn(s["kind"], ("device-evidence", "copy-paste", "config-import"))
                self.assertEqual(s["fail_rcs"], [1])
                self.assertIn(s["package"], ("app.ssherpa", "app.ssherpa.debug"))
                if s["kind"] == "config-import":
                    self.assertIn(s["variant"], ("wildcard", "order"))
        for s in C["scenarios_main"]:
            self.assertIn(s["apk_remote"], ("app-debug.apk", "app-release.apk"))
            self.assertNotIn("apk_file", s)
            # a debug-signed app.ssherpa can only go on after the store app is removed; the debug build must not remove the store app
            if s["package"] == "app.ssherpa":
                self.assertIn("app.ssherpa", s["uninstall"])
            else:
                self.assertNotIn("app.ssherpa", s["uninstall"])
        for s in C["scenarios_release"]:
            self.assertNotIn("apk_remote", s)       # lane fills apk_file with Play's universal APK
            self.assertEqual(s["package"], "app.ssherpa")

    def test_release_build_last(self):
        self.assertEqual(C["scenarios_main"][-1]["apk_remote"], "app-release.apk")
        self.assertEqual([s["apk_remote"] for s in C["scenarios_main"]].count("app-release.apk"), 1)


if __name__ == "__main__":
    unittest.main()
