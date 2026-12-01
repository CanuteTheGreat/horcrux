"""Unit tests for horcrux-idle-gate / -guard / -run (no root, no real /proc, /sys or loginctl):
python3 -m unittest discover -s gentoo/sys-apps/horcrux-idle-gate/tests"""
import os
import shutil
import stat
import subprocess
import tempfile
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
FILES = os.path.join(HERE, "..", "files")
GATE, GUARD, RUN = (os.path.join(FILES, n) for n in ("horcrux-idle-gate", "horcrux-idle-guard", "horcrux-idle-run"))

FAKES = {
    "loginctl": r"""#!/bin/bash
case $1 in
 list-sessions) cat "$FAKE/sessions" 2>/dev/null | awk '{print $1, 1000, "u", "seat0"}' ;;
 show-session) id=$2; p=$4; sed -n "s/^$p=//p" "$FAKE/sess/$id" | head -1 ;;
esac
""",
    "pgrep": r"""#!/bin/bash
# pgrep -u USER -x NAME   -> a pid when $FAKE/proc-<NAME> exists; pgrep -P PID -> children listed in $FAKE/children-PID
if [ "$1" = -P ]; then cat "$FAKE/children-$2" 2>/dev/null; exit 0; fi
n=${4:-}; [ -e "$FAKE/proc-$n" ] && cat "$FAKE/proc-$n" || exit 1
""",
    "runuser": r"""#!/bin/bash
shift 3; exec "$@"
""",
    "gdbus": r"""#!/bin/bash
[ -e "$FAKE/mutter" ] || exit 1; echo "(uint64 $(cat "$FAKE/mutter"),)"
""",
    "xprintidle": r"""#!/bin/bash
[ -e "$FAKE/xidle" ] || exit 1; cat "$FAKE/xidle"
""",
    "ip": r"""#!/bin/bash
cat "$FAKE/ip" 2>/dev/null
""",
    "ping": "#!/bin/bash\nexit 0\n",
    "logger": "#!/bin/bash\nexit 0\n",
    "docker": "#!/bin/bash\nexit 1\n",
}
NOW = 1_800_000_000
def le(ip):
    return "".join("%02X" % int(x) for x in reversed(ip.split(".")))


class Box:
    def __init__(self, t):
        self.d = tempfile.mkdtemp(prefix="hig")
        t.addCleanup(shutil.rmtree, self.d, True)
        self.fake = os.path.join(self.d, "fake")
        self.bin = os.path.join(self.d, "bin")
        for sub in ("proc/net", "sys/class/net", "sys/class/power_supply", "run", "fake/sess", "bin", "var", "cg/horcrux-idle"):
            os.makedirs(os.path.join(self.d, sub), exist_ok=True)
        for n, body in FAKES.items():
            p = os.path.join(self.bin, n)
            open(p, "w").write(body)
            os.chmod(p, 0o755)
        self.conf = os.path.join(self.d, "conf")
        self.w("conf", "HOME_GW_IP=192.0.2.1\nHOME_GW_MAC=aa:bb:cc:00:11:22\nHOME_NET_PREFIX=192.0.2.\nIDLE_MIN=15\nRUN_ACTIVE_S=120\nPSI_MAX=20\nPAUSE_FILE=%s/var/pause\n" % self.d)
        self.route("192.0.2.1", "eth0")
        self.w("proc/net/arp", "IP address HW type Flags HW address Mask Device\n192.0.2.1 0x1 0x2 aa:bb:cc:00:11:22 * eth0\n")
        os.makedirs(os.path.join(self.d, "sys/class/net/eth0/device"), exist_ok=True)
        self.w("fake/ip", "2: eth0    inet 192.0.2.50/24 brd 192.0.2.255 scope global eth0\n")
        self.ac(True)
        self.w("proc/pressure/cpu", "some avg10=1.00 avg60=1.00 avg300=1.00 total=1\n")
        self.w("proc/uptime", "1000.00 900.00\n")

    def w(self, rel, text):
        p = os.path.join(self.d, rel)
        os.makedirs(os.path.dirname(p), exist_ok=True)
        with open(p, "w") as f:
            f.write(text)

    def route(self, gw, nic, extra=""):
        self.w("proc/net/route", "Iface\tDestination\tGateway\tFlags\tRefCnt\tUse\tMetric\tMask\tMTU\tWindow\tIRTT\n"
               f"{nic}\t00000000\t{le(gw)}\t0003\t0\t0\t100\t00000000\t0\t0\t0\n{extra}")

    def ac(self, on, battery=True):
        base = os.path.join(self.d, "sys/class/power_supply")
        shutil.rmtree(base, True)
        os.makedirs(base)
        if battery:
            os.makedirs(base + "/BAT0")
            self.w("sys/class/power_supply/BAT0/type", "Battery\n")
        os.makedirs(base + "/AC")
        self.w("sys/class/power_supply/AC/type", "Mains\n")
        self.w("sys/class/power_supply/AC/online", "1\n" if on else "0\n")

    def session(self, sid="1", user="u1", typ="wayland", cls="user", remote="no", idlehint="yes", since_age=3600, locked="no"):
        with open(os.path.join(self.fake, "sessions"), "a") as f:
            f.write(sid + "\n")
        since = (NOW - since_age) * 1_000_000 if since_age is not None else 0
        self.w(f"fake/sess/{sid}", f"Class={cls}\nType={typ}\nRemote={remote}\nState=active\nName={user}\nIdleHint={idlehint}\nIdleSinceHint={since}\nLockedHint={locked}\n")

    def gnome(self, ms):
        self.w("fake/proc-gnome-shell", "4242\n")
        self.w("proc/4242/environ", "DBUS_SESSION_BUS_ADDRESS=unix:path=/x\0DISPLAY=:0\0")
        self.w("fake/mutter", str(ms))

    def env(self, **kw):
        e = dict(os.environ, PATH=self.bin + ":" + os.environ["PATH"], FAKE=self.fake, HIG_CONF=self.conf, HIG_PROC=self.d + "/proc", HIG_SYS=self.d + "/sys",
                 HIG_NOW=str(NOW), HIG_RUN=self.d + "/run", HIG_CGROOT=self.d + "/cg", REFRESH_ARP="0")
        e.update(kw)
        return e

    def gate(self, *a, **kw):
        r = subprocess.run(["bash", GATE, *a], capture_output=True, text=True, env=self.env(**kw), timeout=30)
        return r.returncode, (r.stdout + r.stderr).strip()


