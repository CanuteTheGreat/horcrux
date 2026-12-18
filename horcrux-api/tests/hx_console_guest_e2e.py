#!/usr/bin/env python3
"""Horcrux Console C2b end to end: guest tools in real Windows and Linux VMs,
viewed through the node's WebRTC client in headless Chromium. Driven by
hx_console_guest_e2e.sh (API server, images, playwright).

Windows (HXG_WIN_IMAGE: Windows 11 with virtio-win + QEMU guest agent, no
Horcrux tools; ci/windows-test-image.py):
  * VM created through the API (q35, OVMF Secure Boot, TPM, guest agent,
    HDA sound), its disk imported with POST /vms/:id/import-disk;
  * the guest tools CD is attached by the node; opening a viewer makes the
    node install the MSI through the guest agent (automatic install) and the
    running session switches to the tools without reconnecting;
  * the browser shows the guest-encoded stream (session stats video_source
    "guest", guest_encoder), through the real virtio-serial port;
  * absolute pointer + buttons (rubber-band selection on the desktop),
    raw relative motion through the tools, keyboard into the Run box with the
    keystroke-to-picture latency, clipboard guest -> browser and browser ->
    guest, resize through the tools, audio (Opus track packets) when the
    tools report audio.
Linux (HXG_LINUX_IMAGE: Debian with FFmpeg + qemu-guest-agent; ci/linux-test-image.py):
  * POST /vms/:id/console/guest-tools/install (the UI button's action):
    the node installs the .deb from the tools CD with apt and starts the
    systemd service; RBAC (a view-only user gets 403) and audit;
  * the browser shows the guest-encoded stream; a keystroke reaches the
    guest and its picture comes back (latency); the UI's guest tools bar.
Results: `ok - ...` / `FAIL ...`, `LATENCY {...}` lines, OUT/guest-e2e.json.
"""
import json
import os
import ssl
import subprocess
import statistics
import sys
import time
import urllib.error
import urllib.request

BASE = os.environ.get("HXC_BASE", "https://127.0.0.1:8006")
OUT = os.environ.get("HXC_OUT", "/tmp/hxg-e2e")
IMAGES = os.environ["HXG_IMAGES"]  # <data>/images
WIN = os.environ.get("HXG_WIN_IMAGE", "")
LIN = os.environ.get("HXG_LINUX_IMAGE", "")
TOOLS_ISO = os.environ["HXG_TOOLS_ISO"]
ONLY = os.environ.get("HXG_ONLY", "")  # windows | linux | linux-multimon | usb | "" (all configured)
# the autologon account of the Windows test image (ci/windows-test/autounattend.xml)
WIN_USER = os.environ.get("HXG_WIN_USER", "hxci")
CTX = ssl.create_default_context()
CTX.check_hostname = False
CTX.verify_mode = ssl.CERT_NONE
RESULTS = {}
FAILS = []
os.makedirs(OUT, exist_ok=True)


def call(method, path, body=None, token=None, ok=(200, 201, 202, 204), timeout=600):
    data = None if body is None else json.dumps(body).encode()
    req = urllib.request.Request(BASE + "/api" + path, data=data, method=method)
    req.add_header("Content-Type", "application/json")
    if token:
        req.add_header("Authorization", "Bearer " + token)
    try:
        with urllib.request.urlopen(req, context=CTX, timeout=timeout) as r:
            status, text = r.status, r.read().decode()
    except urllib.error.HTTPError as e:
        status, text = e.code, e.read().decode()
    if ok is not None and status not in ok:
        raise SystemExit(f"FAIL {method} {path} -> {status}: {text[:500]}")
    try:
        return status, json.loads(text) if text else None
    except ValueError:
        return status, text


def check(cond, what, fatal=True):
    if not cond:
        FAILS.append(what)
        print("FAIL " + what, flush=True)
        if fatal:
            dump()
            raise SystemExit(1)
        return False
    print("ok -", what, flush=True)
    return True


def dump():
    RESULTS["fails"] = FAILS
    with open(f"{OUT}/guest-e2e.json", "w") as f:
        json.dump(RESULTS, f, indent=1)


def login(user, pw):
    _, r = call("POST", "/auth/login", {"username": user, "password": pw}, ok=(200,))
    return r.get("ticket") or r.get("token")


def latency_summary(name, values):
    v = [x for x in values if x is not None]
    if not v:
        return None
    v.sort()
    d = {"samples": len(v), "median_ms": round(statistics.median(v), 1),
         "p90_ms": round(v[min(len(v) - 1, int(len(v) * 0.9))], 1),
         "min_ms": round(min(v), 1), "max_ms": round(max(v), 1)}
    print("LATENCY " + json.dumps({name: d}), flush=True)
    RESULTS[name] = d
    return d


ADMIN = login("admin", "admin")

# ---------------------------------------------------------------- settings
if ONLY != "usb":
    _, s = call("GET", "/console/settings", token=ADMIN)
    s.update(guest_tools=True, guest_tools_auto_install=True, guest_tools_iso=TOOLS_ISO,
             guest_tools_retry_secs=3, guest_tools_wait_ms=2000, audio=True)
    s["desktop"] = dict(s["desktop"], guest_capture=True)
    _, s = call("PUT", "/console/settings", s, token=ADMIN)
    check(s["guest_tools_iso"] == TOOLS_ISO and s["guest_tools_retry_secs"] == 3,
          "console settings: guest tools CD, automatic install, in-session retry (3 s)")


def make_vm(vm_id, image, hw, memory, cpus, sound="none", video="std"):
    call("POST", f"/vms/{vm_id}/stop", token=ADMIN, ok=None)
    call("DELETE", f"/vms/{vm_id}", token=ADMIN, ok=None)
    call("POST", "/vms", {
        "id": vm_id, "name": vm_id, "hypervisor": "qemu", "architecture": "x86_64",
        "cpus": cpus, "memory": memory, "disk_size": hw.pop("disk_size"), "status": "stopped",
        "display": {"protocol": "vnc", "video": video, "sound": sound},
        "hardware": hw,
    }, token=ADMIN)
    t = time.time()
    _, vm = call("POST", f"/vms/{vm_id}/import-disk", {"source": image}, token=ADMIN, timeout=1800)
    check(vm.get("id") == vm_id, f"{vm_id}: disk imported through the API ({time.time() - t:.0f} s)")
    call("POST", f"/vms/{vm_id}/start", token=ADMIN, ok=(200, 202))


def tools_status(vm_id, token=None):
    return call("GET", f"/vms/{vm_id}/console/guest-tools", token=token or ADMIN)[1]


def wait_agent(vm_id, secs):
    end = time.time() + secs
    st = {}
    while time.time() < end:
        st = tools_status(vm_id)
        if st.get("guest_agent"):
            return st
        time.sleep(10)
    return st


