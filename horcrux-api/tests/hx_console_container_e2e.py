#!/usr/bin/env python3
"""Horcrux Console for system containers (C6) end to end, driven by
hx_console_container_e2e.sh (API + UI with a real Incus daemon in a sibling).

  * a Debian system container created through the API (runtime incus);
  * the availability explains why it cannot be viewed yet (no agent, then
    no X display), then the documented desktop recipe: the job-built
    horcrux-guest-tools .deb, Xvfb, Openbox and two xterms run by a
    systemd unit as the desktop user;
  * the agent listens on /run/horcrux-console/agent.sock (0600) and the
    node reaches it through the Incus proxy device it adds on demand (and
    removes after the linger once nobody views);
  * the container console page of the real UI opens the Horcrux Console
    (agent-only session, video_source guest, a picture that is not blank);
  * absolute pointer (xdotool reads the position back), a click focuses the
    clicked terminal, typed keys run a command there (checked with incus
    exec) with the key-to-picture latency, clipboard both ways, a file
    uploaded through the Files panel is byte-identical in the user's home;
  * a user without VM.Console on the container is refused; the session is
    audited; Pixel 7 dark phone layout; no uinput device on the runner;
  * the native desktop client (headless) lists, uploads and downloads files.
Results: `ok - ...` / `FAIL ...`, LATENCY/RESULTS lines, OUT/container-e2e.json.
"""
import hashlib
import json
import os
import shlex
import ssl
import statistics
import subprocess
import sys
import time
import urllib.error
import urllib.request

BASE = os.environ["HXC_BASE"]
OUT = os.environ.get("HXC_OUT", "/tmp/hxct-e2e")
INCUS = shlex.split(os.environ["HXCT_INCUS"])  # runs a command in the Incus sibling
DESK = os.environ.get("HXCT_DESKTOP_BIN", "")
CT = os.environ.get("HXCT_NAME", "hxct-desk")
IMAGE = os.environ.get("HXCT_IMAGE", "debian/12")
USER, UID, HOME = "desk", 1000, "/home/desk"
CTX = ssl.create_default_context()
CTX.check_hostname = False
CTX.verify_mode = ssl.CERT_NONE
RESULTS = {}
FAILS = []
os.makedirs(OUT, exist_ok=True)


def call(method, path, body=None, token=None, ok=(200, 201, 202, 204), timeout=300):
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


def dump():
    RESULTS["fails"] = FAILS
    with open(f"{OUT}/container-e2e.json", "w") as f:
        json.dump(RESULTS, f, indent=1)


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


def login(user, pw):
    _, r = call("POST", "/auth/login", {"username": user, "password": pw}, ok=(200,))
    return r.get("ticket") or r.get("token")


def incus(*args, timeout=900):
    p = subprocess.run(INCUS + ["incus", *args], capture_output=True, text=True, timeout=timeout)
    return p.returncode, p.stdout, p.stderr


def cexec(cmd, as_user=False, timeout=900):
    """A shell command in the container (as root, or as the desktop user
    with DISPLAY=:0): {exit_code, stdout, stderr}."""
    who = ["--user", str(UID), "--group", str(UID), "--env", f"HOME={HOME}", "--env", "DISPLAY=:0",
           "--cwd", HOME] if as_user else []
    rc, out, err = incus("exec", CT, *who, "--", "sh", "-c", cmd, timeout=timeout)
    return {"exit_code": rc, "stdout": out, "stderr": err}


def wait_for(what, fn, secs, every=1.0):
    end = time.time() + secs
    v = None
    while time.time() < end:
        v = fn()
        if v:
            return v
        time.sleep(every)
    return v


def latency_summary(name, values):
    v = sorted(x for x in values if x is not None)
    if not v:
        return None
    d = {"samples": len(v), "median_ms": round(statistics.median(v), 1),
         "p90_ms": round(v[min(len(v) - 1, int(len(v) * 0.9))], 1),
         "min_ms": round(min(v), 1), "max_ms": round(max(v), 1)}
    print("LATENCY " + json.dumps({name: d}), flush=True)
    RESULTS[name] = d
    return d


def status(token=None):
    return call("GET", f"/console/ct/{CT}/hxc/status", token=token or ADMIN, ok=None)


