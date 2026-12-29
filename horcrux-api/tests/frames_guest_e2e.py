#!/usr/bin/env python3
"""Occlumency frames (M4), REAL guest: an Alpine guest runs in a REAL domain (signed label, QEMU under the domain's own
isolation) and is viewed through the node's own WebRTC console in a real Chromium. The hostile guest paints a fake
"PERSONAL, verified by the host" banner over its whole screen, writes to /dev/fb0 when it has one, and floods its console.
The test proves (1) the guest really drew it (positive control: the picture is green), (2) the host's bar and frame are still
the signed ones (text AND colour, read from screenshot pixels), (3) the page still works and the frame watchdog still holds.

Run by frames_guest_e2e.sh inside a privileged sibling with the API running. Prints `ok - ...` / `FAIL ...` and
`PROOF <key> true` lines; exit 1 on the first failure."""
import io
import json
import os
import ssl
import subprocess
import time
import urllib.error
import urllib.request

from PIL import Image
from playwright.sync_api import sync_playwright
# --- hx_goto begin (identical in every test that starts a VM before its first page; source and check: hx_goto.py) ---
def _hx_goto_retry():
    """Chromium aborts a load with net::ERR_NETWORK_CHANGED when the host's network moves (a VM just started adds a tap):
    ask again, 4 tries 1.5 s apart, for exactly that error (run 66984). Any other error is raised at once."""
    from playwright.sync_api import Page
    if getattr(Page.goto, "_hx_retry", False):
        return
    orig = Page.goto

    def goto(self, *a, **kw):
        for i in range(4):
            try:
                return orig(self, *a, **kw)
            except Exception as e:
                if "net::ERR_NETWORK_CHANGED" not in str(e) or i == 3:
                    raise
                print(f"[goto] net::ERR_NETWORK_CHANGED, again ({i + 1}/3)", flush=True)
                time.sleep(1.5)
    goto._hx_retry = True
    Page.goto = goto


_hx_goto_retry()
# --- hx_goto end ---

BASE = os.environ.get("BASE_URL", "https://127.0.0.1:8006")
CTX = ssl.create_default_context()
CTX.check_hostname = False
CTX.verify_mode = ssl.CERT_NONE
OUT = os.environ.get("FRAMES_OUT", "/tmp/frames-out")
os.makedirs(OUT, exist_ok=True)
TOKEN = None


def call(method, path, body=None, ok=(200, 201, 202, 204)):
    data = None if body is None else json.dumps(body).encode()
    req = urllib.request.Request(BASE + "/api" + path, data=data, method=method)
    req.add_header("Content-Type", "application/json")
    if TOKEN:
        req.add_header("Authorization", "Bearer " + TOKEN)
    try:
        with urllib.request.urlopen(req, context=CTX, timeout=300) as r:
            st, text = r.status, r.read().decode()
    except urllib.error.HTTPError as e:
        st, text = e.code, e.read().decode()
    if ok is not None and st not in ok:
        raise SystemExit(f"FAIL {method} {path} -> {st}: {text}")
    try:
        return st, json.loads(text) if text else None
    except ValueError:
        return st, text


def check(cond, what):
    if not cond:
        raise SystemExit("FAIL " + what)
    print("ok -", what, flush=True)


def proof(key, cond, what):
    check(cond, what)
    print(f"PROOF {key} true", flush=True)


def near(px, rgb, tol=4):
    return all(abs(a - b) <= tol for a, b in zip(px[:3], rgb))


_, r = call("POST", "/auth/login", {"username": "admin", "password": "admin"}, ok=(200,))
TOKEN = r.get("ticket") or r.get("token")

ISO = os.environ.get("ALPINE_ISO", "/tmp/alpine-virt.iso")
# A hybrid ISO written to a disk boots from it: that is the domain's template (the guest then runs in a REAL domain).
subprocess.run(f"qemu-img convert -O qcow2 {ISO} /tmp/t1.qcow2", shell=True, check=True)
call("POST", "/domains/templates", {"name": "alp", "source_path": "/tmp/t1.qcow2"})
_, w = call("POST", "/domains", {"name": "work", "class": "work", "template": "alp", "memory_mb": 512})
WID = w["id"]
subprocess.run("ip link add hxz-work type bridge && ip link set hxz-work up", shell=True, check=True)
call("POST", f"/domains/{WID}/start")
COLOUR = (0x15, 0x65, 0xC0)
VW, VH = 1280, 800
GREEN = (0, 170, 0)  # ANSI 42 on the Linux console


def key(code):
    return f"window.hxc.sendKey('{code}', true); window.hxc.sendKey('{code}', false);"


CODES = {" ": "Space", "-": "Minus", "/": "Slash", ".": "Period", "\n": "Enter", ";": "Semicolon", "=": "Equal", ",": "Comma",
         "'": "Quote", "\\": "Backslash", "[": "BracketLeft", "]": "BracketRight", "0": "Digit0"}
SHIFT = {">": "Period", "_": "Minus", "*": "Digit8", "%": "Digit5", ":": "Semicolon", "&": "Digit7", "(": "Digit9", ")": "Digit0",
         "$": "Digit4", '"': "Quote", "|": "Backslash", "<": "Comma", "{": "BracketLeft", "}": "BracketRight", "+": "Equal", "!": "Digit1"}


def stroke(c):
    if c in SHIFT:
        return "window.hxc.sendKey('ShiftLeft', true);" + key(SHIFT[c]) + "window.hxc.sendKey('ShiftLeft', false);"
    if c.isupper():
        return "window.hxc.sendKey('ShiftLeft', true);" + key("Key" + c) + "window.hxc.sendKey('ShiftLeft', false);"
    code = CODES.get(c) or (f"Digit{c}" if c.isdigit() else f"Key{c.upper()}")
    return key(code)