def session_stats(vm_id):
    _, ss = call("GET", f"/console/{vm_id}/hxc/sessions", token=ADMIN)
    return ss[0]["stats"] if ss else {}


from playwright.sync_api import sync_playwright  # noqa: E402


def login_context(browser, user, pw):
    ctx = browser.new_context(ignore_https_errors=True, viewport={"width": 1280, "height": 900},
                              permissions=["clipboard-read", "clipboard-write"])
    r = ctx.request.post(BASE + "/api/auth/login", data={"username": user, "password": pw})
    assert r.ok, f"browser login {user}: {r.status}"
    return ctx


def open_console(ctx, vm_id, name):
    page = ctx.new_page()
    page.on("pageerror", lambda e: print(f"[{name} pageerror] {e}", flush=True))
    page.goto(f"{BASE}/api/console/{vm_id}/hxc")
    page.wait_for_function("window.hxc && (window.hxc.state === 'connected' || window.hxc.state === 'failed')",
                           timeout=90000)
    if page.evaluate("window.hxc.state") != "connected":
        page.screenshot(path=f"{OUT}/{name}-failed.png")
        check(False, f"{name}: console connects ({page.evaluate('window.hxc.lastError')})")
    page.wait_for_function("window.hxc.framesDecoded > 3", timeout=90000)
    return page


def wait_guest_video(page, vm_id, name, secs):
    end = time.time() + secs
    last = None
    while time.time() < end:
        src = page.evaluate("window.hxc.videoSource || null")
        gt = page.evaluate("window.hxc.guestTools || null")
        if gt != last:
            print(f"   {name}: guest tools {gt}", flush=True)
            last = gt
        if src == "guest":
            return True
        time.sleep(3)
    page.screenshot(path=f"{OUT}/{name}-no-guest-video.png")
    return False


def region_trial(page, x, y, action, timeout=10, size=64):
    if x is None:
        page.evaluate("window.hxc.watchRegion(0,0,window.hxc.guest.width,window.hxc.guest.height)")
    else:
        page.evaluate(f"window.hxc.watchRegion({x - size // 2},{y - size // 2},{size},{size})")
    page.evaluate(action)
    end = time.time() + timeout
    while time.time() < end:
        v = page.evaluate("window.hxc.regionChangeMs")
        if v is not None:
            return v
        time.sleep(0.03)
    page.evaluate("window.hxc.watch = null")
    return None


def key(code):
    return f"window.hxc.sendKey('{code}', true); window.hxc.sendKey('{code}', false);"


def combo(*codes):
    down = "".join(f"window.hxc.sendKey('{c}', true);" for c in codes)
    up = "".join(f"window.hxc.sendKey('{c}', false);" for c in reversed(codes))
    return down + up


def quiet(page, ms=1500, secs=30):
    end = time.time() + secs
    while time.time() < end:
        if page.evaluate("performance.now() - (window.hxc.lastChangeAt || 0)") > ms:
            return True
        time.sleep(0.2)
    return False


KEYCODE = {c: "Key" + c.upper() for c in "abcdefghijklmnopqrstuvwxyz"}
KEYCODE.update({str(d): "Digit" + str(d) for d in range(10)})
KEYCODE.update({" ": "Space", "-": "Minus", ".": "Period", "/": "Slash", "\n": "Enter"})


def type_text(page, text, measure=None, gap=0.12):
    for ch in text:
        act = key(KEYCODE[ch])
        if measure is not None and ch not in " \n":
            measure.append(region_trial(page, None, None, act, timeout=5))
        else:
            page.evaluate(act)
        time.sleep(gap)


def audio_stats(page):
    return page.evaluate("""async () => {
        const st = await window.hxc.pc.getStats(); let r = null;
        st.forEach(s => { if (s.type === 'inbound-rtp' && s.kind === 'audio')
            r = {packets: s.packetsReceived || 0, energy: s.totalAudioEnergy || 0, level: s.audioLevel || 0}; });
        return r; }""")


def video_stats(page):
    return page.evaluate("""async () => {
        const st = await window.hxc.pc.getStats(); let r = null;
        st.forEach(s => { if (s.type === 'inbound-rtp' && s.kind === 'video')
            r = {frames: s.framesDecoded, w: s.frameWidth, h: s.frameHeight, codec: s.codecId}; });
        return r; }""")


