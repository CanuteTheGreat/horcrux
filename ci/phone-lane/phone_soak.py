#!/usr/bin/env python3
"""Horcrux Console Android app on a REAL phone: does the picture freeze?

Companion of horcrux-api/tests/hx_console_android_e2e.py (same node API,
same app hooks), for the bug class "the decoder wedges after the viewport
changes": rotations, display-size changes and the trip to Android's print
service and back.  Every step is proven on the phone's own screen, not only
in counters: the guest's X11 root colour is set to a colour that is new for
this step, and the step passes only when the phone's screen shows that colour
within a few seconds (a frozen picture keeps the old colour while the decoder
counters may still move).

  SOAK_ROTATIONS  rotations each way (portrait->landscape and back), default 20
  SOAK_RESIZES    display-size changes (wm size 800x600 and reset), default 10
  SOAK_PRINTS     print-service round trips (alternating orientation), default 10
  HXA_NODE / HXA_DEVICE_NODE / HXA_USER / HXA_PASSWORD / HXA_CANDIDATE /
  HXA_EXPECT_PATH / HXA_TOOLS_ISO / HXA_LINUX_IMAGE / HXA_OUT / HXA_ADB as in
  the e2e (HXA_ADB may be "adb -s SERIAL").  Needs the debug build made with
  -PautotestHooks=true (activity extras, stats log line, run-as for the print file).

Writes OUT/soak.jsonl (one line per step with the app's counters before and
after), OUT/shots/*.png and OUT/soak-result.json; exit 0 only when no step
froze.  Lines "FAIL ..." are real findings, "DEBUG"/"INFRA" lines are not.
"""
import json
import os
import re
import shlex
import ssl
import subprocess
import sys
import time
import urllib.request
import urllib.error

NODE = os.environ.get("HXA_NODE", "https://127.0.0.1:8006")
DEVICE_NODE = os.environ.get("HXA_DEVICE_NODE", NODE)
USER = os.environ.get("HXA_USER", "admin")
PASSWORD = os.environ.get("HXA_PASSWORD", "admin")
CANDIDATE = os.environ.get("HXA_CANDIDATE", "")
EXPECT_PATH = os.environ.get("HXA_EXPECT_PATH", "direct")
TOOLS_ISO = os.environ["HXA_TOOLS_ISO"]
LINUX_IMAGE = os.environ["HXA_LINUX_IMAGE"]
OUT = os.environ.get("HXA_OUT", "/tmp/hxa-soak")
ADB = shlex.split(os.environ.get("HXA_ADB", "adb"))
ROT = int(os.environ.get("SOAK_ROTATIONS", "20"))
RESIZES = int(os.environ.get("SOAK_RESIZES", "10"))
PRINTS = int(os.environ.get("SOAK_PRINTS", "10"))
GUEST_MB = int(os.environ.get("HXA_GUEST_MB", "1536"))
PKG = "solutions.errant.horcrux"
VM = "hxc-soak-deb"
CTX = ssl.create_default_context()
CTX.check_hostname = False
CTX.verify_mode = ssl.CERT_NONE
os.makedirs(f"{OUT}/shots", exist_ok=True)
LOG = open(f"{OUT}/soak.jsonl", "w")
FAILS = []
COUNTS = {"rotations_to_landscape": 0, "rotations_to_portrait": 0, "resizes": 0, "print_round_trips": 0}
FROZEN = {"rotation": 0, "resize": 0, "print": 0}


def say(msg):
    print(msg, flush=True)


def check(cond, what):
    say(("ok - " if cond else "FAIL ") + what)
    if not cond:
        FAILS.append(what)
    return cond


def call(method, path, body=None, token=None, ok=(200, 201, 202, 204), timeout=120):
    data = json.dumps(body).encode() if body is not None else None
    req = urllib.request.Request(f"{NODE}/api{path}", data=data, method=method)
    req.add_header("Content-Type", "application/json")
    if token:
        req.add_header("Authorization", f"Bearer {token}")
    try:
        with urllib.request.urlopen(req, context=CTX, timeout=timeout) as r:
            code, raw = r.status, r.read()
    except urllib.error.HTTPError as e:
        code, raw = e.code, e.read()
    try:
        obj = json.loads(raw) if raw else None
    except ValueError:
        obj = raw.decode(errors="replace")
    if ok is not None and code not in ok:
        raise SystemExit(f"INFRA {method} {path} -> {code} {str(obj)[:300]}")
    return code, obj


