"""stallguard.py: a QEMU test is stopped only when serial output, QEMU disk writes AND QEMU CPU all show nothing new for the stall window;
a job that keeps making progress runs past any total-time limit, a frozen one is killed after the window."""
import os
import stat
import subprocess
import sys
import tempfile
import textwrap
import time
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
COMMON = os.path.dirname(HERE)
sys.path.insert(0, COMMON)
import stallguard as sg  # noqa: E402

TCK = 100


class FakeProc:
    """a fake /proc tree: pid 1 (harness) -> pid 2 (qemu-system-x86_64, 2 threads)"""

    def __init__(self, root):
        self.root = root

    def add(self, pid, ppid, comm, ticks=(0, 0), wbytes=0, threads=1):
        d = os.path.join(self.root, str(pid))
        os.makedirs(os.path.join(d, "task"), exist_ok=True)
        open(os.path.join(d, "comm"), "w").write(comm + "\n")
        open(os.path.join(d, "stat"), "w").write(f"{pid} ({comm} x) S {ppid} 1 1 0 -1 0 0 0 0 0 {ticks[0]} {ticks[1]} 0 0 20 0 1 0 1 0 0\n")
        open(os.path.join(d, "io"), "w").write(f"rchar: 1\nwchar: 1\nsyscr: 1\nsyscw: 1\nread_bytes: 0\nwrite_bytes: {wbytes}\ncancelled_write_bytes: 0\n")
        for t in range(threads):
            td = os.path.join(d, "task", str(pid + t * 1000))
            os.makedirs(td, exist_ok=True)
            u, s = (ticks if t == 0 else (0, 0))
            open(os.path.join(td, "stat"), "w").write(f"{pid + t * 1000} (vcpu {t}) S {ppid} 1 1 0 -1 0 0 0 0 0 {u} {s} 0 0 20 0 1 0 1 0 0\n")

    def set(self, pid, ppid, comm, **kw):
        self.add(pid, ppid, comm, **kw)


class Fixture(unittest.TestCase):
    def setUp(self):
        self._t = tempfile.TemporaryDirectory()
        self.d = self._t.name
        self.proc = os.path.join(self.d, "proc")
        self.out = os.path.join(self.d, "out")
        os.makedirs(self.proc)
        os.makedirs(self.out)
        self.fp = FakeProc(self.proc)
        self.fp.add(1, 0, "python3")
        self.ser = os.path.join(self.out, "1-boot-serial.log")
        open(self.ser, "wb").write(b"boot\n")
        self.now = 1000.0
        self.g = sg.StallGuard(600, root_pid=1, watch_dirs=[self.out], poll=30, cpu_pct=3, proc_root=self.proc, clk_tck=TCK, clock=lambda: self.now)

    def tearDown(self):
        self._t.cleanup()

    def qemu(self, ticks=0, wbytes=0, pid=2):
        self.fp.set(pid, 1, "qemu-system-x86_64", ticks=(ticks, 0), wbytes=wbytes, threads=2)

    def tick(self, dt=30):
        self.now += dt
        return self.g.step(self.now)

    def run_idle(self, n, **kw):
        """n polls with no change at all; returns the first stall info or None"""
        for _ in range(n):
            r = self.tick()
            if r:
                return r
        return None


