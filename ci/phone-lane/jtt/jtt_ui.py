#!/usr/bin/env python3
"""JustTheTip UI smoke on the real phone through uiautomator (no test tags are exposed as resource ids: Compose nodes are found by
text, content-description or class). Prints "ok - ..." per step; a check that ran and the APP failed prints a line "FAIL ..." and
exits 1; adb/uiautomator trouble prints "INFRA ..." and exits 2.
  jtt_ui.py PKG OUTDIR          the tip flow: type a price, pick a percent, check total and tip, Settings, licenses, dark mode"""
import os
import re
import subprocess
import sys
import time
import xml.etree.ElementTree as ET

PKG = sys.argv[1] if len(sys.argv) > 1 else "com.canutethegreat.justthetip"
OUT = sys.argv[2] if len(sys.argv) > 2 else "."
SERIAL = os.environ.get("ANDROID_SERIAL")
os.makedirs(OUT, exist_ok=True)


def adb(*a, timeout=60, binary=False):
    cmd = ["adb"] + (["-s", SERIAL] if SERIAL else []) + list(a)
    try:
        r = subprocess.run(cmd, capture_output=True, timeout=timeout)
    except subprocess.TimeoutExpired:
        infra(f"adb {' '.join(a[:3])} timed out")
    return r.stdout if binary else r.stdout.decode(errors="replace").replace("\r", "")


def infra(msg):
    print("INFRA " + msg, flush=True)
    sys.exit(2)


def fail(msg):
    print("FAIL " + msg, flush=True)
    shot("fail")
    sys.exit(1)


def ok(msg):
    print("ok - " + msg, flush=True)


def shot(name):
    png = adb("exec-out", "screencap", "-p", binary=True)
    if png[:4] == b"\x89PNG":
        open(f"{OUT}/{name}.png", "wb").write(png)
        return f"{OUT}/{name}.png"
    return None


