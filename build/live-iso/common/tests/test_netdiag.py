"""Setup redundancy: port probes, dhcpcd.conf layout, role roaming by MAC, status text, support bundle (liveinst/netdiag.py, netfix.py,
consolemenu.py option 1/2/16, system.py self-test).

Run: python3 -m unittest discover -s build/live-iso/common/tests   (Python >= 3.11)
"""
import io
import json
import os
import re
import socket
import struct
import sys
import tarfile
import tempfile
import unittest
from unittest.mock import patch

HERE = os.path.dirname(os.path.abspath(__file__))
COMMON = os.path.join(HERE, "..")
sys.path.insert(0, os.path.join(COMMON, "overlay", "usr", "lib", "live-installer"))
from liveinst import consolemenu as CM  # noqa: E402
from liveinst import netdiag as ND  # noqa: E402
from liveinst import netfix as NF  # noqa: E402
from liveinst import system as S  # noqa: E402

# what akfirewall had: the installer's interface block, then a denyinterfaces BELOW it (dhcpcd ignores that) and no noipv4ll
BROKEN = """# written by live-installer
duid
persistent

interface enp2s0
static ip_address=192.168.1.1/24

# BEGIN patronus-managed
denyinterfaces enp2s0
# END patronus-managed
"""
FW = {"name": "patronus", "title": "Patronus", "network_mode": "wan-lan", "services": ["dhcpcd"], "web_scheme": "https", "web_port": 443}
HX = dict(FW, name="horcrux", title="Horcrux", network_mode="management")


def offer_frame(xid, server="10.0.0.1", offer="10.0.0.197", typ=2):
    opts = b"\x35\x01" + bytes([typ]) + b"\x36\x04" + socket.inet_aton(server) + b"\x03\x04" + socket.inet_aton(server) + b"\x33\x04" + struct.pack("!I", 3600) + b"\xff"
    bootp = struct.pack("!BBBBIHH4s4s4s4s16s64s128s", 2, 1, 6, 0, xid, 0, 0x8000, b"\0" * 4, socket.inet_aton(offer), b"\0" * 4, b"\0" * 4, b"\0" * 16, b"", b"")
    pay = bootp + ND.MAGIC + opts
    udp = struct.pack("!HHHH", 67, 68, 8 + len(pay), 0) + pay
    ip = struct.pack("!BBHHHBBH4s4s", 0x45, 0, 20 + len(udp), 1, 0, 64, 17, 0, socket.inet_aton(server), b"\xff" * 4)
    return b"\xaa" * 6 + b"\xbb" * 6 + b"\x08\x00" + ip + udp


class DhcpcdLayout(unittest.TestCase):
    def test_broken_layout_is_fixed_global_and_below_scope_deny_removed(self):
        n = ND.dhcpcd_normalise(BROKEN, deny=["enp2s0"])
        lines = n.splitlines()
        first_scope = next(i for i, l in enumerate(lines) if l.startswith("interface "))
        glob = lines[:first_scope]
        self.assertIn("noipv4ll", glob)
        self.assertTrue(any(l.startswith("denyinterfaces") and "enp2s0" in l for l in glob), n)
        self.assertFalse(any(l.startswith("denyinterfaces") for l in lines[first_scope:]), n)
        self.assertIn("static ip_address=192.168.1.1/24", n)
        self.assertEqual(ND.dhcpcd_problems(n, ["enp2s0"]), [])

    def test_the_broken_layout_is_reported_in_plain_words(self):
        p = ND.dhcpcd_problems(BROKEN, ["enp2s0"])
        self.assertTrue(any("below an interface block" in x for x in p), p)
        self.assertTrue(any("noipv4ll" in x for x in p), p)

    def test_names_below_a_scope_are_moved_even_when_the_caller_passes_none(self):
        n = ND.dhcpcd_normalise(BROKEN)
        self.assertEqual(ND.dhcpcd_problems(n, ["enp2s0"]), [])

    def test_idempotent(self):
        once = ND.dhcpcd_normalise(BROKEN, deny=["enp2s0"])
        self.assertEqual(ND.dhcpcd_normalise(once, deny=["enp2s0"]), once)
        self.assertEqual(once.count("denyinterfaces"), 1)
        self.assertEqual(once.count("noipv4ll"), 1)

    def test_roles_change_rebuilds_our_block_not_accumulates(self):
        a = ND.dhcpcd_normalise("duid\n", deny=["enp2s0"])
        b = ND.dhcpcd_normalise(a, deny=["enp3s0"])
        self.assertIn("denyinterfaces enp3s0", b)
        self.assertNotIn("enp2s0", b)

    def test_the_patronus_managed_global_block_is_respected_not_duplicated(self):
        t = "# BEGIN patronus-managed\nnoipv4ll\ndenyinterfaces enp2s0\n# END patronus-managed\nduid\n\ninterface enp1s0\nstatic ip_address=10.0.0.5/24\n"
        self.assertEqual(ND.dhcpcd_normalise(t, deny=["enp2s0"]), t)

    def test_console_menu_block_stays_in_one_piece(self):
        t = "duid\n\n" + CM.dhcpcd_block("enp2s0", "static", "192.168.1.1/24")
        n = ND.dhcpcd_normalise(t, deny=["enp2s0"])
        self.assertLess(n.index(ND.MARK_E), n.index("# BEGIN console-menu enp2s0"))
        self.assertEqual(CM.strip_iface_stanza(n, "enp2s0").count("# BEGIN console-menu"), 0)
        self.assertIn("denyinterfaces enp2s0", CM.strip_iface_stanza(n, "enp2s0"))     # option 2 again keeps the global block

    def test_dhcp_only_file_without_a_deny_is_left_alone(self):
        t = "duid\npersistent\n"
        self.assertEqual(ND.dhcpcd_normalise(t), t)

    def test_static_iface_reader(self):
        self.assertEqual(ND.static_ifaces(BROKEN), {"enp2s0": "192.168.1.1/24"})


