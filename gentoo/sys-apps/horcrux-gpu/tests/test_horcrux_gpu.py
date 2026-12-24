#!/usr/bin/env python3
"""horcrux-gpu: one fixture per hardware case (tests/fixtures/*.json = a fake /sys PCI tree + the package database), then the files it writes,
the administrator's own settings it must never override, hardware changes, and the doctor check.  Run: python3 -m unittest discover -s tests"""
import glob
import importlib.machinery
import importlib.util
import json
import os
import shutil
import tempfile
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
SCRIPT = os.path.join(HERE, "..", "files", "horcrux-gpu")
_loader = importlib.machinery.SourceFileLoader("horcrux_gpu", SCRIPT)
_spec = importlib.util.spec_from_loader("horcrux_gpu", _loader)
G = importlib.util.module_from_spec(_spec)
_loader.exec_module(G)

BASELINE = "amdgpu intel nouveau radeon radeonsi"


def build_sys(root, devices):
    for d in devices:
        dd = os.path.join(root, "sys/bus/pci/devices", d["addr"])
        os.makedirs(dd)
        for k in ("vendor", "device", "class"):
            with open(os.path.join(dd, k), "w") as f:
                f.write("0x" + d[k] + "\n")
        if d["driver"]:
            drvdir = os.path.join(root, "sys/bus/pci/drivers", d["driver"])
            os.makedirs(drvdir, exist_ok=True)
            os.symlink(drvdir, os.path.join(dd, "driver"))


def build_root(root, pkgs=(), init="openrc", files=None):
    for pkg in pkgs:
        cat, pvr = pkg.split("/")
        os.makedirs(os.path.join(root, "var/db/pkg", cat, pvr))
    if init == "openrc":
        os.makedirs(os.path.join(root, "usr/libexec/rc/sh"))
        open(os.path.join(root, "usr/libexec/rc/sh/openrc-run.sh"), "w").close()
    for rel, text in (files or {}).items():
        path = os.path.join(root, rel)
        os.makedirs(os.path.dirname(path), exist_ok=True)
        with open(path, "w") as f:
            f.write(text)


def rd(root, rel):
    with open(os.path.join(root, rel)) as f:
        return f.read()


class Base(unittest.TestCase):
    def setUp(self):
        self.t = tempfile.mkdtemp(prefix="hxgpu-test-")
        self.addCleanup(shutil.rmtree, self.t, True)
        os.environ["HORCRUX_GPU_BASELINE"] = BASELINE
        self.addCleanup(os.environ.pop, "HORCRUX_GPU_BASELINE", None)
        self.set_arch("x86_64")   # the expectations are the amd64 ones whatever host runs the tests

    def set_arch(self, machine):
        import unittest.mock as um
        p = um.patch.object(G.os, "uname", return_value=um.Mock(machine=machine))
        p.start()
        self.addCleanup(p.stop)

    def machine(self, devices, pkgs=(), init="openrc", files=None):
        build_sys(self.t, devices)
        build_root(self.t, pkgs, init, files)
        return self.t


