"""vmtest/packages.py: the installed published image gets today's packages; needs() says 'package of commit X did not arrive'."""
import os
import subprocess
import sys
import unittest

sys.path.insert(0, os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))
from vmtest import packages  # noqa: E402


class Node:
    name = "n"

    def __init__(self, out):
        self.out = out
        self.cmds = []

    def execute(self, cmd, timeout=60):
        self.cmds.append(cmd)
        return 0, self.out


class M:
    def __init__(self):
        self.checks, self.notes = [], []

    def check(self, n, ok, d=""):
        self.checks.append((n, ok, d))

    def note(self, n, ok, d=""):
        self.notes.append((n, ok, d))


def git_says(stamp):
    return lambda cmd, **k: subprocess.CompletedProcess(cmd, 0, stdout=stamp + "\n", stderr="")


class T(unittest.TestCase):
    def test_stamp(self):
        self.assertEqual(packages.stamp("app-emulation/horcrux-bin-0.1.0_p202612260008"), "202612260008")
        self.assertEqual(packages.stamp("app-emulation/horcrux-bin-0.2.0_pre202612261742"), "202612261742")
        self.assertIsNone(packages.stamp("app-emulation/horcrux-bin-0.1.0"))

    def test_script_is_binary_only_and_three_passes(self):
        s = packages.script()
        self.assertIn("--usepkgonly", s)
        self.assertEqual(s.count("@world"), 3)
        self.assertNotIn("--usepkg ", s)

    def test_one_package_update_is_binary_first_and_has_no_world_pass(self):
        # mgmt-redundancy (run 69261): the published image carries netguard -r1; the package update must be what the scenario tests, in minutes
        s = packages.script(("sys-apps/horcrux-netguard",))
        self.assertNotIn("@world", s)
        self.assertNotIn("--usepkgonly", s)       # overlay packages are mostly not in the binhost: the ebuild is the fallback, as in horcrux-autoupdate
        self.assertIn("--usepkg ", s)
        self.assertIn("--getbinpkg", s)
        self.assertIn("emaint sync -r horcrux", s)
        self.assertNotIn("--deep", s.split("named packages")[1])
        self.assertTrue(s.split("named packages")[1].split(";")[1].endswith("--oneshot sys-apps/horcrux-netguard"))
        self.assertIn("sys-apps/horcrux-repo-config", s)
        self.assertNotIn("sys-apps/horcrux-core", s)          # the config package only, not the heavy dependency tree
        self.assertLess(s.index("emerge --sync"), s.index("named packages"))

    def test_one_package_update_fails_with_the_emerge_exit_code(self):
        s = packages.script(("sys-apps/horcrux-netguard",))
        self.assertTrue(s.rstrip().endswith("exit $rc"))
        self.assertIn("rc=$?", s)

    def test_whole_update_is_unchanged_without_a_package_list(self):
        self.assertEqual(packages.script(), packages.script(None))
        self.assertIn("sys-apps/horcrux-core", packages.script())

    def test_os_release_stays_with_its_owner(self):
        s = packages.script()
        self.assertLess(s.index("baselayout-*/CONTENTS"), s.index("emerge-webrsync"))
        self.assertIn("horcrux-release", s)

    def test_package_older_than_the_commit_is_red(self):
        m = M()
        with self.assertRaises(AssertionError) as e:
            packages.needs(m, Node("app-emulation/horcrux-bin-0.1.0_p202612260008"), "a" * 40, "feature", run=git_says("202612270300"))
        self.assertIn("package of commit aaaaaaaa did not arrive", m.checks[0][2])
        self.assertFalse(m.checks[0][1])

    def test_package_newer_than_the_commit_is_green(self):
        m = M()
        packages.needs(m, Node("app-emulation/horcrux-bin-0.2.0_pre202612270400"), "a" * 40, "feature", run=git_says("202612270300"))
        self.assertTrue(m.checks[0][1])

    def test_unknown_version_is_a_note_not_a_verdict(self):
        m = M()
        packages.needs(m, Node("app-emulation/horcrux-bin-0.1.0"), "a" * 40, "feature", run=git_says("202612270300"))
        self.assertEqual(m.checks, [])
        self.assertTrue(m.notes)


FIX = os.path.join(os.path.dirname(os.path.abspath(__file__)), "fixtures")


