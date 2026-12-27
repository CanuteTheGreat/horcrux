"""Nightly gnome-light-openrc shard 5/5: `web-ui-root None / -> 0 (28 bytes)` right after /api/health answered 200. The single `/` request had no
retry, so a transport failure (code 0) failed the image. The step must re-ask while the transport fails, print guest diagnostics if it never
answers, and keep judging a real HTTP answer exactly as before (200 and a body with '<')."""
import os
import re
import unittest

COMMON = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
SRC = open(os.path.join(COMMON, "qemu-test.py"), encoding="utf-8").read()


class WebRootRace(unittest.TestCase):
    def block(self):
        i = SRC.index('sc, code, body = http(FWD_WEB, "/")\n')
        j = SRC.index('self.step("web-ui-root"', i)
        return SRC[i:j]

    def test_retries_only_on_transport_failure(self):
        b = self.block()
        # the re-ask runs on boot PROGRESS (bootwait), never on a fixed number of seconds; only a transport failure (code 0) is re-asked
        self.assertIn("bootwait.wait_until(_root", b)
        self.assertIn("return r if r[1] != 0 else None", b)
        self.assertNotRegex(b, r"time\.time\(\) < \w+")

    def test_diagnostics_when_it_never_answers(self):
        self.assertIn("web_down_diag_cmd", self.block())

    def test_assertion_not_weakened(self):
        self.assertRegex(SRC, r'self\.step\("web-ui-root", code == 200 and b"<" in body,')


if __name__ == "__main__":
    unittest.main()
