"""installer: the ESP mount right after mkfs.vfat is retried (nightly 14922/15842 'mount /dev/vda1 /mnt/target/boot/efi: wrong fs type'),
but a device that never mounts still fails the install."""
import os
import sys
import unittest
from unittest.mock import patch

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.join(HERE, "..", "overlay", "usr", "lib", "live-installer"))
from liveinst import system as S  # noqa: E402


class Fake(S.Installer):
    def __init__(self, fails):
        self.target = "/mnt/target"
        self.ran = []
        self.fails = fails

    def log(self, m):
        pass

    def run(self, cmd, check=True, **kw):
        self.ran.append(cmd)
        rc = 0
        if isinstance(cmd, list) and cmd[0] == "mount":
            if self.fails > 0:
                self.fails -= 1
                rc = 32
            if rc and check:
                raise S.InstallError("command failed (32): mount")
        return rc


class MountEsp(unittest.TestCase):
    def go(self, fails):
        inst = Fake(fails)
        with patch("time.sleep"):
            inst.mount_esp("/dev/vda1")
        return inst

    def test_first_try_ok_touches_nothing_else(self):
        # vfat is loaded explicitly first (only if /proc/filesystems lacks it); a mount that works needs nothing else
        ran = self.go(0).ran
        self.assertEqual(ran[1:], [["mount", "-t", "vfat", "/dev/vda1", "/mnt/target/boot/efi"]])
        self.assertIn("modprobe -v vfat", ran[0])
        self.assertTrue(all(c[:3] == ["mount", "-t", "vfat"] for c in ran if isinstance(c, list) and c[0] == "mount"))

    def test_failure_log_says_why_vfat_is_missing(self):
        inst = self.go(1)
        diag = [c for c in inst.ran if isinstance(c, str) and "blkid" in c][0]
        for needle in ("/proc/filesystems", "lsmod", "modprobe -v vfat", "dmesg"):
            self.assertIn(needle, diag)

    def test_transient_failure_is_retried(self):
        inst = self.go(1)
        self.assertEqual(sum(1 for c in inst.ran if c[0] == "mount"), 2)

    def test_two_failures_remake_the_new_esp_then_mount(self):
        inst = self.go(2)
        self.assertIn(["mkfs.vfat", "-F32", "-n", "ESP", "/dev/vda1"], inst.ran)
        self.assertEqual(sum(1 for c in inst.ran if c[0] == "mount"), 3)

    def test_persistent_failure_still_fails_the_install(self):
        with self.assertRaises(S.InstallError):
            self.go(99)


if __name__ == "__main__":
    unittest.main()
