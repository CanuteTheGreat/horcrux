#!/usr/bin/env python3
"""horcrux-io-guard pauses a backup only for pressure that hurts others: per cgroup and per disk, not host-wide.

Replays RECORDED pressure traces (tests/data/*.jsonl, one JSON object per sample: host PSI, io.pressure + io.stat of the cgroups,
/sys/block counters of the disks) through the real Probe + Governor, plus a few constructed trees:
  azkaban-mirror-verify-20261227  azkaban, 2026-12-27 19:50 PST, 811 s, 5 s cadence, while the gentoo-mirror guest verified its tree on the
                                  USB pool `bulk`: host-wide full avg10 17-53 % the whole time, every router/DNS guest at 0.0-0.2 %.
                                  (The raw samples of the night before were not kept; this is the same stall, recorded live.)
  contention-rw-man-03-20261227   rw-man-03 (NVMe), real contention: a guest-like cgroup (50 reads/s) next to a 3-thread O_DIRECT writer
  contention-heavy-rw-man-03-...  the same with a 10-thread writer and a 250 reads/s guest: the guest is starved (pressure 15-31 %)
Run: python3 -m unittest discover -s gentoo/sys-apps/horcrux-backup/tests"""
import json
import os
import subprocess
import runpy
import tempfile
import time
import unittest
from pathlib import Path

import evt

HERE = Path(__file__).resolve().parent
FILES = HERE.parent / "files"
DATA = HERE / "data"
G = runpy.run_path(str(FILES / "horcrux-io-guard"))


def load(name):
    return [json.loads(l) for l in (DATA / name).read_text().splitlines()]


def conf(**kw):
    cfg = G["load_config"](path="/nonexistent", environ={})
    cfg.update(kw)
    return cfg