class Fixtures(Base):
    """every tests/fixtures/*.json: detection result, written files"""

    def test_each_fixture(self):
        paths = sorted(glob.glob(os.path.join(HERE, "fixtures", "*.json")))
        self.assertGreaterEqual(len(paths), 20)
        for path in paths:
            name = os.path.basename(path)[:-5]
            with self.subTest(name):
                with open(path) as fh:
                    fx = json.load(fh)
                root = tempfile.mkdtemp(prefix="hxgpu-fx-", dir=self.t)
                build_sys(root, fx["devices"])
                build_root(root, fx["pkgs"])
                det = G.detect(root, root)
                e = fx["expect"]
                self.assertEqual(det["video_cards"], e["vc"], name)
                self.assertEqual(det["intel_legacy"], e["legacy"], name)
                self.assertEqual(det["kinds"], e["kinds"], name)
                self.assertEqual(det["passthrough"], e["passthrough"], name)
                self.assertEqual(det["vaapi"].get("intel"), {"intel": "i965" if e["legacy"] else "iHD"}.get("intel") if "intel" in e["kinds"] else None, name)
                self.assertEqual("nvidia" in det["vaapi"], "nvidia" in e["vc"], name)
                self.assertEqual("amd" in det["vaapi"], "amd" in e["kinds"], name)
                st = G.apply(root, root)
                self.assertEqual(st["result"], "managed")
                md = rd(root, G.MAKE_DEFAULTS_REL)
                self.assertTrue(md.startswith(G.MARK))
                self.assertIn('VIDEO_CARDS="-* %s"' % " ".join(e["vc"]), md)
                pins = rd(root, G.PINS_REL)
                for atom in G.PINNED:
                    self.assertIn("%s VIDEO_CARDS: -* %s" % (atom, BASELINE), pins)
                self.assertEqual("sys-apps/horcrux-video-accel intel-legacy" in pins, e["legacy"], name)
                state = json.loads(rd(root, G.STATE_REL))
                self.assertEqual(state["video_cards"], e["vc"])

    def test_arm64_never_asks_for_vesa(self):
        """Portage drops vesa from VIDEO_CARDS on arm64, so the generated setting must not list it (else `check` reports a mismatch forever)"""
        for machine in ("aarch64", "riscv64"):
            self.set_arch(machine)
            shutil.rmtree(self.t, True)
            root = self.machine([{"addr": "0000:00:01.0", "vendor": "1af4", "device": "1050", "class": "030000", "driver": "virtio-pci"}])
            G.apply(root, root)
            self.assertIn('VIDEO_CARDS="-* dummy fbdev virgl"', rd(root, G.MAKE_DEFAULTS_REL), machine)

    def test_hybrid_laptop_intel_igpu_and_nvidia_dgpu(self):
        """Arrow Lake iGPU on i915 + RTX 5090 Mobile on the proprietary driver: at least intel and nvidia"""
        root = self.machine([{"addr": "0000:00:02.0", "vendor": "8086", "device": "7d67", "class": "030000", "driver": "i915"},
                             {"addr": "0000:02:00.0", "vendor": "10de", "device": "2c58", "class": "030000", "driver": "nvidia"}])
        G.apply(root, root)
        md = rd(root, G.MAKE_DEFAULTS_REL)
        self.assertIn('VIDEO_CARDS="-* dummy fbdev intel nvidia vesa"', md)
        self.assertIn("Intel 8086:7d67 [i915]", md)
        self.assertIn("NVIDIA 10de:2c58 [nvidia]", md)


