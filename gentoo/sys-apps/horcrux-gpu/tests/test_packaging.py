#!/usr/bin/env python3
"""The wiring around horcrux-gpu: who depends on it, what the installer and first boot run, what an image must not carry."""
import glob
import os
import re
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
GENTOO = os.path.normpath(os.path.join(HERE, "..", "..", ".."))
ROOT = os.path.normpath(os.path.join(GENTOO, ".."))


def newest(pkg):
    fs = sorted(glob.glob(os.path.join(GENTOO, pkg, "*.ebuild")))
    assert fs, pkg
    return fs[-1]


def text(path):
    with open(path) as f:
        return f.read()


def rdepend(path):
    m = re.search(r'^RDEPEND="(.*?)^"', text(path), re.S | re.M)
    return m.group(1) if m else ""


class Wiring(unittest.TestCase):
    def test_every_install_gets_the_detector_through_core(self):
        self.assertIn("sys-apps/horcrux-gpu", rdepend(newest("sys-apps/horcrux-core")))

    def test_every_desktop_edition_gets_the_video_accel_package(self):
        for pkg in ("gnome-extra/horcrux-gnome-defaults", "app-misc/horcrux-xfce-defaults", "app-misc/horcrux-kde-defaults", "app-misc/horcrux-surface-desktop"):
            self.assertIn("sys-apps/horcrux-video-accel", rdepend(newest(pkg)), pkg)

    def test_headless_core_has_no_video_acceleration_stack(self):
        """libva pulls libdrm: the headless server image gate calls that a display stack"""
        for pkg in ("sys-apps/horcrux-core", "sys-apps/horcrux-gpu"):
            body = rdepend(newest(pkg))
            for bad in ("libva", "libdrm", "mesa", "video-accel"):
                self.assertNotIn(bad, body, pkg)

    def test_video_accel_picks_the_intel_driver_by_generation(self):
        body = rdepend(newest("sys-apps/horcrux-video-accel"))
        self.assertRegex(body, r"intel-legacy\? \( media-libs/libva-intel-driver \)")
        self.assertRegex(body, r"!intel-legacy\? \( media-libs/libva-intel-media-driver \)")
        eb = text(newest("sys-apps/horcrux-video-accel"))
        self.assertIn("no-source-code", eb)  # the licence note: iHD ships a binary kernel blob, in @BINARY-REDISTRIBUTABLE

    def test_ebuild_installs_the_tool_the_exceptions_and_the_sync_hook(self):
        eb = text(newest("sys-apps/horcrux-gpu"))
        for needle in ("dosbin \"${FILESDIR}\"/horcrux-gpu", "00-horcrux-video-cards", "postsync.d", "65-horcrux-gpu"):
            self.assertIn(needle, eb)
        self.assertIn("horcrux-gpu apply", text(os.path.join(HERE, "..", "files", "postsync-gpu")))

    def test_installer_runs_it_in_the_target_and_never_stops_the_install(self):
        src = text(os.path.join(ROOT, "build/live-iso/common/overlay/usr/lib/live-installer/liveinst/system.py"))
        m = re.search(r'self\.run\(\["/usr/sbin/horcrux-gpu", "apply", "--force"\], chroot=True, check=False\)', src)
        self.assertTrue(m, "installer does not run horcrux-gpu apply in the chroot")
        self.assertLess(src.index("cfg_finish_config"), m.start())

    def test_first_boot_runs_it_as_a_step_that_needs_no_network(self):
        fb = text(os.path.join(GENTOO, "sys-apps/horcrux-firstboot/files/horcrux-firstboot"))
        self.assertIn('"$GPU_TOOL" apply', fb)
        self.assertLess(fb.index('"$GPU_TOOL" apply'), fb.index("have_net() {"))

    def test_the_image_gate_checks_it(self):
        for f in ("qemu-test.py", "zfs-enc-test.py"):
            src = text(os.path.join(ROOT, "build/live-iso/common", f))
            self.assertIn("gpu-settings-written-for-this-machine", src, f)

    def test_gate_logic_passes_horcrux_and_other_projects_only_when_right(self):
        import importlib.util
        src = text(os.path.join(ROOT, "build/live-iso/common/qemu-test.py"))
        m = re.search(r"def gpu_check_ok\(out\):.*?\n\n\n", src, re.S)
        ns = {}
        exec(m.group(0), ns)  # the function is self-contained
        ok = ns["gpu_check_ok"]
        self.assertTrue(ok("GPU-ABSENT"))
        self.assertTrue(ok("PASS gpu\nGPU-CHECK-RC 0\nGPU-MAKEDEFAULTS-OK\nGPU-STATE-OK\n"))
        self.assertFalse(ok("WARN gpu\nGPU-CHECK-RC 1\nGPU-MAKEDEFAULTS-OK\nGPU-STATE-OK\n"))
        self.assertFalse(ok("GPU-CHECK-RC 0\nGPU-STATE-OK\n"))  # no make.defaults written
        self.assertFalse(ok(""))


if __name__ == "__main__":
    unittest.main()
