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
TOOLS_ISO = os.environ["HXG_TOOLS_ISO"]
ONLY = os.environ.get("HXG_ONLY", "")  # windows | linux | "" (both)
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
                  f"(Get-FileHash -Algorithm SHA256 -LiteralPath (Join-Path $env:PUBLIC '..\\{WIN_USER}\\{rel}')).Hash.ToLower()"], 180)
        out = (r.get("stdout") or "").strip()
        if not out:  # an overloaded runner: the guest agent was too slow once, ask again
            r = gexec(vm, "powershell.exe", ["-NoProfile", "-Command",
                      f"(Get-FileHash -Algorithm SHA256 -LiteralPath (Join-Path $env:PUBLIC '..\\{WIN_USER}\\{rel}')).Hash.ToLower()"], 180)
            out = (r.get("stdout") or "").strip()
        return out or None

    def win_prep():
        return gexec(vm, "powershell.exe", ["-NoProfile", "-Command",
                     f"$h = Join-Path $env:PUBLIC '..\\{WIN_USER}'; New-Item -ItemType Directory -Force (Join-Path $h 'Downloads'),(Join-Path $h 'docs') | Out-Null; "
                     "$b = New-Object byte[] 1048589; (New-Object Random 7).NextBytes($b); [IO.File]::WriteAllBytes((Join-Path $h 'docs\\report.txt'), $b)"], 180)

    def win_print():
        return gexec(vm, "powershell.exe", ["-NoProfile", "-Command",
                     "Set-Content -Path $env:TEMP\\p.txt -Value 'Horcrux Console print test'; "
                     "for ($i = 0; $i -lt 20 -and -not (Get-Printer -Name Horcrux -ErrorAction SilentlyContinue); $i++) { Start-Sleep 2 }; "
                     "if (-not (Get-Printer -Name Horcrux -ErrorAction SilentlyContinue)) { 'SETUP ERROR FILE:'; Get-Content C:\\ProgramData\\Horcrux\\print\\setup-error.txt -ErrorAction SilentlyContinue | Out-String; 'MANUAL SETUP'; "
                     "try { Get-WindowsOptionalFeature -Online -FeatureName Printing-PrintToPDFServices-Features | Format-List FeatureName,State | Out-String; "
                     "Enable-WindowsOptionalFeature -Online -FeatureName Printing-PrintToPDFServices-Features -NoRestart | Out-String; "
                     "try { Add-PrinterDriver -Name 'Microsoft Print To PDF' -ErrorAction Stop } catch { $_ | Out-String; "
                     "Get-ChildItem $env:windir\\inf\\prnms* | Select -Expand Name | Out-String; "
                     "Add-PrinterDriver -Name 'Microsoft Print To PDF' -InfPath (Join-Path $env:windir 'inf\\prnms009.inf') } } catch { $_ | Out-String }; "
                     "'INF:'; (Get-ChildItem $env:windir\\inf\\prn* -ErrorAction SilentlyContinue).Name -join ' '; "
                     "'STORE:'; (Get-ChildItem $env:windir\\System32\\DriverStore\\FileRepository -Filter 'prnms*' -ErrorAction SilentlyContinue).Name -join ' '; "
                     "'WINSXS:'; (Get-ChildItem $env:windir\\WinSxS -Filter '*printtopdf*' -ErrorAction SilentlyContinue).Name -join ' '; "
                     "'SXS:'; Get-ChildItem $env:windir\\WinSxS -Directory -Filter '*printing-printtopdf*' | ForEach-Object { Get-ChildItem $_.FullName -Recurse | Select -Expand FullName } | Out-String; "
                     "'PNPUTIL:'; pnputil.exe /enum-drivers | Select-String -Context 0,3 'prnms|pdf' | Out-String; "
                     "'PENDING:'; Test-Path 'HKLM:\\SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\Component Based Servicing\\RebootPending'; "
                     "dism.exe /online /get-features /format:table | Select-String 'Print' | Out-String }; "
                     "Get-Printer | Format-List Name,DriverName,PortName,PrinterStatus | Out-String; "
                     "Get-PrinterPort | Format-List Name | Out-String; (Get-PrinterDriver).Name -join '; '; "
                     "Test-Path C:\\ProgramData\\Horcrux\\print; whoami; "
                     "Get-Content $env:TEMP\\p.txt | Out-Printer -Name Horcrux"], 400)
    files_e2e(page, admin, vm, "windows", win_sha, win_prep, win_print)

    def win_usb_has():
        r = gexec(vm, "powershell.exe", ["-NoProfile", "-Command",
                  "@(Get-PnpDevice -PresentOnly -ErrorAction SilentlyContinue | ? InstanceId -like 'USB\\VID_1209&PID_0001*').Count"])
        return (r.get("stdout") or "0").strip() not in ("", "0")

    def win_usb_echo(text):
        r = gexec(vm, "powershell.exe", ["-NoProfile", "-Command",
                  "$port = $null; for ($i = 0; $i -lt 90 -and -not $port; $i++) { "
                  "$e = Get-CimInstance Win32_PnPEntity | ? { $_.DeviceID -like 'USB\\VID_1209&PID_0001*' -and $_.Name -like '*(COM*' } | Select -First 1; "
                  "if ($e -and ($e.Name -match '\\((COM\\d+)\\)')) { $port = $Matches[1] } else { Start-Sleep 1 } }; "
                  "if (-not $port) { Get-PnpDevice -PresentOnly | ? InstanceId -like 'USB\\VID_1209*' | Format-List | Out-String; exit 2 }; "
                  "$p = New-Object System.IO.Ports.SerialPort $port,115200; $p.ReadTimeout = 15000; $p.NewLine = \"`n\"; $p.DtrEnable = $true; $p.Open(); "
                  f"$p.Write('{text}' + \"`n\"); $l = $p.ReadLine(); $p.Close(); $l"], 150)
        return ((r.get("stdout") or "") + (r.get("stderr") or "")).strip()
    usb_e2e(browser, vm, "windows", win_usb_has, win_usb_echo, phone=False, denied=False)
    stats = session_stats(vm)
    RESULTS["windows_session_end"] = stats
    print("   windows session " + json.dumps(stats), flush=True)
    page.close()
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
                                        f"({(lambda t: t if len(t) < 5000 else t[:3200] + ' ... ' + t[-1500:])(pr.get('stdout', '') + pr.get('stderr', ''))!r})")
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


