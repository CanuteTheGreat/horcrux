"""headless_gates.py: pure-function tests (no VM) + the guest-side scripts run against a fake root."""
import datetime
import importlib.util
import os, re
import subprocess
import sys
import tempfile
import unittest

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
spec = importlib.util.spec_from_file_location("headless_gates", os.path.join(ROOT, "headless_gates.py"))
HG = importlib.util.module_from_spec(spec)
spec.loader.exec_module(HG)


def run_script(script, **subst):
    for k, v in subst.items():
        script = script.replace(k, v)
    return subprocess.run([sys.executable, "-c", script], capture_output=True, text=True, timeout=60).stdout


class MonthsOff(unittest.TestCase):
    def test_base_is_months_in_the_past(self):
        now = datetime.datetime(2026, 11, 3, 12, 0, 5, 999)
        self.assertEqual(HG.months_off_base(now), "2026-07-06T12:00:05")
        self.assertGreaterEqual(HG.MONTHS_OFF, 90)


class GuiScan(unittest.TestCase):
    def scan(self, pkgs):
        with tempfile.TemporaryDirectory() as d:
            for p in pkgs:
                os.makedirs(os.path.join(d, "var/db/pkg", p))
            return run_script(HG.GUI_CHECK, **{"/var/db/pkg": os.path.join(d, "var/db/pkg")})

    def test_headless_set_passes(self):
        o = self.scan(["net-firewall/nftables-1.1.3", "net-dns/unbound-1.22.0-r1", "sys-apps/dbus-1.14.10", "dev-lang/python-3.12.8"])
        self.assertIn("GUI-PACKAGES 0", o)
        self.assertIn("GUI-DONE", o)

    def test_gui_packages_are_found_by_name_not_version(self):
        o = self.scan(["gui-wm/cage-0.2.1", "gui-libs/gtk-4.16.5", "x11-base/xorg-server-21.1.15-r2", "media-libs/mesa-24.2.8", "net-misc/curl-8.11.1"])
        self.assertIn("GUI-PACKAGES 4", o)
        self.assertIn("gui-wm/cage", o)
        self.assertIn("x11-base/xorg-server", o)

    def test_gate_decision(self):
        out = {"v": ""}
        steps = []
        HG.gui_check(lambda cmd: (0, out["v"]), lambda n, ok, i="": steps.append((n, ok)))
        self.assertEqual(steps[-1][1], False)       # empty answer = the script did not finish = FAIL, never a silent pass
        out["v"] = "PKG-COUNT 300\nGUI-PACKAGES 0 \nGUI-PROCESSES 0 \nGUI-SERVICES 0 \nGUI-BINARIES 0 \nGUI-DONE\n"
        HG.gui_check(lambda cmd: (0, out["v"]), lambda n, ok, i="": steps.append((n, ok)))
        self.assertEqual(steps[-1][1], True)
        out["v"] = out["v"].replace("GUI-PROCESSES 0 ", "GUI-PROCESSES 1 Xorg")
        HG.gui_check(lambda cmd: (0, out["v"]), lambda n, ok, i="": steps.append((n, ok)))
        self.assertEqual(steps[-1][1], False)


class AdminTools(unittest.TestCase):
    GOOD = "TOOL-OK equery\nTOOL-OK eclean\nTOOL-OK revdep-rebuild\nTOOL-OK euse\nequery 0.8.1\napp-portage/gentoolkit-0.8.1\nADMIN-DONE\n"

    def run_gate(self, out):
        steps = []
        HG.admin_tools_gate(lambda cmd: (0, out), lambda n, ok, i="": steps.append((n, ok, i)))
        return steps[-1]

    def test_good(self):
        self.assertTrue(self.run_gate(self.GOOD)[1])

    def test_missing_equery_fails(self):
        out = self.GOOD.replace("TOOL-OK equery", "TOOL-MISSING equery")
        self.assertFalse(self.run_gate(out)[1])

    def test_no_package_or_empty_answer_fails(self):
        self.assertFalse(self.run_gate(self.GOOD.replace("app-portage/gentoolkit-0.8.1\n", ""))[1])
        self.assertFalse(self.run_gate("")[1])           # the script did not finish = FAIL, never a silent pass

    def test_script_checks_equery(self):
        seen = []
        HG.admin_tools_gate(lambda cmd: (seen.append(cmd) or (0, "")), lambda *a, **k: None)
        self.assertIn("equery", seen[0])
        self.assertIn("revdep-rebuild", seen[0])


