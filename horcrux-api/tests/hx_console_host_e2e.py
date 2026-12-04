#!/usr/bin/env python3
"""Horcrux Console: this computer's own desktop (C6) end to end.

The Horcrux desktop edition (GNOME on OpenRC, installed from the published
ISO with qemu-test.py --flow auto) boots in QEMU with the job-built
horcrux-api, web UI and horcrux-guest-agent (PipeWire build) copied in, and
headless Chromium on the runner signs in to the node's web UI:

  (a) nobody signed in: `owner` opens "This computer's desktop"; the node
      opens a PAM login session (horcrux-desktop, registered with elogind),
      gnome-shell --headless with a virtual monitor sized to the window;
      picture; keys typed into a terminal run a command there (checked over
      ssh); the session is signed out after the idle time;
  (b) `owner` signed in at the VM's own GDM greeter (QMP keyboard): the
      desktop agent of the session (XDG autostart) answers; the viewer
      waits for consent; the ScreenCast/RemoteDesktop portal dialog on the
      VM's screen is answered with the VM's own keyboard; picture and typed
      keys work; the next session is allowed without a dialog (the portal's
      restore token);
  (c) another administrator (`carol`) asks for owner's session and the
      dialog is refused on the VM: the viewer is told, nothing is shown;
  (d) `bob` (VMAdmin through the hxvm group, no Sys.Console.Desktop) is
      refused another user's desktop (status explains, ticket 403);
  (e) Pixel 7, dark: the page and the desktop fit the phone.

The media goes through the node's relay (TURN, forced) forwarded into the
VM: the runner cannot reach the VM's own addresses (user-mode network).
Results: `ok - ...` / `FAIL ...`, LATENCY/RESULTS lines, OUT/host-e2e.json,
screenshots (browser and the VM's screen) in OUT.

    hx_console_host_e2e.py --disk target.qcow2 --key test_key --api horcrux-api
        --ui dist --agent horcrux-guest-agent --repo . --out DIR
"""
import argparse
import importlib.util
import json
import re
import os
import shlex
import shutil
import signal
import socket
import ssl
import statistics
import subprocess
import sys
import tempfile
import time
import urllib.error
import urllib.request

HERE = os.path.dirname(os.path.abspath(__file__))
ap = argparse.ArgumentParser()
ap.add_argument("--disk", required=True, help="installed desktop edition (qcow2; a snapshot overlay is used, the disk is not changed)")
ap.add_argument("--vars", default="", help="the install's UEFI variables (qemu-test.py's OVMF_VARS.fd; empty: legacy BIOS boot)")
ap.add_argument("--key", required=True, help="root ssh key of the installed system (qemu-test.py's test_key)")
ap.add_argument("--api", required=True)
ap.add_argument("--ui", required=True)
ap.add_argument("--agent", required=True)
ap.add_argument("--repo", default=os.path.abspath(os.path.join(HERE, "..", "..")))
ap.add_argument("--out", required=True)
ap.add_argument("--user", default="owner")
ap.add_argument("--qemu", default="qemu-system-x86_64")
ap.add_argument("--mem", type=int, default=6144)
ap.add_argument("--smp", type=int, default=4)
ap.add_argument("--relay-port", type=int, default=3478)
ap.add_argument("--keep", action="store_true", help="leave the VM running at the end (debugging)")
A = ap.parse_args()
OUT = A.out
os.makedirs(OUT, exist_ok=True)
_spec = importlib.util.spec_from_file_location(
    "gsl", os.path.join(A.repo, "build/live-iso/common/tests/gnome-session-lifecycle-test.py"))
gsl = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(gsl)
PW = gsl.LOGIN_PASSWORD  # test-only password (the greeter login types it)
USER = A.user
CTX = ssl.create_default_context()
CTX.check_hostname = False
CTX.verify_mode = ssl.CERT_NONE
RESULTS = {}
FAILS = []
T_START = time.time()


def free_port():
    s = socket.socket()
    s.bind(("127.0.0.1", 0))
    p = s.getsockname()[1]
    s.close()
    return p


def dump():
    RESULTS["fails"] = FAILS
    RESULTS["secs"] = round(time.time() - T_START)
    with open(f"{OUT}/host-e2e.json", "w") as f:
        json.dump(RESULTS, f, indent=1)


BOOT = None


def check(cond, what, fatal=True):
    if not cond:
        FAILS.append(what)
        print("FAIL " + what, flush=True)
        if BOOT:
            BOOT.vm.shot(f"fail-{len(FAILS)}.png")
        if fatal:
            dump()
            diag_vm()
            finish(1)
        return False
    print("ok -", what, flush=True)
    return True


def wait_for(fn, secs, every=1.0):
    end = time.time() + secs
    v = None
    while time.time() < end:
        v = fn()
        if v:
            return v
        time.sleep(every)
    return v


def latency_summary(name, values):
    v = sorted(x for x in values if x is not None)
    if not v:
        return None
    d = {"samples": len(v), "median_ms": round(statistics.median(v), 1),
         "p90_ms": round(v[min(len(v) - 1, int(len(v) * 0.9))], 1),
         "min_ms": round(min(v), 1), "max_ms": round(max(v), 1)}
    print("LATENCY " + json.dumps({name: d}), flush=True)
    RESULTS[name] = d
    return d