class TestHome(unittest.TestCase):
    def test_all_clear(self):
        b = Box(self)
        self.assertEqual(b.gate("check", "start"), (0, "ok"))

    def test_unconfigured_is_never_home(self):
        b = Box(self)
        b.w("conf", "")
        rc, o = b.gate("check", "start")
        self.assertEqual(rc, 1)
        self.assertIn("not configured", o)

    def test_other_gateway(self):
        b = Box(self)
        b.route("198.51.100.1", "eth0")
        rc, o = b.gate("check", "start")
        self.assertEqual(rc, 1)
        self.assertIn("not the home gateway", o)

    def test_virtual_interface(self):
        b = Box(self)
        b.route("192.0.2.1", "tun0")
        rc, o = b.gate("check")
        self.assertEqual(rc, 1)
        self.assertIn("virtual interface", o)

    def test_vpn_half_routes_on_a_tunnel(self):
        b = Box(self)
        b.route("192.0.2.1", "eth0", f"wg0\t00000000\t{le('10.9.0.1')}\t0003\t0\t0\t50\t80000000\t0\t0\t0\nwg0\t80000000\t{le('10.9.0.1')}\t0003\t0\t0\t50\t80000000\t0\t0\t0\n")
        rc, o = b.gate("check")
        self.assertEqual(rc, 1)
        self.assertIn("VPN", o)

    def test_own_address_outside_home_prefix(self):
        b = Box(self)
        b.w("fake/ip", "2: eth0    inet 203.0.113.9/24 scope global eth0\n")
        rc, o = b.gate("check")
        self.assertEqual(rc, 1)
        self.assertIn("not in the home network", o)

    def test_gateway_mac_must_match_pin(self):
        b = Box(self)
        b.w("proc/net/arp", "IP address HW type Flags HW address Mask Device\n192.0.2.1 0x1 0x2 de:ad:be:ef:00:01 * eth0\n")
        rc, o = b.gate("check")
        self.assertEqual(rc, 1)
        self.assertIn("pinned", o)

    def test_mac_compare_is_case_insensitive_and_no_arp_is_refused(self):
        b = Box(self)
        b.w("conf", open(b.conf).read().replace("aa:bb:cc:00:11:22", "AA:BB:CC:00:11:22"))
        self.assertEqual(b.gate("check")[0], 0)
        b.w("proc/net/arp", "IP address HW type Flags HW address Mask Device\n")
        rc, o = b.gate("check")
        self.assertEqual(rc, 1)
        self.assertIn("ARP", o)


class TestAC(unittest.TestCase):
    def test_battery_only_is_busy(self):
        b = Box(self)
        b.ac(False)
        rc, o = b.gate("check")
        self.assertEqual((rc, o), (1, "busy: on battery power"))

    def test_machine_without_battery_or_supply_counts_as_ac(self):
        b = Box(self)
        shutil.rmtree(b.d + "/sys/class/power_supply")
        os.makedirs(b.d + "/sys/class/power_supply")
        self.assertEqual(b.gate("check")[0], 0)


