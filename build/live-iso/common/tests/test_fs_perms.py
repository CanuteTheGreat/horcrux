"""Image directory modes: /, /etc, /usr and what the overlays COPY under them are never group/other-writable (2026-12-30).

A git checkout under umask 002 gives 0775 directories and 0664 files; Docker `COPY dir/ /` puts the directory mode on the image's own
/etc, /usr, /usr/bin ... The gate normalize-fs-perms.sh (run by assemble-iso.sh over every variant and by the rootfs Dockerfile right after the
overlay COPYs) fixes it and fails the build when something is left; qemu-test.py's health check looks at the booted image.
"""
import os
import re
import shutil
import stat
import subprocess
import tempfile
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
COMMON = os.path.join(HERE, "..")
GATE = os.path.join(COMMON, "normalize-fs-perms.sh")


def mode(p):
    return stat.S_IMODE(os.lstat(p).st_mode)


def mk(root, rel, m, d=False):
    p = os.path.join(root, rel)
    if d:
        os.makedirs(p, exist_ok=True)
    else:
        os.makedirs(os.path.dirname(p), exist_ok=True)
        with open(p, "w") as f:
            f.write("x\n")
    os.chmod(p, m)
    return p


def sh(*a):
    return subprocess.run(["sh", GATE, *a], capture_output=True, text=True)


class Gate(unittest.TestCase):
    def setUp(self):
        self.root = tempfile.mkdtemp()
        self.addCleanup(shutil.rmtree, self.root, True)
        r = self.root
        for d in ("etc", "etc/ssh", "usr", "usr/bin", "usr/lib/x", "etc/init.d", "root"):
            mk(r, d, 0o775, d=True)
        os.chmod(r, 0o775)
        mk(r, "etc/init.d/live-serial", 0o775)
        mk(r, "etc/conf.d/zram-swap", 0o664)
        os.chmod(os.path.join(r, "etc/conf.d"), 0o775)

    def test_check_is_red_on_a_copy_of_the_umask_002_layout(self):
        res = sh("--check", self.root)
        self.assertEqual(res.returncode, 1, res.stdout + res.stderr)
        self.assertIn("etc", res.stderr)
        self.assertEqual(mode(os.path.join(self.root, "etc")), 0o775, "--check must change nothing")

    def test_fix_then_check_is_green_and_modes_are_standard(self):
        res = sh(self.root)
        self.assertEqual(res.returncode, 0, res.stdout + res.stderr)
        r = self.root
        for d in ("", "etc", "etc/ssh", "usr", "usr/bin", "usr/lib/x", "etc/init.d", "etc/conf.d"):
            self.assertEqual(mode(os.path.join(r, d)), 0o755, d)
        self.assertEqual(mode(os.path.join(r, "root")), 0o700)
        self.assertEqual(mode(os.path.join(r, "etc/init.d/live-serial")), 0o755, "executable bit kept")
        self.assertEqual(mode(os.path.join(r, "etc/conf.d/zram-swap")), 0o644)
        self.assertEqual(sh("--check", r).returncode, 0)

    def test_sticky_setgid_and_symlinks_are_left_alone(self):
        r = self.root
        mk(r, "usr/share/shared", 0o2775, d=True)
        mk(r, "usr/share/tmpish", 0o1777, d=True)
        mk(r, "usr/bin/sg", 0o2775)
        os.symlink("/etc", os.path.join(r, "usr/lib/lnk"))
        self.assertEqual(sh(r).returncode, 0)
        self.assertEqual(mode(os.path.join(r, "usr/share/shared")), 0o2775)
        self.assertEqual(mode(os.path.join(r, "usr/share/tmpish")), 0o1777)
        self.assertEqual(mode(os.path.join(r, "usr/bin/sg")), 0o2775)
        self.assertEqual(mode(os.path.join(r, "etc")), 0o755, "the link target is not what `chmod go-w` followed")

    def test_other_writable_is_fixed_too_and_second_run_changes_nothing(self):
        mk(self.root, "usr/share/ow", 0o777, d=True)
        self.assertEqual(sh(self.root).returncode, 0)
        self.assertEqual(mode(os.path.join(self.root, "usr/share/ow")), 0o755)
        self.assertIn("fixed 0 ", sh(self.root).stdout)


class Wiring(unittest.TestCase):
    """the gate must really run in the build: a script nobody calls is green and fixes nothing"""

    def read(self, n):
        with open(os.path.join(COMMON, n)) as f:
            return f.read()

    def test_assemble_iso_runs_it_before_mksquashfs(self):
        s = self.read("assemble-iso.sh")
        self.assertIn('normalize-fs-perms.sh "$ROOT"', s)
        self.assertLess(s.index('normalize-fs-perms.sh "$ROOT"'), s.index("mksquashfs"))

    def test_tools_image_ships_it(self):
        s = self.read("Dockerfile.tools")
        self.assertIn("common/normalize-fs-perms.sh", s)
        self.assertRegex(s, r"chmod \+x [^\n]*normalize-fs-perms\.sh")

    def test_rootfs_runs_it_after_the_last_overlay_copy(self):
        s = self.read("Dockerfile.rootfs")
        run = s.index("sh /tmp/normalize-fs-perms.sh /")
        self.assertGreater(run, s.rindex("COPY common/overlay/ /"))
        self.assertGreater(run, s.rindex("COPY project/overlay/ /"))
        self.assertGreater(run, s.rindex("COPY --from=app /out/ /"))

    def test_boot_test_checks_the_booted_image(self):
        s = self.read("qemu-test.py")
        self.assertRegex(s, r"BAD directory mode: \$d is \$m, must be 755")


if __name__ == "__main__":
    unittest.main()
