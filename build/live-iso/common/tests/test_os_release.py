"""Horcrux os-release: package-owned (sys-apps/horcrux-release), versioned, no live/installer text, no personal Forgejo URL."""
import os
import sys
import re
import subprocess
import tempfile
import unittest

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from overlay_ebuilds import real_ebuilds  # noqa: E402

REPO = os.path.abspath(os.path.join(os.path.dirname(__file__), "..", "..", "..", ".."))
PKG = os.path.join(REPO, "gentoo", "sys-apps", "horcrux-release")
GEN = os.path.join(PKG, "files", "render-os-release.sh")
LIVE = os.path.join(os.path.dirname(__file__), "..", "overlay", "usr", "libexec", "live-os-release")
HAVE = os.path.isfile(GEN)
PV = "0.1.0_p202611122159"


def render(*a):
    r = subprocess.run(["bash", GEN, *a], capture_output=True, text=True)
    assert r.returncode == 0, r.stderr
    return r.stdout


def parse(t):
    return dict(re.findall(r'^([A-Z_]+)=(?:"([^"]*)"|(\S*))$', t, re.M) and
                [(k, a or b) for k, a, b in re.findall(r'^([A-Z_]+)=(?:"([^"]*)"|(\S*))$', t, re.M)])


@unittest.skipUnless(HAVE, "no horcrux-release package")
class OsRelease(unittest.TestCase):
    CASES = [("server",), ("gnome-light",), ("xfce",), ("kde",)]
    MACHINES = ("owner-ws", "hogshead", "gringotts", "surface", "test-machine", "test machine", "ollivanders")
    LABELS = {"server": ("Server", "server"), "gnome-light": ("GNOME", "gnome"), "xfce": ("XFCE", "xfce"), "kde": ("KDE", "kde")}

    def test_every_variant_is_complete_and_clean(self):
        for c in self.CASES:
            t = render(PV, *c)
            kv = parse(t)
            with self.subTest(c=c):
                self.assertEqual(kv["NAME"], "Horcrux")
                self.assertEqual(kv["ID"], "horcrux")
                self.assertEqual(kv["ID_LIKE"], "gentoo")
                self.assertEqual(kv["VERSION_ID"], "0.1.0")
                self.assertEqual(kv["BUILD_ID"], "202611122159")
                label, vid = self.LABELS[c[0]]
                self.assertEqual(kv["VARIANT_ID"], vid)
                self.assertEqual(kv["VARIANT"], label)
                self.assertEqual(kv["PRETTY_NAME"], "Horcrux 0.1 (%s)" % label)
                # the edition only: a machine/host name never belongs in os-release
                self.assertNotIn("light", t.lower())
                for m in self.MACHINES:
                    self.assertNotIn(m, t.lower())
                self.assertNotRegex(kv["PRETTY_NAME"], r"(?i)live|installer")
                self.assertTrue(kv["PRETTY_NAME"].startswith("Horcrux 0.1 ("))
                self.assertNotIn("git.canutethegreat.com", t)
                for k in ("HOME_URL", "DOCUMENTATION_URL", "SUPPORT_URL", "BUG_REPORT_URL"):
                    self.assertRegex(kv[k], r"^https://(horcrux\.errant\.solutions/|github\.com/CanuteTheGreat/horcrux/issues$)")

    def test_new_scheme_daily_is_marked_daily_and_dev(self):
        kv = parse(render("0.2.1_pre202701150100", "server"))
        self.assertEqual((kv["VERSION_ID"], kv["BUILD_ID"], kv["HORCRUX_CHANNEL"]), ("0.2.1-dev", "202701150100", "daily"))
        self.assertEqual(kv["PRETTY_NAME"], "Horcrux 0.2 (Server)")
        kv = parse(render("0.2.0", "server"))
        self.assertEqual((kv["VERSION_ID"], kv["HORCRUX_CHANNEL"]), ("0.2.0", "release"))
        self.assertNotIn("BUILD_ID", kv)

    def test_release_without_stamp_has_no_build_id(self):
        self.assertNotIn("BUILD_ID", render("0.1.0", "server"))

    def test_bad_input_rejected(self):
        self.assertNotEqual(subprocess.run(["bash", GEN, PV, "bogus"], capture_output=True).returncode, 0)
        # a machine name is not an edition either
        self.assertNotEqual(subprocess.run(["bash", GEN, PV, "owner-ws"], capture_output=True).returncode, 0)

    def test_no_machine_use_flags(self):
        for f in ("files/horcrux-release.ebuild.template", [x for x in real_ebuilds(PKG) if "_p" in x][-1]):
            e = open(os.path.join(PKG, f)).read()
            self.assertRegex(e, r'(?m)^IUSE="gnome-light kde xfce"$')
            self.assertRegex(e, r"(?m)^REQUIRED_USE=\"\?\? \( gnome-light kde xfce \)\"$")
        for r, _, fs in os.walk(os.path.join(REPO, "gentoo")):
            for f in fs:
                if f.endswith(".ebuild"):
                    self.assertNotRegex(open(os.path.join(r, f)).read(), r"sys-apps/horcrux-release \S*(owner-ws|hogshead|gringotts|surface|test-machine)", f)

    def test_ebuild_installs_the_file_and_masks_baselayout(self):
        e = open(os.path.join(PKG, "files/horcrux-release.ebuild.template")).read()
        self.assertIn("doins \"${T}\"/os-release", e)
        self.assertIn("/usr/lib", e)
        self.assertIn("INSTALL_MASK=\"/usr/lib/os-release\"", open(os.path.join(PKG, "files", "horcrux-baselayout.conf")).read())
        self.assertIn("sys-apps/baselayout horcrux-baselayout.conf", open(os.path.join(PKG, "files", "package.env")).read())

    def test_postinst_drops_baselayouts_claim_on_the_file(self):
        """run 65285: a baselayout merged before horcrux-release still lists /usr/lib/os-release; its next merge deleted the file"""
        import re
        import subprocess
        import tempfile
        e = open(os.path.join(PKG, "files/horcrux-release.ebuild.template")).read()
        post = re.search(r"(?ms)^pkg_postinst\(\) \{.*?^\}", e).group(0)
        with tempfile.TemporaryDirectory() as d:
            db = os.path.join(d, "var/db/pkg/sys-apps/baselayout-2.18-r1")
            os.makedirs(db)
            open(os.path.join(db, "CONTENTS"), "w").write("dir /usr\nobj /usr/lib/os-release 1a2b 1 \nobj /usr/lib/other 1a2b 1\nsym /etc/os-release -> ../usr/lib/os-release 1\n")
            r = subprocess.run(["bash", "-c", post + "\npkg_postinst"], env=dict(os.environ, EROOT=d), capture_output=True, text=True)
            self.assertEqual(r.returncode, 0, r.stderr)
            c = open(os.path.join(db, "CONTENTS")).read()
            self.assertNotIn("obj /usr/lib/os-release ", c)
            self.assertIn("obj /usr/lib/other", c)
            self.assertIn("sym /etc/os-release", c)

    def test_newest_horcrux_bin_has_its_release(self):
        import importlib.util
        sp = importlib.util.spec_from_file_location("relkit", os.path.join(REPO, "ci", "relkit.py"))
        rk = importlib.util.module_from_spec(sp)
        sp.loader.exec_module(rk)
        st = lambda d, pre: rk.sort_versions(re.sub(r"-r\d+$", "", f[len(pre):-len(".ebuild")]) for f in real_ebuilds(d) if f.startswith(pre) and "_p" in f)
        bn = os.path.join(REPO, "gentoo", "app-emulation", "horcrux-bin")
        self.assertIn(st(bn, "horcrux-bin-")[-1], st(PKG, "horcrux-release-"))


    def test_xfce_machine_is_xfce_never_gnome(self):
        # madammalkins (the Surface profile) runs XFCE: its os-release edition must be XFCE, never GNOME
        sd = os.path.join(REPO, "gentoo", "app-misc", "horcrux-surface-desktop")
        use = open(os.path.join(sd, "files", "root", "etc", "portage", "package.use", "horcrux-release-edition")).read()
        flags = [l.split()[1:] for l in use.splitlines() if l.startswith("sys-apps/horcrux-release ")]
        self.assertEqual(flags, [["xfce"]])
        eb = sorted(x for x in os.listdir(sd) if x.endswith(".ebuild"))[-1]
        e = open(os.path.join(sd, eb)).read()
        self.assertIn("xfce-base/xfce4-meta", e)
        self.assertNotRegex(e, r"gnome-base/gnome|gnome-light")
        kv = parse(render(PV, "xfce"))
        self.assertEqual((kv["VARIANT"], kv["VARIANT_ID"], kv["PRETTY_NAME"]), ("XFCE", "xfce", "Horcrux 0.1 (XFCE)"))
        # no other edition may carry the xfce flag, and the surface layer must not set the gnome one
        self.assertNotIn("gnome-light", use)

    def test_no_forgejo_url_in_the_package(self):
        for r, _, fs in os.walk(PKG):
            for f in fs:
                if f.endswith(".png"):
                    continue
                self.assertNotIn("git.canutethegreat.com", open(os.path.join(r, f)).read(), f)


class LiveMarker(unittest.TestCase):
    def test_live_session_says_live_once(self):
        with tempfile.NamedTemporaryFile("w", suffix=".osr", delete=False) as f:
            f.write('NAME="Horcrux"\nPRETTY_NAME="Horcrux 0.1 (GNOME)"\nVERSION_ID=0.1.0\n')
        try:
            for _ in range(2):
                subprocess.run(["sh", LIVE, f.name], check=True)
            t = open(f.name).read()
            self.assertIn('PRETTY_NAME="Horcrux 0.1 (GNOME, Live)"', t)
            self.assertEqual(t.count("Live"), 1)
        finally:
            os.unlink(f.name)


if __name__ == "__main__":
    unittest.main()
