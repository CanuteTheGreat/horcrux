import importlib.machinery
import importlib.util
import os
import shutil
import tempfile
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))


def load():
    l = importlib.machinery.SourceFileLoader("lc", os.path.join(HERE, "..", "files", "horcrux-libcheck"))
    s = importlib.util.spec_from_loader("lc", l)
    m = importlib.util.module_from_spec(s)
    l.exec_module(m)
    return m


class T(unittest.TestCase):
    def test_reads_the_needed_libraries_of_a_real_binary(self):
        m = load()
        need, _ = m.needed_by_elf(os.path.realpath(shutil.which("python3")))
        self.assertTrue(any(n.startswith("libc.so") for n in need), need)
        self.assertIsNone(m.needed_by_elf(__file__))                      # not an ELF file

    def test_a_missing_library_is_a_gap_and_a_complete_root_is_not(self):
        m = load()
        py = os.path.realpath(shutil.which("python3"))
        need, _ = m.needed_by_elf(py)
        with tempfile.TemporaryDirectory() as r:
            os.makedirs(os.path.join(r, "usr/bin"))
            os.makedirs(os.path.join(r, "usr/lib64"))
            shutil.copy(py, os.path.join(r, "usr/bin/qemu-img"))
            checked, gaps = m.check(r)
            self.assertEqual(checked, 1)
            self.assertIn("/usr/bin/qemu-img", gaps)                       # nothing in the root provides its libraries
            for so in need:                                                # now every library exists (as the real file, found by name)
                real = next((os.path.join(d, so) for d in m.ld_dirs("/") if os.path.exists(os.path.join(d, so))), None)
                if real:
                    os.symlink(real, os.path.join(r, "usr/lib64", so))
            _, gaps = m.check(r)
            self.assertNotIn("libc.so.6", " ".join(gaps.get("/usr/bin/qemu-img", [])))
            os.unlink(os.path.join(r, "usr/lib64", next(iter(os.listdir(os.path.join(r, "usr/lib64"))))))
            self.assertEqual(m.main(["--root", r, "--quiet"]), 1)           # exit status says "gap"


if __name__ == "__main__":
    unittest.main()
