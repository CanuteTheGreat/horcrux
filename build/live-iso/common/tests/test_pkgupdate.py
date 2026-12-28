"""liveinst/pkgupdate.py: the package update during the install (binary only, never fails the install, says what happened)."""
import json
import os
import sys
import tempfile
import unittest

sys.path.insert(0, os.path.join(os.path.dirname(__file__), "..", "overlay", "usr", "lib", "live-installer"))
from liveinst import pkgupdate as PU  # noqa: E402

PLAN_OK = "[binary     U  ] sys-apps/foo-2::ctg [1]\n[binary   R    ] app-misc/bar-3::gentoo\n"


class FakeInst:
    """records the commands; `script` maps a command prefix to (rc, output)"""

    def __init__(self, script, c=None, p=None):
        self.c, self.p = c or {}, p or {"update_version_atoms": ["sys-apps/foo"]}
        self.target = tempfile.mkdtemp()
        self.cmds, self.logs, self.progs, self.script = [], [], [], script
        os.makedirs(f"{self.target}/etc")

    def log(self, l):
        self.logs.append(l)

    def prog(self, pct, note):
        self.progs.append((pct, note))

    def run(self, cmd, check=True, input_=None, line_cb=None, chroot=False, env=None):
        self.cmds.append(list(cmd))
        key = " ".join(cmd)
        for pre, (rc, out) in self.script.items():
            if key.startswith(pre):
                for l in out.splitlines(True):
                    (line_cb or self.log)(l)
                return rc
        return 0


