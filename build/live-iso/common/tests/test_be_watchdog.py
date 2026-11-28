"""horcrux-be boot-environment watchdog: a boot environment whose boots never get healthy (userspace hangs, init missing) must hand the
machine to another boot environment's known-good kernel by itself, and a hung boot must restart so GRUB can count it (pure logic)."""
import os
import re
import sys
import tempfile
import types
import unittest
from unittest import mock

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.join(HERE, "..", "overlay", "usr", "lib", "live-installer"))
from liveinst import be as BE  # noqa: E402

KERN = {"horcrux": "7.2.1", "old": "7.1.9"}
GOOD = {"horcrux": "7.2.1", "old": "7.1.9"}


def cfg(**kw):
    a = dict(kernels=KERN, previous={}, good=GOOD, be_fallback="be-old", be_tries=3)
    a.update(kw)
    return BE.render_grub(["horcrux", "old"], "horcrux", "rpool", "1111-2222", **a)


class Grub(unittest.TestCase):
    def test_counter_and_fallback_are_in_the_config(self):
        t = cfg()
        self.assertIn("load_env -f /grub/grubenv hx_be_tries", t)
        self.assertIn('if [ "${hx_be_tries}" = "xxx" ] ; then', t)
        self.assertIn("save_env -f /grub/grubenv hx_be_tries", t)
        ids = [m.group(1) for m in re.finditer(r"--id (\S+)", t)]
        n = ids.index("be-old")
        self.assertIn(f'set default="be-old"', t)
        self.assertIn(f'set fallback="{n} {ids.index(BE.RETRY_ID)}"', t)

    def test_fallback_comes_after_the_counter_is_read(self):
        t = cfg()
        self.assertLess(t.index("load_env -f /grub/grubenv hx_be_tries"), t.index('set default="be-old"'))

    def test_no_other_good_be_means_no_watchdog_block(self):
        self.assertNotIn("hx_be_tries", cfg(be_fallback=None))

    def test_watchdog_off(self):
        self.assertNotIn("hx_be_tries", cfg(be_tries=0))

    def test_tries_follow_the_setting(self):
        self.assertIn('= "xx" ]', cfg(be_tries=2))
        self.assertIn('= "xxxxx" ]', cfg(be_tries=5))


class Cmdline(unittest.TestCase):
    def test_hung_boot_restarts_the_machine(self):
        w = BE.watchdog_cmdline("pm_async=off", 30).split()
        self.assertEqual(w[0], "pm_async=off")
        for x in ("panic=30", "rd.shell=0", "rd.emergency=reboot"):
            self.assertIn(x, w)

    def test_operator_words_win(self):
        self.assertEqual(BE.watchdog_cmdline("panic=0 rd.shell=1 rd.emergency=halt", 30), "panic=0 rd.shell=1 rd.emergency=halt")

    def test_zero_turns_it_off(self):
        self.assertEqual(BE.watchdog_cmdline("quiet", 0), "quiet")

    def test_config_defaults_and_switch(self):
        c = BE.conf("/nonexistent")
        self.assertEqual((BE.tries_limit(c), BE.panic_seconds(c)), (3, 30))
        c["BOOT_WATCHDOG"] = "no"
        self.assertEqual((BE.tries_limit(c), BE.panic_seconds(c)), (0, 0))
        c["BOOT_WATCHDOG"], c["BE_BOOT_TRIES"] = "yes", "junk"
        self.assertEqual(BE.tries_limit(c), 3)


