"""installer-qa: Ctrl+C during the copy must not crash the wizard nor leave the target mounted for the next attempt (Patronus P-25)."""
import os
import sys
import unittest
from unittest.mock import patch

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.join(HERE, "..", "overlay", "usr", "lib", "live-installer"))
from liveinst import system as S  # noqa: E402


class Fake(S.Installer):
    def __init__(self):
        self.target = "/mnt/target"
        self.ran = []
        self.logs = []

    def log(self, m):
        self.logs.append(m)

    def run(self, cmd, check=True, **kw):
        self.ran.append(cmd)
        return 0, ""


class StaleTarget(unittest.TestCase):
    def release(self, mounts, mapper):
        inst = Fake()
        real_open = open

        def fake_open(p, *a, **k):
            if p == "/proc/mounts":
                import io
                return io.StringIO(mounts)
            return real_open(p, *a, **k)
        with patch("builtins.open", fake_open), patch("os.path.exists", lambda p: mapper if p == "/dev/mapper/hxroot" else os.path.lexists(p)):
            inst.release_stale_target()
        return inst

    def test_releases_mounts_and_luks_left_by_an_interrupted_attempt(self):
        inst = self.release("/dev/mapper/hxroot /mnt/target xfs rw 0 0\n/dev/vda2 /mnt/target/boot ext4 rw 0 0\n", True)
        self.assertIn(["umount", "-R", "-l", "/mnt/target"], inst.ran)
        self.assertIn(["cryptsetup", "close", "hxroot"], inst.ran)

    def test_clean_start_touches_nothing(self):
        inst = self.release("tmpfs /run tmpfs rw 0 0\n", False)
        self.assertEqual(inst.ran, [])

    def test_disk_stage_releases_first(self):
        import inspect
        src = inspect.getsource(S.Installer.stage_disk)
        self.assertLess(src.index("release_stale_target"), src.index("partition"))

    def test_the_progress_loop_survives_ctrl_c(self):
        src = open(os.path.join(HERE, "..", "overlay", "usr", "lib", "live-installer", "liveinst", "app.py")).read()
        loop = src[src.index("def s_install"):src.index("def web_url")]
        self.assertIn("except KeyboardInterrupt", loop)


if __name__ == "__main__":
    unittest.main()
