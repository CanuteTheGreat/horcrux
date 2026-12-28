"""The image-build gate (check-image-current.sh) and the merge progress line of qemu-test.py."""
import importlib.util
import os
import stat
import subprocess
import tempfile
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
GATE = os.path.join(HERE, "..", "check-image-current.sh")


def _qemu_test():
    spec = importlib.util.spec_from_file_location("qemu_test_mod", os.path.join(HERE, "..", "qemu-test.py"))
    m = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(m)
    return m


class Gate(unittest.TestCase):
    def run_gate(self, lines, limit=None, rc=0):
        with tempfile.TemporaryDirectory() as d:
            e = os.path.join(d, "emerge")
            with open(e, "w") as f:
                f.write("#!/bin/sh\necho \"$@\" > %s/args\ncat <<'X'\n%s\nX\nexit %d\n" % (d, "\n".join(lines), rc))
            os.chmod(e, os.stat(e).st_mode | stat.S_IXUSR)
            env = dict(os.environ, PATH=d + os.pathsep + os.environ["PATH"])
            if limit is not None:
                env["PENDING_MAX"] = str(limit)
            r = subprocess.run(["sh", GATE], env=env, capture_output=True, text=True)
            return r.returncode, r.stdout, open(os.path.join(d, "args")).read()

    def test_current_image_passes(self):
        rc, out, args = self.run_gate(["These are the packages that would be merged, in order:", "[binary   R    ] sys-libs/zlib-1.4-3"])
        self.assertEqual(rc, 0, out)
        self.assertIn("1 package(s)", out)
        # the installer's plan, rebuilt binaries not counted
        for a in ("--update", "--newuse", "--changed-use", "--deep", "--rebuilt-binaries=n", "@world"):
            self.assertIn(a, args)

    def test_stale_image_is_red(self):
        rc, out, _ = self.run_gate(["[binary   R    ] a/b-%d-1" % i for i in range(204)])
        self.assertEqual(rc, 1)
        self.assertIn("204 package(s)", out)
        self.assertIn("FAILED", out)

    def test_limit_is_configurable(self):
        self.assertEqual(self.run_gate(["[ebuild  N     ] a/b-1"] * 3, limit=2)[0], 1)
        self.assertEqual(self.run_gate(["[ebuild  N     ] a/b-1"] * 3, limit=3)[0], 0)

    def test_emerge_failure_is_red(self):
        self.assertEqual(self.run_gate(["!!! broken"], rc=1)[0], 1)


class Progress(unittest.TestCase):
    def test_last_merge_line(self):
        q = _qemu_test()
        chunk = (b">>> Emerging binary (1 of 204) app-misc/ca-certificates-2026::gentoo\r\n>>> Installing (1 of 204) app-misc/ca-certificates-2026::gentoo\r\n"
                 b">>> Installing (116 of 204) dev-lang/perl-5.44.0::gentoo\r\n")
        self.assertEqual(q.merge_progress(chunk), (116, 204, "dev-lang/perl-5.44.0::gentoo"))
        self.assertIsNone(q.merge_progress(b"no merge here (3 of 4) steps"))


if __name__ == "__main__":
    unittest.main()
