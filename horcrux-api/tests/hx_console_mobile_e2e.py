#!/usr/bin/env python3
"""Horcrux Console on phones and tablets (phase C7, step 1), driven by
hx_console_e2e.sh with HXC_DRIVER=hx_console_mobile_e2e.py.

A real QEMU guest (Alpine, no guest tools) viewed through the node's web
client in mobile emulation: Chromium as an Android phone (Pixel 7) and
WebKit as an iPhone (iPhone 14) and an iPad (landscape). Each check is
proven in the guest or on the node, not only in the page:

* on-screen keyboard: text typed through the hidden input (the IME path
  phone keyboards use: input events, no key codes) reaches the guest's
  shell (the picture changes per character; a login works); the key bar's
  sticky Ctrl + "c" interrupts a running command (Ctrl+C);
* touch: a tap clicks where the finger is, a two-finger tap right-clicks, a
  one-finger drag in trackpad mode moves the pointer by the finger's travel,
  a two-finger drag scrolls (wheel steps counted by the node) -- `od` on
  /dev/input/mice in the guest prints every pointer event, so each gesture
  must change the guest's picture;
* pinch zoom: the remote screen zooms (max from the node's settings) and a
  tap on the zoomed picture lands on the guest pixel under the finger;
* virtual gamepad: buttons and sticks reach the node (`gamepad_rx`);
* orientation: rotating the device re-lays the page out and asks the guest
  for the new size (the node answers: this guest has no tools);
* data saver: switched on (by hand, and automatically on a cellular
  connection) it caps the session on the node (`client_max_kbps`,
  `client_max_fps`; adaptation reports `limit: client`);
* the Horcrux UI's console page offers the full-page client and no desktop
  app link on phones; System > Horcrux Console > Phones and tablets saves.
"""
import json
import os
import socket
import ssl
import statistics
import time
import urllib.error
import urllib.request

BASE = os.environ.get("HXC_BASE", "https://127.0.0.1:8006")
ALPINE_ISO = os.environ["HXC_ALPINE_ISO"]
OUT = os.environ.get("HXC_OUT", "/tmp/hxc-mobile")
BROWSERS = os.environ.get("HXC_MOBILE_DEVICES", "Pixel 7,iPhone 14,iPad Pro 11 landscape").split(",")
# a real Android phone on adb: HXC_ANDROID_REAL=1 (the node must be
# reachable from the phone at BASE, e.g. adb reverse + the node's relay)
REAL_MODE = os.environ.get("HXC_ANDROID_REAL") == "1"
if REAL_MODE:
    BROWSERS = ["android-real"]
CTX = ssl.create_default_context()
CTX.check_hostname = False
CTX.verify_mode = ssl.CERT_NONE
RESULTS = {}
os.makedirs(OUT, exist_ok=True)


def call(method, path, body=None, token=None, ok=(200, 201, 202, 204)):
    data = None if body is None else json.dumps(body).encode()
    req = urllib.request.Request(BASE + "/api" + path, data=data, method=method)
    req.add_header("Content-Type", "application/json")
    if token:
        req.add_header("Authorization", "Bearer " + token)
    try:
        with urllib.request.urlopen(req, context=CTX, timeout=180) as r:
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
    if not cond:
        raise SystemExit("FAIL " + what)
    print("ok -", what, flush=True)


def login(user, pw):
    _, r = call("POST", "/auth/login", {"username": user, "password": pw}, ok=(200,))
    return r.get("ticket") or r.get("token")


ADMIN = login("admin", "admin")

# ------------------------------------------------------------- settings
_, s = call("GET", "/console/settings", token=ADMIN)
m = s.get("mobile") or {}
check(m.get("touch_mode") == "touch" and m.get("data_saver") == "auto" and m.get("key_bar") is True
      and m.get("max_zoom_pct") == 400 and m.get("data_saver_max_kbps") == 2500,
      f"console settings carry the phones-and-tablets defaults ({m})")
st, err = call("PUT", "/console/settings", dict(s, mobile=dict(m, max_zoom_pct=50)), token=ADMIN, ok=None)
check(st in (400, 422) and "max_zoom_pct" in json.dumps(err), "an invalid mobile setting is refused with the reason")


# --------------------------------------------------------------- guest
def make_vm(vm_id, iso, memory):
    call("POST", f"/vms/{vm_id}/stop", token=ADMIN, ok=None)
    call("DELETE", f"/vms/{vm_id}", token=ADMIN, ok=None)
    call("POST", "/vms", {
        "id": vm_id, "name": vm_id, "hypervisor": "qemu", "architecture": "x86_64",
        "cpus": 2, "memory": memory, "disk_size": 1, "status": "stopped",
        "display": {"protocol": "vnc", "video": os.environ.get("HXC_VIDEO", "std"), "sound": "none"},
        "hardware": {"nets": [], "cdrom": iso, "boot": ["cdrom", "disk"]},
    }, token=ADMIN)
    call("POST", f"/vms/{vm_id}/start", token=ADMIN, ok=(200, 202))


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


def guest_picture(vm_id):
    """The guest's own framebuffer (QMP screendump), independent of any stream."""
    sock = qmp_socket(vm_id)
    if not sock:
        return None
    path = f"{OUT}/qmp-shot-{time.monotonic_ns()}.ppm"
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
            return fh.read()
    finally:
        os.unlink(path)