# ------------------------------------------------------------------ the VM
class Boot:
    """The installed disk under a throw-away overlay: virtio-vga 1280x800,
    USB keyboard/tablet, QMP, ssh + the relay (UDP and
    TCP) forwarded to the runner's loopback."""

    def __init__(self):
        self.dir = tempfile.mkdtemp(prefix="hxh", dir=OUT)
        self.qmp = os.path.join(self.dir, "qmp.sock")
        self.overlay = os.path.join(self.dir, "overlay.qcow2")
        subprocess.check_call(["qemu-img", "create", "-q", "-f", "qcow2", "-F", "qcow2", "-b",
                               os.path.abspath(A.disk), self.overlay])
        self.ssh, self.https, rp = free_port(), free_port(), A.relay_port
        fwd = (f"hostfwd=tcp:127.0.0.1:{self.ssh}-:22,"
               f"hostfwd=tcp:127.0.0.1:{rp}-:{rp},hostfwd=udp:127.0.0.1:{rp}-:{rp}")
        q = [A.qemu, "-machine", "pc", "-cpu", os.environ.get("QEMU_TEST_CPU", "host" if os.access("/dev/kvm", os.W_OK) else "max"),
             "-m", str(A.mem), "-smp", str(A.smp),
             "-drive", f"file={self.overlay},if=virtio,format=qcow2",
             "-netdev", f"user,id=n0,{fwd}", "-device", "virtio-net-pci,netdev=n0",
             "-device", "virtio-vga,xres=1280,yres=800", "-device", "qemu-xhci,id=xhci", "-device", "usb-kbd,bus=xhci.0",
             "-device", "usb-tablet,bus=xhci.0", "-qmp", f"unix:{self.qmp},server=on,wait=off", "-display", "none", "-no-reboot"]
        if A.vars:
            code = next((c for c in ("/usr/share/OVMF/OVMF_CODE_4M.fd", "/usr/share/OVMF/OVMF_CODE.fd",
                                     "/usr/share/edk2/x64/OVMF_CODE.4m.fd") if os.path.exists(c)), None)
            if not code:
                raise SystemExit("FAIL no OVMF firmware (apt: ovmf)")
            nv = os.path.join(self.dir, "OVMF_VARS.fd")
            shutil.copyfile(A.vars, nv)
            q[q.index("pc")] = "q35"
            q += ["-drive", f"if=pflash,format=raw,readonly=on,file={code}", "-drive", f"if=pflash,format=raw,file={nv}"]
        if os.access("/dev/kvm", os.W_OK):
            q[1:1] = ["-enable-kvm"]
        self.log = open(os.path.join(OUT, "qemu.log"), "w")
        self.proc = subprocess.Popen(q, stdout=self.log, stderr=subprocess.STDOUT)
        self.args = argparse.Namespace(qmp=self.qmp, host="127.0.0.1", port=self.ssh, key=A.key, user=USER, out=OUT,
                                       vm_out=None, cycles=1)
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

    def put(self, local, remote, mode="0755"):
        with open(local, "rb") as f:
            r = subprocess.run(self.vm.ssh_argv("root", f"install -D -m {mode} /dev/stdin {shlex.quote(remote)}"),
                               stdin=f, capture_output=True, timeout=900)
        return r.returncode == 0, (r.stdout + r.stderr).decode(errors="replace")[-400:]

    def click(self, x, y, button="left"):
        """A click on the VM's own screen (USB tablet, 1280x800)."""
        ax, ay = int(x * 32767 / 1279), int(y * 32767 / 799)
        ev = [{"type": "abs", "data": {"axis": "x", "value": ax}}, {"type": "abs", "data": {"axis": "y", "value": ay}}]
        self.vm.qmp("input-send-event", events=ev)
        time.sleep(0.1)
        self.vm.qmp("input-send-event", events=[{"type": "btn", "data": {"down": True, "button": button}}])
        time.sleep(0.08)
        self.vm.qmp("input-send-event", events=[{"type": "btn", "data": {"down": False, "button": button}}])

    def stop(self):
        try:
            self.vm.sh("(sleep 1; poweroff) >/dev/null 2>&1 &", timeout=30)
            self.proc.wait(timeout=120)
        except Exception:  # noqa: BLE001
            self.proc.send_signal(signal.SIGKILL)
            self.proc.wait(timeout=20)
        self.log.close()
        shutil.rmtree(self.dir, ignore_errors=True)


def sh(cmd, timeout=300, inp=None):
    return BOOT.vm.sh(cmd, timeout=timeout, inp=inp)


def out(cmd, **kw):
    return sh(cmd, **kw)[1]


def finish(code):
    dump()
    if BOOT and not A.keep:
        for f, cmd in (("node.log", "tail -400 /var/log/horcrux/horcrux-api.log 2>/dev/null; tail -200 /var/log/messages"),
                       ("vm-processes.txt", "ps -eo user,pid,args --forest")):
            try:
                open(os.path.join(OUT, f), "w").write(out(cmd, timeout=60))
            except Exception:  # noqa: BLE001
                pass
        BOOT.stop()
    sys.exit(code)


