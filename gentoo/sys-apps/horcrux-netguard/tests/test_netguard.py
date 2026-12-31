"""horcrux-netguard: the management network checks itself at every boot, repairs once, falls back to the last known good
configuration, and says plainly what is wrong. A fake machine (NICs, addresses, routes, listeners, a console tool) stands in for
the system; every scenario is one failure of the Patronus user report (2026-12-18) as it can happen on a Horcrux node."""
import importlib.machinery
import importlib.util
import io
import json
import os
import re
import tarfile
import tempfile
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
SCRIPT = os.path.join(HERE, "..", "files", "horcrux-netguard")
spec = importlib.util.spec_from_loader("hxnetguard", importlib.machinery.SourceFileLoader("hxnetguard", SCRIPT))
NG = importlib.util.module_from_spec(spec)
spec.loader.exec_module(NG)

MAC0, MAC1 = "52:54:00:aa:00:01", "52:54:00:aa:00:02"
TOOL = "/usr/bin/console-menu"


def rec_static(**kw):
    r = {"version": 1, "interfaces": ["eth0"], "address_interface": "eth0", "mode": "static", "address": "192.168.7.10/24",
         "gateway": "192.168.7.1", "dns": ["192.168.7.1"], "bond": None, "vlan": None, "stack": "dhcpcd"}
    r.update(kw)
    return r


def rec_dhcp(**kw):
    r = {"version": 1, "interfaces": ["eth0"], "address_interface": "eth0", "mode": "dhcp", "bond": None, "vlan": None, "stack": "dhcpcd"}
    r.update(kw)
    return r


class FakeHost(NG.Host):
    """one machine; ROOT (a temp dir) holds its files, the rest is in memory"""

    def __init__(self, init="openrc"):
        self.t = 0.0
        self.init = init
        self.nic = {"eth0": {"mac": MAC0, "carrier": True, "up": True, "physical": True, "speed": "1000"}}
        self.ad = {"eth0": []}
        self.routes = []
        self.listen = [("0.0.0.0", 443)]
        self.api_installed = True
        self.api_answers = True
        self.dhcp_server = "192.168.7.77/24"          # what a DHCP lease gives; None = no server on this cable
        self.dns_servers = {"192.168.7.1"}
        self.gateway_pings = True
        self.cmds = []
        self.logs = []
        self.consoled = []
        self.guards = 0
        self.tool_refuses = lambda rec: False          # a layout the console tool cannot build
        self.api_restarts = 0

    # time
    def now(self):
        return 1_800_000_000 + self.t

    def sleep(self, s):
        self.t += s

    def init_system(self):
        return self.init

    # view of the machine
    def nics(self):
        return {n: dict(v) for n, v in self.nic.items()}

    def addrs(self, name):
        return list(self.ad.get(name, []))

    def default_routes(self):
        return list(self.routes)

    def listeners(self):
        return list(self.listen) if self.api_answers or self.listen else []

    def http_health(self, addr, port):
        return 200 if self.api_answers and any(a in ("0.0.0.0", addr) and pt == port for a, pt in self.listen) else None

    def http_json(self, addr, port, path):
        return getattr(self, "version_answer", None) if path == "/api/version" else None

    def gateway_alive(self, addr):
        return self.gateway_pings

    def dns_ok(self, server):
        return server in self.dns_servers

    def exists(self, path):
        if path == "/usr/bin/horcrux-api":
            return self.api_installed
        if path == TOOL:
            return True
        return super().exists(path)

    def spawn_guard(self):
        self.guards += 1

    def pid_alive(self, pid):
        return False

    def console(self, text):
        self.consoled.append(text)

    def log(self, level, text):
        self.logs.append((level, text))

    # commands
    def sh(self, argv, timeout=60):
        self.cmds.append(list(argv))
        a = list(argv)
        if a[:2] == ["ip", "addr"] and a[2] == "del":
            self.ad[a[5]].remove(a[3])
        elif a[:3] == ["ip", "addr", "replace"]:
            self.ad[a[5]] = [a[3]]
        elif a[:4] == ["ip", "route", "replace", "default"]:
            self.routes = [{"gateway": a[5], "dev": a[7]}]
        elif a[:3] == ["ip", "link", "set"] and "name" in a:
            old, new = a[4], a[a.index("name") + 1]
            self.nic[new] = self.nic.pop(old)
            self.ad[new] = self.ad.pop(old, [])
        elif a[:3] == ["ip", "link", "set"] and a[-1] in ("up", "down"):
            if a[4] in self.nic:
                self.nic[a[4]]["up"] = a[-1] == "up" and self.nic[a[4]]["carrier"]
        elif a[0] == TOOL and a[1] == "--mgmt-apply":
            rec = json.load(open(a[2]))
            if self.tool_refuses(rec):
                return 2, '{"ok": false, "errors": ["interface does not exist"]}'
            self.apply(rec)
            NG.Host.write(self, NG.record_path(self), json.dumps(rec))
            return 0, '{"ok": true}'
        elif a[0] == "pidof":
            return (0 if getattr(self, "dhcpcd_running", True) else 1), ""
        elif "horcrux-api" in a and "restart" in a:
            self.api_restarts += 1
            self.api_answers = True
            self.listen = [("0.0.0.0", 443)]
        elif a[:2] == ["rc-service", "dhcpcd"] or a[:3] == ["systemctl", "restart", "dhcpcd"]:
            self.apply(NG.load_record(self))
        return 0, ""

    def apply(self, rec):
        """what the console tool + dhcpcd do with a record"""
        ai = rec["address_interface"]
        if ai not in self.nic:
            return
        self.nic[ai]["up"] = self.nic[ai]["carrier"]
        if rec["mode"] == "static":
            self.ad[ai] = [rec["address"]]
            self.routes = [{"gateway": rec["gateway"], "dev": ai}] if rec.get("gateway") else []
        else:
            conf = NG.Host.read(self, "/etc/dhcpcd.conf").splitlines()
            glob = [l.strip() for l in conf[:next((i for i, l in enumerate(conf) if l.startswith("interface")), len(conf))]]
            ll = [] if "noipv4ll" in glob else ["169.254.8.9/16"]      # dhcpcd only keeps its IPv4LL fallback without a global noipv4ll
            self.ad[ai] = [self.dhcp_server] if self.dhcp_server else ll
            self.routes = [{"gateway": "192.168.7.1", "dev": ai}] if self.dhcp_server else []
        if not os.path.exists(NG.p("/etc/resolv.conf")) or not NG.Host.read(self, "/etc/resolv.conf").strip():
            NG.Host.write(self, "/etc/resolv.conf", "nameserver 192.168.7.1\n")

    # helpers for the tests
    def put(self, path, text, mode=0o644):
        NG.Host.write(self, path, text, mode)

    def write_record(self, rec):
        self.put(NG.RECORD_DEFAULT, json.dumps(rec, indent=2))

    def healthy_static(self):
        self.write_record(rec_static())
        self.apply(rec_static())
        self.put("/etc/resolv.conf", "nameserver 192.168.7.1\n")
        self.put("/etc/dhcpcd.conf", "hostname\n")


