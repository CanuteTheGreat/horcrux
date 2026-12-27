import os
import sys
import unittest

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import bundled_needed_check as b  # noqa: E402


class T(unittest.TestCase):
    def test_parse(self):
        self.assertEqual(b.parse_soname_list("X86_64: liba.so.1 libb.so.2\n"), {("x86_64", "liba.so.1"), ("x86_64", "libb.so.2")})
        self.assertEqual(b.parse_soname_list(""), set())
        # Portage writes all architectures on ONE line
        self.assertEqual(b.parse_soname_list("x86_32: liba.so.1 x86_64: liba.so.1 libb.so.2"), {("x86_32", "liba.so.1"), ("x86_64", "liba.so.1"), ("x86_64", "libb.so.2")})

    def test_outside_dangling_and_ok(self):
        k = lambda s: ("x86_64", s)
        provides = {"sys-cluster/openmpi-5": {k("liboshmem.so.40")}, "sys-libs/glibc-2": {k("libc.so.6")}, "app/self-1": {k("libself.so")}}
        requires = {"sci-misc/comfyui-0.50.0": {k("liboshmem.so.40"), k("libc.so.6"), k("libnope.so.1"), k("libself.so")}}
        provides["sci-misc/comfyui-0.50.0"] = {k("libself.so")}
        rep = b.check(["sci-misc/comfyui-0.50.0"], provides, requires, lambda c: {c}, {"sys-libs/glibc-2"})
        r = rep["sci-misc/comfyui-0.50.0"]
        self.assertEqual(r["outside"], {"liboshmem.so.40": ["sys-cluster/openmpi-5"]})
        self.assertEqual(r["dangling"], ["libnope.so.1"])
        # with openmpi a runtime dependency the finding is gone
        rep = b.check(["sci-misc/comfyui-0.50.0"], provides, requires, lambda c: {c, "sys-cluster/openmpi-5"}, {"sys-libs/glibc-2"})
        self.assertEqual(rep["sci-misc/comfyui-0.50.0"]["outside"], {})

    def test_preserved_and_base(self):
        k = lambda s: ("x86_64", s)
        requires = {"a/b-1": {k("liboshmem.so.40"), k("libc.so.6"), k("libstdc++.so.6")}}
        rep = b.check(["a/b-1"], {}, requires, lambda c: {c}, set(), {"liboshmem.so.40": "sys-cluster/openmpi-5"})
        self.assertEqual(rep["a/b-1"]["outside"], {"liboshmem.so.40": ["preserved:sys-cluster/openmpi-5"]})
        self.assertEqual(rep["a/b-1"]["dangling"], [])


if __name__ == "__main__":
    unittest.main()
