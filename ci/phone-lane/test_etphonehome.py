"""Pure parts of the ETPhoneHome lane config/driver. Run: python3 test_etphonehome.py"""
import os
import re
import subprocess
import sys
import unittest

os.environ["HXPL_APP"] = "etphonehome"
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import lane as L  # noqa: E402
import drv_etph  # noqa: E402

CFG = L.CFG
HERE = os.path.dirname(os.path.abspath(__file__))


class T(unittest.TestCase):
    def test_relevant(self):
        for p in ("android/app/build.gradle", "desktop/linux/src/main.rs", "protocol/src/lib.rs", ".forgejo/scripts/build-linux-release.sh"):
            self.assertTrue(L.relevant([p]), p)
        for p in ("store/listing.json", "openwrt/Makefile", "docs/FAQ.md", ".forgejo/workflows/android-ci.yml", "README.md"):
            self.assertFalse(L.relevant([p]), p)

    def test_config(self):
        self.assertEqual(CFG["pkgs"], ["solutions.errant.etph"])      # never the legacy com.etphonehome
        self.assertEqual(CFG["driver"], "drv_etph")
        self.assertFalse(CFG["release_needs_bundle"])
        self.assertEqual(CFG["forgejo_repo"], "CanuteTheGreat/etphonehome")
        self.assertTrue(os.path.isfile(f"{HERE}/{CFG['ship'][0]}"))

    def test_scenarios(self):
        names = [s["name"] for s in CFG["scenarios_main"]]
        self.assertEqual(names, ["usb-tunnel", "wifi-tls"])
        for s in CFG["scenarios_main"]:
            self.assertEqual(s["apk_remote"], "app-debug-hooks.apk")
        rel = CFG["scenarios_release"]
        self.assertEqual([s["kind"] for s in rel], ["release-smoke"])
        self.assertIn("solutions.errant.etph", rel[0]["uninstall"])    # Play-signed over the debug-signed copy needs an uninstall
        self.assertEqual(len(L.scenarios_for_release("/x.apk")[0]["apk_file"]), len("/x.apk"))
        kinds = set(re.findall(r"^(\S+)\)$", open(f"{HERE}/etph/scenario.sh").read(), re.M))
        for s in CFG["scenarios_main"] + rel:
            self.assertIn(s["kind"], kinds)

    def test_scripts_parse(self):
        for f in ("etph/scenario.sh", "etph/lib.sh", "etph/build.sh", "etph/adb-shim.sh"):
            self.assertEqual(subprocess.run(["bash", "-n", f"{HERE}/{f}"]).returncode, 0, f)

    def test_parse_env(self):
        e = drv_etph.parse_env("ETPH_CLIENT='/a/b'\nETPH_CLIENT_VERSION='etphonehome 0.9.8'\nX=1\n")
        self.assertEqual(e["ETPH_CLIENT"], "/a/b")
        self.assertEqual(e["ETPH_CLIENT_VERSION"], "etphonehome 0.9.8")

    def test_classify(self):
        self.assertEqual(L.classify(1, "FAIL usb nothing\n")[0], "fail")
        self.assertEqual(L.classify(2, "INFRA the outside\n")[0], "inconclusive")


if __name__ == "__main__":
    unittest.main()
