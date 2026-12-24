#!/usr/bin/env python3
"""Horcrux Console Android: the password field must be masked (real screen, not the code).

Needs one booted device/emulator on adb and the app installed (release or debug build).
No node is needed: the check types into the sign-in screen only.

Why the node e2e (hx_console_android_e2e.py) missed 0.1.3 showing the password in clear text:
it typed the password with `input text` and only asked "did the login work?". It never read what
the password field DISPLAYS, never looked at a screenshot of it, and the field's input type was
still "password" (only the transformation method had been replaced by setSingleLine), so every
functional check stayed green. This script reads the view's displayed text (uiautomator exposes
the transformed text: bullets when masked), compares the field's pixels masked vs shown, checks
FLAG_SECURE, the saved state, and does all of it again after a rotation.

  HXA_ADB=adb HXA_OUT=/tmp/hxa-mask python3 hx_console_android_mask_e2e.py
Exit 0 = all checks passed. Screenshots land in HXA_OUT (mask-*.png).
"""
import os, re, subprocess, sys, time

ADB = os.environ.get("HXA_ADB", "adb")
OUT = os.environ.get("HXA_OUT", "/tmp/hxa-mask")
PKG = "solutions.errant.horcrux"
SECRET = "Zq7-hunter2-Kp!"          # distinctive: any letter of it on screen in clear is a failure
FAILS = []
os.makedirs(OUT, exist_ok=True)


def check(cond, what):
    print(("ok - " if cond else "FAIL ") + what, flush=True)
    if not cond:
        FAILS.append(what)


def adb(*a, timeout=60):
    return subprocess.run([ADB, *a], capture_output=True, text=True, timeout=timeout).stdout


def screencap():
    return subprocess.run([ADB, "exec-out", "screencap", "-p"], capture_output=True, timeout=30).stdout


def shot(name):
    with open(f"{OUT}/{name}.png", "wb") as f:
        f.write(screencap())


def raw_crop(n):
    raw = subprocess.run([ADB, "exec-out", "screencap"], capture_output=True, timeout=30).stdout
    w, h = int.from_bytes(raw[0:4], "little"), int.from_bytes(raw[4:8], "little")
    px = raw[len(raw) - w * h * 4:]
    x0, y0, x1, y1 = max(n["b"][0], 0), max(n["b"][1], 0), min(n["b"][2], w), min(n["b"][3], h)
    return b"".join(px[(y * w + x0) * 4:(y * w + x1) * 4] for y in range(y0, y1))


def dump():
    adb("shell", "uiautomator", "dump", "/sdcard/hxa-mask.xml")
    xml = adb("exec-out", "cat", "/sdcard/hxa-mask.xml")
    nodes = []
    for m in re.finditer(r"<node [^>]*>", xml):
        a = dict(re.findall(r'([\w-]+)="([^"]*)"', m.group(0)))
        b = [int(x) for x in re.findall(r"-?\d+", a.get("bounds", ""))]
        if len(b) == 4:
            a["b"] = b
            a["cx"], a["cy"] = (b[0] + b[2]) // 2, (b[1] + b[3]) // 2
            nodes.append(a)
    return nodes


def find(rid, timeout=30):
    end = time.time() + timeout
    while time.time() < end:
        nodes = dump()
        # a slow CI emulator may show "System UI isn't responding": wait on it, it is not the app
        dlg = [n for n in nodes if n.get("text") == "Wait" and n.get("package") == "android"]
        if dlg:
            tap(dlg[0])
            time.sleep(1)
            continue
        for n in nodes:
            if n.get("resource-id", "").endswith(":id/" + rid):
                return n
        time.sleep(1)
    return None


def tap(n):
    adb("shell", "input", "tap", str(n["cx"]), str(n["cy"]))