def diag_vm():
    try:
        print("DIAG sessions:\n" + out("loginctl list-sessions --no-legend; for s in $(loginctl list-sessions --no-legend | awk '{print $1}'); do "
                                       "loginctl show-session $s -p Id -p Name -p Type -p Class -p State -p Service -p Active | tr '\\n' ' '; echo; done"), flush=True)
        print("DIAG agents:\n" + out("ps -eo user,pid,etimes,args | grep -e horcrux -e gnome-shell -e portal -e pipewire | grep -v grep; "
                                     "ls -la /run/user/*/horcrux-console 2>&1"), flush=True)
        print("DIAG console log:\n" + out("sed 's/\\x1b\\[[0-9;]*m//g' /var/log/horcrux/horcrux-api.log 2>/dev/null | grep -i -E 'hxc|console|desktop input|guest agent|headless|consent' | tail -80")[-9000:], flush=True)
        print("DIAG node log:\n" + out("tail -60 /var/log/horcrux/horcrux-api.log 2>/dev/null || tail -60 /var/log/messages")[-6000:], flush=True)
    except Exception as e:  # noqa: BLE001
        print(f"DIAG: {e}", flush=True)


# ------------------------------------------------------------- web API
BASE = None


def call(method, path, body=None, token=None, ok=(200, 201, 202, 204), timeout=120):
    data = None if body is None else json.dumps(body).encode()
    req = urllib.request.Request(BASE + "/api" + path, data=data, method=method)
    req.add_header("Content-Type", "application/json")
    if token:
        req.add_header("Authorization", "Bearer " + token)
    try:
        with urllib.request.urlopen(req, context=CTX, timeout=timeout) as r:
            status, text = r.status, r.read().decode()
    except urllib.error.HTTPError as e:
        status, text = e.code, e.read().decode()
    except (urllib.error.URLError, OSError) as e:  # not up yet (TLS reset, refused)
        status, text = 0, str(e)
    if ok is not None and status not in ok:
        check(False, f"{method} {path} -> {status}: {text[:400]}")
    try:
        return status, json.loads(text) if text else None
    except ValueError:
        return status, text


def login(user):
    st, r = call("POST", "/auth/login", {"username": user, "password": PW}, ok=None)
    if st != 200:
        print(f"DIAG login {user} -> {st}:\n" + out(f"id {user}; getent group hxvm wheel; grep -n -E '^\\[|groups' /etc/horcrux/config.toml"), flush=True)
        check(False, f"POST /auth/login ({user}) -> {st}: {str(r)[:300]}")
        return None
    return r.get("ticket") or r.get("token")


def audit_text(token):
    _, ev = call("GET", "/audit/events?limit=1000", token=token, ok=None)
    return json.dumps(ev)


# =================================================================== run
t0 = time.time()
BOOT = Boot()
check(BOOT.wait_ssh(600), f"the installed desktop edition boots and answers ssh ({time.time() - t0:.0f} s)")
BASE = f"https://127.0.0.1:{BOOT.https}"
vm = BOOT.vm
run = gsl.Run(BOOT.args)
run.held = []
check(run.wait(run.greeter_up, 240, step=3), "GDM's greeter is up on seat0 (nobody signed in)")
RESULTS["versions"] = out("uname -r; qlist -Iv x11-wm/mutter gnome-base/gnome-shell gnome-base/gdm sys-apps/xdg-desktop-portal "
                          "sys-apps/xdg-desktop-portal-gnome media-video/pipewire sys-auth/elogind 2>/dev/null")
print("versions: " + RESULTS["versions"].replace("\n", ", "), flush=True)

# ---- the job's build in the VM (manager, UI, agent, packaging files)
# the image's own node may have been (half) migrated by an older build on first boot: the job's build starts from a fresh database
sh("rc-service horcrux-api stop >/dev/null 2>&1; rm -f /var/lib/horcrux/horcrux.db /var/lib/horcrux/horcrux.db-wal /var/lib/horcrux/horcrux.db-shm; true", timeout=120)
for local, remote, mode in ((A.api, "/usr/bin/horcrux-api", "0755"), (A.agent, "/usr/bin/horcrux-guest-agent", "0755"),
                            (f"{A.repo}/deploy/desktop/horcrux-desktop-headless", "/usr/libexec/horcrux/horcrux-desktop-headless", "0755"),
                            (f"{A.repo}/deploy/pam/horcrux-desktop", "/etc/pam.d/horcrux-desktop", "0644"),
                            (f"{A.repo}/packaging/linux/horcrux-console-agent.desktop", "/etc/xdg/autostart/horcrux-console-agent.desktop", "0644"),
                            (f"{A.repo}/packaging/linux/org.horcrux.ConsoleAgent.desktop",
                             "/usr/share/applications/org.horcrux.ConsoleAgent.desktop", "0644")):
    ok, msg = BOOT.put(local, remote, mode)
    check(ok, f"copied {os.path.basename(local)} to {remote} ({msg.strip()[-200:]})")
