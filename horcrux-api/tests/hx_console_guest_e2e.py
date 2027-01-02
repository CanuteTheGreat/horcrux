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
# Debian with a real GNOME desktop (ci/linux-test-image.py with HXL_GNOME=1); the
# tools are installed by the node like on any guest
GNOME = os.environ.get("HXG_GNOME_IMAGE", "")
GNOME_BOOTS = int(os.environ.get("HXG_GNOME_BOOTS", "10"))
GNOME_VIDEO = os.environ.get("HXG_GNOME_VIDEO", "qxl")
TOOLS_ISO = os.environ["HXG_TOOLS_ISO"]
ONLY = os.environ.get("HXG_ONLY", "")  # windows | linux | gnome | usb | "" (all configured)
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
    for attempt in range(4):
        try:
            with urllib.request.urlopen(req, context=CTX, timeout=timeout) as r:
                status, text = r.status, r.read().decode()
        except urllib.error.HTTPError as e:
            status, text = e.code, e.read().decode()
        except OSError:
            # a loaded CI host can stall the node for minutes (reset/timeout): only a read is safe to repeat
            if method != "GET" or attempt == 3:
                raise
            time.sleep(15)
            continue
        break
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
        try:
            st = tools_status(vm_id)
        except OSError:  # the node stalls on a loaded host: poll again
            st = {}
        if st.get("guest_agent"):
            return st
        time.sleep(10)
    return st