# ------------------------------------------------------------------ Windows
def windows(browser):
    vm = "hxg-win"
    make_vm(vm, WIN, {
        "disk_size": 64, "nets": [], "boot": ["disk"], "machine": "q35", "firmware": "ovmf",
        "secure_boot": True, "tpm": True, "guest_agent": True, "cpu_type": "host",
    }, memory=4096, cpus=4, sound="ich9-intel-hda", video="virtio")
    t0 = time.time()
    st = wait_agent(vm, 600)
    check(st.get("guest_agent"), f"windows: guest agent answers {time.time() - t0:.0f} s after start ({st.get('guest_os')})")
    check(st.get("tools_cd") and st.get("tools_port") and not st.get("in_use"),
          "windows: the node attached the guest tools CD and the guest-tools port; no tools yet")
    time.sleep(45)  # autologon + desktop
    admin = login_context(browser, "admin", "admin")
    page = open_console(admin, vm, "windows")
    t1 = time.time()
    got = wait_guest_video(page, vm, "windows", 600)
    page.screenshot(path=f"{OUT}/windows-guest-video.png")
    gts = page.evaluate("window.hxc.guestTools || null")
    check(got, f"windows: the node installed the guest tools through the guest agent and the open session "
               f"switched to the guest-encoded stream after {time.time() - t1:.0f} s ({gts})")
    st = tools_status(vm)
    check((st.get("last_install") or {}).get("state") == "installed" and st["last_install"]["by"] == "auto",
          f"windows: install recorded as automatic ({(st.get('last_install') or {}).get('report', {}).get('message')})")
    time.sleep(4)
    stats = session_stats(vm)
    RESULTS["windows_session"] = stats
    check(stats.get("video_source") == "guest" and stats.get("guest_encoder"),
          f"windows: session stats video_source=guest, guest_encoder={stats.get('guest_encoder')}, "
          f"tools={stats.get('guest_tools')}, guest encode {stats.get('guest_encode_ms')} ms")
    hello = page.evaluate("window.hxc.hello")
    check(hello.get("guest_tools") and hello.get("clipboard") and hello.get("resize") and hello.get("relative"),
          f"windows: the session re-announced the tools' channels (clipboard/resize/relative) to the client")
    g = page.evaluate("window.hxc.guest")
    vs = video_stats(page)
    RESULTS["windows_video"] = {"guest": g, "rtp": vs}
    print(f"   windows video {g} {vs}", flush=True)

    # keyboard: typed into the Run box's text field, with latency. Not
    # Notepad: Windows 11's Store Notepad opens a "saves your progress" tip
    # on its first start that takes the keyboard, and on a slow guest
    # "notepad<Enter>" could reach the Run box before or after it was ready,
    # so the test passed or failed by timing. The Run box is a classic Win32
    # edit field with the focus as soon as it shows.
    page.evaluate(combo("MetaLeft", "KeyR"))
    time.sleep(4)
    quiet(page, 1500, 20)
    lat = []
    typed = "hxc2b windows keys 42"
    type_text(page, typed, measure=lat, gap=0.25)
    page.screenshot(path=f"{OUT}/windows-typed.png")
    check(len([x for x in lat if x is not None]) >= len(typed.replace(" ", "")) // 2,
          f"windows: keystrokes reach the Run box and come back in the guest-encoded picture "
          f"({len([x for x in lat if x is not None])}/{len(typed.replace(' ', ''))})", fatal=False)
    latency_summary("windows_guest_encoded_key_to_picture", lat)
    # clipboard guest -> browser: select all + copy in the Run box
    page.evaluate("window.hxc.guestClipboard = null")
    page.evaluate(combo("ControlLeft", "KeyA"))
    time.sleep(0.5)
    page.evaluate(combo("ControlLeft", "KeyC"))
    end = time.time() + 15
    while time.time() < end and not page.evaluate("window.hxc.guestClipboard"):
        time.sleep(0.3)
    gc = page.evaluate("window.hxc.guestClipboard")
    check(gc is not None and typed in gc, f"windows: guest clipboard reaches the browser ({gc!r})", fatal=False)
    # browser -> guest: paste over the selection, copy it back
    # (the tools never echo what the browser set, so the text cut back is
    # the pasted text plus typed characters)
    sent = "from the browser 7"
    page.evaluate(f"window.hxc.sendClipboard({json.dumps(sent)})")
    time.sleep(1.5)
    page.evaluate(combo("ControlLeft", "KeyA"))
    time.sleep(0.3)
    page.evaluate(combo("ControlLeft", "KeyV"))
    time.sleep(1)
    type_text(page, " ok")
    time.sleep(0.5)
    page.evaluate("window.hxc.guestClipboard = null")
    page.evaluate(combo("ControlLeft", "KeyA"))
    time.sleep(0.3)
    page.evaluate(combo("ControlLeft", "KeyX"))
    end = time.time() + 15
    while time.time() < end and not page.evaluate("window.hxc.guestClipboard"):
        time.sleep(0.3)
    back = page.evaluate("window.hxc.guestClipboard")
    check(back is not None and sent + " ok" in back,
          f"windows: browser clipboard reaches the guest (pasted into the Run box, cut back: {back!r})", fatal=False)
    stats = session_stats(vm)
    RESULTS["windows_clipboard"] = {"in": stats.get("clipboard_in"), "out": stats.get("clipboard_out")}

    # absolute pointer + buttons: a rubber band on the desktop
    # (the Run box closed first, then Win+D shows the desktop)
    page.evaluate(key("Escape"))
    time.sleep(1)
    page.evaluate(combo("MetaLeft", "KeyD"))
    time.sleep(2)
    quiet(page, 1500, 20)
    abs_ms = None
    for _ in range(3):
        page.evaluate("window.hxc.move(300, 300)")
        time.sleep(0.5)
        page.evaluate("window.hxc.press(300, 300, 0)")
        time.sleep(0.3)
        abs_ms = region_trial(page, 420, 420, "window.hxc.move(520, 520)", timeout=15, size=200)
        page.evaluate("window.hxc.release(0)")
        if abs_ms is not None:
            break
        quiet(page, 1500, 10)
    check(abs_ms is not None, f"windows: absolute pointer + left button reach Windows (selection rectangle drawn, "
                              f"{abs_ms} ms to the picture)", fatal=False)
    # raw relative motion through the tools while the button is held
    quiet(page)
    page.evaluate("window.hxc.move(200, 200); window.hxc.press(200, 200, 0)")
    time.sleep(0.3)
    rel = []
    for _ in range(4):
        rel.append(region_trial(page, None, None, "window.hxc.relMove(60, 40)", timeout=5))
        time.sleep(0.3)
    page.evaluate("window.hxc.release(0)")
    stats = session_stats(vm)
    check(any(r is not None for r in rel) and stats.get("pointer_in", 0) > 0,
          f"windows: raw relative motion through the guest tools grows the selection ({rel})", fatal=False)
    page.evaluate(key("Escape"))

    # resize through the tools
    for (w, h) in ((1280, 720), (1280, 1024), (1024, 768)):
        page.evaluate("window.hxc.guestLayout = null")
        page.evaluate(f"window.hxc.resize({w}, {h})")
        end = time.time() + 20
        lay = None
        while time.time() < end:
            lay = page.evaluate("window.hxc.guestLayout")
            if lay:
                break
            time.sleep(0.5)
        end = time.time() + 15
        while time.time() < end:
            vs = video_stats(page) or {}
            if vs.get("w") == w and vs.get("h") == h:
                break
            time.sleep(0.5)
        g = page.evaluate("window.hxc.guest")
        print(f"   windows resize {w}x{h}: layout {lay} decoded {vs} client {g}", flush=True)
        if vs.get("w") == w and vs.get("h") == h and g.get("width") == w:
            check(True, f"windows: resize through the guest tools: the guest switched to {w}x{h} and the "
                        f"guest-encoded stream follows ({lay})")
            RESULTS["windows_resize"] = {"asked": [w, h], "layout": lay, "decoded": vs, "client": g}
            break
    else:
        check(False, "windows: resize through the guest tools", fatal=False)

    # audio (when the tools report it)
    if hello.get("audio"):
        a0 = audio_stats(page)
        time.sleep(5)
        a1 = audio_stats(page)
        RESULTS["windows_audio"] = {"before": a0, "after": a1}
        check(a1 and a1["packets"] > (a0 or {}).get("packets", 0) and a1["packets"] > 100,
              f"windows: the browser receives the guest's Opus audio track ({a0} -> {a1})", fatal=False)
    else:
        check(False, "windows: the guest tools report audio (WASAPI loopback)", fatal=False)

    def win_sha(rel):
        r = gexec(vm, "powershell.exe", ["-NoProfile", "-Command",
                  f"(Get-FileHash -Algorithm SHA256 -LiteralPath (Join-Path $env:PUBLIC '..\\{WIN_USER}\\{rel}')).Hash.ToLower()"])
        return (r.get("stdout") or "").strip() or None

    def win_prep():
        return gexec(vm, "powershell.exe", ["-NoProfile", "-Command",
                     f"$h = Join-Path $env:PUBLIC '..\\{WIN_USER}'; New-Item -ItemType Directory -Force (Join-Path $h 'Downloads'),(Join-Path $h 'docs') | Out-Null; "
                     "$b = New-Object byte[] 1048589; (New-Object Random 7).NextBytes($b); [IO.File]::WriteAllBytes((Join-Path $h 'docs\\report.txt'), $b)"])

    def win_print():
        # The guest agent runs as SYSTEM in session 0: Out-Printer (System.Drawing) rejects the
        # queue there (InvalidPrinterException, run 13041) although the spooler has it, so try the
        # GDI route (notepad /pt, which opens the queue by name) when it does, and say what the
        # guest has so a real "no printer" is visible in the failure.
        return gexec(vm, "powershell.exe", ["-NoProfile", "-Command",
                     "$ErrorActionPreference = 'Continue'; $p = Join-Path $env:TEMP 'p.txt'; "
                     "Set-Content -Path $p -Value 'Horcrux Console print test'; "
                     "$d = (whoami) + ' | spooler ' + (Get-Service Spooler).Status + ' | drivers ' + ((Get-PrinterDriver | ForEach-Object { $_.Name }) -join ',') + ' | ' + ((Get-Printer | ForEach-Object { $_.Name + '/' + $_.DriverName + '/' + $_.PortName + '/' + $_.PrinterStatus }) -join '; ') + ' | feature ' + ((Get-WindowsOptionalFeature -Online -FeatureName Printing-PrintToPDFServices-Features -ErrorAction SilentlyContinue).State); "
                     "if (-not (Get-Printer -Name Horcrux -ErrorAction SilentlyContinue)) { try { Add-PrinterDriver -Name 'Microsoft Print To PDF' -ErrorAction Stop; $d += ' | Add-PrinterDriver ok' } catch { $d += ' | Add-PrinterDriver: ' + $_.Exception.Message }; "
                     "$d += ' | services ' + ((Get-Service | Where-Object { $_.Name -like '*orcrux*' } | ForEach-Object { $_.Name + '=' + $_.Status }) -join ',') + ' | inf ' + ((Get-ChildItem C:\\Windows\\System32\\DriverStore\\FileRepository -Filter 'prnms009*' -ErrorAction SilentlyContinue | ForEach-Object { $_.Name }) -join ',') + ' | ' + ((Get-WindowsDriver -Online -ErrorAction SilentlyContinue | Where-Object { $_.OriginalFileName -like '*prnms009*' } | ForEach-Object { $_.Driver }) -join ',') }; "
                     "$ok = $false; "
                     "try { Get-Content $p | Out-Printer -Name Horcrux -ErrorAction Stop; $ok = $true } catch { $d += ' | Out-Printer: ' + $_.Exception.GetType().Name } "
                     "if (-not $ok) { $n = Start-Process -FilePath notepad.exe -ArgumentList '/pt', $p, 'Horcrux' -PassThru; "
                     "if ($n.WaitForExit(60000)) { $ok = $true } else { $d += ' | notepad /pt timed out'; $n.Kill() } } "
                     "Write-Output $d; if (-not $ok) { exit 1 }"], 120)
    files_e2e(page, admin, vm, "windows", win_sha, win_prep, win_print)
    stats = session_stats(vm)
    RESULTS["windows_session_end"] = stats
    print("   windows session " + json.dumps(stats), flush=True)
    page.close()
    # the native desktop client (headless): dynamic resolution and the clipboard against the Windows guest.
    # One session at a time holds the guest tools port, so the browser's is ended first.
    desk = os.environ.get("HXG_DESKTOP_BIN", "")
    if desk:
        for _ in range(12):
            _, left = call("GET", f"/console/{vm}/hxc/sessions", token=ADMIN, ok=None)
            left = left if isinstance(left, list) else []
            for x in left:
                if x.get("id"):
                    call("DELETE", f"/console/{vm}/hxc/sessions/{x['id']}", token=ADMIN, ok=None)
            if not left:
                break
            time.sleep(5)
        sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
        from hx_console_desktop_sync import desktop_sync_e2e
        desktop_sync_e2e(check, RESULTS, OUT, BASE, vm, desk, "admin", open_box="MetaLeft+KeyR", name="windows desktop")
    else:
        print("note - HXG_DESKTOP_BIN not set: the desktop client's resize/clipboard checks did not run", flush=True)
    admin.close()
    call("POST", f"/vms/{vm}/stop", token=ADMIN, ok=None)



