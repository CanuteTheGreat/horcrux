#!/usr/bin/env python3
"""Horcrux Console Android app (phase C7, step 2), driven by
hx_console_android_e2e.sh.

A real QEMU guest (Alpine, no guest tools) on a real node, viewed by the
real app (debug build with -PautotestHooks=true) on an Android emulator.
The app uses the shared Rust client core (horcrux-console-client through
uniffi) for login, signalling and WebRTC, and MediaCodec for the picture.
Every check is proven on the node or in the guest, not only in the app:

* login with certificate pinning (the app trusts the fingerprint it was
  shown), session over the direct path, frames decoded by MediaCodec;
* hardware keyboard path: keys typed with `adb shell input` reach the
  guest's shell (the guest's own framebuffer changes; QMP screendump) and
  the node counts them (`keys_in`);
* touch: a tap clicks in the guest (`od` on /dev/input/mice prints it, so
  the guest picture changes; node `pointer_in`); a one-finger drag in
  trackpad mode moves the pointer;
* on-screen gamepad: button A reaches the node (`gamepad_rx`);
* data saver: switched on, it caps the session on the node
  (`client_max_kbps`, `client_max_fps`);
* keystroke-to-picture latency measured in the app (input sent -> next
  decoded frame), printed as LATENCY;
* files and the guest printer (C5), against a Debian guest running the
  Horcrux guest tools (installed by the node from the tools CD): the Files
  button is absent for a guest without tools and present with them; the
  sheet lists the guest's folder; a file sent by the app's upload code is
  byte-identical in the guest (sha256sum through guest-exec); a file
  tapped in the sheet downloads byte-identical; `lp` in the guest delivers
  a PDF to the app and the notice offers Open/Print/Save/Dismiss; leaving
  to the system print service and back keeps the session; the sheet in
  dark and light (screenshots), cache files are cleaned up.

The same driver runs a real phone (HXA_DEVICE_NODE / HXA_CANDIDATE: the
node's address as the phone reaches it over the LAN; ANDROID_SERIAL picks
the phone) and the shrunk RELEASE build (HXA_RELEASE=1: no autotest hooks,
so it logs in through the app's own screens, trusts the certificate in the
dialog, picks the VM from the list, and every check reads the node or the
guest).
"""
import hashlib
import json
import os
import re
import socket
import ssl
import subprocess
import time
import urllib.error
import urllib.request
import hx_android_host as H   # system ANR dialogs, the "host too slow" result (NOT RUN, exit 75)

NODE = os.environ.get("HXA_NODE", "https://127.0.0.1:8006")
# the node as the device reaches it (emulator: the host is 10.0.2.2)
DEVICE_NODE = os.environ.get("HXA_DEVICE_NODE", "https://10.0.2.2:8006")


def outbound_ip():
    """This host's own IPv4 address towards the network (no packet is sent)."""
    s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    try:
        s.connect(("192.0.2.1", 9))
        return s.getsockname()[0]
    finally:
        s.close()


# The node binds its console UDP sockets on its candidate addresses, so it
# must be one of this host's own: the emulator's user-mode network reaches
# any host address (10.0.2.2 exists only inside the emulator). A real phone
# gets the node's LAN address.
CANDIDATE = os.environ.get("HXA_CANDIDATE") or outbound_ip()
RELEASE = os.environ.get("HXA_RELEASE") == "1"
ADB = os.environ.get("HXA_ADB", "adb")
ALPINE_ISO = os.environ["HXC_ALPINE_ISO"]
# The guest's architecture (an arm64 node without KVM runs an aarch64 guest)
# and the path the node must see: `relay` on a node that clients reach only
# through its relay (the public reviewer demo node: TURN over TLS on 443).
ARCH = os.environ.get("HXA_ARCH", "x86_64")
EXPECT_PATH = os.environ.get("HXA_EXPECT_PATH", "direct")
# files step (C5): the guest tools CD and the Debian test image, both inside the node's library
TOOLS_ISO = os.environ.get("HXA_TOOLS_ISO", "")
LINUX_IMAGE = os.environ.get("HXA_LINUX_IMAGE", "")
OUT = os.environ.get("HXA_OUT", "/tmp/hxa-e2e")
PKG = "solutions.errant.horcrux"
CTX = ssl.create_default_context()
CTX.check_hostname = False
CTX.verify_mode = ssl.CERT_NONE
RESULTS = {}
FAILS = []
os.makedirs(OUT, exist_ok=True)


def call(method, path, body=None, token=None, ok=(200, 201, 202, 204), timeout=120):
    data = None if body is None else json.dumps(body).encode()
    req = urllib.request.Request(NODE + "/api" + path, data=data, method=method)
    req.add_header("Content-Type", "application/json")
    if token:
        req.add_header("Authorization", "Bearer " + token)
    try:
        with urllib.request.urlopen(req, context=CTX, timeout=timeout) as r:
            status, text = r.status, r.read().decode()
    except urllib.error.HTTPError as e:
        status, text = e.code, e.read().decode()
    if ok is not None and status not in ok:
        raise SystemExit(f"FAIL {method} {path} -> {status}: {text[:500]}")
    try:
        return status, json.loads(text) if text else None
    except ValueError:
        return status, text


def check(cond, what):
    print(("ok - " if cond else "FAIL ") + what, flush=True)
    if not cond:
        FAILS.append(what)


ADB_STALLS = []
STALL_BUDGET = int(os.environ.get("HXA_STALL_BUDGET", "600"))   # seconds the emulator may stay unresponsive in total


def _rd(path):
    try:
        with open(path) as f:
            return f.read()
    except OSError:
        return ""


def _own_and_host():
    """Counters that tell our own job from a co-tenant: this job's cgroup (cpu time,
    bytes read from disk) against the whole host (pages read in, load)."""
    cpu = re.search(r"usage_usec (\d+)", _rd("/sys/fs/cgroup/cpu.stat"))
    rb = sum(int(x) for x in re.findall(r"rbytes=(\d+)", _rd("/sys/fs/cgroup/io.stat")))
    pgin = re.search(r"pgpgin (\d+)", _rd("/proc/vmstat"))
    return {"t": time.time(), "cpu_s": int(cpu.group(1)) / 1e6 if cpu else None,
            "read_mb": rb / 1e6 if rb else None, "host_read_mb": int(pgin.group(1)) / 1024 if pgin else None}


_LAST = [_own_and_host()]


def stall_report():
    """One line: what this job and the host did since the last look."""
    a, b = _LAST[-1], _own_and_host()
    dt = max(1.0, b["t"] - a["t"])
    _LAST.append(b)
    own_cpu = (b["cpu_s"] - a["cpu_s"]) / dt if a["cpu_s"] is not None and b["cpu_s"] is not None else None
    own_rd = (b["read_mb"] - a["read_mb"]) / dt if a["read_mb"] is not None and b["read_mb"] is not None else None
    host_rd = (b["host_read_mb"] - a["host_read_mb"]) / dt if a["host_read_mb"] is not None else None
    f = lambda v, u: "n/a" if v is None else f"{v:.1f}{u}"
    return (f"over {dt:.0f} s: this job used {f(own_cpu, ' cpus')} and read {f(own_rd, ' MB/s')} from disk; "
            f"the host read {f(host_rd, ' MB/s')} (pages in), loadavg {_rd('/proc/loadavg').split(' /')[0].strip()}")


def wait_responsive(what, waited_before):
    """The emulator did not answer: wait (bounded by the stall budget) until `adb shell true`
    is answered again. Never silent: the wait and what the host was doing are printed."""
    t0 = time.time()
    while time.time() - t0 + waited_before < STALL_BUDGET:
        try:
            r = subprocess.run([ADB, "shell", "true"], capture_output=True, timeout=20)
            if r.returncode == 0:
                took = time.time() - t0
                print(f"DEBUG adb answers again after {took:.0f} s of stall ({what}); {stall_report()}", flush=True)
                return took
        except subprocess.TimeoutExpired:
            pass
        time.sleep(3)
    return None