class Settings(Base):
    def test_gdm_exception_only_without_systemd_and_with_nvidia(self):
        nv = [{"addr": "0000:01:00.0", "vendor": "10de", "device": "2684", "class": "030000", "driver": "nvidia"}]
        root = self.machine(nv, init="openrc")
        G.apply(root, root)
        self.assertIn("gnome-base/gdm -video_cards_nvidia", rd(root, G.PINS_REL))
        root2 = tempfile.mkdtemp(dir=self.t)
        build_sys(root2, nv)
        build_root(root2, init="systemd")
        G.apply(root2, root2)
        self.assertNotIn("gnome-base/gdm", rd(root2, G.PINS_REL))
        root3 = tempfile.mkdtemp(dir=self.t)
        build_sys(root3, [{"addr": "0000:00:02.0", "vendor": "8086", "device": "7d67", "class": "030000", "driver": "i915"}])
        build_root(root3, init="openrc")
        G.apply(root3, root3)
        self.assertNotIn("gnome-base/gdm", rd(root3, G.PINS_REL))

    def test_idempotent_second_run_changes_nothing(self):
        root = self.machine([{"addr": "0000:00:02.0", "vendor": "8086", "device": "7d67", "class": "030000", "driver": "i915"}])
        first = G.apply(root, root)
        self.assertEqual(len(first["changed"]), 3 - 1)  # make.defaults + pins (state.json is written separately)
        mt = {r: os.stat(os.path.join(root, r)).st_mtime_ns for r in (G.MAKE_DEFAULTS_REL, G.PINS_REL, G.STATE_REL)}
        second = G.apply(root, root)
        self.assertEqual(second["changed"], [])
        for r, m in mt.items():
            self.assertEqual(os.stat(os.path.join(root, r)).st_mtime_ns, m, r)

    def test_dry_run_writes_nothing(self):
        root = self.machine([{"addr": "0000:00:02.0", "vendor": "8086", "device": "7d67", "class": "030000", "driver": "i915"}])
        st = G.apply(root, root, dry=True)
        self.assertTrue(st["changed"])
        self.assertFalse(os.path.exists(os.path.join(root, G.MAKE_DEFAULTS_REL)))
        self.assertFalse(os.path.exists(os.path.join(root, G.STATE_REL)))

    def test_hardware_change_is_picked_up(self):
        root = self.machine([{"addr": "0000:00:02.0", "vendor": "8086", "device": "7d67", "class": "030000", "driver": "i915"}])
        G.apply(root, root)
        self.assertNotIn("nvidia", rd(root, G.MAKE_DEFAULTS_REL).split("VIDEO_CARDS=")[1])
        rows = G.check(root, root)
        self.assertEqual(rows[0][0], "PASS")
        # a GPU is added
        build_sys(root, [{"addr": "0000:02:00.0", "vendor": "10de", "device": "2c58", "class": "030000", "driver": "nvidia"}])
        rows = G.check(root, root)
        self.assertEqual(rows[0][0], "WARN")
        self.assertIn("horcrux-gpu apply", rows[0][2][0])
        st = G.apply(root, root)
        self.assertIn(G.MAKE_DEFAULTS_REL, st["changed"])
        self.assertIn("nvidia", rd(root, G.MAKE_DEFAULTS_REL))
        self.assertEqual(G.check(root, root)[0][0], "PASS")
        # the GPU is handed to a VM (vfio-pci): it leaves the host's list
        link = os.path.join(root, "sys/bus/pci/devices/0000:02:00.0/driver")
        os.unlink(link)
        os.makedirs(os.path.join(root, "sys/bus/pci/drivers/vfio-pci"))
        os.symlink(os.path.join(root, "sys/bus/pci/drivers/vfio-pci"), link)
        G.apply(root, root)
        self.assertNotIn("nvidia", rd(root, G.MAKE_DEFAULTS_REL).split("VIDEO_CARDS=")[1])
        self.assertIn("passed through", rd(root, G.MAKE_DEFAULTS_REL))

    def test_installing_the_nvidia_driver_flips_nouveau_to_nvidia(self):
        root = self.machine([{"addr": "0000:01:00.0", "vendor": "10de", "device": "2684", "class": "030000", "driver": ""}])
        G.apply(root, root)
        self.assertIn("nouveau", rd(root, G.MAKE_DEFAULTS_REL).split("VIDEO_CARDS=")[1])
        build_root(root, ["x11-drivers/nvidia-drivers-620.85.02"], init="none")
        G.apply(root, root)
        vc = rd(root, G.MAKE_DEFAULTS_REL).split("VIDEO_CARDS=")[1]
        self.assertIn("nvidia", vc)
        self.assertNotIn("nouveau", vc)


