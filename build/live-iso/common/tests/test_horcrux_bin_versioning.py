"""horcrux-bin versioning: a new manager tarball gets a NEW Portage version, so a stale binary package can never satisfy
`emerge -u horcrux-bin` (lab 2026-11-10: FEATURES=buildpkg + --usepkg reinstalled the cached 0.1.0 binpkg and ignored the new tarball)."""
import hashlib
import os
import re
import shutil
import subprocess
import tempfile
import unittest

REPO = os.path.abspath(os.path.join(os.path.dirname(__file__), "..", "..", "..", ".."))
D = os.path.join(REPO, "gentoo", "app-emulation", "horcrux-bin")
HAVE = os.path.isdir(D)
H = lambda c: c * 64


def _bump(tmp, stamp, sx="", sa=""):
    args = ["bash", os.path.join(tmp, "bump-horcrux-bin.sh"), "--dir", tmp, "--stamp", stamp, "--base", "0.2.0"]
    if sx:
        args += ["--sha256-x86_64", sx]
    if sa:
        args += ["--sha256-aarch64", sa]
    return subprocess.run(args, capture_output=True, text=True)


@unittest.skipUnless(HAVE, "Horcrux repo tree only")
class BumpHorcruxBin(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.mkdtemp()
        os.makedirs(os.path.join(self.tmp, "files"))
        for f, to in (("bump-horcrux-bin.sh", "bump-horcrux-bin.sh"), ("files/horcrux-bin.ebuild.template", "files/horcrux-bin.ebuild.template")):
            with open(os.path.join(D, f)) as s, open(os.path.join(self.tmp, to), "w") as o:
                o.write(s.read())
        shutil.copy(os.path.join(REPO, "ci", "relkit.py"), self.tmp)
        shutil.copy(os.path.join(REPO, "ci", "overlay-aliases.py"), self.tmp)

    def stamped(self):
        return sorted(f for f in self.all_pre() if not open(os.path.join(self.tmp, f)).read().lstrip().startswith("# horcrux-alias"))

    def all_pre(self):
        return sorted(f for f in os.listdir(self.tmp) if re.match(r"horcrux-bin-0\.2\.0_pre\d{12}\.ebuild$", f))

    def test_each_tarball_gets_a_strictly_newer_version(self):
        self.assertEqual(_bump(self.tmp, "202611100100", H("a")).returncode, 0)
        self.assertEqual(_bump(self.tmp, "202611100200", H("b")).returncode, 0)
        self.assertEqual(self.stamped(), ["horcrux-bin-0.2.0_pre202611100100.ebuild", "horcrux-bin-0.2.0_pre202611100200.ebuild"])

    def test_an_older_or_equal_stamp_for_a_different_tarball_is_refused(self):
        _bump(self.tmp, "202611100200", H("a"))
        for st in ("202611100100", "202611100200"):
            r = _bump(self.tmp, st, H("b"))
            self.assertEqual(r.returncode, 2, r.stderr)
        self.assertEqual(len(self.stamped()), 1)

    def test_same_tarball_is_idempotent(self):
        _bump(self.tmp, "202611100100", H("a"), H("c"))
        r = _bump(self.tmp, "202611100999", H("a"), H("c"))
        self.assertEqual(r.returncode, 0)
        self.assertIn("unchanged", r.stdout)
        self.assertEqual(len(self.stamped()), 1)

    def test_checksums_land_in_the_ebuild_and_the_old_ones_are_pruned(self):
        for i in range(5):
            _bump(self.tmp, "20261110%04d" % (100 + i), H("0123456789abcdef"[i]))
        self.assertEqual(len(self.stamped()), 3)
        # a pruned build is never deleted: it is an alias (2026-12-27: an installed build whose ebuild is gone made `emerge -uUND @world`
        # plan a downgrade to the 0.1.0 template)
        self.assertEqual(len(self.all_pre()), 5)
        old = open(os.path.join(self.tmp, self.all_pre()[0])).read()
        self.assertTrue(old.startswith("# horcrux-alias"))
        self.assertIn("pkg_pretend", old)
        self.assertNotIn("src_install", old)
        self.assertIn('IUSE="+lxc san +security"', old)
        body = open(os.path.join(self.tmp, self.stamped()[-1])).read()
        self.assertIn('HORCRUX_MANAGER_SHA256_x86_64="%s"' % H("4"), body)
        self.assertIn('HORCRUX_MANAGER_SHA256_aarch64=""', body)

    def test_the_template_is_no_version_and_only_a_release_carries_the_release_marker(self):
        """2026-12-31: the plain 0.1.0 template counted as the first Stable release and held every default install back"""
        self.assertFalse(os.path.exists(os.path.join(D, "horcrux-bin-0.1.0.ebuild")), "the template must not be an ebuild of the overlay")
        self.assertTrue(os.path.exists(os.path.join(D, "files", "horcrux-bin.ebuild.template")))
        r = _bump(self.tmp, "202612311219", H("a"))
        self.assertEqual(r.returncode, 0, r.stderr)
        daily = open(os.path.join(self.tmp, "horcrux-bin-0.2.0_pre202612311219.ebuild")).read()
        self.assertNotIn("horcrux-release-date", daily)
        r = subprocess.run(["bash", os.path.join(self.tmp, "bump-horcrux-bin.sh"), "--dir", self.tmp, "--release", "0.2.0", "--sha256-x86_64", H("b")], capture_output=True, text=True)
        self.assertEqual(r.returncode, 0, r.stderr)
        rel = open(os.path.join(self.tmp, "horcrux-bin-0.2.0.ebuild")).read()
        self.assertRegex(rel.splitlines()[0], r"^# horcrux-release-date: \d{4}-\d{2}-\d{2}$")

    def test_dailies_sort_above_the_old_scheme_and_below_the_release(self):
        # an installed 0.1.0_p<stamp> machine upgrades to the first _pre daily; the release is above every daily
        open(os.path.join(self.tmp, "horcrux-bin-0.1.0_p202612232020.ebuild"), "w").write("x")
        self.assertEqual(_bump(self.tmp, "202612240100", H("a")).returncode, 0)
        r = subprocess.run(["bash", os.path.join(self.tmp, "bump-horcrux-bin.sh"), "--dir", self.tmp, "--release", "0.2.0", "--sha256-x86_64", H("b")], capture_output=True, text=True)
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertTrue(os.path.exists(os.path.join(self.tmp, "horcrux-bin-0.2.0.ebuild")))
        # a daily of 0.2.0 cut AFTER the release exists is refused: it would sort below the release
        self.assertEqual(_bump(self.tmp, "202612250100", H("c")).returncode, 2)
        # and the next dev line (0.2.1) is accepted
        r = subprocess.run(["bash", os.path.join(self.tmp, "bump-horcrux-bin.sh"), "--dir", self.tmp, "--stamp", "202612250100", "--base", "0.2.1", "--sha256-x86_64", H("c")], capture_output=True, text=True)
        self.assertEqual(r.returncode, 0, r.stderr)

    def test_a_bad_stamp_or_checksum_is_rejected(self):
        self.assertEqual(_bump(self.tmp, "2026-11-10", H("a")).returncode, 64)
        self.assertEqual(_bump(self.tmp, "202611100100", "abc").returncode, 64)


@unittest.skipUnless(HAVE, "Horcrux repo tree only")
class BaseEbuild(unittest.TestCase):
    def test_the_base_ebuild_carries_the_checksum_placeholders_and_verifies_fetched_tarballs(self):
        eb = open(os.path.join(D, "files", "horcrux-bin.ebuild.template")).read()
        self.assertRegex(eb, r'(?m)^HORCRUX_MANAGER_SHA256_x86_64=""$')
        self.assertRegex(eb, r'(?m)^HORCRUX_MANAGER_SHA256_aarch64=""$')
        self.assertIn("sha256sum", eb)

    def test_the_workflow_cuts_versions_from_the_published_tarball(self):
        wf = open(os.path.join(REPO, ".forgejo", "workflows", "bump-horcrux-bin.yml")).read()
        self.assertIn("bump-horcrux-bin.sh", wf)
        self.assertIn("horcrux-manager-daily-x86_64.tar.zst", wf)
        self.assertIn("[skip ci]", wf)


if __name__ == "__main__":
    unittest.main()

@unittest.skipUnless(HAVE and shutil.which("zstd") and shutil.which("bash"), "needs the Horcrux tree, zstd and bash")
class RepublishedAsset(unittest.TestCase):
    """The daily manager asset is republished on every main build; a stamped ebuild cut for the previous
    tarball must still install the newer one (it used to die in src_unpack and block `emerge -u @world`)."""

    def _run(self, want):
        eb = open(os.path.join(D, "files", "horcrux-bin.ebuild.template")).read()
        m = re.search(r"(?ms)^_tarball_name\(\).*?^src_unpack\(\) \{.*?^\}\n", eb)
        self.assertIsNotNone(m, "src_unpack not found")
        with tempfile.TemporaryDirectory() as w:
            tree = os.path.join(w, "tree")
            for d in ("usr/bin", "usr/share/horcrux/ui"):
                os.makedirs(os.path.join(tree, d))
            for b in ("usr/bin/horcrux-api", "usr/bin/horcrux"):
                open(os.path.join(tree, b), "w").write("#!/bin/sh\n")
                os.chmod(os.path.join(tree, b), 0o755)
            tb = os.path.join(w, "fetched.tar.zst")
            subprocess.run(["tar", "--zstd", "-cf", tb, "-C", tree, "."], check=True)
            real = hashlib.sha256(open(tb, "rb").read()).hexdigest()
            want = real if want is None else want
            script = f"""
set -u
einfo() {{ echo "einfo: $*"; }}
ewarn() {{ echo "ewarn: $*"; }}
die() {{ echo "die: $*"; exit 1; }}
curl() {{ while [ $# -gt 1 ]; do [ "$1" = -o ] && out=$2; shift; done; cp {tb} "$out"; }}
uname() {{ echo x86_64; }}
PVR=0.1.0_p1
PV=0.1.0_p1
EPREFIX={w}/none
T={w}; WORKDIR={w}/work; S=$WORKDIR/root
HORCRUX_MANAGER_SHA256_x86_64={want}
HORCRUX_MANAGER_TARBALL=
HORCRUX_MANAGER_URL=
{m.group(0)}
src_unpack
echo "fetched=${{HORCRUX_FETCHED_SHA256:-}}"
test -x $S/usr/bin/horcrux-api
"""
            r = subprocess.run(["bash", "-c", script], capture_output=True, text=True)
            return r, real

    def test_a_republished_tarball_installs_with_a_warning(self):
        r, got = self._run("0" * 64)
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assertIn("ewarn: the daily manager tarball was republished", r.stdout)
        self.assertIn("fetched=" + got, r.stdout)

    def test_the_cut_for_tarball_installs_without_a_warning(self):
        r, _ = self._run(None)
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assertNotIn("ewarn", r.stdout)
