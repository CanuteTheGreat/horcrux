"""Verify the packaged defaults and host-specific restic exclusion files."""
import os
from pathlib import Path
import subprocess
import tempfile
import unittest

FILES = Path(__file__).resolve().parents[1] / "files"


class Excludes(unittest.TestCase):
    def test_steam_defaults(self):
        patterns = (FILES / "excludes").read_text().splitlines()
        for name in ("steamapps", "steamrt64"):
            self.assertIn(f"/home/*/.local/share/Steam/{name}", patterns)

    def test_local_files_supplement_defaults(self):
        with tempfile.TemporaryDirectory() as tmp:
            conf = Path(tmp)
            (conf / "env").touch()
            (conf / "paths").write_text("/home\n")
            defaults = conf / "excludes"
            defaults.symlink_to(FILES / "excludes")
            restic = conf / "restic"
            restic.write_text('#!/bin/bash\nprintf "%s\\n" "$@" > "$CTG_BACKUP_CONF/args"\n')
            restic.chmod(0o755)
            env = dict(os.environ, CTG_BACKUP_CONF=tmp, CTG_BACKUP_STATE=tmp,
                       PATH=tmp + os.pathsep + os.environ["PATH"])

            def exclude_files():
                subprocess.run(["bash", FILES / "ctg-restic", "backup"], env=env, check=True)
                args = (conf / "args").read_text().splitlines()
                return [Path(args[i + 1]) for i, arg in enumerate(args) if arg == "--exclude-file"]

            self.assertEqual(exclude_files(), [defaults])
            local = conf / "excludes.d"
            local.mkdir()
            (local / ".keep").touch()
            (local / "nested").mkdir()
            self.assertEqual(exclude_files(), [defaults])
            first, second = local / "games list", local / "work"
            first.write_text("/games\n")
            second.write_text("/work\n")
            self.assertEqual(exclude_files(), [defaults, first, second])
            defaults.unlink()
            self.assertEqual(exclude_files(), [first, second])