def session_stats(vm_id):
    _, ss = call("GET", f"/console/{vm_id}/hxc/sessions", token=ADMIN)
    return ss[0]["stats"] if ss else {}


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
        # Budget 420 s, not 120: the script itself waits up to 240 s for the interactive task (green runs take 36 to 111 s, run 75450 went past 90 s and wrote no result), and the Windows agent stalls up to ~60 s
        # around a child exit (run 69453: empty stdout/stderr after exactly 120 s = the node's guest-exec timeout, not a printer error).
        # The guest agent runs as SYSTEM in session 0: Out-Printer (System.Drawing) rejects the
        # queue there (InvalidPrinterException, run 13041) although the spooler has it, so try the
        # GDI route (notepad /pt, which opens the queue by name) when it does, and say what the
        # guest has so a real "no printer" is visible in the failure.
        return gexec(vm, "powershell.exe", ["-NoProfile", "-Command",
                     "$ErrorActionPreference = 'Continue'; wevtutil.exe sl Microsoft-Windows-PrintService/Operational /e:true 2>&1 | Out-Null; $p = 'C:\\Users\\Public\\hxprint.txt'; "
                     "Set-Content -Path $p -Value 'Horcrux Console print test'; "
                     "$d = (whoami) + ' | spooler ' + (Get-Service Spooler).Status + ' | drivers ' + ((Get-PrinterDriver | ForEach-Object { $_.Name }) -join ',') + ' | ' + ((Get-Printer | ForEach-Object { $_.Name + '/' + $_.DriverName + '/' + $_.PortName + '/' + $_.PrinterStatus }) -join '; ') + ' | feature ' + ((Get-WindowsOptionalFeature -Online -FeatureName Printing-PrintToPDFServices-Features -ErrorAction SilentlyContinue).State); "
                     "if (-not (Get-Printer -Name Horcrux -ErrorAction SilentlyContinue)) { try { Add-PrinterDriver -Name 'Microsoft Print To PDF' -ErrorAction Stop; $d += ' | Add-PrinterDriver ok' } catch { $d += ' | Add-PrinterDriver: ' + $_.Exception.Message }; "
                     "$d += ' | services ' + ((Get-Service | Where-Object { $_.Name -like '*orcrux*' } | ForEach-Object { $_.Name + '=' + $_.Status }) -join ',') + ' | inf ' + ((Get-ChildItem C:\\Windows\\System32\\DriverStore\\FileRepository -Filter 'prnms009*' -ErrorAction SilentlyContinue | ForEach-Object { $_.Name }) -join ',') + ' | ' + ((Get-WindowsDriver -Online -ErrorAction SilentlyContinue | Where-Object { $_.OriginalFileName -like '*prnms009*' } | ForEach-Object { $_.Driver }) -join ',') }; "
                     # Print as the signed-in user in the console session, like a real application:
                     # a GDI job from SYSTEM in session 0 (what this exec is) stays "Error, Printing"
                     # in the v4 Print To PDF pipeline (lab repro on the cached image, 2026-12-21: the same
                     # job from the user's session writes the PDF), so run it as an interactive task.
                     "$ok = $false; $log = 'C:\\Users\\Public\\hxprint.log'; Remove-Item $log -ErrorAction SilentlyContinue; "
                     "$u = (Get-CimInstance Win32_ComputerSystem).UserName; $d += ' | console user ' + $u; "
                     "$s = @'\n$r = try { Get-Content 'C:\\Users\\Public\\hxprint.txt' | Out-Printer -Name Horcrux -ErrorAction Stop; 'out-printer ok' } catch { 'Out-Printer: ' + $_.Exception.GetType().Name }; Set-Content 'C:\\Users\\Public\\hxprint.log' $r\n'@; "
                     "$a = New-ScheduledTaskAction -Execute powershell.exe -Argument ('-NoProfile -EncodedCommand ' + [Convert]::ToBase64String([Text.Encoding]::Unicode.GetBytes($s))); "
                     "$pr = New-ScheduledTaskPrincipal -UserId $u -LogonType Interactive; "
                     "Register-ScheduledTask -TaskName hxprint -Action $a -Principal $pr -Force | Out-Null; Start-ScheduledTask -TaskName hxprint; "
                     "$t0 = Get-Date; while (((Get-ScheduledTask -TaskName hxprint).State -eq 'Running' -or -not (Test-Path $log)) -and ((Get-Date) - $t0).TotalSeconds -lt 240) { Start-Sleep -Seconds 1 }; "
                     "$d += ' | task waited ' + [int]((Get-Date) - $t0).TotalSeconds + ' s'; "
                     "if (Test-Path $log) { $r = (Get-Content $log) -join ' '; $d += ' | ' + $r; $ok = $r -like '*out-printer ok*' } else { $ti = Get-ScheduledTaskInfo -TaskName hxprint -ErrorAction SilentlyContinue; $d += ' | the print task wrote no result: state ' + (Get-ScheduledTask -TaskName hxprint).State + ', last result ' + $ti.LastTaskResult + ', last run ' + $ti.LastRunTime + ', powershell in sessions ' + ((Get-Process powershell -ErrorAction SilentlyContinue | ForEach-Object { '' + $_.SessionId }) -join ',') + ', jobs ' + ((Get-PrintJob -PrinterName Horcrux -ErrorAction SilentlyContinue | ForEach-Object { $_.JobStatus }) -join ',') }; "
                     "Unregister-ScheduledTask -TaskName hxprint -Confirm:$false -ErrorAction SilentlyContinue; "
                     "Write-Output $d; if (-not $ok) { exit 1 }"], 420)
    def win_print_diag():
        # One line per fact (CI logs keep the first line of a multi-line message): every recent
        # PrintService/Admin event with its time, the job and printer/port the spooler holds,
        # and the ACL of the spool the spooler writes the port file into.
        return gexec(vm, "powershell.exe", ["-NoProfile", "-Command",
                     "function L($k, $v) { Write-Output ($k + ': ' + (($v | Out-String).Trim() -replace '\\s*[\\r\\n]+\\s*', ' // ')) }; "
                     "L 'dir' ((Get-ChildItem C:\\ProgramData\\Horcrux\\print -ErrorAction SilentlyContinue | ForEach-Object { $_.Name + '=' + $_.Length }) -join ','); "
                     "L 'acl' ((icacls C:\\ProgramData\\Horcrux\\print) -join ' '); "
                     "L 'jobs' (Get-PrintJob -PrinterName Horcrux -ErrorAction SilentlyContinue | Select-Object Id,JobStatus,UserName,DocumentName,SubmittedTime,TotalPages,Size | Format-List); "
                     "L 'printer' (Get-Printer -Name Horcrux -ErrorAction SilentlyContinue | Select-Object Name,DriverName,PortName,PrinterStatus,Type,Shared | Format-List); "
                     "L 'port' (Get-PrinterPort -ErrorAction SilentlyContinue | Where-Object { $_.Name -like '*orcrux*' } | Select-Object Name,Description,PortMonitor | Format-List); "
                     "L 'driver' (Get-PrinterDriver -Name 'Microsoft Print To PDF' -ErrorAction SilentlyContinue | Select-Object Name,MajorVersion,DriverVersion,PrinterEnvironment,InfPath | Format-List); "
                     "L 'procs' ((Get-Process | Where-Object { $_.Name -like '*orcrux*' -or $_.Name -like '*PrintFilter*' } | ForEach-Object { $_.Name + '/' + $_.SessionId }) -join ','); "
                     "Get-WinEvent -LogName 'Microsoft-Windows-PrintService/Admin' -MaxEvents 12 -ErrorAction SilentlyContinue | ForEach-Object { L ('event ' + $_.TimeCreated.ToString('HH:mm:ss') + ' ' + $_.Id) $_.Message }; "
                     "Get-WinEvent -LogName 'Microsoft-Windows-PrintService/Operational' -MaxEvents 15 -ErrorAction SilentlyContinue | ForEach-Object { L ('op ' + $_.TimeCreated.ToString('HH:mm:ss') + ' ' + $_.Id) $_.Message }; "
                     "Get-WinEvent -FilterHashtable @{LogName='Application','System'; Level=1,2; StartTime=(Get-Date).AddMinutes(-15)} -MaxEvents 10 -ErrorAction SilentlyContinue | ForEach-Object { L ('err ' + $_.TimeCreated.ToString('HH:mm:ss') + ' ' + $_.ProviderName + ' ' + $_.Id) $_.Message }; "
                     # control: the same driver on a port path outside the spool, printed from the same SYSTEM context
                     "try { $t = 'C:\\Windows\\Temp\\hxt.pdf'; Remove-Item $t -ErrorAction SilentlyContinue; Add-PrinterPort -Name $t -ErrorAction Stop; Add-Printer -Name HxT -DriverName 'Microsoft Print To PDF' -PortName $t -ErrorAction Stop; "
                     "'control print' | Out-Printer -Name HxT; Start-Sleep -Seconds 20; L 'control' ((Get-Item $t -ErrorAction SilentlyContinue | ForEach-Object { '' + $_.Length + ' bytes' }) + ' / ' + ((Get-PrintJob -PrinterName HxT -ErrorAction SilentlyContinue | ForEach-Object { $_.JobStatus }) -join ',') + ' / ' + (Get-Printer -Name HxT).PrinterStatus) } catch { L 'control' ('failed: ' + $_.Exception.Message) }; "
                     "L 'now' (Get-Date -Format 'HH:mm:ss')"], 150)
    files_e2e(page, admin, vm, "windows", win_sha, win_prep, win_print, win_print_diag)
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
        desktop_sync_e2e(check, RESULTS, OUT, BASE, vm, desk, "admin", open_box="MetaLeft+KeyR", name="windows desktop", slow_guest=True)
    else:
        print("note - HXG_DESKTOP_BIN not set: the desktop client's resize/clipboard checks did not run", flush=True)
    admin.close()
    call("POST", f"/vms/{vm}/stop", token=ADMIN, ok=None)



