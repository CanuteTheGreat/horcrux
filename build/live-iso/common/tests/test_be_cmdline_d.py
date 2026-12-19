"""horcrux-be: kernel words dropped into /etc/horcrux/cmdline.d/*.cmdline by other packages (the Occlumency role's strict IOMMU line) are
appended to the boot entries' command line; only the real be.conf reads the directory."""
import os
import sys
import tempfile
import unittest

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import test_be_boot_space as T  # noqa: E402

BE = T.BE


class CmdlineD(unittest.TestCase):
    def setUp(self):
        self.d = tempfile.mkdtemp()

    def put(self, name, text):
        with open(os.path.join(self.d, name), "w") as f:
            f.write(text)

    def conf_file(self, text):
        p = os.path.join(self.d, "be.conf")
        with open(p, "w") as f:
            f.write(text)
        return p

    def test_dropins_are_appended_in_name_order_without_duplicates(self):
        dd = os.path.join(self.d, "c.d")
        os.mkdir(dd)
        open(os.path.join(dd, "90-b.cmdline"), "w").write("iommu.strict=1 # comment\nintel_iommu=on\n")
        open(os.path.join(dd, "10-a.cmdline"), "w").write("quiet\n")
        open(os.path.join(dd, "ignored.txt"), "w").write("nope\n")
        c = BE.conf(self.conf_file('CMDLINE="quiet loglevel=3"\n'), cmdline_d=dd)
        self.assertEqual(c["CMDLINE"], "quiet loglevel=3 iommu.strict=1 intel_iommu=on")

    def test_default_conf_path_for_tests_does_not_read_the_host_directory(self):
        self.assertEqual(BE.conf("/nonexistent")["CMDLINE"], "")

    def test_missing_directory_is_nothing(self):
        self.assertEqual(BE.cmdline_dropins("/nonexistent/x"), [])

    def test_dropin_words_reach_the_grub_entry(self):
        c = BE.conf("/nonexistent")
        c["CMDLINE"] = "quiet iommu.strict=1"
        text = BE.render_grub(["horcrux"], "horcrux", "rpool", "1111-2222", BE.watchdog_cmdline(c["CMDLINE"], 0), kernels={"horcrux": "6.18.1"})
        self.assertIn("iommu.strict=1", text)


if __name__ == "__main__":
    unittest.main()