def rotate(n):
    """Lock the display rotation to n (0 portrait, 1 landscape) and return the rotation the UI reports."""
    adb("shell", "settings", "put", "system", "accelerometer_rotation", "0")
    adb("shell", "settings", "put", "system", "user_rotation", str(n))
    adb("shell", "cmd", "window", "user-rotation", "lock", str(n))
    time.sleep(3)
    xml = adb("shell", "uiautomator", "dump", "--compressed", "/sdcard/hxa-rot.xml") and adb("exec-out", "cat", "/sdcard/hxa-rot.xml")
    m = re.search(r'<hierarchy rotation="(\d)"', xml)
    return int(m.group(1)) if m else None


def secure_flag():
    """FLAG_SECURE (0x2000) in the app window's layout flags (hex or, on newer Android, symbolic)."""
    out = adb("shell", "dumpsys", "window", "windows")
    for blk in out.split("Window #")[1:]:
        if f"{PKG}/{PKG}.MainActivity" in blk.split("\n", 1)[0]:
            m = re.search(r"\bfl=(?:0x)?([0-9a-f]{4,})\b", blk)
            if m:
                return bool(int(m.group(1), 16) & 0x2000)
            m = re.search(r"\bfl=([^=\n]*)", blk)
            if m:
                return bool(re.search(r"\bSECURE\b", m.group(1)))
    return None


def emu_shot(name):
    """A screenshot taken by the emulator itself (adb screencap returns nothing for a FLAG_SECURE window,
    which is the point of the flag; the emulator's own framebuffer capture still shows what is displayed)."""
    path = f"{OUT}/{name}.png"
    adb("emu", "screenrecord", "screenshot", path)
    time.sleep(1)
    return path if os.path.exists(path) and os.path.getsize(path) > 1000 else None


def crop_diff(a_path, b_path, n):
    """Mean absolute pixel difference of the field's rectangle between two screenshots (None: no PIL)."""
    try:
        from PIL import Image, ImageChops
    except ImportError:
        return None
    box = tuple(n["b"])
    ia, ib = Image.open(a_path).convert("L").crop(box), Image.open(b_path).convert("L").crop(box)
    d = ImageChops.difference(ia, ib)
    return sum(d.getdata()) / max(1, ia.width * ia.height)


def masked_text(t):
    return t != "" and SECRET not in t and not any(c.isalnum() for c in t)


adb("shell", "settings", "put", "system", "accelerometer_rotation", "0")
adb("shell", "settings", "put", "system", "user_rotation", "0")
adb("shell", "am", "force-stop", PKG)
adb("shell", "pm", "clear", PKG)
adb("shell", "am", "start", "-W", "-n", f"{PKG}/.MainActivity")
pw = find("password")
check(pw is not None, "the sign-in screen has a password field")
if pw is None:
    shot("mask-FAIL-no-field")
    open(f"{OUT}/ui.xml", "w").write(adb("exec-out", "cat", "/sdcard/hxa-mask.xml"))
    open(f"{OUT}/logcat.txt", "w").write(adb("logcat", "-d", timeout=120))
    sys.exit("FAIL no password field (screenshot, ui.xml and logcat saved)")
check(secure_flag() in (False, None) and len(screencap()) > 1000, "FLAG_SECURE is NOT set while the password field is empty (adb screencap works)")
shot("mask-0-empty")
tap(pw)
time.sleep(1)
adb("shell", "input", "text", SECRET.replace("!", r"\!"))
time.sleep(1)

pw = find("password")
shown = pw.get("text", "")
check(masked_text(shown), f"the field's displayed text is only bullets ({len(shown)} characters shown for {len(SECRET)} typed)")
p_masked = emu_shot("mask-1-masked")
secure = secure_flag()
check(secure is True or (secure is None and screencap() == b""),
      f"FLAG_SECURE is set while a password is in the field (flag {secure}; adb screencap of the window returns {len(screencap())} bytes)")
IS_EMU = "emulator" in adb("get-serialno")
check(p_masked is not None or not IS_EMU, "the emulator's own screenshot of the masked field was taken (a real phone has none: its adb screencap is blank by design)")