def device_present():
    rc, out, _ = incus("config", "device", "show", CT)
    return rc == 0 and "horcrux-console:" in out


ADMIN = login("admin", "admin")

# ------------------------------------------------------------- settings
_, s = call("GET", "/console/settings", token=ADMIN)
check(isinstance(s.get("containers"), dict) and s["containers"].get("enabled") is True,
      f"console settings carry the container section, on by default ({s.get('containers')})")
s["containers"]["device_linger_secs"] = 5
code, bad = call("PUT", "/console/settings", dict(s, containers=dict(s["containers"], socket_dir="relative/dir")),
                 token=ADMIN, ok=None)
check(code in (400, 422), f"a relative container socket directory is refused ({code}: {str(bad)[:160]})")
_, s = call("PUT", "/console/settings", s, token=ADMIN)
check(s["containers"]["device_linger_secs"] == 5, "console settings: proxy device linger 5 s")

# ------------------------------------------------------------ container
step_t = time.time()
call("DELETE", f"/containers/{CT}", token=ADMIN, ok=None)
incus("delete", "-f", CT)
call("POST", "/containers", {"id": CT, "name": CT, "runtime": "incus", "memory": 2048, "cpus": 2,
                             "rootfs": IMAGE, "status": "stopped"}, token=ADMIN)
call("POST", f"/containers/{CT}/start", token=ADMIN, ok=(200, 202, 204))
ver = wait_for("debian", lambda: (cexec("cat /etc/debian_version")["stdout"] or "").strip(), 300, 2)
check(bool(ver), f"Debian system container {CT} created and started through the API ({IMAGE}: {ver})")
net = wait_for("network", lambda: cexec("getent hosts deb.debian.org")["exit_code"] == 0, 180, 3)
check(net, "the container resolves the Debian archive")

code, st = status()
check(code == 200 and st.get("available") is False and "No Horcrux desktop agent" in (st.get("reason") or ""),
      f"without the agent the page says exactly why ({st.get('reason')!r}; {st.get('container')})")

# the desktop recipe (docs/design/horcrux-console.md, C6)
rc, _, err = incus("file", "push", "/tmp/horcrux-guest-tools.deb", f"{CT}/tmp/horcrux-guest-tools.deb")
check(rc == 0, f"the job-built guest tools .deb copied into the container ({err[-200:]!r})")
t = time.time()
r = cexec("export DEBIAN_FRONTEND=noninteractive; apt-get update -qq && apt-get install -y -qq --no-install-recommends "
          "xvfb openbox xterm xclip xdotool x11-xserver-utils ffmpeg /tmp/horcrux-guest-tools.deb >/tmp/apt.log 2>&1"
          " || { tail -40 /tmp/apt.log; exit 1; }", timeout=1800)
check(r["exit_code"] == 0, f"Xvfb, Openbox, xterm, xclip, FFmpeg and horcrux-guest-tools installed with apt "
                           f"in {time.time() - t:.0f} s ({(r['stdout'] + r['stderr'])[-400:]!r})")
r = cexec(f"""set -e
id {USER} >/dev/null 2>&1 || useradd -m -u {UID} -s /bin/bash {USER}
install -d -o {USER} -g {USER} {HOME}/a {HOME}/b {HOME}/Downloads
cat > /usr/local/bin/hx-desktop-session <<'EOF'
#!/bin/sh
# the container's desktop: Xvfb (no TCP), Openbox, two terminals
Xvfb :0 -screen 0 1280x800x24 -nolisten tcp &
for i in $(seq 100); do [ -e /tmp/.X11-unix/X0 ] && break; sleep 0.1; done
export DISPLAY=:0
openbox &
sleep 1
(cd "$HOME/b" && exec xterm -geometry 80x20+640+400 -title hx-b) &
sleep 1
(cd "$HOME/a" && exec xterm -geometry 80x20+20+20 -title hx-a) &
wait
EOF
chmod 0755 /usr/local/bin/hx-desktop-session
cat > /etc/systemd/system/hx-desktop.service <<EOF
[Unit]
Description=Desktop of the container (Xvfb + Openbox)
After=network.target

[Service]
User={USER}
WorkingDirectory={HOME}
Environment=HOME={HOME}
ExecStart=/usr/local/bin/hx-desktop-session
Restart=on-failure

[Install]
WantedBy=multi-user.target
EOF
systemctl daemon-reload
systemctl enable --now horcrux-guest-agent
""")
check(r["exit_code"] == 0, f"desktop user, desktop unit and the agent service set up ({r['stderr'][-300:]!r})")
sock = wait_for("socket", lambda: (cexec("stat -c '%a %U' /run/horcrux-console/agent.sock")["stdout"] or "").strip(), 30)
check(sock == "600 root", f"the agent listens on /run/horcrux-console/agent.sock in the container ({sock!r}, the unchanged systemd unit)")