def files_phone(browser, vm, name):
    """The Files panel on a phone (Chromium as a Pixel 7, dark scheme)."""
    import hashlib
    dev = dict(pw.devices["Pixel 7"])  # module-level sync_playwright handle
    ctx = browser.new_context(**dev, ignore_https_errors=True, color_scheme="dark")
    r = ctx.request.post(BASE + "/api/auth/login", data={"username": "admin", "password": "admin"})
    assert r.ok
    page = open_console(ctx, vm, f"{name}-phone")
    wait_js(page, "window.hxc.hello && window.hxc.hello.files", 30)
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

# -------------------------------------------------------------- USB (C5)
# A WebUSB device for the browser, injected by the test only: a CDC-ACM
# serial adapter (pid.codes test id 1209:0001) whose data endpoint answers
# every line upper-cased. The guest binds its own driver (Linux cdc_acm,
# Windows usbser) to what the browser client redirects.
FAKE_USB_JS = r"""
(() => {
  const str = (s) => { const b = [2 + 2 * s.length, 3]; for (const c of s) b.push(c.charCodeAt(0), 0); return new Uint8Array(b); };
  const DEV = new Uint8Array([18, 1, 0x00, 0x02, 0xEF, 0x02, 0x01, 64, 0x09, 0x12, 0x01, 0x00, 0x00, 0x01, 1, 2, 3, 1]);
  const CFG = new Uint8Array([
    9, 2, 75, 0, 2, 1, 0, 0x80, 50,
    8, 0x0B, 0, 2, 0x02, 0x02, 0x01, 0,
    9, 4, 0, 0, 1, 0x02, 0x02, 0x01, 0,
    5, 0x24, 0x00, 0x10, 0x01,
    5, 0x24, 0x01, 0x00, 1,
    4, 0x24, 0x02, 0x02,
    5, 0x24, 0x06, 0, 1,
    7, 5, 0x81, 0x03, 16, 0, 16,
    9, 4, 1, 0, 2, 0x0A, 0, 0, 0,
    7, 5, 0x02, 0x02, 64, 0, 0,
    7, 5, 0x82, 0x02, 64, 0, 0]);
  const STR = [new Uint8Array([4, 3, 0x09, 0x04]), str("Horcrux"), str("Horcrux Test Serial"), str("HXTEST0001")];
  const ep = (n, dir, type) => ({ endpointNumber: n, direction: dir, type, packetSize: 64 });
  const alt0 = { alternateSetting: 0, interfaceClass: 2, interfaceSubclass: 2, interfaceProtocol: 1, interfaceName: null, endpoints: [ep(1, "in", "interrupt")] };
  const alt1 = { alternateSetting: 0, interfaceClass: 10, interfaceSubclass: 0, interfaceProtocol: 0, interfaceName: null, endpoints: [ep(2, "out", "bulk"), ep(2, "in", "bulk")] };
  const ifs = [{ interfaceNumber: 0, alternate: alt0, alternates: [alt0], claimed: false }, { interfaceNumber: 1, alternate: alt1, alternates: [alt1], claimed: false }];
  const conf = { configurationValue: 1, configurationName: null, interfaces: ifs };
  const log = { controls: [], out: "", lineCoding: null, opened: 0, closed: 0 };
  let rx = [], readers = [], line = "";
  const dv = (a) => new DataView(a.buffer, a.byteOffset, a.byteLength);
  function pump() {
    while (rx.length && readers.length) {
      const r = readers.shift(); const n = Math.min(r.len, rx.length);
      const b = new Uint8Array(rx.slice(0, n)); rx = rx.slice(n);
      r.res({ status: "ok", data: dv(b) });
    }
  }
  const dev = {
    vendorId: 0x1209, productId: 0x0001, deviceClass: 0xEF, deviceSubclass: 2, deviceProtocol: 1,
    usbVersionMajor: 2, usbVersionMinor: 0, usbVersionSubminor: 0, deviceVersionMajor: 1, deviceVersionMinor: 0, deviceVersionSubminor: 0,
    manufacturerName: "Horcrux", productName: "Horcrux Test Serial", serialNumber: "HXTEST0001",
    opened: false, configuration: null, configurations: [conf],
    async open() { this.opened = true; log.opened++; },
    async close() { this.opened = false; log.closed++; readers.forEach((r) => r.rej(new DOMException("closed", "AbortError"))); readers = []; ifs.forEach((i) => i.claimed = false); },
    async selectConfiguration(v) { if (v !== 1) throw new DOMException("bad", "NotFoundError"); this.configuration = conf; },
    async claimInterface(n) { ifs[n].claimed = true; },
    async releaseInterface(n) { ifs[n].claimed = false; },
    async selectAlternateInterface(n, a) { if (a !== 0) throw new DOMException("bad", "NotFoundError"); },
    async reset() {},
    async clearHalt() {},
    async controlTransferIn(s, len) {
      log.controls.push(["in", s.requestType, s.recipient, s.request, s.value, s.index, len]);
      let b = null;
      if (s.requestType === "standard" && s.request === 6) {
        const t = s.value >> 8, i = s.value & 0xff;
        b = t === 1 ? DEV : t === 2 && i === 0 ? CFG : t === 3 ? STR[i] : null;
      } else if (s.requestType === "standard" && s.request === 0) b = new Uint8Array([0, 0]);
      else if (s.requestType === "class" && s.request === 0x21) b = log.lineCoding || new Uint8Array([0x00, 0xC2, 0x01, 0x00, 0, 0, 8]);
      if (!b) return { status: "stall", data: undefined };
      return { status: "ok", data: dv(b.slice(0, len)) };
    },
    async controlTransferOut(s, data) {
      const b = data ? new Uint8Array(data.buffer || data, data.byteOffset || 0, data.byteLength) : new Uint8Array(0);
      log.controls.push(["out", s.requestType, s.recipient, s.request, s.value, s.index, b.length]);
      if (s.requestType === "class" && s.request === 0x20) log.lineCoding = b.slice();
      else if (!(s.requestType === "class" && s.request === 0x22) && !(s.requestType === "standard")) return { status: "stall", bytesWritten: 0 };
      return { status: "ok", bytesWritten: b.length };
    },
    transferIn(n, len) {
      if (n === 1) return new Promise(() => {});        // no serial state notifications
      return new Promise((res, rej) => { readers.push({ len, res, rej }); pump(); });
    },
    async transferOut(n, data) {
      const b = new Uint8Array(data.buffer || data, data.byteOffset || 0, data.byteLength);
      for (const c of b) {
        const ch = String.fromCharCode(c); log.out += ch; line += ch;
        if (ch === "\n" || ch === "\r") { if (line.trim()) for (const x of line.trim().toUpperCase() + "\n") rx.push(x.charCodeAt(0)); line = ""; }
      }
      pump();
      return { status: "ok", bytesWritten: b.length };
    },
  };
  const usb = { requestDevice: async () => dev, getDevices: async () => [dev], addEventListener() {}, removeEventListener() {} };
  Object.defineProperty(Navigator.prototype, "usb", { get: () => usb, configurable: true });
  window.hxcFakeUsb = log;
})();
"""