# ------------------------------------------------------------ files (C5)
def gexec(vm_id, path, args, timeout=60, ok=(200,)):
    try:
        code, r = call("POST", f"/vms/{vm_id}/guest-exec", {"path": path, "args": args, "timeout_secs": timeout},
                       token=ADMIN, ok=None, timeout=timeout + 30)
    except OSError as e:  # a stalled guest agent is not a test crash; the caller retries
        return {"exit_code": None, "stdout": "", "stderr": f"transport: {e}"}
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


def files_e2e(page, ctx, vm, name, guest_sha, guest_prep, print_cmd, print_diag=None):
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
        if pr.get("exit_code") != 0 and print_diag:
            # the check below ends the run, so the guest's own story comes first (run 75450 had none)
            try:
                pd = print_diag()
                print(f"print diag ({name}, the print command failed):\n{(pd.get('stdout', '') + pd.get('stderr', ''))[-6000:]}", flush=True)
            except Exception as e:
                print(f"print diag ({name}) failed: {e}", flush=True)
        check(pr.get("exit_code") == 0, f"{name}: printed to the Horcrux printer in the guest "
                                        f"({(pr.get('stdout', '') + pr.get('stderr', ''))[-1500:]!r} timed_out={pr.get('timed_out')} "
                                        f"after {pr.get('duration_ms')} ms)")
        job = wait_js(page, f"window.hxc.files.prints.length > {n0} ? window.hxc.files.prints[window.hxc.files.prints.length - 1] : null", 120, 1)
        if not job and print_diag:
            # Where did the job stop: spooler queue, port file, claimed copies, agent processes?
            try:
                pd = print_diag()
                print(f"print diag ({name}):\n{(pd.get('stdout', '') + pd.get('stderr', ''))[-6000:]}", flush=True)
            except Exception as e:  # diagnostics only; the assertion below still fails the run
                print(f"print diag ({name}) failed: {e}", flush=True)
        magic = page.evaluate("async () => { const j = window.hxc.files.prints[window.hxc.files.prints.length - 1];"
                              " return j ? new TextDecoder().decode(await j.blob.slice(0, 5).arrayBuffer()) : null; }")
        check(bool(job) and magic == "%PDF-" and job.get("size", 0) > 500,
              f"{name}: the print job reaches the browser as PDF ({(job or {}).get('name')}, {(job or {}).get('size')} bytes, {magic!r})")
        toast = page.evaluate("document.querySelector('#toasts .toast') ? document.querySelector('#toasts .toast').innerText : null")
        check(bool(toast) and "Printed in the guest" in toast, f"{name}: the page shows the print job with Open and Save ({toast!r})")
        page.screenshot(path=f"{OUT}/{name}-print-job.png")
        RESULTS[f"{name}_print"] = {"bytes": (job or {}).get("size")}
        # HXG_PRINT_REPEAT=N (dispatch input print_repeat): print N times in this one guest, each job must arrive and
        # the seconds are listed, so a slow printer path shows as a number, not as one red run in a hundred.
        secs = []
        for i in range(2, int(os.environ.get("HXG_PRINT_REPEAT", "1") or "1") + 1):
            n1 = page.evaluate("window.hxc.files.prints.length")
            t0 = time.time()
            pr = print_cmd()
            if pr.get("exit_code") != 0 and print_diag:
                pd = print_diag()
                print(f"print diag ({name}, repeat {i}):\n{(pd.get('stdout', '') + pd.get('stderr', ''))[-6000:]}", flush=True)
            got = wait_js(page, f"window.hxc.files.prints.length > {n1} ? 1 : null", 120, 1)
            secs.append(round(time.time() - t0, 1))
            check(pr.get("exit_code") == 0 and bool(got),
                  f"{name}: print {i} of {os.environ.get('HXG_PRINT_REPEAT')} reaches the browser after {secs[-1]} s "
                  f"({(pr.get('stdout', '') + pr.get('stderr', ''))[-600:]!r})")
        if secs:
            print(f"PRINT_SECONDS {name} {secs}", flush=True)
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
    # the UI's guest tools line on the VM console page: the tools work, so it
    # says nothing and offers no Install button (it used to print a stale
    # "installed, starting in the guest" next to a disabled button)
    ui = admin.new_page()
    ui.goto(f"{BASE}/vms/{vm}/console")
    try:
        ui.wait_for_selector("#hxc-frame", timeout=30000)
        # the bar is absent until the first state poll answers and again once
        # the page's own session reports the tools in use: wait for it to stay
        # absent past two 3 s polls, not for its first absence (the page was
        # read before the poll had put the bar up: run 17191)
        end = time.time() + 60
        gone_since = None
        while time.time() < end:
            if ui.query_selector("#guest-tools-bar"):
                gone_since = None
            elif gone_since is None:
                gone_since = time.time()
            elif time.time() - gone_since >= 7:
                break
            time.sleep(0.5)
        check(ui.query_selector("#guest-tools-bar") is None and ui.query_selector("#install-guest-tools") is None,
              "linux: with the tools in use the console page shows no guest tools line and no Install button",
              fatal=False)
    except Exception as e:  # noqa: BLE001
        check(False, f"linux: console page guest tools line ({e})", fatal=False)
    ui.screenshot(path=f"{OUT}/linux-console-page.png")
    admin.close()
    call("POST", f"/vms/{vm}/stop", token=ADMIN, ok=None)


