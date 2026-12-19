"""installer-qa: console option 2 must not turn a wrong key into DHCP (found by the tired-sysadmin QA run, 2026-12-18)."""
import io
import os
import sys
import unittest
from unittest.mock import patch

COMMON = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
sys.path.insert(0, os.path.join(COMMON, "overlay", "usr", "lib", "live-installer"))
from liveinst import consolemenu as CM  # noqa: E402
from liveinst import system as S  # noqa: E402

FW = {"name": "patronus", "title": "Patronus", "network_mode": "wan-lan", "services": ["dhcpcd"], "web_scheme": "https", "web_port": 443}


class WrongKeyAtOption2(unittest.TestCase):
    """installer-qa: console option 2 treated ANY key other than s as DHCP (and any key other than s/n as IPv6 auto) with no message."""
    def run_set_ip(self, answers):
        it = iter(answers)
        out = io.StringIO()
        c = CM.Console(FW, inp=lambda p="": next(it), out=out, root="/")
        c.init = "openrc"
        got = {}
        c.apply_ip = lambda nm, cfg, v6="auto", v6a="": got.update(nm=nm, cfg=cfg, v6=v6)
        with patch.object(S, "list_nics", lambda: [{"name": "enp2s0", "wifi": False}]):
            c.set_ip("enp2s0")
        return got, out.getvalue()

    def test_wrong_key_asks_again_instead_of_picking_dhcp(self):
        got, text = self.run_set_ip(["2", "x", "s", "192.168.1.5/24", "192.168.1.1", "", "a"])
        self.assertEqual(got["cfg"][0], "static")
        self.assertEqual(got["cfg"][1], "192.168.1.5/24")
        self.assertIn("Type one of: d, s", text)

    def test_wrong_ipv6_key_asks_again(self):
        got, text = self.run_set_ip(["d", "y", "n"])
        self.assertEqual(got["v6"], "none")
        self.assertIn("Type one of: a, s, n", text)

    def test_enter_keeps_the_defaults(self):
        got, _ = self.run_set_ip(["", ""])
        self.assertEqual((got["cfg"][0], got["v6"]), ("dhcp", "auto"))


class WebLoginText(unittest.TestCase):
    """installer-qa: option 9 said 'login: admin' on a PAM product where the only account is the user the admin chose (admin is reserved)."""
    def con(self, groups, auth="pam"):
        import tempfile
        d = tempfile.mkdtemp()
        os.makedirs(os.path.join(d, "etc"))
        open(os.path.join(d, "etc/group"), "w").write(groups)
        return CM.Console(dict(FW, web_auth=auth, web_admin_group="horcrux-admin"), inp=lambda p="": "", out=io.StringIO(), root=d + "/")

    def test_names_the_real_users(self):
        c = self.con("root:x:0:\nwheel:x:10:sysop\nhorcrux-admin:x:990:sysop,bob\n")
        self.assertEqual(c.web_login_text(), "sysop, bob")

    def test_never_admin_on_pam(self):
        self.assertNotEqual(self.con("wheel:x:10:\n").web_login_text(), "admin")

    def test_built_in_admin_when_not_pam(self):
        self.assertEqual(self.con("wheel:x:10:\n", auth="builtin").web_login_text(), "admin")


if __name__ == "__main__":
    unittest.main()
