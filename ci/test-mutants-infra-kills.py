#!/usr/bin/env python3
"""Unit test for ci/mutants-infra-kills.py (python3 ci/test-mutants-infra-kills.py)."""
import importlib.util
import json
import os
import subprocess
import sys
import tempfile
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
SCRIPT = os.path.join(HERE, "mutants-infra-kills.py")


def outcome(name, summary, log_text=None, phases=()):
    o = {
        "scenario": {"Mutant": {"name": name, "file": "a.rs"}},
        "summary": summary,
        "phase_results": [{"phase": p, "process_status": s} for p, s in phases],
    }
    if log_text is not None:
        o["log_path"] = f"log/{name.replace(' ', '_')}.log"
    return o


class Kills(unittest.TestCase):
    def run_script(self, outcomes, logs):
        with tempfile.TemporaryDirectory() as d:
            os.makedirs(os.path.join(d, "log"))
            for o in outcomes:
                if "log_path" in o:
                    open(os.path.join(d, o["log_path"]), "w").write(logs[o["log_path"]])
            json.dump({"outcomes": outcomes}, open(os.path.join(d, "outcomes.json"), "w"))
            return subprocess.run([sys.executable, SCRIPT, d], capture_output=True, text=True)

    def test_clean_run_passes(self):
        o = [
            outcome("m1", "CaughtMutant", "log/m1.log", [("Build", "Success"), ("Test", {"Failure": 101})]),
            outcome("m2", "MissedMutant", "log/m2.log", [("Build", "Success"), ("Test", "Success")]),
            outcome("m3", "Unviable", "log/m3.log", [("Build", {"Failure": 101})]),
        ]
        o[0]["log_path"], o[1]["log_path"], o[2]["log_path"] = "log/m1.log", "log/m2.log", "log/m3.log"
        r = self.run_script(o, {"log/m1.log": "test failed: assertion", "log/m2.log": "ok", "log/m3.log": "error[E0308]: mismatched types"})
        self.assertEqual(r.returncode, 0, r.stdout)

    def test_killed_rustc_unviable_is_found(self):
        o = [outcome("m1", "Unviable", "x", [("Build", {"Failure": 101})])]
        o[0]["log_path"] = "log/m1.log"
        r = self.run_script(o, {"log/m1.log": "error: could not compile `horcrux-vm` (lib)\n  process didn't exit successfully: `rustc` (signal: 9, SIGKILL: kill)"})
        self.assertEqual(r.returncode, 3)
        self.assertIn("HOST KILL", r.stdout)
        self.assertIn("m1", r.stdout)

    def test_killed_test_binary_is_not_a_catch(self):
        o = [outcome("m2", "CaughtMutant", "x", [("Build", "Success"), ("Test", {"Failure": 101})])]
        o[0]["log_path"] = "log/m2.log"
        r = self.run_script(o, {"log/m2.log": "error: test failed, process didn't exit successfully: `/target/debug/deps/horcrux_vm-1a2b` (signal: 9, SIGKILL: kill)"})
        self.assertEqual(r.returncode, 3)

    def test_stack_overflow_abort_is_a_catch_not_a_host_kill(self):
        o = [outcome("m9", "CaughtMutant", "x", [("Build", "Success"), ("Test", {"Signal": 6})])]
        o[0]["log_path"] = "log/m9.log"
        r = self.run_script(o, {"log/m9.log": "thread 'snapshot::tests::tree' has overflowed its stack\nfatal runtime error: stack overflow, aborting\nerror: test failed, process didn't exit successfully: `/t/horcrux_vm-6b` (signal: 6, SIGABRT: process abort signal)"})
        self.assertEqual(r.returncode, 0, r.stdout)

    def test_abort_without_stack_overflow_is_still_a_kill(self):
        o = [outcome("m8", "CaughtMutant", "x", [("Build", "Success"), ("Test", {"Signal": 6})])]
        o[0]["log_path"] = "log/m8.log"
        r = self.run_script(o, {"log/m8.log": "error: test failed, process didn't exit successfully: `/t/horcrux_vm-6b` (signal: 6, SIGABRT: process abort signal)"})
        self.assertEqual(r.returncode, 3)

    def test_wrapped_rustc_exit_137_is_found(self):
        o = [outcome("m6", "Unviable", "x", [("Build", {"Failure": 101})])]
        o[0]["log_path"] = "log/m6.log"
        r = self.run_script(o, {"log/m6.log": "error: could not compile `horcrux-api` (lib test)\n  process didn't exit successfully: `/src/ci/rustc-big-lock.sh rustc --crate-name horcrux_api` (exit status: 137)"})
        self.assertEqual(r.returncode, 3, r.stdout)

    def test_a_real_compile_error_is_unviable_not_a_kill(self):
        o = [outcome("m7", "Unviable", "x", [("Build", {"Failure": 101})])]
        o[0]["log_path"] = "log/m7.log"
        r = self.run_script(o, {"log/m7.log": "error[E0308]: mismatched types\nerror: could not compile `horcrux-backup` (lib) due to 1 previous error"})
        self.assertEqual(r.returncode, 0, r.stdout)

    def test_own_sigkill_text_is_not_a_host_kill(self):
        # horcrux logs "sending SIGKILL" itself; the mutant was judged by a test
        o = [outcome("m5", "CaughtMutant", "x", [("Build", "Success"), ("Test", {"Failure": 101})])]
        o[0]["log_path"] = "log/m5.log"
        r = self.run_script(o, {"log/m5.log": "VM 1: QEMU pid 7 ignored SIGTERM for 5 s, sending SIGKILL\ntest result: FAILED"})
        self.assertEqual(r.returncode, 0, r.stdout)

    def test_signal_status_without_log_is_found(self):
        o = [outcome("m3", "CaughtMutant", None, [("Test", {"Signal": 9})])]
        r = self.run_script(o, {})
        self.assertEqual(r.returncode, 3)

    def test_stack_overflow_abort_is_a_catch_not_a_host_kill(self):
        # run 19634: build_tree_recursive `==` -> `!=` recurses forever; the test binary aborts with signal 6
        o = [outcome("m8", "CaughtMutant", "x", [("Build", "Success"), ("Test", {"Signal": 6})])]
        o[0]["log_path"] = "log/m8.log"
        r = self.run_script(o, {"log/m8.log": "thread 'vm::snapshot::t' has overflowed its stack\nfatal runtime error: stack overflow\nerror: test failed, process didn't exit successfully: `/tmp/x/horcrux_vm-6b` (signal: 6, SIGABRT: process abort signal)"})
        self.assertEqual(r.returncode, 0, r.stdout)

    def test_signal_6_without_overflow_is_still_found(self):
        o = [outcome("m9", "CaughtMutant", "x", [("Build", "Success"), ("Test", {"Signal": 6})])]
        o[0]["log_path"] = "log/m9.log"
        r = self.run_script(o, {"log/m9.log": "LLVM ERROR: out of memory\n(signal: 6, SIGABRT)"})
        self.assertEqual(r.returncode, 3)

    def test_overflow_does_not_excuse_a_sigkill(self):
        o = [outcome("m10", "CaughtMutant", "x", [("Build", "Success"), ("Test", {"Signal": 9})])]
        o[0]["log_path"] = "log/m10.log"
        r = self.run_script(o, {"log/m10.log": "has overflowed its stack"})
        self.assertEqual(r.returncode, 3)

    def test_missed_mutant_is_never_listed(self):
        o = [outcome("m4", "MissedMutant", None, [("Test", "Success")])]
        self.assertEqual(self.run_script(o, {}).returncode, 0)


if __name__ == "__main__":
    unittest.main()