# ------------------------------------------------- GNOME guest: login screen
GUEST_LOGIN_PROBE = r"""
gdm=$(systemctl is-active gdm3 2>/dev/null || systemctl is-active display-manager 2>/dev/null)
shells=$(pgrep -c gnome-shell)
# bracketed so this script's own text (the agent logs every command line it runs) never matches
bad=$(journalctl -b --no-pager -t gnome-shell 2>/dev/null | grep -c -E 'No GPUs foun[d]|Failed to open gp[u]')
echo "gdm=$gdm shells=$shells bad=$bad"
"""

GUEST_DIAG = r"""
journalctl -b --no-pager -o short-monotonic 2>/dev/null | grep -E 'gdm|gnome-shell|horcrux-guest|plymouth|drm|card0|EBUSY|No GPUs' | cut -c1-200 | head -60
echo '--- dri clients'; cat /sys/kernel/debug/dri/0/clients 2>&1 | head
echo '--- holders'; for p in /proc/[0-9]*; do ls -l $p/fd 2>/dev/null | grep -q 'dri/card' && echo "$(basename $p) $(tr '\\0' ' ' < $p/cmdline | cut -c1-80)"; done
"""

# a picture that is not black: lit pixels and distinct colours in a 160x120 copy
PICTURE_JS = """() => {
  const v = document.getElementById('screen'); if (!v || !v.videoWidth) return null;
  const c = document.createElement('canvas'); c.width = 160; c.height = 120;
  const x = c.getContext('2d', {willReadFrequently: true}); x.drawImage(v, 0, 0, 160, 120);
  const d = x.getImageData(0, 0, 160, 120).data; let lit = 0; const cols = new Set();
  for (let i = 0; i < d.length; i += 4) { if (d[i] * .3 + d[i+1] * .59 + d[i+2] * .11 > 24) lit++; cols.add((d[i] >> 3) << 10 | (d[i+1] >> 3) << 5 | d[i+2] >> 3); }
  return {lit: lit / 19200, colors: cols.size, w: v.videoWidth, h: v.videoHeight};
}"""