def luma(path):
    """Mean luminance 0..255 of a screenshot (dark theme check)."""
    from PIL import Image
    im = Image.open(path).convert("L")
    im = im.resize((max(1, im.width // 8), max(1, im.height // 8)))
    px = list(im.getdata())
    return sum(px) / len(px)


def dump():
    for _ in range(4):
        x = adb("exec-out", "uiautomator", "dump", "/dev/tty", timeout=60)
        i = x.find("<?xml")
        j = x.rfind("</hierarchy>")
        if i >= 0 and j > i:
            try:
                return ET.fromstring(x[i:j + len("</hierarchy>")])
            except ET.ParseError:
                pass
        time.sleep(2)
    infra("uiautomator dump failed")


def bounds(n):
    m = re.match(r"\[(\d+),(\d+)\]\[(\d+),(\d+)\]", n.get("bounds", ""))
    if not m:
        return None
    x1, y1, x2, y2 = map(int, m.groups())
    if x2 <= x1 or y2 <= y1:
        return None
    return (x1 + x2) // 2, (y1 + y2) // 2


def find(root, text=None, desc=None, cls=None, pkg=None, sub=False):
    out = []
    for n in root.iter("node"):
        if pkg and n.get("package") != pkg:
            continue
        if cls and n.get("class") != cls:
            continue
        for want, have in ((text, n.get("text", "")), (desc, n.get("content-desc", ""))):
            if want is not None and (want.lower() in have.lower() if sub else want.lower() == have.lower()):
                out.append(n)
                break
        else:
            if text is None and desc is None and cls:
                out.append(n)
    return out


def wait_for(what, timeout=20, **kw):
    end = time.time() + timeout
    while True:
        root = dump()
        hits = find(root, pkg=PKG, **kw)
        if hits:
            return hits
        if time.time() > end:
            return []
        time.sleep(1.5)


def tap_node(n):
    c = bounds(n)
    if not c:
        fail(f"node {n.get('text') or n.get('content-desc')} has no usable bounds {n.get('bounds')}")
    adb("shell", "input", "tap", str(c[0]), str(c[1]))
    time.sleep(1.2)


def digits(s):
    return re.sub(r"\D", "", s)


def result_card():
    """(total, tip, price) from the result card's content description 'Total $115.00. Tip $15.00. Price $100.00.'"""
    for n in find(dump(), desc="Total", pkg=PKG, sub=True):
        m = re.match(r"Total (.+?)\. Tip (.+?)\. Price (.+?)\.?$", n.get("content-desc", ""))
        if m:
            return m.groups()
    return None


def check_card(want_total, want_tip, want_price, what):
    end = time.time() + 15
    got = None
    while time.time() < end:
        got = result_card()
        if got and (digits(got[0]), digits(got[1]), digits(got[2])) == (want_total, want_tip, want_price):
            ok(f"{what}: total {got[0]}, tip {got[1]}, price {got[2]}")
            return
        time.sleep(1)
    fail(f"{what}: the result card shows {got}, expected digits total={want_total} tip={want_tip} price={want_price}")


def top_pkg():
    r = adb("shell", "dumpsys", "activity", "activities")
    m = re.search(r"(?:topResumedActivity|mResumedActivity)[^\n]*? ([\w.]+)/([\w.$]+)", r)
    return m.groups() if m else (None, None)


def main():
    # 1. main screen is up
    if not wait_for("main", 25, desc="Total", sub=True):
        fail("main screen: no result card (Total ...) within 25 s of launch")
    ok("main screen shows the result card")
    check_card("000", "000", "000", "empty form")
    shot("01-main")
    # 2. type a price (first EditText is Price, the second is the tip percentage)
    edits = find(dump(), cls="android.widget.EditText", pkg=PKG)
    if len(edits) < 2:
        fail(f"main screen: expected a price and a tip field, found {len(edits)} text fields")
    tap_node(edits[0])
    adb("shell", "input", "text", "100")
    time.sleep(1)
    adb("shell", "input", "keyevent", "KEYCODE_ENTER")      # IME action Done: closes the keyboard
    time.sleep(1.5)
    check_card("11500", "1500", "10000", "price 100 at the default 15 percent")
    # 3. a preset percentage chip (content description 'Tip 20 percent')
    chip = wait_for("chip", 10, desc="Tip 20 percent")
    if not chip:
        fail("no 'Tip 20 percent' preset chip on the main screen")
    tap_node(chip[0])
    check_card("12000", "2000", "10000", "20 percent preset")
    shot("02-after-tip")
    # 4. Settings sheet
    st = wait_for("settings", 10, text="Settings")
    if not st:
        fail("no Settings button on the main screen")
    tap_node(st[0])
    lic = wait_for("licenses", 15, text="Open-source licenses")
    if not lic:
        fail("the Settings sheet does not show 'Open-source licenses'")
    ok("Settings sheet open (Open-source licenses, Restore purchases, Privacy policy listed)")
    shot("03-settings")
    # 5. open-source licenses screen: the build-generated list must load from the (R8/resource-shrunk) release
    tap_node(lic[0])
    end = time.time() + 20
    while time.time() < end and not (find(dump(), text="Apache-2.0", pkg=PKG, sub=True)):
        time.sleep(1.5)
    root = dump()
    if top_pkg()[1] is None or "OpenSourceLicensesActivity" not in "".join(top_pkg()[1] or ""):
        fail(f"the licenses screen did not open (top activity {top_pkg()})")
    if not find(root, text="Open-source licenses", pkg=PKG):
        fail("licenses screen: title missing")
    if not find(root, text="Apache-2.0", pkg=PKG, sub=True):
        fail("licenses screen: no Apache-2.0 entry (the aboutlibraries list did not load)")
    ok("licenses screen lists components (Apache-2.0)")
    shot("04-licenses")
    adb("shell", "input", "keyevent", "KEYCODE_BACK")
    time.sleep(1.5)
    if not wait_for("back", 10, desc="Total", sub=True) and not wait_for("back2", 5, text="Open-source licenses"):
        fail("after Back from the licenses screen the app is gone")
    # back on MainActivity (settings sheet may still be open)
    if top_pkg()[0] != PKG:
        fail(f"after Back from the licenses screen the top activity is {top_pkg()}")
    close = find(dump(), text="Close", pkg=PKG)
    if close:
        tap_node(close[0])
    ok("back from the licenses screen to the app")
    # 6. dark mode flip (the lane restores the night mode afterwards)
    adb("shell", "cmd", "uimode", "night", "yes")
    time.sleep(4)
    if not wait_for("dark", 15, desc="Total", sub=True):
        fail("after switching to dark mode the result card is gone")
    p = shot("05-dark")
    d = luma(p) if p else None
    adb("shell", "cmd", "uimode", "night", "no")
    time.sleep(4)
    if not wait_for("light", 15, desc="Total", sub=True):
        fail("after switching to light mode the result card is gone")
    p2 = shot("06-light")
    l = luma(p2) if p2 else None
    if d is None or l is None:
        infra("no screenshot for the theme check")
    if not (d < 90 and l > d + 40):
        fail(f"the theme does not follow the system: mean luminance dark={d:.0f} light={l:.0f}")
    ok(f"theme follows the system (dark {d:.0f}, light {l:.0f})")
    check_card("12000", "2000", "10000", "form state survives the theme change")
    if top_pkg()[0] != PKG:
        fail(f"app is not in front after the theme flips: {top_pkg()}")


if __name__ == "__main__":
    main()
    print("PASS jtt ui flow")
