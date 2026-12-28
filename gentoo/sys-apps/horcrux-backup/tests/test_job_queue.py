#!/usr/bin/env python3
"""Queue rules of /var/lib/ctg-backup/job.lock for ctg-restic: a backup goes first, prune/check are background work that
yields (horcrux-job-queue, same rules as ctg-job-queue in ctg-ops).  Fake restic, stdlib only.
Run: python3 -m unittest discover -s gentoo/sys-apps/horcrux-backup/tests"""
import os
import subprocess
import tempfile
import unittest
from pathlib import Path

import evt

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
                        'if [ "$1" != backup ] && [ ! -e "$CTG_BACKUP_STATE/slow-done" ]; then touch "$CTG_BACKUP_STATE/slow-done"; exec sleep 600; fi\n'
                        'echo "$1 end" >>"$CTG_BACKUP_STATE/log"\n')
        fake.chmod(0o700)
        self.env = dict(os.environ, PATH=self.tmp + ":" + os.environ["PATH"], CTG_BACKUP_CONF=self.tmp,
                        CTG_BACKUP_STATE=self.tmp, CTG_JOB_QUEUE=str(FILES / "horcrux-job-queue"),
                        CTG_JOBQ_POLL="0.1", CTG_JOBQ_IDLE_POLL="0.1", CTG_JOBQ_SETTLE="0.3")
        self.cmd = ["bash", str(FILES / "ctg-restic")]
        self.log = t / "log"

    def lines(self):
        return self.log.read_text().splitlines() if self.log.exists() else []

    def wait_for(self, pred):
        evt.wait_until(lambda: pred(self.lines()), f"log condition; log={self.lines()}")

    def test_backup_goes_first_and_prune_resumes_afterwards(self):
        with subprocess.Popen(self.cmd + ["prune"], env=self.env) as prune:
            self.wait_for(lambda l: any(x.startswith("forget start") for x in l))
            with subprocess.Popen(self.cmd + ["backup"], env=self.env) as backup:
                # the long prune is stopped for the backup (no assertion on how long that takes)
                self.wait_for(lambda l: "backup end" in l)
                self.assertEqual(backup.wait(timeout=evt.DEADLINE), 0)
            # its next run is the quick one and ends normally
            self.assertEqual(prune.wait(timeout=evt.DEADLINE), 0)
        l = self.lines()
        self.assertEqual([x.split()[0] + " " + x.split()[1] for x in l if x.split()[1] in ("start", "end")],
                         ["forget start", "backup start", "backup end", "forget start", "forget end"], l)
        self.assertTrue((Path(self.tmp) / "last-prune-ok").exists())

    def test_prune_does_not_start_while_a_backup_waits_for_the_lock(self):
        # hold job.lock like a long job, queue a backup behind it, then a check: the backup must run first
        t = Path(self.tmp)
        holder = subprocess.Popen(["flock", "-x", str(t / "job.lock"), "sh", "-c",
                                   f'touch {t}/held; while [ ! -e {t}/release ]; do sleep 0.05; done'])
        evt.wait_until(lambda: (t / "held").exists(), "holder has the lock")
        with subprocess.Popen(self.cmd + ["backup"], env=self.env) as backup:
            evt.wait_until(lambda: evt.lock_waiters(t / "job.lock") == 1, "the backup waits for the lock")
            with subprocess.Popen(self.cmd + ["check"], env=self.env) as check:
                evt.wait_until(lambda: evt.has_descendant(check.pid, "horcrux-job-queue"), "the check is queued")
                (t / "release").touch()
                self.assertEqual(backup.wait(timeout=evt.DEADLINE), 0)
                self.wait_for(lambda l: any(x.startswith("check start") for x in l))
                l = self.lines()
                self.assertLess(l.index("backup end"), next(i for i, x in enumerate(l) if x.startswith("check start")), l)
                check.terminate()
                check.wait(timeout=evt.DEADLINE)
        holder.wait(timeout=evt.DEADLINE)


if __name__ == "__main__":
    unittest.main()
