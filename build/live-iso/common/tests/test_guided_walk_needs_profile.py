"""The key walk of the guided installer (qemu-test.py --flow tui|tui-vga|gui) depends on the product's installer profile (project/overlay/etc/live-installer/
profile.toml): it decides whether the optional screens (Patronus' bonds/VLANs page) exist. A harness that could not read it used to carry on with `{}`,
typed every later key into the wrong screen and never confirmed the install: "the arm64 guided install never writes the disk" (2026-12-27; the test had
been started from a copy of common/ without project/). It must fail at once instead, and the install wait must be a progress wait."""
import importlib.util
import os
import re
import shutil
import sys
import tempfile
import unittest

COMMON = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
sys.path.insert(0, COMMON)
QT = os.path.join(COMMON, "qemu-test.py")


def load(path, name):
    sp = importlib.util.spec_from_file_location(name, path)
    m = importlib.util.module_from_spec(sp)
    sp.loader.exec_module(m)
    return m


class ProfileRequired(unittest.TestCase):
    def test_this_tree_has_a_readable_profile(self):
        p = load(QT, "qt_profile_ok").installer_profile()
        self.assertTrue(p, "installer profile of this repo is empty")

    def test_a_copy_of_common_without_project_fails_loudly(self):
        with tempfile.TemporaryDirectory() as d:
            c = os.path.join(d, "common")
            os.mkdir(c)
            for f in os.listdir(COMMON):
                if f.endswith(".py"):
                    shutil.copy(os.path.join(COMMON, f), c)
            sys.path.insert(0, c)
            try:
                m = load(os.path.join(c, "qemu-test.py"), "qt_profile_missing")
                with self.assertRaises(SystemExit) as cm:
                    m.installer_profile()
            finally:
                sys.path.remove(c)
            self.assertIn("[FAIL] installer-profile", str(cm.exception))

    def test_every_walk_checks_the_profile_before_the_first_boot(self):
        src = open(QT).read()
        self.assertRegex(src, r'if a\.flow in \("tui", "tui-vga", "gui"\):\n\s+installer_profile\(\)')


class InstallWaitIsProgress(unittest.TestCase):
    def test_vga_install_wait_has_no_fixed_total(self):
        src = open(QT).read()
        body = src[src.index("def drive_tui_vga"):src.index("def gsh(")]
        self.assertNotRegex(body, r"T\(1700\)")
        self.assertIn("vga-installer-progress", body)


if __name__ == "__main__":
    unittest.main()
