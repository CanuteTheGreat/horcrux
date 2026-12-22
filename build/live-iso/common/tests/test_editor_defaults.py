"""vim + neovim on every Gentoo-based image, nano absent, EDITOR/VISUAL vim (owner rule 2026-12-22: "defaults that should always be installed").

One list covers every image: common/packages.txt is the base of every Horcrux and Patronus variant. It mirrors the public overlay's meta package
app-admin/ctg-gentoo-defaults (vim, neovim, eix, gentoolkit); Patronus EMBEDDED targets (routers/APs) have their own small lists and are not covered here."""
import os
import re
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
COMMON = os.path.abspath(os.path.join(HERE, ".."))
sys_path = __import__("sys").path
sys_path.insert(0, COMMON)
import headless_gates as HG  # noqa: E402


def atoms(path):
    return [l.split("#")[0].split()[-1] for l in open(path) if l.split("#")[0].strip()]


class EditorDefaults(unittest.TestCase):
    def test_base_list_has_the_defaults_and_no_nano(self):
        a = atoms(os.path.join(COMMON, "packages.txt"))
        for p in ("app-editors/vim", "app-editors/neovim", "app-portage/eix", "app-portage/gentoolkit"):
            self.assertIn(p, a)
        self.assertNotIn("app-editors/nano", a)

    def test_nano_masked_and_editor_env_shipped(self):
        self.assertIn("app-editors/nano", atoms(os.path.join(COMMON, "overlay/etc/portage/package.mask/ctg-gentoo-defaults")))
        e = open(os.path.join(COMMON, "overlay/etc/env.d/99ctg-gentoo-defaults")).read()
        self.assertRegex(e, r'(?m)^EDITOR="/usr/bin/vim"$')
        self.assertRegex(e, r'(?m)^VISUAL="/usr/bin/vim"$')

    def test_rootfs_removes_stage3_nano(self):
        self.assertRegex(open(os.path.join(COMMON, "Dockerfile.rootfs")).read(), r"emerge --depclean app-editors/nano")

    def test_qemu_runs_the_editor_gate(self):
        self.assertIn("HG.editor_defaults_gate", open(os.path.join(COMMON, "qemu-test.py")).read())

    def test_gate_logic(self):
        good = "ED-OK vim\nED-OK nvim\nNANO-ABSENT\nNANO-PKG \nENV /usr/bin/vim /usr/bin/vim\nED-DONE\n"
        for out, want in ((good, True),
                          (good.replace("ED-OK nvim", "ED-MISSING nvim"), False),
                          (good.replace("NANO-ABSENT", "NANO-PRESENT"), False),
                          (good.replace("NANO-PKG \n", "NANO-PKG app-editors/nano-9.3\n"), False),
                          (good.replace("ENV /usr/bin/vim /usr/bin/vim", "ENV /bin/nano /bin/nano"), False)):
            got = []
            self.assertEqual(HG.editor_defaults_gate(lambda c, o=out: (0, o), lambda n, ok, info="": got.append(ok)), want)
            self.assertEqual(got, [want])


if __name__ == "__main__":
    unittest.main()