def session_stats(vm, user="admin"):
    _, sess = call("GET", f"/console/{vm}/hxc/sessions", token=ADMIN, ok=None)
    live = [x for x in (sess or []) if x.get("user") == user and x["stats"].get("connected")]
    return live[-1]["stats"] if live else {}


VM = "hxc-mobile"
make_vm(VM, ALPINE_ISO, 512)

from hxc_guest_ready import wait_guest_login  # noqa: E402
from playwright.sync_api import sync_playwright  # noqa: E402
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

# Synthetic multi-touch for engines without a touch driver protocol
# (WebKit): the page's pointer-event handlers get the same sequence a
# finger produces (pointerType "touch", one pointerId per finger).
TOUCH_JS = """
window.__touch = (() => {
  const tgt = {};
  function ev(type, id, x, y) {
    let t = tgt[id];
    if (type === 'pointerdown' || !t) t = tgt[id] = document.elementFromPoint(x, y) || document.body;
    const e = new PointerEvent(type, { pointerId: id, pointerType: 'touch', isPrimary: id === 1, clientX: x, clientY: y,
      bubbles: true, cancelable: true, composed: true, buttons: type === 'pointerup' ? 0 : 1, width: 10, height: 10, pressure: 0.5 });
    t.dispatchEvent(e);
    if (type === 'pointerup') delete tgt[id];
  }
  return { down: (id, x, y) => ev('pointerdown', id, x, y), move: (id, x, y) => ev('pointermove', id, x, y),
           up: (id, x, y) => ev('pointerup', id, x, y) };
})();
"""


class Fingers:
    """Touch gestures: Chromium through CDP (real touch events -> pointer
    events), WebKit through synthetic pointer events (TOUCH_JS)."""

    def __init__(self, page, engine):
        self.page, self.engine = page, engine
        self.cdp = page.context.new_cdp_session(page) if engine == "chromium" else None
        self.active = {}

    def _cdp(self, kind):
        pts = [{"x": x, "y": y, "id": i, "radiusX": 5, "radiusY": 5, "force": 0.5} for i, (x, y) in self.active.items()]
        self.cdp.send("Input.dispatchTouchEvent", {"type": kind, "touchPoints": pts})

    def down(self, i, x, y):
        if self.cdp:
            self.active[i] = (x, y)
            self._cdp("touchStart")
        else:
            self.page.evaluate(f"window.__touch.down({i},{x},{y})")

    def move(self, i, x, y):
        if self.cdp:
            self.active[i] = (x, y)
            self._cdp("touchMove")
        else:
            self.page.evaluate(f"window.__touch.move({i},{x},{y})")

    def up(self, i, x, y):
        if self.cdp:
            self.active.pop(i, None)
            self._cdp("touchEnd")
        else:
            self.page.evaluate(f"window.__touch.up({i},{x},{y})")

    def tap(self, x, y):
        self.down(1, x, y)
        time.sleep(0.05)
        self.up(1, x, y)

    def two_tap(self, x, y):
        self.down(1, x - 30, y)
        self.down(2, x + 30, y)
        time.sleep(0.06)
        self.up(2, x + 30, y)
        self.up(1, x - 30, y)

    def drag(self, x0, y0, x1, y1, steps=12, fingers=1, spread=40):
        offs = [(0, 0)] if fingers == 1 else [(-spread, 0), (spread, 0)]
        for n, (ox, oy) in enumerate(offs):
            self.down(n + 1, x0 + ox, y0 + oy)
        for k in range(1, steps + 1):
            x, y = x0 + (x1 - x0) * k / steps, y0 + (y1 - y0) * k / steps
            for n, (ox, oy) in enumerate(offs):
                self.move(n + 1, x + ox, y + oy)
            time.sleep(0.02)
        for n, (ox, oy) in reversed(list(enumerate(offs))):
            self.up(n + 1, x1 + ox, y1 + oy)

    def pinch(self, cx, cy, d0, d1, steps=12):
        self.down(1, cx - d0 / 2, cy)
        self.down(2, cx + d0 / 2, cy)
        for k in range(1, steps + 1):
            d = d0 + (d1 - d0) * k / steps
            self.move(1, cx - d / 2, cy)
            self.move(2, cx + d / 2, cy)
            time.sleep(0.02)
        self.up(2, cx + d1 / 2, cy)
        self.up(1, cx - d1 / 2, cy)