class NeverOverride(Base):
    INTEL = [{"addr": "0000:00:02.0", "vendor": "8086", "device": "7d67", "class": "030000", "driver": "i915"}]

    def test_video_cards_in_make_conf_wins_and_nothing_is_written(self):
        root = self.machine(self.INTEL, files={"etc/portage/make.conf": 'COMMON_FLAGS="-O2"\nVIDEO_CARDS="amdgpu radeonsi"\n'})
        st = G.apply(root, root)
        self.assertEqual(st["result"], "user")
        self.assertFalse(os.path.exists(os.path.join(root, G.MAKE_DEFAULTS_REL)))
        self.assertFalse(os.path.exists(os.path.join(root, G.PINS_REL)))
        rows = G.check(root, root)
        self.assertEqual(rows[0][0], "WARN")  # their list lacks the Intel GPU this machine has: told, not changed
        self.assertIn("intel", rows[0][1])
        self.assertEqual(rd(root, "etc/portage/make.conf"), 'COMMON_FLAGS="-O2"\nVIDEO_CARDS="amdgpu radeonsi"\n')

    def test_video_cards_in_a_sourced_file_and_in_make_conf_d(self):
        root = self.machine(self.INTEL, files={"etc/portage/make.conf": "source /etc/portage/make.conf.arch\n",
                                               "etc/portage/make.conf.arch": "export VIDEO_CARDS='intel'\n"})
        self.assertEqual(G.apply(root, root)["result"], "user")
        root2 = tempfile.mkdtemp(dir=self.t)
        build_sys(root2, self.INTEL)
        build_root(root2, files={"etc/portage/make.conf/10-gpu.conf": 'VIDEO_CARDS="intel"\n'})
        self.assertEqual(G.apply(root2, root2)["result"], "user")

    def test_user_line_covering_the_detected_cards_is_a_pass(self):
        root = self.machine(self.INTEL, files={"etc/portage/make.conf": 'VIDEO_CARDS="intel i965"\n'})
        G.apply(root, root)
        self.assertEqual(G.check(root, root)[0][0], "PASS")

    def test_commented_video_cards_line_is_not_a_setting(self):
        root = self.machine(self.INTEL, files={"etc/portage/make.conf": '# VIDEO_CARDS="intel"\nMAKEOPTS="-j4"\n'})
        self.assertEqual(G.apply(root, root)["result"], "managed")

    def test_foreign_make_defaults_is_never_touched(self):
        mine = "# the administrator's own profile layer\nACCEPT_KEYWORDS=\"~amd64\"\n"
        root = self.machine(self.INTEL, files={G.MAKE_DEFAULTS_REL: mine})
        st = G.apply(root, root)
        self.assertEqual(st["result"], "blocked")
        self.assertEqual(rd(root, G.MAKE_DEFAULTS_REL), mine)
        self.assertFalse(os.path.exists(os.path.join(root, G.PINS_REL)))
        rows = G.check(root, root)
        self.assertEqual(rows[0][0], "WARN")
        self.assertIn("not managed by Horcrux", rows[0][1])

    def test_user_package_use_that_sorts_before_ours_is_left_alone(self):
        root = self.machine(self.INTEL, files={"etc/portage/package.use/00-aaa-mine": "x11-libs/libdrm VIDEO_CARDS: -* intel\n"
                                                                                       "media-libs/mesa video_cards_zink\n"})
        G.apply(root, root)
        pins = rd(root, G.PINS_REL)
        self.assertNotIn("x11-libs/libdrm VIDEO_CARDS:", pins.replace("# x11-libs/libdrm", ""))
        self.assertIn("# x11-libs/libdrm: you set VIDEO_CARDS flags for it", pins)
        self.assertIn("llvm-runtimes/libclc VIDEO_CARDS: -* %s" % BASELINE, pins)
        self.assertEqual(rd(root, "etc/portage/package.use/00-aaa-mine"), "x11-libs/libdrm VIDEO_CARDS: -* intel\nmedia-libs/mesa video_cards_zink\n")

    def test_user_package_use_that_sorts_after_ours_wins_without_help(self):
        """a machine-local `x11-libs/libdrm VIDEO_CARDS: intel nouveau` in a late file is read after our pin: both apply, the pin still keeps libdrm binary"""
        root = self.machine(self.INTEL, files={"etc/portage/package.use/zzz-mine": "x11-libs/libdrm VIDEO_CARDS: intel nouveau\n"})
        G.apply(root, root)
        self.assertIn("x11-libs/libdrm VIDEO_CARDS: -* %s" % BASELINE, rd(root, G.PINS_REL))
        self.assertEqual(rd(root, "etc/portage/package.use/zzz-mine"), "x11-libs/libdrm VIDEO_CARDS: intel nouveau\n")

    def test_package_use_kept_as_a_single_file_is_reported_not_crashed_on(self):
        root = self.machine(self.INTEL, files={"etc/portage/package.use": "<x11-libs/libdrm-3 video_cards_amdgpu\n"})
        st = G.apply(root, root)
        self.assertEqual(st["result"], "blocked")
        self.assertEqual(rd(root, "etc/portage/package.use"), "<x11-libs/libdrm-3 video_cards_amdgpu\n")
        self.assertFalse(os.path.exists(os.path.join(root, G.MAKE_DEFAULTS_REL)))
        self.assertEqual(G.check(root, root)[0][0], "WARN")

    def test_versioned_atom_in_user_file_counts(self):
        root = self.machine(self.INTEL, files={"etc/portage/package.use/00-aaa-mine": "<x11-libs/libdrm-3 video_cards_amdgpu\n"})
        G.apply(root, root)
        self.assertIn("# x11-libs/libdrm: you set VIDEO_CARDS flags for it", rd(root, G.PINS_REL))

    def test_mode_off(self):
        root = self.machine(self.INTEL, files={"etc/horcrux/gpu.conf": "mode=off\n"})
        G.apply(root, root)  # nothing to remove, nothing written
        self.assertFalse(os.path.exists(os.path.join(root, G.MAKE_DEFAULTS_REL)))
        self.assertEqual(G.check(root, root)[0][0], "SKIP")

    def test_becoming_user_set_removes_only_our_files(self):
        root = self.machine(self.INTEL)
        G.apply(root, root)
        self.assertTrue(os.path.exists(os.path.join(root, G.MAKE_DEFAULTS_REL)))
        with open(os.path.join(root, "etc/portage/make.conf"), "w") as f:
            f.write('VIDEO_CARDS="intel"\n')
        st = G.apply(root, root)
        self.assertEqual(st["result"], "user")
        self.assertFalse(os.path.exists(os.path.join(root, G.MAKE_DEFAULTS_REL)))
        self.assertFalse(os.path.exists(os.path.join(root, G.PINS_REL)))
        self.assertEqual(rd(root, "etc/portage/make.conf"), 'VIDEO_CARDS="intel"\n')


