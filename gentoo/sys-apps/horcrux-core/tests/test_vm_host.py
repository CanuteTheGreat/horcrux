"""horcrux-vm-host: the post-install switch for "Run virtual machines on this computer" (OpenRC and systemd, no root, no init system: dry run + PATH stubs)."""
import os
import stat
import subprocess
import tempfile
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
SCRIPT = os.path.abspath(os.path.join(HERE, "..", "files", "horcrux-vm-host"))
SVCS = ("libvirtd", "horcrux-api", "horcrux-guests", "horcrux-ha-fence")


def box(init, installed=SVCS, enabled=(), guests=0, extra_env=None):
    d = tempfile.mkdtemp()
    bindir = os.path.join(d, "bin")
    os.makedirs(bindir)
    initd, rl = os.path.join(d, "init.d"), os.path.join(d, "runlevel")
    os.makedirs(initd)
    os.makedirs(rl)
    for s in installed:
        open(os.path.join(initd, s), "w").close()
    for s in enabled:
        open(os.path.join(rl, s), "w").close()
    # systemctl stub: list-unit-files knows the installed units, is-enabled reads the same marker dir
    stubs = {
        "systemctl": 'case "$1" in list-unit-files) for s in %s; do [ "$2" = "$s.service" ] && echo "$s.service enabled"; done;; '
                     'is-enabled) n=${2%%.service}; [ -e "%s/$n" ];; esac\n' % (" ".join(installed), rl),
        "virsh": "i=0; while [ $i -lt %d ]; do echo vm$i; i=$((i+1)); done\n" % guests,
        "pgrep": "exit 1\n",       # like the real one when nothing matches: no output, failing exit
        "getent": "exit 2\n",
        "id": 'echo "wheel users"\n',
        "hostname": 'echo test.example.invalid\n',
        "ip": "true\n",
    }
    for n, body in stubs.items():
        p = os.path.join(bindir, n)
        open(p, "w").write("#!/bin/sh\n" + body)
        os.chmod(p, os.stat(p).st_mode | stat.S_IXUSR)
    env = dict(os.environ, PATH=bindir + ":" + os.environ["PATH"], HX_VMHOST_DRY="1", HX_VMHOST_INIT=init, HX_VMHOST_INITD=initd,
               HX_VMHOST_RUNLEVEL=rl, HX_VMHOST_STATE=os.path.join(d, "vm-host"), HORCRUX_WEB_JSON=os.path.join(d, "none.json"), SUDO_USER="")
    env.update(extra_env or {})
    return env


def run(env, *args, stdin=subprocess.DEVNULL):
    r = subprocess.run(["sh", SCRIPT, *args], env=env, capture_output=True, text=True, stdin=stdin)
    return r.returncode, r.stdout + r.stderr


