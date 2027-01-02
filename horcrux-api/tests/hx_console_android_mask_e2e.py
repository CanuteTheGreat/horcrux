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
import hx_android_host as H   # system ANR dialogs, the 'host too slow' result (NOT RUN, exit 75)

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


def adb(*a, timeout=60, check_rc=False):
    """One adb call; the output (check_rc is accepted for the callers shared with hx_console_android_e2e.py: a failing adb never raises here)."""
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


def tap_wait():
    """Tap the Wait button of an 'isn't responding' dialog; False when the dialog shows none."""
    for n in dump():
        if n.get("text") == "Wait" and n.get("package") == "android":
            tap(n)
            return True
    return False


def close_foreign_anr(nodes=None):
    """True when an ANR dialog of ANOTHER package was on top and is closed now (recorded; the third one ends the run as NOT RUN)."""
    return H.close_system_anr(adb, PKG, tap_wait, OUT)


def step(fn):
    """fn() once; when a foreign ANR dialog covered it, it is closed and fn() runs again (at most 3 runs)."""
    return H.retrying(adb, PKG, fn, 3, tap_wait, OUT)


def find(rid, timeout=90):
    end = time.time() + timeout
    while time.time() < end:
        nodes = dump()
        # a slow CI emulator may show "System UI isn't responding": wait on it, it is not the app (recorded; our own app's is left)
        if close_foreign_anr(nodes):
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
        if close_foreign_anr(nodes):
            continue
        for n in nodes:
            if n.get("content-desc") == desc:
                return n
        time.sleep(1)
    return None


def tap(n):
    adb("shell", "input", "tap", str(n["cx"]), str(n["cy"]))


def read_rotation():
    """(rotation, raw text) from a uiautomator dump: None when the dump could not be read."""
    adb("shell", "uiautomator", "dump", "--compressed", "/sdcard/hxa-rot.xml", check_rc=False)
    xml = adb("exec-out", "cat", "/sdcard/hxa-rot.xml", check_rc=False)
    m = re.search(r'<hierarchy rotation="(\d)"', xml or "")
    return (int(m.group(1)) if m else None), (xml or "")


def rotate(n, timeout=60):
    """Lock the display rotation to n (0 portrait, 1 landscape) and return the rotation the UI reports.
    Run 76256: the one dump taken 3 s after the lock could not be read on a loaded emulator ("rotation None") while the
    device had turned. So: ask again until the rotation is READABLE and the expected one (the lock is repeated every
    ~10 s); a value that is still not the expected one after `timeout` is returned as it is (None: unreadable), with the
    raw text of the dump and of the display state printed, so the check below stays as strict as before."""
    adb("shell", "settings", "put", "system", "accelerometer_rotation", "0")
    adb("shell", "settings", "put", "system", "user_rotation", str(n))
    end = time.time() + timeout
    last_lock = 0
    rot, raw = None, ""
    while True:
        if time.time() - last_lock > 10:
            adb("shell", "cmd", "window", "user-rotation", "lock", str(n), check_rc=False)
            last_lock = time.time()
        time.sleep(3)
        rot, raw = read_rotation()
        if rot == n or time.time() > end:
            break
    if rot != n:
        disp = adb("shell", "dumpsys", "window", "displays", check_rc=False)
        lines = [l.strip() for l in disp.splitlines() if re.search(r"rotation|Rotation|mCurrentRotation|userRotation", l)][:12]
        print(f"DIAG rotate({n}): uiautomator rotation={rot!r}; dump text ({len(raw)} chars)={raw[:300]!r}\n"
              f"DIAG rotate({n}): dumpsys window displays: {lines}", flush=True)
    return rot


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
pw = find("password", timeout=45)
if pw is None:
    # run 74049: the launch right after the emulator's first boot was thrown away by the system ("Force removing
    # ActivityRecord", the launcher stayed on top); the app itself was fine. Start it once more.
    adb("shell", "am", "force-stop", PKG)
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
    the window focus: keys typed meanwhile go to the dialog, not to the field. A user taps Wait; so does the test.
    Run 76924: the same dialog covered the Show and Hide steps; those are repeated through step() now. A dialog of our own
    app is never closed (the own-ANR check at the end turns it red)."""
    return close_foreign_anr()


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
shown = pw.get("text", "")
check(masked_text(shown), f"the field's displayed text is only bullets ({len(shown)} characters shown for {len(SECRET)} typed)")
p_masked = emu_shot("mask-1-masked")
# the window manager applies a flag set in afterTextChanged a moment later; a starved emulator (run 74430: 15 bullets on the
# screen, flag still False, the Show tap not yet acted on) shows it late, so it is waited for, never assumed
secure = secure_flag()
for _ in range(20):
    if secure is True or (secure is None and screencap() == b""):
        break
    time.sleep(2)
    secure = secure_flag()
check(secure is True or (secure is None and screencap() == b""),
      f"FLAG_SECURE is set while a password is in the field (flag {secure}; adb screencap of the window returns {len(screencap())} bytes)")
IS_EMU = "emulator" in adb("get-serialno")
check(p_masked is not None or not IS_EMU, "the emulator's own screenshot of the masked field was taken (a real phone has none: its adb screencap is blank by design)")

btn = find_desc("Show password")
check(btn is not None, "there is a Show button next to the field")
def toggle(desc, pred, first=None):
    """Tap the eye button and wait for the state; a tap that the emulator did not act on (state unchanged) is repeated, at most twice more."""
    node = None
    for i in range(3):
        b = first if (i == 0 and first is not None) else find_desc(desc, timeout=10)
        if b is not None:
            tap(b)
            time.sleep(1)
        node = settled(pred, 20)
        if node is not None and pred(node.get("text", "")):
            break
    return node


pw2 = step(lambda: toggle("Show password", lambda t: t == SECRET, first=btn))
def toggle_evidence(tag, node):
    """A red Show/Hide step (runs 75003, 75518, 76020: the field empty after an eye-button tap; the app never saves the
    password, so a re-created activity looks like this): the activity events of the system (create, destroy, restart,
    pause, resume, process died) and the app's process ids, so the next red run says which it was."""
    failure_evidence(tag)
    ev = [l[:200] for l in adb("logcat", "-b", "events", "-d", "-t", "3000", timeout=120).splitlines()
          if re.search(r"am_(create|destroy|restart|relaunch|pause|resume|proc_(start|died)|on_(create|destroy|resume|paused|stop))", l) and "errant" in l][-30:]
    pids = adb("shell", "pidof", PKG).strip()
    print(f"DIAG {tag}: text={node and node.get('text')!r} pids={pids}\nDIAG {tag}: activity events=\n" + "\n".join(ev), flush=True)