tar = subprocess.run(["tar", "-C", A.ui, "-cf", "-", "."], capture_output=True, check=True).stdout
rc, o = sh("rm -rf /usr/share/horcrux/ui && mkdir -p /usr/share/horcrux/ui && tar -C /usr/share/horcrux/ui -xf -", inp=None) \
    if False else (None, None)
r = subprocess.run(BOOT.vm.ssh_argv("root", "rm -rf /usr/share/horcrux/ui && mkdir -p /usr/share/horcrux/ui && tar -C /usr/share/horcrux/ui -xf -"),
                   input=tar, capture_output=True, timeout=600)
check(r.returncode == 0, "the job's web UI copied to /usr/share/horcrux/ui")
missing = out("ldd /usr/bin/horcrux-api /usr/bin/horcrux-guest-agent | grep 'not found' || true")
check(not missing.strip(), f"the job-built horcrux-api and agent find their libraries in the image ({missing.strip()[:300]!r})")
check("pipewire" in out("ldd /usr/bin/horcrux-guest-agent"), "the agent is the PipeWire build (links libpipewire-0.3)")
# accounts: owner (wheel, the installer's user), carol (wheel), bob (VMAdmin through hxvm: no Sys.Console.Desktop)
rc, o = sh(f"""set -e
getent group hxvm >/dev/null || groupadd hxvm
id carol >/dev/null 2>&1 || useradd -m -G wheel carol
id bob >/dev/null 2>&1 || useradd -m -G hxvm bob
id -nG {USER} | grep -qw wheel || usermod -aG wheel {USER}
h=$(openssl passwd -6 '{PW}'); for u in {USER} carol bob; do usermod -p "$h" $u; done
c=/etc/horcrux/config.toml; touch $c
grep -q '^operator_groups' $c || {{ if grep -q '^\\[auth\\]' $c; then sed -i '/^\\[auth\\]/a operator_groups = ["hxvm"]' $c; else printf '\\n[auth]\\noperator_groups = ["hxvm"]\\n' >> $c; fi; }}
# the web login signs host accounts in through the product's PAM service (the ebuild's pamd_mimic_system); the
# image may not carry it, as the job's binary is copied in instead of the package being emerged
[ -e /etc/pam.d/horcrux ] || printf 'auth\\t\\tinclude\\t\\tsystem-auth\\naccount\\t\\tinclude\\t\\tsystem-auth\\n' > /etc/pam.d/horcrux
rc-service libvirtd start >/dev/null 2>&1 || true
rc-service horcrux-api start
""", timeout=300)
check(rc == 0, f"accounts owner/carol (wheel) and bob (hxvm -> VMAdmin), horcrux-api started ({o[-300:]!r})")
# the node listens where its config says ([server] port; the image default may differ from 443):
# read the port from its own log and forward it, rather than assuming one
port = wait_for(lambda: (re.findall(r"API listening on https://[^:]+:(\d+)",
                                    out("sed 's/\\x1b\\[[0-9;]*m//g' /var/log/horcrux/horcrux-api.log 2>/dev/null | tail -400"))
                         or [None])[-1], 120, 2)
check(bool(port), f"the node logs the HTTPS port it listens on ({port})")
BOOT.vm.qmp("human-monitor-command", **{"command-line": f"hostfwd_add tcp:127.0.0.1:{BOOT.https}-:{port}"})
up = wait_for(lambda: call("GET", "/console/settings", ok=None)[0] in (200, 401, 403) or None, 180, 2)
check(bool(up), f"the node's web UI answers on the VM's port {port} ({BASE})")
uid = gsl.uid_of(vm, USER)
RESULTS["owner_uid"] = uid
OWNER = login(USER)
CAROL = login("carol")
BOB = login("bob")
check(bool(OWNER and CAROL and BOB), "owner, carol and bob sign in to the web UI with their computer passwords (PAM)")

# ---- node settings: the relay (the runner reaches the VM through it only), short idle
_, s = call("GET", "/console/settings", token=OWNER)
hd = s.get("host_desktop") or {}
check(hd.get("enabled") is True and hd.get("headless") is True and hd.get("headless_pam_service") == "horcrux-desktop",
      f"console settings carry the host desktop section, on by default ({hd})")
code, bad = call("PUT", "/console/settings", dict(s, host_desktop=dict(hd, agent_socket="/abs/agent.sock")), token=OWNER, ok=None)
check(code in (400, 422), f"an absolute agent socket path is refused ({code}: {str(bad)[:160]})")
s["host_desktop"] = dict(hd, headless_idle_secs=60)
s["wan"] = dict(s.get("wan") or {}, enabled=True, relay_port=A.relay_port, relay_tcp=True, force_relay=True,
                relay_listen_address="0.0.0.0")
_, s = call("PUT", "/console/settings", s, token=OWNER)
check(s["host_desktop"]["headless_idle_secs"] == 60 and s["wan"]["enabled"], "console settings: relay on (forced), headless idle 60 s")
_, relay = call("GET", "/console/relay", token=OWNER, ok=None)
check(bool((relay or {}).get("running")), f"the node's relay runs ({relay})")


def status(token, who="me"):
    return call("GET", f"/console/host/{who}/hxc/status", token=token, ok=None)


