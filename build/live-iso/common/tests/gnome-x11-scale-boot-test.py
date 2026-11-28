#!/usr/bin/env python3
"""GNOME on OpenRC: X11 apps get the UI scale from the FIRST login after a fresh boot, without anything else starting X11 clients later.

Why (owner-ws 2026-11-28): gnome-session-openrc-50.0-r3 started gsd-xsettings from /etc/xdg/Xwayland-session.d. Those scripts are run by
gsd-xsettings itself (gnome-settings-daemon's launch_xwayland_services(), after it started), never by mutter, so on a fresh boot nothing
started gsd-xsettings: Xwayland came up at login, Xft.dpi stayed unset and Steam/Qt apps were tiny again after every reboot. The running-
session checks of gnome-session-lifecycle-test.py passed anyway because gsd-xsettings had been started by hand in those sessions.
-r4 starts it from the session (gnome-settings-daemon wants gsd-xsettings).

The test owns the VM: it boots a KEPT installed GNOME disk (qemu-test.py --flow auto --install-only --keep-disks with
tests/data/gnome-session-answers.toml) N times. Per boot:
  * fresh boot -> GDM greeter -> login of the user with QMP key events (gnome-session-lifecycle-test.py's login);
  * boot 1 carries an autostarted X11 client (what a Steam/Nextcloud autostart does: Xwayland starts eagerly at login, as on the owner's
    machine); later boots carry none (Xwayland only on demand / from the session itself);
  * within --deadline s of the login and BEFORE the test opens any X11 connection: a gsd-xsettings of the user serves the session's X
    display and `rc-service -U gsd-xsettings status` is started;
  * gnome-session-openrc-helper x11-scale-status: Xft.dpi = 96 x mutter's UiScalingFactor;
  * the scale follows a monitor change at runtime (1.25 -> X11 UI scale 2 -> Xft.dpi 192) and goes back;
  * gsd-xsettings did not restart in a loop (at most 2 starts since the boot);
  * then the guest powers off and boots again (the reboot the owner does).
--pre-script runs once, as root, on a prep boot before boot 1 (install a package under test), followed by a power-off: every counted boot
is a fresh boot with the package installed. --expect fail turns the run into the RED control (the checks must fail, e.g. on -r3).

    gnome-x11-scale-boot-test.py --disk target.qcow2 --key test_key --out DIR [--boots 2] [--pre-script install.sh] [--expect pass|fail]

Exit 0 = the expectation held. Results: OUT/result.json, per-boot logs and screenshots in OUT/.
"""
import argparse
import importlib.util
import json
import math
import os
import shutil
import signal
import socket
import subprocess
import sys
import tempfile
import time

HERE = os.path.dirname(os.path.abspath(__file__))
_spec = importlib.util.spec_from_file_location("gsl", os.path.join(HERE, "gnome-session-lifecycle-test.py"))
gsl = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(gsl)
BOOT_CPU = os.environ.get("QEMU_TEST_CPU", "qemu64,+ssse3,+sse4.1,+sse4.2,+popcnt,+cx16")
HP = "/usr/libexec/gnome-session-openrc-helper"
# an autostarted X11 client, like Steam's: it connects to the session's X display as soon as the session runs (retrying until Xwayland
# lets it in), so mutter starts Xwayland eagerly at login. It only reads, never sets anything.
EAGER = ("sh -c 'for i in $(seq 60); do d=$(" + HP + " x-display); a=$(" + HP + " x-authority); "
         "[ -n \"$d\" ] && DISPLAY=$d XAUTHORITY=$a xprop -root _NET_SUPPORTING_WM_CHECK >/dev/null 2>&1 && "
         "{ echo \"$(date +%s) $d\" > /tmp/gxb-eager.ok; exec env DISPLAY=$d XAUTHORITY=$a xprop -root -spy _XSETTINGS_S0 >/dev/null 2>&1; }; sleep 1; done'")


def free_port():
    s = socket.socket()
    s.bind(("127.0.0.1", 0))
    p = s.getsockname()[1]
    s.close()
    return p