class Base(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.old_root = NG.ROOT
        NG.ROOT = self.tmp.name
        os.makedirs(NG.p("/proc/net"), exist_ok=True)
        self.h = FakeHost()
        self.out = []

    def tearDown(self):
        NG.ROOT = self.old_root
        self.tmp.cleanup()

    def status(self, rs=None):
        return {r.id: r.status for r in (rs or NG.run_checks(self.h))}


class Healthy(Base):
    def test_all_pass_pins_identity_and_saves_last_known_good(self):
        self.h.healthy_static()
        self.assertEqual(NG.boot_once(self.h, wait=3, out=self.out.append), 0)
        s = self.status()
        self.assertTrue(all(v == "PASS" for v in s.values()), s)
        self.assertEqual(json.loads(self.h.read(NG.STATE_REL + "/identity.json")), {"eth0": MAC0})
        self.assertTrue(self.h.exists(NG.lkg_dir() + "/manifest.json"))
        self.assertFalse(self.h.exists(NG.ISSUE_FILE))

    def test_no_record_is_a_warning_not_a_failure(self):
        self.assertEqual(self.status(), {"record": "WARN"})
        self.assertEqual(NG.boot_once(self.h, wait=1, out=self.out.append), 0)


class WrongNic(Base):
    """the management NIC comes back under another name (kernel / BIOS / extra card): rename by the pinned MAC"""

    def rename_after_install(self):
        self.h.nic = {"enp3s0": self.h.nic.pop("eth0")}
        self.h.ad = {"enp3s0": []}
        self.h.routes = []

    def test_pinned_mac_renames_back(self):
        self.h.healthy_static()
        NG.boot_once(self.h, wait=3, out=self.out.append)           # healthy first boot pins the MAC
        self.rename_after_install()
        self.assertEqual(self.status()["nics"], "FAIL")
        self.assertEqual(NG.boot_once(self.h, wait=3, out=self.out.append), 0)
        self.assertIn("eth0", self.h.nic)
        self.assertEqual(self.status()["address"], "PASS")
        rules = self.h.read(NG.UDEV_RULES)
        self.assertIn(MAC0, rules)
        self.assertIn('NAME="eth0"', rules)
        self.assertFalse(self.h.exists(NG.ISSUE_FILE))

    def test_the_alternative_name_is_dropped_before_the_rename(self):
        # field finding (rw-man-06 run): RTNETLINK answers File exists, the wanted name was still an altname of the renamed card
        self.h.healthy_static()
        NG.boot_once(self.h, wait=3, out=self.out.append)
        self.rename_after_install()
        self.h.cmds.clear()
        NG.boot_once(self.h, wait=3, out=self.out.append)
        want = ["ip", "link", "property", "del", "dev", "enp3s0", "altname", "eth0"]
        self.assertIn(want, self.h.cmds)
        self.assertLess(self.h.cmds.index(want), self.h.cmds.index(["ip", "link", "set", "dev", "enp3s0", "name", "eth0"]))

    def test_swapped_names_are_straightened(self):
        self.h.nic["eth1"] = {"mac": MAC1, "carrier": True, "up": True, "physical": True, "speed": "1000"}
        self.h.ad["eth1"] = []
        self.h.healthy_static()
        NG.boot_once(self.h, wait=3, out=self.out.append)
        self.h.nic["eth0"], self.h.nic["eth1"] = self.h.nic["eth1"], self.h.nic["eth0"]       # eth0 is now the other card
        self.h.ad = {"eth0": [], "eth1": []}
        self.h.routes = []
        self.assertEqual(NG.boot_once(self.h, wait=3, out=self.out.append), 0)
        self.assertEqual(self.h.nic["eth0"]["mac"], MAC0)
        self.assertEqual(self.h.nic["eth1"]["mac"], MAC1)

    def test_without_a_pin_the_only_free_card_with_link_is_adopted(self):
        self.h.healthy_static()
        self.rename_after_install()                                  # never pinned: first boot already had the wrong name
        self.assertEqual(NG.boot_once(self.h, wait=3, out=self.out.append), 0)
        rec = NG.load_record(self.h)
        self.assertEqual(rec["interfaces"], ["enp3s0"])
        self.assertEqual(rec["address_interface"], "enp3s0")
        self.assertEqual(self.status()["address"], "PASS")

    def test_two_candidates_is_a_notice_with_the_cards_listed(self):
        self.h.healthy_static()
        self.h.nic = {"enp3s0": dict(self.h.nic["eth0"]), "enp4s0": dict(self.h.nic["eth0"], mac=MAC1)}
        self.h.ad = {"enp3s0": [], "enp4s0": []}
        self.h.routes = []
        self.assertEqual(NG.boot_once(self.h, wait=3, out=self.out.append), 1)
        text = self.h.read(NG.ISSUE_FILE)
        self.assertIn("enp3s0", text)
        self.assertIn("enp4s0", text)
        self.assertIn("Fix:", text)

    def test_bond_member_pin_uses_the_permanent_mac(self):
        h = self.h
        h.nic = {"eth0": {"mac": "52:54:00:bb:00:00", "carrier": True, "up": True, "physical": True, "speed": "1000"},
                 "eth1": {"mac": "52:54:00:bb:00:00", "carrier": True, "up": True, "physical": True, "speed": "1000"},
                 "bond0": {"mac": "52:54:00:bb:00:00", "carrier": True, "up": True, "physical": False, "speed": "2000"}}
        h.ad = {"eth0": [], "eth1": [], "bond0": ["192.168.7.10/24"]}
        h.routes = [{"gateway": "192.168.7.1", "dev": "bond0"}]
        h.perm_macs = lambda: {"eth0": MAC0, "eth1": MAC1}
        h.write_record(rec_static(interfaces=["eth0", "eth1"], address_interface="bond0", bond={"name": "bond0", "mode": "802.3ad", "miimon": 100}))
        h.put("/etc/resolv.conf", "nameserver 192.168.7.1\n")
        NG.pin_identity(h, NG.load_record(h))
        self.assertEqual(json.loads(h.read(NG.STATE_REL + "/identity.json")), {"eth0": MAC0, "eth1": MAC1})
        self.assertEqual(self.status()["nics"], "PASS")


class MissingAddress(Base):
    def test_static_address_missing_is_reapplied_once(self):
        self.h.healthy_static()
        NG.boot_once(self.h, wait=3, out=self.out.append)
        self.h.ad["eth0"], self.h.routes = [], []
        self.assertEqual(self.status()["address"], "FAIL")
        self.assertEqual(NG.boot_once(self.h, wait=3, out=self.out.append), 0)
        self.assertEqual(self.h.ad["eth0"], ["192.168.7.10/24"])
        self.assertEqual(sum(1 for c in self.h.cmds if c[:2] == [TOOL, "--mgmt-apply"]), 1)

    def test_self_assigned_address_is_stripped_and_no_ipv4ll_is_global(self):
        h = self.h
        h.write_record(rec_dhcp())
        h.apply(rec_dhcp())
        h.ad["eth0"] = ["192.168.7.77/24", "169.254.8.9/16"]
        # the layout of the field failure: an interface block first, the option after it (ignored by dhcpcd)
        h.put("/etc/dhcpcd.conf", "hostname\ninterface eth0\nstatic ip_address=1.2.3.4/24\nnoipv4ll\n")
        self.assertEqual(self.status()["address"], "WARN")
        self.assertEqual(NG.boot_once(h, wait=3, out=self.out.append), 0)
        self.assertEqual(h.ad["eth0"], ["192.168.7.77/24"])
        conf = h.read("/etc/dhcpcd.conf").splitlines()
        self.assertLess(conf.index("noipv4ll"), conf.index("interface eth0"))

    def test_a_dead_dhcpcd_is_started_by_the_repair(self):
        # field finding (rw-man-06 run): the tool rewrote the layout but nothing was left to ask for a lease
        h = self.h
        h.write_record(rec_dhcp())
        h.put("/etc/dhcpcd.conf", "hostname\n")
        h.put("/etc/resolv.conf", "nameserver 192.168.7.1\n")
        h.dhcpcd_running = False
        self.assertEqual(NG.boot_once(h, wait=3, out=self.out.append), 0)
        self.assertIn(["rc-service", "dhcpcd", "restart"], h.cmds)

    def test_ensure_noipv4ll_keeps_a_global_one(self):
        txt = "hostname\nnoipv4ll\ninterface eth0\nstatic ip_address=1.2.3.4/24\n"
        self.assertEqual(NG.ensure_noipv4ll(txt), txt)
        self.assertEqual(NG.ensure_noipv4ll("hostname\n").splitlines()[-1], "noipv4ll")


class DhcpWithoutServer(Base):
    def setUp(self):
        super().setUp()
        self.h.dhcp_server = None
        self.h.write_record(rec_dhcp())
        self.h.put("/etc/dhcpcd.conf", "hostname\n")
        self.h.put("/etc/resolv.conf", "")

    def test_no_lease_gives_a_plain_notice_without_self_assigned_urls(self):
        self.assertEqual(NG.boot_once(self.h, wait=6, out=self.out.append), 1)
        text = self.h.read(NG.ISSUE_FILE)
        self.assertIn("no DHCP server answered", text)
        self.assertIn("Fix:", text)
        self.assertNotIn("169.254", text)
        self.assertTrue(self.h.consoled and "no DHCP server" in self.h.consoled[0])
        self.assertTrue(any(lv == "err" and "no DHCP server" in t for lv, t in self.h.logs))        # the system event
        self.assertEqual([a for a in self.h.ad["eth0"] if a.startswith("169.254.")], [])           # the self-assigned address is gone
        self.assertEqual(json.loads(self.h.read(NG.RUN_REL + "/netguard.json"))["ok"], False)

    def test_notice_clears_when_a_dhcp_server_shows_up(self):
        NG.boot_once(self.h, wait=6, out=self.out.append)
        self.h.dhcp_server = "192.168.7.77/24"
        self.h.apply(rec_dhcp())                                    # dhcpcd keeps asking and gets a lease
        self.h.put("/etc/resolv.conf", "nameserver 192.168.7.1\n")
        results = NG.run_checks(self.h)
        self.assertFalse(NG.failed(results))
        NG.clear_notice(self.h, results)
        self.assertFalse(self.h.exists(NG.ISSUE_FILE))

    def test_dhcpcd_is_told_to_reload_and_the_fix_survives_the_lkg_check(self):
        # field finding (rw-man-06 run, real dhcpcd): the running dhcpcd keeps its IPv4LL address until it re-reads the file, and a
        # fallback to the last known good must not put the old dhcpcd.conf (without noipv4ll) back
        h = self.h
        good = rec_dhcp()
        h.dhcp_server = "192.168.7.77/24"
        h.write_record(good)
        h.put("/etc/dhcpcd.conf", "hostname\n")
        h.apply(good)
        h.put("/etc/resolv.conf", "nameserver 192.168.7.1\n")
        NG.boot_once(h, wait=3, out=self.out.append)                  # healthy: last known good saved without noipv4ll
        h.dhcp_server = None
        h.ad["eth0"], h.routes = [], []
        self.assertEqual(NG.boot_once(h, wait=6, out=self.out.append), 1)
        self.assertIn(["dhcpcd", "-n"], h.cmds)
        self.assertIn("noipv4ll", h.read("/etc/dhcpcd.conf").splitlines())
        self.assertFalse(any("last known good" in o for o in self.out))
        text = h.read(NG.ISSUE_FILE)
        self.assertIn("no DHCP server", text)
        self.assertNotIn("name server", text)                         # one clear problem, not a list of follow-ups

    def test_repair_runs_once_only(self):
        NG.boot_once(self.h, wait=6, out=self.out.append)
        self.assertEqual(sum(1 for c in self.h.cmds if c[:2] == [TOOL, "--mgmt-apply"]), 1)


class DeadGateway(Base):
    def test_a_gateway_that_does_not_answer_is_a_failure_with_the_fix(self):
        self.h.healthy_static()
        self.h.gateway_pings = False
        r = NG.check_route(self.h, NG.load_record(self.h))
        self.assertEqual(r.status, "FAIL")
        self.assertIn("192.168.7.1", r.what)
        self.assertTrue(r.fix and not r.repair)                       # re-applying cannot fix a wrong cable or VLAN

    def test_arp_alone_counts_as_alive(self):
        h = NG.Host()
        seen = []
        h.sh = lambda argv, timeout=60: seen.append(argv) or ((1, "") if argv[0] == "ping" else (0, "192.168.7.1 dev eth0 lladdr 52:54:00:00:00:01 REACHABLE"))
        self.assertTrue(h.gateway_alive("192.168.7.1"))
        h.sh = lambda argv, timeout=60: (1, "") if argv[0] == "ping" else (0, "192.168.7.1 dev eth0  FAILED")
        self.assertFalse(h.gateway_alive("192.168.7.1"))


class LastKnownGood(Base):
    def test_falls_back_when_the_current_layout_cannot_be_built(self):
        h = self.h
        h.healthy_static()
        NG.boot_once(h, wait=3, out=self.out.append)               # saves the good layout
        good = h.read(NG.RECORD_DEFAULT)
        # somebody edits the record to a bond the tool cannot build, then the node reboots
        bad = rec_static(interfaces=["eth0", "eth9"], address_interface="bond0", bond={"name": "bond0", "mode": "802.3ad", "miimon": 100})
        h.write_record(bad)
        h.tool_refuses = lambda rec: "eth9" in rec["interfaces"]
        h.ad["eth0"], h.routes = [], []
        self.assertEqual(NG.boot_once(h, wait=3, out=self.out.append), 0)
        self.assertEqual(json.loads(h.read(NG.RECORD_DEFAULT)), json.loads(good))
        self.assertTrue(any("last known good" in o for o in self.out))

    def test_no_pointless_fallback_when_nothing_differs(self):
        h = self.h
        h.healthy_static()
        NG.boot_once(h, wait=3, out=self.out.append)
        h.tool_refuses = lambda rec: True
        h.ad["eth0"] = []
        h.routes = []
        h.sh = lambda argv, timeout=60: (1, "")                       # nothing the guard runs has any effect
        self.assertEqual(NG.boot_once(h, wait=3, out=self.out.append), 1)
        self.assertFalse(any("last known good" in o for o in self.out))


class WebUi(Base):
    def test_listening_on_a_dead_address_is_repaired(self):
        h = self.h
        h.healthy_static()
        h.listen = [("10.99.99.9", 443)]
        h.put("/var/lib/horcrux/web.json", json.dumps({"host": "10.99.99.9", "port": 443}))
        self.assertEqual(self.status()["webui"], "FAIL")
        self.assertEqual(NG.boot_once(h, wait=3, out=self.out.append), 0)
        self.assertEqual(json.loads(h.read("/var/lib/horcrux/web.json"))["host"], "0.0.0.0")
        self.assertEqual(h.api_restarts, 1)

    def test_api_not_running_is_restarted_with_the_right_command_for_the_init(self):
        for init, cmd in (("openrc", ["rc-service", "horcrux-api", "restart"]), ("systemd", ["systemctl", "restart", "horcrux-api"])):
            h = FakeHost(init)
            h.healthy_static()
            h.listen, h.api_answers = [], False
            self.assertEqual(NG.check_webui(h, NG.load_record(h)).status, "FAIL")
            self.assertEqual(NG.boot_once(h, wait=3, out=self.out.append), 0, init)
            self.assertIn(cmd, h.cmds, init)

    def test_node_without_the_api_skips_the_web_check(self):
        self.h.healthy_static()
        self.h.api_installed = False
        self.assertEqual(self.status()["webui"], "SKIP")


class RollbackTimer(Base):
    def setUp(self):
        super().setUp()
        self.h.healthy_static()
        NG.boot_once(self.h, wait=3, out=self.out.append)
        self.good = json.loads(self.h.read(NG.RECORD_DEFAULT))
        self.cand = os.path.join(self.tmp.name, "cand.json")

    def try_apply(self, rec, confirm="auto", timeout=60):
        json.dump(rec, open(self.cand, "w"))
        self.h.tool_refuses = lambda r: "eth9" in r["interfaces"] or r["address_interface"] not in self.h.nic
        return NG.try_apply(self.h, self.cand, timeout, confirm, self.out.append)

    def test_a_layout_that_leaves_the_node_unreachable_is_rolled_back(self):
        # an address on a bond that does not exist: the tool accepts it but the node loses its address (nothing on eth0 any more)
        h = self.h
        bad = rec_static(address="10.55.0.2/24", gateway="10.55.0.1")
        h.tool_refuses = lambda r: False
        orig = h.apply
        h.apply = lambda r: (setattr(h, "ad", {"eth0": []}), setattr(h, "routes", [])) if r["address"].startswith("10.55") else orig(r)
        json.dump(bad, open(self.cand, "w"))
        self.assertEqual(NG.try_apply(h, self.cand, 30, "auto", self.out.append), 0)
        self.assertEqual(h.guards, 1)
        self.assertEqual(NG.guard(h, self.out.append), 1)           # the guard: never reachable, the deadline passes
        h.apply = orig
        self.assertEqual(json.loads(h.read(NG.RECORD_DEFAULT)), self.good)
        self.assertIsNone(NG.pending(h))
        self.assertEqual(h.ad["eth0"], ["192.168.7.10/24"])
        self.assertTrue(any("rolled back" in t for _, t in h.logs))

    def test_a_layout_with_a_dead_gateway_is_rolled_back_although_the_address_is_there(self):
        h = self.h
        orig = h.gateway_alive
        h.gateway_alive = lambda a: a == "192.168.7.1"                # only the old router lives
        self.assertEqual(self.try_apply(rec_static(address="10.99.0.5/24", gateway="10.99.0.1")), 0)
        self.assertEqual(NG.guard(h, self.out.append), 1)
        h.gateway_alive = orig
        self.assertEqual(json.loads(h.read(NG.RECORD_DEFAULT)), self.good)

    def test_a_good_layout_confirms_itself_and_becomes_the_last_known_good(self):
        new = rec_static(address="192.168.7.20/24")
        self.assertEqual(self.try_apply(new), 0)
        self.assertEqual(NG.guard(self.h, self.out.append), 0)
        self.assertIsNone(NG.pending(self.h))
        lkg = json.loads(self.h.read(NG.lkg_dir() + "/files" + NG.RECORD_DEFAULT))
        self.assertEqual(lkg["address"], "192.168.7.20/24")

    def test_auto_confirm_waits_for_the_apply_to_finish(self):
        # the guard starts before the tool has applied: the old, healthy layout must not confirm the change
        h = self.h
        json.dump(rec_static(address="192.168.7.20/24"), open(self.cand, "w"))
        pid = "1"
        h.put(NG.PENDING + "/" + pid + "/candidate.json", "{}")
        NG.take_snapshot(h, NG.PENDING + "/" + pid + "/snapshot")
        h.put(NG.PENDING + "/current.json", json.dumps({"id": pid, "deadline": int(h.now()) + 9, "confirm": "auto"}))
        self.assertEqual(NG.guard(h, self.out.append), 1)           # no "applied" marker: only the deadline decides

    def test_manual_change_rolls_back_without_confirmation(self):
        self.assertEqual(self.try_apply(rec_static(address="192.168.7.20/24"), "manual"), 0)
        self.assertEqual(NG.guard(self.h, self.out.append), 1)
        self.assertEqual(json.loads(self.h.read(NG.RECORD_DEFAULT))["address"], "192.168.7.10/24")

    def test_manual_change_stays_after_confirm(self):
        self.assertEqual(self.try_apply(rec_static(address="192.168.7.20/24"), "manual"), 0)
        self.assertEqual(NG.main(["confirm"], self.h, self.out.append), 0)
        self.assertIsNone(NG.pending(self.h))
        self.assertEqual(json.loads(self.h.read(NG.RECORD_DEFAULT))["address"], "192.168.7.20/24")

    def test_an_unanswered_change_is_rolled_back_at_the_next_boot(self):
        self.assertEqual(self.try_apply(rec_static(address="192.168.7.20/24"), "manual"), 0)
        self.assertTrue(NG.pending(self.h))
        NG.boot_once(self.h, wait=3, out=self.out.append)         # power cut, reboot
        self.assertEqual(json.loads(self.h.read(NG.RECORD_DEFAULT))["address"], "192.168.7.10/24")
        self.assertIsNone(NG.pending(self.h))

    def test_a_refused_layout_is_undone_at_once(self):
        self.assertEqual(self.try_apply(rec_static(interfaces=["eth9"], address_interface="eth9")), 1)
        self.assertIsNone(NG.pending(self.h))
        self.assertEqual(json.loads(self.h.read(NG.RECORD_DEFAULT)), self.good)

    def test_restore_removes_files_the_snapshot_did_not_have(self):
        h = self.h
        h.put("/etc/systemd/network/10-mgmt-bond0.netdev", "x")
        NG.take_snapshot(h, "/var/tmp/s1")
        h.put("/etc/systemd/network/10-mgmt-new.network", "y")
        NG.restore_snapshot(h, "/var/tmp/s1")
        self.assertTrue(h.exists("/etc/systemd/network/10-mgmt-bond0.netdev"))
        self.assertFalse(h.exists("/etc/systemd/network/10-mgmt-new.network"))


class DoctorAndBundle(Base):
    def broken(self):
        self.h.dhcp_server = None
        self.h.write_record(rec_dhcp())
        self.h.put("/etc/resolv.conf", "")
        self.h.apply(rec_dhcp())

    def test_output_is_quote_free_with_pass_fail_and_exact_fix(self):
        self.broken()
        out = []
        rc = NG.main(["doctor"], self.h, out.append)
        text = "\n".join(out)
        self.assertEqual(rc, 1)
        self.assertRegex(text, r"(?m)^FAIL +address ")
        self.assertRegex(text, r"(?m)^PASS +record ")
        self.assertIn("FIX: ", text)
        self.assertIn("horcrux doctor --repair", text)
        for ch in "'\"`":
            self.assertNotIn(ch, text)
        self.assertNotIn("http://169", text)
        self.assertNotIn("https://169", text)

    def test_every_fix_text_in_the_source_is_quote_free(self):
        # all suggested commands are typed on a bare console that may not produce a single quote
        h = self.h
        h.healthy_static()
        h.ad["eth0"], h.routes, h.listen = [], [], []
        h.nic = {"enp3s0": h.nic["eth0"]}
        for r in NG.run_checks(h) + NG.extra_checks(h):
            for f in r.fix + [r.what]:
                for ch in "'\"`":
                    self.assertNotIn(ch, f, r.id)

    def test_repair_flag_fixes_and_reports(self):
        h = self.h
        h.healthy_static()
        NG.boot_once(h, wait=3, out=self.out.append)
        h.ad["eth0"], h.routes = [], []
        out = []
        self.assertEqual(NG.main(["doctor", "--repair"], h, out.append), 0)
        self.assertIn("All checks passed.", "\n".join(out))
        self.assertIn("DONE  re-applied the record", "\n".join(out))

    def test_bundle_has_the_agreed_layout_and_no_secrets(self):
        h = self.h
        h.healthy_static()
        h.put("/etc/horcrux/config.toml", '[server]\nport = 443\n[auth]\njwt_secret = "hunter2-secret"\npassword = "hunter2"\n')
        h.put("/etc/dhcpcd.conf", "hostname\n")
        out = []
        self.assertEqual(NG.main(["doctor", "--bundle", "/root"], h, out.append), 0)
        line = [l for l in out if l.startswith("Support bundle written: ")][0]
        path = line.split(": ", 1)[1]
        self.assertTrue(path.startswith(NG.p("/root/horcrux-support-")) and path.endswith(".tar.gz"))
        self.assertEqual(os.stat(path).st_mode & 0o777, 0o600)
        with tarfile.open(path) as t:
            names = t.getnames()
            stem = names[0]
            for want in ("README.txt", "MANIFEST.txt", "REDACTED.txt", "doctor.txt", "summary.json", "config/etc/horcrux/management-network.json",
                         "config/etc/horcrux/config.toml", "config/etc/dhcpcd.conf", "net/ip-addr.txt", "net/ip-route.txt"):
                self.assertIn(stem + "/" + want, names)
            blob = b"".join(t.extractfile(m).read() for m in t.getmembers() if m.isfile())
        self.assertNotIn(b"hunter2", blob)
        self.assertIn(b"<removed>", blob)


class Cli(Base):
    def test_check_exit_codes_and_json(self):
        self.h.healthy_static()
        out = []
        self.assertEqual(NG.main(["check", "--json"], self.h, out.append), 0)
        self.assertTrue(json.loads("\n".join(out))["ok"])
        self.h.ad["eth0"] = []
        self.assertEqual(NG.main(["check"], self.h, out.append), 1)

    def test_unknown_command_is_usage_error(self):
        self.assertEqual(NG.main(["frobnicate"], self.h, self.out.append), 2)


class GpuLine(Base):
    """`horcrux doctor` shows what horcrux-gpu found (a package that may be absent)"""

    def with_gpu(self, rows):
        h = self.h
        h.healthy_static()
        h.put("/usr/sbin/horcrux-gpu", "#!/bin/sh\n")
        real = h.sh
        h.sh = lambda argv, timeout=60: (1 if any(r["status"] == "WARN" for r in rows) else 0, json.dumps(rows)) if argv[:2] == ["/usr/sbin/horcrux-gpu", "check"] else real(argv, timeout)
        return h

    def test_absent_package_adds_no_line(self):
        h = self.h
        h.healthy_static()
        self.assertEqual([r for r in NG.extra_checks(h) if r.id == "gpu"], [])

    def test_pass_and_warn_lines_are_shown_without_quotes(self):
        h = self.with_gpu([{"status": "PASS", "what": 'VIDEO_CARDS="intel nvidia" from: Intel (i915)', "fix": []}])
        out = []
        self.assertEqual(NG.main(["doctor"], h, out.append), 0)
        self.assertRegex("\n".join(out), r"(?m)^PASS +gpu +VIDEO_CARDS=intel nvidia from: Intel \(i915\)")
        h = self.with_gpu([{"status": "WARN", "what": "graphics settings do not match the hardware", "fix": ["horcrux-gpu apply"]}])
        out = []
        NG.main(["doctor"], h, out.append)
        text = "\n".join(out)
        self.assertRegex(text, r"(?m)^WARN +gpu +graphics settings do not match")
        self.assertIn("FIX: horcrux-gpu apply", text)
        self.assertEqual(NG.main(["doctor"], h, out.append), 0)  # a warning is not a failed check

    def test_garbled_answer_is_a_warning_not_a_crash(self):
        h = self.h
        h.healthy_static()
        h.put("/usr/sbin/horcrux-gpu", "x")
        real = h.sh
        h.sh = lambda argv, timeout=60: (0, "Traceback...") if argv[:2] == ["/usr/sbin/horcrux-gpu", "check"] else real(argv, timeout)
        self.assertEqual([r.status for r in NG.extra_checks(h) if r.id == "gpu"], ["WARN"])


class ServiceVersion(unittest.TestCase):
    """horcrux doctor: the running horcrux-api against the installed package (an update does not restart the service)"""

    BUILD = {"version": "0.2.0", "commit": "9f8e7d6c5", "build_epoch": 1798700000, "build_utc": "2026-12-31T05:33:20Z", "channel": "daily"}
    OLD = dict(BUILD, commit="1a2b3c4d5", build_epoch=1798270000, build_utc="2026-12-26T06:06:40Z")

    def run_check(self, answer, init="openrc"):
        h = FakeHost(init)
        h.version_answer = answer
        return [r for r in NG.extra_checks(h) if r.id == "service"]

    def test_old_service_warns_with_the_restart_command(self):
        r = self.run_check({"version": "p", "running": self.OLD, "started": 1798280000, "installed_build": self.BUILD, "restart_needed": True})
        self.assertEqual([x.status for x in r], ["WARN"])
        self.assertIn("older than the installed package", r[0].what)
        self.assertIn("2026-12-26", r[0].what)
        self.assertIn("rc-service horcrux-api restart", r[0].fix[0])
        self.assertIn("guests keep running", r[0].fix[0])

    def test_systemd_host_gets_the_systemd_command(self):
        r = self.run_check({"version": "p", "running": self.OLD, "installed_build": self.BUILD, "restart_needed": True}, init="systemd")
        self.assertIn("systemctl restart horcrux-api", r[0].fix[0])

    def test_equal_versions_pass(self):
        r = self.run_check({"version": "p", "running": self.BUILD, "started": 1798700100, "installed_build": self.BUILD, "restart_needed": False})
        self.assertEqual([x.status for x in r], ["PASS"])
        self.assertIn("runs the installed version", r[0].what)

    def test_a_service_that_reports_no_build_is_older(self):
        r = self.run_check({"version": "0.1.0_p202612220658"})
        self.assertEqual([x.status for x in r], ["WARN"])
        self.assertIn("does not report its version", r[0].what)

    def test_no_answer_and_no_package_add_no_line(self):
        self.assertEqual(self.run_check(None), [])
        h = FakeHost()
        h.api_installed = False
        h.version_answer = {"version": "p"}
        self.assertEqual([r for r in NG.extra_checks(h) if r.id == "service"], [])


class Packaging(unittest.TestCase):
    D = os.path.join(HERE, "..")

    @staticmethod
    def phase(text, name):
        """Body of one ebuild phase function (from `name() {` to the closing brace in column 0)."""
        m = re.search(r"^%s\(\) \{\n(.*?)^\}" % name, text, re.S | re.M)
        return m.group(1) if m else ""

    def ebuild(self):
        eb = sorted(f for f in os.listdir(self.D) if f.endswith(".ebuild"))
        self.assertEqual(len(eb), 1, "one ebuild revision at a time: %s" % eb)
        return eb[0], open(os.path.join(self.D, eb[0])).read()

    def test_units_for_both_inits_and_the_package_enables_them(self):
        name, e = self.ebuild()
        for needle in ("newinitd", "systemd_dounit", "etc/runlevels/default", "horcrux-netguard boot --once"):
            self.assertIn(needle, e)
        # systemd: the enable link must come from src_install. systemd_enable_service is a dosym into ${ED}; called from pkg_postinst (-1 to -1-r2)
        # it links nothing, and a systemd host had a unit that never started (mgmt-redundancy red since 2026-12-22).
        self.assertIn("systemd_enable_service multi-user.target horcrux-netguard.service", self.phase(e, "src_install"), name)
        for ph in ("pkg_postinst", "pkg_preinst", "pkg_setup"):
            self.assertNotIn("systemd_enable_service", self.phase(e, ph), "%s: %s cannot create the link" % (name, ph))
        self.assertIn("run", open(os.path.join(self.D, "files", "horcrux-netguard.initd")).read())
        self.assertIn("ExecStart=/usr/sbin/horcrux-netguard run", open(os.path.join(self.D, "files", "horcrux-netguard.service")).read())
        self.assertIn("WantedBy=multi-user.target", open(os.path.join(self.D, "files", "horcrux-netguard.service")).read())

    # Same defect in three other ebuilds, found while fixing this one and NOT fixed here (each needs its own revision, image rebuild and test):
    # horcrux-watchdog (horcrux-core), horcrux-autoupdate.timer, horcrux-be-good. Listed so that no FOURTH one is added, and so the list only shrinks.
    KNOWN_POSTINST_ENABLE = {"horcrux-core", "horcrux-autoupdate", "horcrux-be"}

    def test_no_new_ebuild_enables_a_systemd_unit_from_a_pkg_phase(self):
        root = os.path.join(HERE, "..", "..")  # gentoo/sys-apps
        found = set()
        for pkg in sorted(os.listdir(root)):
            d = os.path.join(root, pkg)
            if not os.path.isdir(d):
                continue
            for f in sorted(os.listdir(d)):
                if f.endswith(".ebuild"):
                    t = open(os.path.join(d, f)).read()
                    if any("systemd_enable_service" in self.phase(t, ph) for ph in ("pkg_postinst", "pkg_preinst", "pkg_setup")):
                        found.add(pkg)
        self.assertEqual(found - self.KNOWN_POSTINST_ENABLE, set(), "systemd_enable_service only works in src_install")
        self.assertEqual(self.KNOWN_POSTINST_ENABLE - found, set(), "fixed? then remove it from KNOWN_POSTINST_ENABLE")

    def test_core_depends_on_it_so_a_normal_emerge_installs_it(self):
        core = os.path.join(HERE, "..", "..", "horcrux-core")
        eb = sorted(f for f in os.listdir(core) if f.endswith(".ebuild"))[-1]
        self.assertTrue("sys-apps/horcrux-netguard" in open(os.path.join(core, eb)).read(), eb + " lacks the netguard dependency")


if __name__ == "__main__":
    unittest.main()