class VmHost(unittest.TestCase):
    def test_on_returns_while_the_guest_service_is_still_starting(self):
        """regression (QEMU run, OpenRC): the background start of horcrux-guests kept the caller's stdout pipe open (fd 3), so `horcrux-vm-host on | tail`
        waited for `horcrux-api guests boot`, which has no time limit. Real (not dry) run with a root `id` and a 20 s `rc-service horcrux-guests start`."""
        import time
        env = box("openrc")
        env.pop("HX_VMHOST_DRY")
        bindir = env["PATH"].split(":")[0]
        for n, body in {"id": '[ "$1" = -u ] && echo 0 || echo "wheel users"\n',
                        "rc-service": '[ "$1" = horcrux-guests ] && sleep 20\nexit 0\n',
                        "rc-update": "exit 0\n", "gpasswd": "exit 0\n", "groupadd": "exit 0\n", "curl": "exit 0\n"}.items():
            with open(os.path.join(bindir, n), "w") as f:
                f.write("#!/bin/sh\n" + body)
            os.chmod(os.path.join(bindir, n), 0o755)
        t0 = time.time()
        r = subprocess.run(["sh", SCRIPT, "on", "--user", "alice"], env=env, capture_output=True, text=True, stdin=subprocess.DEVNULL, timeout=60)
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assertLess(time.time() - t0, 12, "on waited for the guest service")
        self.assertIn("ON", r.stdout)

    def test_on_enables_exactly_the_server_vm_services_openrc(self):
        rc, o = run(box("openrc"), "on", "--user", "alice")
        self.assertEqual(rc, 0, o)
        for s in SVCS:
            self.assertIn(f"+ rc-update add {s} default", o)
            self.assertIn(f"+ rc-service {s} start", o)
        self.assertIn("+ gpasswd -a alice horcrux-admin", o)
        self.assertNotIn("incus", o)
        self.assertRegex(o, r"ON\s+web page: https://test\.example\.invalid/")

    def test_on_systemd(self):
        rc, o = run(box("systemd"), "on", "--user", "alice")
        self.assertEqual(rc, 0, o)
        for s in SVCS:
            self.assertIn(f"+ systemctl enable {s}.service", o)
            self.assertIn(f"+ systemctl start {'--no-block ' if s == 'horcrux-guests' else ''}{s}.service", o)       # the guest service never blocks `on`
        self.assertIn("+ gpasswd -a alice horcrux-admin", o)

    def test_on_skips_services_the_image_lacks_and_needs_the_manager(self):
        rc, o = run(box("openrc", installed=("libvirtd", "horcrux-api")), "on", "--user", "alice")
        self.assertEqual(rc, 0, o)
        self.assertNotIn("horcrux-ha-fence", o)
        rc, o = run(box("openrc", installed=("libvirtd",)), "on", "--user", "alice")
        self.assertEqual(rc, 1)
        self.assertIn("not installed", o)

    def test_on_without_a_user_adds_nobody(self):
        rc, o = run(box("openrc"), "on")
        self.assertEqual(rc, 0, o)
        self.assertNotIn("gpasswd", o)
        self.assertIn("--user NAME", o)
        rc, o = run(box("openrc", extra_env={"SUDO_USER": "bob"}), "on")
        self.assertIn("+ gpasswd -a bob horcrux-admin", o)

    def test_off_without_guests_disables_and_stops(self):
        for init, dis, stop in (("openrc", "rc-update del {s} default", "rc-service {s} stop"), ("systemd", "systemctl disable {s}.service", "systemctl stop {s}.service")):
            rc, o = run(box(init, enabled=SVCS), "off")
            self.assertEqual(rc, 0, o)
            for s in SVCS:
                self.assertIn("+ " + dis.format(s=s), o)
                self.assertIn("+ " + stop.format(s=s), o)
            self.assertLess(o.index(stop.format(s="horcrux-api")), o.index(stop.format(s="libvirtd")))
            self.assertNotIn("destroy", o)
            self.assertNotIn("undefine", o)

    def test_off_with_running_guests_stops_nothing_unasked(self):
        for init in ("openrc", "systemd"):
            rc, o = run(box(init, enabled=SVCS, guests=2), "off")          # stdin is not a terminal: nobody can answer, so the answer is no
            self.assertEqual(rc, 0, o)
            self.assertIn("2 virtual machine(s) are running", o)
            self.assertIn("left running", o)
            self.assertNotRegex(o, r"\+ (rc-service \S+ stop|systemctl stop)")        # no stop command was issued
            for s in SVCS:
                self.assertTrue(("del %s default" % s) in o or ("disable %s.service" % s) in o)
            rc, o = run(box(init, enabled=SVCS, guests=2), "off", "--no")
            self.assertNotRegex(o, r"\+ (rc-service|systemctl stop)")

    def test_off_yes_stops_the_guest_service_before_libvirtd(self):
        rc, o = run(box("openrc", enabled=SVCS, guests=1), "off", "--yes")
        self.assertEqual(rc, 0, o)
        self.assertIn("+ rc-service horcrux-guests stop", o)
        self.assertLess(o.index("rc-service horcrux-guests stop"), o.index("rc-service libvirtd stop"))

    def test_no_guests_at_all_is_not_a_number_error(self):
        rc, o = run(box("openrc", enabled=SVCS, guests=0), "off")
        self.assertEqual(rc, 0, o)
        self.assertNotIn("integer expression", o)
        self.assertNotIn("integer expected", o)

    def test_status_both_ways_and_idempotent(self):
        rc, o = run(box("openrc", enabled=("horcrux-api",)), "status")
        self.assertRegex(o, r"ON\s+web page: https://")
        rc, o = run(box("openrc"), "status")
        self.assertIn("off", o)
        self.assertIn("sudo horcrux-vm-host on", o)
        rc, o = run(box("systemd", enabled=("horcrux-api",)), "status")
        self.assertRegex(o, r"ON\s+web page")

    def test_web_port_from_web_json(self):
        env = box("openrc", enabled=("horcrux-api",))
        open(env["HORCRUX_WEB_JSON"], "w").write('{"port": 8006}')
        rc, o = run(env, "status")
        self.assertIn(":8006/", o)

    def test_bad_arguments(self):
        rc, o = run(box("openrc"), "sideways")
        self.assertEqual(rc, 1)
        self.assertIn("usage", o)


if __name__ == "__main__":
    unittest.main()
