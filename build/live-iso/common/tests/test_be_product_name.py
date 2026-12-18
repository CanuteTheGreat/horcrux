"""The boot-environment tool's name, menu title and messages come from the project profile (/etc/live-installer/profile.toml),
never from a product name written into common/: a Patronus image says patronus-be / Patronus, a Horcrux image horcrux-be / Horcrux."""
import importlib
import os
import re
import sys
import tempfile
import types
import unittest
from pathlib import Path
from unittest import mock

D = Path(__file__).resolve().parent
sys.path.insert(0, str(D.parent / "overlay/usr/lib/live-installer"))
from liveinst import be as BE  # noqa: E402
from liveinst import zfsroot as Z  # noqa: E402

COMMON = D.parent


def with_profile(text):
    """BE with PROFILE pointing at a temp profile.toml holding `text` (None = no file)"""
    d = tempfile.mkdtemp()
    p = os.path.join(d, "profile.toml")
    if text is not None:
        with open(p, "w") as f:
            f.write(text)
    return mock.patch.object(BE, "PROFILE", p)


class ProductName(unittest.TestCase):
    def test_profile_names_the_command_title_and_product(self):
        for name, title in (("patronus", "Patronus"), ("acme", "Acme Box")):
            with with_profile(f'name = "{name}"\ntitle = "{title}"\n'):
                self.assertEqual((BE.product_name(), BE.product_title(), BE.be_command()), (name, title, f"{name}-be"))

    def test_profile_can_override_the_command(self):
        with with_profile('name = "patronus"\nbe_command = "pat-be"\n'):
            self.assertEqual(BE.be_command(), "pat-be")

    def test_without_profile_the_name_comes_from_the_invoked_command(self):
        with with_profile(None), mock.patch.object(BE.sys, "argv", ["/usr/bin/patronus-be", "list"]):
            self.assertEqual((BE.product_name(), BE.be_command(), BE.product_title()), ("patronus", "patronus-be", "Patronus"))

    def test_grub_menu_uses_the_profile_title_and_shows_the_legacy_be_under_the_product_name(self):
        with with_profile('name = "patronus"\ntitle = "Patronus"\n'):
            t = BE.render_grub([BE.SHARED_INSTALLER_BE, "old"], BE.SHARED_INSTALLER_BE, "rpool", "1111-2222",
                               kernels={BE.SHARED_INSTALLER_BE: "7.2.1", "old": "7.1.9"})
        titles = [x for x in re.findall(r'^menuentry "([^"]*)"', t, re.M) if " - " in x]
        self.assertTrue(titles, t)
        self.assertTrue(all(x.startswith("Patronus - ") for x in titles), titles)
        self.assertFalse([x for x in titles if "orcrux" in x], titles)
        self.assertNotIn("orcrux", " ".join(titles))
        self.assertIn("root=ZFS=rpool/ROOT/" + BE.SHARED_INSTALLER_BE, t)     # the dataset keeps its real name

    def test_messages_use_the_profile_command(self):
        with with_profile('name = "patronus"\n'):
            prog = BE.be_command()
        with mock.patch.object(BE, "PROG", prog), mock.patch.object(BE.os, "geteuid", lambda: 1000):
            with self.assertRaises(SystemExit) as cm:
                BE.main(["list"])
        self.assertEqual(str(cm.exception), "patronus-be: run as root")

    def test_installer_names_command_and_first_be_after_the_product(self):
        inst = types.SimpleNamespace(p={"name": "patronus"})
        self.assertEqual((Z.be_cmd(inst), Z.be_name(inst)), ("patronus-be", "patronus"))
        inst.p["be_command"] = "pat-be"
        self.assertEqual(Z.be_cmd(inst), "pat-be")
        names = [n for n, _ in Z.datasets(False, "patronus")]
        self.assertIn("ROOT/patronus", names)
        self.assertNotIn("ROOT/horcrux", names)

    def test_kernel_hook_and_bashrc_call_the_project_command(self):
        self.assertIn("{cmd} auto-snapshot", Z.PORTAGE_BASHRC)
        self.assertNotIn("horcrux", Z.PORTAGE_BASHRC.lower())
        self.assertNotIn("horcrux-be", Z.PORTAGE_BASHRC.format(cmd="patronus-be"))


class NoProductNameInCode(unittest.TestCase):
    """common/ code paths call the tool through the profile: no literal `horcrux-be` command (service/hook/file names that are
    internal identifiers, e.g. horcrux-be-good, are allowed)"""
    FILES = ["overlay/usr/lib/live-installer/liveinst/be.py", "overlay/usr/lib/live-installer/liveinst/zfsroot.py",
             "overlay/usr/lib/live-installer/rescue/ops.py", "overlay/usr/lib/live-installer/horcrux_profile.py",
             "overlay/usr/bin/horcrux-unlock"]

    def test_no_literal_command(self):
        for f in self.FILES:
            for n, line in enumerate((COMMON / f).read_text().splitlines(), 1):
                code = line.split("  # ")[0]
                if line.lstrip().startswith(('"""', "#")) or '"""' in line:
                    continue
                for m in re.finditer(r"horcrux-be(?!-good|-auto)", code):
                    if code[max(0, m.start() - 10):m.start()].endswith(("postinst.d/90-", "postinst.d/")) or "90-horcrux-be" in code:
                        continue
                    self.fail(f"{f}:{n}: hard-coded horcrux-be: {line.strip()[:120]}")

    def test_common_overlay_ships_no_product_named_command(self):
        self.assertFalse((COMMON / "overlay/usr/bin/horcrux-be").exists(), "the command belongs to a project overlay (project/overlay/usr/bin)")


if __name__ == "__main__":
    unittest.main()