btn = find("show_password")
check(btn is not None, "there is a Show button next to the field")
tap(btn)
time.sleep(1)
pw2 = find("password")
p_shown = emu_shot("mask-2-shown")
d_shown = crop_diff(p_masked, p_shown, pw) if p_masked and p_shown else None
check(pw2.get("text") == SECRET and (d_shown is None or d_shown > 3),
      f"Show reveals the password on purpose (text equals what was typed; field pixels change by {d_shown})")
tap(find("show_password"))
time.sleep(1)
pw3 = find("password")
p_hidden = emu_shot("mask-3-hidden-again")
d_hidden = crop_diff(p_masked, p_hidden, pw) if p_masked and p_hidden else None
check(masked_text(pw3.get("text", "")) and (d_hidden is None or d_shown is None or d_hidden < d_shown / 2),
      f"Hide masks it again (displayed text bullets; field pixels differ {d_hidden} from the masked ones, {d_shown} when shown)")

# rotation (the activity keeps its views; text stays and must stay masked)
rot = rotate(1)
check(rot == 1, f"the device really is in landscape now (rotation {rot})")
pl = find("password")
check(pl is not None and masked_text(pl.get("text", "")), "after rotating to landscape the password is still there and still masked")
emu_shot("mask-4-landscape")
# shown on purpose, rotate back: Show state must not leak into the app switcher: leave the app, come back
tap(find("show_password"))
time.sleep(1)
rot = rotate(0)
check(rot == 0, f"and back in portrait (rotation {rot})")
def go_home_and_wait_stopped():
    """HOME, then wait until the app's activity is really stopped (a slow CI emulator takes many
    seconds to deliver onStop; a fixed 2 s sleep raced it and the field was still shown)."""
    for _ in range(3):
        adb("shell", "input", "keyevent", "KEYCODE_HOME")
        end = time.time() + 20
        while time.time() < end:
            out = adb("shell", "dumpsys", "activity", "activities")
            resumed = [l for l in out.split("\n") if ("ResumedActivity" in l or "topResumedActivity" in l) and f"{PKG}/" in l]
            if not resumed:
                return True
            time.sleep(1)
    return False


stopped = go_home_and_wait_stopped()
time.sleep(2)
adb("shell", "am", "start", "-W", "-n", f"{PKG}/.MainActivity")
pb = find("password")
for _ in range(10):  # the hide runs in onStop; the dump must not be of a stale frame
    if pb is not None and masked_text(pb.get("text", "")):
        break
    time.sleep(1)
    pb = find("password")
if not (pb is not None and masked_text(pb.get("text", ""))):
    shot("mask-FAIL-after-home")
    open(f"{OUT}/ui-after-home.xml", "w").write(adb("exec-out", "cat", "/sdcard/hxa-mask.xml"))
    print(f"diagnostic: app stopped after HOME={stopped}; field text={pb and pb.get('text')!r}", flush=True)
check(pb is not None and masked_text(pb.get("text", "")), "after leaving the app while it was shown, it comes back masked")
emu_shot("mask-5-back-masked")

# saved state: the system kills the process in the background and restores it, the password must not come back
adb("shell", "input", "keyevent", "KEYCODE_HOME")
time.sleep(2)
adb("shell", "am", "kill", PKG)
time.sleep(1)
adb("shell", "am", "start", "-W", "-n", f"{PKG}/.MainActivity")
time.sleep(2)
pk = find("password")
check(pk is not None and pk.get("text", "") in ("", "Password"), f"a restarted app has an empty password field (never saved in the state; shows {pk and pk.get('text')!r})")
check(secure_flag() in (False, None) and len(screencap()) > 1000, "FLAG_SECURE is off again once the field is empty (adb screencap works)")

# logging: the secret never reaches logcat
log = adb("logcat", "-d", timeout=120)
check(SECRET not in log, "the password is not in logcat")

print("RESULT", "PASS" if not FAILS else f"FAIL {len(FAILS)}", flush=True)
sys.exit(1 if FAILS else 0)
