"""An installer medium staged on the TARGET disk (ISO file on a spare partition, rd.live.ram=1; lab reinstall 2026-11-30):
 - the RAM copy of the live image is /run/initramfs/squashed.img: find_squashfs must know it
 - an answers volume on the target disk must be unmounted after the file is copied (a mounted partition stops the kernel re-reading the new
   partition table: mkfs.ext4 /dev/nvme0n1p2 does not exist after sgdisk)."""
import os
import sys
import unittest
from unittest import mock

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.join(HERE, "..", "overlay", "usr", "lib", "live-installer"))
from liveinst import system as S  # noqa: E402


class StagedMedium(unittest.TestCase):
    def test_ram_copy_is_a_squashfs_candidate(self):
        self.assertIn("/run/initramfs/squashed.img", S.SQUASHFS_CANDIDATES)

    def test_answers_volume_is_unmounted_after_the_copy(self):
        calls = []

        def fake_sh(argv, *a, **k):
            calls.append(list(argv))
            return (0, "/dev/nvme0n1p3\n") if argv[0] == "blkid" else (0, "")

        real_exists = os.path.exists
        with mock.patch.object(S, "sh", fake_sh), mock.patch.object(S.os, "makedirs"), mock.patch.object(S.shutil, "copy"),                 mock.patch.object(S.os.path, "exists", lambda p: True if str(p).endswith("answer.toml") else real_exists(p)),                 mock.patch.object(S.os.path, "ismount", lambda p: False):
            got = S.find_answer_file("horcrux", "root=live:LABEL=X")
        self.assertEqual(got, "/run/live-installer-answers.toml")
        self.assertIn(["umount", "/run/answers-media"], calls)
        self.assertLess(calls.index(["mount", "-o", "ro", "/dev/nvme0n1p3", "/run/answers-media"]), calls.index(["umount", "/run/answers-media"]))


if __name__ == "__main__":
    unittest.main()