class Fallback(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.boot = self.tmp.name
        for be, kv in KERN.items():
            d = os.path.join(self.boot, "be", be)
            os.makedirs(d)
            for n, v in (("vmlinuz", "k"), ("initramfs.img", "i"), ("kver", kv), ("good", kv)):
                open(os.path.join(d, n), "w").write(v + "\n")

    def tearDown(self):
        self.tmp.cleanup()

    def test_picks_the_other_be_known_good_kernel(self):
        self.assertEqual(BE.be_fallback_id(self.boot, ["horcrux", "old"], "horcrux", KERN, GOOD), "be-old")

    def test_the_most_recently_proven_be_wins(self):
        os.makedirs(os.path.join(self.boot, "be", "mid"))
        for n, v in (("vmlinuz", "k"), ("initramfs.img", "i"), ("kver", "7.2.0"), ("good", "7.2.0")):
            open(os.path.join(self.boot, "be", "mid", n), "w").write(v + "\n")
        os.utime(os.path.join(self.boot, "be", "old", "good"), (1, 1))
        self.assertEqual(BE.be_fallback_id(self.boot, ["horcrux", "old", "mid"], "horcrux", {**KERN, "mid": "7.2.0"},
                                           {**GOOD, "mid": "7.2.0"}), "be-mid")

    def test_never_the_active_be_and_never_one_that_never_booted(self):
        self.assertIsNone(BE.be_fallback_id(self.boot, ["horcrux"], "horcrux", KERN, GOOD))
        self.assertIsNone(BE.be_fallback_id(self.boot, ["horcrux", "old"], "horcrux", KERN, {"horcrux": "7.2.1", "old": ""}))


class MarkGood(unittest.TestCase):
    """mark-good clears the counter; when it ran in a BE that GRUB fell back to, that BE becomes the active one"""

    def run_mark(self, tries, running="old", active="horcrux"):
        calls = []
        env = f"hx_be_tries={'x' * tries}\n" if tries else "other=1\n"

        def fake_run(cmd, **kw):
            calls.append(cmd)
            r = types.SimpleNamespace(returncode=0, stdout="", stderr="")
            if cmd[0] == "grub-editenv" and cmd[2] == "list":
                r.stdout = env
            if cmd[:2] == ["zpool", "list"]:
                r.stdout = "ONLINE\n"
            return r

        with tempfile.TemporaryDirectory() as boot:
            os.makedirs(os.path.join(boot, "grub"))
            open(os.path.join(boot, "grub", "grubenv"), "w").close()
            d = os.path.join(boot, "be", running)
            os.makedirs(d)
            for n, v in (("vmlinuz", "k"), ("initramfs.img", "i"), ("kver", "7.1.9"), ("good", "7.1.9")):
                open(os.path.join(d, n), "w").write(v + "\n")
            c = BE.conf("/nonexistent")
            with mock.patch.object(BE.subprocess, "run", fake_run), mock.patch.object(BE, "running_be", lambda: running), \
                    mock.patch.object(BE, "active_be", lambda p: active), mock.patch.object(BE, "be_datasets", lambda p: ["horcrux", "old"]), \
                    mock.patch.object(BE.shutil, "which", lambda n: "/usr/bin/" + n), mock.patch.object(BE, "grubcfg") as g, \
                    mock.patch.object(BE, "sh", lambda cmd, check=True: calls.append(cmd) or ""):
                BE.cmd_mark_good(c, boot, kver="7.1.9")
        return calls, g

    def test_healthy_boot_clears_the_counter(self):
        calls, _g = self.run_mark(1, running="horcrux")
        self.assertTrue(any(c[:3] == ["grub-editenv", os.path.join(c[1]), "unset"] and c[3] == "hx_be_tries" for c in calls if c[0] == "grub-editenv"))
        self.assertFalse(any(c[:2] == ["zpool", "set"] for c in calls))

    def test_fallback_boot_makes_the_working_be_active(self):
        calls, g = self.run_mark(3)
        self.assertIn(["zpool", "set", "bootfs=rpool/ROOT/old", "rpool"], calls)
        g.assert_called()

    def test_a_manual_pick_of_another_be_does_not_switch_the_active_one(self):
        calls, _g = self.run_mark(0)
        self.assertFalse(any(c[:2] == ["zpool", "set"] for c in calls))

    def test_below_the_limit_nothing_is_switched(self):
        calls, _g = self.run_mark(2)
        self.assertFalse(any(c[:2] == ["zpool", "set"] for c in calls))


if __name__ == "__main__":
    unittest.main()