class Accounts(unittest.TestCase):
    def check(self, out, **kw):
        steps = []
        HG.account_check(lambda cmd: (0, out), lambda n, ok, i="": steps.append((n, ok, i)), **kw)
        return steps

    GOOD = "EMPTY-PASSWORDS 0 \nROOT-HASH !\nAGETTY 2 AUTOLOGIN-OR-NOLOGIN 0 \nINITTAB-AUTOLOGIN 0\nLOGIN-USERS-OTHER-THAN-ROOT 0 \nACCOUNT-DONE\n"

    def test_good(self):
        s = self.check(self.GOOD)
        self.assertTrue(all(ok for _, ok, _ in s), s)

    def test_empty_password_fails(self):
        s = self.check(self.GOOD.replace("EMPTY-PASSWORDS 0 ", "EMPTY-PASSWORDS 1 hxtmp"))
        self.assertFalse(s[0][1])

    def test_autologin_fails_unless_console_menu_was_requested(self):
        bad = self.GOOD.replace("AUTOLOGIN-OR-NOLOGIN 0 ", "AUTOLOGIN-OR-NOLOGIN 1 /sbin/agetty -a root ttyS0")
        self.assertFalse(self.check(bad)[0][1])
        self.assertTrue(self.check(bad, console_open=True)[0][1])

    @unittest.skipUnless(subprocess.run(["which", "openssl"], capture_output=True).returncode == 0, "openssl missing")
    def test_root_hash_reuse_is_caught(self):
        h = subprocess.check_output(["openssl", "passwd", "-6", "-salt", "abcdefgh", "-stdin"], input="Web-Admin-Pw-1\n", text=True).strip()
        out = self.GOOD.replace("ROOT-HASH !", "ROOT-HASH " + h)
        self.assertFalse(self.check(out, web_secret="Web-Admin-Pw-1")[1][1])
        self.assertTrue(self.check(out, web_secret="Another-Pw-2")[1][1])
        self.assertTrue(HG.verifies("Web-Admin-Pw-1", h))
        self.assertFalse(HG.verifies("nope", h))
        self.assertIsNone(HG.verifies("x", "!"))


class WiredIntoTheHarness(unittest.TestCase):
    def test_qemu_test_uses_every_gate(self):
        src = open(os.path.join(ROOT, "qemu-test.py")).read()
        for needle in ("--headless-gates", "-rtc", "HG.gui_check", "HG.admin_tools_gate", "HG.account_check", "HG.clock_gate", "HG.link(", "installed-boots-with-the-network-links-down", "-S"):
            self.assertIn(needle, src, needle)


