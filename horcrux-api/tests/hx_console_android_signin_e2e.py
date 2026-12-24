#!/usr/bin/env python3
"""Horcrux Console Android: the sign-in screen on a real (emulated) screen, in the sizes people use.

One booted device/emulator on adb with a DEBUG build installed (run-as seeds two saved servers).
No node is needed. For each configuration (small phone, phone, large text, unfolded Fold, tablet
portrait/landscape; light and dark) it takes a screenshot into HXA_OUT (si-*.png) and checks:
 - the labels are there with the fields filled in (screenshot, looked at by a person) and the
   sign-in button is a real accent colour, not grey
 - Next on the keyboard goes to the next field, Done signs in (status changes)
 - the Sign in button stays visible above the keyboard
 - every tappable thing has a name for TalkBack and is at least 48 dp
 - the layout is one column on a phone and two panes when wide (saved servers beside the form)
  HXA_ADB=adb HXA_OUT=/tmp/hxa-signin python3 hx_console_android_signin_e2e.py
"""
import os, re, subprocess, sys, time

ADB = os.environ.get("HXA_ADB", "adb")
OUT = os.environ.get("HXA_OUT", "/tmp/hxa-signin")
PKG = "solutions.errant.horcrux"
FAILS = []
os.makedirs(OUT, exist_ok=True)


def check(cond, what):
    print(("ok - " if cond else "FAIL ") + what, flush=True)
    if not cond:
        FAILS.append(what)


def adb(*a, timeout=60, binary=False):
    r = subprocess.run([ADB, *a], capture_output=True, timeout=timeout)
    return r.stdout if binary else r.stdout.decode("utf-8", "replace")


def shot(name):
    p = f"{OUT}/{name}.png"
    with open(p, "wb") as f:
        f.write(adb("exec-out", "screencap", "-p", binary=True))
    return p


def dump():
    adb("shell", "uiautomator", "dump", "/sdcard/hxa-si.xml")
    xml = adb("exec-out", "cat", "/sdcard/hxa-si.xml")
    nodes = []
    for m in re.finditer(r"<node [^>]*>", xml):
        a = dict(re.findall(r'([\w-]+)="([^"]*)"', m.group(0)))
        b = [int(x) for x in re.findall(r"-?\d+", a.get("bounds", ""))]
        if len(b) == 4:
            a["b"] = b
            a["cx"], a["cy"] = (b[0] + b[2]) // 2, (b[1] + b[3]) // 2
            nodes.append(a)
    return nodes


def settle(rid=None, timeout=30):
    end = time.time() + timeout
    while time.time() < end:
        nodes = dump()
        dlg = [n for n in nodes if n.get("text") == "Wait" and n.get("package") == "android"]
        if dlg:
            adb("shell", "input", "tap", str(dlg[0]["cx"]), str(dlg[0]["cy"]))
            time.sleep(1)
            continue
        if rid is None or any(n.get("resource-id", "").endswith(":id/" + rid) for n in nodes):
            return nodes
        time.sleep(1)
    return dump()


def by_id(nodes, rid):
    return next((n for n in nodes if n.get("resource-id", "").endswith(":id/" + rid)), None)


def seed_servers():
    """Two saved servers, as the app writes them (never a password)."""
    xml = ("<?xml version='1.0' encoding='utf-8' standalone='yes' ?><map>"
           "<string name=\"servers\">[{&quot;address&quot;:&quot;https://192.0.2.20:8006&quot;,&quot;user&quot;:&quot;admin&quot;,&quot;remember&quot;:false},"
           "{&quot;address&quot;:&quot;https://nas.example.net&quot;,&quot;user&quot;:&quot;ron&quot;,&quot;remember&quot;:false}]</string></map>")
    p = subprocess.run([ADB, "shell", "run-as", PKG, "sh", "-c", "'mkdir -p shared_prefs && cat > shared_prefs/horcrux.xml'"], input=xml.encode(), capture_output=True)
    back = adb("shell", "run-as", PKG, "cat", "shared_prefs/horcrux.xml")
    print(f"note - seeded saved servers: rc={p.returncode} err={p.stderr.decode()[:120]!r} file={len(back)} bytes", flush=True)
    return p.returncode == 0


