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
  decoded frame), printed as LATENCY.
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

NODE = "https://127.0.0.1:8006"
ADB = os.environ.get("HXA_ADB", "adb")
ALPINE_ISO = os.environ["HXC_ALPINE_ISO"]
OUT = os.environ.get("HXA_OUT", "/tmp/hxa-e2e")
PKG = "solutions.errant.horcrux"
CTX = ssl.create_default_context()
CTX.check_hostname = False
CTX.verify_mode = ssl.CERT_NONE
RESULTS = {}
FAILS = []
os.makedirs(OUT, exist_ok=True)


def call(method, path, body=None, token=None, ok=(200, 201, 202, 204)):
    data = None if body is None else json.dumps(body).encode()
    req = urllib.request.Request(NODE + "/api" + path, data=data, method=method)
    req.add_header("Content-Type", "application/json")
    if token:
        req.add_header("Authorization", "Bearer " + token)
    try:
        with urllib.request.urlopen(req, context=CTX, timeout=120) as r:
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


def adb(*args, check_rc=True, timeout=60):
    r = subprocess.run([ADB, *args], capture_output=True, text=True, timeout=timeout)
    if check_rc and r.returncode != 0:
        raise SystemExit(f"FAIL adb {' '.join(args)}: {r.stderr.strip()[-300:]}")
    return r.stdout


def login(user, pw):
    _, r = call("POST", "/auth/login", {"username": user, "password": pw}, ok=(200,))
    return r.get("ticket") or r.get("token")


ADMIN = login("admin", "admin")

# The emulator reaches the host as 10.0.2.2 (TCP and UDP through its
# user-mode network): the node offers that address as its ICE candidate.
_, S = call("GET", "/console/settings", token=ADMIN)
S["candidate_addresses"] = ["10.0.2.2"]
call("PUT", "/console/settings", S, token=ADMIN)
MOBILE = S.get("mobile")
check(True, f"node settings: candidate 10.0.2.2, touch settings {'present' if MOBILE else 'absent (node without hello.mobile)'}")

VM = "hxc-android"
call("POST", f"/vms/{VM}/stop", token=ADMIN, ok=None)
call("DELETE", f"/vms/{VM}", token=ADMIN, ok=None)
call("POST", "/vms", {
    "id": VM, "name": VM, "hypervisor": "qemu", "architecture": "x86_64",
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


def guest_picture():
    """The guest's own framebuffer (QMP screendump), independent of the stream."""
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


def app_stats():
    """The app's last `stats` log line as a dict."""
    out = adb("logcat", "-d", "-s", "HorcruxConsole:I", check_rc=False)
    lines = [l for l in out.splitlines() if " stats " in l]
    if not lines:
        return {}
    return dict(kv.split("=", 1) for kv in lines[-1].split(" stats ", 1)[1].split() if "=" in kv)


def shot(name):
    with open(f"{OUT}/{name}.png", "wb") as f:
        f.write(subprocess.run([ADB, "exec-out", "screencap", "-p"], capture_output=True, timeout=30).stdout)


def start_app(**extra):
    adb("shell", "am", "force-stop", PKG)
    adb("logcat", "-c", check_rc=False)
    args = ["shell", "am", "start", "-W", "-n", f"{PKG}/.ConsoleActivity",
            "--es", "node", "https://10.0.2.2:8006", "--es", "user", "admin", "--es", "password", "admin",
            "--es", "vm", VM, "--es", "profile", "desktop", "--ez", "autotrust", "true", "--ez", "audio", "false"]
    for k, v in extra.items():
        args += ["--es", k, v]
    adb(*args)


def wait_app(cond, timeout=90):
    end = time.time() + timeout
    st = {}
    while time.time() < end:
        st = app_stats()
        if st and cond(st):
            return st
        time.sleep(2)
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
night0 = adb("shell", "cmd", "uimode", "night", check_rc=False).strip()
adb("shell", "cmd", "uimode", "night", "no", check_rc=False)
adb("shell", "am", "start", "-W", "-n", f"{PKG}/.MainActivity")
time.sleep(3)
light = screen_luma()
shot("connect-light")
adb("shell", "cmd", "uimode", "night", "yes", check_rc=False)  # live, app open
time.sleep(4)
dark = screen_luma()
shot("connect-dark")
restore = "auto" if "auto" in night0 else ("yes" if "yes" in night0 else "no")
adb("shell", "cmd", "uimode", "night", restore, check_rc=False)
check(light > 150 and dark < 90, f"the connection screen follows the system light/dark setting live (luma {light:.0f} light, {dark:.0f} dark)")
RESULTS["dark_mode"] = {"light_luma": round(light), "dark_luma": round(dark)}

while time.time() < boot_until:
    time.sleep(1)

# --------------------------------------------------------------- connect
start_app(vpad="on", touchMode="touch", dataSaver="off")
st = wait_app(lambda s: int(s.get("decoded", 0)) >= 10)
check(int(st.get("decoded", 0)) >= 10,
      f"the app decodes the guest's picture with MediaCodec ({st.get('decoded')} frames, {st.get('size')}, {st.get('codec')})")
ns = session_stats()
check(ns.get("connected") and ns.get("path") == "direct",
      f"the node sees the app's session on the direct path ({ns.get('path')}, frames sent {ns.get('frames_sent')})")
shot("connected")
view = [int(x) for x in st.get("view", "0x0").split("x")]
RESULTS["connect"] = {"app": st, "node_path": ns.get("path")}

# --------------------------------------------------- hardware keyboard path
wait_static()
k0 = session_stats().get("keys_in", 0)
ok = changes_guest(lambda: adb("shell", "input", "text", "root"))
adb("shell", "input", "keyevent", "66")
time.sleep(3)
wait_static()
ok2 = changes_guest(lambda: adb("shell", "input", "text", "echo%shxa"))
adb("shell", "input", "keyevent", "66")
time.sleep(2)
k1 = session_stats().get("keys_in", 0)
check(ok and ok2 and k1 - k0 >= 20,
      f"keys typed on the device reach the guest's shell (picture changed: {ok}/{ok2}; node keys_in +{k1 - k0})")
shot("typed")

# --------------------------------------------------------------- touch
if MOBILE:
    adb("shell", "input", "text", "od%s-tx1%s-w3%s-v%s/dev/input/mice")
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
lat = re.findall(r"latency input->frame ([0-9.]+) ms", adb("logcat", "-d", "-s", "HorcruxConsole:I", check_rc=False))
lat = [float(x) for x in lat]
if lat:
    lat.sort()
    RESULTS["latency_ms"] = {"n": len(lat), "median": lat[len(lat) // 2], "p90": lat[int(len(lat) * 0.9) - 1 if len(lat) > 1 else 0], "max": lat[-1]}
    print("LATENCY " + json.dumps({"android_emulator_input_to_frame": RESULTS["latency_ms"]}), flush=True)
check(len(lat) >= 5, f"input-to-picture latency measured in the app ({len(lat)} samples)")
shot("final")

print("RESULTS " + json.dumps(RESULTS), flush=True)
with open(os.path.join(OUT, "results.json"), "w") as f:
    json.dump(RESULTS, f, indent=1)
if FAILS:
    raise SystemExit(f"FAIL {len(FAILS)} check(s): {FAILS}")