class Probe(unittest.TestCase):
    def test_discover_frame_is_a_valid_broadcast_dhcp_discover(self):
        f = ND.frame_discover("52:54:00:00:00:02", 0x1234)
        self.assertEqual(f[:6], b"\xff" * 6)
        self.assertEqual(f[12:14], b"\x08\x00")
        self.assertEqual(ND._csum(f[14:34]), 0)                      # IP header checksum verifies
        self.assertEqual(struct.unpack("!HH", f[34:38]), (68, 67))
        self.assertIn(b"\x35\x01\x01", f)                           # message type DISCOVER
        self.assertEqual(f[42 + 28:42 + 34], bytes.fromhex("525400000002"))

    def test_offer_parsing(self):
        o = ND.parse_offer(offer_frame(77), 77)
        self.assertEqual((o["server"], o["offer"], o["router"], o["lease"]), ("10.0.0.1", "10.0.0.197", "10.0.0.1", 3600))

    def test_other_transaction_or_non_offer_is_ignored(self):
        self.assertIsNone(ND.parse_offer(offer_frame(77), 78))
        self.assertIsNone(ND.parse_offer(offer_frame(77, typ=6), 77))        # NAK
        self.assertIsNone(ND.parse_offer(b"\0" * 20, 77))

    def test_probe_reports_an_upstream_and_ignores_our_own_server(self):
        frames = [offer_frame(5, server="10.77.0.1"), offer_frame(5, server="10.0.0.1")]

        class Sock:
            def __init__(s, *a): s.q = list(frames)
            def bind(s, a): pass
            def settimeout(s, t): pass
            def send(s, b): return len(b)
            def recv(s, n):
                if s.q:
                    return s.q.pop(0)
                raise socket.timeout()
            def close(s): pass
        with patch.object(ND, "read", return_value="52:54:00:00:00:02"), patch.object(ND.socket, "socket", Sock), \
                patch.object(ND.os, "urandom", return_value=struct.pack("!I", 5)):
            r = ND.probe_dhcp("enp1s0", 2.0, ours={"10.77.0.1"})
            self.assertTrue(r["seen"])
            self.assertEqual(r["server"], "10.0.0.1")
        frames[:] = [offer_frame(5, server="10.77.0.1")]
        with patch.object(ND, "read", return_value="52:54:00:00:00:02"), patch.object(ND.socket, "socket", Sock), \
                patch.object(ND.os, "urandom", return_value=struct.pack("!I", 5)), patch.object(ND.time, "time", side_effect=[0, 0, 0, 0.1, 5, 5, 5, 5, 5]):
            r = ND.probe_dhcp("enp2s0", 2.0, ours={"10.77.0.1"})
            self.assertFalse(r["seen"])
            self.assertTrue(r["ours"])