def no_x_reason():
    c, st = status()
    return st if c == 200 and "no X display" in (st.get("reason") or "") else None


st = wait_for("no X", no_x_reason, 30, 2)
check(bool(st), f"with the agent but no desktop the page says exactly why ({(st or {}).get('reason')!r})")
r = cexec("systemctl enable --now hx-desktop")
check(r["exit_code"] == 0, "the desktop unit started")
ok = wait_for("xterms", lambda: cexec("xdotool search --name 'hx-|desk@' | wc -l", as_user=True)["stdout"].strip() in ("2", "3", "4"), 60)
check(ok, "Xvfb, Openbox and both terminals run as the desktop user")
st = wait_for("available", lambda: (lambda c_st: c_st[1] if c_st[0] == 200 and c_st[1].get("available") else None)(status()), 30, 2)
check(bool(st), f"the container's desktop is available ({(st or {}).get('container')})")
RESULTS["setup_secs"] = round(time.time() - step_t)

# ---------------------------------------------------------------- RBAC
call("POST", "/roles", {"name": "HxctAudit", "description": "containers: audit only",
                        "privileges": ["VM.Audit"]}, token=ADMIN, ok=None)
call("POST", "/users", {"username": "hxctnope", "password": "Hxct-e2e-pass-1",
                        "email": "hxctnope@errant.solutions"}, token=ADMIN, ok=None)
call("POST", "/acl", {"path": "/containers", "subject_type": "user", "subject": "hxctnope", "role": "HxctAudit"},
     token=ADMIN, ok=(200, 201, 409))
nope = login("hxctnope", "Hxct-e2e-pass-1")
c1, _ = call("POST", f"/console/ct/{CT}/hxc/ticket", {"conn_id": "e2e"}, token=nope, ok=None)
c2, _ = status(nope)
c3, _ = call("GET", f"/console/ct/{CT}/hxc", token=nope, ok=None)
check(c1 == 403 and c2 == 403 and c3 == 403,
      f"a user without VM.Console on /containers/{CT} is refused (ticket {c1}, status {c2}, page {c3})")

from playwright.sync_api import sync_playwright  # noqa: E402


def login_context(browser, user, pw, **kw):
    ctx = browser.new_context(ignore_https_errors=True, permissions=["clipboard-read", "clipboard-write"], **kw)
    r = ctx.request.post(BASE + "/api/auth/login", data={"username": user, "password": pw})
    assert r.ok, f"browser login {user}: {r.status}"
    return ctx


def wait_js(t, expr, secs, every=0.2):
    end = time.time() + secs
    while time.time() < end:
        v = t.evaluate(expr)
        if v:
            return v
        time.sleep(every)
    return t.evaluate(expr)


def region_trial(t, action, timeout=5):
    t.evaluate("window.hxc.watchRegion(0,0,window.hxc.guest.width,window.hxc.guest.height)")
    t.evaluate(action)
    end = time.time() + timeout
    while time.time() < end:
        v = t.evaluate("window.hxc.regionChangeMs")
        if v is not None:
            return v
        time.sleep(0.03)
    t.evaluate("window.hxc.watch = null")
    return None


def quiet(t, ms=1200, secs=20):
    end = time.time() + secs
    while time.time() < end:
        if t.evaluate("performance.now() - (window.hxc.lastChangeAt || 0)") > ms:
            return True
        time.sleep(0.2)
    return False


def key(code):
    return f"window.hxc.sendKey('{code}', true); window.hxc.sendKey('{code}', false);"


