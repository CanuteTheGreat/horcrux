"""The XFCE edition (variant xfce, package app-misc/horcrux-xfce-defaults): public, no autologin, LightDM wired through the installer's desktop profile.

Run: python3 -m unittest discover -s build/live-iso/common/tests
These read the Horcrux repo tree; the vendored copy of common/ in Patronus has none of it, so they skip there.
"""
import os
import re
import sys
import tempfile
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
COMMON = os.path.join(HERE, "..")
REPO = os.path.abspath(os.path.join(HERE, "..", "..", "..", ".."))
sys.path.insert(0, os.path.join(COMMON, "overlay", "usr", "lib", "live-installer"))
from liveinst import desktop as D  # noqa: E402

VAR = os.path.join(REPO, "build", "live-iso", "project", "variants", "xfce")
PKG = os.path.join(REPO, "gentoo", "app-misc", "horcrux-xfce-defaults")
HAVE = os.path.isdir(VAR) and os.path.isdir(PKG)


def atoms(path):
    out = []
    for line in open(path):
        line = line.split("#")[0].strip()
        if line:
            out.append(line.split()[0].split("::")[0])
    return out


def rdepend():
    f = sorted(x for x in os.listdir(PKG) if x.endswith(".ebuild"))[-1]
    m = re.search(r'RDEPEND="(.*?)"', open(os.path.join(PKG, f)).read(), re.S)
    return [x.strip() for x in m.group(1).split() if x.strip()]


@unittest.skipUnless(HAVE, "Horcrux repo tree only")
class XfceEdition(unittest.TestCase):
    def test_nothing_personal_in_the_public_edition(self):
        forb = set(atoms(os.path.join(REPO, "build", "live-iso", "project", "public-forbidden.txt")))
        self.assertEqual(sorted(set(atoms(os.path.join(VAR, "packages.txt"))) & forb), [])
        self.assertEqual(sorted(set(rdepend()) & forb), [])

    def test_dependency_strings_are_clean_atoms(self):
        for tok in rdepend():
            self.assertRegex(tok, r"^[a-z0-9][a-z0-9+_.-]*/[A-Za-z0-9+_.*-]+$", tok)
        self.assertIn("sys-apps/horcrux-core", rdepend())
        self.assertIn("x11-misc/lightdm", rdepend())

    def test_greeter_never_root_and_no_autologin_shipped(self):
        for dp, _, fs in os.walk(os.path.join(PKG, "files")):
            for f in fs:
                if "lightdm" in dp or f.endswith(".conf"):
                    t = open(os.path.join(dp, f)).read()
                    self.assertNotRegex(t, r"(?m)^\s*autologin-user\s*=\s*\S", os.path.join(dp, f))
        t = open(os.path.join(PKG, "files", "root", "etc", "lightdm", "lightdm.conf.d", "50-horcrux.conf")).read()
        self.assertRegex(t, r"(?m)^greeter-user=lightdm$")
        self.assertRegex(t, r"(?m)^allow-guest=false$")

    def test_image_markers_say_xfce_with_lightdm(self):
        d = os.path.join(VAR, "overlay", "usr", "share", "horcrux", "desktop")
        self.assertEqual(open(os.path.join(d, "installed")).read().strip(), "xfce")
        self.assertEqual(open(os.path.join(d, "display-manager")).read().strip(), "lightdm")
        svc = [s for s, _ in D.parse_services(open(os.path.join(d, "services.list")).read())]
        for need in ("elogind", "dbus", "NetworkManager", "display-manager"):
            self.assertIn(need, svc)

    def test_release_edition_is_xfce(self):
        self.assertIn("sys-apps/horcrux-release xfce", open(os.path.join(VAR, "portage", "package.use", "horcrux-release")).read())
        self.assertIn("sys-apps/horcrux-release xfce", open(os.path.join(PKG, "files", "root", "etc", "portage", "package.use", "horcrux-release-edition")).read())

    def test_workflow_builds_the_xfce_variant(self):
        w = open(os.path.join(REPO, ".forgejo", "workflows", "live-iso-xfce-openrc-x86_64.yml")).read()
        self.assertRegex(w, r"(?m)^\s+VARIANT: xfce$")
        self.assertIn("ci-already-published.sh xfce-openrc-x86_64", w)


class DisplayManager(unittest.TestCase):
    def test_reads_the_image_data_and_defaults_to_gdm(self):
        with tempfile.TemporaryDirectory() as r:
            self.assertEqual(D.display_manager(r), "gdm")
            os.makedirs(os.path.join(r, "usr/share/horcrux/desktop"))
            open(os.path.join(r, "usr/share/horcrux/desktop/display-manager"), "w").write("lightdm\n")
            self.assertEqual(D.display_manager(r), "lightdm")
            open(os.path.join(r, "usr/share/horcrux/desktop/display-manager"), "w").write("../../etc; rm\n")
            self.assertEqual(D.display_manager(r), "gdm")


if __name__ == "__main__":
    unittest.main()