class Explain(unittest.TestCase):
    def test_use_mismatch_names_package_and_cause(self):
        log = open(os.path.join(FIX, "newest-packages-kde-openrc-mesa-use.log")).read()
        why = packages.explain(log)
        self.assertTrue(why.startswith("USE: media-libs/mesa-26.2.7"), why)
        self.assertIn("gtk-4.22.5-r2", why)
        self.assertLessEqual(len(why), 330)

    def test_masked_binary(self):
        log = ('Calculating dependencies... done!\n'
               'emerge: All binary packages that could satisfy "app-editors/neovim" have been masked.\n'
               '!!! One of the following masked packages is required to complete your request:\n'
               '- app-editors/neovim-0.11.5::gentoo (masked by: use flag configuration mismatch)\n\n')
        self.assertTrue(packages.explain(log).startswith("USE: app-editors/neovim-0.11.5"))

    def test_only_last_resolution_counts(self):
        log = ('Calculating dependencies\nemerge: there are no binary packages to satisfy "x/old"\n'
               'Calculating dependencies\nemerge: there are no binary packages to satisfy "x/new"\n')
        self.assertIn("x/new", packages.explain(log))
        self.assertTrue(packages.explain(log).startswith("NO-BINARY"))

    def test_update_compile_failure_names_package_and_phase(self):
        log = (">>> Emerging (1 of 2) sys-apps/fwupd-2.1.10::gentoo\n * ERROR: sys-apps/fwupd-2.1.10::gentoo failed (configure phase):\n"
               'meson.build:5:12: ERROR: Dependency "libusb_init_context" not found\n>>> Emerging (2 of 2) media-libs/harfbuzz-12.3.2::gentoo\n')
        why = packages.explain_update(log)
        self.assertTrue(why.startswith("COMPILE-FAILED: sys-apps/fwupd-2.1.10 failed in configure"), why)
        self.assertIn("harfbuzz", why)

    def test_unknown_returns_none(self):
        self.assertIsNone(packages.explain("Calculating dependencies... done!\nsome other failure\n"))


class FakeClock:
    def __init__(self): self.t = 1000.0
    def time(self): return self.t
    def sleep(self, d): self.t += d


class UpdNode:
    """a guest whose update log grows (or not) and finishes at `done_at` (None = never)"""
    name = "n"
    def __init__(self, clock, done_at, grow_until):
        self.c, self.done_at, self.grow_until, self.t0 = clock, done_at, grow_until, clock.t
    def T(self, x): return x
    def unit_active(self, u): return False
    def get_file(self, src, dst): open(dst, "w").write(">>> Emerging binary (1 of 2) a/b-1::gentoo\n>>> Emerging (1 of 1) sys-fs/zfs-2.4.4::gentoo\n")
    def execute(self, cmd, timeout=60):
        el = self.c.t - self.t0
        if "vmtest-update.done" in cmd and "cat" in cmd:
            return (0, "0\ntail") if self.done_at is not None and el >= self.done_at else (1, "")
        if "stat -c %s" in cmd:
            return 0, str(int(min(el, self.grow_until)))
        return 0, ""


class Steps:
    out = "/tmp"
    def __init__(self): self.s = []
    def check(self, name, ok, detail=""): self.s.append((name, ok, detail))


class ProgressWait(unittest.TestCase):
    def run_it(self, done_at, grow_until, **kw):
        import unittest.mock as mock, tempfile
        c = FakeClock(); m = Steps(); m.out = tempfile.mkdtemp()
        n = UpdNode(c, done_at, grow_until)
        with mock.patch.object(packages.time, "time", c.time), mock.patch.object(packages.time, "sleep", c.sleep):
            packages.bring_up_to_date(m, n, timeout=600, stall=300, **kw)
        return m.s[0]

    def test_slow_but_growing_update_finishes_after_the_normal_time(self):
        name, ok, detail = self.run_it(done_at=1500, grow_until=10**9)
        self.assertTrue(ok, detail)

    def test_hang_is_red_with_its_reason(self):
        name, ok, detail = self.run_it(done_at=None, grow_until=500)
        self.assertFalse(ok); self.assertIn("HANG", detail); self.assertIn("sys-fs/zfs", detail)

    def test_cap(self):
        name, ok, detail = self.run_it(done_at=None, grow_until=10**9, cap_factor=2)
        self.assertFalse(ok); self.assertIn("cap of 1200", detail)


if __name__ == "__main__":
    unittest.main()
