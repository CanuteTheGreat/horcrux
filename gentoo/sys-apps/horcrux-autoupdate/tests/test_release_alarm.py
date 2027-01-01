"""The release alarm (gentoo/ci/check-default-install-updates.py): a machine with the default update settings must be offered the newest published
horcrux-bin from every build a published image can carry. 2026-12-31: none was (the 0.1.0 template counted as a Stable release, In-series stopped the
0.1 -> 0.2 step), and nothing said so. This test runs the alarm on the overlay of THIS checkout, so a change that brings the problem back is red on push,
and proves that the alarm really is red when the fallback rule is missing."""
import os
import subprocess
import sys
import tempfile
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
GENTOO = os.path.abspath(os.path.join(HERE, "..", "..", ".."))
ALARM = os.path.join(GENTOO, "ci", "check-default-install-updates.py")
TOOL = os.path.join(HERE, "..", "files", "horcrux-update-policy")
HAVE = os.path.exists(ALARM) and os.path.isdir(os.path.join(GENTOO, "app-emulation", "horcrux-bin"))


def run(overlay, tool=None):
    return subprocess.run([sys.executable, "-I", ALARM, overlay] + ([tool] if tool else []), capture_output=True, text=True)


def overlay(d, versions, template=False):
    p = os.path.join(d, "app-emulation", "horcrux-bin")
    os.makedirs(p)
    for v in versions:
        with open(os.path.join(p, f"horcrux-bin-{v}.ebuild"), "w") as f:
            f.write('KEYWORDS="~amd64"\n')
    if template:
        with open(os.path.join(p, "horcrux-bin-0.1.0.ebuild"), "w") as f:
            f.write('KEYWORDS="~amd64"\n')


@unittest.skipUnless(HAVE, "Horcrux repo tree only")
class ReleaseAlarm(unittest.TestCase):
    def test_the_overlay_of_this_checkout_reaches_every_default_install(self):
        r = run(GENTOO)
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)

    def test_the_old_template_in_the_overlay_does_not_count_as_a_release(self):
        with tempfile.TemporaryDirectory() as d:
            overlay(d, ["0.1.0_p202612260008", "0.2.0_pre202612311219"], template=True)
            r = run(d)
            self.assertEqual(r.returncode, 0, r.stdout)
            self.assertIn("gets 0.2.0_pre202612311219", r.stdout)

    def test_it_is_red_when_the_fallback_rule_is_missing(self):
        """a policy tool without "no release yet: the series rule does not apply" leaves the default install on 0.1: the alarm must say so"""
        with tempfile.TemporaryDirectory() as d:
            overlay(d, ["0.1.0_p202612260008", "0.2.0_pre202612311219"], template=True)
            src = open(TOOL).read()
            self.assertIn('fallback = policy["track"] != eff', src)
            broken = os.path.join(d, "broken-tool.py")
            with open(broken, "w") as f:
                f.write(src.replace('fallback = policy["track"] != eff', "fallback = False"))
            r = run(d, broken)
            self.assertEqual(r.returncode, 1, r.stdout)
            self.assertIn("RELEASE ALARM", r.stdout)
            self.assertIn("0.1.0_p202612260008", r.stdout)


if __name__ == "__main__":
    unittest.main()
