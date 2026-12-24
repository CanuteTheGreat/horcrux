#!/usr/bin/env python3
"""Self-test of e2e_runner.py / e2e_timing.py (no browser, no server): a section that fails once and passes on its
second try is FLAKY and counted; one that fails twice is FAILED; a product error is never retried; the time scale
stretches limits and never shrinks them. Runs in the UI E2E job before the browser steps (about a second)."""
import os
import tempfile
import unittest

os.environ["E2E_TIME_SCALE"] = "2.5"

import e2e_runner as r  # noqa: E402
import e2e_timing as t  # noqa: E402


class RunnerTest(unittest.TestCase):
    def setUp(self):
        r.FLAKY.clear(); r.FAILED.clear(); r.RAN.clear()

    def test_pass_first_time(self):
        calls = []
        self.assertTrue(r.run_section("t.py", "ok", lambda: calls.append(1)))
        self.assertEqual((len(calls), r.FLAKY, r.FAILED), (1, [], []))

    def test_second_try_is_flaky_and_counted(self):
        calls, resets = [], []

        def body():
            calls.append(1)
            if len(calls) == 1:
                raise AssertionError("first try slipped")

        self.assertTrue(r.run_section("t.py", "flaky", body, before=lambda: resets.append(1)))
        self.assertEqual(len(calls), 2)
        self.assertEqual(len(resets), 2, "test data is reset before each try")
        self.assertEqual([(s, n) for s, n, _ in r.FLAKY], [("t.py", "flaky")])
        with tempfile.NamedTemporaryFile("r") as f:
            os.environ["E2E_FLAKY_FILE"] = f.name
            try:
                flaky = r.finish("t.py")
            finally:
                del os.environ["E2E_FLAKY_FILE"]
            self.assertEqual(len(flaky), 1)
            self.assertIn("needed a second try: AssertionError: first try slipped", f.read())

    def test_two_failures_fail(self):
        def body():
            raise AssertionError("always")

        self.assertFalse(r.run_section("t.py", "bad", body))
        with self.assertRaises(SystemExit):
            r.finish("t.py")

    def test_product_error_is_not_retried(self):
        calls, seen = [], []

        def body():
            calls.append(1)
            seen.append("unreachable executed")
            raise AssertionError("page broke")

        self.assertFalse(r.run_section("t.py", "panic", body, snapshot=lambda: len(seen),
                                       product_errors=lambda n: "wasm panic" if len(seen) > n else ""))
        self.assertEqual(len(calls), 1)
        self.assertEqual(r.FLAKY, [])

    def test_product_error_after_a_passing_body_fails_it(self):
        seen = []
        self.assertFalse(r.run_section("t.py", "quiet-panic", lambda: seen.append("x"), snapshot=lambda: 0,
                                       product_errors=lambda n: "panic" if seen else ""))

    def test_other_sections_still_run_after_a_failure(self):
        r.run_section("t.py", "a", lambda: (_ for _ in ()).throw(AssertionError("x")))
        r.run_section("t.py", "b", lambda: None)
        self.assertEqual([n for _, n in r.RAN], ["a", "b"])


class TimingTest(unittest.TestCase):
    def test_scale_stretches_and_never_shrinks(self):
        self.assertEqual(t.factor(), 2.5)
        self.assertEqual(t.scaled_ms(30000), 75000)
        self.assertEqual(t.scaled_secs(60), 150)

    def test_measure_is_at_least_one_when_clamped(self):
        os.environ.pop("E2E_TIME_SCALE")
        t._factor = None
        try:
            self.assertGreaterEqual(t.factor(), 1.0)
            self.assertLessEqual(t.factor(), t.MAX_SCALE)
        finally:
            os.environ["E2E_TIME_SCALE"] = "2.5"
            t._factor = None


if __name__ == "__main__":
    unittest.main()
