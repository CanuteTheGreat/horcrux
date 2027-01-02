"""ci/check-test-names.py reads every pass out of a job log, and nothing that did not pass."""
import importlib.util
import pathlib
import unittest

spec = importlib.util.spec_from_file_location("ctn", pathlib.Path(__file__).with_name("check-test-names.py"))
ctn = importlib.util.module_from_spec(spec)
spec.loader.exec_module(ctn)
T = "2027-01-02T13:35:23.8479716Z "


def log(*lines):
    return "\n".join(T + line for line in lines) + "\n"


class Passed(unittest.TestCase):
    def test_plain_ignored_and_masked_names(self):
        self.assertEqual(ctn.passed(log("test a::b ... ok", "test ***_login ... ok", "test c ... ignored, needs root",
                                        "test result: ok. 2 passed; 0 failed")), ["a::b", "admin_login"])

    def test_noise_after_the_status(self):
        self.assertEqual(ctn.passed(log("test a ... ok[h264 @ 0x1] x", "test result: ok. 1 passed")), ["a"])

    def test_a_program_prints_between_the_name_and_ok(self):
        self.assertEqual(ctn.passed(log("test a ... mount: /tmp/.tmph1BpfM: permission denied.",
                                        "       dmesg(1) may have more information after failed mount system call.", "ok",
                                        "test b ... ok", "test result: ok. 2 passed")), ["a", "b"])

    def test_a_failed_test_behind_noise_is_no_pass(self):
        with self.assertRaises(SystemExit):
            ctn.passed(log("test a ... mount: denied", "FAILED", "ok", "test result: ok. 1 passed"))

    def test_a_test_without_a_status_is_no_pass(self):
        with self.assertRaises(SystemExit):
            ctn.passed(log("test a ... mount: denied", "test b ... ok", "test result: ok. 2 passed"))


if __name__ == "__main__":
    unittest.main()
