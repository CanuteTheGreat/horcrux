"""The SBOM published next to each ISO carries the image's own build date (ISO 9660 volume creation date) and the commit:
the download pages read both from it (site/gating.py image_info)."""
import datetime
import os
import sys
import tempfile
import unittest

sys.path.insert(0, os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))
import sbom


def fake_iso(created: bytes, tz: int = 0, magic=b"CD001"):
    d = bytearray(17 * 2048)
    pvd = 16 * 2048
    d[pvd] = 1
    d[pvd + 1:pvd + 6] = magic
    d[pvd + 813:pvd + 829] = created
    d[pvd + 829] = tz & 0xFF
    f = tempfile.NamedTemporaryFile(suffix=".iso", delete=False)
    f.write(d)
    f.close()
    return f.name


class IsoBuildTime(unittest.TestCase):
    def check(self, iso, want):
        try:
            self.assertEqual(sbom.iso_build_time(iso), want)
        finally:
            os.unlink(iso)

    def test_utc(self):
        self.check(fake_iso(b"2026122318411000"), datetime.datetime(2026, 12, 23, 18, 41, 10, tzinfo=datetime.timezone.utc))

    def test_offset_is_applied(self):
        # xorriso writes local time + offset in 15 min units: -32 = UTC-8 (PST)
        self.check(fake_iso(b"2026122310411000", tz=-32), datetime.datetime(2026, 12, 23, 18, 41, 10, tzinfo=datetime.timezone.utc))

    def test_not_an_iso(self):
        self.check(fake_iso(b"2026122318411000", magic=b"XXXXX"), None)

    def test_unset_date(self):
        self.check(fake_iso(b"0000000000000000"), None)

    def test_missing_file(self):
        self.assertIsNone(sbom.iso_build_time("/nonexistent/x.iso"))

    def test_document_carries_date_and_commit(self):
        built = datetime.datetime(2026, 12, 23, 18, 41, 10, tzinfo=datetime.timezone.utc)
        with tempfile.TemporaryDirectory() as root:
            os.makedirs(os.path.join(root, "var/db/pkg"))
            bom = sbom.build(root, "", None, "x-daily-x86_64", "0123456789abcdef0123456789abcdef01234567", "horcrux", "ab" * 32, built=built)
        props = {p["name"]: p["value"] for p in bom["metadata"]["properties"]}
        self.assertEqual(props["image:built"], "2026-12-23T18:41:10Z")
        self.assertEqual(props["image:commit"], "0123456789abcdef0123456789abcdef01234567")
        # the first two properties keep their positions (main() reads them by index)
        self.assertEqual(bom["metadata"]["properties"][0]["name"], "portage:packages")
        self.assertEqual(bom["metadata"]["properties"][1]["name"], "cargo:packages")


if __name__ == "__main__":
    unittest.main()