class TestUser(unittest.TestCase):
    def test_nobody_logged_in(self):
        self.assertEqual(Box(self).gate("check", "start")[0], 0)

    def test_gnome_user_active_blocks_start_and_run(self):
        b = Box(self)
        b.session(idlehint="no", since_age=None)
        b.gnome(5000)
        self.assertIn("active", b.gate("check", "start")[1])
        self.assertEqual(b.gate("check", "start")[0], 1)
        self.assertEqual(b.gate("check", "run")[0], 1)

    def test_gnome_idle_long_enough_allows_start(self):
        b = Box(self)
        b.session()
        b.gnome(20 * 60 * 1000)
        self.assertEqual(b.gate("check", "start")[0], 0)

    def test_run_mode_threshold_is_the_short_one(self):
        b = Box(self)
        b.session()
        b.gnome(60 * 1000)            # input a minute ago: not idle enough to start, and still active for a running job
        self.assertEqual(b.gate("check", "start")[0], 1)
        self.assertEqual(b.gate("check", "run")[0], 1)
        b.gnome(130 * 1000)           # 130 s: a running job may continue, a new one may not start
        self.assertEqual(b.gate("check", "run")[0], 0)
        self.assertEqual(b.gate("check", "start")[0], 1)

    def test_locked_screen_long_enough_wins_over_input_jitter(self):
        b = Box(self)
        b.session(locked="yes", since_age=3600)
        b.gnome(3000)
        self.assertEqual(b.gate("check", "start")[0], 0)
        self.assertEqual(b.gate("check", "run")[0], 0)

    def test_freshly_locked_screen_does_not_count(self):
        b = Box(self)
        b.session(locked="yes", since_age=60, idlehint="yes")
        b.gnome(60 * 1000)
        self.assertEqual(b.gate("check", "start")[0], 1)

    def test_xfce_falls_back_to_xprintidle(self):
        b = Box(self)
        b.session(typ="x11")
        b.w("fake/proc-xfce4-session", "4243\n")
        b.w("proc/4243/environ", "DBUS_SESSION_BUS_ADDRESS=unix:path=/y\0DISPLAY=:0\0XAUTHORITY=/home/u1/.Xauthority\0")
        b.w("fake/xidle", "2000")
        rc, o = b.gate("check", "start")
        self.assertEqual(rc, 1)
        self.assertIn("2 s ago", o)
        b.w("fake/xidle", str(30 * 60 * 1000))
        self.assertEqual(b.gate("check", "start")[0], 0)

    def test_logind_only_session(self):
        b = Box(self)
        b.session(idlehint="no", since_age=None)
        rc, o = b.gate("check", "start")
        self.assertEqual(rc, 1)
        self.assertIn("logind", o)
        b = Box(self)
        b.session(idlehint="yes", since_age=1200)
        self.assertEqual(b.gate("check", "start")[0], 0)
        b = Box(self)
        b.session(idlehint="yes", since_age=100)
        self.assertEqual(b.gate("check", "start")[0], 1)

    def test_ssh_and_greeter_sessions_are_not_the_user(self):
        b = Box(self)
        b.session(sid="1", remote="yes", idlehint="no", since_age=None, typ="tty")
        b.session(sid="2", cls="greeter", idlehint="no", since_age=None)
        self.assertEqual(b.gate("check", "start")[0], 0)

    def test_psi_only_gates_start(self):
        b = Box(self)
        b.w("proc/pressure/cpu", "some avg10=55.00 avg60=1.00 avg300=1.00 total=1\n")
        self.assertEqual(b.gate("check", "start")[0], 1)
        self.assertEqual(b.gate("check", "run")[0], 0)


class TestPause(unittest.TestCase):
    def test_pause_and_resume(self):
        b = Box(self)
        self.assertIn("paused", b.gate("pause", "2")[1])
        rc, o = b.gate("check")
        self.assertEqual(rc, 1)
        self.assertIn("paused", o)
        b.gate("resume")
        self.assertEqual(b.gate("check")[0], 0)