def open_console(pw, device, name, init=None):
    if device == "android-real":
        return open_console_real(pw, name, init)
    engine = "webkit" if ("iPhone" in device or "iPad" in device) else "chromium"
    dev = dict(pw.devices[device])
    browser = getattr(pw, engine).launch(args=["--autoplay-policy=no-user-gesture-required"] if engine == "chromium" else [])
    dev.pop("default_browser_type", None)
    ctx = browser.new_context(ignore_https_errors=True, **dev)
    ctx.add_init_script(TOUCH_JS)
    if init:
        ctx.add_init_script(init)
    r = ctx.request.post(BASE + "/api/auth/login", data={"username": "admin", "password": "admin"})
    assert r.ok, f"browser login: {r.status}"
    page = ctx.new_page()
    page.on("console", lambda msg: print(f"[{name} console] {msg.type}: {msg.text}", flush=True))
    page.on("pageerror", lambda e: print(f"[{name} pageerror] {e}", flush=True))
    # Wait on progress, not on a clock (a loaded runner decoded one frame in 60 s, zbus 5 and 6 alike, 2/40 runs): the page
    # may take as long as it keeps decoding frames; a page whose decoded-frame count stands still for 45 s is loaded again
    # (at most 3 times), a connection that is 'failed' ends at once.
    snap = ("JSON.stringify({s: window.hxc && window.hxc.state, e: window.hxc && window.hxc.lastError,"
            " f: window.hxc ? window.hxc.framesDecoded : -1, m: !!(window.hxc && window.hxc.mobile && window.hxc.mobile.settings)})")
    ready = False
    for attempt in range(3):
        page.goto(f"{BASE}/api/console/{VM}/hxc")
        last_f, last_move, t0 = -1, time.time(), time.time()
        while time.time() - t0 < 240:
            st = json.loads(page.evaluate(snap))
            if st["s"] == "failed":
                break
            if st["s"] == "connected" and st["f"] > 3 and st["m"]:
                ready = True
                break
            if st["f"] != last_f:
                last_f, last_move = st["f"], time.time()
            elif time.time() - last_move > 45:
                print(f"[{name}] no progress for 45 s (attempt {attempt + 1}): {st}", flush=True)
                break
            time.sleep(0.5)
        if ready or st["s"] == "failed":
            break
    if not ready:
        page.screenshot(path=f"{OUT}/{name}-timeout.png")
        print("DEBUG", page.evaluate(snap), flush=True)
        raise AssertionError(f"{name}: the console did not come up")
    check(page.evaluate("window.hxc.state") == "connected", f"{name}: the console connects ({engine}, {device})")
    # record what the page sends on the input channels (and still send it)
    page.evaluate("""() => { window.hxc.sent = [];
      for (const n of ['keys', 'input', 'pad', 'ctl']) { const c = window.hxc.channels[n]; const o = c.send.bind(c);
        c.send = (d) => { window.hxc.sent.push(typeof d === 'string' ? {ch: n, m: JSON.parse(d)}
          : {ch: n, b: Array.from(new Uint8Array(d.buffer || d))}); o(d); }; } }""")
    return browser, ctx, page, Fingers(page, engine), engine


class RealPhone:
    """A real Android phone over adb (HXC_ANDROID_REAL=1): Chrome on the
    device driven through Playwright's Android support, plus OS-level
    touches (`adb shell input`) mapped from page coordinates."""

    def __init__(self, dev):
        self.dev, self.off, self.dpr = dev, (0.0, 0.0), 1.0

    def shell(self, cmd):
        return self.dev.shell(cmd).decode(errors="replace").strip()

    def calibrate(self, page):
        # where page CSS pixels are on the screen: tap once, read the event
        self.dpr = page.evaluate("window.devicePixelRatio")
        page.evaluate("window.__cal = null; document.addEventListener('pointerdown',"
                      " (e) => { window.__cal = [e.clientX, e.clientY]; }, {once: true, capture: true})")
        size = self.shell("wm size").split()[-1].split("x")
        sx, sy = int(int(size[0]) * 0.5), int(int(size[1]) * 0.5)
        self.shell(f"input tap {sx} {sy}")
        page.wait_for_function("window.__cal", timeout=5000)
        cx, cy = page.evaluate("window.__cal")
        self.off = (sx / self.dpr - cx, sy / self.dpr - cy)
        print(f"DEBUG calibrate dpr {self.dpr} offset {self.off}", flush=True)

    def px(self, x, y):
        return int((x + self.off[0]) * self.dpr), int((y + self.off[1]) * self.dpr)

    def tap(self, x, y):
        self.shell("input tap %d %d" % self.px(x, y))

    def swipe(self, x0, y0, x1, y1, ms=400):
        a, b = self.px(x0, y0), self.px(x1, y1)
        self.shell(f"input swipe {a[0]} {a[1]} {b[0]} {b[1]} {ms}")


REAL = None


def open_console_real(pw, name, init=None):
    global REAL
    dev = pw._android.devices()[0]
    REAL = RealPhone(dev)
    print(f"DEBUG real phone {dev.model} serial {dev.serial}", flush=True)
    ctx = dev.launch_browser(ignore_https_errors=True)
    if init:
        ctx.add_init_script(init)
    ctx.add_init_script(TOUCH_JS)
    r = ctx.request.post(BASE + "/api/auth/login", data={"username": "admin", "password": "admin"})
    assert r.ok, f"phone login: {r.status}"
    page = ctx.pages[0] if ctx.pages else ctx.new_page()
    page.on("console", lambda msg: print(f"[{name} console] {msg.type}: {msg.text}", flush=True))
    page.goto(f"{BASE}/api/console/{VM}/hxc")
    page.wait_for_function("window.hxc && (window.hxc.state === 'connected' || window.hxc.state === 'failed')", timeout=90000)
    page.wait_for_function("window.hxc.framesDecoded > 3 && window.hxc.mobile.settings", timeout=90000)
    check(page.evaluate("window.hxc.state") == "connected",
          f"{name}: the console connects in Chrome on the real phone ({dev.model}, {page.evaluate('navigator.userAgent')})")
    page.evaluate("""() => { window.hxc.sent = [];
      for (const n of ['keys', 'input', 'pad', 'ctl']) { const c = window.hxc.channels[n]; const o = c.send.bind(c);
        c.send = (d) => { window.hxc.sent.push(typeof d === 'string' ? {ch: n, m: JSON.parse(d)}
          : {ch: n, b: Array.from(new Uint8Array(d.buffer || d))}); o(d); }; } }""")
    REAL.calibrate(page)
    return None, ctx, page, Fingers(page, "chromium"), "android"