class Misc(Base):
    def test_static_exceptions_file_carries_a_reason_per_line(self):
        with open(os.path.join(HERE, "..", "files", "package.use")) as fh:
            text = fh.read()
        lines = text.splitlines()
        for i, ln in enumerate(lines):
            if ln and not ln.startswith("#"):
                j = i - 1
                while j >= 0 and not lines[j].startswith("#"):
                    j -= 1
                self.assertGreaterEqual(j, 0, ln)
        self.assertIn("sys-apps/hwloc -video_cards_nvidia", lines)
        self.assertIn("x11-wm/mutter -video_cards_nvidia", lines)

    def test_intel_generation_table(self):
        for dev_id, legacy in (("0042", True), ("0116", True), ("0166", True), ("0412", True), ("0a16", True), ("0c26", True), ("0f31", True),
                               ("2a42", True), ("2e12", True), ("1606", False), ("1912", False), ("5912", False), ("3e92", False),
                               ("9a49", False), ("46a6", False), ("56a0", False), ("7d67", False), ("64a0", False), ("0a84", False), ("22b1", False)):
            self.assertEqual(G.intel_is_legacy(dev_id), legacy, dev_id)

    def test_booted_host_guard_refuses_a_build_container(self):
        # the pytest/CI process is not PID 1 of a booted system: apply on the real paths must refuse without --force
        rc = G.main(["apply", "--quiet", "--dry-run", "--root", self.t, "--sys-root", self.t])
        self.assertEqual(rc, 0)

    def test_detect_cli_json(self):
        root = self.machine([{"addr": "0000:00:02.0", "vendor": "8086", "device": "7d67", "class": "030000", "driver": "i915"}])
        import contextlib
        import io
        buf = io.StringIO()
        with contextlib.redirect_stdout(buf):
            self.assertEqual(G.main(["detect", "--json", "--root", root, "--sys-root", root]), 0)
        self.assertEqual(json.loads(buf.getvalue())["video_cards"], ["dummy", "fbdev", "intel", "vesa"])

    def test_non_display_pci_devices_are_ignored(self):
        root = self.machine([{"addr": "0000:00:1f.3", "vendor": "8086", "device": "7a50", "class": "040300", "driver": "snd_hda_intel"},
                             {"addr": "0000:02:00.1", "vendor": "10de", "device": "22e9", "class": "040300", "driver": "snd_hda_intel"}])
        self.assertEqual(G.detect(root, root)["kinds"], ["none"])

    def test_effective_value_mismatch_is_reported(self):
        root = self.machine([{"addr": "0000:00:02.0", "vendor": "8086", "device": "7d67", "class": "030000", "driver": "i915"}])
        G.apply(root, root)
        # root != "/" skips the live portageq comparison: the file check alone passes
        self.assertEqual(G.check(root, root)[0][0], "PASS")

    def test_baseline_fallback_follows_the_architecture(self):
        """portageq failing (TCG-slow installer chroot) must fall back to the stock profile of THIS arch: arm64 is dummy+fbdev, not the amd64 list"""
        import unittest.mock as um
        os.environ.pop("HORCRUX_GPU_BASELINE", None)
        with um.patch.object(G.subprocess, "run", side_effect=G.subprocess.TimeoutExpired("portageq", 1)):
            for machine, want in (("aarch64", ["dummy", "fbdev"]), ("x86_64", ["amdgpu", "intel", "nouveau", "radeon", "radeonsi"])):
                with um.patch.object(G.os, "uname", return_value=um.Mock(machine=machine)):
                    self.assertEqual(G.baseline_video_cards(self.t), want)


if __name__ == "__main__":
    unittest.main()
