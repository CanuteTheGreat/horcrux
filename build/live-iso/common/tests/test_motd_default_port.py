"""Nightly 17236 (server-openrc-aarch64): the installed motd of a fresh install prints `Web UI : https://host/` (443 is the default since 86d72bf8) and
the gate demanded `https://host:<port>`. The gate must accept the default-port form AND an explicit port, and still refuse a missing address."""
import os
import re
import unittest

COMMON = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
SRC = open(os.path.join(COMMON, "login_text.py"), encoding="utf-8").read()   # the gate predicate lives here; test_login_text_from_product.py feeds it the real motd


class MotdWebLine(unittest.TestCase):
    def pat(self):
        m = re.search(r're\.search\(r"(Web UI\\s\*:[^"]+)", motd\)', SRC)
        self.assertIsNotNone(m, "web address check not found")
        return re.compile(m.group(1))

    def test_default_port_and_explicit_port(self):
        p = self.pat()
        self.assertTrue(p.search("  Web UI  : https://horcrux-t1.test.lan/\n  Help"))
        self.assertTrue(p.search("  Web UI  : https://10.0.2.15:8006\n  Help"))

    def test_missing_or_broken_address_is_refused(self):
        p = self.pat()
        self.assertFalse(p.search("  Role    : hypervisor\n  Help    : horcrux --help"))
        self.assertFalse(p.search("  Web UI  : https://<this-host>/\n"))
        self.assertFalse(p.search("  Web UI  : http://host/\n"))


if __name__ == "__main__":
    unittest.main()
