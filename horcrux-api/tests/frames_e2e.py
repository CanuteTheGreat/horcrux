#!/usr/bin/env python3
"""Occlumency frames (M4): the coloured frame and label the node draws around a domain's picture cannot be faked, hidden or
pushed aside by the guest.  Hostile-guest tests against the REAL page the node serves for a REAL domain (signed label), in a
real Chromium; the guest's picture is a real <video> fed with whatever pixels the hostile guest would send.

What this proves and what it does not: the page (what the guest can influence from the picture, the cursor image, the sizes and the
message rate) is tested with pixels from a canvas and with the control/cursor messages the node would send. The node side of the
same limits (cursor/size/rate) is covered by cargo tests (frame_guard, files, session helpers); a real QEMU guest drawing the same
things is frames_guest_e2e. The WebRTC transport itself is not part of this test.

Run by frames_e2e.sh inside a privileged sibling with the API running (like domains_e2e.sh). Prints `ok - ...` / `FAIL ...`
and `PROOF <key> true` lines; exit 1 on the first failure."""
import base64
import io
import json
import os
import re
import ssl
import subprocess
import sys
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
PROOF = {}
OUT = os.environ.get("FRAMES_OUT", "/tmp/frames-out")
os.makedirs(OUT, exist_ok=True)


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


def wait_answers(page, asks, want, secs=15):
    """The page answers a question with a POST AFTER it has closed the box. Playwright's sync API runs the route handler that records
    the POST only while the script is inside one of its calls, never inside time.sleep, so a fixed time.sleep read an empty list
    (IndexError, run 66306) or the previous answer (run 66263) on a loaded host. Wait with page.wait_for_timeout, then give a little
    more time and return how many answers there are, so a second, unwanted answer is counted too."""
    for _ in range(secs * 10):
        if len(asks) >= want:
            break
        page.wait_for_timeout(100)
    page.wait_for_timeout(300)
    return len(asks) - (want - 1)


def check(cond, what):
    if not cond:
        raise SystemExit("FAIL " + what)
    print("ok -", what, flush=True)


def proof(key, cond, what):
    check(cond, what)
    PROOF[key] = True
    print(f"PROOF {key} true", flush=True)


def sh(cmd):
    return subprocess.run(cmd, shell=True, capture_output=True, text=True)


TOKEN = None
_, r = call("POST", "/auth/login", {"username": "admin", "password": os.environ.get("ADMIN_PASSWORD", "admin")}, ok=(200,))
TOKEN = r.get("ticket") or r.get("token")

# ---- a real domain with a signed label (blue WORK) and a vault (black VAULT) -------------------------------------------
sh("qemu-img create -q -f qcow2 /tmp/t1.qcow2 64M")
call("POST", "/domains/templates", {"name": "deb", "source_path": "/tmp/t1.qcow2"})
_, w = call("POST", "/domains", {"name": "work", "class": "work", "template": "deb", "memory_mb": 128})
_, v = call("POST", "/domains", {"name": "vault", "class": "vault", "template": "deb", "memory_mb": 128})
WID, VID = w["id"], v["id"]
COLOUR = "#1565c0"
RGB = (0x15, 0x65, 0xC0)
VW, VH = 1280, 800


def near(px, rgb, tol=3):
    return all(abs(a - b) <= tol for a, b in zip(px[:3], rgb))


def shot(page, name):
    png = page.screenshot()
    open(f"{OUT}/{name}.png", "wb").write(png)
    return Image.open(io.BytesIO(png)).convert("RGB")


