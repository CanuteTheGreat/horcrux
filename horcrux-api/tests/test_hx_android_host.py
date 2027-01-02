import unittest
import hx_android_host as H

OURS = "solutions.errant.horcrux"


def fake_adb(titles, log):
    it = iter(titles)
    state = {"t": ""}

    def adb(*a):
        log.append(a)
        if a[:3] == ("shell", "dumpsys", "window"):
            state["t"] = next(it, "")
            return f"  mCurrentFocus=Window{{abc u0 {state['t']}}}\n" if state["t"] else ""
        return ""
    return adb


class T(unittest.TestCase):
    def setUp(self):
        H.SYSTEM_ANRS.clear(); H.OWN_ANR_DIALOGS.clear()

    def test_system_anr_is_closed_and_step_repeated(self):
        log, runs = [], []
        adb = fake_adb(["Application Not Responding: com.android.systemui", "", f"{OURS}/{OURS}.MainActivity", ""], log)
        r = H.retrying(adb, OURS, lambda: runs.append(1) or len(runs), sleep=lambda s: None)
        self.assertEqual(len(H.SYSTEM_ANRS), 1)
        self.assertGreaterEqual(len(runs), 2)          # repeated after the dialog
        self.assertIn(("shell", "input", "keyevent", "KEYCODE_BACK"), log)

    def test_own_anr_is_never_closed(self):
        log = []
        adb = fake_adb([f"Application Not Responding: {OURS}"] * 6, log)
        self.assertFalse(H.close_system_anr(adb, OURS, sleep=lambda s: None))
        self.assertEqual(H.SYSTEM_ANRS, [])
        self.assertEqual(len(H.OWN_ANR_DIALOGS), 1)
        self.assertNotIn(("shell", "input", "keyevent", "KEYCODE_BACK"), log)

    def test_three_system_anrs_end_the_run_as_not_run(self):
        log = []
        adb = fake_adb(["Application Not Responding: com.android.systemui"] * 5, log)
        with self.assertRaises(SystemExit) as e:
            for _ in range(3):
                H.close_system_anr(adb, OURS, sleep=lambda s: None)
        self.assertEqual(e.exception.code, 75)

    def test_no_dialog_no_repeat(self):
        runs = []
        adb = fake_adb([], [])
        H.retrying(adb, OURS, lambda: runs.append(1), sleep=lambda s: None)
        self.assertEqual(len(runs), 1)
        self.assertEqual(H.SYSTEM_ANRS, [])


if __name__ == "__main__":
    unittest.main()
