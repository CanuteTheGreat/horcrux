import importlib.util
import os
import unittest

spec = importlib.util.spec_from_file_location("g", os.path.join(os.path.dirname(os.path.abspath(__file__)), "vmt-case-guard.py"))
g = importlib.util.module_from_spec(spec)
spec.loader.exec_module(g)

SSH = "junk\nFAILED migrate-move-card-good (Timeout: hx: ssh not reachable within 900s)\n"
SSH2 = "FAILED migrate-move-card-netvm_down (Timeout: hx: ssh not reachable within 900s)\n"
CHECK = "FAILED migrate-move-card-good (check confirmed-through-the-network-vm failed)\n"


class Guard(unittest.TestCase):
    def test_first_setup_error_goes_on_and_is_remembered(self):
        rc, new, _ = g.decide(SSH, "", "good")
        self.assertEqual(rc, 0)
        self.assertTrue(new)

    def test_same_setup_error_twice_stops(self):
        _, new, _ = g.decide(SSH, "", "good")
        rc, _, say = g.decide(SSH2, new, "netvm_down")
        self.assertEqual(rc, 3)
        self.assertIn("two cases in a row", say)

    def test_other_seconds_still_the_same_error(self):
        _, new, _ = g.decide(SSH, "", "good")
        self.assertEqual(g.decide(SSH2.replace("900", "120"), new, "x")[0], 3)

    def test_a_failed_check_is_not_a_setup_error(self):
        self.assertEqual(g.decide(CHECK, "", "good"), (0, None, ""))
        _, new, _ = g.decide(SSH, "", "good")
        self.assertEqual(g.decide(CHECK, new, "x")[:2], (0, None))      # clears the state

    def test_a_pass_clears_the_state(self):
        _, new, _ = g.decide(SSH, "", "good")
        self.assertEqual(g.decide("ALL PASS migrate-move-card-x\n", new, "x")[:2], (0, None))

    def test_a_different_setup_error_goes_on(self):
        _, new, _ = g.decide(SSH, "", "good")
        rc, new2, _ = g.decide("FAILED t (QEMU exited while waiting for ssh)\n", new, "x")
        self.assertEqual(rc, 0)
        self.assertNotEqual(new, new2)


if __name__ == "__main__":
    unittest.main()
