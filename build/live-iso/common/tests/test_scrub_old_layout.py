'''Reinstall over a disk that holds an LVM volume group (lab 2026-11-30, madammalkins): the old VG kept the PV partition busy and its stale
LVM2_member label made the new layout's lvcreate clash with the old VG. scrub_cmd clears every old partition before repartitioning.'''
import os
import subprocess
import sys
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.join(HERE, "..", "overlay", "usr", "lib", "live-installer"))
from liveinst import luksroot  # noqa: E402


class ScrubCmd(unittest.TestCase):
    def test_order_and_content(self):
        c = luksroot.scrub_cmd("/dev/sda")
        self.assertLess(c.index("vgchange -an"), c.index("wipefs"))
        self.assertIn("lsblk -nlo PATH '/dev/sda'", c)
        self.assertLess(c.index('wipefs -a "$p"'), c.rindex("sgdisk -Z"))

    def test_valid_shell_and_quoting(self):
        c = luksroot.scrub_cmd("/dev/disk/by-id/we'ird")
        self.assertEqual(subprocess.run(["sh", "-n", "-c", c]).returncode, 0)


if __name__ == "__main__":
    unittest.main()