class DockerForwardGate(unittest.TestCase):
    """Docker's FORWARD DROP killed libvirt NAT VMs (owner-ws 2026-11-12): horcrux-core ships daemon.json ip-forward-no-drop, the gate proves it"""

    def run_gate(self, out):
        steps = []
        HG.docker_forward_gate(lambda cmd, timeout=60: (0, out), lambda n, ok, i="": steps.append((n, ok)))
        return steps[-1]

    def test_decisions(self):
        n, ok = self.run_gate("CFG 1\nDOCKER-ABSENT\nFWD-DONE\n")
        self.assertEqual((n, ok), ("docker-does-not-break-vm-nat-forwarding", True))
        self.assertTrue(self.run_gate("CFG 1\nDOCKER-UP\nPOLICY policy accept\nNETNS-PING-OK\nPOLICY-AFTER-RESTART policy accept\nNETNS-PING-AFTER-RESTART-OK\nFWD-DONE\n")[1])
        self.assertFalse(self.run_gate("CFG 1\nDOCKER-UP\nPOLICY policy drop\nNETNS-PING-FAIL\nFWD-DONE\n")[1])
        self.assertFalse(self.run_gate("CFG 1\nDOCKER-UP\nNETNS-PING-OK\nPOLICY-AFTER-RESTART policy drop\nNETNS-PING-AFTER-RESTART-FAIL\nFWD-DONE\n")[1])  # restart after the VM bridge exists broke it
        self.assertFalse(self.run_gate("CFG 1\nDOCKER-DOWN\nNETNS-PING-OK\nFWD-DONE\n")[1])    # docker installed but not running = not proven
        self.assertFalse(self.run_gate("CFG 0\nDOCKER-ABSENT\nFWD-DONE\n")[1])                  # option missing from daemon.json
        self.assertTrue(self.run_gate("CFG 0\nDOCKER-ABSENT\nNO-HORCRUX-CORE\nFWD-DONE\n")[1])   # Patronus: no docker, no horcrux-core, nothing to prove
        self.assertFalse(self.run_gate("CFG 0\nDOCKER-UP\nNO-HORCRUX-CORE\nNETNS-PING-OK\nNETNS-PING-AFTER-RESTART-OK\nFWD-DONE\n")[1])  # docker present: config still required
        self.assertFalse(self.run_gate("")[1])                                                     # script did not finish = FAIL

    def test_docker_wait_scales_with_the_tcg_timeout_factor(self):
        cmds = []
        HG.docker_forward_gate(lambda cmd, timeout=60: (cmds.append(cmd), (0, "CFG 1\nFWD-DONE\n"))[1], lambda n, ok, i="": None, slow=3.0)
        self.assertTrue(cmds[0].startswith("HXW=180; export HXW; "))
        self.assertEqual(HG.DOCKER_FWD_CHECK.count("${HXW:-60}"), 2)

    def test_outer_budget_covers_two_full_docker_waits_plus_restart(self):
        seen = []
        HG.docker_forward_gate(lambda cmd, timeout=60: (seen.append(timeout), (0, "CFG 1\nFWD-DONE\n"))[1], lambda n, ok, i="": None)
        self.assertGreaterEqual(seen[0], 2 * 60 + 120)

    def test_script_is_valid_shell_and_core_ships_the_option(self):
        subprocess.run(["sh", "-n"], input=HG.DOCKER_FWD_CHECK, text=True, check=True)
        gentoo = os.path.join(os.path.dirname(os.path.dirname(os.path.dirname(os.path.dirname(ROOT)))), "gentoo", "sys-apps", "horcrux-core")
        if os.path.isdir(gentoo):
            import json
            self.assertIs(json.load(open(os.path.join(gentoo, "files", "docker-daemon.json")))["ip-forward-no-drop"], True)
            eb = "".join(open(os.path.join(gentoo, f)).read() for f in os.listdir(gentoo) if f.endswith(".ebuild"))
            self.assertIn("daemon.json", eb)

    def test_containerd_gets_time_to_open_its_socket_on_a_slow_host(self):
        # OpenRC's containerd start_post waits 5 s for the socket and marks the service failed otherwise; docker then never starts (aarch64 TCG zfs-mirror, runs 2877/3005)
        gentoo = os.path.join(os.path.dirname(os.path.dirname(os.path.dirname(os.path.dirname(ROOT)))), "gentoo", "sys-apps", "horcrux-core")
        if os.path.isdir(gentoo):
            m = re.search(r"(?m)^containerd_socket_delay=(\d+)$", open(os.path.join(gentoo, "files", "containerd-rc.conf")).read())
            self.assertTrue(m and int(m.group(1)) >= 60)
            eb = "".join(open(os.path.join(gentoo, f)).read() for f in os.listdir(gentoo) if f.endswith(".ebuild"))
            self.assertIn("newins \"${FILESDIR}\"/containerd-rc.conf horcrux-containerd.conf", eb)
            self.assertIn("insinto /etc/rc.conf.d", eb)

    def test_docker_down_prints_what_the_daemon_left_behind(self):
        self.assertIn("docker_down_diag", HG.DOCKER_FWD_CHECK)
        self.assertIn("containerd", HG.DOCKER_FWD_CHECK)

    def test_netns_veth_has_fixed_macs_so_udev_cannot_rewrite_them(self):
        # a late udev MACAddressPolicy=persistent rewrite stales the netns' neighbour entry for the gateway (aarch64 run 2884)
        self.assertRegex(HG.DOCKER_FWD_CHECK, r"ip link add hxfwdt-h address ([0-9a-f]{2}:){5}[0-9a-f]{2} type veth peer name hxfwdt-n address ([0-9a-f]{2}:){5}[0-9a-f]{2}")
        self.assertIn("NETNS-PING-AFTER-RESTART-OK", HG.DOCKER_FWD_CHECK)

    def test_dhcpcd_ignores_container_and_vm_plumbing(self):
        sr = open(os.path.join(ROOT, "setup-rootfs.sh")).read()
        self.assertRegex(sr, r"denyinterfaces veth\* docker\* br-\* virbr\* vmbr\*")

    def test_wired_into_the_harness(self):
        self.assertIn("HG.docker_forward_gate(", open(os.path.join(ROOT, "qemu-test.py")).read())


class VmScopeGate(unittest.TestCase):
    GOOD = "BIN-HAS-SCOPE\nAPI-CG /openrc.horcrux-api\nGATE-CG /horcrux-vms/hx-gate\nISOLATED\nAPI-RESTARTED yes\nSURVIVED-RESTART\nSCOPE-DONE\n"

    def run_gate(self, out):
        steps = []
        HG.vm_scope_gate(lambda cmd, timeout=60: (0, out), lambda n, ok, i="": steps.append((n, ok)))
        return steps

    def test_passes_when_isolated_and_survived(self):
        self.assertEqual(self.run_gate(self.GOOD), [("vm-processes-outlive-a-manager-restart", True)])

    def test_fails_when_killed_by_the_restart_or_not_isolated_or_binary_lacks_it(self):
        for bad in (self.GOOD.replace("SURVIVED-RESTART", "KILLED-BY-RESTART"),
                    self.GOOD.replace("\nISOLATED", "\nNOT-ISOLATED"),
                    self.GOOD.replace("BIN-HAS-SCOPE", "BIN-NO-SCOPE"),
                    self.GOOD.replace("API-RESTARTED yes", "API-RESTARTED no")):
            self.assertEqual(self.run_gate(bad), [("vm-processes-outlive-a-manager-restart", False)], bad)

    def test_not_applicable_without_the_manager(self):
        self.assertEqual(self.run_gate("SCOPE-NA\nSCOPE-DONE\n"), [("vm-processes-outlive-a-manager-restart", True)])

    def test_script_is_valid_shell(self):
        r = subprocess.run(["sh", "-n", "-c", HG.VM_SCOPE_CHECK], capture_output=True, text=True)
        self.assertEqual(r.returncode, 0, r.stderr)


if __name__ == "__main__":
    unittest.main()