def adb(*args, check_rc=True, timeout=60):
    """One adb call. A call that times out is not failed at once: a loaded runner (CPU
    stolen, or a co-tenant saturating the disk) can freeze the emulator for minutes.
    The stall is printed with its evidence (this job's CPU and disk use against the
    host's), the call waits until the emulator answers again and is repeated; the
    run fails when the emulator stays unresponsive beyond HXA_STALL_BUDGET seconds
    in total (default 600)."""
    waited = sum(x[2] for x in ADB_STALLS)
    for attempt in (1, 2, 3):
        try:
            r = subprocess.run([ADB, *args], capture_output=True, text=True, errors="replace", timeout=timeout)
            break
        except subprocess.TimeoutExpired:
            what = " ".join(args)[:80]
            print(f"DEBUG adb stall: `{what}` took > {timeout} s (attempt {attempt}); {stall_report()}", flush=True)
            took = wait_responsive(what, waited) if attempt < 3 else None
            ADB_STALLS.append((time.time(), what, timeout + (took or 0)))
            waited += timeout + (took or 0)
            if took is None:
                raise SystemExit(f"FAIL adb {what} timed out ({attempt}x) and the emulator did not answer within the stall budget ({STALL_BUDGET} s): the emulator or adbd is frozen; {stall_report()}")
    if check_rc and r.returncode != 0:
        raise SystemExit(f"FAIL adb {' '.join(args)}: {r.stderr.strip()[-300:]}")
    return r.stdout


def wait_quiet(what, need=3, limit=45):
    """Before a step that makes every app on the device redraw (a dark-mode flip, a
    configuration change): let the guest CPU settle first (>= 70% idle, `need` samples
    of 2 s in a row), so the flip does not meet the tail of other work."""
    ok = 0
    t0 = time.time()
    while time.time() - t0 < limit:
        out = adb("shell", "a=$(head -1 /proc/stat); sleep 2; b=$(head -1 /proc/stat); echo $a $b", check_rc=False, timeout=30).split()
        try:
            ta = sum(int(x) for x in out[1:9]); tb = sum(int(x) for x in out[12:20])
            idle = 100 * (int(out[15]) - int(out[4])) / max(1, tb - ta)
        except (ValueError, IndexError):
            idle = 0
        ok = ok + 1 if idle >= 70 else 0
        if ok >= need:
            return
    print(f"DEBUG wait_quiet before {what}: the device stayed busy for {limit} s, going on", flush=True)


def login(user, pw):
    _, r = call("POST", "/auth/login", {"username": user, "password": pw}, ok=(200,))
    return r.get("ticket") or r.get("token")


# A throwaway node uses admin/admin; a shared LAN node passes its own account
# (HXA_USER / HXA_PASSWORD; the app types the password with `adb shell input
# text`, so keep it to letters and digits).
USER = os.environ.get("HXA_USER", "admin")
PASSWORD = os.environ.get("HXA_PASSWORD", "admin")
ADMIN = login(USER, PASSWORD)

# The node offers CANDIDATE as its ICE candidate (see above).
_, S = call("GET", "/console/settings", token=ADMIN)
S["candidate_addresses"] = [CANDIDATE]
call("PUT", "/console/settings", S, token=ADMIN)
MOBILE = S.get("mobile")
check(True, f"node settings: candidate {CANDIDATE}, touch settings {'present' if MOBILE else 'absent (node without hello.mobile)'}")
MODEL = adb("shell", "getprop", "ro.product.model").strip()
print(f"DEBUG device {MODEL}, Android {adb('shell', 'getprop', 'ro.build.version.release').strip()}, "
      f"{'release' if RELEASE else 'debug (autotest hooks)'} build, node {DEVICE_NODE}", flush=True)
adb("shell", "input", "keyevent", "KEYCODE_WAKEUP", check_rc=False)
adb("shell", "wm", "dismiss-keyguard", check_rc=False)

VM = "hxc-android"
call("POST", f"/vms/{VM}/stop", token=ADMIN, ok=None)
call("DELETE", f"/vms/{VM}", token=ADMIN, ok=None)
call("POST", "/vms", {
    "id": VM, "name": VM, "hypervisor": "qemu", "architecture": ARCH,
    "cpus": 2, "memory": 512, "disk_size": 1, "status": "stopped",
    "display": {"protocol": "vnc", "video": "std", "sound": "none"},
    "hardware": {"nets": [], "cdrom": ALPINE_ISO, "boot": ["cdrom", "disk"]},
}, token=ADMIN)
call("POST", f"/vms/{VM}/start", token=ADMIN, ok=(200, 202))
boot_until = time.time() + int(os.environ.get("HXC_ALPINE_BOOT_SECS", "45"))


def qmp_socket(vm_id):
    for pid in os.listdir("/proc"):
        if not pid.isdigit():
            continue
        try:
            argv = open(f"/proc/{pid}/cmdline", "rb").read().split(b"\0")
        except OSError:
            continue
        if argv and b"qemu-system" in argv[0] and any(vm_id.encode() in a for a in argv):
            argv = [a.decode(errors="replace") for a in argv]
            for i, a in enumerate(argv[:-1]):
                if a == "-qmp" and argv[i + 1].startswith("unix:"):
                    return argv[i + 1][len("unix:"):].split(",")[0]
    return None


# HXA_NODE_EXEC: a command prefix that runs a program on the node host when this
# script runs elsewhere (e.g. "ssh host lxc exec ct --"): the guest picture is then
# taken there (QMP is a local UNIX socket).
NODE_EXEC = os.environ.get("HXA_NODE_EXEC", "").split()
REMOTE_PICTURE = r"""
import hashlib, json, os, socket, sys, time
vm = sys.argv[1]
sock = None
for pid in os.listdir("/proc"):
    if not pid.isdigit():
        continue
    try:
        argv = open(f"/proc/{pid}/cmdline", "rb").read().decode(errors="replace").split("\0")
    except OSError:
        continue
    if argv and "qemu-system" in argv[0] and any(vm in a for a in argv):
        for i, a in enumerate(argv[:-1]):
            if a == "-qmp" and argv[i + 1].startswith("unix:"):
                sock = argv[i + 1][5:].split(",")[0]
if not sock:
    sys.exit(0)
path = f"/tmp/hxa-{time.monotonic_ns()}.ppm"
s = socket.socket(socket.AF_UNIX); s.settimeout(30); s.connect(sock); f = s.makefile("rw"); f.readline()
for c in ({"execute": "qmp_capabilities"}, {"execute": "screendump", "arguments": {"filename": path}}):
    f.write(json.dumps(c) + "\n"); f.flush()
    while True:
        r = json.loads(f.readline())
        if "return" in r or "error" in r:
            break
    if "error" in r:
        sys.exit(0)
print(hashlib.sha256(open(path, "rb").read()).hexdigest()); os.unlink(path)
"""


def guest_picture():
    """The guest's own framebuffer (QMP screendump), independent of the stream."""
    if NODE_EXEC:
        r = subprocess.run([*NODE_EXEC, "python3", "-", VM], input=REMOTE_PICTURE,
                           capture_output=True, text=True, timeout=60)
        return r.stdout.strip() or None
    sock = qmp_socket(VM)
    if not sock:
        return None
    path = f"{OUT}/qmp-{time.monotonic_ns()}.ppm"
    s = socket.socket(socket.AF_UNIX)
    s.settimeout(30)
    try:
        s.connect(sock)
        f = s.makefile("rw")
        f.readline()
        for cmd in ({"execute": "qmp_capabilities"}, {"execute": "screendump", "arguments": {"filename": path}}):
            f.write(json.dumps(cmd) + "\n")
            f.flush()
            while True:
                line = json.loads(f.readline())
                if "return" in line or "error" in line:
                    break
            if "error" in line:
                return None
    except OSError:
        return None
    finally:
        s.close()
    try:
        with open(path, "rb") as fh:
            return hashlib.sha256(fh.read()).hexdigest()
    finally:
        os.unlink(path)