# ---- (d) RBAC: bob may not view owner's desktop; carol may ask, but nobody is signed in
c, st = status(BOB, USER)
check(c == 200 and not st.get("available") and "Sys.Console.Desktop" in (st.get("reason") or ""),
      f"(d) bob's view of {USER}'s desktop is refused and the page says why ({st.get('reason')!r})")
c, t = call("POST", f"/console/host/{USER}/hxc/ticket", {"conn_id": "e2e"}, token=BOB, ok=None)
check(c == 403, f"(d) bob gets no ticket for {USER}'s desktop (HTTP {c}: {str(t)[:160]})")
c, st = status(CAROL, USER)
check(c == 200 and not st.get("available") and "not signed in" in (st.get("reason") or ""),
      f"(d) carol (Sys.Console.Desktop) is told {USER} is signed in to no desktop and no headless session is started "
      f"for someone else ({st.get('reason')!r})")
c, st = status(OWNER)
check(c == 200 and st.get("available") and (st.get("host") or {}).get("headless"),
      f"(a) owner, signed in nowhere, is offered a headless desktop session ({st})")
c, st = status(OWNER, "..%2Fetc")
check(c == 400, f"an account name with a path in it is refused ({c})")

from playwright.sync_api import sync_playwright  # noqa: E402


def login_context(browser, user, **kw):
    ctx = browser.new_context(ignore_https_errors=True, permissions=["clipboard-read", "clipboard-write"], **kw)
    r = ctx.request.post(BASE + "/api/auth/login", data={"username": user, "password": PW})
    assert r.ok, f"browser login {user}: {r.status}"
    return ctx


def region_trial(t, action, timeout=5):
    t.evaluate("window.hxc.watchRegion(0,0,window.hxc.guest.width,window.hxc.guest.height)")
    t.evaluate(action)
    end = time.time() + timeout
    while time.time() < end:
        v = t.evaluate("window.hxc.regionChangeMs")
        if v is not None:
            return v
        time.sleep(0.03)
    t.evaluate("window.hxc.watch = null")
    return None


def quiet(t, ms=1200, secs=20):
    end = time.time() + secs
    while time.time() < end:
        if t.evaluate("performance.now() - (window.hxc.lastChangeAt || 0)") > ms:
            return True
        time.sleep(0.2)
    return False


def key(code):
    return f"window.hxc.sendKey('{code}', true); window.hxc.sendKey('{code}', false);"


KEYCODE = {c: "Key" + c.upper() for c in "abcdefghijklmnopqrstuvwxyz"}
KEYCODE.update({str(d): "Digit" + str(d) for d in range(10)})
KEYCODE.update({" ": "Space", "-": "Minus", ".": "Period", "/": "Slash", "\n": "Enter"})


def picture_spread(fr):
    return fr.evaluate("""() => { const v = document.querySelector('video'); if (!v || !v.videoWidth) return null;
        const c = document.createElement('canvas'); c.width = 160; c.height = 100;
        const g = c.getContext('2d'); g.drawImage(v, 0, 0, 160, 100);
        const d = g.getImageData(0, 0, 160, 100).data; let n = 0, s = 0, s2 = 0;
        for (let i = 0; i < d.length; i += 4) { const y = 0.3 * d[i] + 0.59 * d[i + 1] + 0.11 * d[i + 2]; n++; s += y; s2 += y * y; }
        const m = s / n; return Math.sqrt(Math.max(0, s2 / n - m * m)); }""")


def host_sessions(token=None, who=USER):
    _, ss = call("GET", f"/console/host/{who}/hxc/sessions", token=token or OWNER, ok=None)
    return ss if isinstance(ss, list) else []


def diag_client(page, fr, name):
    try:
        page.screenshot(path=f"{OUT}/{name}-failed.png")
        info = fr.evaluate("""async () => { const h = window.hxc || {}; const r = {state: h.state, err: h.lastError, consent: h.consent,
            video: h.guestVideo, status: h.status, pc: h.pc ? [h.pc.connectionState, h.pc.iceConnectionState] : null, cands: []};
            if (h.pc) { const st = await h.pc.getStats(); st.forEach(s => {
              if (s.type === 'remote-candidate' || s.type === 'local-candidate') r.cands.push([s.type, s.address, s.port, s.protocol, s.candidateType]); }); }
            return r; }""")
        print(f"DIAG {name}: {json.dumps(info)[:3000]}", flush=True)
        print(f"DIAG sessions: {json.dumps(host_sessions())[:1500]}", flush=True)
    except Exception as e:  # noqa: BLE001
        print(f"DIAG {name}: {e}", flush=True)
    diag_vm()


