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


def _screencap_bytes(*args):
    """adb screencap on a starved emulator can take minutes (run 18789: 30 s timeout, the test died with a traceback).
    Wait longer and ask again; a timeout is never returned as the empty picture FLAG_SECURE gives (that would pass the check by accident)."""
    for attempt in range(3):
        try:
            return subprocess.run([ADB, "exec-out", "screencap", *args], capture_output=True, timeout=90).stdout
        except subprocess.TimeoutExpired:
            print(f"DEBUG adb screencap timed out after 90 s (attempt {attempt + 1}/3)", flush=True)
    raise SystemExit("FAIL adb screencap never answered in 3 x 90 s: the emulator is stalled, not a result of the check")


def screencap():
    return _screencap_bytes("-p")


def shot(name):
    with open(f"{OUT}/{name}.png", "wb") as f:
        f.write(screencap())


def raw_crop(n):
    raw = _screencap_bytes()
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


def find(rid, timeout=90):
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


def find_desc(desc, timeout=90):
    """A node by its content description (the eye button has no id: it is the text field's end icon)."""
    end = time.time() + timeout
    while time.time() < end:
        nodes = dump()
        dlg = [n for n in nodes if n.get("text") == "Wait" and n.get("package") == "android"]
        if dlg:
            tap(dlg[0]); time.sleep(1); continue
        for n in nodes:
            if n.get("content-desc") == desc:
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
    """How different the TEXT of the field looks between two screenshots: the amount of dark 'ink' in the
    typed-text row (eye button and outline cut off), as the relative change. Robust against a 1-2 px layout
    shift. 0 = same amount of ink (dots again), large = letters instead of dots. None: no PIL."""
    try:
        from PIL import Image
    except ImportError:
        return None
    x0, y0, x1, y1 = n["b"]
    box = (x0 + 24, y0 + (y1 - y0) // 3, x1 - 150, y1 - (y1 - y0) // 6)

    def ink(path):
        im = Image.open(path).convert("L").crop(box)
        return sum(1 for v in im.getdata() if v < 110)
    ia, ib = ink(a_path), ink(b_path)
    return round(abs(ia - ib) / max(ia, ib, 1), 3)


def settled(pred, timeout=40):
    """The password node once pred(node) holds (a slow emulator delivers the new state late); the last node otherwise."""
    end = time.time() + timeout
    n = find("password")
    while time.time() < end:
        n = find("password")
        if n is not None and pred(n.get("text", "")):
            return n
        time.sleep(2)
    return n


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
# Typing needs the keyboard connected to the password field. Run 18127 (starved CI emulator): the field,
# focused and empty, still showed its hint "Password" (8 characters, the "8 of 15" the old retry loop
# printed) after three rounds of `input text`; a healthy emulator fills it in 3 s. So: wait until the
# keyboard is shown and serves the password field, type, give slow delivery time (a partly filled field
# is waited for, never retyped), and only when NOTHING arrived tap the field again and type once more.
# A red run now prints who had input focus, the keyboard state, the app log and a screenshot.
# The assertions below are unchanged.
def ime_ready():
    d = adb("shell", "dumpsys", "input_method")
    return "mInputShown=true" in d and bool(re.search(r"mServedView=\S+\{[^\n]*app:id/password", d))


def wait_ime(limit):
    end = time.time() + limit
    while time.time() < end:
        if ime_ready():
            return True
        time.sleep(1)
    return False


def failure_evidence(tag):
    """What a red run needs to name its cause: who has input focus, the keyboard state, the app's log, a screenshot."""
    win = adb("shell", "dumpsys", "window")
    foc = [l.strip() for l in win.splitlines() if "mCurrentFocus" in l or "mFocusedApp" in l][:3]
    ims = [l.strip()[:160] for l in adb("shell", "dumpsys", "input_method").splitlines()
           if re.search(r"mInputShown|mServedView=|mCurFocusedWindow=|mIsInputViewShown", l)][:6]
    lc = [l[:200] for l in adb("logcat", "-d", "-t", "600").splitlines()
          if re.search(r"ANR|not responding|am_anr|Input dispatching|FATAL|HorcruxConsole", l)][-8:]
    print(f"DIAG {tag}: focus={foc}\nDIAG {tag}: input_method={ims}\nDIAG {tag}: log={lc}", flush=True)
    shot(f"mask-diag-{tag}")


def anr_dialog_up():
    """A "... isn't responding" dialog (run 18285: com.android.systemui, again and again on a starved emulator) takes
    the window focus: keys typed meanwhile go to the dialog, not to the field. A user taps Wait; so does the test."""
    win = adb("shell", "dumpsys", "window")
    if not any("Application Not Responding" in l for l in win.splitlines() if "mCurrentFocus" in l):
        return False
    for n in dump():
        if n.get("text") == "Wait" and n.get("package") == "android":
            tap(n)
    time.sleep(2)
    return True


def field_has_focus(limit):
    """True once no error dialog holds the focus and the keyboard is connected to the password field."""
    end = time.time() + limit
    last_tap = time.time()
    while time.time() < end:
        if anr_dialog_up():
            last_tap = 0
            continue
        if ime_ready():
            return True
        if time.time() - last_tap > 10:
            n = find("password")
            if n is not None:
                tap(n)
            last_tap = time.time()
        time.sleep(1)
    return False


def type_secret():
    """Type the secret into a field that has the focus; a partly filled field is waited for, never retyped.
    Returns (node, disturbed): disturbed when an error dialog took the focus while typing."""
    adb("shell", "input", "text", SECRET.replace("!", r"\!"))
    end = time.time() + 30
    node = pw
    while time.time() < end:
        if anr_dialog_up():
            return find("password"), True
        node = find("password")
        if len(node.get("text", "")) >= len(SECRET) and secure_flag() is not False:
            break
        time.sleep(2)
    return node, False


def clear_field():
    adb("shell", "input", "keyevent", "KEYCODE_MOVE_END")
    for _ in range(len(SECRET) + 5):
        adb("shell", "input", "keyevent", "KEYCODE_DEL")


# Time-boxed, not attempt-counted: keys are only typed while the field really holds the focus; when a dialog stole
# the focus while typing, the half-typed text is cleared and the secret typed again once the focus is back.
T0 = time.time()
deadline = time.time() + 300
while True:
    ok_focus = field_has_focus(60)
    if not ok_focus:
        print("DEBUG the keyboard is not connected to the password field after 60 s", flush=True)
        failure_evidence("no-focus")
    pw, disturbed = type_secret()
    if not disturbed and (len(pw.get("text", "")) >= len(SECRET) or time.time() > deadline):
        break
    if disturbed:
        print("DEBUG an error dialog took the focus while typing: back on the field, clearing it, typing again", flush=True)
        field_has_focus(60)
        clear_field()
    elif pw.get("text", "") in ("", "Password"):
        print("DEBUG nothing arrived in the field (text is its hint)", flush=True)
        failure_evidence("nothing-arrived")
    else:
        # run 18723: 1 of 15 characters after the full 30 s, focus and keyboard fine, an ANR of another process in the
        # system log: the input dispatcher dropped the rest. The app never saw them. Same remedy: clear, type again.
        print(f"DEBUG only {len(pw.get('text', ''))} of {len(SECRET)} characters arrived and no more in 30 s: clearing the field, typing again", flush=True)
        failure_evidence("partial")
        field_has_focus(60)
        clear_field()
    if time.time() > deadline:
        break
if len(pw.get("text", "")) < len(SECRET):
    failure_evidence("short")
    # run 65769: 9 of 15 characters arrived (the emulator was starved, an ANR dialog held the focus for minutes). Everything below compares what the
    # field shows with what was typed, so with a partly typed secret every later check would fail for a reason that is not the product's, and
    # would be named after the product. Say what happened and stop: this is an environment result, not a Show/Hide/background result.
    check(False, f"NOT MEASURED: only {len(pw.get('text', ''))} of {len(SECRET)} characters reached the password field in {int(time.time() - T0)} s "
                 "(the emulator did not deliver the input; see the DIAG lines above). Show, Hide, rotation and background were not tested")
    print("RESULT FAIL (not measured: input never fully arrived)", flush=True)
    sys.exit(1)
shown = pw.get("text", "")
check(masked_text(shown), f"the field's displayed text is only bullets ({len(shown)} characters shown for {len(SECRET)} typed)")
p_masked = emu_shot("mask-1-masked")
secure = secure_flag()
check(secure is True or (secure is None and screencap() == b""),
      f"FLAG_SECURE is set while a password is in the field (flag {secure}; adb screencap of the window returns {len(screencap())} bytes)")
IS_EMU = "emulator" in adb("get-serialno")
check(p_masked is not None or not IS_EMU, "the emulator's own screenshot of the masked field was taken (a real phone has none: its adb screencap is blank by design)")

btn = find_desc("Show password")
check(btn is not None, "there is a Show button next to the field")
tap(btn)
time.sleep(1)
pw2 = settled(lambda t: t == SECRET)
p_shown = emu_shot("mask-2-shown")
d_shown = crop_diff(p_masked, p_shown, pw) if p_masked and p_shown else None
check(pw2 is not None and pw2.get("text") == SECRET, f"Show reveals the password on purpose: the field's text equals what was typed (shows {len(pw2.get('text', '')) if pw2 else None} characters)")
# The ink comparison is the second witness (the text node alone could be a lie of the accessibility layer). On an emulator it MUST have been
# measured: "None" used to pass silently (run 65769), which claimed a result nothing had measured.
if IS_EMU:
    check(d_shown is not None and d_shown > 0.25,
          f"Show: the dark ink in the text row changes by {d_shown}" + ("" if d_shown is not None else " = NOT MEASURED (no screenshot of the shown or the masked field, or no PIL)"))
tap(find_desc("Hide password"))
time.sleep(1)
pw3 = settled(masked_text)
p_hidden = emu_shot("mask-3-hidden-again")
d_hidden = crop_diff(p_masked, p_hidden, pw) if p_masked and p_hidden else None
check(pw3 is not None and masked_text(pw3.get("text", "")), "Hide masks it again (the displayed text is only bullets)")
if IS_EMU:
    check(d_hidden is not None and d_shown is not None and d_hidden < 0.15,
          f"Hide: ink differs {d_hidden} from the masked one ({d_shown} when shown)" + ("" if d_hidden is not None else " = NOT MEASURED"))

# rotation (the activity keeps its views; text stays and must stay masked)
rot = rotate(1)
check(rot == 1, f"the device really is in landscape now (rotation {rot})")
pl = settled(masked_text)
check(pl is not None and masked_text(pl.get("text", "")), "after rotating to landscape the password is still there and still masked")
emu_shot("mask-4-landscape")
# shown on purpose, rotate back: Show state must not leak into the app switcher: leave the app, come back.
# This check protects a password, so it must have a witness on both sides: BEFORE leaving the secret really is on screen in clear, AFTER coming
# back it is bullets. If the app came back with an empty field (the system had restarted it: hint text) nothing was observed: that is "not measured",
# retried with a fresh sign-in field up to 3 times, never reported as "masked" and never as a leak. Clear text after coming back is a real leak.
rot = rotate(0)
check(rot == 0, f"and back in portrait (rotation {rot})")
verdict = None
for attempt in range(1, 4):
    node = find("password")
    if node is None or node.get("text", "") != SECRET:
        btn = find_desc("Show password")
        if btn is not None:
            tap(btn)
            time.sleep(1)
        node = settled(lambda t: t == SECRET, 20)
    if node is None or node.get("text", "") != SECRET:
        print(f"DEBUG background check try {attempt}: the secret is not shown in clear before leaving ({node and node.get('text')!r}), typing it again", flush=True)
        failure_evidence(f"bg-before-{attempt}")
        anr_dialog_up()
        field_has_focus(60)
        clear_field()
        pw2, _ = type_secret()
        continue
    adb("shell", "input", "keyevent", "KEYCODE_HOME")
    time.sleep(2)
    adb("shell", "am", "start", "-W", "-n", f"{PKG}/.MainActivity")
    time.sleep(2)
    anr_dialog_up()
    pb = settled(lambda t: SECRET in t or masked_text(t), 40)
    t_back = pb.get("text", "") if pb is not None else None
    if t_back is not None and SECRET in t_back:
        verdict = ("LEAK", t_back)
        break
    if t_back is not None and masked_text(t_back):
        verdict = ("MASKED", t_back)
        break
    print(f"DEBUG background check try {attempt}: back in the app the field shows {t_back!r} (empty/hint: the app was restarted), nothing observed", flush=True)
    failure_evidence(f"bg-after-{attempt}")
check(verdict is not None and verdict[0] == "MASKED",
      "after leaving the app while it was shown, it comes back masked" if verdict else
      "NOT MEASURED: after leaving the app while the password was shown, the field never came back with the secret masked or shown in 3 tries (see the DEBUG/DIAG lines)")
if verdict and verdict[0] == "LEAK":
    print("SECURITY: the password is shown in clear after the app was left and re-entered", flush=True)
emu_shot("mask-5-back-masked")

# saved state: the system kills the process in the background and restores it, the password must not come back
adb("shell", "input", "keyevent", "KEYCODE_HOME")
time.sleep(2)
# `am kill` only kills a process that is already in the background: right after HOME on a loaded emulator
# it can be a no-op and the "restart" would return to the live process. Kill until the process is really gone.
died = False
for _ in range(30):
    adb("shell", "am", "kill", PKG)
    time.sleep(1)
    if not adb("shell", "pidof", PKG).strip():
        died = True
        break
check(died, "the system killed the app process in the background (so the next start restores saved state)")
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
