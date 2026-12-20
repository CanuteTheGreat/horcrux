import os
from pathlib import Path
import subprocess
import tempfile
import unittest


class GuestIO(unittest.TestCase):
    def test_limits(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            wrapper = (Path(__file__).resolve().parents[1] / "files/ctg-restic").read_text()
            (root / "wrapper").write_text(wrapper.replace("/dev/zvol/rpool/horcrux/guests", tmp).replace("/proc/pressure/io", tmp + "/absent"))
            (root / "paths").write_text("/tmp\n")
            (root / "restic").write_text('#!/bin/sh\necho "$GOMAXPROCS $*"\n')
            (root / "restic").chmod(0o700)
            for configured, expected in [(0, 8192), (2048, 2048), (16384, 8192)]:
                (root / "env").write_text(f"CTG_LIMIT_UPLOAD={configured}\n")
                out = subprocess.check_output(["bash", root / "wrapper", "backup"], text=True,
                    env=dict(PATH=tmp + ":" + os.environ["PATH"], CTG_BACKUP_CONF=tmp,
                             CTG_BACKUP_STATE=tmp))
                self.assertIn("2 backup", out)
                self.assertIn(f"--read-concurrency 1 --limit-upload {expected} ", out)