# A TCG guest (no KVM, e.g. aarch64 on an arm host without virtualization) polls
# its USB keyboard slowly; QEMU's HID queue holds 16 events and drops the rest, so
# `input text` bursts lose characters there. Type in small chunks with a pause.
TYPE_CHUNK = int(os.environ.get("HXA_TYPE_CHUNK", "0" if ARCH == "x86_64" else "3"))


def type_text(text):
    if not TYPE_CHUNK:
        adb("shell", "input", "text", text)
        return
    parts = re.findall(r"%s|.", text)
    for i in range(0, len(parts), TYPE_CHUNK):
        adb("shell", "input", "text", "".join(parts[i:i + TYPE_CHUNK]))
        time.sleep(0.4)


def changes_guest(action, timeout=8):
    """Run action; True when the guest's own picture changes afterwards."""
    before = guest_picture()
    action()
    end = time.time() + timeout
    while time.time() < end:
        time.sleep(0.4)
        if guest_picture() != before:
            return True
    return False


def wait_static(quiet=1.5, timeout=30):
    end = time.time() + timeout
    last, since = guest_picture(), time.time()
    while time.time() < end:
        time.sleep(0.3)
        p = guest_picture()
        if p != last:
            last, since = p, time.time()
        elif time.time() - since >= quiet:
            return True
    return False


def session_stats():
    _, sess = call("GET", f"/console/{VM}/hxc/sessions", token=ADMIN, ok=None)
    live = [x for x in (sess or []) if x["stats"].get("connected")]
    return live[-1]["stats"] if live else {}


WATCHDOG_LOG = []      # the app's own "decoder stalled" lines (quoted in the output)
# The decoder watchdog, judged per app process (pid): every "decoder stalled" line names how many frames the
# process had decoded (decoded=N); the restart recovered when the same process is seen with more than N decoded,
# in a later stats line or a later stall line. Run 73869 failed here without a proof of a dead decoder: the old
# bookkeeping looked only at the LAST stats line, sampled a few times, and carried its marker into the next app
# process (counters start again at 0, so it never cleared): fired 19x, "recovered" 3x. The state now survives the
# `logcat -c` of every app start, and the test waits for the picture before it stops the app.
WD = {"stalls": {}, "maxdec": {}, "switched": []}


def watchdog_scan():
    out = adb("logcat", "-d", "-s", "HorcruxConsole:I", "HorcruxVideo:W", check_rc=False)
    for l in out.splitlines():
        f = l.split()
        if len(f) < 6 or not f[2].isdigit():
            continue
        pid = f[2]
        m = re.search(r"\bdecoded=(\d+)", l)
        if m:
            WD["maxdec"][pid] = max(WD["maxdec"].get(pid, 0), int(m.group(1)))
        if "decoder stalled" in l and l not in WD["stalls"]:
            WD["stalls"][l] = (pid, int(m.group(1)) if m else 0)
            WATCHDOG_LOG.append(l)
            print(f"DEBUG decoder watchdog fired: {l.split('HorcruxVideo:', 1)[-1].strip()}", flush=True)
        elif "switching to" in l and l not in WD["switched"]:
            WD["switched"].append(l)
            print(f"DEBUG decoder watchdog switched decoder: {l.split('HorcruxVideo:', 1)[-1].strip()}", flush=True)


def watchdog_unrecovered():
    return [l for l, (pid, d) in WD["stalls"].items() if WD["maxdec"].get(pid, 0) <= d]


def wait_recovered(timeout=90):
    """Until every restart seen so far is followed by decoded frames of the same app process."""
    end = time.time() + timeout
    while True:
        watchdog_scan()
        if not watchdog_unrecovered() or time.time() > end:
            return not watchdog_unrecovered()
        time.sleep(2)


def app_stats():
    """The app's last `stats` log line as a dict (and the decoder watchdog's bookkeeping brought up to date)."""
    watchdog_scan()
    out = adb("logcat", "-d", "-s", "HorcruxConsole:I", check_rc=False)
    lines = [l for l in out.splitlines() if " stats " in l]
    if not lines:
        return {}
    return dict(kv.split("=", 1) for kv in lines[-1].split(" stats ", 1)[1].split() if "=" in kv)


def shot(name):
    with open(f"{OUT}/{name}.png", "wb") as f:
        f.write(subprocess.run([ADB, "exec-out", "screencap", "-p"], capture_output=True, timeout=30).stdout)


ANR_SEEN = []
OWN_ANR = []


def save_anr_evidence(tag, full=True):
    """Everything that says what froze, before a `logcat -c` wipes it: the ANR
    lines of every log buffer, the activity manager's ANR state, system_server
    and the app's CPU use, and the ANR trace files (adb root on this image)."""
    d = os.path.join(OUT, "anr")
    os.makedirs(d, exist_ok=True)
    log = adb("logcat", "-d", "-b", "all", "-v", "threadtime", check_rc=False, timeout=120)
    hits = [l for l in log.splitlines() if re.search(r"ANR in|am_anr|not responding|Input dispatching timed out|Slow (operation|Looper|dispatch)|Davey|Choreographer.*Skipped", l)]
    OWN_ANR.extend(l for l in hits if "am_anr" in l and PKG in l)
    with open(f"{d}/{tag}-logcat-anr.txt", "w") as f:
        f.write("\n".join(hits[-400:]))
    if not full and not hits:
        return 0
    with open(f"{d}/{tag}-state.txt", "w") as f:
        f.write(adb("shell", "dumpsys", "activity", "processes", check_rc=False, timeout=60)[:20000] + "\n---- top\n")
        f.write(adb("shell", "top", "-b", "-n", "1", "-H", "-m", "25", check_rc=False, timeout=60))
        f.write("\n---- /data/anr\n" + adb("shell", "ls", "-la", "/data/anr", check_rc=False))
    # the ANR reports with every thread's stack (DropBox keeps them; no root needed)
    with open(f"{d}/{tag}-dropbox-anr.txt", "w") as f:
        f.write(adb("shell", "dumpsys", "dropbox", "--print", "system_app_anr", "data_app_anr", "system_server_anr", check_rc=False, timeout=120)[:300000])
    return len(hits)


def dismiss_anr():
    """A slow emulator's 'isn't responding' dialog (System UI on a busy host)
    would cover the app: Back answers it with Wait."""
    for _ in range(10):
        if "Not Responding" not in adb("shell", "dumpsys", "window", check_rc=False).split("mCurrentFocus=", 1)[-1][:200]:
            return
        if len(ANR_SEEN) < 6:
            ANR_SEEN.append(time.time())
            n = save_anr_evidence(f"dialog{len(ANR_SEEN)}")
            print(f"DEBUG ANR dialog on screen (evidence in anr/dialog{len(ANR_SEEN)}-*, {n} log lines)", flush=True)
        # shared rule (hx_android_host.py): a dialog of our own app is never answered (the own-ANR check below stays red);
        # one of another package is answered with Wait and counted; the third one ends the run as NOT RUN: host too slow (exit 75)
        owner = H.anr_owner(H.focus_title(lambda *a: adb(*a, check_rc=False)))
        if owner == PKG:
            return
        H.SYSTEM_ANRS.append((time.time(), owner or "?"))
        adb("shell", "input", "keyevent", "KEYCODE_BACK", check_rc=False)
        time.sleep(2)
        H.check_too_many(OUT)


def start_app(**extra):
    wait_recovered(60)      # a restart the last app process made must have brought its picture back before it is stopped
    dismiss_anr()
    adb("shell", "am", "force-stop", PKG)
    if os.environ.get("HXA_KEEP_ANR_EVIDENCE", "1") == "1":
        save_anr_evidence(f"before-start-{int(time.time())}", full=False)
    adb("logcat", "-c", check_rc=False)
    args = ["shell", "am", "start", "-W", "-n", f"{PKG}/.ConsoleActivity",
            "--es", "node", DEVICE_NODE, "--es", "user", USER, "--es", "password", PASSWORD,
            "--es", "vm", VM, "--es", "profile", "desktop", "--ez", "autotrust", "true", "--ez", "audio", "false"]
    for k, v in extra.items():
        args += ["--ez" if isinstance(v, bool) else "--es", k, str(v).lower() if isinstance(v, bool) else v]
    adb(*args)