class Judgement(Fixture):
    def test_frozen_guest_is_a_stall_after_exactly_the_window(self):
        self.qemu(ticks=500)
        self.assertIsNone(self.tick())                       # first sample: QEMU set appeared = progress
        self.assertIsNone(self.run_idle(19))                  # 19 * 30 = 570 s idle < 600
        r = self.tick()                                       # 600 s
        self.assertIsNotNone(r)
        self.assertEqual(int(r["idle"]), 600)
        self.assertEqual(r["pids"], [2])

    def test_serial_bytes_reset_the_window(self):
        self.qemu(ticks=500)
        self.tick()
        for i in range(40):                                   # 1200 s: twice the window, one serial line every 9 minutes
            if i % 18 == 17:
                open(self.ser, "ab").write(b"progress\n")
            self.assertIsNone(self.tick(), i)

    def test_disk_write_resets_the_window(self):
        self.qemu(ticks=500, wbytes=0)
        self.tick()
        for i in range(40):
            if i % 15 == 14:
                self.qemu(ticks=500, wbytes=4096 * (i + 1))
            self.assertIsNone(self.tick(), i)

    def test_image_blocks_reset_the_window(self):
        img = os.path.join(self.out, "target.qcow2")
        open(img, "wb").write(b"x" * 4096)
        self.qemu(ticks=500)
        self.tick()
        for i in range(40):
            if i % 15 == 14:
                open(img, "ab").write(b"y" * 65536)
            self.assertIsNone(self.tick(), i)

    def test_cpu_alone_keeps_a_spinning_tcg_guest_alive(self):
        for i in range(60):                                   # 30 min: vCPU thread at 100 %, nothing else moves
            self.qemu(ticks=500 + (i + 1) * 30 * TCK)
            self.assertIsNone(self.tick(), i)

    def test_idle_housekeeping_cpu_is_not_progress(self):
        for i in range(25):                                   # 1 tick (0.03 %) per poll
            self.qemu(ticks=500 + i)
            r = self.tick()
        self.assertIsNotNone(r)

    def test_cpu_of_other_threads_counts(self):
        self.qemu(ticks=0)
        self.tick()
        # only the second thread works
        td = os.path.join(self.proc, "2", "task", "1002", "stat")
        for i in range(30):
            open(td, "w").write(f"1002 (vcpu 1) S 1 1 1 0 -1 0 0 0 0 0 {(i + 1) * 30 * TCK} 0 0 0 20 0 1 0 1 0 0\n")
            self.assertIsNone(self.tick(), i)

    def test_no_qemu_running_is_never_a_stall(self):
        self.assertIsNone(self.run_idle(100))

    def test_new_vm_pid_resets_the_window(self):
        self.qemu(ticks=500)
        self.tick()
        self.run_idle(15)
        os.rename(os.path.join(self.proc, "2"), os.path.join(self.proc, "9"))
        self.qemu(ticks=1, pid=3)
        self.assertIsNone(self.tick())
        self.assertIsNone(self.run_idle(19))

    def test_only_qemu_descendants_are_watched(self):
        self.fp.add(5, 1, "python3", ticks=(10 ** 6, 0))      # a busy non-QEMU child must not mask a frozen guest
        self.qemu(ticks=500)
        self.tick()
        self.assertIsNotNone(self.run_idle(25))

    def test_window_may_be_a_callable(self):
        g = sg.StallGuard(lambda: 90, root_pid=1, proc_root=self.proc, clk_tck=TCK, clock=lambda: self.now)
        self.qemu(ticks=1)
        g.step(self.now)
        self.now += 60
        self.assertIsNone(g.step(self.now))
        self.now += 30
        self.assertIsNotNone(g.step(self.now))

    def test_default_windows(self):
        os.environ.pop("QEMU_STALL_SECS", None)
        self.assertEqual(sg.default_window(False), 1200)
        self.assertEqual(sg.default_window(True), 2700)
        os.environ["QEMU_STALL_SECS"] = "77"
        try:
            self.assertEqual(sg.default_window(True), 77)
        finally:
            del os.environ["QEMU_STALL_SECS"]

    def test_report_names_the_stall_and_dumps_tails(self):
        open(self.ser, "wb").write(b"\n".join(b"line %d" % i for i in range(100)))
        err = os.path.join(self.out, "1-boot-qemu.err")
        open(err, "w").write("qemu: warning: something\n")
        txt = sg.stall_report({"idle": 1234, "window": 1200, "last_progress": "serial output"}, [self.ser], [err])
        self.assertIn("[FAIL] stalled: no serial output / disk write / CPU for 1234 s", txt)
        self.assertIn("line 99", txt)
        self.assertNotIn("line 10\n", txt)
        self.assertIn("qemu: warning: something", txt)


FAKE_QEMU = textwrap.dedent('''\
    #!%(py)s
    import os, sys, time
    out, mode, secs = sys.argv[1], sys.argv[2], float(sys.argv[3])
    end = time.time() + secs
    n = 0
    while time.time() < end:
        n += 1
        if mode == "serial":
            open(os.path.join(out, "g-serial.log"), "ab").write(b"tick\\n"); time.sleep(0.3)
        elif mode == "disk":
            open(os.path.join(out, "t.qcow2"), "ab").write(os.urandom(100000)); time.sleep(0.3)
        elif mode == "cpu":
            x = 0
            for i in range(200000): x += i
        else:
            time.sleep(0.3)
''')


class RealProcess(unittest.TestCase):
    """end to end through the CLI with a real (fake) qemu-system process: SHORT window, LONGER job"""

    def setUp(self):
        self._t = tempfile.TemporaryDirectory()
        self.d = self._t.name
        self.out = os.path.join(self.d, "out")
        os.makedirs(self.out)
        self.q = os.path.join(self.d, "qemu-system-fake")
        open(self.q, "w").write(FAKE_QEMU % {"py": sys.executable})
        os.chmod(self.q, 0o755)
        open(os.path.join(self.out, "g-serial.log"), "wb").write(b"start\n")

    def tearDown(self):
        self._t.cleanup()

    def cli(self, mode, secs, window=3):
        t0 = time.time()
        p = subprocess.run([sys.executable, os.path.join(COMMON, "stallguard.py"), "--window", str(window), "--poll", "0.4", "--watch", self.out,
                            "--", self.q, self.out, mode, str(secs)], capture_output=True, text=True, timeout=120)
        return p.returncode, p.stdout + p.stderr, time.time() - t0

    def test_progressing_job_outlives_a_short_limit(self):
        for mode in ("serial", "disk", "cpu"):
            rc, out, el = self.cli(mode, 8)                   # 8 s of work against a 3 s window
            self.assertEqual(rc, 0, (mode, out))
            self.assertGreater(el, 7.5, mode)
            self.assertNotIn("stalled", out)

    def test_frozen_job_is_killed_after_the_window(self):
        rc, out, el = self.cli("frozen", 120)
        self.assertEqual(rc, 124, out)
        self.assertIn("[FAIL] stalled: no serial output / disk write / CPU for", out)
        self.assertIn("start", out)                            # serial tail of g-serial.log
        self.assertLess(el, 30)
        self.assertGreater(el, 2.5)

    def test_exit_status_passes_through(self):
        p = subprocess.run([sys.executable, os.path.join(COMMON, "stallguard.py"), "--", "sh", "-c", "exit 7"], capture_output=True, timeout=60)
        self.assertEqual(p.returncode, 7)


if __name__ == "__main__":
    unittest.main()
