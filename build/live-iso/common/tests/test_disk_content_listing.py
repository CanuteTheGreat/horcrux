"""installer-qa: the target-disk screen must show a whole-disk file system as existing content, not as 'looks empty'.
QA 2026-12-18 (Patronus P-09): a second disk carrying ext4 labelled PRECIOUS directly on /dev/vdb (no partition table) was listed as
'no partitions - looks empty' and the admin who picked it lost the data."""
import json
import os
import sys
import unittest
from unittest.mock import patch

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.join(HERE, "..", "overlay", "usr", "lib", "live-installer"))
from liveinst import system as S  # noqa: E402

GB = 10**9


def lsblk(*disks):
    return json.dumps({"blockdevices": list(disks)})


def disk(name, size, **kw):
    return dict({"name": name, "path": "/dev/" + name, "model": None, "size": size, "type": "disk", "rm": False, "tran": None, "rota": False,
                 "fstype": None, "label": None, "partlabel": None}, **kw)


class DiskContent(unittest.TestCase):
    def listing(self, *disks):
        with patch.object(S, "sh", lambda *a, **k: (0, lsblk(*disks))), patch.object(S, "live_disk_name", lambda: "sr0"):
            return {d["name"]: d for d in S.list_disks()}

    def test_whole_disk_ext4_is_listed_as_content(self):
        got = self.listing(disk("vda", 20 * GB), disk("vdb", 8 * GB, fstype="ext4", label="PRECIOUS"))
        self.assertEqual(got["vda"]["parts"], [])
        parts = got["vdb"]["parts"]
        self.assertEqual(len(parts), 1)
        self.assertEqual((parts[0]["fstype"], parts[0]["label"], parts[0]["path"]), ("ext4", "PRECIOUS", "/dev/vdb"))

    def test_whole_disk_luks_and_zfs_member_too(self):
        got = self.listing(disk("vdb", 8 * GB, fstype="crypto_LUKS"), disk("vdc", 8 * GB, fstype="zfs_member"))
        self.assertEqual(got["vdb"]["parts"][0]["fstype"], "crypto_LUKS")
        self.assertEqual(got["vdc"]["parts"][0]["fstype"], "zfs_member")

    def test_partitioned_disk_unchanged(self):
        child = {"name": "vdb1", "path": "/dev/vdb1", "size": 8 * GB, "fstype": "xfs", "label": "data", "partlabel": None, "type": "part"}
        got = self.listing(disk("vdb", 8 * GB, children=[child]))
        self.assertEqual([p["path"] for p in got["vdb"]["parts"]], ["/dev/vdb1"])


if __name__ == "__main__":
    unittest.main()