class Boot:
    """one QEMU boot of the kept disk (virtio-vga + USB keyboard/tablet, QMP, ssh forward)"""

    def __init__(self, a, name):
        self.a, self.name = a, name
        self.sock_dir = tempfile.mkdtemp(prefix="gxb")
        self.qmp = os.path.join(self.sock_dir, "qmp.sock")
        self.port = free_port()
        q = [a.qemu, "-machine", "pc", "-cpu", BOOT_CPU, "-m", str(a.mem), "-smp", str(a.smp),
             "-drive", f"file={a.disk},if=virtio,format=qcow2",
             "-netdev", f"user,id=n0,hostfwd=tcp:127.0.0.1:{self.port}-:22", "-device", "virtio-net-pci,netdev=n0",
             "-device", "virtio-vga,xres=1280,yres=800", "-device", "qemu-xhci,id=xhci", "-device", "usb-kbd,bus=xhci.0",
             "-device", "usb-tablet,bus=xhci.0", "-qmp", f"unix:{self.qmp},server=on,wait=off", "-display", "none", "-no-reboot"]
        if os.access("/dev/kvm", os.W_OK):
            q[1:1] = ["-enable-kvm"]
        self.log = open(os.path.join(a.out, f"qemu-{name}.log"), "w")
        self.proc = subprocess.Popen(q, stdout=self.log, stderr=subprocess.STDOUT)
        self.args = argparse.Namespace(qmp=self.qmp, host="127.0.0.1", port=self.port, key=a.key, user=a.user, out=a.out, vm_out=None, cycles=1)
        self.vm = gsl.VM(self.args)

    def wait_ssh(self, timeout):
        end = time.time() + timeout
        while time.time() < end and self.proc.poll() is None:
            try:
                if self.vm.sh("true", timeout=20)[0] == 0:
                    return True
            except subprocess.TimeoutExpired:
                pass
            time.sleep(5)
        return False

    def poweroff(self):
        try:
            self.vm.sh("(sleep 1; poweroff) >/dev/null 2>&1 &", timeout=30)
        except subprocess.TimeoutExpired:
            pass
        try:
            self.proc.wait(timeout=180)
        except subprocess.TimeoutExpired:
            self.proc.send_signal(signal.SIGKILL)
            self.proc.wait(timeout=20)
        self.log.close()
        shutil.rmtree(self.sock_dir, ignore_errors=True)