class TestGuard(unittest.TestCase):
    def guard(self, b, seq, iters, extra=None):
        """fake gate answers from a sequence file (one line per call: ok | busy: why)"""
        b.w("seq", "\n".join(seq) + "\n")
        g = os.path.join(b.d, "gate")
        open(g, "w").write('#!/bin/bash\nl=$(head -1 "$SEQ"); sed -i 1d "$SEQ"; echo "$l"; [ "$l" = ok ]\n')
        os.chmod(g, 0o755)
        e = b.env(SEQ=b.d + "/seq", GATE=g, POLL_S="0", CANCEL_WAIT_S="0", HIG_MAX_ITER=str(iters))
        e["HIG_CONF"] = "/nonexistent"
        e["GATE"] = g
        e.update(extra or {})
        return subprocess.run(["bash", GUARD], capture_output=True, text=True, env=e, timeout=60)

    def test_busy_freezes_then_ok_thaws(self):
        b = Box(self)
        open(b.d + "/cg/horcrux-idle/cgroup.freeze", "w").write("0")
        self.guard(b, ["busy: user u1 active (input 1 s ago)"], 1)
        self.assertEqual(open(b.d + "/cg/horcrux-idle/cgroup.freeze").read().strip(), "1")
        self.assertTrue(open(b.d + "/run/state").read().startswith("drain "))
        self.assertIn("u1 active", open(b.d + "/run/state").read())
        self.guard(b, ["busy: x", "ok"], 2)
        self.assertEqual(open(b.d + "/cg/horcrux-idle/cgroup.freeze").read().strip(), "0")
        self.assertTrue(open(b.d + "/run/state").read().startswith("allow "))

    def test_long_freeze_cancels_and_marks(self):
        b = Box(self)
        open(b.d + "/cg/horcrux-idle/cgroup.freeze", "w").write("0")
        open(b.d + "/cg/horcrux-idle/cgroup.procs", "w").write("")
        self.guard(b, ["busy: on battery power"] * 2, 2, {"FREEZE_MAX_S": "0"})
        self.assertTrue(os.path.exists(b.d + "/run/cancelled"))
        self.assertIn("on battery power", open(b.d + "/run/cancelled").read())

    def test_fallback_without_cgroup_stops_registered_trees(self):
        b = Box(self)
        shutil.rmtree(b.d + "/cg")
        os.makedirs(b.d + "/cg")
        p = subprocess.Popen(["sleep", "30"])
        self.addCleanup(p.kill)
        os.makedirs(b.d + "/run/jobs", exist_ok=True)
        open(f"{b.d}/run/jobs/{p.pid}", "w").close()
        self.guard(b, ["busy: user u1 active"], 1)
        with open(f"/proc/{p.pid}/stat") as f:
            self.assertEqual(f.read().split(") ")[1][0], "T")      # stopped
        self.guard(b, ["busy: x", "ok"], 2)
        with open(f"/proc/{p.pid}/stat") as f:
            self.assertNotEqual(f.read().split(") ")[1][0], "T")


class TestRunWrapper(unittest.TestCase):
    def run_(self, b, *a, gate_out="ok", rc=0):
        g = os.path.join(b.d, "gate")
        open(g, "w").write(f'#!/bin/bash\necho "{gate_out}"; exit {rc}\n')
        os.chmod(g, 0o755)
        e = b.env(GATE=g)
        e["HIG_CONF"] = "/nonexistent"
        return subprocess.run(["bash", RUN, *a], capture_output=True, text=True, env=e, timeout=30)

    def test_gated_start_refused_when_busy(self):
        b = Box(self)
        r = self.run_(b, "--gate", "--", "echo", "hi", gate_out="busy: user u1 active", rc=1)
        self.assertEqual(r.returncode, 75)
        self.assertIn("GATE-BUSY: user u1 active", r.stdout)
        self.assertNotIn("hi", r.stdout)

    def test_gated_start_joins_the_cgroup_and_runs(self):
        b = Box(self)
        open(b.d + "/cg/cgroup.controllers", "w").write("cpu\n")
        r = self.run_(b, "--gate", "--", "echo", "hi")
        self.assertEqual((r.returncode, r.stdout.strip()), (0, "hi"))
        self.assertTrue(open(b.d + "/cg/horcrux-idle/cgroup.procs").read().strip().isdigit())

    def test_gated_start_registers_a_pid_without_cgroup_v2(self):
        b = Box(self)
        r = self.run_(b, "--gate", "--", "true")
        self.assertEqual(r.returncode, 0)
        self.assertTrue(os.listdir(b.d + "/run/jobs"))

    def test_attached_helper_is_not_gated(self):
        b = Box(self)
        r = self.run_(b, "--", "echo", "poll", gate_out="busy: x", rc=1)
        self.assertEqual((r.returncode, r.stdout.strip()), (0, "poll"))
        self.assertFalse(os.path.exists(b.d + "/cg/horcrux-idle/cgroup.procs") and open(b.d + "/cg/horcrux-idle/cgroup.procs").read().strip())


if __name__ == "__main__":
    unittest.main()