if pw2 is None or pw2.get("text") != SECRET:
    toggle_evidence("show", pw2)
p_shown = emu_shot("mask-2-shown")
d_shown = crop_diff(p_masked, p_shown, pw) if p_masked and p_shown else None
check(pw2.get("text") == SECRET and (d_shown is None or d_shown > 0.25),
      f"Show reveals the password on purpose (text equals what was typed; dark ink in the text row changes by {d_shown})")
pw3 = step(lambda: toggle("Hide password", masked_text))
if pw3 is None or not masked_text(pw3.get("text", "")):
    toggle_evidence("hide", pw3)
p_hidden = emu_shot("mask-3-hidden-again")
d_hidden = crop_diff(p_masked, p_hidden, pw) if p_masked and p_hidden else None
check(masked_text(pw3.get("text", "")) and (d_hidden is None or d_shown is None or d_hidden < 0.15),
      f"Hide masks it again (displayed text bullets; ink differs {d_hidden} from the masked one, {d_shown} when shown)")

# rotation (the activity keeps its views; text stays and must stay masked)
rot = step(lambda: rotate(1))
check(rot == 1, f"the device really is in landscape now (rotation {rot})")
pl = step(lambda: settled(masked_text))
check(pl is not None and masked_text(pl.get("text", "")), "after rotating to landscape the password is still there and still masked")
emu_shot("mask-4-landscape")
# shown on purpose, rotate back: Show state must not leak into the app switcher: leave the app, come back
tap(find_desc("Show password"))
time.sleep(1)
rot = step(lambda: rotate(0))
check(rot == 0, f"and back in portrait (rotation {rot})")
adb("shell", "input", "keyevent", "KEYCODE_HOME")
time.sleep(2)
adb("shell", "am", "start", "-W", "-n", f"{PKG}/.MainActivity")
time.sleep(2)
pb = step(lambda: settled(masked_text))
check(pb is not None and masked_text(pb.get("text", "")), "after leaving the app while it was shown, it comes back masked")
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

# our own app: an ANR or a crash is always red (a dialog of another package was closed above and counted, never this)
own = [l for l in adb("logcat", "-b", "events", "-d", "-t", "5000", timeout=120).splitlines() if "am_anr" in l and PKG in l]
crash = [l for l in adb("logcat", "-b", "crash", "-d", timeout=120).splitlines() if "FATAL EXCEPTION" in l or PKG in l][:3]
check(not own and not H.OWN_ANR_DIALOGS and not crash,
      f"the app itself never hit an ANR or a crash during the run (am_anr {own[:2]}, dialogs {H.OWN_ANR_DIALOGS[:2]}, crash {crash[:2]}); "
      f"system ANR dialogs closed: {len(H.SYSTEM_ANRS)}")
print("RESULT", "PASS" if not FAILS else f"FAIL {len(FAILS)}", flush=True)
sys.exit(1 if FAILS else 0)
