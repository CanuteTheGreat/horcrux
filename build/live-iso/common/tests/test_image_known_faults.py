"""The fresh-install test (2026-12-31, PM decision): the first boot of a published image BEFORE any update lists the image's known faults with the package
revision that repairs each, and fails again once the image itself carries that revision and still has the fault. The other health checks run after the
on-box updater (`horcrux-autoupdate run`), not after a binary-only emerge."""
import importlib.util
import os
import re
import sys
import unittest

COMMON = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
sys.path.insert(0, COMMON)


class KnownFaults(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        sp = importlib.util.spec_from_file_location("qt_faults", os.path.join(COMMON, "qemu-test.py"))
        cls.qt = importlib.util.module_from_spec(sp)
        sp.loader.exec_module(cls.qt)
        cls.src = open(os.path.join(COMMON, "qemu-test.py")).read()

    def test_old_image_with_the_fault_is_a_known_fault(self):
        ok, txt = self.qt.image_fault_verdict("1-r24", "1-r25", True)
        self.assertTrue(ok)
        self.assertIn("repaired by >= 1-r25", txt)

    def test_image_at_or_after_the_repairing_revision_with_the_fault_fails(self):
        for v in ("1-r25", "1-r26", "1-r100"):
            ok, txt = self.qt.image_fault_verdict(v, "1-r25", True)
            self.assertFalse(ok, v)
            self.assertIn("IMAGE BUILD is broken", txt)

    def test_unknown_version_with_the_fault_fails_and_no_fault_passes(self):
        self.assertFalse(self.qt.image_fault_verdict("", "1-r25", True)[0])
        for v in ("", "1-r24", "1-r25"):
            self.assertTrue(self.qt.image_fault_verdict(v, "1-r25", False)[0])

    def test_revisions_compare_as_numbers(self):
        self.assertTrue(self.qt.image_fault_verdict("1-r9", "1-r25", True)[0])
        self.assertFalse(self.qt.image_fault_verdict("1-r10", "1-r9", True)[0])

    def test_the_libvirt_fault_is_listed_with_the_repairing_package(self):
        f = {x[0]: x for x in self.qt.KNOWN_IMAGE_FAULTS}["libvirt-directories-775"]
        self.assertEqual((f[2], f[3]), ("sys-apps/horcrux-core", "1-r25"))
        self.assertIn("/etc/libvirt/lxc", f[1])
        self.assertIn("/etc/libvirt/storage", f[1])

    def test_the_fault_check_runs_before_the_updater_and_the_updater_is_the_normal_one(self):
        s = self.src
        # the flow: ssh_checks() (known faults, then the update) comes before the strict health check
        self.assertLess(s.index("            self.ssh_checks()\n"), s.index("            self.health(\"first-boot\")"))
        body = s[s.index("    def ssh_checks(self):"):]
        self.assertLess(body.index("self.image_faults()"), body.index("self.packages_checks()"))
        self.assertRegex(s, r"horcrux-autoupdate run >")
        # the binary-only emerge is kept ONLY for a product without the on-box updater (Patronus), chosen in the guest by `command -v horcrux-autoupdate`
        self.assertIn("command -v horcrux-autoupdate", s)
        self.assertIn('"update-by-the-onbox-updater-ok" if onbox else "update-binary-only-ok"', s)
        self.assertIn("updater-source-builds-recorded", s)
        # health stays strict: the directory-mode check of the health script is untouched
        self.assertIn("BAD directory mode", s)

class UpdaterDeferral(unittest.TestCase):
    """run 73851 (2027-01-01): `horcrux-autoupdate run` said "an emerge is already running; trying again later" (exit 0) after 4 s, the test took that for an
    update, and glibc 2.43 -> 2.44, libffi, libmd were pending. A deferral is retried and recorded, and never counts as an update."""

    @classmethod
    def setUpClass(cls):
        cls.src = open(os.path.join(COMMON, "qemu-test.py")).read()

    def test_the_updater_is_run_again_while_it_defers(self):
        self.assertIn('grep -q \\"trying again later\\" /var/tmp/pf-fallback.log || break', self.src)
        self.assertIn("if [ $n -ge 90 ]; then rc=75; break; fi; sleep 20", self.src)     # bounded: 30 min, then red with rc=75

    def test_what_held_it_back_is_recorded(self):
        self.assertIn("/var/tmp/pf-fallback.deferred", self.src)
        self.assertIn("FINDING the updater was deferred", self.src)

    def test_the_patronus_fault_is_tolerated_only_by_image_age_and_only_for_its_path(self):
        sp = importlib.util.spec_from_file_location("qt_faults2", os.path.join(COMMON, "qemu-test.py"))
        qt = importlib.util.module_from_spec(sp)
        sp.loader.exec_module(qt)
        f = {x[0]: x for x in qt.KNOWN_IMAGE_FAULTS}["unbound-var-770"]
        self.assertEqual((f[2], f[3], f[5]), ("net-firewall/patronus", "@1798660297", "/etc/unbound/var"))
        before, after = "1798000000", "1798700000"       # 2026-12-26 image; an image built after the gate
        ok, txt = qt.image_fault_verdict(before, f[3], True)
        self.assertTrue(ok, txt)
        ok, txt = qt.image_fault_verdict(after, f[3], True)
        self.assertFalse(ok, txt)
        self.assertIn("IMAGE BUILD is broken", txt)
        self.assertFalse(qt.image_fault_verdict("", f[3], True)[0])       # unknown build time: not tolerated
        self.assertTrue(qt.image_fault_verdict(after, f[3], False)[0])
        # health stays strict for everything else: the find only gets the tolerated path
        self.assertIn('"! -path {p} "', open(os.path.join(COMMON, "qemu-test.py")).read().replace("f\"", "\""))


if __name__ == "__main__":
    unittest.main()
