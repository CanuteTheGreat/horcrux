#!/usr/bin/env python3
"""Self-test of ci/check-runs-on-labels.py: an unknown label (ubuntu-latest) is red, known labels, lists and matrix keys are green."""
import importlib.util, os, shutil, tempfile, unittest
spec = importlib.util.spec_from_file_location("c", os.path.join(os.path.dirname(os.path.abspath(__file__)), "check-runs-on-labels.py"))
c = importlib.util.module_from_spec(spec); spec.loader.exec_module(c)


class T(unittest.TestCase):
    def setUp(self):
        self.d = tempfile.mkdtemp(); os.makedirs(self.d + "/ci"); os.makedirs(self.d + "/.forgejo/workflows")
        open(self.d + "/ci/runner-labels.txt", "w").write("# x\nlinux-any\nkvm-x86_64  # gated\n")

    def tearDown(self):
        shutil.rmtree(self.d)

    def wf(self, text):
        p = self.d + "/.forgejo/workflows/w.yml"; open(p, "w").write(text); return c.check([p], self.d)

    def test_unknown_label_red(self):
        bad, _ = self.wf("jobs:\n  a:\n    runs-on: ubuntu-latest\n")
        self.assertEqual(len(bad), 1); self.assertIn("ubuntu-latest", bad[0])

    def test_condition_literal_is_not_a_label(self):
        bad, n = self.wf("jobs:\n  a:\n    runs-on: ${{ github.event_name == 'schedule' && 'kvm-x86_64' || 'linux-any' }}\n")
        self.assertEqual((bad, n), ([], 2))
        bad, _ = self.wf("jobs:\n  a:\n    runs-on: ${{ github.event_name == 'schedule' && 'nope' || 'linux-any' }}\n")
        self.assertEqual(len(bad), 1); self.assertIn("nope", bad[0])

    def test_known_with_comment_and_list(self):
        bad, n = self.wf("jobs:\n  a:\n    runs-on: linux-any   # x\n  b:\n    runs-on: [linux-any, kvm-x86_64]\n  c:\n    runs-on:\n      - linux-any\n")
        self.assertEqual((bad, n), ([], 4))

    def test_list_with_unknown_red(self):
        bad, _ = self.wf("jobs:\n  a:\n    runs-on: [linux-any, ubuntu-22.04]\n")
        self.assertEqual(len(bad), 1)

    def test_matrix_key(self):
        ok, _ = self.wf("jobs:\n  a:\n    runs-on: ${{ matrix.runner }}\n    strategy:\n      matrix:\n        include:\n          - runner: linux-any\n          - runner: kvm-x86_64\n")
        self.assertEqual(ok, [])
        bad, _ = self.wf("jobs:\n  a:\n    runs-on: ${{ matrix.runner }}\n    strategy:\n      matrix:\n        runner: [linux-any, windows-latest]\n")
        self.assertEqual(len(bad), 1)
        bad, _ = self.wf("jobs:\n  a:\n    runs-on: ${{ inputs.where }}\n")
        self.assertIn("cannot be resolved", bad[0])

    def test_repo_is_clean(self):
        root = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
        import glob
        bad, n = c.check(sorted(glob.glob(root + "/.forgejo/workflows/*.y*ml")), root)
        self.assertEqual(bad, [])


if __name__ == "__main__":
    unittest.main()