def wait_app(cond, timeout=90):
    end = time.time() + timeout
    st = {}
    while time.time() < end:
        st = app_stats()
        if st and cond(st):
            return st
        time.sleep(2)
    # not met: keep what the device logged, and say whether the node sent nothing
    # or the device did not show it
    try:
        os.makedirs(os.path.join(OUT, "anr"), exist_ok=True)
        # every thread's stack of the app (SIGQUIT: ART writes them to the log and /data/anr)
        pid = adb("shell", "pidof", PKG, check_rc=False).strip().split()[:1]
        if pid:
            adb("shell", "kill", "-3", pid[0], check_rc=False)
            time.sleep(4)
            subprocess.run([ADB, "root"], capture_output=True, timeout=60)
            subprocess.run([ADB, "wait-for-device"], capture_output=True, timeout=120)
            with open(os.path.join(OUT, "anr", f"stall-{int(time.time())}-threads.txt"), "w") as f:
                f.write(adb("shell", "sh", "-c", f"for x in $(ls -t /data/anr/anr_* | head -2); do echo \"=== $x\"; cat $x; done", check_rc=False, timeout=120)[:600000])
        with open(os.path.join(OUT, "anr", f"stall-{int(time.time())}-logcat.txt"), "w") as f:
            f.write(adb("logcat", "-d", "-b", "all", "-v", "threadtime", "-t", "1500", check_rc=False, timeout=120))
    except BaseException as e:
        print(f"DEBUG stall logcat unreadable: {e}", flush=True)
    try:
        ns = session_stats()
        print(f"DEBUG wait_app gave up after {timeout} s: app stats {st}; node session stats {ns}; host load {open('/proc/loadavg').read().strip()}; adb stalls {len(ADB_STALLS)}", flush=True)
    except Exception as e:
        print(f"DEBUG wait_app gave up after {timeout} s: app stats {st}; node stats unreadable: {e}", flush=True)
    return st


