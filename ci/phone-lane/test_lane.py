#!/usr/bin/env python3
"""Tests of the phone lane's decisions: a missing/busy phone is never a failure, only a failed check is."""
import importlib
import json
import os
import stat
import sys
import tempfile
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))


def load(state, wrapper):
    os.environ["HXPL_STATE"] = state
    os.environ["HXPL_WRAPPER"] = wrapper
    sys.path.insert(0, HERE)
    if "lane" in sys.modules:
        del sys.modules["lane"]
    return importlib.import_module("lane")


def stub(path, rc, body=""):
    open(path, "w").write(f"#!/bin/sh\n{body}\nexit {rc}\n")
    os.chmod(path, stat.S_IRWXU)


class Classify(unittest.TestCase):
    def setUp(self):
        self.d = tempfile.mkdtemp()
        self.lane = load(self.d, "/bin/true")

    def test_pass(self):
        self.assertEqual(self.lane.classify(0, "ok - a\n"), ("pass", []))

    def test_failed_check_is_fail(self):
        v, f = self.lane.classify(1, "ok - a\nFAIL the picture froze\n")
        self.assertEqual(v, "fail")
        self.assertEqual(f, ["FAIL the picture froze"])

    def test_adb_or_ssh_trouble_is_not_a_code_failure(self):
        for out in ("INFRA adb shell rc=1: device offline\n", "Traceback (most recent call last):\n  File x\nsubprocess.TimeoutExpired\n", ""):
            self.assertEqual(self.lane.classify(1, out)[0], "inconclusive")

    def test_combine(self):
        c = self.lane.combine
        self.assertEqual(c(["pass", "pass"]), "pass")
        self.assertEqual(c(["pass", "inconclusive"]), "inconclusive")
        self.assertEqual(c(["inconclusive", "fail"]), "fail")

    def test_commit_status_is_red_only_for_fail(self):
        f = self.lane.forgejo_state
        self.assertEqual([f(o) for o in ("pass", "fail", "waiting", "inconclusive")], ["success", "failure", "pending", "pending"])

    def test_relevant_paths(self):
        r = self.lane.relevant
        self.assertTrue(r(["horcrux-mobile-android/app/src/main/java/x/VideoDecoder.kt"]))
        self.assertTrue(r(["crates/horcrux-vm/src/console/mod.rs"]))
        self.assertFalse(r(["horcrux-ui/src/lib.rs", "README.md"]))


class PhoneUnavailable(unittest.TestCase):
    """The wrapper's own exit codes: busy (75), missing (76), guard down (77) end as 'waiting' and keep the status pending."""

    def run_with(self, rc):
        d = tempfile.mkdtemp()
        w = os.path.join(d, "wrapper")
        stub(w, rc, 'echo "wrapper says no" >&2')
        lane = load(d, w)
        statuses = []
        lane.post_status = lambda sha, outcome, desc, target="": statuses.append((outcome, lane.forgejo_state(outcome)))
        job = {"kind": "main", "sha": "a" * 40, "bundle_remote": "/nonexistent", "scenarios": [], "code_dir": HERE}
        res = lane.run_job(job)
        return res, statuses, json.load(open(os.path.join(d, "results", res["id"] + ".json")))

    def test_busy_missing_and_guard_down_wait(self):
        for rc in (75, 76, 77):
            res, statuses, saved = self.run_with(rc)
            self.assertEqual(res["outcome"], "waiting", rc)
            self.assertEqual(saved["outcome"], "waiting")
            self.assertEqual(statuses, [("waiting", "pending")], "never red while the phone is away")

    def test_driver_that_dies_is_inconclusive_not_failed(self):
        res, statuses, _ = self.run_with(1)
        self.assertEqual(res["outcome"], "inconclusive")
        self.assertEqual(statuses[0][1], "pending")


class Drivers(unittest.TestCase):
    """Every `L.<name>` a driver module uses must exist in lane.py (a helper lost in a refactor ended every Horcrux run inconclusive)."""

    def test_driver_references_exist(self):
        import re
        d = tempfile.mkdtemp()
        lane = load(d, "/bin/true")
        for app in lane.APPS:
            src = open(os.path.join(HERE, lane.APPS[app]["driver"] + ".py")).read()
            for name in set(re.findall(r"\bL\.([A-Za-z_][A-Za-z_0-9]*)", src)):
                self.assertTrue(hasattr(lane, name), f"{app}: driver uses lane.{name}, which does not exist")


if __name__ == "__main__":
    unittest.main()
