#!/usr/bin/env python3
"""Queue rules of /var/lib/ctg-backup/job.lock for ctg-restic: a backup goes first, prune/check are background work that
yields (horcrux-job-queue, same rules as ctg-job-queue in ctg-ops).  Fake restic, stdlib only.
Run: python3 -m unittest discover -s gentoo/sys-apps/horcrux-backup/tests"""
import os
import subprocess
import tempfile
import time
import unittest
from pathlib import Path

FILES = Path(__file__).resolve().parents[1] / "files"


class Queue(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.mkdtemp()
        t = Path(self.tmp)
        (t / "env").write_text("RESTIC_REPOSITORY=x\n")
        (t / "paths").write_text("/tmp\n")
        fake = t / "restic"
        # the first `forget`/`check` runs for a long time (a real prune), every other call is quick
        fake.write_text('#!/bin/sh\necho "$1 start $$" >>"$CTG_BACKUP_STATE/log"\n'
                        'if [ "$1" != backup ] && [ ! -e "$CTG_BACKUP_STATE/slow-done" ]; then touch "$CTG_BACKUP_STATE/slow-done"; sleep 60; fi\n'
                        'sleep 0.3\necho "$1 end" >>"$CTG_BACKUP_STATE/log"\n')
        fake.chmod(0o700)
        self.env = dict(os.environ, PATH=self.tmp + ":" + os.environ["PATH"], CTG_BACKUP_CONF=self.tmp,
                        CTG_BACKUP_STATE=self.tmp, CTG_JOB_QUEUE=str(FILES / "horcrux-job-queue"),
                        CTG_JOBQ_POLL="0.1", CTG_JOBQ_IDLE_POLL="0.1", CTG_JOBQ_SETTLE="0.3")
        self.cmd = ["bash", str(FILES / "ctg-restic")]
        self.log = t / "log"

    def lines(self):
        return self.log.read_text().splitlines() if self.log.exists() else []

    def wait_for(self, pred, secs=10):
        end = time.time() + secs
        while time.time() < end:
            if pred(self.lines()):
                return True
            time.sleep(0.05)
        return False

    def test_backup_goes_first_and_prune_resumes_afterwards(self):
        with subprocess.Popen(self.cmd + ["prune"], env=self.env) as prune:
            self.assertTrue(self.wait_for(lambda l: any(x.startswith("forget start") for x in l)), "prune started")
            t0 = time.time()
            with subprocess.Popen(self.cmd + ["backup"], env=self.env) as backup:
                self.assertTrue(self.wait_for(lambda l: "backup end" in l, 8), f"backup did not run: {self.lines()}")
                self.assertLess(time.time() - t0, 6, "the backup waited for the prune")
                self.assertEqual(backup.wait(timeout=5), 0)
            # the long prune was stopped for the backup; its next run is the quick one and ends normally
            self.assertEqual(prune.wait(timeout=20), 0)
        l = self.lines()
        self.assertEqual([x.split()[0] + " " + x.split()[1] for x in l if x.split()[1] in ("start", "end")],
                         ["forget start", "backup start", "backup end", "forget start", "forget end"], l)
        self.assertTrue((Path(self.tmp) / "last-prune-ok").exists())

    def test_prune_does_not_start_while_a_backup_waits_for_the_lock(self):
        # hold job.lock like a long job, queue a backup behind it, then a prune: the backup must run first
        holder = subprocess.Popen(["flock", "-x", str(Path(self.tmp) / "job.lock"), "sleep", "1.5"])
        time.sleep(0.3)
        with subprocess.Popen(self.cmd + ["backup"], env=self.env) as backup:
            time.sleep(0.3)
            with subprocess.Popen(self.cmd + ["check"], env=self.env) as check:
                self.assertEqual(backup.wait(timeout=10), 0)
                self.assertTrue(self.wait_for(lambda l: any(x.startswith("check start") for x in l)))
                l = self.lines()
                self.assertLess(l.index("backup end"), next(i for i, x in enumerate(l) if x.startswith("check start")), l)
                check.terminate()
                check.wait(timeout=10)
        holder.wait()


if __name__ == "__main__":
    unittest.main()