class Advice(unittest.TestCase):
    def ports(self, wan_up, lan_up, wan_link=True, lan_link=True, lan_ip="192.168.1.1/24"):
        return [{"name": "enp1s0", "link": wan_link, "upstream": wan_up, "server": "10.0.0.1" if wan_up else "", "ip": "10.0.0.197/24"},
                {"name": "enp2s0", "link": lan_link, "upstream": lan_up, "server": "10.0.0.1" if lan_up else "", "ip": lan_ip}]

    def test_swapped_cables_are_called_out_with_the_fix(self):
        probs, sug = ND.advise(self.ports(False, True), "enp1s0", "enp2s0")
        self.assertTrue(any("LAN port enp2s0" in x and "swapped" in x for x in probs), probs)
        self.assertEqual(sug, {"wan": "enp2s0"})
        self.assertTrue(any("option 1" in x and "swap" in x for x in probs), probs)

    def test_wan_without_upstream(self):
        probs, _ = ND.advise(self.ports(False, False), "enp1s0", "enp2s0")
        self.assertTrue(any("WAN port enp1s0" in x and "no DHCP server" in x for x in probs), probs)

    def test_static_wan_is_not_blamed_for_having_no_dhcp(self):
        probs, _ = ND.advise(self.ports(False, False), "enp1s0", "enp2s0", wan_static=True)
        self.assertEqual(probs, [])

    def test_healthy(self):
        self.assertEqual(ND.advise(self.ports(True, False), "enp1s0", "enp2s0", lan_dhcp_server=True)[0], [])

    def test_lan_without_an_address_and_dead_dhcp_server(self):
        probs, _ = ND.advise(self.ports(True, False, lan_ip=""), "enp1s0", "enp2s0")
        self.assertTrue(any("no address" in x for x in probs))
        probs, _ = ND.advise(self.ports(True, False), "enp1s0", "enp2s0", lan_dhcp_server=False)
        self.assertTrue(any("not listening" in x for x in probs))

    def test_console_words_are_quote_free_and_never_a_169_254_url(self):
        every = []
        for args in [(self.ports(False, True), "enp1s0", "enp2s0"), (self.ports(False, False, False, False, ""), "enp1s0", "enp2s0")]:
            every += ND.advise(*args, lan_dhcp_server=False)[0]
        every += [ND.addr_text("169.254.40.168/16"), ND.addr_text("")]
        for t in every:
            self.assertNotIn("'", t)
            self.assertNotIn('"', t)
            self.assertNotRegex(t, r"https?://169\.254")
        self.assertEqual(ND.addr_text("169.254.40.168/16").split(" (")[0], "no address")


class RolesByMac(unittest.TestCase):
    REC = {"WAN": {"name": "enp1s0", "mac": "aa:aa:aa:aa:aa:01"}, "LAN": {"name": "enp2s0", "mac": "aa:aa:aa:aa:aa:02"}}

    def test_unchanged(self):
        self.assertEqual(ND.remap_roles(self.REC, {"enp1s0": "aa:aa:aa:aa:aa:01", "enp2s0": "aa:aa:aa:aa:aa:02"}),
                         ({"WAN": "enp1s0", "LAN": "enp2s0"}, []))

    def test_names_changed_after_install_follow_the_mac(self):
        r = ND.remap_roles(self.REC, {"enp3s0": "AA:AA:AA:AA:AA:01", "enp4s0": "aa:aa:aa:aa:aa:02"})
        self.assertEqual(r, ({"WAN": "enp3s0", "LAN": "enp4s0"}, []))

    def test_swapped_names_follow_the_mac(self):
        r = ND.remap_roles(self.REC, {"enp1s0": "aa:aa:aa:aa:aa:02", "enp2s0": "aa:aa:aa:aa:aa:01"})
        self.assertEqual(r[0], {"WAN": "enp2s0", "LAN": "enp1s0"})

    def test_a_replaced_nic_is_reported_not_guessed(self):
        r = ND.remap_roles(self.REC, {"enp1s0": "aa:aa:aa:aa:aa:01", "enp2s0": "bb:bb:bb:bb:bb:09"})
        self.assertEqual(r, ({"WAN": "enp1s0"}, ["LAN"]))


