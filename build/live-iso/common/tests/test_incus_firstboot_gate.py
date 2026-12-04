"""The zfs-enc server gate asserts that Incus is initialised on the first boot (incus-initialised-on-first-boot) wherever the image
ships Incus: project/packages.txt has `x86_64? app-containers/incus` (aarch64 ships Podman alone). image_ships() decides that per arch."""
import ast
import os
import shutil
import tempfile
import types
import unittest

SRC = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "zfs-enc-test.py")
PROJECT_PKGS = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "..", "project", "packages.txt")


def image_ships_fn(here, arch):
    tree = ast.parse(open(SRC).read())
    fn = next(n for n in ast.walk(tree) if isinstance(n, ast.FunctionDef) and n.name == "image_ships")
    fn.decorator_list = []
    ns = {"os": os, "HERE": here, "qt": types.SimpleNamespace(HOST_ARCH=arch)}
    exec(ast.unparse(fn), ns)
    return ns["image_ships"]


class IncusGate(unittest.TestCase):
    def tree(self, body):
        d = tempfile.mkdtemp()
        self.addCleanup(shutil.rmtree, d, True)
        os.makedirs(os.path.join(d, "common"))
        os.makedirs(os.path.join(d, "project"))
        with open(os.path.join(d, "project", "packages.txt"), "w") as f:
            f.write(body)
        return os.path.join(d, "common")

    def test_arch_conditional_line(self):
        here = self.tree("# c\napp-containers/podman\nx86_64? app-containers/incus  # default\n")
        self.assertTrue(image_ships_fn(here, "x86_64")("app-containers/incus"))
        self.assertFalse(image_ships_fn(here, "aarch64")("app-containers/incus"))
        self.assertTrue(image_ships_fn(here, "aarch64")("app-containers/podman"))

    def test_commented_or_missing(self):
        here = self.tree("# app-containers/incus\n")
        self.assertFalse(image_ships_fn(here, "x86_64")("app-containers/incus"))
        self.assertFalse(image_ships_fn("/nonexistent/common", "x86_64")("app-containers/incus"))

    def test_horcrux_x86_image_ships_incus(self):
        if not os.path.exists(PROJECT_PKGS) or "app-containers/incus" not in open(PROJECT_PKGS).read():
            self.skipTest("this project's image does not ship Incus (the vendored Patronus copy)")
        here = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
        self.assertTrue(image_ships_fn(here, "x86_64")("app-containers/incus"))

    def test_gate_is_called_from_the_firstboot_check(self):
        src = open(SRC).read()
        self.assertIn("self.incus_firstboot_check()", src)
        self.assertIn('"incus-initialised-on-first-boot"', src)


if __name__ == "__main__":
    unittest.main()