def adb(*args, check_rc=True, timeout=60, binary=False):
    r = subprocess.run(ADB + list(args), capture_output=True, timeout=timeout)
    if check_rc and r.returncode != 0:
        raise SystemExit(f"INFRA adb {' '.join(args)} rc={r.returncode}: {r.stderr.decode(errors='replace')[:300]}")
    return r.stdout if binary else r.stdout.decode(errors="replace")


_, tok = call("POST", "/auth/login", {"username": USER, "password": PASSWORD}, ok=(200,))
ADMIN = tok.get("ticket") or tok.get("token")


def gexec(path, args, timeout=60):
    _, r = call("POST", f"/vms/{VM}/guest-exec", {"path": path, "args": args, "timeout_secs": timeout},
                token=ADMIN, ok=None, timeout=timeout + 30)
    return r or {}


def session_stats():
    _, sess = call("GET", f"/console/{VM}/hxc/sessions", token=ADMIN, ok=None)
    live = [x for x in (sess or []) if isinstance(x, dict) and x.get("stats", {}).get("connected")]
    return live[-1]["stats"] if live else {}


def app_stats():
    out = adb("logcat", "-d", "-s", "HorcruxConsole:I", "HorcruxVideo:W", check_rc=False, timeout=90)
    lines = [l for l in out.splitlines() if " stats " in l]
    if not lines:
        return {}
    return dict(kv.split("=", 1) for kv in lines[-1].split(" stats ", 1)[1].split() if "=" in kv)


def num(st, k):
    try:
        return int(st.get(k, 0))
    except ValueError:
        return 0


def wait_for(cond, timeout, every=1.0):
    end = time.time() + timeout
    last = None
    while time.time() < end:
        last = cond()
        if last:
            return last
        time.sleep(every)
    return None


def screen_rgba():
    raw = adb("exec-out", "screencap", binary=True, check_rc=False, timeout=60)
    if len(raw) < 16:
        return None
    w, h = int.from_bytes(raw[0:4], "little"), int.from_bytes(raw[4:8], "little")
    px = raw[len(raw) - w * h * 4:]
    return w, h, px


