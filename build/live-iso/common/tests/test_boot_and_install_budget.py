"""qemu-test.py phase 1 budgets (nightly 15579 t1 server-openrc-aarch64, TCG):
- the first VM of a shard printed nothing after GRUB took the entry -> one restart before kernel-boot-started fails;
- ZFS installs under TCG get 3x the KVM budget (the encrypted-ZFS install was still progressing at 2x)."""
import os
import re
import unittest

SRC = open(os.path.join(os.path.dirname(os.path.dirname(os.path.abspath(__file__))), "qemu-test.py")).read()


class Budget(unittest.TestCase):
    def test_kernel_boot_retries_once_then_fails(self):
        i = SRC.index('kernel-boot-retry')
        blk = SRC[i - 1500:i + 1800]
        self.assertIn("vm.p.kill()", blk)
        self.assertEqual(SRC.count('print(f"[WARN] kernel-boot-retry'), 1)
        self.assertRegex(blk, r'self\.step\("kernel-boot-started", booted\)')
        self.assertEqual(len(re.findall(r"booted = .*expect_raw\(init_cmds\.BOOT_RE, 90\)", blk)), 2)

    def test_zfs_tcg_install_budget_is_3x(self):
        self.assertRegex(SRC, r'1700 \* \(3 if a\.fs == "zfs" and SLOW > 1 else 1\)')


if __name__ == "__main__":
    unittest.main()
