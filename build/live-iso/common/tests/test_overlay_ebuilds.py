"""The helper that lists real ebuilds (overlay_ebuilds.py), and the rule it exists for: an alias ebuild stays a stub that points to a real ebuild."""
import os
import re
import sys
import tempfile
import unittest

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from overlay_ebuilds import alias_ebuilds, is_alias, real_ebuilds  # noqa: E402

REPO = os.path.abspath(os.path.join(os.path.dirname(__file__), "..", "..", "..", ".."))
PKGS = [os.path.join(REPO, "gentoo", "app-emulation", "horcrux-bin"), os.path.join(REPO, "gentoo", "sys-apps", "horcrux-release")]
HAVE = all(os.path.isdir(p) for p in PKGS)


class Helper(unittest.TestCase):
    def test_alias_marker_is_excluded(self):
        with tempfile.TemporaryDirectory() as d:
            open(os.path.join(d, "x-1.ebuild"), "w").write('EAPI=8\n')
            open(os.path.join(d, "x-0.9_p1.ebuild"), "w").write('# horcrux-alias: pruned\nEAPI=8\n')
            open(os.path.join(d, "notes.txt"), "w").write("")
            self.assertEqual(real_ebuilds(d), ["x-1.ebuild"])
            self.assertEqual(alias_ebuilds(d), ["x-0.9_p1.ebuild"])
            self.assertTrue(is_alias(os.path.join(d, "x-0.9_p1.ebuild")))


@unittest.skipUnless(HAVE, "Horcrux repo tree only")
class ShellTwin(unittest.TestCase):
    def test_script_lists_the_same_ebuilds_as_the_helper(self):
        import subprocess
        for d in PKGS:
            out = subprocess.run(["bash", os.path.join(REPO, "ci", "real-ebuilds.sh")] + [os.path.join(d, f) for f in sorted(os.listdir(d)) if f.endswith(".ebuild")],
                                 capture_output=True, text=True, check=True).stdout.split()
            self.assertEqual(sorted(os.path.basename(x) for x in out), real_ebuilds(d))


@unittest.skipUnless(HAVE, "Horcrux repo tree only")
class AliasesPointToARealEbuild(unittest.TestCase):
    def test_every_package_with_aliases_keeps_a_real_ebuild_and_every_alias_is_a_stub(self):
        for d in PKGS:
            real, aliases = real_ebuilds(d), alias_ebuilds(d)
            self.assertTrue(real, f"{d}: only aliases left, nothing real to update to")
            for a in aliases:
                e = open(os.path.join(d, a)).read()
                self.assertIn("pkg_pretend()", e, a)
                self.assertIn("die ", e, a)
                self.assertNotRegex(e, r"(?m)^src_install\(\)", a)
                # same package name as a real sibling: the alias is the identity of a build of THIS package
                pn = re.sub(r"-\d.*$", "", a)
                self.assertTrue(all(r.startswith(pn + "-") for r in real), (pn, real))


if __name__ == "__main__":
    unittest.main()