def wait_static(page, quiet_ms=1500, timeout=60):
    end = time.time() + timeout
    while time.time() < end:
        if page.evaluate("performance.now() - (window.hxc.lastChangeAt || 0)") > quiet_ms:
            return True
        time.sleep(0.2)
    return False


def changes_picture(page, action, timeout=6):
    """Run `action` (a Python callable) and return ms until the guest
    picture (whole screen, full resolution) changed, or None."""
    page.evaluate("window.hxc.watchRegion(0,0,window.hxc.guest.width,window.hxc.guest.height)")
    t0 = time.time()
    action()
    end = time.time() + timeout
    while time.time() < end:
        v = page.evaluate("window.hxc.regionChangeMs")
        if v is not None:
            return v
        time.sleep(0.05)
    page.evaluate("window.hxc.watch = null")
    return None


def sent_since(page, n):
    return page.evaluate(f"window.hxc.sent.slice({n})")


def nsent(page):
    return page.evaluate("window.hxc.sent.length")


def gestures(page):
    return [g["kind"] for g in page.evaluate("window.hxc.mobile.gestures")]


def wrap_box(page):
    return page.evaluate("(() => { const r = document.getElementById('wrap').getBoundingClientRect();"
                         " return {x: r.left, y: r.top, w: r.width, h: r.height}; })()")


def guest_point(page, fx, fy):
    """Client coordinates of the guest pixel at (fx, fy) of its size."""
    return page.evaluate(f"""(() => {{ const v = document.getElementById('screen').getBoundingClientRect();
      const gw = window.hxc.guest.width, gh = window.hxc.guest.height, s = Math.min(v.width / gw, v.height / gh);
      const ox = v.left + (v.width - gw * s) / 2, oy = v.top + (v.height - gh * s) / 2;
      return [ox + gw * {fx} * s, oy + gh * {fy} * s, gw, gh]; }})()""")


def type_kbd(page, text, measure=False):
    """Type through the hidden input like a phone keyboard (input events,
    no key codes); returns the per-character picture-change times."""
    lat = []
    for c in text:
        if measure:
            lat.append(changes_picture(page, lambda c=c: page.keyboard.insert_text(c), timeout=4))
            time.sleep(0.12)
        else:
            page.keyboard.insert_text(c)
            time.sleep(0.05)
    return lat


def latency_summary(name, values):
    v = [x for x in values if x is not None]
    if not v:
        return None
    d = {"samples": len(v), "median_ms": round(statistics.median(v), 1), "max_ms": round(max(v), 1)}
    print("LATENCY " + json.dumps({name: d}), flush=True)
    RESULTS[name] = d
    return d


def shot(page, name):
    page.screenshot(path=f"{OUT}/{name}.png")