class Test:
    def __init__(self, a):
        self.a = a
        self.results, self.failed = [], False

    def check(self, boot, name, ok, detail=""):
        self.results.append({"boot": boot, "check": name, "ok": bool(ok), "detail": detail})
        print(f"[{'PASS' if ok else 'FAIL'}] b{boot} {name} {detail}", flush=True)
        if not ok:
            self.failed = True
        return ok

    def start(self, name):
        b = Boot(self.a, name)
        if not b.wait_ssh(self.a.boot_wait):
            b.proc.send_signal(signal.SIGKILL)
            raise SystemExit(f"[FAIL] {name}: the installed system did not answer ssh within {self.a.boot_wait} s")
        for _ in range(60):  # GDM up before keys are typed at the greeter
            if "gdm" in b.vm.out("ps -eo comm | grep -x -e gdm -e gdm-wayland-ses | head -1"):
                break
            time.sleep(5)
        return b

    def prep(self):
        b = self.start("prep")
        for attempt in range(1, 4):
            with open(self.a.pre_script) as f:
                r = subprocess.run(b.vm.ssh_argv("root", "sh -s"), stdin=f, capture_output=True, text=True, timeout=1800)
            print(f"[{'PASS' if r.returncode == 0 else 'WARN'}] pre-script attempt {attempt} rc={r.returncode}: {(r.stdout + r.stderr).strip()[-1500:]}",
                  flush=True)
            if r.returncode == 0:
                break
            time.sleep(10)
        else:
            b.poweroff()
            raise SystemExit("[FAIL] pre-script failed 3 times")
        b.poweroff()

    def boot(self, n):
        a = self.a
        b = self.start(f"boot{n}")
        vm = b.vm
        run = gsl.Run(b.args)  # its setup(): login password, ssh key of the user, the autostart probes; its login(): the real greeter
        run.held = []
        run.setup()
        uid = run.uid
        eager = n == 1 and not a.no_eager
        desk = f"~{a.user}/.config/autostart/gxb-x11-eager.desktop"
        if eager:
            vm.sh(f"cat > {desk}; chown {a.user}: {desk}", inp=f"[Desktop Entry]\nType=Application\nName=gxb-x11-eager\nExec={EAGER}\n")
        else:
            vm.sh(f"rm -f {desk}")
        vm.sh("rm -f /tmp/gxb-eager.ok")
        self.check(n, "versions", True, vm.out("uname -r; qlist -Iv gnome-base/gnome-session-openrc x11-wm/mutter gnome-base/gnome-settings-daemon")
                   .replace("\n", " "))
        self.check(n, "fresh-boot", True, "uptime " + vm.out("cut -d' ' -f1 /proc/uptime") + " s, no user session yet: "
                   + str([s for s in gsl.seat_sessions(vm, uid)] or "none"))
        sid = run.login(n)
        if not self.check(n, "login", bool(sid), f"session {sid}"):
            vm.shot(f"b{n}-login.png")
            b.poweroff()
            return
        t0 = time.time()
        # 1. gsd-xsettings for the session's X display, checked WITHOUT opening an X11 connection of our own
        hp_user = f"XDG_RUNTIME_DIR=/run/user/{uid} {HP}"

        def serving():
            d = vm.out(f"su - {a.user} -c {gsl.shq(hp_user + ' x-display')}")
            if not d.startswith(":"):
                return None
            for p in vm.out(f"pgrep -u {uid} -x gsd-xsettings || true").split():
                if f"DISPLAY={d}" in vm.out(f"tr '\\0' '\\n' </proc/{p}/environ 2>/dev/null | grep '^DISPLAY='").splitlines():
                    return (d, p)
            return None

        got = run.wait(serving, a.deadline, step=2)
        el = time.time() - t0
        self.check(n, "gsd-xsettings-serves-session-display", bool(got),
                   (f"gsd-xsettings {got[1]} serves {got[0]} {el:.0f} s after the login" if got else
                    f"no gsd-xsettings for the session's X display {a.deadline} s after the login; Xwayland: "
                    + (vm.out(f"pgrep -a -u {uid} -x Xwayland || echo none")[:200]) + "; services: "
                    + vm.out(f"su - {a.user} -c 'XDG_RUNTIME_DIR=/run/user/{uid} rc-status -U 2>/dev/null' | grep -i -e xsettings -e settings-daemon | tr -s ' ' | tr '\\n' ';'")))
        if eager:
            self.check(n, "eager-xwayland-at-login", bool(vm.out("cat /tmp/gxb-eager.ok 2>/dev/null")),
                       "the autostarted X11 client got into Xwayland: " + (vm.out("cat /tmp/gxb-eager.ok 2>/dev/null") or "no"))
        st = vm.out(f"su - {a.user} -c {gsl.shq('XDG_RUNTIME_DIR=/run/user/' + str(uid) + ' rc-service -U gsd-xsettings status')} 2>&1")
        self.check(n, "gsd-xsettings-service-started", "started" in st, repr(st[-120:]))
        # 2. Xft.dpi = 96 x UiScalingFactor (x text scaling) on the session's display
        stat = run.wait(lambda: (lambda o: o if "FAIL" not in o and "OK Xft.dpi" in o else None)(run.as_user(f"{HP} x11-scale-status")), 30, step=3) \
            or run.as_user(f"{HP} x11-scale-status")
        self.check(n, "x11-scale-status", "FAIL" not in stat and "OK Xft.dpi" in stat, repr(stat))
        # 3. a runtime scale change reaches X11 apps (1.25 -> factor 2 -> Xft.dpi 192), then back
        vm.sh("cat > /tmp/gxb-scale.py; chmod 644 /tmp/gxb-scale.py", inp=gsl.Run.SCALE_PROBE.replace('(serial, 2, lm_out, {})', '(serial, 1, lm_out, {})'))
        o = run.as_user("python3 /tmp/gxb-scale.py 1.25")
        try:
            sc = json.loads(o.strip().splitlines()[-1])
            f = math.ceil(sc["applied"][0] - 1e-6)
            want = 96 * f
            s2 = run.wait(lambda: (lambda o: o if f"OK Xft.dpi={want} " in o else None)(run.as_user(f"{HP} x11-scale-status")), 30, step=3) \
                or run.as_user(f"{HP} x11-scale-status")
            self.check(n, "x11-scale-follows-monitor-scale", f"OK Xft.dpi={want} " in s2 and "FAIL" not in s2,
                       f"monitor scale {sc['applied'][0]:.4f} -> {s2!r}")
            run.as_user(f"python3 /tmp/gxb-scale.py {sc['was']}")
        except (ValueError, IndexError, KeyError):
            self.check(n, "x11-scale-follows-monitor-scale", False, f"ApplyMonitorsConfig failed: {o[-300:]}")
        # 4. no restart loop of gsd-xsettings (the -r3 hook restarted the service from inside gsd-xsettings)
        starts = vm.out("grep -a -c 'gsd-xsettings.*\\(Unable to register client\\|starting\\)\\|xsettings-start' /var/log/messages 2>/dev/null; true")
        pids = vm.out(f"pgrep -u {uid} -x gsd-xsettings | wc -l")
        self.check(n, "gsd-xsettings-single-instance", pids.strip() in ("0", "1") and (not got or pids.strip() == "1"), f"{pids.strip()} gsd-xsettings of the user; "
                   f"xsettings start lines in syslog since boot: {starts}")
        if self.failed:
            vm.shot(f"b{n}-fail.png")
            print("  diag: " + vm.out(f"grep -a -i -e xsettings -e 'gnome-session-openrc' /var/log/messages | tail -15")[-2500:], flush=True)
        vm.sh(f"rm -f {desk}")
        b.poweroff()

    def main(self):
        a = self.a
        os.makedirs(a.out, exist_ok=True)
        if a.pre_script:
            self.prep()
        for n in range(1, a.boots + 1):
            self.boot(n)
        res = "FAIL" if self.failed else "PASS"
        held = (res == "PASS") == (a.expect == "pass")
        with open(os.path.join(a.out, "result.json"), "w") as f:
            json.dump({"result": res, "expect": a.expect, "expectation_held": held, "checks": self.results}, f, indent=1)
        nfail = sum(not r["ok"] for r in self.results)
        print(f"RESULT {res}: {len(self.results) - nfail} passed, {nfail} failed (expected {a.expect.upper()}: "
              f"{'held' if held else 'NOT held'})", flush=True)
        return 0 if held else 1


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--disk", required=True, help="kept installed GNOME disk (it is written: pass a throwaway overlay)")
    ap.add_argument("--key", required=True, help="ssh key authorised for root in the guest (qemu-test.py's test_key)")
    ap.add_argument("--out", required=True)
    ap.add_argument("--user", default="owner")
    ap.add_argument("--boots", type=int, default=2)
    ap.add_argument("--deadline", type=int, default=60, help="seconds after the login for gsd-xsettings to serve the session's display")
    ap.add_argument("--pre-script", default="")
    ap.add_argument("--expect", choices=["pass", "fail"], default="pass")
    ap.add_argument("--no-eager", action="store_true", help="no autostarted X11 client on boot 1 either")
    ap.add_argument("--mem", type=int, default=4096)
    ap.add_argument("--smp", type=int, default=4)
    ap.add_argument("--boot-wait", type=int, default=420)
    ap.add_argument("--qemu", default="qemu-system-x86_64")
    sys.exit(Test(ap.parse_args()).main())


if __name__ == "__main__":
    main()