class NetfixRun(unittest.TestCase):
    def root(self, toml, dh, ports):
        d = tempfile.mkdtemp()
        for rel, t in (("etc/patronus/patronus.toml", toml), ("etc/dhcpcd.conf", dh), ("etc/live-installer/ports.json", ports)):
            os.makedirs(os.path.dirname(os.path.join(d, rel)), exist_ok=True)
            open(os.path.join(d, rel), "w").write(t)
        os.makedirs(os.path.join(d, "sys/class/net"))
        return d

    TOML = '[network]\nwan_interface = "enp1s0"\nlan_interface = "enp2s0"\n'

    def test_renamed_ports_and_broken_layout_are_repaired_and_a_lost_one_is_named(self):
        ports = json.dumps({"WAN": {"name": "enp1s0", "mac": "aa:aa:aa:aa:aa:01"}, "LAN": {"name": "enp2s0", "mac": "aa:aa:aa:aa:aa:02"}})
        d = self.root(self.TOML, BROKEN, ports)
        out = NF.run(FW, root=d, present={"enp5s0": "aa:aa:aa:aa:aa:01", "enp6s0": "aa:aa:aa:aa:aa:02"}, log=lambda x: None)
        toml = open(os.path.join(d, "etc/patronus/patronus.toml")).read()
        self.assertIn('wan_interface = "enp5s0"', toml)
        self.assertIn('lan_interface = "enp6s0"', toml)
        dh = open(os.path.join(d, "etc/dhcpcd.conf")).read()
        self.assertIn("interface enp6s0", dh)
        self.assertNotIn("enp2s0", dh)
        self.assertEqual(ND.dhcpcd_problems(dh, ["enp6s0"]), [])
        self.assertEqual(out["problems"], [])
        rec = json.load(open(os.path.join(d, "etc/live-installer/ports.json")))
        self.assertEqual(rec["LAN"]["name"], "enp6s0")
        again = NF.run(FW, root=d, present={"enp5s0": "aa:aa:aa:aa:aa:01", "enp6s0": "aa:aa:aa:aa:aa:02"}, log=lambda x: None)
        self.assertEqual(again["changed"], [])                                # second boot: nothing to do

    def test_a_missing_nic_is_a_plain_message_with_the_fix(self):
        ports = json.dumps({"WAN": {"name": "enp1s0", "mac": "aa:aa:aa:aa:aa:01"}, "LAN": {"name": "enp2s0", "mac": "aa:aa:aa:aa:aa:02"}})
        d = self.root(self.TOML, "duid\n", ports)
        out = NF.run(FW, root=d, present={"enp1s0": "aa:aa:aa:aa:aa:01"}, log=lambda x: None)
        self.assertTrue(any("LAN" in x and "Console option 1" in x for x in out["problems"]), out)
        for x in out["problems"]:
            self.assertNotIn("'", x)

    def test_horcrux_management_mode_only_normalises(self):
        d = tempfile.mkdtemp()
        os.makedirs(os.path.join(d, "etc"))
        open(os.path.join(d, "etc/dhcpcd.conf"), "w").write("duid\n")
        out = NF.run(HX, root=d, present={"enp1s0": "aa"}, log=lambda x: None)
        self.assertEqual(out, {"changed": [], "problems": [], "roles": {}})

    def test_both_inits_ship_the_service(self):
        init = open(os.path.join(COMMON, "overlay/etc/init.d/live-netfix")).read()
        unit = open(os.path.join(COMMON, "overlay/usr/lib/systemd/system/live-netfix.service")).read()
        self.assertIn("liveinst.netfix", init)
        self.assertIn("liveinst.netfix", unit)
        self.assertIn("before dhcpcd", init)
        self.assertIn("Before=network-pre.target dhcpcd.service", unit)
        self.assertNotIn("DefaultDependencies=no", unit)          # a normal service: early-boot units cause ordering cycles
        from liveinst import initsys
        self.assertEqual(initsys.UNIT_MAP["live-netfix"], ("live-netfix.service",))
        self.assertTrue(os.access(os.path.join(COMMON, "overlay/etc/init.d/live-netfix"), os.X_OK))