logged_in = False
od_running = False
with sync_playwright() as pw:
    for device in [d.strip() for d in BROWSERS if d.strip()]:
        tag = device.lower().replace(" ", "-")
        browser, ctx, page, fingers, engine = open_console(pw, device, tag)
        hello = page.evaluate("window.hxc.hello")
        check(hello["input"] and hello.get("mobile", {}).get("tap_max_ms") == 250,
              f"{tag}: the session hello carries the node's mobile settings")
        ui = page.evaluate("""(() => ({touch: document.body.classList.contains('touch'),
          kbd: getComputedStyle(document.getElementById('btn-kbd')).display !== 'none',
          mode: document.getElementById('btn-mode').textContent,
          full: !document.getElementById('btn-full').hidden,
          keybar: !document.getElementById('keybar').hidden,
          vp: window.hxc.mobile.viewport}))()""")
        check(ui["touch"] and ui["kbd"] and ui["mode"] == "Touch" and not ui["keybar"],
              f"{tag}: touch layout (keyboard/mode/gamepad/data saver buttons, key bar closed): {ui}")
        if engine == "webkit" and "iPhone" in device:
            check(not ui["full"], f"{tag}: no Full screen button where Safari has no page full screen (iPhone)")
        shot(page, f"{tag}-connected")

        # ---------------------------------------------- keyboard
        page.locator("#btn-kbd").tap()
        page.wait_for_function("document.activeElement && document.activeElement.id === 'kbd'", timeout=5000)
        check(page.evaluate("!document.getElementById('keybar').hidden"),
              f"{tag}: the Keyboard button opens the on-screen keyboard and the key bar")
        if not logged_in:
            wait_guest_login(VM)
            type_kbd(page, "root\n")
            time.sleep(3)
            type_kbd(page, "echo 0 >/sys/class/graphics/fbcon/cursor_blink\n")
            check(wait_static(page, quiet_ms=2000, timeout=30), f"{tag}: logged in on the guest through the on-screen keyboard")
            logged_in = True
        if not od_running:
            n0 = nsent(page)
            lat = type_kbd(page, "echo phone", measure=True)
            got = len([x for x in lat if x is not None])
            check(got >= 8, f"{tag}: on-screen keyboard text reaches the guest shell ({got}/10 characters echoed)")
            latency_summary(f"{tag}_osk_input_to_picture", lat)
            keys = [x["m"] for x in sent_since(page, n0) if x["ch"] == "keys"]
            check(any(k.get("code") == "KeyP" for k in keys) and any(k.get("code") == "Space" for k in keys),
                  f"{tag}: phone-keyboard text becomes key codes (KeyP, Space)")
            # Backspace from a phone keyboard: no key code, the field just
            # loses its last character (what Android's IME does)
            n1 = nsent(page)
            lat = changes_picture(page, lambda: page.evaluate(
                "(() => { const k = document.getElementById('kbd'); k.value = k.value.slice(0, -1);"
                " k.dispatchEvent(new InputEvent('input', {inputType: 'deleteContentBackward', bubbles: true})); })()"))
            keys = [x["m"] for x in sent_since(page, n1) if x["ch"] == "keys"]
            check(lat is not None and [k.get("code") for k in keys] == ["Backspace", "Backspace"],
                  f"{tag}: Backspace from the on-screen keyboard reaches the guest")
            # a hardware keyboard (Bluetooth, iPad keyboard) sends real key codes
            n1 = nsent(page)
            lat = changes_picture(page, lambda: page.keyboard.press("Backspace"))
            keys = [x["m"] for x in sent_since(page, n1) if x["ch"] == "keys"]
            check(lat is not None and [(k["t"], k.get("code")) for k in keys] == [("down", "Backspace"), ("up", "Backspace")],
                  f"{tag}: a hardware keyboard's keys reach the guest while the keyboard field has the focus")
            type_kbd(page, "\n")
            wait_static(page, quiet_ms=1000, timeout=20)
            # key bar: sticky Ctrl + "c" interrupts a running command
            type_kbd(page, "sleep 600\n")
            wait_static(page, quiet_ms=1000, timeout=20)
            n2 = nsent(page)
            page.locator("#kb-ControlLeft").tap()
            check(page.evaluate("document.getElementById('kb-ControlLeft').getAttribute('aria-pressed')") == "true",
                  f"{tag}: key bar Ctrl latches for the next key")
            lat = changes_picture(page, lambda: page.keyboard.insert_text("c"))
            seq = [(k["t"], k.get("code")) for k in (x["m"] for x in sent_since(page, n2) if x["ch"] == "keys")]
            check(lat is not None and seq[:4] == [("down", "ControlLeft"), ("down", "KeyC"), ("up", "KeyC"), ("up", "ControlLeft")],
                  f"{tag}: key bar Ctrl + c sends Ctrl+C and the guest shows it ({seq[:4]})")
            check(page.evaluate("document.getElementById('kb-ControlLeft').getAttribute('aria-pressed')") == "false",
                  f"{tag}: a latched Ctrl lets go after one key")
            wait_static(page, quiet_ms=1000, timeout=20)
            shot(page, f"{tag}-keyboard")
            type_kbd(page, "od -tx1 -w3 -v /dev/input/mice\n")
            od_running = True
        else:
            # od holds the terminal: typed text is echoed by the guest's tty
            lat = type_kbd(page, "zz", measure=True)
            check(len([x for x in lat if x is not None]) >= 1, f"{tag}: on-screen keyboard text reaches the guest tty")
        page.locator("#btn-kbd").tap()
        page.wait_for_function("document.getElementById('keybar').hidden", timeout=5000)
        check(True, f"{tag}: the Keyboard button closes the keyboard and the key bar")
        wait_static(page, quiet_ms=1500, timeout=30)

        # ---------------------------------------------- touch mode
        x, y, gw, gh = guest_point(page, 0.4, 0.5)
        n0 = nsent(page)
        lat = changes_picture(page, lambda: (REAL.tap if REAL else fingers.tap)(x, y))
        sent = sent_since(page, n0)
        btns = [x["m"] for x in sent if x["ch"] == "keys" and x["m"]["t"] == "btn"]
        moves = [x["b"] for x in sent if x["ch"] == "input" and x["b"][0] == 1]
        mx = int.from_bytes(bytes(moves[-1][5:9]), "little", signed=True) if moves else None
        check(lat is not None and [(b["b"], b["down"]) for b in btns] == [(0, True), (0, False)]
              and mx is not None and abs(mx - int(gw * 0.4)) <= 2,
              f"{tag}: a tap clicks at the finger (guest x {mx} for {int(gw * 0.4)}; od printed it after {lat} ms)")
        wait_static(page, quiet_ms=800, timeout=10)
        n0 = nsent(page)
        lat = changes_picture(page, lambda: fingers.two_tap(x, y))
        btns = [(b["m"]["b"], b["m"]["down"]) for b in sent_since(page, n0) if b["ch"] == "keys" and b["m"]["t"] == "btn"]
        check(lat is not None and btns == [(2, True), (2, False)],
              f"{tag}: a two-finger tap right-clicks ({btns}; od printed it)")
        wait_static(page, quiet_ms=800, timeout=10)
        # two-finger drag = scroll (natural: fingers up = scroll down)
        before = session_stats(VM).get("pointer_in", 0)
        n0 = nsent(page)
        b = wrap_box(page)
        fingers.drag(b["x"] + b["w"] / 2, b["y"] + b["h"] * 0.7, b["x"] + b["w"] / 2, b["y"] + b["h"] * 0.3, fingers=2)
        wheels = [w["m"] for w in sent_since(page, n0) if w["ch"] == "keys" and w["m"]["t"] == "wheel"]
        time.sleep(2.5)
        after = session_stats(VM).get("pointer_in", 0)
        check(len(wheels) >= 3 and all(w["dy"] == 1 for w in wheels) and after - before >= len(wheels),
              f"{tag}: a two-finger drag scrolls ({len(wheels)} wheel steps down; node pointer_in +{after - before})")
        wait_static(page, quiet_ms=800, timeout=10)

        # ---------------------------------------------- pinch zoom
        cx, cy = b["x"] + b["w"] * 0.5, b["y"] + b["h"] * 0.5
        fingers.pinch(cx, cy, 60, 180)
        z = page.evaluate("window.hxc.mobile.zoom")
        check(2.0 <= z <= 4.0 and "pinch-end" in gestures(page) and page.evaluate("!document.getElementById('btn-fit').hidden"),
              f"{tag}: pinching out zooms the remote screen ({z:.2f}x, Fit offered)")
        shot(page, f"{tag}-zoomed")
        # a tap on the zoomed picture: the guest pixel under the finger
        tx, ty = b["x"] + b["w"] * 0.6, b["y"] + b["h"] * 0.45
        want = page.evaluate(f"""(() => {{ const M = window.hxc.mobile, w = document.getElementById('wrap').getBoundingClientRect();
          const gw = window.hxc.guest.width, gh = window.hxc.guest.height, s = Math.min(w.width / gw, w.height / gh);
          const lx = ({tx} - w.left - M.tx) / M.zoom, ly = ({ty} - w.top - M.ty) / M.zoom;
          return [Math.round((lx - (w.width - gw * s) / 2) / s), Math.round((ly - (w.height - gh * s) / 2) / s)]; }})()""")
        n0 = nsent(page)
        lat = changes_picture(page, lambda: fingers.tap(tx, ty))
        moves = [x["b"] for x in sent_since(page, n0) if x["ch"] == "input" and x["b"][0] == 1]
        got = (int.from_bytes(bytes(moves[-1][5:9]), "little", signed=True),
               int.from_bytes(bytes(moves[-1][9:13]), "little", signed=True)) if moves else None
        check(got is not None and abs(got[0] - want[0]) <= 2 and abs(got[1] - want[1]) <= 2 and lat is not None,
              f"{tag}: a tap on the zoomed screen lands on the guest pixel under the finger ({got} for {want})")
        page.locator("#btn-fit").tap()
        check(page.evaluate("window.hxc.mobile.zoom") == 1, f"{tag}: Fit undoes the zoom")
        wait_static(page, quiet_ms=800, timeout=10)

        # ---------------------------------------------- trackpad mode
        page.locator("#btn-mode").tap()
        check(page.evaluate("window.hxc.mobile.mode") == "trackpad"
              and page.evaluate("getComputedStyle(document.getElementById('vcursor')).display") == "block",
              f"{tag}: trackpad mode shows the client-drawn pointer")
        c0 = page.evaluate("Object.assign({}, window.hxc.mobile.cursor)")
        x0, y0 = b["x"] + b["w"] * 0.3, b["y"] + b["h"] * 0.6
        if REAL:
            drag1 = lambda: REAL.swipe(x0, y0, x0 + 60, y0 + 30, ms=600)  # noqa: E731
        else:
            drag1 = lambda: fingers.drag(x0, y0, x0 + 60, y0 + 30)  # noqa: E731
        lat = changes_picture(page, drag1)
        c1 = page.evaluate("Object.assign({}, window.hxc.mobile.cursor)")
        sp = page.evaluate("window.hxc.mobile.settings.trackpad_speed_pct") / 100
        sc = page.evaluate("""(() => { const v = document.getElementById('screen').getBoundingClientRect();
          return Math.min(v.width / window.hxc.guest.width, v.height / window.hxc.guest.height); })()""")
        moved = (c1["x"] - c0["x"], c1["y"] - c0["y"])
        want = (60 * sp / sc, 30 * sp / sc)
        check(lat is not None and abs(moved[0] - want[0]) < want[0] * 0.25 + 3 and abs(moved[1] - want[1]) < want[1] * 0.25 + 3,
              f"{tag}: a trackpad drag moves the pointer by the finger's travel x speed ({moved[0]:.0f},{moved[1]:.0f}"
              f" guest px for {want[0]:.0f},{want[1]:.0f}; od printed it)")
        wait_static(page, quiet_ms=800, timeout=10)
        n0 = nsent(page)
        lat = changes_picture(page, lambda: (REAL.tap if REAL else fingers.tap)(b["x"] + b["w"] * 0.8, b["y"] + b["h"] * 0.2))
        sent = sent_since(page, n0)
        moves = [x["b"] for x in sent if x["ch"] == "input" and x["b"][0] == 1]
        mx = int.from_bytes(bytes(moves[-1][5:9]), "little", signed=True) if moves else None
        check(lat is not None and mx is not None and abs(mx - round(c1["x"])) <= 1,
              f"{tag}: a trackpad tap clicks where the pointer is, not where the finger is (x {mx})")
        shot(page, f"{tag}-trackpad")
        page.locator("#btn-mode").tap()
        wait_static(page, quiet_ms=800, timeout=10)

        # ---------------------------------------------- virtual gamepad
        page.locator("#btn-pad").tap()
        check(page.evaluate("window.hxc.mobile.pad && !document.getElementById('vpad').hidden"),
              f"{tag}: the Gamepad button shows the on-screen gamepad")
        rx0 = session_stats(VM).get("gamepad_rx", 0)
        n0 = nsent(page)
        a = page.evaluate("(() => { const r = document.getElementById('vp-b0').getBoundingClientRect(); return [r.left + r.width/2, r.top + r.height/2]; })()")
        fingers.down(5, a[0], a[1])
        time.sleep(0.1)
        ls = page.evaluate("(() => { const r = document.getElementById('vp-ls').getBoundingClientRect(); return [r.left + r.width/2, r.top + r.height/2, r.width]; })()")
        fingers.down(6, ls[0], ls[1])
        fingers.move(6, ls[0] + ls[2] * 0.45, ls[1])
        time.sleep(0.1)
        pads = [x["b"] for x in sent_since(page, n0) if x["ch"] == "pad"]
        fingers.up(6, ls[0] + ls[2] * 0.45, ls[1])
        fingers.up(5, a[0], a[1])
        time.sleep(2.5)
        rx1 = session_stats(VM).get("gamepad_rx", 0)
        a_down = any(p[1] & 1 for p in pads)
        lx = max((int.from_bytes(bytes(p[5:7]), "little", signed=True) for p in pads), default=0)
        check(a_down and lx > 20000 and rx1 - rx0 >= 3,
              f"{tag}: on-screen gamepad A + left stick right reach the node (A pressed, stick x {lx}, gamepad_rx +{rx1 - rx0})")
        shot(page, f"{tag}-gamepad")
        page.locator("#btn-pad").tap()
        page.evaluate("localStorage.removeItem('hxc.vpad')")

        # ---------------------------------------------- data saver
        n0 = nsent(page)
        page.locator("#btn-saver").tap()
        lim = [x["m"] for x in sent_since(page, n0) if x["ch"] == "ctl" and x["m"].get("t") == "limits"]
        deadline = time.time() + 20
        stt = {}
        while time.time() < deadline:
            stt = session_stats(VM)
            if stt.get("client_max_kbps") == 2500:
                break
            time.sleep(1)
        check(lim == [{"t": "limits", "max_kbps": 2500, "max_fps": 30}] and stt.get("client_max_kbps") == 2500
              and stt.get("client_max_fps") == 30,
              f"{tag}: Data saver caps the session on the node (client_max_kbps {stt.get('client_max_kbps')}, fps {stt.get('client_max_fps')})")
        tgt = stt.get("target")
        if tgt:
            check(tgt["kbps"] <= 2500 and tgt["fps"] <= 30,
                  f"{tag}: link adaptation sends within the data saver ({tgt})")
        page.locator("#btn-saver").tap()
        deadline = time.time() + 20
        while time.time() < deadline and session_stats(VM).get("client_max_kbps"):
            time.sleep(1)
        check(not session_stats(VM).get("client_max_kbps"), f"{tag}: turning the data saver off lifts the cap")
        page.evaluate("localStorage.removeItem('hxc.dataSaver'); localStorage.removeItem('hxc.touchMode')")

        # ---------------------------------------------- orientation
        vp = page.viewport_size if not REAL else None
        l0 = page.evaluate("window.hxc.mobile.layouts")
        o0 = page.evaluate("window.hxc.mobile.viewport.orientation")
        # this guest has no tools: the node must answer the resize request
        page.evaluate("window.hxc.hello.resize = true; window.hxc.resizeUnavailable = null")
        if REAL:
            rot0 = (REAL.shell("settings get system accelerometer_rotation"), REAL.shell("settings get system user_rotation"))
            REAL.shell("settings put system accelerometer_rotation 0; settings put system user_rotation 1")
        else:
            page.set_viewport_size({"width": vp["height"], "height": vp["width"]})
            page.evaluate("window.dispatchEvent(new Event('orientationchange'))")
        page.wait_for_function("window.hxc.resizeUnavailable", timeout=15000)
        o1 = page.evaluate("window.hxc.mobile.viewport.orientation")
        lr = page.evaluate("window.hxc.lastResize")
        dpr = page.evaluate("window.devicePixelRatio")
        wb = wrap_box(page)
        check(o1 != o0 and page.evaluate("window.hxc.mobile.layouts") > l0
              and abs(lr["width"] - round(wb["w"] * dpr)) <= 2,
              f"{tag}: rotating ({o0} -> {o1}) re-lays the page out and asks the guest for {lr['width']}x{lr['height']}"
              f" (node: {page.evaluate('window.hxc.resizeUnavailable')})")
        shot(page, f"{tag}-rotated")
        if REAL:
            REAL.shell(f"settings put system user_rotation {rot0[1]}; settings put system accelerometer_rotation {rot0[0]}")
            time.sleep(2)
            REAL.calibrate(page)
        else:
            page.set_viewport_size(vp)
        page.evaluate("window.hxc.hello.resize = false")

        # ---------------------------------------------- light and dark
        if REAL:
            # the phone's own setting, live, with the page open
            night0 = REAL.shell("cmd uimode night").split()[-1]
            vals = {}
            for scheme, arg in (("light", "no"), ("dark", "yes")):
                REAL.shell(f"cmd uimode night {arg}")
                time.sleep(3)
                vals[scheme] = page.evaluate("getComputedStyle(document.getElementById('bar')).backgroundColor")
                shot(page, f"{tag}-{scheme}")
            REAL.shell(f"cmd uimode night {night0}")
            bg, bgl = vals["dark"], vals["light"]
        else:
            for scheme in ("light", "dark"):
                page.emulate_media(color_scheme=scheme)
                time.sleep(0.3)
                shot(page, f"{tag}-{scheme}")
            bg = page.evaluate("getComputedStyle(document.getElementById('bar')).backgroundColor")
            page.emulate_media(color_scheme="light")
            bgl = page.evaluate("getComputedStyle(document.getElementById('bar')).backgroundColor")
            page.emulate_media(color_scheme="dark")
        check(bg != bgl, f"{tag}: the console bar follows the device's light/dark setting ({bgl} / {bg})")
        if REAL:
            # the Horcrux UI's console page on this phone
            ui = page
            ui.goto(f"{BASE}/vms/{VM}/console")
            ui.wait_for_selector("#console-fullpage", timeout=30000)
            check(ui.get_attribute("#console-fullpage", "href") == f"/api/console/{VM}/hxc"
                  and ui.locator("#console-desktop-app").count() == 0,
                  f"{tag}: the UI's console page offers the full-page client and no desktop-app link")
            ahref = ui.get_attribute("#console-android-app", "href") or ""
            check(ahref.startswith(f"intent://") and f"/{VM}#Intent;scheme=horcrux-console;package=solutions.errant.horcrux;" in ahref,
                  f"{tag}: the UI's console page offers the Android app ({ahref[:90]})")
            shot(ui, f"{tag}-ui-console")
        ctx.close()
        if browser:
            browser.close()

    if REAL_MODE:
        print("RESULTS " + json.dumps(RESULTS), flush=True)
        raise SystemExit(0)

    # ---------------------------------------------- data saver on cellular (automatic)
    cellular = ("Object.defineProperty(navigator, 'connection', {configurable: true, value: {type: 'cellular', saveData: false,"
                " effectiveType: '4g', addEventListener() {}}});")
    browser, ctx, page, fingers, engine = open_console(pw, "Pixel 7", "cellular", init=cellular)
    deadline = time.time() + 20
    stt = {}
    while time.time() < deadline:
        stt = session_stats(VM)
        if stt.get("client_max_kbps"):
            break
        time.sleep(1)
    check(page.evaluate("window.hxc.mobile.saver") and stt.get("client_max_kbps") == 2500,
          f"on a cellular connection the data saver turns itself on ({page.evaluate('window.hxc.mobile.saverWhy')};"
          f" node client_max_kbps {stt.get('client_max_kbps')})")
    ctx.close()
    browser.close()

    # ---------------------------------------------- the Horcrux UI on phones
    if os.environ.get("HXC_UI") == "1":
        for device in ("Pixel 7", "iPhone 14"):
            engine = "webkit" if "iPhone" in device else "chromium"
            dev = dict(pw.devices[device])
            dev.pop("default_browser_type", None)
            browser = getattr(pw, engine).launch()
            ctx = browser.new_context(ignore_https_errors=True, **dev)
            r = ctx.request.post(BASE + "/api/auth/login", data={"username": "admin", "password": "admin"})
            assert r.ok
            # The UI's own login keeps the session ticket in localStorage and sends it as a Bearer
            # token, which needs no CSRF token; cookie-only writes are refused 403 'missing or
            # invalid X-CSRF-Token' since 34c275cd. A login through the request API leaves only the
            # cookie, so the Settings page's PUT was refused. Seed what the UI login stores.
            ctx.add_init_script(f"localStorage.setItem('horcrux_auth_token', {json.dumps(r.json()['ticket'])})")
            ui = ctx.new_page()
            ui.goto(f"{BASE}/vms/{VM}/console")
            ui.wait_for_selector("#console-fullpage", timeout=30000)
            href = ui.get_attribute("#console-fullpage", "href")
            check(href == f"/api/console/{VM}/hxc" and ui.locator("#console-desktop-app").count() == 0,
                  f"UI on {device}: the console page offers the full-page client and no desktop-app link")
            ahref = ui.get_attribute("#console-android-app", "href") if ui.locator("#console-android-app").count() else None
            if engine == "chromium":
                check(bool(ahref) and ahref.startswith("intent://") and "scheme=horcrux-console;package=solutions.errant.horcrux;" in ahref
                      and "S.browser_fallback_url=" in ahref,
                      f"UI on {device}: the console page offers the Android app with the browser console as fallback")
            else:
                check(ahref is None, f"UI on {device}: no Android app link on iOS")
            ui.screenshot(path=f"{OUT}/ui-{device.lower().replace(' ', '-')}-console.png")
            ui.locator("#console-fullpage").tap()
            ui.wait_for_function("window.hxc && window.hxc.state === 'connected'", timeout=60000)
            check(True, f"UI on {device}: Full page opens the console client")
            if engine == "chromium":
                ui.goto(f"{BASE}/system/console")
                ui.wait_for_selector("#hxc-mobile", timeout=30000)
                ui.select_option("select[name=mobile-touch_mode]", "trackpad")
                ui.fill("input[name=mobile-data_saver_max_kbps]", "1800")
                ui.locator("input[name=mobile-data_saver_max_kbps]").dispatch_event("change")
                ui.click("#hxc-settings-save")
                ui.wait_for_selector("#hxc-settings-notice", timeout=10000)
                notice = ui.inner_text("#hxc-settings-notice")
                check(notice.startswith("Saved"), f"UI Settings page: the save is accepted (the page said: {notice!r})")
                _, after = call("GET", "/console/settings", token=ADMIN)
                got = (after["mobile"]["touch_mode"], after["mobile"]["data_saver_max_kbps"])
                check(got == ("trackpad", 1800),
                      f"UI System > Horcrux Console > Phones and tablets saves through the API "
                      f"(wanted ('trackpad', 1800), the node has {got}; the page said: {notice!r})")
                ui.locator("#hxc-mobile").screenshot(path=f"{OUT}/ui-settings-mobile.png")
                call("PUT", "/console/settings", dict(after, mobile=m), token=ADMIN)
            ctx.close()
            browser.close()

print("RESULTS " + json.dumps(RESULTS), flush=True)