# ------------------------------------------------------------ files (C5)
def gexec(vm_id, path, args, timeout=60, ok=(200,)):
    code, r = call("POST", f"/vms/{vm_id}/guest-exec", {"path": path, "args": args, "timeout_secs": timeout},
                   token=ADMIN, ok=None, timeout=timeout + 30)
    if code not in ok:
        return {"exit_code": None, "stdout": "", "stderr": f"HTTP {code}: {r}"}
    return r


def page_sha(page, js_blob):
    """sha256 (hex) of a Blob the page holds."""
    return page.evaluate("async (b) => { const d = await crypto.subtle.digest('SHA-256', await b.arrayBuffer());"
                         " return [...new Uint8Array(d)].map(x => x.toString(16).padStart(2, '0')).join(''); }",
                         js_blob)


def wait_js(page, expr, secs, every=0.3):
    end = time.time() + secs
    while time.time() < end:
        v = page.evaluate(expr)
        if v:
            return v
        time.sleep(every)
    return page.evaluate(expr)


def files_e2e(page, ctx, vm, name, guest_sha, guest_prep, print_cmd):
    """File/drive transfer and the guest printer through the browser client
    (real UI: Files button, panel, file chooser, list click = download).
    guest_sha(relpath) -> sha256 of the file in the guest's file root;
    guest_prep() creates Downloads/ and docs/report.txt (1 MiB + 13 bytes);
    print_cmd() prints a text file to the Horcrux printer in the guest."""
    import hashlib
    hello = wait_js(page, "window.hxc.hello && window.hxc.hello.files ? window.hxc.hello : null", 60)
    check(bool(hello and hello.get("files")),
          f"{name}: the session offers files (VM.Console.Files + guest tools files cap; print={(hello or {}).get('print')})")
    prep = guest_prep()
    check(prep.get("exit_code") == 0, f"{name}: test files created in the guest through the guest agent "
                                      f"({prep.get('stderr', '')[-200:]!r})")
    # the Files button and panel
    page.click("#btn-files")
    listing = wait_js(page, "window.hxc.files.entries.length ? window.hxc.files.entries.map(e => e.name + (e.dir ? '/' : '')) : null", 20)
    root = page.evaluate("window.hxc.files.root")
    check(bool(listing) and "Downloads/" in listing and "docs/" in listing,
          f"{name}: the Files panel lists the guest's file root {root!r}: {listing}")
    page.screenshot(path=f"{OUT}/{name}-files-panel.png")
    # into Downloads, then upload through the real file chooser
    page.evaluate("window.hxc.files.list('Downloads')")
    wait_js(page, "window.hxc.files.path === 'Downloads'", 10)
    data = os.urandom(3 * 1024 * 1024 + 4321)
    want = hashlib.sha256(data).hexdigest()
    up_name = f"hxc5 upload {name}.bin"
    local = os.path.join(OUT, up_name)
    open(local, "wb").write(data)
    t0 = time.time()
    page.set_input_files("#files-input", local)
    done = wait_js(page, f"window.hxc.files.done.find(d => d.up && d.name === {json.dumps(up_name)}) || "
                         f"window.hxc.files.errors.find(d => d.name === {json.dumps(up_name)}) || null", 180)
    secs = time.time() - t0
    gpath = (done or {}).get("path")
    check(bool(done) and done.get("path") and not done.get("error"),
          f"{name}: upload through the file chooser finished in {secs:.1f} s "
          f"({len(data) / secs / 1e6 if secs else 0:.1f} MB/s) as {gpath!r} ({done})")
    got = guest_sha(gpath or f"Downloads/{up_name}")
    check(got == want, f"{name}: the uploaded file in the guest is byte-identical (sha256 {got} vs {want})")
    RESULTS[f"{name}_files_upload"] = {"bytes": len(data), "secs": round(secs, 2)}
    # a second upload with the same name never overwrites
    page.set_input_files("#files-input", local)
    d2 = wait_js(page, f"window.hxc.files.done.filter(d => d.up && d.name === {json.dumps(up_name)}).length > 1 ? "
                       f"window.hxc.files.done.filter(d => d.up && d.name === {json.dumps(up_name)})[1] : null", 120)
    check(bool(d2) and d2.get("path") != gpath and "(1)" in (d2.get("path") or ""),
          f"{name}: the same name again lands next to it, nothing overwritten ({(d2 or {}).get('path')})", fatal=False)
    # download by clicking the file in the panel (a real browser download)
    page.evaluate("window.hxc.files.list('docs')")
    wait_js(page, "window.hxc.files.path === 'docs' && window.hxc.files.entries.length", 10)
    t0 = time.time()
    with page.expect_download(timeout=120000) as dl:
        page.click("#files-list li:has-text('report.txt')")
    path = dl.value.path()
    secs = time.time() - t0
    body = open(path, "rb").read()
    gsha = guest_sha("docs/report.txt")
    check(dl.value.suggested_filename == "report.txt" and hashlib.sha256(body).hexdigest() == gsha and len(body) == 1048589,
          f"{name}: clicking report.txt downloads it, byte-identical ({len(body)} bytes, {secs:.1f} s)")
    RESULTS[f"{name}_files_download"] = {"bytes": len(body), "secs": round(secs, 2)}
    page.screenshot(path=f"{OUT}/{name}-files-transfers.png")
    # nothing outside the root, no unsafe names
    esc = page.evaluate("window.hxc.files.list('../..').then(l => l.error || null)")
    check(bool(esc), f"{name}: a path out of the file root is refused ({esc!r})")
    bad = page.evaluate("window.hxc.files.upload({name: '../evil.txt', data: new Uint8Array([1,2,3])}, '')"
                        ".then(() => null, e => String(e.message || e))")
    check(bool(bad), f"{name}: an upload named ../evil.txt is refused ({bad!r})")
    miss = page.evaluate("window.hxc.files.download('docs/no such file').then(() => null, e => String(e.message || e))")
    check(bool(miss), f"{name}: downloading a missing file reports it ({miss!r})")
    page.click("#files-close")
    # the guest prints: the job arrives as PDF and the page offers it
    if hello.get("print"):
        n0 = page.evaluate("window.hxc.files.prints.length")
        pr = print_cmd()
        check(pr.get("exit_code") == 0, f"{name}: printed to the Horcrux printer in the guest "
                                        f"({(pr.get('stdout', '') + pr.get('stderr', ''))[-1500:]!r})")
        job = wait_js(page, f"window.hxc.files.prints.length > {n0} ? window.hxc.files.prints[window.hxc.files.prints.length - 1] : null", 120, 1)
        magic = page.evaluate("async () => { const j = window.hxc.files.prints[window.hxc.files.prints.length - 1];"
                              " return j ? new TextDecoder().decode(await j.blob.slice(0, 5).arrayBuffer()) : null; }")
        check(bool(job) and magic == "%PDF-" and job.get("size", 0) > 500,
              f"{name}: the print job reaches the browser as PDF ({(job or {}).get('name')}, {(job or {}).get('size')} bytes, {magic!r})")
        toast = page.evaluate("document.querySelector('#toasts .toast') ? document.querySelector('#toasts .toast').innerText : null")
        check(bool(toast) and "Printed in the guest" in toast, f"{name}: the page shows the print job with Open and Save ({toast!r})")
        page.screenshot(path=f"{OUT}/{name}-print-job.png")
        RESULTS[f"{name}_print"] = {"bytes": (job or {}).get("size")}
    else:
        check(False, f"{name}: the guest tools report the Horcrux printer (print cap)")
    st = session_stats(vm)
    check(st.get("files_in", 0) >= 2 and st.get("files_out", 0) >= 1 and st.get("file_bytes_in", 0) >= 2 * len(data),
          f"{name}: session numbers count the transfers (in {st.get('files_in')}, out {st.get('files_out')}, "
          f"{st.get('file_bytes_in')} B in, {st.get('file_bytes_out')} B out)")
    _, audit = call("GET", "/audit/events?limit=500", token=ADMIN, ok=None)
    text = json.dumps(audit)
    check("ConsoleFileTransfer" in text and f"console file upload: {up_name}" in text
          and "console file download: report.txt" in text and (not hello.get("print") or "console print job" in text),
          f"{name}: uploads, downloads and print jobs are in the audit log (name and size, not content)")