def usb_e2e(browser, vm, name, guest_has, guest_echo, phone=True, denied=True):
    """USB redirection through the browser client (real UI: USB button,
    panel, Add device): the guest's own driver binds the redirected device
    and a line written in the guest comes back through it; detach takes it
    out; a user without VM.Console.USB is refused.
    guest_has() -> True when the guest sees 1209:0001; guest_echo(text) ->
    what the guest read back after writing text to the serial port."""
    ctx = login_context(browser, "admin", "admin")
    ctx.add_init_script(FAKE_USB_JS)
    page = open_console(ctx, vm, f"{name}-usb")
    hello = wait_js(page, "window.hxc.hello && window.hxc.hello.usb !== undefined && window.hxc.hello", 30) or {}
    check(hello.get("usb") and not page.evaluate("document.getElementById('btn-usb').hidden"),
          f"{name}: the session allows USB and shows the USB button (usb_max {hello.get('usb_max')})")
    page.click("#btn-usb")
    page.click("#usb-add")
    t0 = time.time()
    ev = wait_js(page, "window.hxc.usb.events.find(e => e.t === 'connected' || e.t === 'detached') || null", 60)
    check(ev and ev.get("t") == "connected",
          f"{name}: the device goes into the guest ({ev}; usbredir peer {ev and ev.get('peer')!r})")
    seen = False
    end = time.time() + 90
    while time.time() < end and not seen:
        seen = guest_has()
        if not seen:
            time.sleep(2)
    RESULTS[f"{name}_usb_attach_s"] = round(time.time() - t0, 1)
    page.screenshot(path=f"{OUT}/{name}-usb-panel.png")
    check(seen, f"{name}: the guest enumerates the redirected device 1209:0001 ({time.time() - t0:.1f} s)")
    nonce = f"hx-usb-{os.urandom(4).hex()}"
    echo = guest_echo(nonce)
    sent = page.evaluate("window.hxcFakeUsb.out")
    check(nonce.upper() in (echo or "") and nonce in sent,
          f"{name}: a line the guest writes to the device reaches it and the device's answer reaches the guest "
          f"(sent {nonce!r}, device got {sent!r}, node {session_stats(vm).get('usb_bytes_in')} B in/{session_stats(vm).get('usb_bytes_out')} B out, guest read {echo!r}; controls {len(page.evaluate('window.hxcFakeUsb.controls'))}, "
          f"line coding {page.evaluate('window.hxcFakeUsb.lineCoding && [...window.hxcFakeUsb.lineCoding]')})")
    st = session_stats(vm)
    check(st.get("usb_devices") == 1 and st.get("usb_bytes_in", 0) > 0 and st.get("usb_bytes_out", 0) > 0,
          f"{name}: session numbers show the device ({st.get('usb_devices')} device, {st.get('usb_bytes_in')} B in, "
          f"{st.get('usb_bytes_out')} B out)")
    page.click("#usb-list button")
    gone = False
    end = time.time() + 30
    while time.time() < end and not gone:
        gone = not guest_has()
        if not gone:
            time.sleep(1)
    st = session_stats(vm)
    check(gone and st.get("usb_devices") == 0 and page.evaluate("window.hxcFakeUsb.closed") >= 1,
          f"{name}: Detach takes the device out of the guest and gives it back ({st.get('usb_devices')} left)")
    _, audit = call("GET", "/audit/events?limit=500", token=ADMIN, ok=None)
    text = json.dumps(audit)
    check("ConsoleUsb" in text and "console USB attached: Horcrux Test Serial (1209:0001)" in text
          and "console USB detached: Horcrux Test Serial (1209:0001)" in text,
          f"{name}: attach and detach are in the audit log")
    page.close()
    ctx.close()
    # without VM.Console.USB: no button, and the node refuses a raw attach
    if denied:
        usb_denied(browser, vm, name, guest_has)
    if phone:
        usb_phone(browser, vm, name, guest_has)