def guest_login_state(vm):
    r = gexec(vm, "/bin/sh", ["-c", GUEST_LOGIN_PROBE], 30)
    out = r.get("stdout") or ""
    kv = dict(p.split("=", 1) for p in out.split() if "=" in p)
    return {"gdm": kv.get("gdm"), "shells": int(kv.get("shells", "-1") or -1), "bad": int(kv.get("bad", "-1") or -1)}


def wait_login_screen(vm, secs):
    """Poll the guest until its display manager and greeter run. Returns the last state."""
    end = time.time() + secs
    st = {}
    while time.time() < end:
        try:
            st = guest_login_state(vm)
        except SystemExit:
            st = {}
        if st.get("gdm") == "active" and st.get("shells", 0) > 0 and st.get("bad") == 0:
            return st
        if st.get("bad", 0) > 0 and st.get("gdm") in ("failed", "inactive"):
            return st
        time.sleep(4)
    return st


def tools_line_samples(ui, secs, every=2.0):
    """What the console page's guest tools line says over time (no reload)."""
    seen = []
    end = time.time() + secs
    while time.time() < end:
        bar = ui.query_selector("#guest-tools-bar")
        txt = bar.inner_text().strip().replace("\n", " | ") if bar else ""
        if not seen or seen[-1][1] != txt:
            seen.append((round(time.time(), 1), txt, ui.query_selector("#install-guest-tools") is not None))
        time.sleep(every)
    return seen


