"""horcrux-kernel-binpkg-policy: sys-fs/zfs from the lane's binary on a binary-kernel machine, untouched with a source kernel"""
import os, subprocess, tempfile, unittest

HERE = os.path.dirname(os.path.abspath(__file__))
PKG = os.path.dirname(HERE)
SCRIPT = os.path.join(PKG, "files", "horcrux-kernel-binpkg-policy")
MAKE = 'EMERGE_DEFAULT_OPTS="--getbinpkg --usepkg --usepkg-exclude=sys-fs/zfs --usepkg-exclude=sys-fs/zfs-kmod --usepkg-exclude=x11-drivers/nvidia-drivers --jobs=2"\n'
LANE = "[ctg-binhost]\nsync-uri = https://binhost.errant.solutions/amd64/systemd\npriority = 10\n\n"
OTHER = "[ctg-t2]\nsync-uri = https://binhost.errant.solutions/amd64/t2\n\n[gentoo]\nsync-uri = https://distfiles.gentoo.org/releases/amd64/binpackages/23.0/x86-64\n"


class PolicyTests(unittest.TestCase):
    def setUp(self):
        self.t = tempfile.mkdtemp()
        os.makedirs(self.t + "/etc/portage/binrepos.conf")
        os.makedirs(self.t + "/vdb/sys-kernel/gentoo-kernel-bin-6.18.71_p1")
        open(self.t + "/etc/portage/make.conf", "w").write(MAKE)
        open(self.t + "/etc/portage/binrepos.conf/ctg-binhost.conf", "w").write(LANE + OTHER)

    def run_policy(self):
        return subprocess.run(["sh", SCRIPT, self.t + "/etc", self.t + "/vdb"], capture_output=True, text=True, check=True).stdout

    def rd(self, p):
        return open(os.path.join(self.t, p)).read()

    def test_binary_kernel_zfs_comes_from_the_lane(self):
        self.run_policy()
        mk = self.rd("etc/portage/make.conf")
        self.assertNotIn("sys-fs/zfs", mk)
        self.assertIn("--usepkg-exclude=x11-drivers/nvidia-drivers", mk)
        self.assertIn("--jobs=2", mk)
        conf = self.rd("etc/portage/binrepos.conf/ctg-binhost.conf")
        sec = conf.split("[ctg-t2]")[0]
        self.assertIn("getbinpkg-exclude = x11-drivers/nvidia-drivers", sec)
        self.assertNotIn("getbinpkg-exclude", conf.split("[ctg-t2]")[1], "kernel lanes and the official store keep the default")

    def test_idempotent(self):
        self.run_policy()
        first = self.rd("etc/portage/binrepos.conf/ctg-binhost.conf")
        self.run_policy()
        self.assertEqual(first, self.rd("etc/portage/binrepos.conf/ctg-binhost.conf"))

    def test_source_kernel_changes_nothing(self):
        os.makedirs(self.t + "/vdb/sys-kernel/gentoo-kernel-6.18.71")
        self.run_policy()
        self.assertEqual(self.rd("etc/portage/make.conf"), MAKE)
        self.assertEqual(self.rd("etc/portage/binrepos.conf/ctg-binhost.conf"), LANE + OTHER)

    def test_own_setting_stays(self):
        open(self.t + "/etc/portage/binrepos.conf/ctg-binhost.conf", "w").write(LANE.rstrip("\n") + "\ngetbinpkg-exclude = sys-fs/zfs\n\n")
        self.run_policy()
        self.assertEqual(self.rd("etc/portage/binrepos.conf/ctg-binhost.conf").count("getbinpkg-exclude"), 1)

    def test_ebuild_installs_and_runs_it(self):
        eb = [f for f in os.listdir(PKG) if f.endswith(".ebuild")]
        text = open(os.path.join(PKG, eb[0])).read()
        self.assertIn("horcrux-kernel-binpkg-policy", text)
        self.assertIn("usr/libexec/horcrux/horcrux-kernel-binpkg-policy", text)


if __name__ == "__main__":
    unittest.main()
