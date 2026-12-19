"""installer-qa: static address validation in the shared installer (liveinst/system.py) must catch what a tired admin types.
QA run 2026-12-18 on the daily Horcrux ISO accepted: 10.0.2.15/0, 10.0.2.15/255.255.255.0, a gateway equal to the machine's own address, a
gateway equal to the network address and 169.254.5.5/16 (the dead range a real Patronus user ended up on); it answered a bare 192.168.1.1
with the misleading 'Prefix length must be 30 or smaller' and blamed the gateway for a loopback/multicast address."""
import os
import sys
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.join(HERE, "..", "overlay", "usr", "lib", "live-installer"))
from liveinst import system as S  # noqa: E402


class StaticAddress(unittest.TestCase):
    def test_good_addresses_stay_valid(self):
        for a in ("192.168.1.10/24", "10.0.2.15/24", "172.16.5.9/16", "10.1.1.1/8", "192.168.1.5/30"):
            self.assertIsNone(S.cidr_problem(a), a)

    def test_rejected_with_the_fix_in_the_message(self):
        want = {
            "192.168.1.1": "Add the prefix length",
            "192.168.1.1/24 ": "space",
            " 192.168.1.1/24": "space",
            "10.0.2.15/255.255.255.0": "prefix length",
            "10.0.2.15/0": "8 or larger",
            "10.0.2.15/7": "8 or larger",
            "169.254.5.5/16": "no DHCP answered",
            "127.0.0.1/8": "cannot be a host address",
            "224.0.0.5/24": "cannot be a host address",
            "0.0.0.0/8": "cannot be a host address",
            "10.0.2.15/32": "30 or smaller",
            "10.0.2.15/33": "CIDR",
            "10.0.2.255/24": "broadcast",
            "fd00::10/64": "IPv4",
        }
        for a, frag in want.items():
            p = S.cidr_problem(a)
            self.assertIsNotNone(p, f"{a!r} was accepted")
            self.assertIn(frag, p, f"{a!r}: {p}")

    def test_prefix_message_is_not_the_misleading_one(self):
        self.assertNotIn("30 or smaller", S.cidr_problem("192.168.1.1"))


class Gateway(unittest.TestCase):
    def test_good_gateway(self):
        self.assertIsNone(S.ip_problem("10.0.2.2", "10.0.2.15/24"))
        self.assertIsNone(S.ip_problem("10.0.2.2"))

    def test_bad_gateways(self):
        for g, frag in (("192.168.9.1", "inside"), ("10.0.2.15", "own address"), ("10.0.2.0", "network/broadcast"),
                        ("10.0.2.255", "network/broadcast"), ("nope", "Not a valid")):
            p = S.ip_problem(g, "10.0.2.15/24")
            self.assertIsNotNone(p, g)
            self.assertIn(frag, p, f"{g}: {p}")

    def test_dns_unaffected(self):
        self.assertIsNone(S.dns_problem("10.0.2.3 10.0.2.4"))
        self.assertIsNotNone(S.dns_problem("dns.google"))


if __name__ == "__main__":
    unittest.main()
