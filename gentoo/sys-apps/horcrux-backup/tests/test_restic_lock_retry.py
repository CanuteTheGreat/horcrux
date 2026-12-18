#!/usr/bin/env python3
"""ctg-restic backup retries a transient repository locks/ error (CTG_LOCK_RETRIES x CTG_LOCK_RETRY_WAIT) and nothing else.
Fake restic, stdlib only.  Run: python3 -m unittest discover -s gentoo/sys-apps/horcrux-backup/tests"""
import os, subprocess, tempfile, unittest

WRAP = os.path.join(os.path.dirname(__file__), "..", "files", "ctg-restic")


def mk(path, body):
    open(path, "w").write(body); os.chmod(path, 0o755)


class Backup(unittest.TestCase):
    def run_backup(self, fail_times, err, retries=None):
        d = tempfile.mkdtemp()
        for x in ("bin", "conf", "state"):
            os.makedirs(f"{d}/{x}")
        open(f"{d}/conf/env", "w").write("RESTIC_REPOSITORY=x\n"); open(f"{d}/conf/paths", "w").write("/tmp\n")
        mk(f"{d}/bin/restic", f'#!/bin/bash\necho "$1" >> "$FAKE_LOG"\nn=$(wc -l < "$FAKE_LOG")\n'
           f'if [ "$n" -le {fail_times} ]; then echo "{err}" >&2; exit 1; fi\nexit 0\n')
        env = dict(os.environ, PATH=f"{d}/bin:" + os.environ["PATH"], CTG_BACKUP_CONF=f"{d}/conf", CTG_BACKUP_STATE=f"{d}/state",
                   FAKE_LOG=f"{d}/log", CTG_LOCK_RETRY_WAIT="0")
        if retries is not None:
            env["CTG_LOCK_RETRIES"] = str(retries)
        p = subprocess.run(["bash", WRAP, "backup"], env=env, capture_output=True, text=True)
        return p, len(open(f"{d}/log").read().splitlines()), os.path.exists(f"{d}/state/last-backup-ok")

    def test_permission_denied_on_locks_is_retried(self):
        p, runs, ok = self.run_backup(2, "unable to create lock in backend: open /repo/locks/abc: permission denied")
        self.assertEqual(p.returncode, 0, p.stderr); self.assertEqual(runs, 3); self.assertTrue(ok)

    def test_retries_are_bounded(self):
        p, runs, ok = self.run_backup(99, "unable to create lock in backend: open /repo/locks/abc: permission denied", retries=2)
        self.assertEqual(p.returncode, 1); self.assertEqual(runs, 3); self.assertFalse(ok)

    def test_other_errors_are_not_retried(self):
        p, runs, ok = self.run_backup(5, "Fatal: wrong password")
        self.assertEqual(p.returncode, 1); self.assertEqual(runs, 1); self.assertFalse(ok)

    def test_no_b2_references_shipped(self):
        d = os.path.join(os.path.dirname(__file__), "..")
        for root, _, fs in os.walk(d):
            if "tests" in root.split(os.sep):
                continue
            for f in fs:
                self.assertNotRegex(open(os.path.join(root, f)).read().lower(), r"backblaze|\bb2\b", f)


if __name__ == "__main__":
    unittest.main()