def launch(clear=True):
    adb("shell", "am", "force-stop", PKG)
    if clear:
        adb("shell", "pm", "clear", PKG)
        seed_servers()
    for attempt in (1, 2, 3):      # a big software-rendered display can make the first start slow
        try:
            adb("shell", "am", "start", "-W", "-n", f"{PKG}/.MainActivity", timeout=150)
            break
        except subprocess.TimeoutExpired:
            print(f"note - am start timed out (attempt {attempt})", flush=True)
    time.sleep(2)


def display(size, density, night, font=1.0):
    adb("shell", "wm", "size", size if size else "reset")
    adb("shell", "wm", "density", str(density) if density else "reset")
    adb("shell", "cmd", "uimode", "night", "yes" if night else "no")
    adb("shell", "settings", "put", "system", "font_scale", str(font))
    adb("shell", "settings", "put", "system", "accelerometer_rotation", "0")
    adb("shell", "settings", "put", "system", "user_rotation", "0")
    time.sleep(3)


def density_of():
    m = re.findall(r"(\d+)", adb("shell", "wm", "density"))
    return int(m[-1]) / 160 if m else 2.625


def pixel(path, x, y):
    try:
        from PIL import Image
        return Image.open(path).convert("RGB").getpixel((x, y))
    except Exception:
        return None


def a11y_checks(label, nodes, dens):
    bad, small = [], []
    # a field scrolled partly under the bottom bar reports its clipped bounds: not a small target
    bar = [x for x in nodes if x.get("resource-id", "").endswith(":id/connect")]
    bar_top = bar[0]["b"][1] - 20 * dens if bar else None
    for n in nodes:
        if n.get("package") != PKG:
            continue
        if n.get("clickable") == "true" or (n.get("class", "").endswith("EditText")):
            name = (n.get("text") or n.get("content-desc") or "").strip()
            if not name:
                bad.append(n.get("class"))
            w, h = n["b"][2] - n["b"][0], n["b"][3] - n["b"][1]
            clipped = bar_top is not None and n["b"][1] < bar_top <= n["b"][3] + 4
            if n.get("clickable") == "true" and not clipped and (h < 47 * dens or w < 47 * dens):
                small.append((n.get("text") or n.get("content-desc"), round(w / dens), round(h / dens)))
    check(not bad, f"{label}: every tappable thing has a name for TalkBack ({bad})")
    check(not small, f"{label}: every tappable thing is at least 48 dp ({small})")


CONFIGS = [
    ("phone-small", "720x1280", 320, 1.0, False),
    ("phone", None, None, 1.0, False),
    ("phone-dark", None, None, 1.0, True),
    ("phone-small-bigtext", "720x1280", 320, 2.0, True),
    ("fold-unfolded", "2208x1840", 400, 1.0, True),
    ("fold-unfolded-light", "2208x1840", 400, 1.0, False),
    ("tablet-portrait", "1600x2560", 320, 1.0, False),
    ("tablet-landscape", "2560x1600", 320, 1.0, True),
]
for name, size, dens, font, night in CONFIGS[: int(os.environ.get("HXA_MAXCFG", "99"))]:
    display(size, dens, night, font)
    launch()
    nodes = settle("connect")
    s = shot(f"si-{name}")
    d = density_of()
    cb = by_id(nodes, "connect")
    if cb is None:
        open(f"{OUT}/logcat-{name}.txt", "w").write(adb("logcat", "-d", timeout=120))
    check(cb is not None, f"{name}: the Sign in button is on screen")
    if cb:
        # not grey: the button is the accent colour (gold), distinct from the grey of a switched-off one
        px = pixel(s, cb["b"][0] + 12, cb["cy"])
        check(px is None or (px[0] - px[2] > 60), f"{name}: the Sign in button is the accent colour, not grey (pixel {px})")
        check(cb["b"][3] <= int(adb("shell", "wm", "size").split()[-1].split("x")[1]) + 1, f"{name}: the Sign in button is inside the screen")
    saved = [n for n in nodes if "Tap to fill in" in n.get("content-desc", "")]
    check(len(saved) == 2, f"{name}: the two saved servers are listed ({len(saved)})")
    node_f = by_id(nodes, "node")
    wide = (node_f is not None and saved and node_f["b"][0] > saved[0]["b"][2] - 5) if saved else None
    if "fold" in name or "landscape" in name:
        check(bool(wide), f"{name}: wide screen: saved servers beside the form (two panes)")
    elif "phone" in name:
        check(not wide, f"{name}: phone: one column")
    a11y_checks(name, nodes, d)

