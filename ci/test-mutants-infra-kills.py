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
        r = self.run_script(o, {"log/m2.log": "error: test failed, process didn't exit successfully (signal: 9, SIGKILL: kill)"})
        self.assertEqual(r.returncode, 3)

    def test_signal_status_without_log_is_found(self):
        o = [outcome("m3", "CaughtMutant", None, [("Test", {"Signal": 9})])]
        r = self.run_script(o, {})
        self.assertEqual(r.returncode, 3)

    def test_missed_mutant_is_never_listed(self):
        o = [outcome("m4", "MissedMutant", None, [("Test", "Success")])]
        self.assertEqual(self.run_script(o, {}).returncode, 0)


if __name__ == "__main__":
    unittest.main()
