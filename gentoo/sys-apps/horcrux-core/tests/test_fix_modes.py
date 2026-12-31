"""horcrux-fix-modes (horcrux-core pkg_postinst): installed systems lose the group write bit the image build left on /etc, /usr and packaged paths.

Unprivileged: the tests build a fake root with a vdb, and the script's notion of "root:root" is the test user's own uid:gid.
"""
import importlib.machinery
import importlib.util
import os
import re
import shutil
import stat
import tempfile
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
CORE = os.path.abspath(os.path.join(HERE, ".."))
SCRIPT = os.path.join(CORE, "files", "horcrux-fix-modes")

_l = importlib.machinery.SourceFileLoader("horcrux_fix_modes", SCRIPT)
_s = importlib.util.spec_from_loader("horcrux_fix_modes", _l)
fm = importlib.util.module_from_spec(_s)
_l.exec_module(fm)
fm.OWNER = (os.getuid(), os.getgid())


def mode(p):
    return stat.S_IMODE(os.lstat(p).st_mode)


class FixModes(unittest.TestCase):
    def setUp(self):
        self.r = tempfile.mkdtemp()
        self.addCleanup(shutil.rmtree, self.r, True)

    def mk(self, rel, m, d=False, content="x\n"):
        p = os.path.join(self.r, rel)
        if d:
            os.makedirs(p, exist_ok=True)
        else:
            os.makedirs(os.path.dirname(p), exist_ok=True)
            with open(p, "w") as f:
                f.write(content)
        os.chmod(p, m)
        return p

    def pkg(self, *entries):
        os.makedirs(os.path.join(self.r, "var/db/pkg/sys-apps/foo-1"), exist_ok=True)
        with open(os.path.join(self.r, "var/db/pkg/sys-apps/foo-1/CONTENTS"), "w") as f:
            for e in entries:
                f.write(e + "\n")

    def layout(self):
        os.chmod(self.r, 0o775)
        for d in ("etc", "etc/ssh", "usr", "usr/bin", "etc/conf.d", "etc/mine", "root"):
            self.mk(d, 0o775, d=True)
        self.mk("etc/conf.d/zram-swap", 0o664)
        self.mk("etc/init.d/live-serial", 0o775)
        self.mk("usr/bin/tool", 0o775)
        self.mk("etc/mine/own.conf", 0o664)
        self.pkg("dir /etc", "dir /etc/conf.d", "dir /etc/init.d", "dir /usr/bin", "obj /usr/bin/tool abc 1", "obj /etc/conf.d/zram-swap abc 1")

    def run_fm(self, *a):
        return fm.main(["--root", self.r, *a])

    def test_check_is_red_and_changes_nothing(self):
        self.layout()
        self.assertEqual(self.run_fm("--check"), 1)
        self.assertEqual(mode(os.path.join(self.r, "etc")), 0o775)

    def test_login_directories_and_packaged_paths_are_repaired(self):
        self.layout()
        self.assertEqual(self.run_fm(), 0)
        for rel in ("", "etc", "etc/ssh", "usr"):
            self.assertEqual(mode(os.path.join(self.r, rel)), 0o755, rel)
        self.assertEqual(mode(os.path.join(self.r, "usr/bin")), 0o755)
        self.assertEqual(mode(os.path.join(self.r, "etc/conf.d")), 0o755)
        self.assertEqual(mode(os.path.join(self.r, "usr/bin/tool")), 0o755)
        self.assertEqual(mode(os.path.join(self.r, "etc/conf.d/zram-swap")), 0o644)
        self.assertEqual(mode(os.path.join(self.r, "root")), 0o700)
        self.assertEqual(self.run_fm("--check"), 0)

    def test_unpackaged_paths_are_never_touched(self):
        self.layout()
        self.run_fm()
        self.assertEqual(mode(os.path.join(self.r, "etc/mine")), 0o775)
        self.assertEqual(mode(os.path.join(self.r, "etc/mine/own.conf")), 0o664)
        self.assertEqual(mode(os.path.join(self.r, "etc/init.d/live-serial")), 0o775, "not in any package: reported, not changed")

    def test_only_when_wrong_and_only_the_write_bit(self):
        self.mk("etc", 0o750, d=True)
        self.mk("usr", 0o755, d=True)
        os.chmod(self.r, 0o755)
        self.mk("usr/bin/a", 0o4755)
        self.mk("usr/bin/b", 0o640)
        self.mk("usr/lib/sg", 0o2775, d=True)
        self.pkg("obj /usr/bin/a x 1", "obj /usr/bin/b x 1", "dir /usr/lib/sg")
        self.assertEqual(self.run_fm("--check"), 0)
        self.run_fm()
        self.assertEqual(mode(os.path.join(self.r, "etc")), 0o750)
        self.assertEqual(mode(os.path.join(self.r, "usr/bin/a")), 0o4755)
        self.assertEqual(mode(os.path.join(self.r, "usr/bin/b")), 0o640)
        self.assertEqual(mode(os.path.join(self.r, "usr/lib/sg")), 0o2775)

    def test_group_write_removal_keeps_other_bits_of_the_login_dirs(self):
        os.chmod(self.r, 0o755)
        self.mk("etc", 0o770, d=True)
        self.mk("usr", 0o755, d=True)
        self.run_fm()
        self.assertEqual(mode(os.path.join(self.r, "etc")), 0o750)

    def test_modes_keep_list_protects_packaged_paths_only(self):
        self.layout()
        self.mk("etc/horcrux/modes-keep", 0o644, content="# owner's choice\n/etc/conf.d/\n/usr/bin\n/etc\n")
        self.run_fm()
        self.assertEqual(mode(os.path.join(self.r, "etc/conf.d/zram-swap")), 0o664)
        self.assertEqual(mode(os.path.join(self.r, "usr/bin")), 0o775)
        self.assertEqual(mode(os.path.join(self.r, "usr/bin/tool")), 0o755, "a kept directory does not keep the files in it")
        self.assertEqual(mode(os.path.join(self.r, "etc")), 0o755, "the login directories are not negotiable")

    def test_foreign_owner_and_symlinks_are_skipped(self):
        self.layout()
        fm.OWNER = (os.getuid() + 1, os.getgid())
        try:
            self.run_fm()
        finally:
            fm.OWNER = (os.getuid(), os.getgid())
        self.assertEqual(mode(os.path.join(self.r, "usr/bin")), 0o775, "not root-owned: not ours")

    def test_ebuild_installs_and_runs_it(self):
        eb = [f for f in os.listdir(CORE) if f.endswith(".ebuild")]
        self.assertEqual(len(eb), 1, eb)
        s = open(os.path.join(CORE, eb[0])).read()
        self.assertRegex(s, r'dosbin[^\n]*horcrux-fix-modes')
        post = s[s.index("pkg_postinst()"):]
        self.assertIn("usr/sbin/horcrux-fix-modes", post)
        rev = int(re.search(r"-r(\d+)\.ebuild", eb[0]).group(1))
        self.assertGreaterEqual(rev, 25)

    LIBVIRT_DIRS = ("etc/libvirt/lxc", "etc/libvirt/lxc/autostart", "etc/libvirt/storage", "etc/libvirt/storage/autostart")

    def test_ebuild_owns_the_libvirt_directories_root_0755(self):
        # run 71668: libvirtd made /etc/libvirt/lxc and /etc/libvirt/storage 0775 on a fresh install; the package owns them with the right mode
        eb = [f for f in os.listdir(CORE) if f.endswith(".ebuild")][0]
        s = open(os.path.join(CORE, eb)).read()
        inst = s[s.index("src_install()"):s.index("pkg_postinst()")]
        m = re.search(r"diropts -m0?755 -o root -g root\n\s*keepdir ([^\n]*)", inst)
        self.assertIsNotNone(m, "diropts + keepdir in src_install")
        self.assertEqual(sorted(m.group(1).split()), sorted("/" + d for d in self.LIBVIRT_DIRS))

    def test_libvirt_directories_made_0775_by_libvirtd_are_repaired_once_packaged(self):
        os.chmod(self.r, 0o755)
        for d in ("etc", "usr"):
            self.mk(d, 0o755, d=True)
        for d in self.LIBVIRT_DIRS:
            self.mk(d, 0o775, d=True)
        self.pkg("dir /etc/libvirt", *("dir /" + d for d in self.LIBVIRT_DIRS))
        self.assertEqual(self.run_fm("--check"), 1)
        self.assertEqual(self.run_fm(), 0)
        for d in self.LIBVIRT_DIRS:
            self.assertEqual(mode(os.path.join(self.r, d)), 0o755, d)
        self.assertEqual(self.run_fm("--check"), 0)


if __name__ == "__main__":
    unittest.main()
