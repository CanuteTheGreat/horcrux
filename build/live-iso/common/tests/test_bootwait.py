"""bootwait.py: a booting guest is waited for on progress. A slow boot that keeps showing life is never failed; a guest without any sign of
life is failed with the place where the boot stood (run 63536: 520 s in the initramfs on a loaded arm64 host, then `no 200 within 300s`)."""
import os
import sys
import tempfile
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.dirname(HERE))
import bootwait as bw  # noqa: E402

RED_TAIL = """[    9.366290] Run /init as init process
[   19.412293] dracut: dracut-112
[   40.053256] dracut: ZFS: no ZFS-on-root.
[  560.898334] XFS (vda4): EXPERIMENTAL metadata directory tree feature enabled.
[  563.428767] dracut: Mounted root filesystem /dev/vda4
[  586.870508] random: crng init done
 * Starting patronus-applyd ...
"""


class Clock:
    def __init__(self):
        self.t = 0.0

    def __call__(self):
        return self.t

    def sleep(self, s):
        self.t += s


class FakeGuard:
    """step() = None while `alive_until` has not passed, then the stall dict (the real StallGuard's shape)"""

    def __init__(self, clock, alive_until):
        self.clock, self.alive_until, self.last_why = clock, alive_until, "serial output"

    def step(self):
        if self.clock() <= self.alive_until:
            return None
        return {"idle": 200, "window": 200, "last_progress": self.last_why, "pids": [1]}


class WaitUntil(unittest.TestCase):
    def serial(self, text=RED_TAIL):
        f = tempfile.NamedTemporaryFile("w", suffix="-serial.log", delete=False)
        f.write(text)
        f.close()
        self.addCleanup(os.unlink, f.name)
        return f.name

    def test_slow_boot_that_keeps_moving_is_waited_for_past_any_fixed_number(self):
        c = Clock()
        ok_at = 4000          # far beyond 900 s (= T(300) at factor 3)
        r, info = bw.wait_until(lambda: "200" if c() >= ok_at else None, FakeGuard(c, 10 ** 9), self.serial(), clock=c, sleep=c.sleep, out=lambda *a, **k: None)
        self.assertEqual(r, "200")
        self.assertEqual(info["why"], "ok")
        self.assertGreaterEqual(info["waited"], ok_at)

    def test_guest_without_life_fails_with_the_place_it_stood(self):
        c = Clock()
        r, info = bw.wait_until(lambda: None, FakeGuard(c, 300), self.serial(), clock=c, sleep=c.sleep, out=lambda *a, **k: None)
        self.assertIsNone(r)
        self.assertEqual(info["why"], "stalled")
        txt = bw.failure_text("no 200 from /login", info)
        self.assertIn("no sign of life", txt)
        self.assertIn("patronus-applyd", txt)          # last milestone
        self.assertIn("587", txt)                      # kernel clock
        self.assertNotIn("within 300s", txt)

    def test_qemu_gone_ends_the_wait_at_once(self):
        c = Clock()
        r, info = bw.wait_until(lambda: None, FakeGuard(c, 10 ** 9), self.serial(), alive=lambda: False, clock=c, sleep=c.sleep, out=lambda *a, **k: None)
        self.assertIsNone(r)
        self.assertEqual(info["why"], "qemu-exited")
        self.assertLess(c(), 10)

    def test_crash_looping_service_after_a_finished_boot_is_not_waited_for_forever(self):
        c = Clock()
        txt = RED_TAIL + " * Starting local ...\n [ ok ]\n"
        # the guard keeps seeing life (a respawning daemon burns CPU and writes logs), the console says the boot is over
        r, info = bw.wait_until(lambda: None, FakeGuard(c, 10 ** 9), self.serial(txt), grace=600, clock=c, sleep=c.sleep, out=lambda *a, **k: None)
        self.assertIsNone(r)
        self.assertEqual(info["why"], "finished-but-not-ready")
        self.assertIn("boot finished", bw.failure_text("no 200", info))
        self.assertLess(c(), 700)

    def test_unfinished_boot_gets_no_grace_limit(self):
        c = Clock()
        r, info = bw.wait_until(lambda: "200" if c() >= 5000 else None, FakeGuard(c, 10 ** 9), self.serial(), grace=600, clock=c, sleep=c.sleep, out=lambda *a, **k: None)
        self.assertEqual(r, "200")

    def test_where_is_printed_every_minute(self):
        c = Clock()
        lines = []
        bw.wait_until(lambda: "x" if c() >= 200 else None, FakeGuard(c, 10 ** 9), self.serial(), clock=c, sleep=c.sleep, out=lambda s, **k: lines.append(s))
        self.assertGreaterEqual(len(lines), 3)
        self.assertIn("still booting", lines[0])
        self.assertIn("last milestone 'patronus-applyd'", lines[0])

    def test_where_names_the_initramfs_while_the_root_is_not_mounted(self):
        s, d = bw.where(self.serial("[    9.366290] Run /init as init process\n[   40.053256] dracut: ZFS: no ZFS-on-root.\n"))
        self.assertEqual(d["last_milestone"], "initramfs")
        self.assertEqual(d["kernel_s"], 40.053256)

    def test_empty_console(self):
        s, d = bw.where(self.serial(""))
        self.assertEqual(d["last_milestone"], "nothing on the console yet")


class RealGuard(unittest.TestCase):
    def test_boot_guard_follows_the_vm_process_and_its_serial_log(self):
        class P:
            pid = os.getpid()

            def poll(self):
                return None

        class L:
            name = "/dev/null"

        class V:
            p, log = P(), L()
        g = bw.boot_guard(V(), 60)
        self.assertIsNone(g.step())          # first sample = "QEMU set changed" = progress


if __name__ == "__main__":
    unittest.main()