def usb_denied(browser, vm, name, guest_has):
    ctx = login_context(browser, "hxgview", "Hxg-e2e-pass-1")
    ctx.add_init_script(FAKE_USB_JS)
    page = open_console(ctx, vm, f"{name}-nousb")
    wait_js(page, "window.hxc.hello", 30)
    reason = page.evaluate("""() => new Promise((res) => {
        const d = window.hxc.usb; const before = d.events.length;
        navigator.usb.requestDevice({filters: []}).then((dev) => d.attach(dev)).catch((e) => res('client: ' + e.message));
        const t = setInterval(() => { const e = d.events.slice(before).find(x => x.t === 'detached'); if (e) { clearInterval(t); res(e.reason); } }, 200);
        setTimeout(() => res(null), 20000);
    })""")
    hidden = page.evaluate("document.getElementById('btn-usb').hidden")
    check(hidden and reason and "VM.Console.USB" in reason and not guest_has(),
          f"{name}: a user without VM.Console.USB gets no USB button and the node refuses an attach ({reason!r})")
    page.close()
    ctx.close()


def usb_phone(browser, vm, name, guest_has):
    if True:
        ctx = browser.new_context(**dict(pw.devices["Pixel 7"]), ignore_https_errors=True, color_scheme="dark")
        assert ctx.request.post(BASE + "/api/auth/login", data={"username": "admin", "password": "admin"}).ok
        ctx.add_init_script(FAKE_USB_JS)
        page = open_console(ctx, vm, f"{name}-usb-phone")
        perrs = []
        page.on("pageerror", lambda e: perrs.append(str(e)))
        page.on("console", lambda m: perrs.append("console." + m.type + ": " + m.text) if m.type in ("error", "warning") else None)
        wait_js(page, "window.hxc.hello && window.hxc.hello.usb", 30)
        page.tap("#btn-usb")
        page.tap("#usb-add")
        ev = wait_js(page, "window.hxc.usb.events.find(e => e.t === 'connected' || e.t === 'detached') || null", 60)
        box = page.evaluate("(() => { const r = document.getElementById('usb').getBoundingClientRect(); return [r.width, innerWidth]; })()")
        tall = page.evaluate("document.querySelector('#usb-list li') ? document.querySelector('#usb-list li').getBoundingClientRect().height : 0")
        page.screenshot(path=f"{OUT}/{name}-usb-phone-dark.png")
        seen = wait_js_guest(guest_has, 60)
        dbg = page.evaluate("JSON.stringify({events: window.hxc.usb.events, note: document.getElementById('usb-note') && document.getElementById('usb-note').textContent, list: document.getElementById('usb-list').innerText, toasts: document.getElementById('toasts').innerText, addHidden: document.getElementById('usb-add').hidden, supported: window.hxc.usb.supported, devs: window.hxc.usb.devs.size, fake: window.hxcFakeUsb && {opened: window.hxcFakeUsb.opened, closed: window.hxcFakeUsb.closed}})")
        print("   usb phone state " + dbg + " page errors " + json.dumps(perrs[-8:]), flush=True)
        check(ev and ev.get("t") == "connected" and seen and box[0] >= box[1] - 1 and tall >= 44,
              f"{name}: on a phone (Android Chrome has WebUSB) the USB panel fills the screen and the device goes in ({ev}, {box}, row {tall} px)")
        page.tap("#usb-list button")
        page.close()
        ctx.close()