class Tree:
    """A fake /sys/fs/cgroup + /sys/block, rewritten for every sample."""

    def __init__(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.cg = Path(self.tmp.name, "cg")
        self.blk = Path(self.tmp.name, "blk")
        self.cg.mkdir()
        self.blk.mkdir()
        self.psi = Path(self.tmp.name, "psi")

    def write(self, rec):
        for k, v in rec["cg"].items():
            d = self.cg / k
            d.mkdir(parents=True, exist_ok=True)
            some, full = v["psi"]
            (d / "io.pressure").write_text(f"some avg10={some} avg60=0.00 avg300=0.00 total=0\nfull avg10={full} avg60=0.00 avg300=0.00 total=0\n")
            (d / "io.stat").write_text("".join(f"{mm} rbytes={b} wbytes=0 rios=0 wios=0 dbytes=0 dios=0\n" for mm, b in v["io"].items()))
        for name, dv in rec["dev"].items():
            d = self.blk / name
            d.mkdir(exist_ok=True)
            (d / "dev").write_text(dv["majmin"] + "\n")
            f = ["0"] * 17
            f[2], f[6], f[8], f[9] = str(dv["rd_sect"]), str(dv["wr_sect"]), str(dv["inflight"]), str(dv["io_ticks"])
            (d / "stat").write_text(" ".join(f) + "\n")
        some, full = rec["host"]
        self.psi.write_text(f"some avg10={some} avg60=0 avg300=0 total=0\nfull avg10={full} avg60=0 avg300=0 total=0\n")


def replay(rows, devices, protect, cfg_over=None, host_wide=False):
    """-> [(t, run, state, reading)] for the real Probe + Governor, fed the recorded samples."""
    cfg = conf(PROTECT=protect, **(cfg_over or {}))
    tree = Tree()
    tree.write(rows[0])
    probe = G["Probe"](cfg, devices, cgroot=tree.cg, sysblock=tree.blk, host_psi=lambda: tuple(G["parse_psi"](tree.psi.read_text())))
    base = G["Baseline"](cfg)
    gov = G["Governor"](cfg, base)
    out, t0 = [], rows[0]["t"]
    for rec in rows:
        tree.write(rec)
        now = rec["t"] - t0
        r = probe.read(now)
        if host_wide:  # what the guard did until 2026-12-27
            r.some, r.full, r.dev_busy = rec["host"][0], rec["host"][1], False
        base.add(now, r.some, r.full)
        run, state, _ = gov.step(now, r.some, r.full, r.dev_busy)
        out.append((now, run, state, r))
    tree.tmp.cleanup()
    return out


def run_fraction(out):
    return sum(1 for o in out if o[1]) / len(out)


def longest_pause(out):
    best, start = 0.0, None
    for t, run, _s, _r in out:
        if run:
            start = None
        else:
            start = t if start is None else start
            best = max(best, t - start)
    return best


class Azkaban(unittest.TestCase):
    """Another guest waits for a slow USB pool: the host looks busy, the guests and the backup's disk are not."""

    rows = load("azkaban-mirror-verify-20261227.jsonl")
    devices = {"259:0"} | {k for r in rows for v in r["cg"].values() for k in v["io"] if k.startswith("230:")}

    def test_the_stall_is_real_host_wide(self):
        self.assertGreaterEqual(min(r["host"][1] for r in self.rows), 15.0)
        self.assertLess(max(v["psi"][1] for r in self.rows for k, v in r["cg"].items() if k.startswith("horcrux-vms/")), 1.0)

    def test_old_host_wide_guard_froze_the_job(self):
        out = replay(self.rows, self.devices, "horcrux-vms/*", host_wide=True)
        self.assertLess(run_fraction(out), 0.2, "the 2026-12-27 behaviour: paused (hard) for the whole stall")

    def test_other_guest_waiting_for_its_own_pool_does_not_pause_the_backup(self):
        out = replay(self.rows, self.devices, "horcrux-vms/*")
        self.assertEqual(run_fraction(out), 1.0, "router/DNS guests are idle, the NVMe is idle: the backup never pauses")
        self.assertTrue(all(o[3].source == "cgroups" for o in out))
        self.assertTrue(all(not o[3].dev_busy for o in out))

    def test_job_on_the_slow_disk_is_paused_by_that_disks_busy_time(self):
        # same data, but the backup runs on the USB pool sda (8:0): now the disk is the contended one
        busy = replay(self.rows, {"8:0"}, "horcrux-vms/*", {"DEV_BUSY": 20.0, "DEV_RELEASE": 10.0})
        self.assertTrue(any(o[3].dev_busy for o in busy), "sda is busy in the trace")
        self.assertLess(run_fraction(busy), 0.9)
        self.assertLessEqual(longest_pause(busy), 30.0 + 5.0, "a slice every 30 s: never stuck")

    def test_the_mirror_guest_counts_when_it_is_protected_and_shares_the_backups_disk(self):
        # a backup of the USB pool (8:0) does share the mirror guest's disk: its pressure is then a real reason to pause
        out = replay(self.rows, {"8:0"}, "horcrux.lxc/gentoo-mirror")
        self.assertLess(run_fraction(out), 0.5)
        # ... but a backup of the NVMe never hears of it, even when the mirror guest is protected: it does I/O on 8:0 mostly
        io = [r["cg"]["horcrux.lxc/gentoo-mirror"]["io"] for r in self.rows]
        self.assertGreater(io[-1]["8:0"] - io[0]["8:0"], 10 * (io[-1].get("259:0", 0) - io[0].get("259:0", 0)))


class RealContention(unittest.TestCase):
    """rw-man-03: a guest-like cgroup is slowed by a writer on the same NVMe. The guard must pause, then resume."""

    def window(self, out, lo, hi):
        return [o for o in out if lo <= o[0] <= hi]

    def test_moderate_contention_pauses_while_the_guest_suffers_and_resumes_after(self):
        rows = load("contention-rw-man-03-20261227.jsonl")
        out = replay(rows, {"259:0"}, "hxrecvictim.slice")
        victim = [(r["t"] - rows[0]["t"], r["cg"]["hxrecvictim.slice"]["psi"][1]) for r in rows]
        hurt = {t for t, f in victim if f >= 5.0}
        self.assertTrue(hurt, "the recorded guest reached full>=5 %")
        paused_hurt = [o for o in out if o[0] in hurt and not o[1]]
        self.assertGreaterEqual(len(paused_hurt), len(hurt) * 0.6, "pauses while the guest is hurt")
        calm = [o for o in self.window(out, 0, 60)]
        self.assertGreaterEqual(run_fraction(calm), 0.9, "runs before the writer starts")
        self.assertTrue(out[-1][1], "and runs again when the writer is gone")

    def test_heavy_contention_hard_pauses_but_still_makes_progress(self):
        rows = load("contention-heavy-rw-man-03-20261227.jsonl")
        out = replay(rows, {"259:0"}, "hxrecvictim.slice")
        hog = self.window(out, 75, 185)
        self.assertLessEqual(run_fraction(hog), 0.12, "guest starved (15-31 %): the job is paused")
        self.assertTrue(any(o[2] == "hard" for o in hog))
        self.assertGreater(run_fraction(hog), 0.0, "never a complete stop: slices")
        self.assertLessEqual(longest_pause(out), 64.0, "HARD_PERIOD 60 s + sampling")

    def test_old_and_new_agree_when_the_contention_is_real(self):
        rows = load("contention-heavy-rw-man-03-20261227.jsonl")
        old = replay(rows, {"259:0"}, "hxrecvictim.slice", host_wide=True)
        new = replay(rows, {"259:0"}, "hxrecvictim.slice")
        a, b = run_fraction(self.window(old, 75, 185)), run_fraction(self.window(new, 75, 185))
        self.assertLessEqual(a, 0.2)
        self.assertLessEqual(b, 0.2)


class Constructed(unittest.TestCase):
    def rec(self, t, guest_full, guest_io, host=(30.0, 30.0), nvme_ticks=0):
        return {"t": float(t), "host": list(host),
                "cg": {"horcrux-vms/router": {"psi": [guest_full, guest_full], "io": {"259:0": guest_io[0], "8:0": guest_io[1]}}},
                "dev": {"nvme0n1": {"majmin": "259:0", "io_ticks": nvme_ticks, "inflight": 0, "rd_sect": 0, "wr_sect": 0},
                        "sda": {"majmin": "8:0", "io_ticks": 0, "inflight": 0, "rd_sect": 0, "wr_sect": 0}}}

    def test_guest_that_waits_for_another_disk_does_not_count(self):
        rows = [self.rec(t, 40.0, (1000, 5_000_000 * t)) for t in range(0, 120, 2)]  # starved, but its bytes go to sda
        out = replay(rows, {"259:0"}, "horcrux-vms/*")
        self.assertGreaterEqual(run_fraction(out[5:]), 0.99, "pressure of a guest on another disk is not our business")

    def test_guest_that_waits_on_the_backups_disk_counts(self):
        rows = [self.rec(t, 40.0, (5_000_000 * t, 0)) for t in range(0, 120, 2)]
        out = replay(rows, {"259:0"}, "horcrux-vms/*")
        self.assertLessEqual(run_fraction(out[5:]), 0.15)
        self.assertEqual(out[10][2], "hard")

    def test_busy_backup_disk_soft_pauses_with_slices_and_resumes_when_free(self):
        rows = [self.rec(t, 0.0, (0, 0), nvme_ticks=int(t * 1000 * (0.97 if t < 100 else 0.05))) for t in range(0, 200)]
        out = replay(rows, {"259:0"}, "horcrux-vms/*")
        busy = [o for o in out if 30 <= o[0] < 100]
        self.assertTrue(all(o[3].dev_busy for o in busy[5:]))
        self.assertTrue(any(o[1] for o in busy), "slices keep it moving")
        self.assertLess(run_fraction(busy), 0.3)
        self.assertTrue(all(o[1] for o in out[-40:]), "the cause ended: it runs again (no sticky pause)")

    def test_ceiling_follows_the_disk(self):
        cfg = conf()
        ctl = G["RateControl"](cfg)
        mib = 1048576.0
        self.assertEqual(ctl.rate, cfg["RATE_MIN_MB"] * mib)
        for _ in range(3):  # held at its ceiling, nobody hurt: grows
            ctl.step(held=True, hurt=False)
        self.assertAlmostEqual(ctl.rate / mib, 8 * 1.15 ** 3, places=3)
        for _ in range(60):
            ctl.step(held=True, hurt=False)
        self.assertEqual(ctl.rate / mib, cfg["RATE_MAX_MB"], "a fast idle disk: up to RATE_MAX")
        ctl.step(held=True, hurt=True)
        self.assertEqual(ctl.rate / mib, cfg["RATE_MAX_MB"] / 2, "a busy disk or a pause halves it")
        for _ in range(20):
            ctl.step(held=False, hurt=True)
        self.assertEqual(ctl.rate / mib, cfg["RATE_MIN_MB"], "never below the floor, never zero")
        ctl.step(held=False, hurt=False)
        self.assertEqual(ctl.rate / mib, cfg["RATE_MIN_MB"], "not held at the ceiling: no growth")
        fixed = G["RateControl"](conf(RATE_MB=3.0))
        fixed.step(held=True, hurt=False)
        self.assertEqual(fixed.rate / mib, 3.0)

    def test_no_protected_cgroups_falls_back_to_host_pressure(self):
        rows = [{"t": float(t), "host": [30.0, 20.0], "cg": {}, "dev": {}} for t in range(0, 100)]
        out = replay(rows, set(), "horcrux-vms/*")
        self.assertEqual(out[10][3].source, "host")
        self.assertLessEqual(run_fraction(out[5:]), 0.15)

    def test_detect_devices_follows_partitions_zfs_pools_and_zvols(self):
        with tempfile.TemporaryDirectory() as tmp:
            t = Path(tmp)
            # /sys/dev/block/8:1 -> .../sda/sda1 (a partition), sda has dev 8:0
            sda = t / "sys/devices/sda"
            (sda / "sda1").mkdir(parents=True)
            (sda / "dev").write_text("8:0\n")
            (sda / "sda1/dev").write_text("8:1\n")
            (sda / "sda1/partition").write_text("1\n")
            (t / "sysdev").mkdir()
            (t / "sysdev/8:1").symlink_to(sda / "sda1")
            self.assertEqual(G["disk_of"]("8:1", str(t / "sysdev")), {"8:0"})
            # a zvol of pool rpool
            (t / "blk/zd0").mkdir(parents=True)
            (t / "blk/zd0/dev").write_text("230:0\n")
            (t / "dev/zvol/rpool/vm").mkdir(parents=True)
            (t / "dev/zvol/rpool/vm/disk0").symlink_to(t / "dev/zd0")
            (t / "dev/zd0").touch()
            self.assertEqual(G["zvols_of"]("rpool", str(t / "dev/zvol"), str(t / "blk")), {"230:0"})


@unittest.skipUnless(os.environ.get("HORCRUX_IO_GUARD_REAL_PROCESS_TESTS") == "1",
                     "real-process lane: wall-clock timing, needs a quiet host (set HORCRUX_IO_GUARD_REAL_PROCESS_TESTS=1); the shared job replays recorded/simulated pressure instead")
class RealProcess(unittest.TestCase):
    """The installed guard as a process, on a fake cgroup tree: pauses a real child for a guest that suffers on the backup's disk."""

    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        t = Path(self.tmp.name)
        self.cg = t / "cg/horcrux-vms/router"
        self.cg.mkdir(parents=True)
        (t / "blk/nvme0n1").mkdir(parents=True)
        (t / "blk/nvme0n1/dev").write_text("259:0\n")
        (t / "blk/nvme0n1/stat").write_text(" ".join(["0"] * 17) + "\n")
        (t / "counters").write_text("rchar: 0\nwchar: 0\n")
        (t / "psi").write_text("some avg10=90.00 avg60=0 avg300=0 total=0\nfull avg10=90.00 avg60=0 avg300=0 total=0\n")  # HOST-wide: high
        self.bytes = 0
        self.guest = (0.0, "259:0")
        self.stop_bumper = False
        import threading
        self.bumper = threading.Thread(target=self._bump)
        self.bumper.start()
        self.env = dict(os.environ, HORCRUX_IO_GUARD_PSI=str(t / "psi"), HORCRUX_IO_GUARD_SELF_IO=str(t / "counters"),
                        HORCRUX_IO_GUARD_CHILD_IO=str(t / "counters"), HORCRUX_IO_GUARD_CONF="/nonexistent",
                        HORCRUX_IO_GUARD_CGROOT=str(t / "cg"), HORCRUX_IO_GUARD_SYSBLOCK=str(t / "blk"),
                        HORCRUX_IO_GUARD_DEVICES="nvme0n1", HORCRUX_IO_GUARD_PROBE="0.05", HORCRUX_IO_GUARD_SAMPLE="0.05",
                        HORCRUX_IO_GUARD_ACTIVITY_WINDOW="30", HORCRUX_IO_GUARD_START_WAIT="0")

    def tearDown(self):
        self.stop_bumper = True
        self.bumper.join()
        self.tmp.cleanup()

    def set_guest(self, full, io_on="259:0"):
        self.guest = (full, io_on)

    def _bump(self):
        import time
        while not self.stop_bumper:  # a guest that does I/O: its byte counters move between any two probes
            full, io_on = self.guest
            self.bytes += 1_000_000
            (self.cg / "io.pressure").write_text(f"some avg10={full} avg60=0 avg300=0 total=0\nfull avg10={full} avg60=0 avg300=0 total=0\n")
            (self.cg / "io.stat").write_text(f"{io_on} rbytes={self.bytes} wbytes=0 rios=0 wios=0\n")
            time.sleep(0.01)

    def start(self):
        """The job waits for a `go` file (nothing in the test depends on how long anything takes)."""
        self.go = Path(self.tmp.name) / "go"
        script = f"echo ready; while [ ! -e {self.go} ]; do sleep 0.05; done; exit 7"
        return subprocess.Popen(["python3", str(FILES / "horcrux-io-guard"), "sh", "-c", script], env=self.env, stdout=subprocess.PIPE)

    def never_stopped_in(self, proc, rounds, **guest):
        # rounds of fresh guest data (counted, not timed): the guard must never stop the job
        for _ in range(rounds):
            self.set_guest(**guest)
            self.assertNotEqual(evt.child_state(proc.pid), "T")
            time.sleep(0.02)

    def test_busy_host_but_idle_guests_does_not_pause(self):
        with self.start() as proc:
            self.assertEqual(proc.stdout.readline(), b"ready\n")
            self.never_stopped_in(proc, 30, full=0.0)  # host-wide 90 % pressure, guests idle: the job just runs
            self.go.touch()
            self.assertEqual(proc.wait(timeout=evt.DEADLINE), 7)

    def test_guest_starving_on_the_backups_disk_pauses_then_resumes(self):
        self.set_guest(40.0)
        with self.start() as proc:
            self.assertEqual(proc.stdout.readline(), b"ready\n")
            # the guest keeps suffering and keeps doing I/O: the guard stops the job
            evt.wait_until(lambda: evt.child_state(proc.pid) == "T", "paused while the guest suffers",
                           each=lambda: self.set_guest(40.0))
            self.assertIsNone(proc.poll())
            # the cause ends: the job runs again (it can only finish once it does)
            self.go.touch()
            evt.wait_until(lambda: proc.poll() is not None, "resumed when the cause ended",
                           each=lambda: self.set_guest(0.0))
            self.assertEqual(proc.wait(timeout=evt.DEADLINE), 7)

    def test_guest_starving_on_another_disk_does_not_pause(self):
        with self.start() as proc:
            self.assertEqual(proc.stdout.readline(), b"ready\n")
            self.never_stopped_in(proc, 30, full=60.0, io_on="8:0")
            self.go.touch()
            self.assertEqual(proc.wait(timeout=evt.DEADLINE), 7)


if __name__ == "__main__":
    unittest.main()
