#!/usr/bin/env python3
import importlib.util, io, os, subprocess, tempfile, unittest
HERE = os.path.dirname(os.path.abspath(__file__))
spec = importlib.util.spec_from_file_location("gate", os.path.join(HERE, "..", "check-kmod-binpkg-kver.py"))
gate = importlib.util.module_from_spec(spec); spec.loader.exec_module(gate)


def mkpkg(d, kver, name="zfs-2.4.4.gpkg.tar"):
    img = os.path.join(d, "img", "lib/modules", kver, "extra"); os.makedirs(img)
    open(os.path.join(img, "zfs.ko"), "w").close()
    pkg = os.path.join(d, "zfs-2.4.4"); os.makedirs(pkg)
    subprocess.check_call(["tar", "-cf", os.path.join(pkg, "image.tar"), "-C", os.path.join(d, "img"), "."])
    out = os.path.join(d, name)
    subprocess.check_call(["tar", "-cf", out, "-C", d, "zfs-2.4.4/image.tar"])
    return out


class T(unittest.TestCase):
    def test_match_ok(self):
        d = tempfile.mkdtemp(); p = mkpkg(d, "6.18.68-gentoo-dist")
        self.assertEqual(gate.main(["--kver", "6.18.68-gentoo-dist", p]), 0)

    def test_bin_kernel_rejected(self):
        d = tempfile.mkdtemp(); p = mkpkg(d, "6.18.68-gentoo-dist-bin")
        self.assertEqual(gate.main(["--kver", "6.18.68-gentoo-dist", p]), 1)

    def test_rootfs(self):
        d = tempfile.mkdtemp()
        os.makedirs(os.path.join(d, "lib/modules/6.18.68-gentoo-dist/k")); open(os.path.join(d, "lib/modules/6.18.68-gentoo-dist/k/a.ko"), "w").close()
        self.assertEqual(gate.main(["--kver", "6.18.68-gentoo-dist", "--rootfs", d]), 0)
        os.makedirs(os.path.join(d, "lib/modules/6.18.68-gentoo-dist-bin/k")); open(os.path.join(d, "lib/modules/6.18.68-gentoo-dist-bin/k/zfs.ko"), "w").close()
        self.assertEqual(gate.main(["--kver", "6.18.68-gentoo-dist", "--rootfs", d]), 1)


if __name__ == "__main__":
    unittest.main()
