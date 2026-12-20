import runpy
from pathlib import Path
import subprocess
import tempfile
import time
import unittest

FILES = Path(__file__).resolve().parents[1] / "files"


class Guard(unittest.TestCase):
    def test_hysteresis(self):
        busy = runpy.run_path(str(FILES / "horcrux-io-guard"))["busy"]
        self.assertTrue(busy(False, 21, 0))
        self.assertTrue(busy(False, 6, 5))
        self.assertTrue(busy(True, 10, 3))
        self.assertFalse(busy(False, 10, 3))
        self.assertFalse(busy(True, 7, 1))

    def test_pause_and_recover(self):
        with tempfile.TemporaryDirectory() as tmp:
            psi = Path(tmp) / "io"
            script = Path(tmp) / "guard"
            counters = Path(tmp) / "counters"
            counters.write_text("rchar: 0\nwchar: 0\n")
            script.write_text((FILES / "horcrux-io-guard").read_text().replace("/proc/pressure/io", str(psi)).replace("/proc/self/io", str(counters)).replace("/proc/{child.pid}/io", str(counters)))
            def pressure(value):
                new = psi.with_suffix(".new")
                new.write_text(f"some avg10={value}\nfull avg10=0\n")
                new.replace(psi)
            pressure(0)
            with subprocess.Popen(["python3", script, "sh", "-c", "echo ready; sleep 1; exit 7"],
                                  stdout=subprocess.PIPE) as proc:
                self.assertEqual(proc.stdout.readline(), b"ready\n")
                pressure(50)
                time.sleep(1.3)
                self.assertIsNone(proc.poll())
                pressure(0)
                self.assertEqual(proc.wait(timeout=4), 7)

    def test_prune_waits_for_backup(self):
        import os
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "env").touch()
            (root / "paths").write_text("/tmp\n")
            fake = root / "restic"
            fake.write_text('#!/bin/sh\necho "$1" >>"$CTG_BACKUP_STATE/log"\nsleep 0.5\n')
            fake.chmod(0o700)
            env = dict(os.environ, PATH=tmp + ":" + os.environ["PATH"],
                       CTG_BACKUP_CONF=tmp, CTG_BACKUP_STATE=tmp)
            cmd = ["bash", FILES / "ctg-restic"]
            with subprocess.Popen(cmd + ["backup"], env=env) as first:
                for _ in range(100):
                    if (root / "log").exists():
                        break
                    time.sleep(.01)
                with subprocess.Popen(cmd + ["prune"], env=env) as second:
                    time.sleep(.15)
                    self.assertEqual((root / "log").read_text(), "backup\n")
                    self.assertEqual(first.wait(timeout=3), 0)
                    self.assertEqual(second.wait(timeout=3), 0)
                    self.assertEqual((root / "log").read_text(), "backup\nforget\n")