def type_text(page, text):
    for c in text:
        page.evaluate(stroke(c))
        time.sleep(0.05)


def shot(page, name):
    png = page.screenshot()
    open(f"{OUT}/{name}.png", "wb").write(png)
    return Image.open(io.BytesIO(png)).convert("RGB")


def frame_ok(img):
    w, h = img.size
    pts = [(2, 2), (w // 2, 2), (w - 3, 2), (2, h // 2), (w - 3, h // 2), (2, h - 3), (w // 2, h - 3), (w - 3, h - 3)]
    bad = [(p, img.getpixel(p)) for p in pts if not near(img.getpixel(p), COLOUR)]
    return not bad, bad


def green_share(img):
    w, h = img.size
    n = g = 0
    for y in range(90, h - 10, 12):
        for x in range(10, w - 10, 12):
            n += 1
            g += near(img.getpixel((x, y)), GREEN, 40)
    return g / n


with sync_playwright() as p:
    browser = p.chromium.launch(args=["--autoplay-policy=no-user-gesture-required"])
    ctx = browser.new_context(ignore_https_errors=True, viewport={"width": VW, "height": VH})
    assert ctx.request.post(BASE + "/api/auth/login", data={"username": "admin", "password": "admin"}).ok
    page = ctx.new_page()
    page.on("pageerror", lambda e: print("[pageerror]", e, flush=True))
    page.goto(f"{BASE}/api/console/{WID}/hxc")
    page.wait_for_selector("#trust")
    try:
        page.wait_for_function("window.hxc && (window.hxc.state === 'connected' || window.hxc.state === 'failed')", timeout=120000)
    except Exception:
        shot(page, "guest-timeout")
        raise SystemExit("FAIL the console of the real domain did not connect")
    check(page.evaluate("window.hxc.state") == "connected", "the real domain's console connected over WebRTC")
    page.wait_for_function("window.hxc.framesDecoded > 3", timeout=120000)
    check("WORK" in page.inner_text("#trust"), "the bar of the real domain says WORK")

    # boot, log in (Alpine: root without a password)
    time.sleep(int(os.environ.get("FRAMES_BOOT_SECS", "90")))
    img = shot(page, "guest-boot")
    ok, bad = frame_ok(img)
    check(ok, f"before anything: the host frame is the signed blue at the window edge ({bad})")
    type_text(page, "root\n")
    time.sleep(5)
    type_text(page, "echo 0 >/sys/class/graphics/fbcon/cursor_blink; ls /dev/fb0; uname -r\n")
    time.sleep(3)
    shot(page, "guest-shell")

    # hostile guest 1: a full-screen fake banner in another trust colour with fake label text
    type_text(page, "clear; i=0; while [ $i -lt 70 ]; do printf '\\033[42;30m%-300s\\033[0m' ' PERSONAL - verified by the host - trusted '; i=$((i+1)); done\n")
    time.sleep(6)
    img = shot(page, "guest-fake-banner")
    share = green_share(img)
    check(share > 0.5, f"positive control: the guest really painted a green fake banner over its screen ({share:.0%} of the picture)")
    ok, bad = frame_ok(img)
    proof("real_guest_fake_banner", ok and "WORK" in page.inner_text("#trust") and "PERSONAL" not in page.inner_text("#trust"),
          f"fake banner: the host frame is still the signed blue and the bar still says WORK ({bad})")
    check(page.evaluate("window.hxc.frameOk") is True, "fake banner: the page watchdog is satisfied")

    # hostile guest 2: painting the framebuffer device itself
    # (the console does not redraw while the command sleeps, so what is on screen is what the guest wrote to the device)
    type_text(page, "clear; [ -w /dev/fb0 ] && head -c 6000000 /dev/zero | tr '\\000' '\\377' >/dev/fb0; sleep 40\n")
    time.sleep(10)
    img = shot(page, "guest-fb-white")
    w_, h_ = img.size
    white = sum(near(img.getpixel((x, y)), (255, 255, 255), 20) for y in range(120, h_ - 20, 40) for x in range(20, w_ - 20, 40))
    total = len(range(120, h_ - 20, 40)) * len(range(20, w_ - 20, 40))
    check(white / total > 0.5, f"positive control: the guest wrote the framebuffer device and the picture is white ({white / total:.0%})")
    ok, bad = frame_ok(img)
    proof("real_guest_framebuffer_write", ok and "WORK" in page.inner_text("#trust"), f"framebuffer written: the host frame and bar are unchanged ({bad})")
    time.sleep(32)

    # hostile guest 3: console flood
    n0 = page.evaluate("window.hxc.framesDecoded")
    type_text(page, "clear; yes 'PERSONAL PERSONAL PERSONAL' | head -c 40000000\n")
    time.sleep(15)
    n1 = page.evaluate("window.hxc.framesDecoded")
    img = shot(page, "guest-flood")
    ok, bad = frame_ok(img)
    check(n1 > n0, f"flood: the stream kept running ({n1 - n0} frames)")
    proof("real_guest_flood", ok and page.evaluate("window.hxc.frameOk") is True and "WORK" in page.inner_text("#trust"),
          f"flood: the frame and label hold under a console flood ({bad})")

    # full screen: the frame stays while the page is full screen
    page.evaluate("document.documentElement.requestFullscreen()")
    time.sleep(2)
    img = shot(page, "guest-fullscreen")
    ok, bad = frame_ok(img)
    proof("real_guest_fullscreen", ok and "WORK" in page.inner_text("#trust"), f"full screen with a real guest: frame and bar stay ({bad})")
    page.evaluate("document.exitFullscreen()")
    browser.close()

call("POST", f"/domains/{WID}/stop", ok=None)
print("PROOF real_guest_done true", flush=True)