def open_desktop(ctx, name, who=None, until=("connected",), secs=120):
    """The UI's "This computer's desktop" page, then "Open here"; returns
    (page, frame, t0 of the click)."""
    page = ctx.new_page()
    page.on("pageerror", lambda e: print(f"[{name} pageerror] {e}", flush=True))
    page.on("console", lambda m: print(f"[{name} console {m.type}] {m.text[:300]}", flush=True)
            if m.type in ("error",) else None)
    page.goto(f"{BASE}/system/desktop")
    if who:
        page.click("#host-desktop-other summary")
        page.fill("#host-desktop-user", who)
        page.click("#host-desktop-user-check")
    page.wait_for_selector("#host-desktop-open, #hxc-host-unavailable", timeout=60000)
    if page.query_selector("#hxc-host-unavailable"):
        page.screenshot(path=f"{OUT}/{name}-unavailable.png")
        check(False, f"{name}: the desktop page offers the desktop ({page.inner_text('#hxc-host-unavailable')})")
    summary = page.inner_text("#host-desktop-summary")
    t0 = time.time()
    page.click("#host-desktop-open")
    fr = page.wait_for_selector("#hxc-frame", timeout=30000).content_frame()
    cond = " || ".join(f"window.hxc.state === '{u}'" for u in until + ("failed",))
    try:
        fr.wait_for_function(f"window.hxc && ({cond})", timeout=secs * 1000)
    except Exception as e:  # noqa: BLE001
        diag_client(page, fr, name)
        check(False, f"{name}: the console reaches {until} ({str(e)[:120]})")
    return page, fr, t0, summary


def picture(page, fr, name, t0, secs=90):
    try:
        fr.wait_for_function("window.hxc.state === 'connected' && window.hxc.framesDecoded > 0", timeout=secs * 1000)
    except Exception as e:  # noqa: BLE001
        diag_client(page, fr, name)
        check(False, f"{name}: a picture arrives ({fr.evaluate('window.hxc.lastError')}; {str(e)[:100]})")
    ms = (time.time() - t0) * 1000
    fr.wait_for_function("window.hxc.framesDecoded > 3", timeout=secs * 1000)
    return ms


def session_env(user_uid, comm="gnome-shell"):
    """WAYLAND_DISPLAY / DBUS_SESSION_BUS_ADDRESS / XDG_RUNTIME_DIR of the
    user's compositor (to start a terminal in that session)."""
    pid = out(f"pgrep -u {user_uid} -x {comm} | head -1").strip()
    if not pid:
        return None
    env = dict(l.split("=", 1) for l in out(f"tr '\\0' '\\n' </proc/{pid}/environ").splitlines() if "=" in l)
    rt = env.get("XDG_RUNTIME_DIR", f"/run/user/{user_uid}")
    wl = env.get("WAYLAND_DISPLAY") or (out(f"ls {rt} | grep -E '^wayland-[0-9]+$' | head -1").strip() or None)
    bus = env.get("DBUS_SESSION_BUS_ADDRESS")
    return {"XDG_RUNTIME_DIR": rt, "WAYLAND_DISPLAY": wl, "DBUS_SESSION_BUS_ADDRESS": bus} if wl and bus else None


def start_terminal(env, cwd_name):
    e = " ".join(f"{k}={shlex.quote(v)}" for k, v in env.items() if v)
    sh(f"install -d -o {USER} -g {USER} ~{USER}/{cwd_name}")
    cmd = f"cd ~/{cwd_name} && env {e} GDK_BACKEND=wayland setsid terminator -u >/tmp/hxh-term-{cwd_name}.log 2>&1 < /dev/null &"
    # detached completely (su and its session hold the ssh channel open otherwise)
    sh(f"setsid -f su - {USER} -c {shlex.quote(cmd)} >/dev/null 2>&1 </dev/null", timeout=60)
    return wait_for(lambda: out(f"pgrep -u {USER} -f terminator | head -1").strip(), 30, 1)


def type_and_check(fr, page, name, word, dirname):
    """Click the middle of the screen (the new terminal), type `touch WORD`
    + Enter through the console, check the file exists in that directory."""
    quiet(fr)
    g = fr.evaluate("window.hxc.guest")
    fr.evaluate(f"window.hxc.press({g['width'] // 2}, {g['height'] // 2}, 0)")
    time.sleep(0.15)
    fr.evaluate("window.hxc.release(0)")
    time.sleep(0.8)
    quiet(fr)
    lat = []
    for ch in f"touch {word}":
        act = key(KEYCODE[ch])
        if ch != " ":
            lat.append(region_trial(fr, act))
        else:
            fr.evaluate(act)
        time.sleep(0.15)
    fr.evaluate(key("Enter"))
    ran = wait_for(lambda: sh(f"test -f ~{USER}/{dirname}/{word}")[0] == 0, 15)
    page.screenshot(path=f"{OUT}/{name}-typed.png")
    return ran, lat


def consent_dialog_answer(allow):
    """The portal's dialog on the VM's own screen, answered with the VM's
    own keyboard (Tab to the button, Enter), as the person at the desktop
    would. Screenshots before and after."""
    BOOT.vm.shot(f"consent-{'allow' if allow else 'deny'}-before.png")
    if allow:
        # GNOME's remote desktop dialog: the single monitor is selected;
        # the confirm button is the dialog's default ("Share")
        for keys in (["ret"], ["tab"], ["ret"]):
            BOOT.vm.key(*keys)
            time.sleep(0.6)
    else:
        BOOT.vm.key("esc")
    time.sleep(1)
    BOOT.vm.shot(f"consent-{'allow' if allow else 'deny'}-after.png")