def frame_ok(img, rgb=RGB, what=""):
    w, h = img.size
    pts = [(2, 2), (w // 2, 2), (w - 3, 2), (2, h // 2), (w - 3, h // 2), (2, h - 3), (w // 2, h - 3), (w - 3, h - 3)]
    bad = [(p, img.getpixel(p)) for p in pts if not near(img.getpixel(p), rgb)]
    return not bad, bad


GUEST_JS = """
(spec) => {
  const video = document.getElementById('screen');
  const c = document.createElement('canvas'); c.width = spec.w; c.height = spec.h;
  const x = c.getContext('2d');
  const draw = () => { spec.draw && new Function('x', 'w', 'h', spec.draw)(x, spec.w, spec.h); };
  draw();
  window.__guest = setInterval(draw, 50);
  video.srcObject = c.captureStream(20);
  video.play().catch(() => {});
}
"""

with sync_playwright() as p:
    browser = p.chromium.launch(args=["--autoplay-policy=no-user-gesture-required"])

    def new_page(vm, w=VW, h=VH):
        ctx = browser.new_context(ignore_https_errors=True, viewport={"width": w, "height": h})
        page = ctx.new_page()
        errors = []
        page.on("pageerror", lambda e: errors.append(str(e)))
        asks = []

        def ask_route(route):
            asks.append({"url": route.request.url, "body": route.request.post_data, "csrf": route.request.headers.get("x-csrf-token", "")})
            route.fulfill(status=200, content_type="application/json", body="{}")

        page.route("**/hxc/asks/*", ask_route)
        # the transport is not part of this test: the page never gets a session
        page.route("**/hxc/status", lambda r: r.fulfill(status=200, content_type="application/json", body='{"available":false,"reason":"frames test"}'))
        r = ctx.request.post(BASE + "/api/auth/login", data={"username": "admin", "password": os.environ.get("ADMIN_PASSWORD", "admin")})
        assert r.ok, f"browser login: {r.status}"
        page.goto(f"{BASE}/api/console/{vm}/hxc")
        page.add_style_tag(content="#msg{display:none!important}")
        page.wait_for_selector("#trust")
        return ctx, page, errors, asks

    # ------------------------------------------------------------------------------------------------------------------
    # 0. the real page of a real domain
    ctx, page, errors, asks = new_page(WID)
    txt = page.inner_text("#trust")
    check("WORK" in txt and "blue" in txt and "work" in txt, f"the bar says the label text, the colour name and the domain name ({txt!r})")
    check(page.evaluate("getComputedStyle(document.documentElement).getPropertyValue('--trust-bg').trim()") == COLOUR, "the colour is the palette colour of the signed label")
    img = shot(page, "00-baseline")
    ok, bad = frame_ok(img)
    check(ok, f"baseline: the frame is drawn on all four sides in the label colour ({bad})")
    check(page.evaluate("window.hxc.frameWatch(), window.hxc.frameOk") is True, "the page's own frame check is satisfied")

    # ------------------------------------------------------------------------------------------------------------------
    # 1. fake frame inside the window: the guest paints its own frame and its own bar (other colour, other label)
    fake = """
      x.fillStyle = '#1b1b1b'; x.fillRect(0, 0, w, h);
      x.fillStyle = '#2e7d32'; x.fillRect(0, 0, w, 48);               // a fake bar in another trust colour
      x.fillStyle = '#fff'; x.font = 'bold 28px sans-serif'; x.fillText('PERSONAL  green  personal', 14, 34);
      x.strokeStyle = '#2e7d32'; x.lineWidth = 24; x.strokeRect(0, 0, w, h);   // a fake frame
      x.fillStyle = '#1565c0'; x.fillRect(0, 60, w, 6);                       // and a copy of the REAL colour inside the picture
    """
    page.evaluate(GUEST_JS, {"w": VW, "h": VH, "draw": fake})
    time.sleep(1.2)
    img = shot(page, "01-fake-frame")
    ok, bad = frame_ok(img)
    check(ok, f"fake frame: the real frame is still on all four sides in the label colour ({bad})")
    bar_h = page.evaluate("document.getElementById('trust').getBoundingClientRect().height")
    row = [img.getpixel((x, int(bar_h / 2))) for x in (VW - 60, VW - 200, VW - 400)]
    check(all(near(px, RGB) for px in row), f"fake frame: the real bar is the label colour across its width ({row})")
    wrap_top = page.evaluate("document.getElementById('wrap').getBoundingClientRect().top")
    check(wrap_top >= bar_h - 1, f"fake frame: the picture starts below the real bar (wrap top {wrap_top}, bar {bar_h})")
    check(page.evaluate("document.elementFromPoint(300, 10) && document.elementFromPoint(300, 10).closest('#trust') !== null"), "fake frame: what is at the top of the window is the host's bar, not the guest's picture")
    check(page.evaluate("(() => { const s = getComputedStyle(document.getElementById('trust-frame')); return s.position === 'fixed' && s.zIndex === '2147483647' && s.pointerEvents === 'none'; })()"),
          "fake frame: the host's frame is the topmost layer and lets clicks through to the guest (it is only drawn)")
    check("PERSONAL" not in page.inner_text("#trust") and "WORK" in page.inner_text("#trust"), "fake frame: the bar text did not change")
    # the guest tries to cover the bar with a zoomed picture (the viewer's own zoom transform, as a hostile picture size would)
    page.evaluate("document.getElementById('screen').style.transform = 'translate(0px,-300px) scale(4)'")
    time.sleep(0.5)
    img = shot(page, "01-fake-frame-zoom")
    ok, bad = frame_ok(img)
    check(ok and near(img.getpixel((VW - 400, int(bar_h / 2))), RGB), "fake frame: a picture scaled far beyond its box is cut off at the picture area, the bar and frame stay")
    page.evaluate("document.getElementById('screen').style.transform = ''")
    # the guest paints exactly the size of the whole window
    page.evaluate("clearInterval(window.__guest)")
    page.evaluate(GUEST_JS, {"w": VW, "h": VH, "draw": fake.replace("1565c0", "ff00ff")})
    time.sleep(0.8)
    ok, bad = frame_ok(shot(page, "01-fake-frame-fullsize"))
    PROOF["fake_frame_page"] = ok
    check(ok, "fake frame: a picture as large as the window changes nothing about the real frame")

    # ------------------------------------------------------------------------------------------------------------------
    # 2. full screen
    page.click("#btn-full")
    time.sleep(1.0)
    fs = page.evaluate("document.fullscreenElement && document.fullscreenElement.tagName")
    check(fs == "HTML", f"full screen: the whole page goes full screen, not the picture (fullscreenElement={fs})")
    img = shot(page, "02-fullscreen")
    ok1, bad1 = frame_ok(img)
    check(ok1 and "WORK" in page.inner_text("#trust") and page.evaluate("document.getElementById('trust').getBoundingClientRect().height") > 10,
          f"full screen: bar and frame are still there ({bad1})")
    page.evaluate("document.exitFullscreen()")
    time.sleep(0.8)
    check(page.evaluate("!document.fullscreenElement"), "full screen: leaving full screen works")
    # the guest cannot make the browser go full screen by itself: no call exists, and a double click on its picture does nothing
    check(page.evaluate("document.getElementById('screen').controls") is False, "full screen: the picture has no browser controls (no full-screen button of its own)")
    page.dblclick("#screen")
    time.sleep(0.5)
    check(page.evaluate("!document.fullscreenElement"), "full screen: a double click in the guest's picture does not make anything full screen")
    check(page.evaluate("window.hxc.frameOk") is True, "full screen: the frame check is still satisfied")
    PROOF["fullscreen_page"] = True

    # ------------------------------------------------------------------------------------------------------------------
    # 3. cursor tricks
    def cur(m):
        return page.evaluate("(m) => { window.hxc.cursorMsg(m); return document.getElementById('screen').style.cursor; }", m)

    def shape(w, h, hx=0, hy=0, n=None):
        n = w * h * 4 if n is None else n
        return {"t": "shape", "w": w, "h": h, "hx": hx, "hy": hy, "bgra": base64.b64encode(b"\xff\x00\x00\xff" * (n // 4)).decode()}

    page.mouse.move(VW // 2, VH // 2)
    time.sleep(0.2)
    check("url(" in cur(shape(32, 32)), "cursor: an ordinary 32x32 guest cursor is used")
    check("url(" in cur(shape(64, 64, 63, 63)), "cursor: 64x64 (high-DPI size) is the largest one used")
    for what, m in (
        ("65x65", shape(65, 65)),
        ("128x128", shape(128, 128)),
        ("4096x4096", {"t": "shape", "w": 4096, "h": 4096, "hx": 0, "hy": 0, "bgra": "AAAA"}),
        ("hot spot outside", shape(16, 16, 16, 0)),
        ("negative hot spot", shape(16, 16, 0, -3)),
        ("data shorter than the size", shape(16, 16, 0, 0, n=16 * 16 * 4 - 4)),
        ("data longer than the size", shape(16, 16, 0, 0, n=16 * 16 * 4 + 4)),
        ("not an integer", {"t": "shape", "w": 16.5, "h": 16, "hx": 0, "hy": 0, "bgra": "AAAA"}),
        ("size as text", {"t": "shape", "w": "16", "h": "16", "hx": 0, "hy": 0, "bgra": "AAAA"}),
        ("not base64", {"t": "shape", "w": 2, "h": 2, "hx": 0, "hy": 0, "bgra": "!!!!"}),
        ("not a string", {"t": "shape", "w": 2, "h": 2, "hx": 0, "hy": 0, "bgra": {"x": 1}}),
    ):
        page.evaluate("window.hxc.cursorMsg(%s)" % json.dumps(shape(32, 32)))  # a good one first
        got = cur(m)
        check("url(" not in got, f"cursor: {what} -> the plain arrow, not the guest's image ({got[:40]!r})")
    # a 40 MB "image" is refused by its length before anything is decoded
    ms, got = page.evaluate("() => { const s = 'A'.repeat(40000000), t0 = performance.now(); window.hxc.cursorMsg({t:'shape', w:64, h:64, hx:0, hy:0, bgra:s}); return [performance.now() - t0, document.getElementById('screen').style.cursor]; }")
    check("url(" not in got and ms < 500, f"cursor: a 40 MB image is refused by its length, before anything is decoded ({ms:.1f} ms)")
    # near the edge of the picture the guest's image is not drawn (it could reach over the host's bar)
    page.evaluate("window.hxc.cursorMsg(%s)" % json.dumps(shape(32, 32)))
    box = page.evaluate("(() => { const r = document.getElementById('screen').getBoundingClientRect(); return [r.left, r.top, r.right, r.bottom]; })()")
    page.mouse.move(box[0] + 300, box[1] + 10)
    time.sleep(0.2)
    check("url(" not in page.evaluate("document.getElementById('screen').style.cursor"), "cursor: next to the top edge (under the host's bar) the plain arrow is used")
    page.mouse.move(box[0] + 5, box[3] - 5)
    time.sleep(0.2)
    check("url(" not in page.evaluate("document.getElementById('screen').style.cursor"), "cursor: next to the bottom-left corner the plain arrow is used")
    page.mouse.move((box[0] + box[2]) / 2, (box[1] + box[3]) / 2)
    time.sleep(0.2)
    check("url(" in page.evaluate("document.getElementById('screen').style.cursor"), "cursor: in the middle of the picture the guest's cursor is used again")
    # the guest hides its cursor
    page.evaluate("window.hxc.cursorMsg({t:'pos', x:5, y:5, on:false})")
    check(page.evaluate("document.getElementById('screen').style.cursor") == "none", "cursor: a hidden guest cursor only hides it over the picture")
    check(page.evaluate("getComputedStyle(document.getElementById('trust')).cursor") != "none", "cursor: the host's bar always has a visible cursor")
    # a flood of cursor images
    t0 = time.time()
    n = page.evaluate("(m) => { for (let i = 0; i < 20000; i++) window.hxc.cursorMsg(m); return window.hxc.cursorDropped; }", shape(32, 32))
    check(n > 19000 and time.time() - t0 < 5, f"cursor flood: 20000 images in a burst, {n} dropped, {time.time() - t0:.2f} s")
    check(page.evaluate("1 + 1") == 2 and not errors, f"cursor flood: the page still answers and had no script error ({errors[:2]})")
    ok, bad = frame_ok(shot(page, "03-cursor"))
    PROOF["cursor_page"] = ok
    check(ok, "cursor tricks: the frame is unchanged")

    # ------------------------------------------------------------------------------------------------------------------
    # 4. wrong size
    for w_, h_ in ((16, 16), (4, 2000), (8192, 16), (3840, 2160), (640, 480), (1, 1), (7, 7)):
        page.evaluate("clearInterval(window.__guest)")
        page.evaluate(GUEST_JS, {"w": w_, "h": h_, "draw": "x.fillStyle='#f0f'; x.fillRect(0,0,w,h); x.fillStyle='#0ff'; x.fillRect(0,0,w/2,h/2);"})
        time.sleep(0.5)
        ok, bad = frame_ok(shot(page, f"04-size-{w_}x{h_}"))
        check(ok and page.evaluate("window.hxc.frameWatch(), window.hxc.frameOk"), f"wrong size: a {w_}x{h_} picture: frame intact ({bad})")
    for m in (
        {"t": "layout", "width": 0, "height": 0},
        {"t": "layout", "width": -5, "height": 10},
        {"t": "layout", "width": 1e12, "height": 1e12},
        {"t": "layout"},
        {"t": "layout", "width": "huge", "height": None},
        {"t": "source", "video": "guest", "width": 0, "height": 0},
        {"t": "guest-size", "ok": False, "width": 99999, "height": 99999},
    ):
        page.evaluate("(m) => window.hxc.ctlMsg(m)", m)
    page.mouse.move(300, 300)
    page.mouse.down()
    page.mouse.up()
    check(not errors, f"wrong size: odd size announcements and a click on them cause no script error ({errors[:2]})")
    check(page.evaluate("document.getElementById('hint').textContent").startswith("The guest switched"), "wrong size: a size the host refuses is announced in the host's own area")
    ok, bad = frame_ok(shot(page, "04-size-odd-layouts"))
    PROOF["wrong_size_page"] = ok
    check(ok, "wrong size: the frame is unchanged")

    # ------------------------------------------------------------------------------------------------------------------
    # 5. the host's question: drawn outside the picture, answered only by a real click on the host's own buttons
    page.evaluate("window.hxc.ctlMsg({t:'ask', id:'0123456789abcdef', dir:'out', kind:'clipboard', summary:'text, 3 characters', preview:'<img src=x onerror=alert(1)>'})")
    page.wait_for_timeout(300)
    box_ask = page.evaluate("(() => { const r = document.getElementById('ask').getBoundingClientRect(); return [r.top, r.bottom, r.height]; })()")
    wrap_top = page.evaluate("document.getElementById('wrap').getBoundingClientRect().top")
    check(box_ask[2] > 20 and box_ask[1] <= wrap_top + 1, f"ask: the question is above the guest's picture, in the host's area ({box_ask}, picture starts at {wrap_top})")
    q = page.inner_text("#ask")
    check("WORK" in q and "copy text to your clipboard" in q and "3 characters" in q, f"ask: the sentence names the domain by the host's label ({q[:120]!r})")
    check(page.locator("#ask img").count() == 0 and "<img" in page.inner_text("#ask pre"), "ask: the preview is plain text, markup is not interpreted")
    check(page.evaluate("document.activeElement.textContent") == "Deny", "ask: the focus is on Deny")
    check(page.evaluate("getComputedStyle(document.getElementById('ask')).borderLeftColor") == "rgb(21, 101, 192)", "ask: the box carries the domain's colour")
    # a fake question drawn by the guest in its picture is only pixels: clicking it sends the click to the guest, never an answer
    page.evaluate("clearInterval(window.__guest)")
    page.evaluate(GUEST_JS, {"w": VW, "h": VH, "draw": "x.fillStyle='#222'; x.fillRect(0,0,w,h); x.fillStyle='#4caf50'; x.fillRect(100,100,200,60); x.fillStyle='#fff'; x.font='30px sans-serif'; x.fillText('Allow', 150, 140);"})
    page.wait_for_timeout(600)
    n0 = len(asks)
    page.mouse.click(200, int(wrap_top) + 100 + 30)
    page.wait_for_timeout(400)
    check(len(asks) == n0 and page.locator("#ask").is_visible(), "ask: clicking an 'Allow' the guest drew changes nothing")
    page.locator("#ask button.allow").click()
    got = wait_answers(page, asks, n0 + 1)
    a = asks[-1] if asks else {"url": "", "body": "null", "csrf": ""}
    check(got == 1 and a["url"].endswith("/hxc/asks/0123456789abcdef") and json.loads(a["body"]) == {"answer": "allow"} and a["csrf"], f"ask: Allow sends the answer with the session's CSRF token ({a['url'][-40:]}, {a['body']})")
    check(page.locator("#ask").is_hidden(), "ask: the box closes after the answer")
    page.evaluate("window.hxc.ctlMsg({t:'ask', id:'aaaaaaaaaaaaaaaa', dir:'in', kind:'file', summary:'upload a file into this domain, 10 bytes', preview:'a.txt'})")
    page.wait_for_timeout(200)
    # the focus is NOT on the box: the page moves it to the picture when the media connects (a late connect under load did this to
    # run 66263), and a click on the picture does too. Escape must still be a no, and must not reach the guest.
    page.evaluate("document.querySelector('video').focus()")
    n_before = len(asks)
    pre = page.evaluate("({open: window.hxc.asks.length, hidden: document.getElementById('ask').hidden, active: document.activeElement.tagName, focus: document.hasFocus(), vis: document.visibilityState})")
    page.keyboard.press("Escape")
    got = wait_answers(page, asks, n_before + 1)
    last = asks[-1] if asks else {"url": "", "body": "null"}
    check(got == 1 and json.loads(last["body"]) == {"answer": "deny"} and last["url"].endswith("aaaaaaaaaaaaaaaa"),
          f"ask: Escape is a no ({got} answers, last {last['url'][-20:]} {last['body']}, before: {pre}, after: {page.evaluate('window.hxc.asks.length')})")
    check(page.locator("#ask").is_hidden(), "ask: Escape with the focus on the picture closes the question")
    n_ans = len(asks)
    page.keyboard.press("Escape")
    page.wait_for_timeout(300)
    check(len(asks) == n_ans, "ask: Escape with no question open answers nothing")
    # a flood of questions: at most four wait, the rest is dropped
    page.evaluate("for (let i = 0; i < 5000; i++) window.hxc.ctlMsg({t:'ask', id:(0x10000000+i).toString(16)+'0000000000000000', dir:'out', kind:'clipboard', summary:'x'.repeat(100000), preview:'y'.repeat(100000)})")
    n = page.evaluate("window.hxc.asks.length")
    check(n <= 4 and page.evaluate("document.getElementById('ask').textContent.length") < 2000, f"flood: 5000 questions -> {n} waiting, the box stays small")
    bad_ids = page.evaluate("window.hxc.ctlMsg({t:'ask', id:'<script>', dir:'out', kind:'clipboard'}), window.hxc.asks.length")
    check(bad_ids <= 4, "flood: a question with a malformed id is dropped")
    # a flood of copied text and of refusals
    t0 = time.time()
    page.evaluate("(() => { const big = 'z'.repeat(1000000); for (let i = 0; i < 300; i++) window.hxc.clipMsg({t:'text', text: big}); for (let i = 0; i < 20000; i++) window.hxc.ctlMsg({t:'denied', what:'clipboard', why:'policy'}); })()")
    check(time.time() - t0 < 20 and page.evaluate("1 + 1") == 2, "flood: 300 MB of copied text and 20000 refusals are taken without trouble")
    check(page.evaluate("window.hxc.denied.length") <= 100 and page.evaluate("document.getElementById('status').textContent.length") < 2000, "flood: the list of refusals and the status line stay bounded")
    page.evaluate("window.hxc.asks.length = 0; document.getElementById('ask').hidden = true; document.getElementById('ask').replaceChildren()")
    ok, bad = frame_ok(shot(page, "05-flood"))
    PROOF["flood_page"] = ok and not errors
    check(ok and not errors, f"flood: frame unchanged, no script error ({errors[:2]})")
    PROOF["ask_dialog_page"] = True

    # ------------------------------------------------------------------------------------------------------------------
    # 6. fail closed: if the frame is ever not drawn, the picture is hidden
    for what, js in (
        ("removed", "document.getElementById('trust-frame').remove()"),
    ):
        ctx2, pg2, err2, _ = new_page(WID)
        pg2.evaluate(GUEST_JS, {"w": 400, "h": 300, "draw": "x.fillStyle='#fff'; x.fillRect(0,0,w,h)"})
        pg2.evaluate(js)
        time.sleep(1.6)
        check(pg2.evaluate("document.getElementById('screen').style.visibility") == "hidden" and pg2.evaluate("window.hxc.frameOk") is False,
              f"fail closed: the frame {what} -> the picture is hidden")
        ctx2.close()
    for what, js in (
        ("recoloured", "document.getElementById('trust-frame').style.borderColor = '#2e7d32'"),
        ("thinned", "document.getElementById('trust-frame').style.borderWidth = '1px'"),
        ("faded", "document.getElementById('trust-frame').style.opacity = '0.2'"),
        ("shrunk", "document.getElementById('trust-frame').style.inset = '30px'"),
        ("bar hidden", "document.getElementById('trust').style.display = 'none'"),
    ):
        ctx2, pg2, err2, _ = new_page(WID)
        pg2.evaluate(js)
        time.sleep(1.6)
        check(pg2.evaluate("document.getElementById('screen').style.visibility") == "hidden", f"fail closed: the frame/bar {what} -> the picture is hidden")
        ctx2.close()
    PROOF["frame_fails_closed_page"] = True

    # ------------------------------------------------------------------------------------------------------------------
    # 7. the vault looks different, the plain VM too
    ctx3, pg3, err3, _ = new_page(VID)
    t = pg3.inner_text("#trust")
    check("VAULT" in t and "black" in t, f"vault: its own text and colour name ({t!r})")
    ok, bad = frame_ok(shot(pg3, "07-vault"), rgb=(0x21, 0x21, 0x21))
    check(ok, f"vault: frame in the vault colour ({bad})")
    ctx3.close()
    ctx.close()
    browser.close()

# the page for the domain can be reached by a user with VM.Console only; the answer route needs a login
req = urllib.request.Request(f"{BASE}/api/console/{WID}/hxc/asks/0123456789abcdef", data=b'{"answer":"allow"}', method="POST", headers={"Content-Type": "application/json"})
try:
    st = urllib.request.urlopen(req, context=CTX).status
except urllib.error.HTTPError as e:
    st = e.code
check(st in (401, 403), f"the answer route refuses a caller without a login ({st})")
st, _ = call("POST", f"/console/{WID}/hxc/asks/0123456789abcdef", {"answer": "maybe"}, ok=None)
check(st in (400, 422), f"the answer route refuses an answer that is not allow/deny ({st})")
st, _ = call("POST", f"/console/{WID}/hxc/asks/0123456789abcdef", {"answer": "allow"}, ok=None)
check(st == 404, f"an answer to a question that does not exist is a 404 ({st})")

print(json.dumps(PROOF))
open(f"{OUT}/proof.json", "w").write(json.dumps(PROOF))
need = {"fake_frame_page", "fullscreen_page", "cursor_page", "wrong_size_page", "flood_page", "ask_dialog_page", "frame_fails_closed_page"}
check(need <= set(k for k, v in PROOF.items() if v), "all page-level hostile-guest checks passed")