def wait_js_guest(fn, secs):
    end = time.time() + secs
    while time.time() < end:
        if fn():
            return True
        time.sleep(2)
    return fn()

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
    files_denied(browser, vm, "linux")
    files_phone(browser, vm, "linux")
    # the native desktop client (horcrux-console, headless) moves files too
    desk = os.environ.get("HXG_DESKTOP_BIN", "")
    if desk:
        sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
        from hx_console_files_native import desktop_files_e2e
        desktop_files_e2e(check, RESULTS, OUT, BASE, vm, desk, lin_sha, gexec, "admin", print_cmd=lin_print)
    else:
        print("note - HXG_DESKTOP_BIN not set: the desktop client's file checks did not run", flush=True)

    def lin_usb_has():
        r = gexec(vm, "/bin/sh", ["-c", "for d in /sys/bus/usb/devices/*; do [ \"$(cat $d/idVendor 2>/dev/null)$(cat $d/idProduct 2>/dev/null)\" = 12090001 ] && echo $d; done"])
        return bool((r.get("stdout") or "").strip())

    def lin_usb_echo(text):
        r = gexec(vm, "/bin/sh", ["-c",
                  "d=$(ls /dev/serial/by-id/*HXTEST0001* 2>/dev/null | head -1); "
                  "for i in $(seq 40); do [ -n \"$d\" ] && [ -e \"$d\" ] && break; sleep 0.5; d=$(ls /dev/serial/by-id/*HXTEST0001* 2>/dev/null | head -1); done; "
                  "[ -n \"$d\" ] || { ls -l /dev/ttyACM* /dev/serial/by-id 2>&1; dmesg | tail -20; exit 2; }; "
                  "stty -F \"$d\" 115200 raw -echo -hupcl; exec 3<>\"$d\"; "
                  f"printf '%s\\n' '{text}' >&3; timeout 15 head -n1 <&3 || {{ echo NOREAD; dmesg | tail -12; }}"], 60)
        return ((r.get("stdout") or "") + (r.get("stderr") or "")).strip()
    usb_e2e(browser, vm, "linux", lin_usb_has, lin_usb_echo)
    # the native desktop client (a static musl build) redirects an emulated FTDI adapter
    # of a helper machine into the VM through real libusb (C5)
    desk_usb = os.environ.get("HXG_DESKTOP_USB_BIN", "")
    if desk_usb:
        sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
        from hx_console_usb_native import desktop_usb_e2e
        desktop_usb_e2e(check, RESULTS, OUT, BASE, vm, desk_usb, LIN, gexec, "admin",
                        stats=lambda: session_stats(vm))
    else:
        print("note - HXG_DESKTOP_USB_BIN not set: the desktop client's USB checks did not run", flush=True)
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
    call("POST", f"/vms/{vm}/stop", token=ADMIN, ok=None)


with sync_playwright() as pw:
    browser = pw.chromium.launch(args=["--autoplay-policy=no-user-gesture-required"])
    if LIN and ONLY in ("", "linux"):
        linux(browser)
    if WIN and ONLY in ("", "windows"):
        windows(browser)
    browser.close()

dump()
print("RESULTS " + json.dumps({k: v for k, v in RESULTS.items() if "latency" in k or k.endswith("_ms")}), flush=True)
if FAILS:
    print(f"FAIL {len(FAILS)} check(s): {FAILS}", flush=True)
    sys.exit(1)
print("PASS Horcrux Console guest tools e2e", flush=True)