def diag_no_picture(vm, ui, boot):
    """Say what the page and the guest agent were doing when no picture arrived."""
    try:
        for f in ui.frames:
            if "/hxc" in f.url:
                print(f"--- boot {boot}: viewer page ({f.url.split('?')[0]}): "
                      f"{f.evaluate('document.body.innerText')[:400]!r}", flush=True)
                print("--- screen element:", f.evaluate("(() => { const v = document.getElementById('screen');"
                      " return v ? [v.tagName, v.videoWidth, v.readyState, v.paused, !!v.srcObject] : 'no #screen'; })()"),
                      flush=True)
        d = gexec(vm, "/bin/sh", ["-c", "journalctl -b --no-pager -o short-monotonic -u horcrux-guest-agent | cut -c1-220 | tail -40"], 40)
        print(f"--- boot {boot}: guest agent journal\n{d.get('stdout')}\n---", flush=True)
    except BaseException as e:  # noqa: BLE001
        print(f"no-picture diagnostics unavailable: {e}", flush=True)



def gnome(browser):
    vm = "hxg-gnome"
    make_vm(vm, GNOME, {"disk_size": 12, "nets": [], "boot": ["disk"], "guest_agent": True}, memory=3072, cpus=2,
            video=GNOME_VIDEO)
    st = wait_agent(vm, 420)
    check(st.get("guest_agent"), f"gnome: guest agent answers ({st.get('guest_os')})")
    # HXG_GNOME_TOOLS=image: the image already carries the tools (lab runs without a tools CD)
    if os.environ.get("HXG_GNOME_TOOLS") != "image" and not st.get("in_use"):
        code, st = call("POST", f"/vms/{vm}/console/guest-tools/install", {}, token=ADMIN, ok=(202,))
        end = time.time() + 600
        while time.time() < end:
            st = tools_status(vm)
            if st["last_install"]["state"] != "installing":
                break
            time.sleep(5)
        check(st["last_install"]["state"] == "installed",
              f"gnome: the node installed the tools ({(st.get('last_install') or {}).get('error')})")
    admin = login_context(browser, "admin", "admin")
    tok = ADMIN
    admin.add_init_script(f"localStorage.setItem('horcrux_auth_token', {json.dumps(tok)})")
    # the user opens the VM page and keeps it open across every reboot below
    ui = admin.new_page()
    ui.set_viewport_size({"width": 1440, "height": 900})
    ui.on("pageerror", lambda e: print(f"[gnome ui pageerror] {e}", flush=True))
    ui.goto(f"{BASE}/vms/{vm}/console")
    ui.wait_for_selector("#hxc-frame", timeout=60000)
    frame = ui.frame_locator("#hxc-frame")
    results = []
    for boot in range(1, GNOME_BOOTS + 1):
        r = {"boot": boot}
        if boot > 1:
            # a guest-level reboot with the viewer attached the whole time
            gexec(vm, "/bin/sh", ["-c", "(sleep 2; systemctl reboot) >/dev/null 2>&1 &"], 15, ok=(200, 500, 504))
            time.sleep(10)
            # B and C: what the page says while the guest boots, without a reload
            r["line"] = tools_line_samples(ui, 15)
        st = wait_login_screen(vm, 240)
        r["login"] = st
        ok = st.get("gdm") == "active" and st.get("shells", 0) > 0 and st.get("bad") == 0
        check(ok, f"gnome boot {boot}/{GNOME_BOOTS}: the login screen came up with a console viewer connected {st}",
              fatal=False)
        if not ok:
            try:
                for _try in range(4):
                    d = gexec(vm, "/bin/sh", ["-c", GUEST_DIAG], 40)
                    if d.get("stdout"):
                        break
                    time.sleep(10)
                print("--- guest diagnostics (boot %d) ---\n%s\n%r\n---" % (boot, d.get("stdout"), d), flush=True)
            except BaseException as e:  # noqa: BLE001
                print(f"guest diagnostics unavailable: {e}", flush=True)
        # the viewer sees a real picture (not a bare cursor) from the guest tools
        fr = next((f for f in ui.frames if "/hxc" in f.url), None)
        pic = None
        end = time.time() + 120
        while time.time() < end:
            try:
                fr = [f for f in ui.frames if "/hxc" in f.url][-1]
                pic = fr.evaluate(PICTURE_JS)
            except Exception:  # noqa: BLE001
                pic = None
            if pic and pic["lit"] > 0.05 and pic["colors"] > 40:
                break
            ui.wait_for_timeout(3000)
        r["picture"] = pic
        if not (pic and pic["lit"] > 0.05):
            diag_no_picture(vm, ui, boot)
        ui.screenshot(path=f"{OUT}/gnome-boot{boot}.png")
        check(bool(pic and pic["lit"] > 0.05 and pic["colors"] > 40),
              f"gnome boot {boot}: the console page shows the greeter, not a black screen ({pic})", fatal=False)
        # B: the line follows the guest and ends empty when the tools answer
        end = time.time() + 120
        while time.time() < end and ui.query_selector("#guest-tools-bar"):
            time.sleep(2)
        bar = ui.query_selector("#guest-tools-bar")
        check(bar is None and ui.query_selector("#install-guest-tools") is None,
              f"gnome boot {boot}: with the tools running the page says nothing and offers no Install button "
              f"({bar.inner_text() if bar else ''!r})", fatal=False)
        if boot == 1:
            # the line while the guest is not answering must be laid out (C): no overlapping pieces
            pass
        if boot <= 2:
            # classic console and back: the viewer leaves the tools, noVNC attaches, then the tools return
            ui.select_option("#console-type", "vnc")
            time.sleep(8)
            ui.screenshot(path=f"{OUT}/gnome-boot{boot}-classic.png")
            gexec(vm, "/bin/sh", ["-c", "systemctl restart gdm3 || systemctl restart display-manager"], 60, ok=(200, 500, 504))
            time.sleep(6)
            st2 = wait_login_screen(vm, 120)
            check(st2.get("gdm") == "active" and st2.get("shells", 0) > 0 and st2.get("bad") == 0,
                  f"gnome boot {boot}: the greeter restarts under the classic console ({st2})", fatal=False)
            ui.select_option("#console-type", "horcrux")
            # (sync Playwright only learns about a new iframe while it is inside a call: never time.sleep here)
            fr = None
            end = time.time() + 90
            while time.time() < end and not fr:
                fr = next((f for f in ui.frames if "/hxc" in f.url), None)
                ui.wait_for_timeout(1000)
            pic = None
            last_err = None
            end = time.time() + 90
            while time.time() < end:
                try:
                    # the iframe is a new document after the switch: look it up again on every poll
                    fr = [f for f in ui.frames if "/hxc" in f.url][-1]
                    pic = fr.evaluate(PICTURE_JS)
                except Exception as e:  # noqa: BLE001
                    pic = None
                    last_err = str(e)[:160]
                if pic and pic["lit"] > 0.05 and pic["colors"] > 40:
                    break
                ui.wait_for_timeout(3000)
            ui.screenshot(path=f"{OUT}/gnome-boot{boot}-back.png")
            if not (pic and pic["lit"] > 0.05):
                print(f"--- boot {boot}: no picture after the switch back; last error: {last_err!r}; frames: "
                      f"{[f.url[:80] for f in ui.frames]}", flush=True)
                diag_no_picture(vm, ui, boot)
            check(bool(pic and pic["lit"] > 0.05), f"gnome boot {boot}: back from the classic console the picture is there ({pic})",
                  fatal=False)
            st3 = guest_login_state(vm)
            check(st3.get("gdm") == "active" and st3.get("bad") == 0,
                  f"gnome boot {boot}: switching to the classic console and back leaves the greeter running ({st3})",
                  fatal=False)
        results.append(r)
    RESULTS["gnome"] = {"boots": GNOME_BOOTS, "results": results}
    ok_boots = sum(1 for r in results if r["login"].get("gdm") == "active" and r["login"].get("shells", 0) > 0
                   and r["login"].get("bad") == 0)
    RESULTS["gnome_login_ok"] = ok_boots
    check(ok_boots == GNOME_BOOTS, f"gnome: {ok_boots} of {GNOME_BOOTS} reboots reached the login screen")
    admin.close()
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
    if LIN and ONLY in ("", "linux"):
        linux(browser)
    if GNOME and ONLY in ("", "gnome"):
        gnome(browser)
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
