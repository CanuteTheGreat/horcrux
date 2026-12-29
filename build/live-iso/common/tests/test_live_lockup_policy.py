"""A soft lockup on the live medium is logged, not turned into a panic in the middle of an install (run 67011: an emulated ARM guest
stalled 35 s during an encrypted ZFS install and horcrux-core's kernel.softlockup_panic=1 rebooted it). Only the running live kernel is
changed; nothing is written into the target's sysctl files."""
import os, sys, tempfile, unittest

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
sys.path.insert(0, os.path.join(ROOT, "overlay/usr/lib/live-installer"))
from liveinst import system as S  # noqa: E402


class Fake(S.Installer):
    def __init__(self):
        self.lines = []

    def log(self, line):
        self.lines.append(line)


class LiveLockupPolicy(unittest.TestCase):
    def setUp(self):
        self.d = tempfile.mkdtemp()
        self.old = S.PROC_SYS_KERNEL
        S.PROC_SYS_KERNEL = self.d + "/"

    def tearDown(self):
        S.PROC_SYS_KERNEL = self.old

    def put(self, name, val):
        with open(os.path.join(self.d, name), "w") as f:
            f.write(val + "\n")

    def get(self, name):
        return open(os.path.join(self.d, name)).read().strip()

    def test_panic_on_lockup_is_switched_off(self):
        self.put("softlockup_panic", "1"); self.put("hung_task_panic", "1")
        f = Fake(); f.live_lockup_policy()
        self.assertEqual((self.get("softlockup_panic"), self.get("hung_task_panic")), ("0", "0"))
        self.assertEqual(len(f.lines), 2)

    def test_already_off_is_silent(self):
        self.put("softlockup_panic", "0")
        f = Fake(); f.live_lockup_policy()
        self.assertEqual(f.lines, [])

    def test_kernel_without_the_key_is_fine(self):          # the dist kernel has no hung_task_panic (CONFIG_DETECT_HUNG_TASK is off)
        f = Fake(); f.live_lockup_policy()
        self.assertFalse(os.path.exists(os.path.join(self.d, "hung_task_panic")))

    def test_go_applies_it_before_any_stage(self):
        src = open(S.__file__).read()
        body = src.split("    def go(self):", 1)[1]
        self.assertLess(body.index("self.live_lockup_policy()"), body.index("secretcheck.reuse_problems"))

    def test_installed_system_keeps_its_policy(self):       # no file written into the target
        src = open(S.__file__).read().split("def live_lockup_policy", 1)[1].split("    def go(self)", 1)[0]
        self.assertNotIn("self.write(", src)
        self.assertNotIn("sysctl.d", src)


if __name__ == "__main__":
    unittest.main()