def centre_colour():
    """Average colour of a block in the middle of the screen (the console picture)."""
    s = screen_rgba()
    if not s:
        return None
    w, h, px = s
    tot = [0, 0, 0]
    n = 0
    for y in range(h // 2 - 60, h // 2 + 60, 6):
        for x in range(w // 2 - 60, w // 2 + 60, 6):
            i = (y * w + x) * 4
            tot[0] += px[i]; tot[1] += px[i + 1]; tot[2] += px[i + 2]
            n += 1
    return tuple(t // n for t in tot)


def find_filled_button():
    """Centre of the filled (amber) Print button, found on the screenshot. uiautomator reports [0,0][0,0] for the
    notice's buttons on this phone (a HorizontalScrollView child), so its bounds cannot be used for the tap."""
    s = screen_rgba()
    if not s:
        return None
    w, h, px = s
    xs = ys = n = 0
    for y in range(h * 6 // 10, h, 4):
        for x in range(0, w, 4):
            i = (y * w + x) * 4
            r, g, b = px[i], px[i + 1], px[i + 2]
            if abs(r - 154) <= 14 and abs(g - 107) <= 14 and abs(b - 18) <= 16:
                xs += x; ys += y; n += 1
    return (xs // n, ys // n, n) if 150 < n < 5000 else None


def shot(name, keep=True):
    png = adb("exec-out", "screencap", "-p", binary=True, check_rc=False, timeout=60)
    if keep and png:
        with open(f"{OUT}/shots/{name}.png", "wb") as f:
            f.write(png)


PALETTE = [(0xD0, 0x20, 0x20), (0x20, 0xB0, 0x30), (0x30, 0x40, 0xE0), (0xE0, 0xC0, 0x20),
           (0xC0, 0x30, 0xC0), (0x20, 0xC0, 0xC8), (0xF0, 0x80, 0x10), (0x80, 0x30, 0xF0)]
STEP = [0]
LATE = []          # steps whose picture followed only on the second try (reported, not a failure)


def near(a, b, tol=56):
    return a is not None and all(abs(x - y) <= tol for x, y in zip(a, b))


def picture_follows(label, wait=15):
    """Change the guest's X11 root colour and wait for the PHONE'S SCREEN to show it."""
    STEP[0] += 1
    want = PALETTE[STEP[0] % len(PALETTE)]
    hexc = "#%02X%02X%02X" % want
    r = gexec("/usr/bin/env", ["DISPLAY=:0", "xsetroot", "-solid", hexc])
    if r.get("exit_code") != 0:
        say(f"INFRA xsetroot failed in the guest: {r}")
        return False, None
    seen = [None]

    def look():
        seen[0] = centre_colour()
        return near(seen[0], want)
    ok = bool(wait_for(look, wait, every=0.7))
    return ok, {"want": hexc, "seen": "#%02X%02X%02X" % seen[0] if seen[0] else None}


def step(kind, label, action, wait_view=True):
    """Run one disturbance and prove the picture is alive afterwards."""
    before = app_stats()
    nb = session_stats()
    t0 = time.time()
    action()
    time.sleep(1.0)
    if wait_view:
        wait_for(lambda: app_stats().get("view") != before.get("view"), 8)
    ok, colour = picture_follows(label)
    late = False
    if not ok:
        # one slow picture is not a freeze: a frozen picture stays frozen, so ask again with a new colour and more time
        say(f"DEBUG {label}: the picture was late ({colour}); asking once more")
        ok, colour2 = picture_follows(label + "-retry", wait=40)
        late = ok
        if ok:
            LATE.append(label)
        colour = colour2 if ok else colour
    mid = app_stats()
    decoded_moved = wait_for(lambda: num(app_stats(), "decoded") > num(mid, "decoded") + 3, 20)
    after = app_stats()
    na = session_stats()
    rec = {"step": label, "kind": kind, "t": round(time.time() - t0, 1), "picture_follows": ok, "late_then_followed": late, "colour": colour,
           "decoded_keeps_counting": bool(decoded_moved),
           "before": {k: before.get(k) for k in ("frames", "decoded", "dropped", "restarts", "size", "view", "codec")},
           "after": {k: after.get(k) for k in ("frames", "decoded", "dropped", "restarts", "size", "view", "codec")},
           "node_frames_sent": [nb.get("frames_sent"), na.get("frames_sent")], "node_connected": na.get("connected")}
    LOG.write(json.dumps(rec) + "\n"); LOG.flush()
    if not ok or not decoded_moved:
        FROZEN[kind] += 1
        shot(f"FROZEN-{label}")
        say(f"FAIL {label}: picture follows guest: {ok} ({colour}); decoder keeps counting: {bool(decoded_moved)}; "
            f"counters {rec['before']} -> {rec['after']}")
        FAILS.append(label)
    else:
        say(f"ok - {label}: picture follows ({colour['seen']} for {colour['want']}), decoded {before.get('decoded')} -> {after.get('decoded')}, "
            f"restarts {after.get('restarts')}, view {after.get('view')}")
        if os.environ.get("SOAK_SHOTS", "all") == "all":
            shot(label)
    return ok and bool(decoded_moved)


def ui_dump():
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


def ui_find(pred, timeout=30):
    end = time.time() + timeout
    while time.time() < end:
        for n in ui_dump():
            if pred(n):
                return n
        time.sleep(1)
    return None


def log_lines(prefix):
    out = adb("logcat", "-d", "-s", "HorcruxConsole:I", check_rc=False, timeout=90)
    return [l.split(": ", 1)[1] if ": " in l else l for l in out.splitlines() if prefix in l]


def top_activity():
    return " ".join(l.strip() for l in adb("shell", "dumpsys", "activity", "activities", check_rc=False, timeout=90).splitlines()
                    if "topResumedActivity" in l)


def size_reset():
    """Back to the phone's native size. The lane resets any size override before it starts (with an override the
    phone scales injected touches by physical/override, 0.75 on this Samsung, so `input tap` misses every button)."""
    adb("shell", "wm", "size", "reset")


def rotate(landscape):
    adb("shell", "settings", "put", "system", "user_rotation", "1" if landscape else "0")


# ------------------------------------------------------------------ set up
adb("shell", "input", "keyevent", "KEYCODE_WAKEUP", check_rc=False)
adb("shell", "wm", "dismiss-keyguard", check_rc=False)
MODEL = adb("shell", "getprop", "ro.product.model").strip()
say(f"DEBUG device {MODEL}, Android {adb('shell', 'getprop', 'ro.build.version.release').strip()}, node {DEVICE_NODE}")
_, S = call("GET", "/console/settings", token=ADMIN)
if CANDIDATE:
    S["candidate_addresses"] = [CANDIDATE]
S.update(guest_tools=True, guest_tools_auto_install=True, guest_tools_iso=TOOLS_ISO,
         guest_tools_retry_secs=3, guest_tools_wait_ms=2000)
S["desktop"] = dict(S["desktop"], guest_capture=True)
call("PUT", "/console/settings", S, token=ADMIN)
call("POST", f"/vms/{VM}/stop", token=ADMIN, ok=None)
call("DELETE", f"/vms/{VM}", token=ADMIN, ok=None)
call("POST", "/vms", {"id": VM, "name": VM, "hypervisor": "qemu", "architecture": "x86_64", "cpus": 2, "memory": GUEST_MB,
                      "disk_size": 6, "status": "stopped", "display": {"protocol": "vnc", "video": "std", "sound": "none"},
                      "hardware": {"nets": [], "boot": ["disk"], "guest_agent": True}}, token=ADMIN)
call("POST", f"/vms/{VM}/import-disk", {"source": LINUX_IMAGE}, token=ADMIN, timeout=1800)
call("POST", f"/vms/{VM}/start", token=ADMIN, ok=(200, 202))
st = wait_for(lambda: (call("GET", f"/vms/{VM}/console/guest-tools", token=ADMIN)[1] or {}).get("guest_agent"), 300, 10)
check(bool(st), "the Debian guest's agent answers")
fixture = os.path.join(os.path.dirname(os.path.abspath(__file__)), "../mobile-console-guest.sh")
r = gexec("/bin/sh", ["-c", open(fixture).read()])
check(r.get("exit_code") == 0, f"the headless X11 fixture starts ({(r.get('stderr') or '')[-200:]})")
call("POST", f"/vms/{VM}/console/guest-tools/install", {}, token=ADMIN, ok=(202,))


def installed():
    _, s = call("GET", f"/vms/{VM}/console/guest-tools", token=ADMIN)
    return s["last_install"]["state"] if s["last_install"]["state"] != "installing" else None


li = wait_for(installed, 600, 5)
check(li == "installed", f"the node installed the guest tools ({li})")
if li != "installed":
    raise SystemExit("INFRA guest tools not installed")
gexec("/bin/sh", ["-c", "which xsetroot lp lpstat | tr '\\n' ' '"])

night0 = adb("shell", "cmd", "uimode", "night", check_rc=False).strip()
adb("shell", "cmd", "uimode", "night", "no", check_rc=False)
adb("shell", "settings", "put", "system", "accelerometer_rotation", "0")
adb("shell", "settings", "put", "system", "user_rotation", "0")
size_reset()
adb("logcat", "-c", check_rc=False)
adb("shell", "am", "force-stop", PKG)
adb("shell", "am", "start", "-W", "-n", f"{PKG}/.ConsoleActivity",
    "--es", "node", DEVICE_NODE, "--es", "user", USER, "--es", "password", PASSWORD, "--es", "vm", VM,
    "--es", "profile", "desktop", "--ez", "autotrust", "true", "--ez", "audio", "false",
    "--es", "vpad", "off", "--es", "touchMode", "touch", "--es", "dataSaver", "off")
st = wait_for(lambda: num(app_stats(), "decoded") >= 10 and app_stats(), 180, 2)
check(bool(st), f"the app decodes the guest's picture ({(st or {}).get('decoded')} frames, {(st or {}).get('size')}, {(st or {}).get('codec')})")
ns = session_stats()
check(ns.get("connected") and ns.get("path") == EXPECT_PATH, f"node sees the session on the {EXPECT_PATH} path ({ns.get('path')})")
RESULT = {"device": MODEL, "app_first_stats": st, "node_path": ns.get("path")}
ok0, c0 = picture_follows("start")
check(ok0, f"before any disturbance the phone shows the guest's colour ({c0})")
shot("start")
say("DEBUG warm-up: the first rotation of a fresh session is counted like the others")

# ------------------------------------------------------------- rotations
for i in range(1, ROT + 1):
    step("rotation", f"rot{i:02d}-to-landscape", lambda: rotate(True))
    COUNTS["rotations_to_landscape"] += 1
    step("rotation", f"rot{i:02d}-to-portrait", lambda: rotate(False))
    COUNTS["rotations_to_portrait"] += 1

# ------------------------------------------------------------- display size changes
for i in range(1, RESIZES + 1):
    step("resize", f"resize{i:02d}-800x600", lambda: adb("shell", "wm", "size", "800x600"))
    step("resize", f"resize{i:02d}-reset", size_reset)
    COUNTS["resizes"] += 1

# ------------------------------------------------------------- print service round trips
for i in range(1, PRINTS + 1):
    landscape = i % 2 == 0
    rotate(landscape)
    time.sleep(3)
    before = app_stats()
    n_before = len(log_lines("files print name="))      # counted BEFORE the guest prints: a fast job is logged at once
    pr = gexec("/bin/sh", ["-c", f"printf 'Horcrux Console print trip {i}\\n' > /tmp/p{i}.txt && lp -d Horcrux /tmp/p{i}.txt"], 60)
    check(pr.get("exit_code") == 0, f"print {i}: lp in the guest printed ({(pr.get('stderr') or '')[-100:]!r})")
    got = wait_for(lambda: len(log_lines("files print name=")) > n_before, 120, 2)
    bar = ui_find(lambda n: n.get("resource-id", "").endswith(":id/print_bar"), 30)
    check(bool(got) and bar is not None, f"print {i}: the print job reaches the app and shows its notice")
    btn = ui_find(lambda n: n.get("resource-id", "").endswith(":id/print_print"), 20) or ui_find(lambda n: n.get("text") == "Print", 5)
    say(f"DEBUG print {i}: the Print button is {btn and {k: btn.get(k) for k in ('resource-id', 'text', 'bounds', 'clickable', 'enabled')}}")
    if btn is None:
        FAILS.append(f"print{i}-no-button"); shot(f"print{i:02d}-no-button")
        continue
    if i == 1:       # what is on top of the Print button? (evidence of where the touch goes)
        open(f"{OUT}/print{i:02d}-windows.txt", "w").write(adb("shell", "dumpsys", "window", "windows", check_rc=False, timeout=90))
        open(f"{OUT}/print{i:02d}-input.txt", "w").write(adb("shell", "dumpsys", "input", check_rc=False, timeout=90))
    adb("logcat", "-c", check_rc=False)
    tx, ty = btn["cx"], btn["cy"]
    if btn.get("bounds") == "[0,0][0,0]" or (tx, ty) == (0, 0):
        found = wait_for(find_filled_button, 10, 1)
        say(f"DEBUG print {i}: uiautomator gave empty bounds, the button is at {found} on the screenshot")
        if not found:
            FAILS.append(f"print{i}-button-not-located"); shot(f"print{i:02d}-no-button")
            continue
        tx, ty = found[0], found[1]
    adb("shell", "input", "tap", str(tx), str(ty))
    top = ""
    t_tap = time.time()
    time.sleep(0.8)
    shot(f"print{i:02d}-after-tap", keep=True)       # a toast ("Print failed ...") lives 3.5 s
    open(f"{OUT}/print{i:02d}-tap-logcat.txt", "w").write(adb("logcat", "-d", "-v", "time", check_rc=False, timeout=60))
    while time.time() - t_tap < 40:      # on the real phone the print UI comes up several seconds after the tap
        time.sleep(1)
        top = top_activity()
        if "print" in top.lower():
            break
    say(f"DEBUG print {i}: {time.time() - t_tap:.0f} s after the tap the top activity is {top[-110:]}")
    time.sleep(2)
    inprint = "print" in top.lower()
    if not inprint:
        # evidence for the report: what Android shows and thinks (a print UI that is no resumed activity of its own)
        shot(f"print{i:02d}-no-print-activity")
        w = adb("shell", "dumpsys", "window", check_rc=False, timeout=90)
        say("DEBUG focus: " + " | ".join(l.strip() for l in w.splitlines() if "mCurrentFocus" in l or "mFocusedApp" in l)[:300])
        say("DEBUG print windows: " + " | ".join(l.strip()[:120] for l in w.splitlines() if "rint" in l)[:600])
        dp = adb("shell", "dumpsys", "print", check_rc=False, timeout=60)
        say("DEBUG dumpsys print: " + " | ".join(l.strip() for l in dp.splitlines()[:25])[:900])
        lg = adb("logcat", "-d", "-t", "3000", check_rc=False, timeout=60)
        open(f"{OUT}/print{i:02d}-logcat.txt", "w").write(lg)
        say("DEBUG print settings: " + " | ".join(f"{k}={adb('shell', 'settings', 'get', 'secure', k, check_rc=False).strip()}"
                                                   for k in ("disabled_print_services", "enabled_print_services", "print_service_search_uri")))
        say("DEBUG print logcat: " + " | ".join(l[-160:] for l in lg.splitlines() if re.search(r"rint(Manager|Spooler|Activity)|print_failed|HorcruxConsole.*print", l))[-1200:])
    check(inprint, f"print {i}: Android's print service has the screen ({top[:100]})")
    if os.environ.get("SOAK_SHOTS", "all") == "all":
        shot(f"print{i:02d}-service")
    back = ""
    for _ in range(4):
        adb("shell", "input", "keyevent", "KEYCODE_BACK", check_rc=False)
        time.sleep(4)
        back = top_activity()
        if PKG in back:
            break

    def noop():
        pass
    ok = check(PKG in back, f"print {i}: back in the console after the print service ({back[-90:]})")
    step("print", f"print{i:02d}-back-{'landscape' if landscape else 'portrait'}", noop, wait_view=False)
    COUNTS["print_round_trips"] += 1
    dis = ui_find(lambda n: n.get("text") == "Dismiss", 15)
    if dis:
        adb("shell", "input", "tap", str(dis["cx"]), str(dis["cy"]))
    time.sleep(2)

# ------------------------------------------------------------- end of run
final = app_stats()
RESULT.update(counts=COUNTS, frozen=FROZEN, final_stats=final, restarts_total=num(final, "restarts"),
              session_node=session_stats())
crash = adb("logcat", "-d", "-b", "crash", check_rc=False, timeout=90)
check(PKG not in crash, "the app did not crash during the run")
anr = adb("logcat", "-d", "-s", "ActivityManager:E", check_rc=False, timeout=90)
RESULT["watchdog_lines"] = [l.strip()[-220:] for l in adb("logcat", "-d", "-s", "HorcruxVideo:W", check_rc=False, timeout=90).splitlines() if "stalled" in l or "restart" in l][-10:]
open(f"{OUT}/logcat-app.txt", "w").write(adb("logcat", "-d", "-v", "time", "-t", "20000", check_rc=False, timeout=120))
adb("shell", "am", "force-stop", PKG, check_rc=False)
adb("shell", "settings", "put", "system", "user_rotation", "0", check_rc=False)
size_reset()
restore = "auto" if "auto" in night0 else ("yes" if "yes" in night0 else "no")
adb("shell", "cmd", "uimode", "night", restore, check_rc=False)
call("POST", f"/vms/{VM}/stop", token=ADMIN, ok=None)
call("DELETE", f"/vms/{VM}", token=ADMIN, ok=None)
RESULT["late_steps"] = LATE
RESULT["froze"] = any(FROZEN.values())
RESULT["fails"] = FAILS
json.dump(RESULT, open(f"{OUT}/soak-result.json", "w"), indent=1)
say("SOAK-RESULT " + json.dumps({"counts": COUNTS, "frozen": FROZEN, "restarts": RESULT["restarts_total"], "late": len(LATE), "fails": len(FAILS)}))
sys.exit(1 if FAILS else 0)
