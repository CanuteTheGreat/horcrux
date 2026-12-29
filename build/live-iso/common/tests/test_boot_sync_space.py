"""horcrux-boot-sync keeps hardlinks and is safe on a full boot copy (kernel 6.18.65 install died with ENOSPC on 2026-11-27:
rsync -aqx without -H needed 2.1 GiB for a 1.2 GiB /boot on 2 GiB copies)."""
import os
import pathlib
import shutil
import subprocess
import tempfile
import unittest

D = pathlib.Path(__file__).resolve().parent
SCRIPT = D.parent / "overlay/usr/bin/horcrux-boot-sync"
PKG = D.parents[3] / "gentoo/sys-apps/horcrux-be/files/horcrux-boot-sync"


def _loop_usable():
    """Root, /dev/loop-control AND a loop device node that can actually be attached (a CI container has
    /dev/loop-control but no /dev/loopN nodes: `losetup -f` fails with ENOENT)."""
    if os.geteuid() != 0 or not os.path.exists("/dev/loop-control"):
        return False
    # `losetup -f` only names a free device and succeeds even when the node is missing
    # ("device node /dev/loop0 is lost" on attach), so probe a real attach.
    with tempfile.NamedTemporaryFile() as f:
        f.truncate(1 << 20)
        r = subprocess.run(["losetup", "--find", "--show", f.name], capture_output=True, text=True)
        if r.returncode != 0:
            return False
        subprocess.run(["losetup", "-d", r.stdout.strip()], capture_output=True)
        return True


class BootSyncSpace(unittest.TestCase):
    def test_keeps_hardlinks(self):
        self.assertIn("RSYNC_OPTS=(-aHqx)", SCRIPT.read_text())

    def test_failed_copy_keeps_old_menu(self):
        s = SCRIPT.read_text()
        self.assertLess(s.index("if sync_tree /boot"), s.index("grub.cfg.new"))

    @unittest.skipUnless(PKG.exists(), "no horcrux-be package copy in this repo (Patronus vendors common/ only)")
    def test_package_copy_identical(self):
        self.assertEqual(SCRIPT.read_text(), PKG.read_text())

    @unittest.skipUnless(shutil.which("rsync"), "needs rsync (the Patronus lint container has none; Horcrux CI runs this)")
    # What test_full_copy_repair NEEDS, said out loud: root, a loop device that really attaches, rsync, mkfs.ext4 and mount.
    # Without root or loop devices it is skipped (an unprivileged CI container on the rw-man hosts has /dev/loop-control but no usable
    # /dev/loopN); HX_REQUIRE_FULL_COPY=1 (the privileged sibling step of iso-guard.yml) turns that skip into a failure, so at least one
    # normal runner really runs it. Where loop devices DO work (a borrowed machine's privileged job container: the Mac's Linux VM,
    # 2026-12-29 patronus iso-guard 67366) a missing tool is a failure that names it, never a silent skip or a bare "rsync: not found".
    def test_full_copy_repair(self):
        if not _loop_usable():
            msg = "needs root + usable loop devices (+ rsync, mkfs.ext4, mount)"
            if os.environ.get("HX_REQUIRE_FULL_COPY") == "1":
                self.fail(msg + ": HX_REQUIRE_FULL_COPY=1 forbids skipping this test")
            self.skipTest(msg)
        missing = [t for t in ("rsync", "mkfs.ext4", "mount", "losetup") if not shutil.which(t)]
        self.assertEqual(missing, [], "test_full_copy_repair needs " + ", ".join(missing) + " in the job image (iso-guard.yml installs rsync and e2fsprogs)")
        r = subprocess.run([str(D / "boot_sync_space_test.sh")], capture_output=True, text=True)
        if r.returncode and "failed to set up loop device" in r.stderr:
            msg = "the runner has /dev/loop-control but cannot attach a loop device (no free /dev/loopN in the job container): " + r.stderr.strip()[-120:]
            if os.environ.get("HX_REQUIRE_FULL_COPY") == "1":
                self.fail(msg)
            self.skipTest(msg)
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)


if __name__ == "__main__":
    unittest.main()