KEYCODE = {c: "Key" + c.upper() for c in "abcdefghijklmnopqrstuvwxyz"}
KEYCODE.update({str(d): "Digit" + str(d) for d in range(10)})
KEYCODE.update({" ": "Space", "-": "Minus", ".": "Period", "/": "Slash", "\n": "Enter"})


def diag(page, fr, name):
    """What the client saw (ICE pairs, state) when it did not connect."""
    try:
        page.screenshot(path=f"{OUT}/{name}-failed.png")
        info = fr.evaluate("""async () => { const h = window.hxc || {}; const r = {state: h.state, err: h.lastError, session: h.session, status: h.status,
            remote: h.pc && h.pc.remoteDescription ? h.pc.remoteDescription.sdp.split('\\r\\n').filter(l => l.startsWith('a=candidate') || l.startsWith('c=')) : null,
            pc: h.pc ? [h.pc.connectionState, h.pc.iceConnectionState, h.pc.iceGatheringState] : null, pairs: [], cands: []};
            if (h.pc) { const st = await h.pc.getStats(); st.forEach(s => {
              if (s.type === 'candidate-pair') r.pairs.push([s.state, s.nominated, s.localCandidateId, s.remoteCandidateId]);
              if (s.type === 'remote-candidate' || s.type === 'local-candidate') r.cands.push([s.type, s.id, s.address, s.port, s.protocol, s.candidateType]); }); }
            return r; }""")
        print(f"DIAG {name}: {json.dumps(info)[:3000]}", flush=True)
        sdp = fr.evaluate("() => window.hxc && window.hxc.pc ? [window.hxc.pc.localDescription && window.hxc.pc.localDescription.sdp, window.hxc.pc.remoteDescription && window.hxc.pc.remoteDescription.sdp, window.hxc.pc.signalingState] : null")
        if sdp:
            print(f"DIAG {name} signaling {sdp[2]}\n--- local SDP\n{sdp[0]}\n--- remote SDP\n{sdp[1]}", flush=True)
        print(f"DIAG sessions: {json.dumps(sessions())[:1500]}", flush=True)
        _, ev = call("GET", "/audit/events?limit=50", token=ADMIN, ok=None)
        for e in (ev if isinstance(ev, list) else (ev or {}).get("events", [])) or []:
            if "onsole" in json.dumps(e):
                print("DIAG audit: " + json.dumps(e)[:600], flush=True)
        j = cexec("journalctl -u horcrux-guest-agent --no-pager -n 60; ls -l /run/horcrux-console")
        print("DIAG agent:\n" + (j["stdout"] + j["stderr"])[-5000:], flush=True)
    except Exception as e:  # noqa: BLE001
        print(f"DIAG {name}: {e}", flush=True)


def ui_console(ctx, name, secs=90):
    """The container console page of the UI; returns (page, frame, ms to
    the first decoded picture)."""
    page = ctx.new_page()
    page.on("pageerror", lambda e: print(f"[{name} pageerror] {e}", flush=True))
    page.on("console", lambda m: print(f"[{name} console {m.type}] {m.text[:300]}", flush=True)
            if m.type in ("error", "warning") else None)
    t0 = time.time()
    page.goto(f"{BASE}/containers/{CT}/console")
    try:
        el = page.wait_for_selector("#hxc-frame", state="attached", timeout=secs * 1000)
    except Exception as e:  # noqa: BLE001
        page.screenshot(path=f"{OUT}/{name}-no-frame.png")
        seen = page.evaluate("""() => { const t = (s) => { const e = document.querySelector(s); return e ? e.innerText.slice(0, 300) : null; };
            return {kind: t('#console-kind'), unavailable: t('#hxc-unavailable'), note: t('#hxc-note'),
                    error: t('.error-banner'), url: location.href, w: innerWidth}; }""")
        check(False, f"{name}: the container console page shows the Horcrux Console ({seen}; {str(e)[:80]})")
    fr = el.content_frame()
    try:
        fr.wait_for_function("window.hxc && (window.hxc.state === 'connected' || window.hxc.state === 'failed')",
                             timeout=secs * 1000)
    except Exception as e:  # noqa: BLE001
        diag(page, fr, name)
        # the same client as a top-level page: tells an iframe problem from a media one
        page.close()
        direct = ctx.new_page()
        direct.goto(f"{BASE}/api/console/ct/{CT}/hxc")
        try:
            direct.wait_for_function("window.hxc && window.hxc.state === 'connected'", timeout=60000)
            print("DIAG direct: the top-level console page connects", flush=True)
        except Exception:  # noqa: BLE001
            diag(direct, direct, f"{name}-direct")
        check(False, f"{name}: the Horcrux Console connects ({str(e)[:120]})")
    if fr.evaluate("window.hxc.state") != "connected":
        diag(page, fr, name)
        page.screenshot(path=f"{OUT}/{name}-failed.png")
        check(False, f"{name}: the Horcrux Console connects ({fr.evaluate('window.hxc.lastError')})")
    fr.wait_for_function("window.hxc.framesDecoded > 0", timeout=secs * 1000)
    ms = (time.time() - t0) * 1000
    fr.wait_for_function("window.hxc.framesDecoded > 3", timeout=secs * 1000)
    return page, fr, ms


