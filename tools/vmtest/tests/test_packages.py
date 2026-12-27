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


if __name__ == "__main__":
    unittest.main()
