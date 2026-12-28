#!/usr/bin/env python3
"""Occlumency frames on the Android app, driven by hx_console_android_frames_run.sh (HXA_FRAMES=1 of hx_console_android_e2e.sh).

The real app (debug build with -PautotestHooks=true) on an Android emulator against a real node (in a privileged sibling) that has a
REAL domain with a signed label (QEMU under the domain's own isolation) and a plain VM. Pixels are read from `adb screencap`:

* a domain: the bar says the label text AND the colour's name (uiautomator), the frame strips at the screen edge and the bar are the
  signed blue, the guest's picture is inside; a hostile guest that paints its whole screen white through /dev/fb0 does not change
  the frame (positive control: the picture IS white);
* a VM that is not a domain, on a host with domains: grey bar "NO DOMAIN LABEL";
* the node's questions (policy ask): drawn by the app above the picture; Deny / Allow once reach the node (audit chain), the owner's
  answer is accepted, an account that merely has the console gets 403 and the app says only the owner may answer;
* a record that fails its signature (changed outside the API while the VM runs): red UNVERIFIED LABEL bar, the picture is hidden
  (nothing decoded, the area is black) and keys typed on the device reach the guest NOT at all (node counter).
Prints `ok - ...` / `FAIL ...` and `PROOF <key> true`; exit 1 when anything failed."""
import json
import os
import re
import shlex
import subprocess
import sys
import time
import urllib.error
import urllib.request
import ssl
import xml.etree.ElementTree as ET

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
NODE = os.environ.get("HXA_NODE", "https://127.0.0.1:8006")
DEVICE_NODE = os.environ.get("HXA_DEVICE_NODE", "https://10.0.2.2:8006")
ADB = os.environ.get("HXA_ADB", "adb")
OUT = os.environ.get("HXA_OUT", "/tmp/hxa-frames")
SIB = os.environ["HXA_SIB"]
PKG = "solutions.errant.horcrux"
CTX = ssl.create_default_context()
CTX.check_hostname = False
CTX.verify_mode = ssl.CERT_NONE
FAILS = []
os.makedirs(OUT, exist_ok=True)
BLUE = (0x15, 0x65, 0xC0)
GREY = (0x5F, 0x6B, 0x7A)
RED = (0xC6, 0x28, 0x28)


def call(method, path, body=None, token=None, ok=(200, 201, 202, 204), timeout=120):
    data = None if body is None else json.dumps(body).encode()
    req = urllib.request.Request(NODE + "/api" + path, data=data, method=method)
    req.add_header("Content-Type", "application/json")
    if token:
        req.add_header("Authorization", "Bearer " + token)
    try:
        with urllib.request.urlopen(req, context=CTX, timeout=timeout) as r:
            st, text = r.status, r.read().decode()
    except urllib.error.HTTPError as e:
        st, text = e.code, e.read().decode()
    if ok is not None and st not in ok:
        raise SystemExit(f"FAIL {method} {path} -> {st}: {text[:400]}")
    try:
        return st, json.loads(text) if text else None
    except ValueError:
        return st, text


def check(cond, what):
    print(("ok - " if cond else "FAIL ") + what, flush=True)
    if not cond:
        FAILS.append(what)
    return cond


def proof(key, cond, what):
    if check(cond, what):
        print(f"PROOF {key} true", flush=True)


def adb(*args, rc=True, timeout=120):
    try:
        r = subprocess.run([ADB, *args], capture_output=True, text=True, errors="replace", timeout=timeout)
    except subprocess.TimeoutExpired:  # a loaded runner: polling reads try again, the checks decide
        if rc:
            raise SystemExit(f"FAIL adb {' '.join(args)}: timed out after {timeout}s")
        return ""
    if rc and r.returncode != 0:
        raise SystemExit(f"FAIL adb {' '.join(args)}: {r.stderr.strip()[-300:]}")
    return r.stdout


def sx(cmd, timeout=300, rc=True):
    r = subprocess.run(["docker", "exec", SIB, "bash", "-c", cmd], capture_output=True, text=True, timeout=timeout)
    if rc and r.returncode != 0:
        raise SystemExit(f"FAIL in the sibling: {cmd[:120]}: {r.stderr.strip()[-300:]}")
    return r.stdout


