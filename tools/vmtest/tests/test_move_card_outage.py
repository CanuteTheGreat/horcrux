import importlib.util
import os
import unittest

_p = os.path.join(os.path.dirname(__file__), "..", "scenarios", "migrate_move_card.py")
_s = importlib.util.spec_from_file_location("migrate_move_card", _p)
mc = importlib.util.module_from_spec(_s)
_s.loader.exec_module(mc)

BLIP = "138.4 1\n139.38 1\n140.36 0\n"


class Outage(unittest.TestCase):
    def test_log_ending_on_a_failure_is_not_yet_a_verdict(self):
        self.assertIsNone(mc.outage(BLIP, 100))

    def test_the_same_blip_once_it_recovered_is_a_short_outage(self):
        s = mc.outage(BLIP + "142.88 1\n146.4 1\n", 100)
        self.assertEqual(s, 3.5)

    def test_a_lockout_that_never_ends_stays_none(self):
        self.assertIsNone(mc.outage(BLIP + "142.88 0\n146.4 0\n", 100))


if __name__ == "__main__":
    unittest.main()
