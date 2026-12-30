"""ci/payload-alarm.py: red when the published package is more than 36 h behind main with relevant changes (2026-12-30)."""
import importlib.util
import os
import time
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
spec = importlib.util.spec_from_file_location("payload_alarm", os.path.join(HERE, "payload-alarm.py"))
pa = importlib.util.module_from_spec(spec)
spec.loader.exec_module(pa)
H = 3600


class Behind(unittest.TestCase):
    NOW = 1_800_000_000

    def test_stale_package_is_red(self):
        base = self.NOW - 100 * H   # the published package reflects main of 100 h ago
        red, age, sha = pa.behind(base, [(self.NOW - 90 * H, "a" * 40), (self.NOW - 2 * H, "b" * 40)], self.NOW, 36)
        self.assertTrue(red)
        self.assertEqual(sha, "a" * 40)   # the OLDEST unpublished relevant commit decides
        self.assertAlmostEqual(age, 90, 1)

    def test_a_recent_change_is_not_yet_red(self):
        red, age, _ = pa.behind(self.NOW - 100 * H, [(self.NOW - 30 * H, "c" * 40)], self.NOW, 36)
        self.assertFalse(red)

    def test_nothing_relevant_since_is_green_however_old_the_package(self):
        red, age, sha = pa.behind(self.NOW - 500 * H, [], self.NOW, 36)
        self.assertEqual((red, sha), (False, None))

    def test_a_change_already_in_the_package_does_not_count(self):
        red, _, sha = pa.behind(self.NOW - 10 * H, [(self.NOW - 50 * H, "d" * 40)], self.NOW, 36)
        self.assertEqual((red, sha), (False, None))

    def test_stamp_is_utc(self):
        self.assertEqual(pa.stamp_epoch("202612301710"), 1798650600)
        self.assertEqual(time.strftime("%Y%m%d%H%M", time.gmtime(pa.stamp_epoch("202612261742"))), "202612261742")


if __name__ == "__main__":
    unittest.main()
