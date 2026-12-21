"""The console menu (header + options + prompt) must fit a 24-row console whatever alerts the header has: each alert wraps to 2 rows at
80 columns and three of them pushed the title off the top (patronus nightly 8602 console-menu-shown)."""
import io
import os
import sys
import unittest
from unittest import mock

sys.path.insert(0, os.path.join(os.path.dirname(os.path.dirname(os.path.abspath(__file__))), "overlay", "usr", "lib", "live-installer"))
try:
    from liveinst import consolemenu as CM
except Exception:  # noqa - environments without the installer's deps skip
    CM = None

LONG = "The LAN port enp0s2 has no address, so LAN clients cannot get one from this box and everything behind it is cut off for now."


@unittest.skipIf(CM is None, "consolemenu not importable here")
class Fits(unittest.TestCase):
    def render(self, alerts, nics=2):
        out = io.StringIO()
        c = CM.Console.__new__(CM.Console)
        c.out = out
        c.p = {"title": "Patronus", "network_mode": "wan-lan", "web_auth": "pam"}
        c.root = "/"
        c.init = None
        with mock.patch.object(CM.Console, "roles", lambda s: ("eth0", "eth1")), mock.patch.object(CM.Console, "opts", lambda s: []), \
             mock.patch.object(CM.Console, "mgmt", lambda s: None), mock.patch.object(CM.Console, "web_url", lambda s: "https://10.0.2.15"), \
             mock.patch.object(CM.Console, "alerts", lambda s: alerts), mock.patch.object(CM.Console, "items", lambda s: []), \
             mock.patch.object(CM.S, "list_nics", lambda: [{"name": f"eth{i}", "wifi": False} for i in range(nics)]), \
             mock.patch.object(CM.S, "read", lambda p, *a: "host"), mock.patch.object(CM.S, "nic_ip", lambda n: "10.0.0.1"), \
             mock.patch.object(CM.ND, "addr_text", lambda x: x), mock.patch.object(CM.ND, "link_facts", lambda n: {"link": True}), \
             mock.patch.object(CM.ND, "fmt_speed", lambda lf: "1G"):
            c.show_menu()
        rows = 0
        for line in out.getvalue().split("\n")[:-1]:
            rows += 1 + max(0, (len(line) - 1) // 80)
        return rows + 1, out.getvalue()      # + the prompt row

    def test_fits_with_alerts(self):
        for n_alerts in (0, 1, 2, 3):
            for nics in (1, 2):
                rows, txt = self.render([LONG] * n_alerts, nics)
                self.assertLessEqual(rows, 24, (n_alerts, nics, rows))
                self.assertIn("console menu", "\n".join(txt.split("\n")[:2]))


if __name__ == "__main__":
    unittest.main()