class Console(unittest.TestCase):
    def con(self, prof=FW, answers=(), root="/"):
        it = iter(answers)
        out = io.StringIO()
        c = CM.Console(prof, inp=lambda p="": next(it), out=out, root=root)
        c.init = "openrc"
        return c, out

    def test_static_address_sticks_and_dhcpcd_conf_is_in_the_layout_dhcpcd_reads(self):
        d = tempfile.mkdtemp()
        os.makedirs(os.path.join(d, "etc/patronus"))
        open(os.path.join(d, "etc/patronus/patronus.toml"), "w").write('[network]\nwan_interface = "enp1s0"\nlan_interface = "enp2s0"\n')
        open(os.path.join(d, "etc/dhcpcd.conf"), "w").write(BROKEN)
        c, out = self.con(root=d + "/")
        ran = []

        def fake_sh(cmd, timeout=60):
            ran.append(cmd)
            return 0, ""
        state = {"ip": ""}
        with patch.object(S, "sh", fake_sh), patch.object(ND, "sh", fake_sh), patch.object(S, "nic_ip", lambda n: state["ip"]), \
                patch.object(ND, "global_ip", lambda n: (state["ip"], False)):
            state["ip"] = "192.168.1.1/24"
            self.assertTrue(c.apply_ip("enp2s0", ("static", "192.168.1.1/24", "", "")))
        conf = open(os.path.join(d, "etc/dhcpcd.conf")).read()
        self.assertEqual(ND.dhcpcd_problems(conf, ["enp2s0"]), [])
        self.assertEqual(conf.count("BEGIN console-menu enp2s0"), 1)
        self.assertIn(["rc-service", "dhcpcd", "restart"], ran)                       # the manager is told
        self.assertLess(ran.index(["rc-service", "dhcpcd", "restart"]), ran.index(["ip", "addr", "replace", "192.168.1.1/24", "dev", "enp2s0"]))
        self.assertIn("OK:", out.getvalue())

    def test_a_failed_address_says_exactly_what_failed_and_the_fix(self):
        c, out = self.con()
        with patch.object(ND, "global_ip", lambda n: ("", True)), patch.object(S, "sh", lambda *a, **k: (0, "")):
            ok, text = c.verify_ip("enp2s0", ("static", "192.168.1.1/24", "", ""), ["denyinterfaces for enp2s0 is below an interface block, where dhcpcd ignores it"])
        self.assertFalse(ok)
        self.assertIn("does not have 192.168.1.1/24", text)
        self.assertIn("below an interface block", text)
        self.assertIn("option 16", text)
        self.assertNotIn("'", text)

    def test_dhcp_answer_missing_on_a_lan_port_says_to_use_a_fixed_address(self):
        c, out = self.con()
        with patch.object(ND, "global_ip", lambda n: ("", False)), patch.object(S, "sh", lambda *a, **k: (0, "")), patch.object(c, "lan_ports", lambda: ["enp2s0"]):
            ok, text = c.verify_ip("enp2s0", ("dhcp", "", "", ""))
        self.assertFalse(ok)
        self.assertIn("fixed address", text)

    def test_role_check_warns_loudly_and_offers_the_swap(self):
        c, out = self.con(answers=["y"])
        c._probes = {"enp1s0": {"seen": False, "server": "", "error": ""}, "enp2s0": {"seen": True, "server": "10.0.0.1", "error": ""}}
        with patch.object(S, "carrier", lambda n: True), patch.object(S, "read", lambda p, d="": ""):
            self.assertEqual(c.role_check("enp1s0", "enp2s0"), ("enp2s0", "enp1s0"))
        self.assertIn("WARNING", out.getvalue())
        self.assertIn("swapped", out.getvalue())

    def test_role_check_can_be_declined_without_changing_anything(self):
        c, out = self.con(answers=["n", "n"])
        c._probes = {"enp1s0": {"seen": False, "server": "", "error": ""}, "enp2s0": {"seen": True, "server": "10.0.0.1", "error": ""}}
        with patch.object(S, "carrier", lambda n: True), patch.object(S, "read", lambda p, d="": ""):
            self.assertEqual(c.role_check("enp1s0", "enp2s0"), (None, None))

    def test_role_check_quiet_when_all_is_well(self):
        c, out = self.con()
        c._probes = {"enp1s0": {"seen": True, "server": "10.0.0.1", "error": ""}, "enp2s0": {"seen": False, "server": "", "error": ""}}
        with patch.object(S, "carrier", lambda n: True), patch.object(S, "read", lambda p, d="": ""):
            self.assertEqual(c.role_check("enp1s0", "enp2s0"), ("enp1s0", "enp2s0"))
        self.assertEqual(out.getvalue(), "")

    def test_probe_note_words(self):
        c, _ = self.con()
        self.assertIn("YES (10.0.0.1)", c.probe_note("a", {"a": {"seen": True, "server": "10.0.0.1"}}))
        self.assertIn("upstream DHCP: no", c.probe_note("a", {"a": {"seen": False}}))
        self.assertIn("unknown", c.probe_note("a", {"a": {"seen": False, "error": "needs root"}}))

    def test_the_menu_lists_the_network_status_item_for_both_products(self):
        for prof in (FW, HX):
            c, out = self.con(prof)
            self.assertIn(("16", "Network status, repair and support bundle"), c.MENU)

    def test_alerts_name_lan_without_address_and_a_ghost_port(self):
        d = tempfile.mkdtemp()
        os.makedirs(os.path.join(d, "etc/patronus"))
        open(os.path.join(d, "etc/patronus/patronus.toml"), "w").write('[network]\nwan_interface = "enp1s0"\nlan_interface = "enp2s0"\n')
        c, _ = self.con(root=d + "/")
        with patch.object(S, "list_nics", lambda: [{"name": "enp1s0", "wifi": False}, {"name": "enp2s0", "wifi": False}]), \
                patch.object(S, "nic_ip", lambda n: "169.254.40.168/16" if n == "enp2s0" else "10.0.0.5/24"):
            a = c.alerts()
        self.assertTrue(any("LAN port enp2s0 has no address" in x for x in a), a)
        with patch.object(S, "list_nics", lambda: [{"name": "enp1s0", "wifi": False}]), patch.object(S, "nic_ip", lambda n: "10.0.0.5/24"):
            a = c.alerts()
        self.assertTrue(any("no such port" in x and "Option 1" in x for x in a), a)

    def test_horcrux_checks_the_web_ui_not_the_lan_dhcp_server(self):
        c, out = self.con(HX)
        rows = [{"name": "enp1s0", "role": "", "wifi": False, "mac": "aa", "link": True, "speed": 1000, "duplex": "full", "ip": "10.0.0.9/24",
                 "link_local": False, "upstream": True, "server": "10.0.0.1", "probe_error": ""}]
        c.inp = lambda p="": ""
        with patch.object(ND, "collect", lambda *a, **k: rows), patch.object(S, "list_nics", lambda: [{"name": "enp1s0", "wifi": False}]), \
                patch.object(c, "web_answers", lambda: (True, "https://10.0.0.9/ answers (200)")), patch.object(ND, "save_state", lambda *a: None), \
                patch.object(S, "read", lambda p, d="": ""):
            c.netstatus()
        t = out.getvalue()
        self.assertIn("Web UI: https://10.0.0.9/ answers", t)
        self.assertNotIn("LAN DHCP server", t)
        self.assertIn("1000 Mb/s full", t)
        self.assertIn("upstream DHCP: yes", t)