def files_denied(browser, vm, name):
    """A console user without VM.Console.Files: no Files button, refused."""
    ctx = login_context(browser, "hxgview", "Hxg-e2e-pass-1")
    page = open_console(ctx, vm, f"{name}-nofiles")
    wait_js(page, "window.hxc.hello && window.hxc.hello.guest_tools", 30)
    hidden = page.evaluate("document.getElementById('btn-files').hidden")
    err = page.evaluate("window.hxc.files.list('').then(l => l.error || null)")
    check(hidden and err and "VM.Console.Files" in err,
          f"{name}: a user without VM.Console.Files gets no Files button and the node refuses ({err!r})")
    page.close()
    ctx.close()


def files_phone(browser, vm, name, devices):
    """The Files panel on a phone (Chromium as a Pixel 7, dark scheme)."""
    import hashlib
    dev = dict(devices["Pixel 7"])
    ctx = browser.new_context(**dev, ignore_https_errors=True, color_scheme="dark")
    r = ctx.request.post(BASE + "/api/auth/login", data={"username": "admin", "password": "admin"})
    assert r.ok
    # The previous browser session (files_denied) may still hold the guest's
    # single virtio-serial port while the node tears it down; this session
    # then starts without the guest tools (EAGAIN on connect) and offers no
    # Files button. Re-open the console until the node offers files.
    # Say what still holds the VM, and stop sessions of closed browsers that
    # the node has not reaped yet, so the guest port is free for this one.
    for _ in range(12):
        _, left = call("GET", f"/console/{vm}/hxc/sessions", token=ADMIN, ok=None)
        left = left if isinstance(left, list) else []
        if not left:
            break
        print(f"   {name}-phone: {len(left)} console session(s) still open on the VM: "
              f"{[{k: x.get(k) for k in ('id', 'user', 'state', 'age_secs')} for x in left]}", flush=True)
        time.sleep(5)
    for x in left:
        if x.get("id"):
            call("DELETE", f"/console/{vm}/hxc/sessions/{x['id']}", token=ADMIN, ok=None)
    page = None
    for attempt in range(1, 7):
        page = open_console(ctx, vm, f"{name}-phone")
        if wait_js(page, "window.hxc.hello && window.hxc.hello.files", 20):
            break
        print(f"   {name}-phone: attempt {attempt}: no files cap yet (guest tools port busy); reopening", flush=True)
        page.close()
        time.sleep(10)
    page.tap("#btn-files")
    wait_js(page, "window.hxc.files.entries.length", 20)
    box = page.evaluate("(() => { const r = document.getElementById('files').getBoundingClientRect(); return [r.width, r.height, innerWidth, innerHeight]; })()")
    tall = page.evaluate("Math.min(...[...document.querySelectorAll('#files-list li')].map(l => l.getBoundingClientRect().height))")
    check(box[0] >= box[2] - 1 and tall >= 44, f"{name}: on a phone the Files panel fills the screen with finger-sized rows ({box}, rows {tall} px)")
    data = os.urandom(200 * 1024)
    local = os.path.join(OUT, f"phone-{name}.bin")
    open(local, "wb").write(data)
    page.evaluate("window.hxc.files.list('Downloads')")
    wait_js(page, "window.hxc.files.path === 'Downloads'", 10)
    page.set_input_files("#files-input", local)
    done = wait_js(page, f"window.hxc.files.done.find(d => d.name === 'phone-{name}.bin') || null", 60)
    check(bool(done), f"{name}: upload from the phone ({(done or {}).get('path')})")
    page.screenshot(path=f"{OUT}/{name}-files-phone-dark.png")
    page.close()
    ctx.close()

