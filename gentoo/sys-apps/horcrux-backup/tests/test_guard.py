import os
import runpy
from pathlib import Path
import subprocess
import tempfile
import time
import unittest

import evt

FILES = Path(__file__).resolve().parents[1] / "files"


def guard():
    return runpy.run_path(str(FILES / "horcrux-io-guard"))


class Sim:
    """Governor + fake pressure source on a simulated clock (1 s ticks)."""

    def __init__(self, baseline_full=3.7, **conf):
        g = guard()
        self.cfg = g["load_config"](path="/nonexistent", environ={})
        self.cfg.update(conf)
        self.base = g["Baseline"](self.cfg)
        self.gov = g["Governor"](self.cfg, self.base)
        self.now = 0.0
        self.some, self.full = 5.0, baseline_full
        self.runs = []
        for _ in range(120):  # two minutes of idle history
            self.tick()

    def tick(self):
        self.base.add(self.now, self.some, self.full)
        out = self.gov.step(self.now, self.some, self.full)
        self.runs.append(out[0])
        self.now += 1.0
        return out

    def hold(self, secs, some=None, full=None):
        if some is not None:
            self.some = some
        if full is not None:
            self.full = full
        return [self.tick() for _ in range(int(secs))]


class Guard(unittest.TestCase):
    def test_idle_baseline_runs(self):
        sim = Sim(3.7)
        out = sim.hold(300)
        self.assertTrue(all(o[0] for o in out), "idle full avg10 3.7 must never pause the job")

    def test_idle_baseline_above_old_resume_limit_after_pause(self):
        # the production bug: paused once, idle full 3.7 > old resume limit 2
        sim = Sim(3.7)
        sim.hold(20, some=30, full=12)
        self.assertFalse(sim.tick()[0])
        sim.hold(1, some=5, full=3.7)
        out = sim.hold(40)
        self.assertTrue(out[-1][0], "job must run again at idle baseline 3.7")

    def test_real_spike_pauses_and_recovers_within_30s(self):
        sim = Sim(3.7)
        out = sim.hold(5, some=40, full=15)
        self.assertFalse(any(o[0] for o in out))
        self.assertEqual(out[-1][1], "hard")
        out = sim.hold(1, some=25, full=6)  # not yet below the hard release
        self.assertFalse(out[-1][0])
        out = sim.hold(30, some=5, full=3.7)  # spike over
        first = next(i for i, o in enumerate(out) if o[0])
        self.assertLess(first, 30)
        self.assertTrue(out[-1][0])

    def test_full_starvation_pauses(self):
        sim = Sim(0.5)
        self.assertEqual(sim.hold(1, some=8, full=6)[-1][:2], (False, "soft"))
        self.assertEqual(sim.hold(1, some=8, full=11)[-1][:2], (False, "hard"))

    def test_hard_pause_gets_rare_short_slices_never_endless(self):
        sim = Sim(3.7)
        out = sim.hold(600, some=45, full=12)  # ten minutes of real starvation
        self.assertFalse(any(o[0] for o in out[:50]), "no slice in the first minute: protection first")
        ran = sum(o[0] for o in out)
        self.assertGreaterEqual(ran, 9 * 3, "but a 3 s slice every 60 s: a job never stands still for good")
        self.assertLess(ran, 600 * 0.08)
        gaps, gap = [], 0
        for o in out:
            gap = 0 if o[0] else gap + 1
            gaps.append(gap)
        self.assertLessEqual(max(gaps), 61)

    def test_soft_pause_still_gets_duty_slices(self):
        sim = Sim(0.5)
        out = sim.hold(300, some=10, full=7)  # elevated but not truly high
        ran = sum(o[0] for o in out)
        self.assertEqual(out[0][:2], (False, "soft"))
        self.assertGreaterEqual(ran, 8 * 5, "at least one 5 s slice per 30 s")
        self.assertLess(ran, 300 * 0.3, "but the duty cycle stays small")

    def test_slice_aborts_when_pressure_turns_hard(self):
        sim = Sim(0.5)
        sim.hold(40, some=10, full=7)
        sim.gov.next_slice = sim.now
        self.assertTrue(sim.tick()[0])
        self.assertFalse(sim.hold(1, some=30, full=7)[-1][0])

    def test_baseline_pins_thresholds(self):
        sim = Sim(3.7)
        self.assertAlmostEqual(sim.gov.limits()[0], 3.7)
        self.assertGreater(sim.gov.limits()[1], 5.0)  # pause above old fixed 5
        pinned = Sim(9.0, BASELINE_FULL=1.0)
        self.assertAlmostEqual(pinned.gov.limits()[0], 1.0)

    def test_baseline_cannot_disarm_protection(self):
        sim = Sim(9.0)  # a host "always" at 9 still pauses at the hard limit
        self.assertLessEqual(sim.gov.limits()[1], 8.0)
        self.assertFalse(sim.hold(1, some=5, full=10.5)[-1][0])

    def test_log_rate_limit(self):
        out = []
        t = [0.0]
        log = guard()["Logger"](60.0, emit=out.append, clock=lambda: t[0])
        self.assertTrue(log.event("pause-soft", "a"))
        t[0] = 10
        self.assertFalse(log.event("pause-soft", "b"))
        self.assertTrue(log.event("resume", "c"))  # other kind is independent
        t[0] = 61
        self.assertTrue(log.event("pause-soft", "d"))
        self.assertEqual(out, ["a", "c", "d [1 similar suppressed]"])

    def test_conf_file_and_env(self):
        with tempfile.TemporaryDirectory() as tmp:
            conf = Path(tmp) / "c"
            conf.write_text('IO_GUARD_FULL_PAUSE="6"\n#IO_GUARD_DUTY_SLICE=99\nIO_GUARD_DUTY_PERIOD=45\n')
            cfg = guard()["load_config"](path=str(conf), environ={"HORCRUX_IO_GUARD_DUTY_PERIOD": "20"})
            self.assertEqual(cfg["FULL_PAUSE"], 6.0)
            self.assertEqual(cfg["DUTY_SLICE"], 5.0)
            self.assertEqual(cfg["DUTY_PERIOD"], 20.0)

    def run_guard(self, tmp, child, steps):
        psi = Path(tmp) / "io"
        counters = Path(tmp) / "counters"
        counters.write_text("rchar: 0\nwchar: 0\n")
        env = dict(os.environ, HORCRUX_IO_GUARD_PSI=str(psi), HORCRUX_IO_GUARD_SELF_IO=str(counters),
                   HORCRUX_IO_GUARD_CHILD_IO=str(counters), HORCRUX_IO_GUARD_CONF="/nonexistent",
                   HORCRUX_IO_GUARD_DUTY_PERIOD="1", HORCRUX_IO_GUARD_DUTY_SLICE="0.3",
                   HORCRUX_IO_GUARD_SAMPLE="0.05", HORCRUX_IO_GUARD_PROBE="0.05",
                   HORCRUX_IO_GUARD_CGROOT="/nonexistent", HORCRUX_IO_GUARD_SYSBLOCK="/nonexistent")

        def pressure(some, full):
            new = psi.with_suffix(".new")
            new.write_text(f"some avg10={some}\nfull avg10={full}\n")
            new.replace(psi)
        pressure(*steps[0])
        return pressure, subprocess.Popen(["python3", FILES / "horcrux-io-guard", *child],
                                          stdout=subprocess.PIPE, env=env)

    def waiting_child(self, tmp):
        return ["sh", "-c", f"echo ready; while [ ! -e {tmp}/go ]; do sleep 0.05; done; exit 7"]

    def test_process_idle_baseline_job_finishes(self):
        with tempfile.TemporaryDirectory() as tmp:
            pressure, proc = self.run_guard(tmp, self.waiting_child(tmp), [(5, 3.7)])
            with proc:
                self.assertEqual(proc.stdout.readline(), b"ready\n")
                (Path(tmp) / "go").touch()
                self.assertEqual(proc.wait(timeout=evt.DEADLINE), 7)

    def test_process_pause_and_recover(self):
        with tempfile.TemporaryDirectory() as tmp:
            pressure, proc = self.run_guard(tmp, self.waiting_child(tmp), [(0, 0)])
            with proc:
                self.assertEqual(proc.stdout.readline(), b"ready\n")
                pressure(50, 12)
                evt.wait_until(lambda: evt.child_state(proc.pid) == "T", "the guard stops the job under pressure")
                self.assertIsNone(proc.poll())
                pressure(5, 3.7)
                (Path(tmp) / "go").touch()  # can only finish once the guard let it run again
                self.assertEqual(proc.wait(timeout=evt.DEADLINE), 7)

    def test_prune_waits_for_backup(self):
        import os
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "env").touch()
            (root / "paths").write_text("/tmp\n")
            fake = root / "restic"
            # every call logs start, the backup then holds until released
            fake.write_text('#!/bin/sh\necho "$1 start" >>"$CTG_BACKUP_STATE/log"\n'
                            'if [ "$1" = backup ]; then while [ ! -e "$CTG_BACKUP_STATE/release" ]; do sleep 0.05; done; fi\n'
                            'echo "$1 end" >>"$CTG_BACKUP_STATE/log"\n')
            fake.chmod(0o700)
            env = dict(os.environ, PATH=tmp + ":" + os.environ["PATH"],
                       CTG_BACKUP_CONF=tmp, CTG_BACKUP_STATE=tmp, CTG_JOB_QUEUE=str(FILES / "horcrux-job-queue"),
                       CTG_JOBQ_POLL="0.1", CTG_JOBQ_IDLE_POLL="0.1", CTG_JOBQ_SETTLE="0.3")
            cmd = ["bash", FILES / "ctg-restic"]
            with subprocess.Popen(cmd + ["backup"], env=env) as first:
                evt.wait_until(lambda: (root / "log").exists(), "the backup runs")
                with subprocess.Popen(cmd + ["prune"], env=env) as second:
                    evt.wait_until(lambda: evt.has_descendant(second.pid, "horcrux-job-queue"), "the prune is queued")
                    self.assertEqual((root / "log").read_text(), "backup start\n")
                    (root / "release").touch()
                    self.assertEqual(first.wait(timeout=evt.DEADLINE), 0)
                    self.assertEqual(second.wait(timeout=evt.DEADLINE), 0)
                    self.assertEqual((root / "log").read_text(), "backup start\nbackup end\nforget start\nforget end\n")