class Bundle(unittest.TestCase):
    def test_secrets_are_redacted_and_the_file_is_private(self):
        d, cfg = tempfile.mkdtemp(), tempfile.mkdtemp()
        open(os.path.join(cfg, "patronus.toml"), "w").write('[network]\nwan_interface = "enp1s0"\nadmin_password = "hunter2"\napi_token = "tok123"\n[wifi]\npsk = "wifisecret"\n')
        open(os.path.join(cfg, "config.db"), "w").write("SQLITE secret-db-content")
        open(os.path.join(cfg, "server.key"), "w").write("PRIVATE KEY MATERIAL")
        path = ND.make_bundle("patronus", [cfg], [("ip-addr.txt", "echo inet 10.0.0.5/24; echo password=letmein")], [], dest_dir=d, now="T1")
        self.assertTrue(path.startswith(d + "/patronus-support-T1") and path.endswith(".tar.gz"))
        self.assertEqual(os.stat(path).st_mode & 0o777, 0o600)
        with tarfile.open(path) as tf:
            blob = b"".join(tf.extractfile(m).read() for m in tf.getmembers() if m.isfile()).decode()
            names = tf.getnames()
        for secret in ("hunter2", "tok123", "wifisecret", "letmein", "secret-db-content", "PRIVATE KEY"):
            self.assertNotIn(secret, blob)
        self.assertIn("wan_interface", blob)
        self.assertIn("10.0.0.5/24", blob)
        self.assertTrue(any(n.endswith("cmd/ip-addr.txt") for n in names), names)