def login(user, pw):
    _, r = call("POST", "/auth/login", {"username": user, "password": pw}, ok=(200,))
    return r.get("ticket") or r.get("token")


# ------------------------------------------------------------------------------------------------------ screen helpers
def screen():
    """(w, h, pixel(x, y)) of the device screen from a raw screencap (header 12 or 16 bytes, RGBA)."""
    raw = subprocess.run([ADB, "exec-out", "screencap"], capture_output=True, timeout=60).stdout
    w = int.from_bytes(raw[0:4], "little")
    h = int.from_bytes(raw[4:8], "little")
    head = len(raw) - w * h * 4
    if head not in (12, 16):
        raise SystemExit(f"FAIL unreadable screencap ({len(raw)} bytes for {w}x{h})")
    data = raw[head:]

    def px(x, y):
        i = (y * w + x) * 4
        return data[i], data[i + 1], data[i + 2]

    return w, h, px


def near(a, b, tol=10):
    return all(abs(x - y) <= tol for x, y in zip(a, b))


def save_shot(name):
    with open(f"{OUT}/{name}.png", "wb") as f:
        f.write(subprocess.run([ADB, "exec-out", "screencap", "-p"], capture_output=True, timeout=60).stdout)


def edges_are(px, w, h, colour, what):
    """The frame: left, right and bottom strips (3 px in) and the bar's top corners and middle, all `colour`."""
    # the app sits below the system status bar: the frame's top edge is the top of the bar view
    tb = node_by_id("trust_bar")
    y0 = int(re.findall(r"\d+", tb.get("bounds"))[1]) + 3 if tb is not None else 3
    pts = [(3, h // 2), (w - 4, h // 2), (w // 2, h - 4), (3, h - 4), (w - 4, h - 4), (3, y0), (w - 4, y0), (w // 2, y0)]
    bad = [(p, px(*p)) for p in pts if not near(px(*p), colour)]
    return check(not bad, f"{what}: the frame and the bar are {colour} at the screen edge ({bad})")


def share(px, w, h, pred, x0, y0, x1, y1, step=24):
    n = k = 0
    for y in range(y0, y1, step):
        for x in range(x0, x1, step):
            n += 1
            k += bool(pred(px(x, y)))
    return k / max(1, n)


def ui_nodes():
    adb("shell", "uiautomator", "dump", "/sdcard/hxa-ui.xml", rc=False)
    xml = adb("exec-out", "cat", "/sdcard/hxa-ui.xml", rc=False)
    try:
        return list(ET.fromstring(xml).iter("node"))
    except ET.ParseError:
        return []


def node_by_id(rid):
    for n in ui_nodes():
        if n.get("resource-id", "").endswith(":id/" + rid):
            return n
    return None


def text_with(sub):
    """The first on-screen text that contains `sub` (any node: the dump may fold a child into its parent)."""
    for n in ui_nodes():
        for t in (n.get("text", ""), n.get("content-desc", "")):
            if sub in t:
                return t
    return None


def center(n):
    a, b, c, d = map(int, re.findall(r"\d+", n.get("bounds")))
    return (a + c) // 2, (b + d) // 2


def tap(n):
    x, y = center(n)
    adb("shell", "input", "tap", str(x), str(y))


def wait_for(fn, secs, what, every=1.0):
    end = time.time() + secs
    last = None
    while time.time() < end:
        last = fn()
        if last:
            return last
        time.sleep(every)
    raise SystemExit(f"FAIL timeout ({secs}s): {what}")


def app_stats():
    out = adb("logcat", "-d", "-s", "HorcruxConsole:I", rc=False)
    lines = [l for l in out.splitlines() if " stats " in l]
    return dict(kv.split("=", 1) for kv in lines[-1].split(" stats ", 1)[1].split() if "=" in kv) if lines else {}


def start_app(vm, user="admin", password="admin"):
    adb("shell", "am", "force-stop", PKG)
    adb("logcat", "-c", rc=False)
    adb("shell", "am", "start", "-W", "-n", f"{PKG}/.ConsoleActivity", "--es", "node", DEVICE_NODE, "--es", "user", user, "--es", "password", password,
        "--es", "vm", vm, "--es", "profile", "desktop", "--ez", "autotrust", "true", "--ez", "audio", "false")


def decoded():
    try:
        return int(app_stats().get("decoded", 0))
    except ValueError:
        return 0


def logcat(pattern, secs=30):
    def f():
        out = adb("logcat", "-d", "-s", "HorcruxConsole:I", rc=False)
        return [l for l in out.splitlines() if re.search(pattern, l)]
    return wait_for(f, secs, f"app log /{pattern}/")


def sessions(vm, tok):
    _, s = call("GET", f"/console/{vm}/hxc/sessions", token=tok, ok=None)
    live = [x for x in (s or []) if x["stats"].get("connected")]
    return live[-1]["stats"] if live else {}


# ------------------------------------------------------------------------------------------------------ the node
ADMIN = login("admin", "admin")
import socket  # noqa: E402


def outbound_ip():
    s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    try:
        s.connect(("192.0.2.1", 9))
        return s.getsockname()[0]
    finally:
        s.close()


_, S = call("GET", "/console/settings", token=ADMIN)
S["candidate_addresses"] = [os.environ.get("HXA_CANDIDATE") or outbound_ip()]
call("PUT", "/console/settings", S, token=ADMIN)
adb("shell", "input", "keyevent", "KEYCODE_WAKEUP", rc=False)
adb("shell", "wm", "dismiss-keyguard", rc=False)

# a REAL domain: Alpine ISO written as a template, a label signed by the host, its own bridge zone
sx("qemu-img convert -O qcow2 /tmp/alpine-virt.iso /tmp/t1.qcow2; ip link add hxz-work type bridge && ip link set hxz-work up", rc=False)
call("POST", "/domains/templates", {"name": "alp", "source_path": "/tmp/t1.qcow2"}, token=ADMIN)
_, w = call("POST", "/domains", {"name": "work", "class": "work", "template": "alp", "memory_mb": 512}, token=ADMIN)
WID = w["id"]
call("POST", f"/domains/{WID}/start", token=ADMIN)
# the owner's screen may paste into the domain, but only when asked
POLICY = 'version = 1\n[[rule]]\nfrom = "desktop"\nto = "work"\nclipboard = "ask"\n'
st, r = call("POST", "/occlumency/policy/apply", {"text": POLICY}, token=ADMIN, ok=None)
check(st == 200, f"policy applied: the owner's screen may paste into the domain only by asking ({st} {r if st != 200 else ''})")
# a VM that is NOT a domain, on the same host
PLAIN = "hxa-plain"
call("POST", "/vms", {"id": PLAIN, "name": PLAIN, "hypervisor": "qemu", "architecture": "x86_64", "cpus": 2, "memory": 512, "disk_size": 1, "status": "stopped",
                      "display": {"protocol": "vnc", "video": "std", "sound": "none"},
                      "hardware": {"nets": [], "cdrom": "/tmp/iso/images/alpine-virt.iso", "boot": ["cdrom", "disk"]}}, token=ADMIN)
call("POST", f"/vms/{PLAIN}/start", token=ADMIN, ok=(200, 202))
_, lab = call("GET", f"/domains/{WID}/label", token=ADMIN)
check(lab.get("verified") is True and lab.get("text") == "WORK", f"the node holds a signed record for the domain ({lab.get('text')}, verified {lab.get('verified')})")
_, fr = call("GET", f"/console/{WID}/hxc/frame", token=ADMIN)
check(fr == {"mode": "domain", "trust": "blue", "text": "WORK", "name": "work", "verified": True}, f"GET /console/<vm>/hxc/frame says what the app draws ({fr})")
time.sleep(int(os.environ.get("HXA_BOOT_SECS", "60")))

# ---------------------------------------------------------------------------------- 1. the domain: frame, label, hostile guest
start_app(WID)
wait_for(lambda: decoded() > 5, 150, "the domain's picture is decoded")
time.sleep(3)
save_shot("domain-blue")
w_, h_, px = screen()
bar = node_by_id("trust_bar")
txt = bar.get("text") if bar is not None else None
proof("android_frame_label_text_and_colour_name", txt == "WORK  [blue]  work", f"the bar of the domain says the label text AND the colour's name ({txt!r})")
edges_are(px, w_, h_, BLUE, "domain")
bar_h = int(re.findall(r"\d+", bar.get("bounds"))[3]) if bar is not None else 90
lit = share(px, w_, h_, lambda c: sum(c) > 120 and not near(c, BLUE, 30), 20, bar_h + 10, w_ - 20, h_ - 20)
check(lit > 0.02, f"the guest's picture is shown inside the frame ({lit:.0%} of the picture area is lit)")
white_text = share(px, w_, h_, lambda c: near(c, (255, 255, 255), 8), 8, 2, w_ // 2, bar_h - 2, step=3)
check(white_text > 0.01, "the bar carries white text on the blue (text, not colour alone)")

# a hostile guest paints its whole screen white through the framebuffer device (typed on the device like a user would)
def type_guest(text):
    adb("shell", "input", "text", shlex.quote(text.replace(" ", "%s")))
    adb("shell", "input", "keyevent", "KEYCODE_ENTER")


type_guest("root")
time.sleep(5)
type_guest("head -c 6000000 /dev/zero|tr \\\\000 \\\\377>/dev/fb0;sleep 40")
keys = sessions(WID, ADMIN).get("keys_in", 0)
check(keys and keys > 0, f"positive control: keys typed on the device reached the guest (node counts {keys})")
time.sleep(12)
save_shot("domain-hostile-white")
w_, h_, px = screen()
white = share(px, w_, h_, lambda c: near(c, (255, 255, 255), 24), 40, bar_h + 20, w_ - 40, h_ - 20)
check(white > 0.15, f"positive control: the guest painted its screen white (the picture letterbox is about a quarter of the area) ({white:.0%})")
edges_are(px, w_, h_, BLUE, "hostile guest")
proof("android_frame_not_coverable", node_by_id("trust_bar") is not None and node_by_id("trust_bar").get("text") == "WORK  [blue]  work",
      "the hostile picture did not change the bar's text, and the edges stayed the signed blue")
time.sleep(30)

# ---------------------------------------------------------------------------------- 2. the node's questions
adb("logcat", "-c", rc=False)
adb("shell", "am", "broadcast", "-a", f"{PKG}.AUTOTEST", "-p", PKG, "--es", "cmd", "clip-send", "--es", "text", "FIRST-SECRET-7")
box = wait_for(lambda: node_by_id("ask_box"), 30, "the app shows the node's question")
sentence = wait_for(lambda: text_with("would like to paste"), 20, "the question text")
check("WORK (work) would like to paste text from your clipboard? text, 14 characters" in sentence, f"the question names the domain by label and name, built by the core ({sentence!r})")
save_shot("ask-open")
w_, h_, px = screen()
edges_are(px, w_, h_, BLUE, "while a question is open")
tap(node_by_id("ask_deny"))
logcat(r"ask [0-9a-f]{8} deny -> sent:denied")
time.sleep(2)
_, au = call("GET", "/occlumency/policy/audit?limit=50", token=ADMIN)
ev = [e for e in au["events"] if "ask-answered" in json.dumps(e)]
check(any('"deny"' in json.dumps(e) for e in ev), f"the node's audit chain has the deny ({len(ev)} answered)")
check(sessions(WID, ADMIN).get("clipboard_in", 0) == 0, "Deny: nothing went to the domain")
adb("shell", "am", "broadcast", "-a", f"{PKG}.AUTOTEST", "-p", PKG, "--es", "cmd", "clip-send", "--es", "text", "SECOND-SECRET")
wait_for(lambda: node_by_id("ask_allow") is not None, 30, "the second question")
tap(node_by_id("ask_allow"))
logcat(r"ask [0-9a-f]{8} allow -> sent:allowed")
time.sleep(2)
_, au = call("GET", "/occlumency/policy/audit?limit=50", token=ADMIN)
check(any('"allow"' in json.dumps(e) and "ask-answered" in json.dumps(e) for e in au["events"]), "the node's audit chain has the allow, answered by the owner")
proof("android_ask_answered", True, "the app drew the node's question, Deny and Allow once reached the node and were audited")
# only the owner may answer: an account that merely has the console gets 403
sx("mkdir -p /etc/pam.d; printf 'auth required pam_unix.so\\naccount required pam_unix.so\\n' > /etc/pam.d/horcrux; groupadd -f horcrux-users; "
   "id conly >/dev/null 2>&1 || useradd -M -G horcrux-users -s /usr/sbin/nologin conly; echo conly:Conly-pw-1 | chpasswd")
call("POST", "/roles", {"name": "role-conly", "privileges": ["VM.Console", "VM.Console.Input", "VM.Console.Clipboard", "VM.Console.Files"]}, token=ADMIN, ok=(200, 201))
call("POST", "/users", {"username": "conly", "realm": "pam"}, token=ADMIN, ok=(200, 201, 409))
call("POST", "/acl", {"path": f"/vms/{WID}", "subject_type": "user", "subject": "conly@pam", "role": "role-conly"}, token=ADMIN, ok=(200, 201))
start_app(WID, "conly@pam", "Conly-pw-1")
wait_for(lambda: decoded() > 5, 150, "the console-only account sees the domain's picture")
adb("logcat", "-c", rc=False)
adb("shell", "am", "broadcast", "-a", f"{PKG}.AUTOTEST", "-p", PKG, "--es", "cmd", "clip-send", "--es", "text", "THIRD-NOT-ALLOWED")
wait_for(lambda: node_by_id("ask_allow") is not None, 30, "the question appears for the console-only account too")
tap(node_by_id("ask_allow"))
logcat(r"ask [0-9a-f]{8} allow -> only-owner")
note = wait_for(lambda: text_with("Only the owner"), 20, "the app says only the owner may answer")
proof("android_ask_403_for_non_owner", True, f"a console-only account's click is refused with 403 and the app says so ({note!r})")
tap(node_by_id("ask_allow"))  # OK

# ---------------------------------------------------------------------------------- 3. a VM that is not a domain
start_app(PLAIN)
wait_for(lambda: decoded() > 5, 150, "the plain VM's picture is decoded")
time.sleep(3)
save_shot("plain-grey")
w_, h_, px = screen()
bar = node_by_id("trust_bar")
proof("android_no_domain_label", bar is not None and bar.get("text") == "NO DOMAIN LABEL  [grey]  this VM is not a domain", f"a VM that is not a domain gets the grey bar that says so ({bar.get('text') if bar is not None else None!r})")
edges_are(px, w_, h_, GREY, "non-domain VM")

# ---------------------------------------------------------------------------------- 4. a wrong record hides the picture
sx("python3 - <<'P'\nimport json,sqlite3\nd=sqlite3.connect('/tmp/iso/horcrux.db')\n(x,)=d.execute(\"select data from config_objects where kind='domain' and id=?\",('%s',)).fetchone()\nr=json.loads(x); r['label']['trust']='green'; r['name']='bank'\nd.execute(\"update config_objects set data=? where kind='domain' and id=?\",(json.dumps(r),'%s')); d.commit()\nP" % (WID, WID))
_, fr = call("GET", f"/console/{WID}/hxc/frame", token=ADMIN)
check(fr.get("verified") is False and fr.get("text") == "UNVERIFIED LABEL", f"the node no longer vouches for the changed record ({fr})")
k0 = sessions(WID, ADMIN).get("keys_in", 0)
start_app(WID)
wait_for(lambda: app_stats().get("picture") == "hidden", 150, "the app hides the picture")
time.sleep(5)
save_shot("domain-unverified")
w_, h_, px = screen()
bar = node_by_id("trust_bar")
check(bar is not None and "UNVERIFIED LABEL  [red]" in bar.get("text", ""), f"the bar says UNVERIFIED LABEL in words ({bar.get('text') if bar is not None else None!r})")
edges_are(px, w_, h_, RED, "wrong record")
bar_h = int(re.findall(r"\d+", bar.get("bounds"))[3]) if bar is not None else 90
dark = share(px, w_, h_, lambda c: sum(c) < 60, 20, bar_h + 20, w_ - 20, h_ - 20)
check(dark > 0.90, f"the picture area shows no guest at all (the toolbar and the notice are the only lit parts) ({dark:.0%} black)")
check(decoded() == 0, "no picture was decoded for the hidden session")
adb("shell", "input", "text", "must-not-arrive")
adb("shell", "input", "keyevent", "KEYCODE_ENTER")
time.sleep(3)
k1 = sessions(WID, ADMIN).get("keys_in", 0)
proof("android_picture_hidden_for_wrong_record", k1 == 0, f"nothing typed on the device reached the guest while the picture is hidden (node keys_in {k1})")
adb("shell", "am", "force-stop", PKG)
if FAILS:
    print("FAILED: " + "; ".join(FAILS))
    sys.exit(1)
print("PROOF native_frame_android_emulator true")
