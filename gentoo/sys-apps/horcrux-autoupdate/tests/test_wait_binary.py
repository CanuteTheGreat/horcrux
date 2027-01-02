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
        m.MAKE_CONF = d + "/etc/portage/make.conf"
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

    def ebuild(self, repo, cp, ver, body):
        cat, pn = cp.split("/")
        d = f"{self.t.name}/var/db/repos/{repo}/{cat}/{pn}"
        os.makedirs(d, exist_ok=True)
        with open(f"{d}/{pn}-{ver}.ebuild", "w") as f:
            f.write(body)

    def test_only_what_really_compiles_is_held(self):
        """run 72984 / PM 2026-12-31: a package that only unpacks, downloads or copies something finished is never held, and neither is anything of our overlay"""
        self.m.ROOT = self.t.name
        self.ebuild("gentoo", "media-video/ffmpeg", "8.1.4", "EAPI=8\ninherit multilib-minimal\nsrc_configure() { :; }\n")
        self.ebuild("gentoo", "net-misc/vendor", "2.0", "EAPI=8\nQA_PREBUILT=\"opt/vendor/*\"\nsrc_install() { insinto /opt; doins -r . ; }\n")
        self.ebuild("gentoo", "app-misc/files-only", "2.0", "EAPI=8\ninherit systemd\nsrc_install() { dobin foo; }\n")
        self.ebuild("gentoo", "dev-libs/built", "2.0", "EAPI=8\ninherit cmake\n")
        plan = "\n".join([FFMPEG,
                          "[ebuild     U  ] net-misc/vendor-2.0::gentoo [1.0::gentoo]",
                          "[ebuild     U  ] app-misc/files-only-2.0::gentoo [1.0::gentoo]",
                          "[ebuild     U  ] dev-libs/built-2.0::gentoo [1.0::gentoo]",
                          "[ebuild     U  ] acct-user/foo-1-r1::gentoo [1::gentoo]",
                          "[ebuild     U  ] virtual/bar-2::gentoo [1::gentoo]",
                          "[ebuild     U  ] app-emulation/horcrux-bin-0.2.0_pre202612311219::horcrux [0.1.0_p202612260008::horcrux]",
                          "[ebuild     U  ] sys-apps/horcrux-core-1-r26::horcrux [1-r25::horcrux]"])
        self.assertEqual([c for c, _ in self.m.plan_candidates(plan)], ["media-video/ffmpeg-8.1.4", "dev-libs/built-2.0"])

    def test_a_hold_file_of_the_old_version_is_released_with_the_next_apply(self):
        """the old rule held horcrux-bin (PM 2026-12-31); the next apply rewrites the mask from the plan, and the plan has no compile of ours"""
        os.makedirs(os.path.dirname(self.m.MASK))
        with open(self.m.MASK, "w") as f:
            f.write("=app-emulation/horcrux-bin-0.2.0_pre202612311219\n=sys-apps/horcrux-core-1-r26\n")
        plan = "[ebuild     U  ] app-emulation/horcrux-bin-0.2.0_pre202612311219::horcrux [0.1.0_p202612260008::horcrux]"
        st = self.run_apply(plan)
        self.assertEqual(st["waiting"], [])
        self.assertFalse(os.path.exists(self.m.MASK))

    def test_prune_releases_an_old_hold_of_our_overlay_without_a_plan(self):
        self.m.ROOT = self.t.name
        self.ebuild("horcrux", "app-emulation/horcrux-bin", "0.2.0_pre202612311219", "EAPI=8\n")
        self.ebuild("gentoo", "media-video/ffmpeg", "8.1.4", "EAPI=8\nsrc_configure() { :; }\n")
        os.makedirs(os.path.dirname(self.m.MASK))
        with open(self.m.MASK, "w") as f:
            f.write("# owned\n=app-emulation/horcrux-bin-0.2.0_pre202612311219\n=media-video/ffmpeg-8.1.4\n")
        self.assertEqual(self.m.prune_mask(), ["app-emulation/horcrux-bin-0.2.0_pre202612311219"])
        self.assertEqual([ln for ln in open(self.m.MASK) if ln.startswith("=")], ["=media-video/ffmpeg-8.1.4\n"])
        os.remove(self.m.MASK)
        with open(self.m.MASK, "w") as f:
            f.write("# owned\n=app-emulation/horcrux-bin-0.2.0_pre202612311219\n")
        self.m.prune_mask()
        self.assertFalse(os.path.exists(self.m.MASK))

    def test_the_sync_hook_says_one_plain_line_with_name_reason_and_date_only_when_something_is_held_newly(self):
        import io
        import contextlib
        self.m.ROOT = self.t.name
        self.plans = [FFMPEG]
        def main(*a):
            out = io.StringIO()
            with contextlib.redirect_stdout(out):
                self.m.apply_plan = self.plan
                self.m.main(list(a))
            return out.getvalue()
        orig = self.m.apply
        self.m.apply = lambda manual=False, plan=None: orig(manual=manual, plan=self.plan)
        first = main("apply", "--quiet")
        self.assertEqual(len(first.strip().splitlines()), 1, first)
        self.assertIn("media-video/ffmpeg", first)
        self.assertIn("would be compiled here", first)
        self.assertRegex(first, r"since \d{4}-\d\d-\d\d")
        self.assertEqual(main("apply", "--quiet"), "")          # nothing new: nothing printed
        self.plans = []
        self.assertEqual(main("apply", "--quiet"), "")

    def test_a_compile_waits_and_the_installed_version_stays(self):
        st = self.run_apply("\n".join([FFMPEG] + OTHER))
        self.assertEqual([w["new_cpv"] for w in st["waiting"]], ["media-video/ffmpeg-8.1.4"])
        self.assertIn("=media-video/ffmpeg-8.1.4\n", open(self.m.MASK).read())
        self.assertIn("1 update waits for its ready-made package", self.m.say(st["waiting"]))
        # only the exact version is masked: nothing else
        self.assertEqual([ln for ln in open(self.m.MASK) if ln.startswith("=")], ["=media-video/ffmpeg-8.1.4\n"])

    TREE = "\n".join([
        "[binary     U  ] kde-apps/kup-1.3-1:0::gentoo [1.2:0::gentoo]",
        "[ebuild  N     ]  dev-libs/libgit2-1.9.8:0/1.9::gentoo  USE=\"ssh\"",
        "[ebuild  N     ]   net-libs/llhttp-9.5.0:0/9.5::gentoo",
        "[binary     U  ] net-misc/curl-8.20.0-1::gentoo [8.19.0::gentoo]"])

    def tree_plan(self, tree):
        """a plan function that answers a tree request with the tree (minus what the mask holds, with its children) and a flat request with the flat lines"""
        def plan(argv):
            mask = set()
            if os.path.exists(self.m.MASK):
                mask = {ln[1:].strip() for ln in open(self.m.MASK) if ln.startswith("=")}
            out, skip_ind = [], None
            for ln in tree.splitlines():
                ind = len(ln.split("]", 1)[1]) - len(ln.split("]", 1)[1].lstrip())
                if skip_ind is not None and ind > skip_ind:
                    continue
                skip_ind = None
                if any(ln.split("]", 1)[1].strip().startswith(c) for c in mask):
                    skip_ind = ind
                    continue
                out.append(ln if "--tree" in argv else ln.replace("]  ", "] ").replace("]   ", "] "))
            return 0, "\n".join(out)
        return plan

    def test_a_new_dependency_without_a_binary_holds_the_update_that_needs_it(self):
        # kde-openrc run 76414: dev-libs/libgit2 and net-libs/llhttp are NEW packages with no binary; only an update pulls them
        self.ebuild("gentoo", "dev-libs/libgit2", "1.9.8", "inherit cmake\n")
        self.ebuild("gentoo", "net-libs/llhttp", "9.5.0", "inherit cmake\n")
        st = self.m.apply(plan=self.tree_plan(self.TREE))
        self.assertEqual([w["new_cpv"] for w in st["waiting"]], ["kde-apps/kup-1.3"])
        self.assertEqual(st["waiting"][0]["needs_new"], ["dev-libs/libgit2-1.9.8", "net-libs/llhttp-9.5.0"])
        self.assertEqual([ln for ln in open(self.m.MASK) if ln.startswith("=")], ["=kde-apps/kup-1.3\n"])      # the new package itself is never masked
        said = self.m.say(st["waiting"])
        self.assertIn("needs the new package dev-libs/libgit2-1.9.8, net-libs/llhttp-9.5.0, which has no binary yet", said)
        # nothing of it is planned any more: what is left plans no compile
        rc, left = self.tree_plan(self.TREE)(["--tree"])
        self.assertNotIn("libgit2", left)

    def test_a_new_package_nothing_can_wait_for_stays_planned_and_is_reported(self):
        self.ebuild("gentoo", "dev-libs/libgit2", "1.9.8", "inherit cmake\n")
        st = self.m.apply(plan=self.tree_plan("[ebuild  N     ] dev-libs/libgit2-1.9.8:0/1.9::gentoo"))
        self.assertEqual(st["waiting"], [])
        self.assertTrue(any("new package without a binary" in n["why"] for n in st["not_held"]))

    def test_a_new_dependency_of_a_security_fix_is_not_held(self):
        self.ebuild("gentoo", "dev-libs/libgit2", "1.9.8", "inherit cmake\n")
        self.m.security_fix = lambda cp, old, new: True
        st = self.m.apply(plan=self.tree_plan(self.TREE))
        self.assertEqual(st["waiting"], [])

    def test_a_stale_mutter_exclude_of_an_old_image_is_dropped_by_the_sync_hook(self):
        mc = self.t.name + "/make.conf"
        self.m.MAKE_CONF = mc
        open(mc, "w").write('EMERGE_DEFAULT_OPTS="--jobs=4 --usepkg-exclude=x11-wm/mutter --usepkg-exclude=sys-fs/zfs"\nOTHER="x"\n')
        self.assertEqual(self.m.drop_stale_excludes(), ["x11-wm/mutter"])
        self.assertEqual(open(mc).read(), 'EMERGE_DEFAULT_OPTS="--jobs=4 --usepkg-exclude=sys-fs/zfs"\nOTHER="x"\n')
        self.assertEqual(self.m.drop_stale_excludes(), [])          # idempotent
        open(mc, "w").write('EMERGE_DEFAULT_OPTS="--usepkg-exclude=x11-wm/mutter"\n')
        self.m.drop_stale_excludes()
        self.assertEqual(open(mc).read(), 'EMERGE_DEFAULT_OPTS=""\n')
        self.m.apply(plan=lambda argv: (0, ""))                      # apply() does it before the first plan
        self.assertNotIn("mutter", open(mc).read())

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