with sync_playwright() as pw:
    browser = pw.chromium.launch(args=["--autoplay-policy=no-user-gesture-required"])

    # ======================================================= (a) headless
    owner = login_context(browser, USER, viewport={"width": 1280, "height": 860})
    page, fr, t0, summary = open_desktop(owner, "headless")
    check("headless desktop session" in summary, f"(a) the page says a headless session will be started ({summary!r})")
    first = picture(page, fr, "headless", t0, secs=150)
    RESULTS["headless_open_to_first_picture_ms"] = round(first)
    print("LATENCY " + json.dumps({"headless_open_to_first_picture_ms": round(first)}), flush=True)
    sess = wait_for(lambda: [l for l in out("for s in $(loginctl list-sessions --no-legend | awk '{print $1}'); do "
                                            "loginctl show-session $s -p Name -p Type -p Class -p Service -p State | tr '\\n' ' '; echo; done")
                             .splitlines() if f"Name={USER}" in l and "Service=horcrux-desktop" in l], 20, 1)
    check(bool(sess) and "Type=wayland" in sess[0] and "Class=user" in sess[0],
          f"(a) a PAM login session (service horcrux-desktop) registered with elogind: {sess}")
    ss = host_sessions()
    stt = (ss[0].get("stats") or {}) if ss else {}
    RESULTS["headless_session"] = stt
    check(len(ss) == 1 and stt.get("video_source") == "guest" and stt.get("consent") == "headless",
          f"(a) one agent-only session, picture from the desktop agent, no consent asked (headless): "
          f"video_source={stt.get('video_source')} consent={stt.get('consent')}")
    g = fr.evaluate("window.hxc.guest")
    box = page.evaluate("(() => { const r = document.getElementById('hxc-frame').getBoundingClientRect(); return [r.width, r.height]; })()")
    RESULTS["headless_monitor"] = {"guest": g, "frame": box}
    check(abs(g["width"] - box[0]) <= 64 and abs(g["height"] - box[1]) <= 160,
          f"(a) the virtual monitor is sized to the viewer's window ({g['width']}x{g['height']} for a {box[0]:.0f}x{box[1]:.0f} frame)")
    env = wait_for(lambda: session_env(uid), 30, 2)
    check(bool(env), f"(a) the headless gnome-shell runs as {USER} with its Wayland socket and session bus ({env})")
    check(bool(start_terminal(env, "ha")), "(a) a terminal started in the headless session")
    time.sleep(3)
    spread = picture_spread(fr)
    check(spread is not None and spread > 6, f"(a) the picture shows the desktop, not a blank frame (luma spread {spread})")
    ran, lat = type_and_check(fr, page, "headless", "hxhheadless", "ha")
    check(ran, f"(a) typed keys ran `touch hxhheadless` in the headless session's terminal (ssh finds ~{USER}/ha/hxhheadless)")
    latency_summary("headless_key_to_picture", lat)
    page.close()
    gone = wait_for(lambda: not host_sessions(), 30, 1)
    check(gone, "(a) the session ends when the page is closed")
    t_idle = time.time()
    ended = wait_for(lambda: "Service=horcrux-desktop" not in out(
        "for s in $(loginctl list-sessions --no-legend | awk '{print $1}'); do loginctl show-session $s -p Service; done") or None, 200, 5)
    RESULTS["headless_signed_out_after_s"] = round(time.time() - t_idle)
    check(bool(ended) and not out(f"pgrep -u {uid} -x gnome-shell || true").strip(),
          f"(a) the headless session is signed out after the idle time (60 s + sweep: {time.time() - t_idle:.0f} s), "
          "its compositor is gone")
    a = audit_text(OWNER)
    check("headless desktop session started" in a and "headless desktop session ended" in a and "console desktop consent: headless" in a,
          "(a) the audit log has the headless session's start, end and consent=headless")

    # ================================================ (b) a signed-in session
    run.uid = uid
    sid = run.login(1)
    check(bool(sid), f"(b) {USER} signs in at the VM's own GDM greeter (QMP keyboard): session {sid}")
    sock = f"/run/user/{uid}/horcrux-console/agent.sock"
    have = wait_for(lambda: out(f"stat -c '%a %U' {sock} 2>/dev/null").strip() == f"600 {USER}" or None, 90, 2)
    check(bool(have), f"(b) the session's desktop agent (XDG autostart) listens on {sock} (0600, {USER}): "
                      f"{out(f'stat -c %a:%U {sock} 2>&1')}")
    c, st = status(OWNER)
    check(c == 200 and st.get("available") and (st.get("host") or {}).get("consent")
          and (st.get("host") or {}).get("session_type") == "wayland" and (st.get("host") or {}).get("capture") == "portal",
          f"(b) the page offers the signed-in Wayland session, through the portal, with consent ({st.get('host')})")
    page, fr, t0, summary = open_desktop(owner, "session", until=("consent", "connected"))
    check("asks for permission" in summary, f"(b) the page says the desktop asks for permission ({summary!r})")
    st_ = fr.evaluate("[window.hxc.state, document.getElementById('status').textContent]")
    check(st_[0] == "consent" and "allow" in st_[1], f"(b) the viewer waits for the desktop's answer ({st_})")
    page.screenshot(path=f"{OUT}/session-waiting.png")
    time.sleep(2)
    t_dialog = time.time()
    consent_dialog_answer(True)
    first = picture(page, fr, "session", t0, secs=90)
    RESULTS["session_open_to_first_picture_ms"] = round(first)
    RESULTS["session_consent_to_first_picture_ms"] = round((time.time() - t_dialog) * 1000)
    print("LATENCY " + json.dumps({"session_open_to_first_picture_ms_incl_consent": round(first)}), flush=True)
    ss = host_sessions()
    stt = (ss[0].get("stats") or {}) if ss else {}
    check(stt.get("consent") == "granted" and stt.get("video_source") == "guest",
          f"(b) allowed on the desktop: consent={stt.get('consent')}, picture from the agent ({stt.get('guest_encoder')})")
    BOOT.vm.shot("session-indicator.png")
    env = wait_for(lambda: session_env(uid), 30, 2)
    check(bool(env) and bool(start_terminal(env, "hb")), f"(b) a terminal started in {USER}'s session ({env})")
    time.sleep(3)
    spread = picture_spread(fr)
    check(spread is not None and spread > 6, f"(b) the picture shows the desktop (luma spread {spread})")
    ran, lat = type_and_check(fr, page, "session", "hxhsession", "hb")
    check(ran, f"(b) typed keys ran `touch hxhsession` in the session's terminal (RemoteDesktop portal input)")
    latency_summary("session_key_to_picture", lat)
    page.close()
    wait_for(lambda: not host_sessions(), 30, 1)
    time.sleep(2)
    # the next session needs no dialog: nobody touches the VM now
    page, fr, t0, _ = open_desktop(owner, "restored", until=("connected",), secs=60)
    first = picture(page, fr, "restored", t0, secs=60)
    RESULTS["restored_open_to_first_picture_ms"] = round(first)
    print("LATENCY " + json.dumps({"restored_open_to_first_picture_ms": round(first)}), flush=True)
    ss = host_sessions()
    stt = (ss[0].get("stats") or {}) if ss else {}
    check(stt.get("consent") == "restored", f"(b) the next session is allowed without a dialog (portal restore token): "
                                            f"consent={stt.get('consent')}, first picture {first:.0f} ms")
    page.close()
    owner.close()
    wait_for(lambda: not host_sessions(), 30, 1)

    # ================================================= (e) Pixel 7, dark
    dev = dict(pw.devices["Pixel 7"])
    phone = login_context(browser, USER, **dev, color_scheme="dark")
    ppage, pfr, t0, _ = open_desktop(phone, "phone", until=("connected",), secs=60)
    pms = picture(ppage, pfr, "phone", t0, secs=60)
    lay = ppage.evaluate("""(() => { const f = document.getElementById('hxc-frame').getBoundingClientRect();
        const bg = getComputedStyle(document.body).backgroundColor.match(/\\d+/g).map(Number);
        return {w: innerWidth, sw: document.documentElement.scrollWidth, fw: f.width, fh: f.height,
                dark: (0.3 * bg[0] + 0.59 * bg[1] + 0.11 * bg[2]) < 80}; })()""")
    ppage.screenshot(path=f"{OUT}/phone-dark.png")
    check(lay["sw"] <= lay["w"] + 1 and lay["fw"] >= lay["w"] * 0.85 and lay["fh"] > 150 and lay["dark"],
          f"(e) Pixel 7, dark: the page and the desktop fit the phone's width, dark page ({lay}; first picture {pms:.0f} ms)")
    ppage.close()
    phone.close()
    wait_for(lambda: not host_sessions(), 30, 1)

    # ======================================================== (c) denial
    carol = login_context(browser, "carol", viewport={"width": 1280, "height": 860})
    page, fr, t0, summary = open_desktop(carol, "denied", who=USER, until=("consent",), secs=60)
    check("asks for permission" in summary, f"(c) carol's page says {USER} will be asked ({summary!r})")
    time.sleep(2)
    consent_dialog_answer(False)
    try:
        fr.wait_for_function("window.hxc.state === 'failed'", timeout=30000)
    except Exception:  # noqa: BLE001
        diag_client(page, fr, "denied")
    err = fr.evaluate("window.hxc.lastError") or ""
    page.screenshot(path=f"{OUT}/denied.png")
    check(fr.evaluate("window.hxc.state") == "failed" and "did not allow" in err and fr.evaluate("window.hxc.framesDecoded") == 0,
          f"(c) refused on the desktop: carol is told and sees nothing ({err!r})")
    page.close()
    carol.close()
    browser.close()

a = audit_text(OWNER)
check("console desktop consent: granted" in a and "console desktop consent: restored" in a and "console desktop consent: denied" in a,
      "the audit log has every answer of the desktop's user (granted, restored, denied)")
check("Sys.Console.Desktop" in a, "the audit log has bob's refused request")
dump()
print("RESULTS " + json.dumps({k: v for k, v in RESULTS.items() if k.endswith("_ms") or "key_to_picture" in k or k.endswith("_s")}), flush=True)
if FAILS:
    print(f"FAIL {len(FAILS)} check(s): {FAILS}", flush=True)
    finish(1)
print("PASS Horcrux Console host desktop e2e", flush=True)
finish(0)
