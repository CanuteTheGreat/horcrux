import importlib.util
import json
import os
import subprocess
import tempfile
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
spec = importlib.util.spec_from_file_location("g", os.path.join(HERE, "vm-push-gate.py"))
g = importlib.util.module_from_spec(spec)
spec.loader.exec_module(g)

WF = """name: Demo VM test
on:
  push:
    branches: ['**']
    paths:
      - 'crates/demo/**'
      - '.forgejo/workflows/demo.yml'   # self
      - '.forgejo/workflows/shared.yml'
  workflow_dispatch:
jobs:
  vm:
    name: the vm
    runs-on: kvm-x86_64
    steps:
      - name: Build
        run: make
      - uses: actions/upload-artifact@v3
        with:
          name: logs
          retention-days: 7
          path: /tmp/x
"""


def sh(d, *a):
    subprocess.run(a, cwd=d, check=True, capture_output=True)


class GateTest(unittest.TestCase):
    def repo(self):
        t = tempfile.TemporaryDirectory()
        self.addCleanup(t.cleanup)
        d = t.name
        sh(d, "git", "init", "-q")
        sh(d, "git", "config", "user.email", "t@t")
        sh(d, "git", "config", "user.name", "t")
        os.makedirs(os.path.join(d, ".forgejo/workflows"))
        os.makedirs(os.path.join(d, "crates/demo"))
        open(os.path.join(d, ".forgejo/workflows/demo.yml"), "w").write(WF)
        open(os.path.join(d, ".forgejo/workflows/other.yml"), "w").write("a: 1\n")
        open(os.path.join(d, "crates/demo/x.rs"), "w").write("1")
        sh(d, "git", "add", "-A")
        sh(d, "git", "commit", "-qm", "one")
        return d

    def run_gate(self, d, edit):
        before = subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=d, text=True).strip()
        edit(d)
        sh(d, "git", "add", "-A")
        sh(d, "git", "commit", "-qm", "two")
        after = subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=d, text=True).strip()
        ev = os.path.join(d, "ev.json")
        json.dump({"before": before, "after": after}, open(ev, "w"))
        old = os.getcwd()
        os.chdir(d)
        try:
            return g.decide(".forgejo/workflows/demo.yml", {"GITHUB_EVENT_NAME": "push", "GITHUB_EVENT_PATH": ev})
        finally:
            os.chdir(old)

    def wf(self, d, fn):
        p = os.path.join(d, ".forgejo/workflows/demo.yml")
        text = open(p).read()
        open(p, "w").write(fn(text))

    def test_retention_only_is_skipped(self):
        d = self.repo()
        run, why = self.run_gate(d, lambda d: self.wf(d, lambda t: t.replace("retention-days: 7", "retention-days: 3")))
        self.assertFalse(run, why)

    def test_names_and_comments_only_is_skipped(self):
        d = self.repo()
        run, why = self.run_gate(d, lambda d: self.wf(d, lambda t: t.replace("name: Demo VM test", "name: Demo VM test (renamed)").replace("- name: Build", "- name: Compile").replace("jobs:\n", "# a new whole-line comment\njobs:\n")))
        self.assertFalse(run, why)

    def test_a_removed_retention_line_is_skipped_too(self):
        d = self.repo()
        run, why = self.run_gate(d, lambda d: self.wf(d, lambda t: t.replace("          retention-days: 7\n", "")))
        self.assertFalse(run, why)

    def test_run_line_runs(self):
        d = self.repo()
        run, _ = self.run_gate(d, lambda d: self.wf(d, lambda t: t.replace("run: make", "run: make all")))
        self.assertTrue(run)

    def test_matrix_trigger_label_env_run(self):
        for a, b in (("branches: ['**']", "branches: ['main']"), ("runs-on: kvm-x86_64", "runs-on: linux-any"), ("path: /tmp/x", "path: /tmp/y"), ("      - 'crates/demo/**'\n", "      - 'crates/demo/**'\n      - 'tools/**'\n")):
            d = self.repo()
            run, why = self.run_gate(d, lambda d: self.wf(d, lambda t: t.replace(a, b)))
            self.assertTrue(run, (a, why))

    def test_a_source_change_runs(self):
        d = self.repo()
        run, _ = self.run_gate(d, lambda d: open(os.path.join(d, "crates/demo/x.rs"), "w").write("2"))
        self.assertTrue(run)

    def test_unrelated_files_outside_the_workflows_are_skipped_but_a_matching_one_runs(self):
        d = self.repo()
        run, why = self.run_gate(d, lambda d: open(os.path.join(d, "README.md"), "w").write("x"))
        self.assertFalse(run, why)
        os.makedirs(os.path.join(d, "crates/other"), exist_ok=True)
        run, why = self.run_gate(d, lambda d: (os.makedirs(os.path.join(d, "crates/demo/sub"), exist_ok=True), open(os.path.join(d, "crates/demo/sub/y.rs"), "w").write("y")))
        self.assertTrue(run, why)

    def test_adding_the_gate_wiring_is_no_input(self):
        d = self.repo()
        base = WF.replace("    name: the vm\n    runs-on: kvm-x86_64\n", "    name: the vm\n    if: >-\n      github.event_name != 'push' || github.ref == 'refs/heads/main' ||\n      contains(toJSON(github.event.commits), 'x')\n    runs-on: kvm-x86_64\n")
        open(os.path.join(d, ".forgejo/workflows/demo.yml"), "w").write(base)
        sh(d, "git", "add", "-A")
        sh(d, "git", "commit", "-qm", "base")
        gate = ("  gate:\n    if: ${{ github.event_name == 'push' }}\n    runs-on: linux-any\n    outputs:\n      run: ${{ steps.g.outputs.run }}\n    steps:\n      - id: g\n        run: python3 ci/vm-push-gate.py\n")
        wired = base.replace("jobs:\n", "jobs:\n" + gate).replace("    name: the vm\n", "    name: the vm\n    needs: gate\n").replace(
            "    if: >-\n      github.event_name", "    if: >-\n      !cancelled() && needs.gate.outputs.run != 'false' && (github.event_name").replace("'x')\n", "'x'))\n")
        run, why = self.run_gate(d, lambda d: open(os.path.join(d, ".forgejo/workflows/demo.yml"), "w").write(wired))
        self.assertFalse(run, why)
        wired2 = wired.replace("if: ${{ github.event_name == 'push' }}", "if: ${{ github.event_name == 'push' || true }}") .replace("run: make", "run: make all")
        self.assertTrue(self.run_gate(d, lambda d: open(os.path.join(d, ".forgejo/workflows/demo.yml"), "w").write(wired2))[0])

    def test_other_workflow_edited_is_skipped_but_a_named_one_runs(self):
        d = self.repo()
        run, why = self.run_gate(d, lambda d: open(os.path.join(d, ".forgejo/workflows/other.yml"), "w").write("a: 2\n"))
        self.assertFalse(run, why)
        run, why = self.run_gate(d, lambda d: open(os.path.join(d, ".forgejo/workflows/shared.yml"), "w").write("x: 1\n"))
        self.assertTrue(run, why)

    def test_mixed_push_runs(self):
        d = self.repo()

        def e(d):
            self.wf(d, lambda t: t.replace("retention-days: 7", "retention-days: 3"))
            open(os.path.join(d, "crates/demo/x.rs"), "w").write("3")
        self.assertTrue(self.run_gate(d, e)[0])

    def test_errors_and_other_events_run(self):
        self.assertTrue(g.decide("x", {"GITHUB_EVENT_NAME": "schedule"})[0])
        self.assertTrue(g.decide("x", {"GITHUB_EVENT_NAME": "push", "GITHUB_EVENT_PATH": "/nonexistent"})[0])
        with tempfile.NamedTemporaryFile("w", suffix=".json") as f:
            json.dump({"before": "0" * 40, "after": "a" * 40}, f)
            f.flush()
            self.assertTrue(g.decide("x", {"GITHUB_EVENT_NAME": "push", "GITHUB_EVENT_PATH": f.name})[0])

    def test_push_paths_parser_on_every_real_workflow(self):
        root = os.path.join(HERE, "..", ".forgejo", "workflows")
        n = 0
        for fn in os.listdir(root):
            t = open(os.path.join(root, fn)).read()
            if "\n  push:" in t and "\n    paths:" in t:
                self.assertTrue(g.push_paths(t), fn)
                n += 1
        self.assertGreater(n, 20)


if __name__ == "__main__":
    unittest.main()