# keyboard behaviour on the phone
display(None, None, True)
launch()
nodes = settle("connect")
n = by_id(nodes, "node")
def dbg(tag):
    print("debug", tag, [(x.get("resource-id", "").split("/")[-1], x.get("text")) for x in dump() if x.get("focused") == "true" and x.get("package") == PKG], "node box", n["b"], flush=True)
dbg("before tap")
adb("shell", "input", "tap", str(n["cx"]), str(n["cy"]))
time.sleep(1)
dbg("after tap")
adb("shell", "input", "text", "192.0.2.1")
dbg("after text")
adb("shell", "input", "keyevent", "66")      # Next -> username
time.sleep(1)
nodes = dump()
foc = [x for x in nodes if x.get("focused") == "true" and x.get("package") == PKG]
check(bool(foc) and foc[0].get("resource-id", "").endswith(":id/user"), f"Next on the keyboard goes to the username field (focused: {foc and foc[0].get('resource-id')})")
adb("shell", "input", "text", "admin")
adb("shell", "input", "keyevent", "66")      # Next -> password
time.sleep(1)
foc = [x for x in dump() if x.get("focused") == "true" and x.get("package") == PKG]
check(bool(foc) and foc[0].get("resource-id", "").endswith(":id/password"), f"Next again goes to the password field (focused: {foc and foc[0].get('resource-id')})")
nodes = dump()
kb = [x for x in nodes if x.get("package", "") != PKG and x.get("package", "") not in ("android", "com.android.systemui") and x["b"][1] > 600]
kb_top = min((x["b"][1] for x in kb), default=None)
cb = by_id(nodes, "connect")
check(cb is not None and (kb_top is None or cb["b"][3] <= kb_top + 2),
      f"the Sign in button stays visible above the keyboard (button bottom {cb and cb['b'][3]}, keyboard top {kb_top})")
shot("si-keyboard-open")
adb("shell", "input", "text", "pw1")
adb("shell", "input", "keyevent", "66")      # Done -> signs in
time.sleep(2)
st = next((x for x in dump() if x.get("resource-id", "").endswith(":id/status")), None)
check(st is not None and st.get("text", "") != "", f"Done on the keyboard signs in (status says: {st and st.get('text')!r})")
# the unreachable server is said in plain words
end = time.time() + 120
msg = ""
while time.time() < end:
    st = next((x for x in settle() if x.get("resource-id", "").endswith(":id/status")), None)
    msg = (st or {}).get("text", "")
    if msg.startswith("Can't reach") or msg.startswith("Can’t reach"):
        break
    time.sleep(3)
check("reach" in msg and "network" in msg and "http" not in msg.lower() and "error sending" not in msg,
      f"the failure is said in plain words ({msg!r})")
adb("emu", "screenrecord", "screenshot", f"{OUT}/si-error.png")   # the password is typed: FLAG_SECURE blocks adb screencap
display(None, None, False)
print("RESULT", "PASS" if not FAILS else f"FAIL {len(FAILS)}", flush=True)
sys.exit(1 if FAILS else 0)
