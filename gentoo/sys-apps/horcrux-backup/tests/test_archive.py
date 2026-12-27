import hashlib
import io
import json
from pathlib import Path
import runpy
import tarfile
import tempfile
import unittest

tool = runpy.run_path(str(Path(__file__).parents[1] / "files/horcrux-archive"))


class ArchiveTest(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.archive = self.root / "backup.tar.gz"
        self.target = self.root / "disk"

    def write(self, data=b"ok", name="disk-0.qcow2"):
        manifest = {"format_version": 1, "files": [
            {"kind": "disk", "name": name, "size": 2, "sha256": hashlib.sha256(b"ok").hexdigest()}
        ]}
        with tarfile.open(self.archive, "w:gz") as tar:
            for path, buf in [("horcrux-backup.json", json.dumps(manifest).encode()), (name, data)]:
                item = tarfile.TarInfo(path)
                item.size = len(buf)
                tar.addfile(item, io.BytesIO(buf))

    def test_restore_no_clobber(self):
        self.write()
        tool["disk"](self.archive, self.target, 0)
        self.assertEqual(self.target.read_bytes(), b"ok")
        self.target.write_bytes(b"keep")
        with self.assertRaises(FileExistsError):
            tool["disk"](self.archive, self.target, 0)
        self.assertEqual(self.target.read_bytes(), b"keep")

    def test_filter_and_no_merge(self):
        self.write()
        restore = tool["restore"]
        with self.assertRaises(ValueError):
            restore(self.archive, self.target, ["*.json"], False)
        self.assertFalse(self.target.exists())
        restore(self.archive, self.target, ["missing", "disk-*"], False)
        self.assertEqual((self.target / "disk-0.qcow2").read_bytes(), b"ok")
        with self.assertRaises(FileExistsError):
            restore(self.archive, self.target, None, False)

    def test_fail_closed(self):
        for data, name in [(b"no", "disk-0.qcow2"), (b"ok", "../disk"), (b"ok", "disk-1.qcow2")]:
            self.write(data, name)
            with self.assertRaises(ValueError):
                tool["disk"](self.archive, self.target, 0)
            self.assertEqual(list(self.root.iterdir()), [self.archive])


if __name__ == "__main__":
    unittest.main()
