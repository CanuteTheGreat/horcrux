#!/usr/bin/env python3
"""Self-test of ci/check-job-memory.py: 7g on a 6g label is red (also through a `cond && 'a' || 'b'` runs-on), 6g and unknown labels are green."""
import importlib.util, os, shutil, tempfile, unittest
spec = importlib.util.spec_from_file_location("c", os.path.join(os.path.dirname(os.path.abspath(__file__)), "check-job-memory.py"))
c = importlib.util.module_from_spec(spec); spec.loader.exec_module(c)


class T(unittest.TestCase):
    def setUp(self):
        self.d = tempfile.mkdtemp(); os.makedirs(self.d + "/ci"); os.makedirs(self.d + "/.forgejo/workflows")
        open(self.d + "/ci/runner-memory.txt", "w").write("# x\narm64 6\nnightly-x86_64 6\nlinux-cross-x86_64 7  # y\n")

    def tearDown(self):
        shutil.rmtree(self.d)

    def wf(self, text):
        p = self.d + "/.forgejo/workflows/w.yml"; open(p, "w").write(text); return c.check([p], self.d)

    def job(self, runs_on, mem):
        return f"jobs:\n  a:\n    runs-on: {runs_on}\n    container:\n      image: x\n      options: --memory={mem} --memory-swap={mem} --cpus=3\n"

    def test_over_limit_red(self):
        bad, n = self.wf(self.job("arm64", "7g")); self.assertEqual((len(bad), n), (1, 1)); self.assertIn("arm64", bad[0])

    def test_either_label_counts(self):
        bad, _ = self.wf(self.job("${{ github.event_name == 'schedule' && 'nightly-x86_64' || 'linux-cross-x86_64' }}", "7g"))
        self.assertEqual(len(bad), 1); self.assertIn("nightly-x86_64", bad[0])

    def test_at_limit_green(self):
        self.assertEqual(self.wf(self.job("arm64", "6g"))[0], [])

    def test_bytes_and_unknown_label(self):
        self.assertEqual(len(self.wf(self.job("arm64", "7516192768"))[0]), 1)
        self.assertEqual(self.wf(self.job("unlisted", "9g"))[0], [])

    def test_block_list(self):
        bad, _ = self.wf("jobs:\n  a:\n    runs-on:\n      - arm64\n    container:\n      options: --memory=7g\n"); self.assertEqual(len(bad), 1)


if __name__ == "__main__":
    unittest.main()