def desktop_multimon(vm, desk):
    """Check the native renderer and input while the XRandR topology changes."""
    from hx_console_files_native import _fingerprint

    def guest(command):
        r = gexec(vm, "/bin/sh", ["-c", "export DISPLAY=:99; " + command])
        check(r.get("exit_code") == 0, f"linux multimon: {command.splitlines()[-1]} ({r.get('stderr')})")
        return r.get("stdout") or ""

    guest("""cat >/tmp/horcrux-multimon-xorg.conf <<'CONF'
Section "Device"
    Identifier "dummy"
    Driver "dummy"
    VideoRam 32768
EndSection
Section "Monitor"
    Identifier "dummy-monitor"
    HorizSync 30-90
    VertRefresh 50-90
EndSection
Section "Screen"
    Identifier "screen"
    Device "dummy"
    Monitor "dummy-monitor"
    DefaultDepth 24
    SubSection "Display"
        Depth 24
        Modes "800x600"
        Virtual 1920 1200
    EndSubSection
EndSection
CONF
systemd-run --unit=hxg-xorg Xorg :99 -config /tmp/horcrux-multimon-xorg.conf -noreset -nolisten tcp
for i in $(seq 1 30); do xrandr --query && break; sleep 1; done
xrandr --output DUMMY0 --mode 800x600 --primary --pos 0x0
xrandr --addmode DUMMY1 800x600
xsetroot -solid '#e02020'
systemd-run --unit=hxg-red --setenv=DISPLAY=:99 xmessage -bg '#e02020' -geometry 760x560+10+10 Red
""")
    # Xorg has no physical outputs and the host client connects only to its
    # private Xvfb server. Give it an isolated config and a fresh window.
    cfg = os.path.join(OUT, "linux-multimon.toml")
    with open(cfg, "w") as f:
        f.write('relative_mouse = "off"\ngamepads = false\n')
    with open(os.path.join(OUT, "linux-multimon-client.log"), "w") as log:
        with subprocess.Popen(
            ["Xvfb", "-displayfd", "1", "-screen", "0", "1280x960x24", "-nolisten", "tcp"],
            stdout=subprocess.PIPE, stderr=log, text=True,
        ) as xvfb:
            client = None
            try:
                import select

                check(bool(select.select([xvfb.stdout], [], [], 10)[0]), "linux multimon: Xvfb started")
                display = xvfb.stdout.readline().strip()
                check(display.isdigit(), "linux multimon: private X display")
                env = dict(os.environ, DISPLAY=f":{display}", HORCRUX_PASSWORD="admin")
                env.pop("WAYLAND_DISPLAY", None)
                client = subprocess.Popen(
                    [desk, "--config", cfg, "--node", BASE, "--user", "admin", "--vm", vm,
                     "--cert-sha256", _fingerprint(BASE)],
                    env=env, stdout=log, stderr=log,
                )

                def x(*args):
                    return subprocess.check_output(args, env=env, timeout=10).decode().strip()

                last_pixel = [None]

                def wait(label, predicate, secs=45):
                    deadline = time.monotonic() + secs
                    while time.monotonic() < deadline and client.poll() is None:
                        try:
                            value = predicate()
                            if value:
                                check(True, f"linux multimon: {label} ({value})")
                                return value
                        except subprocess.CalledProcessError:
                            pass
                        time.sleep(0.4)
                    try:
                        names = subprocess.run("xdotool search --name '' getwindowname %@", shell=True, env=env,
                                               capture_output=True, text=True, timeout=10).stdout
                    except Exception as e:  # diagnostics only
                        names = str(e)
                    try:
                        gx = gexec(vm, "/bin/sh", ["-c", "export DISPLAY=:99; xrandr --query | head -6; xwininfo -root -children | tail -12; "
                                                   "pgrep -a ffmpeg | cut -c1-200; "
                                                   "for r in 0,0 800,0; do echo region $r mean rgb: $(ffmpeg -loglevel error -f x11grab "
                                                   "-video_size 800x600 -i :99+$r -frames:v 1 -vf scale=1:1 -pix_fmt rgb24 -f rawvideo - | od -An -tu1); done"])
                        gx = gx.get("stdout") or gx.get("stderr") or ""
                    except Exception as e:  # diagnostics only
                        gx = str(e)
                    print(f"---- {label}: last window colour {last_pixel[0]}; guest X:\n{gx}")
                    print(f"---- {label}: client rc={client.poll()}, windows:\n{names}\n---- client log tail\n"
                          + open(os.path.join(OUT, "linux-multimon-client.log"), errors="replace").read()[-3000:],
                          flush=True)
                    check(False, f"linux multimon: {label}; see linux-multimon-client.log")

                win = wait("desktop console opened", lambda: (
                    x("xdotool", "search", "--onlyvisible", "--name", f"{vm} - Horcrux Console").splitlines() or [None]
                )[0])

                def color(name, channel):
                    # A center crop of the actual composited native window
                    # avoids borders, cursor pixels and the Xmessage label.
                    command = ["import", "-window", win, "-gravity", "center", "-crop", "80x80+0+0",
                               "+repage", "-depth", "8", "rgb:-"]
                    raw = subprocess.check_output(command, env=env, timeout=10)
                    # mean colour of the crop (import has no -scale)
                    n = len(raw) // 3
                    pixel = tuple(sum(raw[c::3]) // n for c in range(3)) if n else ()
                    last_pixel[0] = pixel
                    if len(pixel) == 3 and pixel[channel] > 160 and all(
                        v < 95 for i, v in enumerate(pixel) if i != channel
                    ):
                        subprocess.run(["import", "-window", win, os.path.join(OUT, f"linux-multimon-{name}.png")],
                                       env=env, timeout=10, check=True)
                        return pixel
                    return None

                wait("first monitor rendered red", lambda: color("red", 0))
                guest("xrandr --output DUMMY1 --mode 800x600 --pos 800x0 && "
                      "systemd-run --unit=hxg-blue --setenv=DISPLAY=:99 "
                      "xmessage -bg '#2020e0' -geometry 760x560+810+10 Blue")
                wait("second monitor appeared without reconnecting",
                     lambda: "Display 1/2" in x("xdotool", "getwindowname", win))
                x("xdotool", "windowfocus", win, "key", "ctrl+alt+m")
                wait("switcher rendered blue pixels from the second stream",
                     lambda: color("blue", 2))
                check("Display 2/2" in x("xdotool", "getwindowname", win), "linux multimon: second display selected")

                # the input travels client -> node -> guest tools -> uinput -> X: move
                # again until the guest's pointer shows up on the second display
                seen = []
                for i in range(30):
                    x("xdotool", "mousemove", "--window", win, str(160 + i % 3 * 8), "180")
                    time.sleep(0.5)
                    r = gexec(vm, "/bin/sh", ["-c", "export DISPLAY=:99; xdotool getmouselocation --shell"])
                    coords = r.get("stdout") or ""
                    seen.append(coords.replace("\n", " ").strip())
                    if any(line.startswith("X=") and int(line[2:]) >= 800 for line in coords.splitlines()):
                        break
                RESULTS["linux_multimon_pointer"] = seen[-5:]
                if not any(line.startswith("X=") and int(line[2:]) >= 800 for line in coords.splitlines()):
                    d = gexec(vm, "/bin/sh", ["-c", "export DISPLAY=:99; journalctl -u horcrux-guest-agent --no-pager -n 400 2>&1 | grep -E 'video:|input:|Started|Stopp' | tail -50; "
                                                   "xrandr --query | head -8; xinput list 2>&1 | head -20; "
                                                   "tail -20 /var/log/Xorg.99.log 2>&1"])
                    print("---- multimon pointer diagnostics, positions " + json.dumps(seen[-8:]) + "\n"
                          + (d.get("stdout") or d.get("stderr") or ""), flush=True)
                check(any(line.startswith("X=") and int(line[2:]) >= 800 for line in coords.splitlines()),
                      f"linux multimon: pointer reached the second guest display ({seen[-1]}; tries {len(seen)})")
                guest("xrandr --output DUMMY1 --off")
                wait("removal selected the first monitor again", lambda: (
                    "Display 2/2" not in x("xdotool", "getwindowname", win) and color("after-removal", 0)
                ))
            finally:
                if client and client.poll() is None:
                    client.terminate()
                    client.wait(timeout=10)
                xvfb.terminate()


# -------------------------------------------------------------------- Linux
def linux(browser):
    vm = "hxg-deb"
    make_vm(vm, LIN, {"disk_size": 8, "nets": [], "boot": ["disk"], "guest_agent": True}, memory=1536, cpus=2)
    t0 = time.time()
    st = wait_agent(vm, 300)
    check(st.get("guest_agent"), f"linux: guest agent answers {time.time() - t0:.0f} s after start ({st.get('guest_os')})")
    # RBAC: a view-only user may look but not install
    call("POST", "/roles", {"name": "HxgViewer", "description": "console view only",
                            "privileges": ["VM.Audit", "VM.Console"]}, token=ADMIN, ok=None)
    call("POST", "/users", {"username": "hxgview", "password": "Hxg-e2e-pass-1",
                            "email": "hxgview@errant.solutions"}, token=ADMIN, ok=None)
    call("POST", "/acl", {"path": "/vms", "subject_type": "user", "subject": "hxgview", "role": "HxgViewer"},
         token=ADMIN, ok=(200, 201, 409))
    viewer = login("hxgview", "Hxg-e2e-pass-1")
    stv = tools_status(vm, viewer)
    code, _ = call("POST", f"/vms/{vm}/console/guest-tools/install", {}, token=viewer, ok=None)
    check(stv.get("vm") == vm and code == 403,
          f"linux: a VM.Console-only user sees the guest tools state but the install is refused ({code})")
    t1 = time.time()
    code, st = call("POST", f"/vms/{vm}/console/guest-tools/install", {}, token=ADMIN, ok=(202,))
    check(st["last_install"]["state"] == "installing", "linux: install requested through the API (202, installing)")
    end = time.time() + 600
    while time.time() < end:
        st = tools_status(vm)
        if st["last_install"]["state"] != "installing":
            break
        time.sleep(5)
    li = st["last_install"]
    RESULTS["linux_install"] = li
    check(li["state"] == "installed",
          f"linux: the node installed the .deb from the tools CD with apt and started the service in "
          f"{time.time() - t1:.0f} s ({li.get('report', {}).get('message')}; "
          f"{(li.get('report') or {}).get('output', '')[-200:]!r})")
    if ONLY == "linux-multimon":
        desktop_multimon(vm, os.environ["HXG_DESKTOP_BIN"])
        call("POST", f"/vms/{vm}/stop", token=ADMIN, ok=None)
        return
    _, audit = call("GET", "/audit/events?limit=200", token=ADMIN, ok=None)
    text = json.dumps(audit)
    check("GuestToolsInstall" in text and "guest tools installed" in text,
          "linux: the install is in the audit log (requested + result)", fatal=False)
    admin = login_context(browser, "admin", "admin")
    page = open_console(admin, vm, "linux")
    got = wait_guest_video(page, vm, "linux", 120)
    page.screenshot(path=f"{OUT}/linux-guest-video.png")
    stats = session_stats(vm)
    RESULTS["linux_session"] = stats
    if not (got and stats.get("video_source") == "guest"):
        diag = gexec(vm, "/bin/sh", ["-c", "journalctl -u horcrux-guest-agent --no-pager -n 80 2>&1; "
                                           "pgrep -a ffmpeg; ls /dev/dri /dev/vport* 2>&1"])
        print("---- guest agent journal\n" + (diag.get("stdout") or diag.get("stderr") or ""), flush=True)
    check(got and stats.get("video_source") == "guest",
          f"linux: the browser shows the guest-encoded stream (video_source={stats.get('video_source')}, "
          f"guest_encoder={stats.get('guest_encoder')}, tools={stats.get('guest_tools')})")
    quiet(page)
    type_text(page, "root\n")
    time.sleep(3)
    quiet(page)
    lat = []
    type_text(page, "echo hxc2b linux 42", measure=lat, gap=0.25)
    page.evaluate(key("Enter"))
    page.screenshot(path=f"{OUT}/linux-typed.png")
    check(len([x for x in lat if x is not None]) >= 8,
          f"linux: keystrokes reach the guest and its reaction comes back in the guest-encoded picture "
          f"({len([x for x in lat if x is not None])}/{len(lat)})", fatal=False)
    latency_summary("linux_guest_encoded_key_to_picture", lat)

    def lin_sha(rel):
        r = gexec(vm, "/usr/bin/sha256sum", [f"/root/{rel}"])
        return (r.get("stdout") or "").split(" ")[0] or None

    def lin_prep():
        return gexec(vm, "/bin/sh", ["-c", "mkdir -p /root/Downloads /root/docs && head -c 1048589 /dev/urandom > /root/docs/report.txt"])

    def lin_print():
        return gexec(vm, "/bin/sh", ["-c", "printf 'Horcrux Console print test\\n' > /tmp/p.txt && lpstat -v && lp -d Horcrux /tmp/p.txt"], 60)
    files_e2e(page, admin, vm, "linux", lin_sha, lin_prep, lin_print)
    page.close()
    # phone before denied: in runs 12905/12920/12937 the phone session that
    # follows files_denied never got the guest tools (node: EAGAIN connecting
    # the guest port, no session listed) -- probe whether files_denied is what
    # leaves the port unusable
    files_phone(browser, vm, "linux", pw.devices)
    files_denied(browser, vm, "linux")
    # the native desktop client (horcrux-console, headless) moves files too
    desk = os.environ.get("HXG_DESKTOP_BIN", "")
    if desk:
        sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
        from hx_console_files_native import desktop_files_e2e
        desktop_files_e2e(check, RESULTS, OUT, BASE, vm, desk, lin_sha, gexec, "admin", print_cmd=lin_print)
    else:
        print("note - HXG_DESKTOP_BIN not set: the desktop client's file checks did not run", flush=True)
    # the UI's guest tools bar on the VM console page
    ui = admin.new_page()
    ui.goto(f"{BASE}/vms/{vm}/console")
    try:
        ui.wait_for_selector("#guest-tools-state", timeout=30000)
        ui.wait_for_function("!document.querySelector('#guest-tools-state').innerText.includes('checking')",
                             timeout=30000)
        time.sleep(2)
        txt = ui.inner_text("#guest-tools-state")
        note = ui.query_selector("#guest-tools-note")
        if note:
            txt += " / " + note.inner_text()
        btn = ui.query_selector("#install-guest-tools")
        check(btn is not None and ("in use" in txt or "installed" in txt),
              f"linux: the console page shows the guest tools bar ({txt!r}) with the Install button", fatal=False)
    except Exception as e:  # noqa: BLE001
        check(False, f"linux: console page guest tools bar ({e})", fatal=False)
    ui.screenshot(path=f"{OUT}/linux-console-page.png")
    admin.close()
    if desk:
        desktop_multimon(vm, desk)
    call("POST", f"/vms/{vm}/stop", token=ADMIN, ok=None)


def usb(browser):
    from hx_console_usb_e2e import SMARTCARD, WEBCAM, desktop_usb_e2e, refused

    desktop = os.environ.get("HXG_DESKTOP_BIN")
    if not desktop:
        check(False, "HXG_DESKTOP_BIN is required for the USB e2e")
    vm = "hxg-usb"
    make_vm(vm, LIN, {"disk_size": 8, "nets": [], "boot": ["disk"], "guest_agent": True,
                      "usb_controller": True}, memory=1536, cpus=2)
    try:
        check(wait_agent(vm, 300).get("guest_agent"), "USB target guest agent answers")
        for privilege in ("VM.Console.Input", "VM.Console.USB"):
            refused(browser, vm, call, ADMIN, login_context, open_console, privilege)
            check(True, f"a ticket with only {privilege} cannot open a USB channel")
        # HXG_USB_KINDS narrows the run while debugging (disk,webcam,smartcard)
        kinds = os.environ.get("HXG_USB_KINDS", "disk,webcam,smartcard").split(",")
        for name, kind in (("disk", None), ("webcam", WEBCAM), ("smartcard", SMARTCARD)):
            if name in kinds:
                desktop_usb_e2e(check, RESULTS, OUT, BASE, vm, desktop, LIN, gexec, kind)
    finally:
        call("POST", f"/vms/{vm}/stop", token=ADMIN, ok=None)


with sync_playwright() as pw:
    browser = pw.chromium.launch(args=["--autoplay-policy=no-user-gesture-required"])
    if LIN and ONLY in ("", "linux", "linux-multimon"):
        linux(browser)
    if ONLY == "usb":
        check(bool(LIN), "HXG_LINUX_IMAGE is required for the USB e2e")
        usb(browser)
    if WIN and ONLY in ("", "windows"):
        windows(browser)
    browser.close()

dump()
print("RESULTS " + json.dumps({k: v for k, v in RESULTS.items() if "latency" in k or k.endswith("_ms")}), flush=True)
if FAILS:
    print(f"FAIL {len(FAILS)} check(s): {FAILS}", flush=True)
    sys.exit(1)
print("PASS Horcrux Console guest tools e2e", flush=True)
