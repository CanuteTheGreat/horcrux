"""Unit tests for horcrux-wait-binary: an update that would be compiled only because its binary for this USE is missing waits (no Portage, no root)"""
import importlib.machinery
import importlib.util
import json
import os
import tempfile
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
SCRIPT = os.path.join(HERE, "..", "files", "horcrux-wait-binary")

FFMPEG = "[ebuild     U  ] media-video/ffmpeg-8.1.4:0/60.62.62::gentoo [8.1.3-r1:0/60.62.62::gentoo]"
OTHER = ["[binary     U  ] net-misc/curl-8.20.0-1::gentoo [8.19.0::gentoo]",
         "[ebuild  N     ] media-libs/libva-intel-media-driver-26.3.5-r2::gentoo",          # a new package: nothing to keep
         "[ebuild     U  ] sys-apps/horcrux-release-0.2.0_pre1::horcrux [0.1.0::horcrux]",   # ours
         "[ebuild     U  ] www-client/firefox-bin-162.0.2:rapid::gentoo [162.0.1:rapid::gentoo]",   # a vendor tarball, not a compile
         "[ebuild     UD ] dev-libs/x-1.0::gentoo [1.1::gentoo]"]                            # a downgrade


def load():
    loader = importlib.machinery.SourceFileLoader("hxwb", SCRIPT)
    m = importlib.util.module_from_spec(importlib.util.spec_from_loader("hxwb", loader))
    loader.exec_module(m)
    return m


class T(unittest.TestCase):
    def setUp(self):
        self.m = load()
        self.t = tempfile.TemporaryDirectory()
        d = self.t.name
        m = self.m
        m.MASK = d + "/etc/portage/package.mask/horcrux-wait-binary"
        m.STATE_DIR = d + "/state"
        m.STATE = d + "/state/wait-binary.json"
        m.CONF = d + "/autoupdate.conf"
        m.GLSA_DIR = d + "/glsa"
        self.plans = []

    def tearDown(self):
        self.t.cleanup()

    def plan(self, argv):
        """the next prepared plan; the mask file is read as Portage would (a masked exact version is not planned)"""
        mask = set()
        if os.path.exists(self.m.MASK):
            mask = {ln[1:].strip() for ln in open(self.m.MASK) if ln.startswith("=")}
        text = self.plans[0] if self.plans else ""
        out = [ln for ln in text.splitlines() if not any(f"] {c}:" in ln or f"] {c}::" in ln for c in mask)]
        return 0, "\n".join(out)

    def run_apply(self, text, **kw):
        self.plans = [text]
        return self.m.apply(plan=self.plan, **kw)

    def test_candidates_are_only_compiles_of_an_update_from_gentoo(self):
        c = self.m.plan_candidates("\n".join([FFMPEG] + OTHER))
        self.assertEqual(c, [("media-video/ffmpeg-8.1.4", "8.1.3-r1")])

    def test_a_compile_waits_and_the_installed_version_stays(self):
        st = self.run_apply("\n".join([FFMPEG] + OTHER))
        self.assertEqual([w["new_cpv"] for w in st["waiting"]], ["media-video/ffmpeg-8.1.4"])
        self.assertIn("=media-video/ffmpeg-8.1.4\n", open(self.m.MASK).read())
        self.assertIn("1 update waits for its ready-made package", self.m.say(st["waiting"]))
        # only the exact version is masked: nothing else
        self.assertEqual([ln for ln in open(self.m.MASK) if ln.startswith("=")], ["=media-video/ffmpeg-8.1.4\n"])

    def test_the_binary_arrives_and_the_hold_goes(self):
        self.run_apply(FFMPEG)
        st = self.run_apply("[binary     U  ] media-video/ffmpeg-8.1.4-1:0/60.62.62::gentoo [8.1.3-r1:0/60.62.62::gentoo]")
        self.assertEqual(st["waiting"], [])
        self.assertFalse(os.path.exists(self.m.MASK))

    def test_it_waits_at_most_n_days_then_compiles(self):
        self.run_apply(FFMPEG)
        s = json.load(open(self.m.STATE))
        s["seen"]["media-video/ffmpeg-8.1.4"] -= 4 * 86400            # first seen four days ago, the default is three
        json.dump(s, open(self.m.STATE, "w"))
        st = self.run_apply(FFMPEG)
        self.assertEqual(st["waiting"], [])
        self.assertFalse(os.path.exists(self.m.MASK))
        self.assertIn("waited 3 days", st["not_held"][0]["why"])
        # and it is not held again on the next run
        st = self.run_apply(FFMPEG)
        self.assertEqual(st["waiting"], [])

    def test_the_limit_is_configurable_and_zero_means_never(self):
        open(self.m.CONF, "w").write('WAIT_BINARY_DAYS="0"\n')
        st = self.run_apply(FFMPEG)
        self.assertEqual(st["waiting"], [])
        self.assertFalse(os.path.exists(self.m.MASK))

    def test_a_security_fix_is_never_held(self):
        os.makedirs(self.m.GLSA_DIR)
        open(self.m.GLSA_DIR + "/glsa-202612-01.xml", "w").write(
            '<glsa id="202612-01"><affected><package name="media-video/ffmpeg" auto="yes" arch="*">'
            '<unaffected range="ge">8.1.4</unaffected><vulnerable range="lt">8.1.4</vulnerable></package></affected></glsa>')
        st = self.run_apply(FFMPEG)
        self.assertEqual(st["waiting"], [])
        self.assertIn("security fix", st["not_held"][0]["why"])
        self.assertFalse(os.path.exists(self.m.MASK))

    def test_an_unrelated_glsa_does_not_stop_the_hold(self):
        os.makedirs(self.m.GLSA_DIR)
        open(self.m.GLSA_DIR + "/glsa-202612-02.xml", "w").write(
            '<glsa id="202612-02"><affected><package name="media-video/ffmpeg" auto="yes" arch="*">'
            '<unaffected range="ge">8.0</unaffected><vulnerable range="lt">8.0</vulnerable></package></affected></glsa>')   # the installed 8.1.3-r1 is not vulnerable
        st = self.run_apply(FFMPEG)
        self.assertEqual(len(st["waiting"]), 1)
        self.assertTrue(st["waiting"][0]["security_checked"])

    def test_without_glsa_data_it_holds_and_says_security_was_not_checked(self):
        st = self.run_apply(FFMPEG)
        self.assertFalse(st["waiting"][0]["security_checked"])

    def test_a_hold_that_breaks_the_plan_is_dropped(self):
        calls = []

        def plan(argv):
            masked = os.path.exists(self.m.MASK)
            calls.append(masked)
            return (1, "blocked") if masked else (0, FFMPEG)
        st = self.m.apply(plan=plan)
        self.assertEqual(st["waiting"], [])
        self.assertFalse(os.path.exists(self.m.MASK))
        self.assertIn("breaks the update plan", st["not_held"][0]["why"])

    def test_a_manual_update_lifts_every_hold(self):
        self.run_apply(FFMPEG)
        self.assertTrue(os.path.exists(self.m.MASK))
        st = self.run_apply(FFMPEG, manual=True)
        self.assertEqual(st["waiting"], [])
        self.assertFalse(os.path.exists(self.m.MASK))

    def test_a_plan_that_does_not_resolve_holds_nothing(self):
        st = self.m.apply(plan=lambda argv: (1, "!!! masked or don't exist"))
        self.assertEqual(st["waiting"], [])
        self.assertIn("does not resolve", st["error"])


if __name__ == "__main__":
    unittest.main()