class Gates(unittest.TestCase):
    def test_ci_matrix_runs_the_network_fault_boots_for_both_products(self):
        ci = open(os.path.join(COMMON, "ci-run.sh")).read()
        self.assertRegex(ci, r"auto-ext4-dhcp-openconsole\|[^\"]*--net-faults no-lan-address,rename")
        self.assertRegex(ci, r"auto-sshpw\|[^\"]*--net-faults no-lan-address,rename,swap")

    def test_qemu_test_has_the_fault_phase_and_the_swapped_cable_wiring(self):
        q = open(os.path.join(COMMON, "qemu-test.py")).read()
        for w in ("def netfault_phase", '"--net-faults"', 'fault == "swap"', 'fault == "rename"', "netfault-swap-console-names-the-fix",
                  "netfault-{fault}-dhcpcd-conf-layout", "netfault-{fault}-no-link-local-address"):
            self.assertIn(w, q)


class InstallerSelfTest(unittest.TestCase):
    def inst(self, c, p=FW, dh=BROKEN, ports=None):
        d = tempfile.mkdtemp()
        os.makedirs(os.path.join(d, "etc/live-installer"))
        open(os.path.join(d, "etc/dhcpcd.conf"), "w").write(dh)
        if ports is not None:
            open(os.path.join(d, "etc/live-installer/ports.json"), "w").write(json.dumps(ports))
        i = S.Installer.__new__(S.Installer)
        i.p, i.c, i.target, i.logs = p, c, d, []
        i.log = i.logs.append
        i.write = lambda rel, txt, mode=None: open(d + rel, "w").write(txt)
        return i

    C = {"wan": {"iface": "enp1s0"}, "lan": {"iface": "enp2s0", "address": "192.168.1.1/24"}, "opt": []}

    def test_a_broken_dhcpcd_layout_is_repaired_before_success_is_reported(self):
        i = self.inst(self.C, ports={"LAN": {"name": "enp2s0", "mac": "aa"}})
        with patch.object(S.initsys, "exists", return_value=True):
            i.selftest_network()
        self.assertEqual(ND.dhcpcd_problems(open(i.target + "/etc/dhcpcd.conf").read(), ["enp2s0"]), [])
        self.assertTrue(any("self-test: dhcpcd.conf layout repaired" in x for x in i.logs), i.logs)
        self.assertTrue(any("verified" in x for x in i.logs))

    def test_same_port_for_wan_and_lan_refuses_in_plain_words(self):
        c = {"wan": {"iface": "enp2s0"}, "lan": {"iface": "enp2s0", "address": "192.168.1.1/24"}, "opt": []}
        i = self.inst(c, ports={"LAN": {"name": "enp2s0", "mac": "aa"}})
        with patch.object(S.initsys, "exists", return_value=True), self.assertRaises(S.InstallError) as e:
            i.selftest_network()
        self.assertIn("same port", str(e.exception))

    def test_wan_and_lan_as_two_vlans_on_one_bond_are_not_the_same_port(self):
        c = {"wan": {"iface": "bond0", "vlan": 20}, "lan": {"iface": "bond0", "vlan": 30, "address": "192.168.1.1/24"}, "opt": []}
        i = self.inst(c, ports={"LAN": {"name": "bond0.30", "mac": "aa"}})
        with patch.object(S.initsys, "exists", return_value=True):
            i.selftest_network()
        self.assertTrue(any("verified" in x for x in i.logs), i.logs)

    def test_missing_mac_record_and_service_are_warnings_not_failures(self):
        i = self.inst(self.C, ports={})
        with patch.object(S.initsys, "exists", return_value=False):
            i.selftest_network()
        self.assertTrue(any("MAC address of the LAN port was not recorded" in x for x in i.logs))
        self.assertTrue(any("repair service is not part" in x for x in i.logs))

    def test_horcrux_has_nothing_to_deny_and_passes(self):
        c = {"mgmt": {"iface": "enp1s0"}, "wan": {}, "lan": {}}
        i = self.inst(c, p=HX, dh="duid\n")
        with patch.object(S.initsys, "exists", return_value=True):
            i.selftest_network()
        self.assertTrue(any("verified" in x for x in i.logs))


if __name__ == "__main__":
    unittest.main()