def screen_luma():
    """Mean luma of the device screen (raw screencap: 12/16-byte header, RGBA)."""
    raw = subprocess.run([ADB, "exec-out", "screencap"], capture_output=True, timeout=30).stdout
    w, h = int.from_bytes(raw[0:4], "little"), int.from_bytes(raw[4:8], "little")
    px = raw[len(raw) - w * h * 4:]
    step = max(1, (w * h) // 4000) * 4
    vals = [0.299 * px[i] + 0.587 * px[i + 1] + 0.114 * px[i + 2] for i in range(0, len(px) - 3, step)]
    return sum(vals) / max(1, len(vals))


# ------------------------------------------- connection screen follows dark mode
dismiss_anr()
night0 = adb("shell", "cmd", "uimode", "night", check_rc=False).strip()
adb("shell", "cmd", "uimode", "night", "no", check_rc=False)
adb("shell", "am", "start", "-W", "-n", f"{PKG}/.MainActivity")
time.sleep(3)
light = screen_luma()
shot("connect-light")
wait_quiet("dark-mode flip")
adb("shell", "cmd", "uimode", "night", "yes", check_rc=False, timeout=120)  # live, app open
time.sleep(4)
dark = screen_luma()
shot("connect-dark")
restore = "auto" if "auto" in night0 else ("yes" if "yes" in night0 else "no")
adb("shell", "cmd", "uimode", "night", restore, check_rc=False)
check(light > 150 and dark < 90, f"the connection screen follows the system light/dark setting live (luma {light:.0f} light, {dark:.0f} dark)")
RESULTS["dark_mode"] = {"light_luma": round(light), "dark_luma": round(dark)}

while time.time() < boot_until:
    time.sleep(1)


def ui_dump():
    """The device's current screen (uiautomator): nodes with their centres."""
    adb("shell", "uiautomator", "dump", "/sdcard/hxa-ui.xml", check_rc=False, timeout=60)
    xml = adb("exec-out", "cat", "/sdcard/hxa-ui.xml", check_rc=False)
    nodes = []
    for m in re.finditer(r"<node [^>]*>", xml):
        a = dict(re.findall(r'([\w-]+)="([^"]*)"', m.group(0)))
        b = [int(x) for x in re.findall(r"-?\d+", a.get("bounds", ""))]
        if len(b) == 4:
            a["cx"], a["cy"] = (b[0] + b[2]) // 2, (b[1] + b[3]) // 2
            nodes.append(a)
    return nodes


def ui_find(pred, timeout=40):
    end = time.time() + timeout
    while time.time() < end:
        for n in ui_dump():
            if pred(n):
                return n
        dismiss_anr()
        time.sleep(1)
    return None


def ui_tap(n):
    if n is None:
        raise SystemExit("FAIL a screen element the next step taps is not there (see the checks above and the screenshots)")
    adb("shell", "input", "tap", str(n["cx"]), str(n["cy"]))


def by_id(rid):
    return lambda n: n.get("resource-id", "").endswith(":id/" + rid)


def node_fingerprint():
    host, port = NODE.split("://", 1)[1].split(":")
    pem = ssl.get_server_certificate((host, int(port)))
    return hashlib.sha256(ssl.PEM_cert_to_DER_cert(pem)).hexdigest()


def pointer_checks(label, cx, cy):
    type_text("od%s-tx1%s-w3%s-v%s/dev/input/mice")
    adb("shell", "input", "keyevent", "66")
    time.sleep(2)
    wait_static()
    p0 = session_stats().get("pointer_in", 0)
    ok = changes_guest(lambda: adb("shell", "input", "tap", str(cx), str(cy)))
    time.sleep(1.5)
    p1 = session_stats().get("pointer_in", 0)
    check(ok and p1 > p0, f"{label}a tap clicks in the guest (od printed it: {ok}; node pointer_in +{p1 - p0})")


def hw_gamepad_check(label):
    g0 = session_stats().get("gamepad_rx", 0)
    for _ in range(3):
        adb("shell", "input", "gamepad", "keyevent", "BUTTON_A")
        time.sleep(0.3)
    time.sleep(1.5)
    g1 = session_stats().get("gamepad_rx", 0)
    check(g1 - g0 >= 2, f"{label}gamepad button events (gamepad input source) reach the node as pad state (gamepad_rx +{g1 - g0})")


# ------------------------------------- release build: the app's own screens
if RELEASE:
    adb("shell", "am", "force-stop", PKG)
    adb("shell", "pm", "clear", PKG, check_rc=False)
    adb("logcat", "-c", check_rc=False)
    adb("shell", "am", "start", "-W", "-n", f"{PKG}/.MainActivity")
    for rid, text in (("node", DEVICE_NODE), ("user", USER), ("password", PASSWORD)):
        n = ui_find(by_id(rid))
        check(n is not None, f"release: the connection screen has the {rid} field")
        if n is None:
            raise SystemExit(f"FAIL release: no {rid} field")
        ui_tap(n)
        time.sleep(0.5)
        adb("shell", "input", "text", text)
    time.sleep(1)
    ui_tap(ui_find(by_id("connect")))
    # the question is in plain words; the fingerprint is under "Details"
    ui_tap(ui_find(lambda n: n.get("resource-id") == "android:id/button3"))
    dlg = ui_find(lambda n: n.get("resource-id") == "android:id/message" and "SHA-256" in n.get("text", ""))
    fp = node_fingerprint()
    shown = (dlg or {}).get("text", "").replace(":", "").lower()
    check(dlg is not None and fp in shown,
          f"release: the app shows the node's certificate fingerprint for the user to trust ({fp[:16]}...)")
    shot("release-trust")
    ui_tap(ui_find(lambda n: n.get("resource-id") == "android:id/button1"))
    vm_btn = ui_find(lambda n: n.get("text") == VM, timeout=60)
    check(vm_btn is not None, "release: after trusting, the app logs in and lists the console VM")
    shot("release-vms")
    check(ui_find(lambda n: (n.get("text") or "").startswith("Opens as"), timeout=10) is not None,
          "release: each VM says how it opens (the profile is chosen per VM, not on the sign-in screen)")
    # sign out: the server is now a saved server; its card fills in the sign-in
    # a Material button shows (and reports to uiautomator) its text in capitals: run 17963 saw "SIGN OUT"
    ui_tap(ui_find(lambda n: (n.get("text") or "").lower() == "sign out"))
    card = ui_find(lambda n: "Tap to fill in" in n.get("content-desc", ""), timeout=15)
    check(card is not None, "release: after signing out the server is in the list of saved servers")
    ui_tap(card)
    time.sleep(1)
    nf = ui_find(by_id("node"))
    check(nf is not None and nf.get("text", "") not in ("", "Server address"), "release: a saved server fills in the address")
    ui_tap(ui_find(by_id("password")))
    time.sleep(0.5)
    adb("shell", "input", "text", PASSWORD)
    ui_tap(ui_find(by_id("connect")))
    vm_btn = ui_find(lambda n: n.get("text") == VM, timeout=60)
    check(vm_btn is not None, "release: signing in again from the saved server lists the VM")
    ui_tap(ui_find(by_id("view_only")))
    ui_tap(vm_btn)
    check(ui_find(lambda n: n.get("text") == "View only", timeout=90) is not None,
          "release: the administrator can request a view-only console")
    end = time.time() + 60
    viewed = {}
    while time.time() < end:
        viewed = session_stats()
        if viewed.get("frames_sent", 0) >= 10:
            break
        time.sleep(1)
    check(viewed.get("frames_sent", 0) >= 10, "view only still receives the real guest picture")
    wait_static()
    before = guest_picture()
    adb("shell", "input", "text", "viewonly")
    time.sleep(1)
    after = guest_picture()
    vst = session_stats()
    print(f"note - release view-only: picture unchanged {after == before}, keys_in {vst.get('keys_in')}, input_denied {vst.get('input_denied')}", flush=True)
    check(vst.get("keys_in") == 0 and vst.get("pointer_in", 0) == 0,
          f"view-only keystrokes reach no input counter of the node (keys_in {vst.get('keys_in')}, pointer_in {vst.get('pointer_in')})")
    adb("shell", "input", "keyevent", "BACK")
    ui_tap(ui_find(lambda n: n.get("resource-id") == "android:id/button1"))
    ui_tap(ui_find(by_id("view_only")))
    vm_btn = ui_find(lambda n: n.get("text") == VM, timeout=30)
    if vm_btn is None:
        raise SystemExit("FAIL release: VM not listed")
    ui_tap(vm_btn)
    end = time.time() + 90
    ns = {}
    while time.time() < end:
        ns = session_stats()
        if ns.get("connected") and ns.get("frames_sent", 0) >= 10:
            break
        time.sleep(2)
    check(ns.get("connected") and ns.get("path") == EXPECT_PATH and ns.get("frames_sent", 0) >= 10,
          f"release: the console streams to the app (node: path {ns.get('path')}, frames sent {ns.get('frames_sent')})")
    time.sleep(3)
    shot("release-console")
    wait_static()
    k0 = session_stats().get("keys_in", 0)
    ok = changes_guest(lambda: type_text("root"))
    adb("shell", "input", "keyevent", "66")
    time.sleep(3)
    wait_static()
    ok2 = changes_guest(lambda: type_text("echo%shxa-release"))
    adb("shell", "input", "keyevent", "66")
    time.sleep(2)
    k1 = session_stats().get("keys_in", 0)
    check(ok and ok2 and k1 - k0 >= 20,
          f"release: keys typed on the device reach the guest's shell (picture changed: {ok}/{ok2}; node keys_in +{k1 - k0})")
    shot("release-typed")
    size = adb("shell", "wm", "size").split()[-1].split("x")
    if MOBILE:
        pointer_checks("release: ", int(size[0]) // 2, int(size[1]) // 2)
    hw_gamepad_check("release: ")
    time.sleep(2)
    shot("release-final")
    alive = adb("shell", "pidof", PKG, check_rc=False).strip()
    crash = adb("logcat", "-d", "-b", "crash", check_rc=False)
    check(bool(alive) and PKG not in crash, f"release: the app ran the whole session without a crash (pid {alive or 'gone'})")
    RESULTS["release"] = {"node_path": ns.get("path"), "frames_sent": ns.get("frames_sent"), "device": MODEL}
    adb("shell", "am", "force-stop", PKG, check_rc=False)
    print("RESULTS " + json.dumps(RESULTS), flush=True)
    with open(os.path.join(OUT, "results.json"), "w") as f:
        json.dump(RESULTS, f, indent=1)
    if FAILS:
        raise SystemExit(f"FAIL {len(FAILS)} check(s): {FAILS}")
    raise SystemExit(0)

# --------------------------------------------------------------- connect
start_app(vpad="on", touchMode="touch", dataSaver="off")
st = wait_app(lambda s: int(s.get("decoded", 0)) >= 10)
check(int(st.get("decoded", 0)) >= 10,
      f"the app decodes the guest's picture with MediaCodec ({st.get('decoded')} frames, {st.get('size')}, {st.get('codec')})")
ns = session_stats()
check(ns.get("connected") and ns.get("path") == EXPECT_PATH,
      f"the node sees the app's session on the direct path ({ns.get('path')}, frames sent {ns.get('frames_sent')})")
shot("connected")
kb_btn = ui_find(lambda n: n.get("text") == "Keyboard", timeout=60)
files_btn0 = ui_find(by_id("files"), timeout=4)
check(kb_btn is not None and files_btn0 is None,
      f"no Files button for a guest without the Horcrux guest tools (hello.files is false; toolbar found: {kb_btn is not None}, Files button: {files_btn0 is not None})")
view = [int(x) for x in st.get("view", "0x0").split("x")]
RESULTS["connect"] = {"app": st, "node_path": ns.get("path")}

# --------------------------------------------------- hardware keyboard path
wait_static()
k0 = session_stats().get("keys_in", 0)
ok = changes_guest(lambda: type_text("root"))
adb("shell", "input", "keyevent", "66")
time.sleep(3)
wait_static()
ok2 = changes_guest(lambda: adb("shell", "input", "text", "echo%shxa"))
adb("shell", "input", "keyevent", "66")
time.sleep(2)
k1 = session_stats().get("keys_in", 0)
# the app measures input-to-picture by comparing pictures: stop the guest
# console's blinking cursor so only typed characters change it
adb("shell", "input", "text", "'echo%s0%s>%s/sys/class/graphics/fbcon/cursor_blink'")
adb("shell", "input", "keyevent", "66")
check(ok and ok2 and k1 - k0 >= 20,
      f"keys typed on the device reach the guest's shell (picture changed: {ok}/{ok2}; node keys_in +{k1 - k0})")
shot("typed")

# --------------------------------------------------------------- touch
if MOBILE:
    type_text("od%s-tx1%s-w3%s-v%s/dev/input/mice")
    adb("shell", "input", "keyevent", "66")
    time.sleep(2)
    wait_static()
    p0 = session_stats().get("pointer_in", 0)
    cx, cy = view[0] // 2, view[1] // 2
    ok = changes_guest(lambda: adb("shell", "input", "tap", str(cx), str(cy)))
    time.sleep(1.5)
    p1 = session_stats().get("pointer_in", 0)
    st = app_stats()
    check(ok and p1 > p0, f"a tap clicks in the guest (od printed it: {ok}; node pointer_in +{p1 - p0}; gestures {st.get('gestures')})")
    # trackpad mode: a one-finger drag moves the pointer
    start_app(vpad="on", touchMode="trackpad", dataSaver="off")
    st = wait_app(lambda s: int(s.get("decoded", 0)) >= 5 and s.get("trackpad") == "true")
    wait_static()
    p0 = session_stats().get("pointer_in", 0)
    ok = changes_guest(lambda: adb("shell", "input", "swipe", str(cx - 150), str(cy), str(cx + 150), str(cy), "400"))
    time.sleep(1.5)
    p1 = session_stats().get("pointer_in", 0)
    check(st.get("trackpad") == "true" and p1 - p0 >= 3,
          f"trackpad mode: a one-finger drag moves the guest pointer (node pointer_in +{p1 - p0}, picture changed: {ok})")
    shot("trackpad")
else:
    print("SKIP touch: this node sends no hello.mobile (touch settings)", flush=True)

# ------------------------------------------------------- on-screen gamepad
st = app_stats()
g0 = session_stats().get("gamepad_rx", 0)
if st.get("vpadA"):
    ax, ay = st["vpadA"].split(",")
    adb("shell", "input", "tap", ax, ay)
    time.sleep(1.5)
    g1 = session_stats().get("gamepad_rx", 0)
    check(g1 - g0 >= 2, f"the on-screen gamepad's A button reaches the node (gamepad_rx +{g1 - g0})")
    shot("gamepad")
else:
    check(not MOBILE, "the on-screen gamepad is shown when switched on")
hw_gamepad_check("")

# --------------------------------------------------------------- data saver
if MOBILE:
    start_app(vpad="off", touchMode="touch", dataSaver="on")
    st = wait_app(lambda s: int(s.get("decoded", 0)) >= 5 and s.get("saver") not in (None, "null"))
    time.sleep(2)
    ns = session_stats()
    check(ns.get("client_max_kbps") == MOBILE["data_saver_max_kbps"] and ns.get("client_max_fps") == MOBILE["data_saver_max_fps"],
          f"data saver caps the session on the node ({ns.get('client_max_kbps')} kbit/s, {ns.get('client_max_fps')} fps; app {st.get('saver')})")

# --------------------------------------------------------------- latency
wait_static()
for c in "abcdefghij":
    adb("shell", "input", "text", c)
    time.sleep(0.7)
st = app_stats()
lat = re.findall(r"latency input->picture ([0-9.]+) ms", adb("logcat", "-d", "-s", "HorcruxConsole:I", check_rc=False))
lat = [float(x) for x in lat]
if lat:
    lat.sort()
    RESULTS["latency_ms"] = {"n": len(lat), "median": lat[len(lat) // 2], "p90": lat[int(len(lat) * 0.9) - 1 if len(lat) > 1 else 0], "max": lat[-1]}
    print("LATENCY " + json.dumps({f"android_{MODEL.replace(' ', '_')}_input_to_picture": RESULTS["latency_ms"]}), flush=True)
check(len(lat) >= 5, f"input-to-picture latency measured in the app ({len(lat)} samples)")
shot("final")

# ----------------------------------------------- files and the guest printer (C5)
def run_as(*cmd, binary=False):
    r = subprocess.run([ADB, "exec-out", "run-as", PKG, *cmd], capture_output=True, timeout=120)
    return r.stdout if binary else r.stdout.decode(errors="replace")


def log_lines(prefix):
    out = adb("logcat", "-d", "-s", "HorcruxConsole:I", check_rc=False)
    return [l.split(": ", 1)[1] if ": " in l else l for l in out.splitlines() if prefix in l]


def wait_log(prefix, timeout=120):
    end = time.time() + timeout
    while time.time() < end:
        got = log_lines(prefix)
        if got:
            return got[-1]
        time.sleep(2)
    return None


def gexec(vm, path, args, timeout=60):
    _, r = call("POST", f"/vms/{vm}/guest-exec", {"path": path, "args": args, "timeout_secs": timeout},
                token=ADMIN, ok=None, timeout=timeout + 30)
    return r if isinstance(r, dict) else {"exit_code": None, "stdout": "", "stderr": str(r)}


def guest_sha(vm, path):
    r = gexec(vm, "/usr/bin/sha256sum", [path])
    return (r.get("stdout") or "").split(" ")[0] or None


if TOOLS_ISO and LINUX_IMAGE and not RELEASE:
    call("POST", f"/vms/{VM}/stop", token=ADMIN, ok=None)
    _, S2 = call("GET", "/console/settings", token=ADMIN)
    S2.update(guest_tools=True, guest_tools_auto_install=True, guest_tools_iso=TOOLS_ISO,
              guest_tools_retry_secs=3, guest_tools_wait_ms=2000)
    S2["desktop"] = dict(S2["desktop"], guest_capture=True)
    call("PUT", "/console/settings", S2, token=ADMIN)
    VM = "hxc-android-deb"
    call("POST", f"/vms/{VM}/stop", token=ADMIN, ok=None)
    call("DELETE", f"/vms/{VM}", token=ADMIN, ok=None)
    call("POST", "/vms", {
        "id": VM, "name": VM, "hypervisor": "qemu", "architecture": "x86_64",
        "cpus": 2, "memory": int(os.environ.get("HXA_GUEST_MB", "1536")), "disk_size": 6, "status": "stopped",
        "display": {"protocol": "vnc", "video": "std", "sound": "none"},
        "hardware": {"nets": [], "boot": ["disk"], "guest_agent": True},
    }, token=ADMIN)
    t0 = time.time()
    _, vmo = call("POST", f"/vms/{VM}/import-disk", {"source": LINUX_IMAGE}, token=ADMIN, timeout=1800)
    check(vmo.get("id") == VM, f"files: the Debian test image is imported ({time.time() - t0:.0f} s)")
    call("POST", f"/vms/{VM}/start", token=ADMIN, ok=(200, 202))
    t0 = time.time()
    st = {}
    while time.time() < t0 + 300:
        _, st = call("GET", f"/vms/{VM}/console/guest-tools", token=ADMIN)
        if st.get("guest_agent"):
            break
        time.sleep(10)
    check(st.get("guest_agent"), f"files: the Debian guest's agent answers {time.time() - t0:.0f} s after start ({st.get('guest_os')})")
    fixture = os.path.join(os.path.dirname(__file__), "../../ci/mobile-console-guest.sh")
    with open(fixture) as f:
        display = gexec(VM, "/bin/sh", ["-c", f.read()])
    check(display.get("exit_code") == 0,
          f"mobile guest: the headless X11 fixture starts ({(display.get('stderr') or '')[-200:]})")
    code, st = call("POST", f"/vms/{VM}/console/guest-tools/install", {}, token=ADMIN, ok=(202,))
    end = time.time() + 600
    while time.time() < end:
        _, st = call("GET", f"/vms/{VM}/console/guest-tools", token=ADMIN)
        if st["last_install"]["state"] != "installing":
            break
        time.sleep(5)
    li = st["last_install"]
    check(li["state"] == "installed", f"files: the node installed the Horcrux guest tools from the tools CD ({li.get('report', {}).get('message')})")
    if li["state"] != "installed":
        raise SystemExit(f"FAIL guest tools install: {li}")
    prep = gexec(VM, "/bin/sh", ["-c", "head -c 1048589 /dev/urandom > /root/docs/report.txt"])
    check(prep.get("exit_code") == 0, f"files: test files created in the guest through the guest agent ({(prep.get('stderr') or '')[-200:]!r})")
    if prep.get("exit_code") != 0:
        dg = gexec(VM, "/bin/sh", ["-c", "df -h /root /; df -i /root; mount | grep ' / '; lsblk"])
        print("DEBUG guest disk: " + (dg.get("stdout") or dg.get("stderr") or "")[-800:], flush=True)
    gsha_report = guest_sha(VM, "/root/docs/report.txt")

    # the app, against the Debian guest with tools
    night_before = adb("shell", "cmd", "uimode", "night", check_rc=False).strip()
    adb("shell", "cmd", "uimode", "night", "no", check_rc=False)
    start_app(vpad="off", touchMode="touch", dataSaver="off")
    st = wait_app(lambda s: int(s.get("decoded", 0)) >= 5, timeout=180)
    check(int(st.get("decoded", 0)) >= 5, f"files: the app shows the Debian guest ({st.get('decoded')} frames decoded)")
    btn = ui_find(by_id("files"), timeout=120)
    check(btn is not None, "the Files button appears for a guest with the guest tools (hello.files)")
    if btn is None:
        raise SystemExit("FAIL no Files button")
    ui_tap(btn)
    sheet = ui_find(by_id("files_sheet"), timeout=30)
    check(sheet is not None, "tapping Files opens the files sheet")
    names = []
    end = time.time() + 40
    while time.time() < end:
        names = [n.get("text", "") for n in ui_dump()]
        if "Downloads/" in names and "docs/" in names:
            break
        time.sleep(2)
    lst = wait_log("files listing path=", 20)
    check("Downloads/" in names and "docs/" in names,
          f"the sheet lists the guest's root with folders first ({[n for n in names if n][:8]}; core: {lst})")
    shot("files-sheet-light")
    light_l = screen_luma()
    wait_quiet("dark-mode flip")
    adb("shell", "cmd", "uimode", "night", "yes", check_rc=False, timeout=120)
    time.sleep(4)
    still = ui_find(by_id("files_sheet"), timeout=20)
    names2 = [n.get("text", "") for n in ui_dump()]
    shot("files-sheet-dark")
    dark_l = screen_luma()
    check(still is not None and "Downloads/" in names2 and light_l > dark_l + 40,
          f"the sheet follows the device's light/dark setting live (luma {light_l:.0f} light, {dark_l:.0f} dark), listing kept")
    RESULTS["files_theme"] = {"light_luma": round(light_l), "dark_luma": round(dark_l)}

    # open Downloads, upload (the document picker cannot be driven: a debug hook hands its content URI to the same code)
    ui_tap(ui_find(lambda n: n.get("text") == "Downloads/", timeout=20))
    crumb = ui_find(lambda n: n.get("text") == "Downloads" and n.get("resource-id") == "", timeout=20) or \
        ui_find(lambda n: n.get("text") == "Downloads", timeout=20)
    check(crumb is not None, "tapping a folder opens it (the breadcrumb shows Downloads)")
    data = os.urandom(3 * 1024 * 1024 + 4321)
    want = hashlib.sha256(data).hexdigest()
    local = os.path.join(OUT, "hxa-upload.bin")
    with open(local, "wb") as f:
        f.write(data)
    adb("push", local, "/data/local/tmp/hxa-seed.bin")
    run_as("sh", "-c", "mkdir -p cache/hxfiles/seed && cp /data/local/tmp/hxa-seed.bin cache/hxfiles/seed/up.bin")
    t0 = time.time()
    adb("shell", "am", "broadcast", "-a", "solutions.errant.horcrux.AUTOTEST", "-p", PKG, "--es", "cmd", "upload", "--es", "name", "up.bin")
    done = wait_log("files done up=true name=up.bin", 240)
    secs = time.time() - t0
    gpath = (re.search(r"path=(.*)$", done).group(1).strip() if done else "")
    check(bool(done) and gpath.endswith("up.bin"), f"the upload finished in {secs:.1f} s as {gpath!r}")
    got = guest_sha(VM, f"/root/{gpath}") if gpath else None
    check(got == want, f"the uploaded file in the guest is byte-identical (sha256 {got} vs {want})")
    row = ui_find(lambda n: n.get("text", "").startswith("Uploaded to"), timeout=20)
    check(row is not None, "the transfers list shows the finished upload")
    check(run_as("ls", "cache/hxfiles/up").split() == [], "the cache copy of the uploaded file is removed")
    RESULTS["files_upload"] = {"bytes": len(data), "secs": round(secs, 2)}
    shot("files-upload")

    # download: up one folder, into docs, tap report.txt
    ui_tap(ui_find(by_id("files_up"), timeout=20))
    ui_tap(ui_find(lambda n: n.get("text") == "docs/", timeout=30))
    rep_row = ui_find(lambda n: n.get("text") == "report.txt", timeout=30)
    check(rep_row is not None, "docs lists report.txt with its size")
    ui_tap(rep_row)
    done = wait_log("files done up=false name=report.txt", 180)
    lpath = (re.search(r"path=(.*)$", done).group(1).strip() if done else "")
    body = run_as("cat", lpath, binary=True) if lpath else b""
    check(len(body) == 1048589 and hashlib.sha256(body).hexdigest() == gsha_report,
          f"tapping report.txt downloads it into the app cache, byte-identical ({len(body)} bytes)")
    save_b = ui_find(lambda n: n.get("text") == "Save", timeout=20)
    share_b = ui_find(lambda n: n.get("text") == "Share", timeout=20)
    check(save_b is not None and share_b is not None, "the finished download offers Save (document picker) and Share")
    shot("files-download")
    RESULTS["files_download"] = {"bytes": len(body)}
    ui_tap(ui_find(by_id("files_close"), timeout=20))
    time.sleep(1)

    def hook(cmd, *extra):
        adb("shell", "am", "broadcast", "-a", "solutions.errant.horcrux.AUTOTEST", "-p", PKG,
            "--es", "cmd", cmd, *extra)

    def guest_clip():
        return gexec(VM, "/usr/bin/env", ["DISPLAY=:0", "xclip", "-selection", "clipboard", "-o"]).get("stdout", "")

    mobile_text = "android-to-guest-491"
    hook("seed-clipboard", "--es", "text", mobile_text)
    ui_tap(ui_find(by_id("paste"), timeout=20))
    for _ in range(20):
        if guest_clip() == mobile_text:
            break
        time.sleep(1)
    check(guest_clip() == mobile_text, "Android clipboard reaches the guest X11 clipboard")

    guest_text = "guest-to-android-924"
    gexec(VM, "/bin/sh", ["-c", f"printf %s {guest_text} | DISPLAY=:0 xclip -selection clipboard -i >/dev/null 2>&1"])
    want_clip = hashlib.sha256(guest_text.encode()).hexdigest()
    for _ in range(20):
        hook("inspect-clipboard")
        if log_lines(f"clipboard sha256={want_clip}"):
            break
        time.sleep(1)
    check(bool(log_lines(f"clipboard sha256={want_clip}")), "guest clipboard reaches Android's system clipboard")

    # Force a smaller viewport; the app asks the guest for its own (even-sized) console area, so both ends must follow that size.
    adb("shell", "settings", "put", "system", "accelerometer_rotation", "0")
    adb("shell", "settings", "put", "system", "user_rotation", "0")
    xr0 = gexec(VM, "/usr/bin/env", ["DISPLAY=:0", "xrandr", "--current"]).get("stdout", "")
    view0 = app_stats().get("view")
    try:
        adb("shell", "wm", "size", "800x600")
        view_new = None
        for _ in range(30):
            v = app_stats().get("view")
            if v and v != view0:
                view_new = v
                break
            time.sleep(1)
        vw, vh = (int(x) & ~1 for x in (view_new or "0x0").split("x"))
        want = f"{vw}x{vh}"
        # the node scales the stream to its own target size, so the guest's X11 mode is the evidence of the resize
        layout = ""
        for _ in range(30):
            layout = gexec(VM, "/usr/bin/env", ["DISPLAY=:0", "xrandr", "--current"]).get("stdout", "")
            if f"current {vw} x {vh}" in layout:
                break
            time.sleep(1)
        frames_r = int(app_stats().get("decoded", 0))
        after = wait_app(lambda s: int(s.get("decoded", 0)) > frames_r + 5, timeout=60)
        ok = f"current {vw} x {vh}" in layout and int(after.get("decoded", 0)) > frames_r + 5
        if not ok:
            print(f"DEBUG resize: view {view0} -> {view_new}, want {want}\nxrandr before:\n{xr0}\nxrandr after:\n{layout}", flush=True)
            print("DEBUG app resize log: " + " | ".join(log_lines("resize")[-5:]), flush=True)
        check(ok, f"Android viewport resize ({view0} -> {view_new}) changes the guest X11 mode to {want} and the picture keeps decoding")
    finally:
        adb("shell", "wm", "size", "reset")

    # a print job from the guest
    pr = gexec(VM, "/bin/sh", ["-c", "printf 'Horcrux Console print test\\n' > /tmp/p.txt && lpstat -v && lp -d Horcrux /tmp/p.txt"], 60)
    check(pr.get("exit_code") == 0, f"files: lp in the guest printed to the Horcrux printer ({(pr.get('stdout') or '')[-100:]!r} {(pr.get('stderr') or '')[-100:]!r})")
    pl = wait_log("files print name=", 120)
    ppath = (re.search(r"path=(.*)$", pl).group(1).strip() if pl else "")
    head = run_as("head", "-c", "5", ppath, binary=True) if ppath else b""
    psize = len(run_as("cat", ppath, binary=True)) if ppath else 0
    check(head == b"%PDF-" and psize > 200 and ppath.endswith(".pdf"),
          f"the print job arrives in the app as a PDF file ({ppath.rsplit('/', 1)[-1]}, {psize} bytes)")
    notice = ui_find(by_id("print_bar"), timeout=30)
    btns = {t: ui_find(lambda n, t=t: n.get("text") == t, timeout=5) for t in ("Open", "Print", "Save", "Dismiss")}
    check(notice is not None and all(btns.values()), "the print notice offers Open, Print, Save and Dismiss")
    shot("print-notice-dark")
    adb("shell", "cmd", "uimode", "night", "no", check_rc=False)
    time.sleep(4)
    shot("print-notice-light")
    # Print: Android's print service takes the screen; coming back, the session lives
    frames0 = int(app_stats().get("decoded", 0))
    ui_tap(ui_find(lambda n: n.get("text") == "Print", timeout=20))
    time.sleep(6)
    top = [l.strip() for l in adb("shell", "dumpsys", "activity", "activities", check_rc=False).splitlines() if "topResumedActivity" in l]
    shot("print-service")
    check(bool(top) and "print" in top[0].lower(), f"Print hands the PDF to Android's print service (top activity: {(top or [''])[0][:110]})")
    back = ""
    for _ in range(3):  # Back leaves the print preview (a second Back there would ask to leave the console)
        adb("shell", "input", "keyevent", "KEYCODE_BACK", check_rc=False)
        time.sleep(4)
        back = " ".join(l for l in adb("shell", "dumpsys", "activity", "activities", check_rc=False).splitlines() if "topResumedActivity" in l)
        if PKG in back:
            break
    ns = session_stats()
    st = wait_app(lambda s: int(s.get("decoded", 0)) > frames0 + 5, timeout=60)
    check(PKG in back and ns.get("connected") and int(st.get("decoded", 0)) > frames0 + 5,
          f"back from the print service the console session lives and decodes again (decoded {frames0} -> {st.get('decoded')}; node connected {ns.get('connected')})")
    dis = ui_find(lambda n: n.get("text") == "Dismiss", timeout=30)
    if dis is not None:
        ui_tap(dis)
    time.sleep(3)
    still = run_as("ls", ppath).strip()
    shot("print-dismissed")
    # (run-as prints its errors on stdout: a missing file answers "No such file")
    check(bool(ppath) and dis is not None and (still == "" or "No such file" in still),
          f"Dismiss deletes the print job file (button found: {dis is not None}; file left: {still!r})")
    # let the watchdog bookkeeping see the picture move on before the session goes away
    base = int(app_stats().get("decoded", 0))
    wait_app(lambda s: int(s.get("decoded", 0)) > base + 10, timeout=60)
    # End the real live session through the Android list.
    rows_path = f"/console/{VM}/hxc/sessions"
    _, active = call("GET", rows_path, token=ADMIN)
    session_id = next(row["id"] for row in active if row["stats"]["connected"])
    sessions_btn = ui_find(by_id("sessions"), timeout=5)
    if sessions_btn is None:
        width = int(app_stats()["view"].split("x")[0])
        anchor = ui_find(by_id("files"), timeout=5) or ui_find(by_id("paste"), timeout=5)
        bar_y = anchor["cy"] if anchor else 140
        adb("shell", "input", "swipe", str(width - 30), str(bar_y), str(width // 3), str(bar_y), "300")
        sessions_btn = ui_find(by_id("sessions"), timeout=20)
    ui_tap(sessions_btn)
    row = ui_find(lambda n: n.get("text", "").startswith(f"{USER} ·") and "Connected" in n.get("text", ""), timeout=30)
    check(row is not None, "Android lists the live session with its user, profile and connection state")
    ui_tap(row)
    ui_tap(ui_find(lambda n: n.get("resource-id") == "android:id/button1"))
    deadline = time.time() + 30
    while time.time() < deadline:
        _, rows = call("GET", rows_path, token=ADMIN)
        if all(r["id"] != session_id for r in rows):
            break
        time.sleep(1)
    check(all(r["id"] != session_id for r in rows) and wait_log("closed:", 30) is not None,
          "End session removes the live session on the node and closes the Android viewer")

    # nothing of the transfers outlives the session
    wait_recovered(60)
    adb("shell", "am", "force-stop", PKG)
    start_app(vpad="off", touchMode="touch", dataSaver="off")
    time.sleep(8)
    left = run_as("sh", "-c", "find cache/hxfiles -type f 2>/dev/null").split()
    check(left == [], f"no transfer or print file is left in the cache after a new start ({left[:3]})")
    # view-only connect (the intent asks for it while the account may type): label, picture, no input reaches the guest
    start_app(vpad="off", touchMode="touch", dataSaver="off", viewOnly=True)
    check(ui_find(lambda n: n.get("text") == "View only", timeout=90) is not None,
          "Android connects view only on request (the View only label is shown)")
    vo = {}
    for _ in range(60):
        vo = session_stats()
        if vo.get("connected") and vo.get("frames_sent", 0) >= 10:
            break
        time.sleep(1)
    adb("shell", "input", "text", "viewonly")
    adb("shell", "input", "keyevent", "66")
    w, h = (int(x) for x in app_stats().get("view", "800x600").split("x"))
    adb("shell", "input", "tap", str(w // 2), str(h // 2))
    time.sleep(2)
    vo2 = session_stats()
    check(vo.get("connected") and vo.get("frames_sent", 0) >= 10 and vo2.get("keys_in", 0) == 0 and vo2.get("pointer_in", 0) == 0,
          f"a view-only session streams the guest but no key or pointer input reaches it (keys_in {vo2.get('keys_in')}, pointer_in {vo2.get('pointer_in')})")
    restore = "auto" if "auto" in night_before else ("yes" if "yes" in night_before else "no")
    adb("shell", "cmd", "uimode", "night", restore, check_rc=False)
    call("POST", f"/vms/{VM}/stop", token=ADMIN, ok=None)
else:
    print("SKIP files: no guest tools CD / Debian test image given (HXA_TOOLS_ISO, HXA_LINUX_IMAGE)", flush=True)

save_anr_evidence("final", full=False)
wait_recovered(90)
_unrec = watchdog_unrecovered()
check(not _unrec,
      f"the decoder watchdog never restarted a codec without a recovered picture (fired {len(WD['stalls'])}x, recovered {len(WD['stalls']) - len(_unrec)}x, decoder switches {len(WD['switched'])}{'; ' + (_unrec or WATCHDOG_LOG)[-1][-300:] if WATCHDOG_LOG else ''})")
check(not OWN_ANR, f"the app itself never hit an ANR during the run (am_anr lines naming {PKG}: {OWN_ANR[:2]})")
print("RESULTS " + json.dumps(RESULTS), flush=True)
with open(os.path.join(OUT, "results.json"), "w") as f:
    json.dump(RESULTS, f, indent=1)
if FAILS:
    raise SystemExit(f"FAIL {len(FAILS)} check(s): {FAILS}")
