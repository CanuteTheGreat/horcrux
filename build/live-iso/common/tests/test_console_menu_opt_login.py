"""Gate harness: a console-menu option whose product has no IPv6 question must not leave the menu stuck, and the login probe must never
lock the harness out (lab failure a012c3cc2e: Patronus' menu has no IPv6 prompt; the unanswered optional dialog entry left the menu at
'Press Enter to return', option 3's keys were swallowed, the password was never reset, and web_login_code's 4 s retries of the resulting
401 reached the product's 5-failures-per-address lockout -> 429 for both probes)."""
import importlib.util
import os
import re
import types
import unittest
from unittest import mock

COMMON = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))


def load():
    sp = importlib.util.spec_from_file_location("hx_qt_opt", os.path.join(COMMON, "qemu-test.py"))
    m = importlib.util.module_from_spec(sp)
    sp.loader.exec_module(m)
    return m


class FakeVM:
    """serial stream the menu prints; expect_raw consumes like the real VM"""
    def __init__(self, stream):
        self.raw = stream.encode()
        self.sent = []

    def send(self, s):
        self.sent.append(s)

    def expect_raw(self, pat, timeout, consume=True):
        m = re.compile(pat.encode()).search(self.raw)
        if m and consume:
            self.raw = self.raw[m.end():]
        return m


IPV4 = "Interface to configure: IP configuration: IP address/prefix: "
DONE = "enp0s2: 10.77.0.1\nPress Enter to return to the menu"


class OptionalPrompt(unittest.TestCase):
    def setUp(self):
        self.qt = load()
        self.r = self.qt.Runner.__new__(self.qt.Runner)
        self.dlg = [("Interface to configure", "nic"), ("IP configuration", "s"), ("IP address/prefix", "a"), ("IPv6: \\(a\\)uto", "a", True)]

    def test_product_without_the_ipv6_prompt_returns_to_the_menu(self):
        vm = FakeVM(IPV4 + DONE + "\nEnter an option: ")
        t = self.r.opt(vm, "2", self.dlg)
        self.assertNotIn("missing prompt", t)
        self.assertEqual(vm.sent, ["2\r", "nic\r", "s\r", "a\r", "\r"])     # no IPv6 answer; the Enter that leaves the pager is sent

    def test_product_with_the_ipv6_prompt_gets_the_answer(self):
        vm = FakeVM(IPV4 + "IPv6: (a)uto, (s)tatic, (n)one [a]: " + DONE + "\nEnter an option: ")
        t = self.r.opt(vm, "2", self.dlg)
        self.assertNotIn("missing prompt", t)
        self.assertEqual(vm.sent, ["2\r", "nic\r", "s\r", "a\r", "a\r", "\r"])

    def test_required_prompt_still_reports_missing(self):
        vm = FakeVM("nothing useful")
        self.assertIn("<<missing prompt: Interface to configure>>", self.r.opt(vm, "2", self.dlg))


class LoginProbe(unittest.TestCase):
    def probe(self, codes):
        qt = load()
        r = qt.Runner.__new__(qt.Runner)
        r.P = {"web_user": "pxadmin"}
        calls = []

        def fake_http(*a, **k):
            calls.append(1)
            c = codes[min(len(calls) - 1, len(codes) - 1)]
            return 0, c, b"{}"
        with mock.patch.object(qt, "http", fake_http), mock.patch.object(qt.time, "sleep", lambda s: None), \
                mock.patch.object(qt.time, "time", mock.Mock(side_effect=iter(range(0, 10000, 1)))):
            return r.web_login_code("pw", 60), len(calls)

    def test_429_is_returned_at_once_never_retried(self):
        self.assertEqual(self.probe([429]), (429, 1))

    def test_401_is_reprobed_once_at_most(self):
        # every 401 counts toward the product's lockout (5 / 15 min): the harness may add at most one extra failure
        self.assertEqual(self.probe([401]), (401, 2))

    def test_restart_window_is_still_waited_out(self):
        self.assertEqual(self.probe([0, 0, 502, 200]), (200, 4))


if __name__ == "__main__":
    unittest.main()