def picture_spread(fr):
    return fr.evaluate("""() => { const v = document.querySelector('video'); if (!v || !v.videoWidth) return null;
        const c = document.createElement('canvas'); c.width = 160; c.height = 100;
        const g = c.getContext('2d'); g.drawImage(v, 0, 0, 160, 100);
        const d = g.getImageData(0, 0, 160, 100).data; let n = 0, s = 0, s2 = 0;
        for (let i = 0; i < d.length; i += 4) { const y = 0.3 * d[i] + 0.59 * d[i + 1] + 0.11 * d[i + 2]; n++; s += y; s2 += y * y; }
        const m = s / n; return Math.sqrt(Math.max(0, s2 / n - m * m)); }""")


def sessions():
    _, ss = call("GET", f"/console/ct/{CT}/hxc/sessions", token=ADMIN)
    return ss or []


def focus_name():
    return cexec("xdotool getwindowfocus getwindowname", as_user=True)["stdout"].strip()


with sync_playwright() as pw:
    browser = pw.chromium.launch(args=["--autoplay-policy=no-user-gesture-required"])
    admin = login_context(browser, "admin", "admin", viewport={"width": 1280, "height": 900})
    page, fr, first_ms = ui_console(admin, "desktop")
    RESULTS["attach_to_first_picture_ms"] = round(first_ms)
    print("LATENCY " + json.dumps({"container_attach_to_first_picture_ms": round(first_ms)}), flush=True)
    kind = page.evaluate("document.querySelector('#console-kind') && document.querySelector('#console-kind').value")
    texts = page.evaluate("[...document.querySelectorAll('#console-kind option')].map(o => o.textContent)")
    check(kind == "horcrux" and any("Text console" in x for x in texts),
          f"the container console page opens the Horcrux Console and keeps the text console ({kind}, {texts})")
    page.screenshot(path=f"{OUT}/desktop-ui.png")
    time.sleep(3)
    ss = sessions()
    st = ss[0].get("stats", {}) if ss else {}
    RESULTS["session"] = st
    check(len(ss) == 1 and st.get("video_source") == "guest",
          f"one agent-only session, picture from the agent (video_source={st.get('video_source')}, "
          f"guest_encoder={st.get('guest_encoder')}; first picture {first_ms:.0f} ms after opening the page)")
    spread = picture_spread(fr)
    check(spread is not None and spread > 8, f"the picture shows the desktop, not a blank frame (luma spread {spread})")
    check(device_present(), "the node added the Incus proxy device while the desktop is viewed")
    hello = fr.evaluate("window.hxc.hello") or {}
    check(not hello.get("relative") and hello.get("clipboard"),
          f"XTEST input in the container: no relative mouse / uinput, clipboard on ({ {k: hello.get(k) for k in ('relative', 'clipboard', 'files', 'guest_tools')} })")

    # absolute pointer: xdotool reads it back
    fr.evaluate("window.hxc.move(777, 333)")
    loc = wait_for("pointer", lambda: (lambda o: o if "x:777 y:333" in o else None)(
        cexec("xdotool getmouselocation", as_user=True)["stdout"]), 10, 0.5)
    check(bool(loc), f"the absolute pointer lands where the browser put it ({loc!r})")
    # a click focuses the clicked terminal
    quiet(fr)
    fr.evaluate("window.hxc.press(200, 120, 0)")
    time.sleep(0.15)
    fr.evaluate("window.hxc.release(0)")
    fa = wait_for("focus a", lambda: (lambda n: n if ("/a" in n or "hx-a" in n) else None)(focus_name()), 10, 0.5)
    fr.evaluate("window.hxc.press(880, 530, 0)")
    time.sleep(0.15)
    fr.evaluate("window.hxc.release(0)")
    fb = wait_for("focus b", lambda: (lambda n: n if ("/b" in n or "hx-b" in n) else None)(focus_name()), 10, 0.5)
    check(bool(fa) and bool(fb), f"mouse clicks land: each click focuses the terminal under it ({fa!r}, then {fb!r})")
    # typed keys run a command in the clicked terminal
    quiet(fr)
    lat = []
    for ch in "touch hxc6typed":
        act = key(KEYCODE[ch])
        if ch != " ":
            lat.append(region_trial(fr, act))
        else:
            fr.evaluate(act)
        time.sleep(0.15)
    fr.evaluate(key("Enter"))
    ran = wait_for("typed", lambda: cexec(f"test -f {HOME}/b/hxc6typed && ! test -e {HOME}/a/hxc6typed")["exit_code"] == 0, 15)
    page.screenshot(path=f"{OUT}/desktop-typed.png")
    n = len([x for x in lat if x is not None])
    check(ran, f"typed keys ran `touch hxc6typed` in the clicked terminal (incus exec finds {HOME}/b/hxc6typed)")
    check(n >= len(lat) // 2, f"keystrokes come back in the picture ({n}/{len(lat)})")
    latency_summary("container_key_to_picture", lat)
    # clipboard container -> browser
    fr.evaluate("window.hxc.guestClipboard = null")
    want = "hxc6 from the container 42"
    r = cexec(f"printf %s '{want}' | setsid xclip -selection clipboard -i >/dev/null 2>&1", as_user=True)
    gc = wait_for("clip in", lambda: fr.evaluate("window.hxc.guestClipboard"), 15, 0.3)
    check(gc == want, f"the container's clipboard reaches the browser ({gc!r})")
    # browser -> container
    sent = "hxc6 from the browser 7"
    fr.evaluate(f"window.hxc.sendClipboard({json.dumps(sent)})")
    back = wait_for("clip out", lambda: (lambda o: o if o == sent else None)(
        cexec("xclip -selection clipboard -o", as_user=True)["stdout"]), 15, 0.5)
    check(back == sent, f"the browser's clipboard reaches the container (xclip -o: {back!r})")
    # files: upload through the Files panel into the user's home
    fr.click("#btn-files")
    listing = wait_js(fr, "window.hxc.files.entries.length ? window.hxc.files.entries.map(e => e.name + (e.dir ? '/' : '')) : null", 20)
    root = fr.evaluate("window.hxc.files.root")
    check(bool(listing) and "Downloads/" in listing and "b/" in listing,
          f"the Files panel lists the desktop user's home {root!r}: {listing}")
    fr.evaluate("window.hxc.files.list('Downloads')")
    wait_js(fr, "window.hxc.files.path === 'Downloads'", 10)
    data = os.urandom(3 * 1024 * 1024 + 4321)
    up = "hxc6 upload.bin"
    local = os.path.join(OUT, up)
    open(local, "wb").write(data)
    t0 = time.time()
    fr.set_input_files("#files-input", local)
    done = wait_js(fr, f"window.hxc.files.done.find(d => d.up && d.name === {json.dumps(up)}) || "
                       f"window.hxc.files.errors.find(d => d.name === {json.dumps(up)}) || null", 180)
    secs = time.time() - t0
    gpath = (done or {}).get("path") or f"Downloads/{up}"
    got = cexec(f"sha256sum {shlex.quote(HOME + '/' + gpath)}")["stdout"].split(" ")[0]
    check(bool(done) and not (done or {}).get("error") and got == hashlib.sha256(data).hexdigest(),
          f"a file uploaded through the Files panel is byte-identical in {HOME}/{gpath} ({len(data)} bytes, {secs:.1f} s)")
    RESULTS["files_upload"] = {"bytes": len(data), "secs": round(secs, 2)}
    fr.click("#files-close")
    _, audit = call("GET", "/audit/events?limit=500", token=ADMIN, ok=None)
    text = json.dumps(audit)
    check(f"ct/{CT}" in text and "ConsoleSessionStarted" in text and "ConsoleFileTransfer" in text,
          f"the container session and its file transfer are in the audit log (ct/{CT})")
    page.close()
    admin.close()

    # a phone (Pixel 7, dark): the same page takes the session over
    dev = dict(pw.devices["Pixel 7"])
    phone = login_context(browser, "admin", "admin", **dev, color_scheme="dark")
    ppage, pfr, pms = ui_console(phone, "phone")
    lay = ppage.evaluate("""(() => { const f = document.getElementById('hxc-frame').getBoundingClientRect();
        const bg = getComputedStyle(document.body).backgroundColor.match(/\\d+/g).map(Number);
        return {w: innerWidth, sw: document.documentElement.scrollWidth, fw: f.width, fh: f.height,
                dark: (0.3 * bg[0] + 0.59 * bg[1] + 0.11 * bg[2]) < 80}; })()""")
    ppage.screenshot(path=f"{OUT}/phone-dark.png")
    check(lay["sw"] <= lay["w"] + 1 and lay["fw"] >= lay["w"] * 0.9 and lay["fh"] > 200 and lay["dark"],
          f"Pixel 7, dark: the desktop fills the phone's width, nothing scrolls sideways, dark page ({lay}; "
          f"first picture {pms:.0f} ms)")
    pfr.evaluate("window.hxc.move(100, 700)")
    loc = wait_for("phone pointer", lambda: (lambda o: o if "x:100 y:700" in o else None)(
        cexec("xdotool getmouselocation", as_user=True)["stdout"]), 10, 0.5)
    check(bool(loc), f"the phone's session drives the container's pointer ({loc!r})")
    ppage.close()
    phone.close()
    browser.close()

# --------------------------------------------- native desktop client
if DESK:
    sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
    from hx_console_files_native import desktop_files_e2e

    def gexec(_vm, path, args, timeout=120):
        return cexec(" ".join(shlex.quote(a) for a in [path, *args]), timeout=timeout)

    def ct_sha(rel):
        return (cexec(f"sha256sum {shlex.quote(HOME + '/' + rel)}")["stdout"] or "").split(" ")[0] or None

    time.sleep(2)
    desktop_files_e2e(check, RESULTS, OUT, BASE, f"ct/{CT}", DESK, ct_sha, gexec, "admin", guest_home=HOME)
else:
    print("note - HXCT_DESKTOP_BIN not set: the native desktop client did not run", flush=True)

# ---------------------------------------- proxy device, uinput, cleanup
gone = wait_for("device removed", lambda: not sessions() and not device_present(), 30, 1)
check(gone, "the proxy device is removed after the linger (5 s) once nobody views the desktop")
before = open(f"{OUT}/input-devices-before.txt").read()
after = open("/proc/bus/input/devices").read() if os.path.exists("/proc/bus/input/devices") else ""
open(f"{OUT}/input-devices-after.txt", "w").write(after)
names = lambda t: {l.split("=", 1)[1].strip() for l in t.splitlines() if l.startswith("N: Name=")}  # noqa: E731
new = names(after) - names(before)
check(not any("Horcrux" in n for n in names(after)) and not new,
      f"no uinput device appeared on the runner ({len(names(before))} input devices before and after; new: {sorted(new)})")
r = cexec("journalctl -u horcrux-guest-agent --no-pager | tail -30")
open(f"{OUT}/agent.log", "w").write(r["stdout"])
call("POST", f"/containers/{CT}/stop", token=ADMIN, ok=None)

dump()
print("RESULTS " + json.dumps({k: v for k, v in RESULTS.items() if "latency" in k or k.endswith("_ms") or "picture" in k}), flush=True)
if FAILS:
    print(f"FAIL {len(FAILS)} check(s): {FAILS}", flush=True)
    sys.exit(1)
print("PASS Horcrux Console container e2e", flush=True)
