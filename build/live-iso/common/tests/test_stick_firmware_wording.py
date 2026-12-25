"""Nightly 59715 t2: OVMF said `BdsDxe: failed to load Boot0005 ... Not Found` after the installer's reset; the restart wait only knew
`failed to start`, so the reset retry never ran and the test idled 900 s at the boot menu. Both wordings must take the same firmware-reset path,
and the step that judges the restart must stay as strict as before."""
import os
import re
import unittest

COMMON = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
SRC = open(os.path.join(COMMON, "answer-stick-test.py"), encoding="utf-8").read()


class FirmwareWording(unittest.TestCase):
    def pattern(self):
        m = re.search(r'self\.wait\(p, w, r"(WAITING TO BE UNLOCKED[^"]*)", 900', SRC)
        self.assertIsNotNone(m)
        return re.compile(m.group(1))

    def test_start_and_load_failures_are_matched(self):
        pat = self.pattern()
        for line in ("BdsDxe: failed to start Boot0005 \"Horcrux\" from HD(1,GPT)",
                     'BdsDxe: failed to load Boot0005 "Horcrux" from HD(1,GPT)/\\EFI\\BOOT\\BOOTX64.EFI: Not Found'):
            self.assertTrue(pat.search(line), line)

    def test_a_working_boot_is_still_the_only_pass(self):
        self.assertIn('mb is not None and "Install onepoint unattended" not in after', SRC)
        self.assertIn("a really broken ESP fails again and the step stays red", SRC)


if __name__ == "__main__":
    unittest.main()