class T(unittest.TestCase):
    def test_wanted(self):
        self.assertTrue(PU.wanted({}, {}))
        self.assertFalse(PU.wanted({"update_packages": "no"}, {}))
        self.assertFalse(PU.wanted({}, {"update_packages": False}))
        self.assertIsNotNone(PU.problem({"update_packages": "maybe"}))
        c = {}
        PU.from_answers(c, {"update": {"packages": "no"}})
        self.assertEqual(c["update_packages"], "no")

    def test_never_compiles(self):
        a = PU.emerge_args()
        self.assertIn("--usepkgonly", a)
        self.assertIn("--getbinpkg", a)
        self.assertNotIn("--usepkg", a)       # --usepkg alone would fall back to a source build
        # --usepkgonly alone reinstalls every package the binhost merely REBUILT (same version): 204 merges on a fresh image (run 64429)
        self.assertIn("--rebuilt-binaries=n", a)
        self.assertIn("--ask=n", a)

    def test_plan_parse(self):
        b, s = PU.parse_plan(PLAN_OK + "[ebuild  N    ] dev-lang/rust-1::gentoo\n")
        self.assertEqual(b, ["sys-apps/foo-2::ctg", "app-misc/bar-3::gentoo"])
        self.assertEqual(s, ["dev-lang/rust-1::gentoo"])
        self.assertEqual(PU.progress_of(">>> Installing (3 of 17) sys-apps/foo-2::ctg"), (3, 17, "sys-apps/foo-2::ctg"))

    def test_offline_keeps_image_and_says_so(self):
        i = FakeInst({"portageq best_version": (0, "sys-apps/foo-1\n")})
        r = PU.run(i, probe=lambda: (False, "URLError: no route"))
        self.assertEqual(r["status"], "offline")
        self.assertFalse([c for c in i.cmds if c[:2] == ["emerge", "-p"] or c[0] == "emerge-webrsync"])   # nothing touched the network
        self.assertIn("NOT updated", PU.done_rows(i.c)[0][1])
        self.assertIn("foo-1", PU.done_rows(i.c)[0][1])
        self.assertTrue(PU.done_warning(i.c))
        saved = json.load(open(f"{i.target}/{PU.RESULT_REL}"))
        self.assertEqual(saved["status"], "offline")

    def test_updated(self):
        i = FakeInst({"emerge -p": (0, PLAN_OK), "emerge --update": (0, ">>> Installing (1 of 2) sys-apps/foo-2::ctg\n>>> Installing (2 of 2) app-misc/bar-3\n"),
                      "portageq best_version": (0, "sys-apps/foo-2\n")})
        r = PU.run(i, probe=lambda: (True, "HTTP 200"))
        self.assertEqual(r["status"], "updated")
        self.assertEqual(r["packages"], 2)
        self.assertIn("foo-2", PU.done_rows(i.c)[0][1])
        self.assertEqual(PU.done_warning(i.c), "")
        self.assertTrue(any("(2 of 2)" in n for _, n in i.progs))

    def test_file_two_packages_list_stays_with_its_owner(self):
        """baselayout's upgrade deleted /usr/lib/os-release (owned by horcrux-release): the old owner's entry is dropped before the update"""
        p = {"update_version_atoms": ["sys-apps/foo"], "update_unclaim": [["usr/lib/os-release", "sys-apps/baselayout", "sys-apps/horcrux-release"]]}
        i = FakeInst({"emerge -p": (0, PLAN_OK), "emerge --update": (0, ">>> Installing (1 of 2) sys-apps/foo-2::ctg\n")}, p=p)
        db = f"{i.target}/var/db/pkg/sys-apps"
        for d, body in (("baselayout-2.14", "obj /usr/lib/os-release abc 1\nobj /etc/fstab abc 1\n"), ("horcrux-release-0.1.0", "obj /usr/lib/os-release abc 1\n")):
            os.makedirs(f"{db}/{d}")
            open(f"{db}/{d}/CONTENTS", "w").write(body)
        PU.run(i, probe=lambda: (True, "HTTP 200"))
        self.assertEqual(open(f"{db}/baselayout-2.14/CONTENTS").read(), "obj /etc/fstab abc 1\n")
        self.assertIn("/usr/lib/os-release", open(f"{db}/horcrux-release-0.1.0/CONTENTS").read())
        # without the new owner installed nothing is touched
        j = FakeInst({"emerge -p": (0, PLAN_OK)}, p=p)
        os.makedirs(f"{j.target}/var/db/pkg/sys-apps/baselayout-2.14")
        open(f"{j.target}/var/db/pkg/sys-apps/baselayout-2.14/CONTENTS", "w").write("obj /usr/lib/os-release abc 1\n")
        PU.run(j, probe=lambda: (True, "HTTP 200"))
        self.assertIn("os-release", open(f"{j.target}/var/db/pkg/sys-apps/baselayout-2.14/CONTENTS").read())

    def test_tree_by_rsync_snapshot_only_as_fallback(self):
        """the daily snapshot lags the binhost (run 66471: Portage went back to kernel 6.18.68 although 6.18.71_p1 was installed): rsync first"""
        i = FakeInst({"emerge -p": (0, PLAN_OK), "emerge --update": (0, ">>> Installing (1 of 2) sys-apps/foo-2::ctg\n")})
        PU.run(i, probe=lambda: (True, ""))
        self.assertIn(["emerge", "--sync", "-q", "gentoo"], i.cmds)
        self.assertFalse([c for c in i.cmds if c[0] == "emerge-webrsync"])
        j = FakeInst({"emerge --sync": (1, "rsync: connection refused\n"), "emerge -p": (0, PLAN_OK), "emerge --update": (0, ">>> Installing (1 of 2) sys-apps/foo-2::ctg\n")})
        os.makedirs(f"{j.target}/var/db/repos/gentoo/profiles")
        open(f"{j.target}/var/db/repos/gentoo/profiles/categories", "w").write("sys-apps\n")
        PU.run(j, probe=lambda: (True, ""))
        self.assertTrue([c for c in j.cmds if c[0] == "emerge-webrsync"])

    def test_source_build_refused(self):
        i = FakeInst({"emerge -p": (0, "[ebuild  N    ] dev-lang/rust-1::gentoo\n")})
        r = PU.run(i, probe=lambda: (True, ""))
        self.assertEqual(r["status"], "failed")
        self.assertFalse([c for c in i.cmds if c[0] == "emerge" and "-p" not in c and "--sync" not in c])      # the real emerge never started

    def test_unresolvable_is_failed_not_exception(self):
        i = FakeInst({"emerge -p": (1, "!!! All binary packages for x are masked\n")})
        r = PU.run(i, probe=lambda: (True, ""))
        self.assertEqual(r["status"], "failed")
        self.assertIn("NOT updated", PU.result_text(r))

    def test_turned_off(self):
        i = FakeInst({}, c={"update_packages": "no"})
        r = PU.run(i, probe=lambda: self.fail("must not probe"))
        self.assertEqual(r["status"], "skipped")

    def test_current(self):
        i = FakeInst({"emerge -p": (0, "")})
        self.assertEqual(PU.run(i, probe=lambda: (True, ""))["status"], "current")


if __name__ == "__main__":
    unittest.main()
