#!/usr/bin/env python3
"""Clipboard through the policy ask, END TO END: a REAL guest agent (the Linux horcrux-guest-agent in a real Debian guest with Xvfb +
xclip, so it has a real X clipboard) in REAL domains, a LIVE WebRTC console session, for the WEB page (Chromium) and the NATIVE client
(horcrux-console, headless). Run by clipboard_e2e.sh inside a privileged sibling container; prints `ok - ...` / `FAIL ...` and
`PROOF <key> true` lines for the keys the task's proof is built from (only for what really passed).

  copy OUT of WORK to the owner's screen: the viewer gets a question; NO -> nothing arrives; YES -> exactly that text, once; a second
  copy asks again. PASTE into PERSONAL: NO -> the guest's clipboard is unchanged; YES -> exactly that text. A user who may not answer
  (console-only grant, a user of the screen, the owner of another domain) gets 403 and the copy stays a no. Domain-to-domain over the
  vsock broker: asks, and who may answer it today.
"""
import hashlib, json, os, re, shlex, ssl, subprocess, sys, threading, time, urllib.error, urllib.request
sys.path.insert(0, "/tmp")
import hx_qga  # noqa: E402

BASE = "https://127.0.0.1:8006"
API = BASE + "/api"
CTX = ssl.create_default_context(); CTX.check_hostname = False; CTX.verify_mode = ssl.CERT_NONE
TOKEN = None
PROOF = {}
OUT = os.environ.get("OCC_OUT", "/out")
os.makedirs(OUT, exist_ok=True)
DESKTOP = os.environ.get("HX_DESKTOP_BIN", "/usr/local/bin/horcrux-console")
PW = {"admin": "admin", "owner": "Owner-pass-1", "conly": "Conly-pass-1", "screen": "Screen-pass-1", "other": "Other-pass-1"}


def call(method, path, body=None, ok=(200, 201, 202, 204), timeout=300, token="default"):
    data = None if body is None else json.dumps(body).encode()
    req = urllib.request.Request(API + path, data=data, method=method)
    req.add_header("Content-Type", "application/json")
    tok = TOKEN if token == "default" else token
    if tok:
        req.add_header("Authorization", "Bearer " + tok)
    try:
        with urllib.request.urlopen(req, context=CTX, timeout=timeout) as r:
            status, text = r.status, r.read().decode()
    except urllib.error.HTTPError as e:
        status, text = e.code, e.read().decode()
    if ok is not None and status not in ok:
        raise SystemExit(f"FAIL {method} {path} -> {status}: {text}")
    try:
        return status, json.loads(text) if text else None
    except ValueError:
        return status, text


def check(cond, what):
    if not cond:
        raise SystemExit("FAIL " + what)
    print("ok -", what, flush=True)


def proof(key, cond, what):
    check(cond, what)
    PROOF[key] = True
    print(f"PROOF {key} true", flush=True)


def sh(cmd, timeout=120):
    return subprocess.run(cmd, shell=True, capture_output=True, text=True, timeout=timeout)


def until(fn, secs, what, every=0.5):
    end = time.time() + secs
    last = None
    while time.time() < end:
        try:
            last = fn()
            if last:
                return last
        except Exception as e:  # noqa: BLE001
            last = repr(e)
        time.sleep(every)
    raise SystemExit(f"FAIL timeout ({secs}s): {what} (last: {last})")


DOM = {}
STORE = "/tmp/iso/vms"


def disks(dom):
    return [d["path"] for d in call("GET", f"/vms/{dom}")[1]["disks"]]


def qga_sock(dom):
    return os.path.splitext(disks(DOM.get(dom, dom))[0])[0] + ".qga.sock"


def g(dom, *argv, timeout=60, stdin=None):
    # the guest agent stalls for a while under host load: retry a call that timed out (every command here is safe to repeat)
    for attempt in range(3):
        try:
            return hx_qga.run(qga_sock(dom), argv[0], list(argv[1:]), timeout * (attempt + 1), stdin)
        except (TimeoutError, OSError, RuntimeError) as e:
            print(f"NOTE guest agent call retried ({attempt + 1}): {e!r}", flush=True)
            time.sleep(3)
    return hx_qga.run(qga_sock(dom), argv[0], list(argv[1:]), timeout * 4, stdin)


def gsh(dom, script, timeout=60):
    return g(dom, "/bin/sh", "-c", script, timeout=timeout)


def put_file(dom, local, remote, mode="0755"):
    import base64
    sock = qga_sock(dom)
    h = hx_qga.call(sock, "guest-file-open", {"path": remote, "mode": "wb"}, timeout=120)
    with open(local, "rb") as f:
        while True:
            chunk = f.read(48 * 1024)
            if not chunk:
                break
            hx_qga.call(sock, "guest-file-write", {"handle": h, "buf-b64": base64.b64encode(chunk).decode()}, timeout=60)
    hx_qga.call(sock, "guest-file-close", {"handle": h}, timeout=120)
    want = hashlib.sha256(open(local, "rb").read()).hexdigest()
    _, out, _ = gsh(dom, f"chmod {mode} {shlex.quote(remote)}; sha256sum {shlex.quote(remote)}", timeout=120)
    if want not in out:
        raise SystemExit(f"FAIL copy of {local} into {dom}:{remote} is not intact ({out!r})")


def wait_guest(dom, secs=600):
    until(lambda: os.path.exists(qga_sock(dom)) and hx_qga.call(qga_sock(dom), "guest-ping", timeout=40) == {}, secs, f"{dom}: guest agent answers", 2)


def set_clip(dom, text):
    r = gsh(dom, f"printf %s {shlex.quote(text)} | su hxuser -c 'DISPLAY=:7 xclip -selection clipboard -i >/dev/null 2>&1'")
    return r[0] == 0


def get_clip(dom):
    return gsh(dom, "su hxuser -c 'DISPLAY=:7 xclip -selection clipboard -o'")[1]


def audit_lines():
    p = "/var/log/horcrux/occlumency-policy.audit.jsonl"
    return [json.loads(l) for l in open(p)] if os.path.exists(p) else []


def tag():
    return hashlib.sha256(str(time.time()).encode()).hexdigest()[:8]


# ---------------------------------------------------------------------------------------------------- environment
sh("mkdir -p /tmp/iso /etc/horcrux /var/log/horcrux /etc/pam.d")
open("/etc/horcrux/role.toml", "w").write('role = "occlumency"\n')
open("/etc/pam.d/horcrux", "w").write("auth required pam_unix.so\naccount required pam_unix.so\n")
sh("groupadd -f horcrux-users")  # may sign in; rights only from the roles granted in Horcrux
for u in ("owner", "conly", "screen", "other"):
    sh(f"id {u} >/dev/null 2>&1 || useradd -M -G horcrux-users -s /usr/sbin/nologin {u}; echo {u}:{PW[u]} | chpasswd")
open("/tmp/iso/start-api.sh", "w").write("""
HORCRUX_HOST=0.0.0.0 HORCRUX_PORT=8006 HORCRUX_HTTP_REDIRECT_PORT=0 HORCRUX_DATA_DIR=/tmp/iso \\
HORCRUX_DATABASE_URL=sqlite:///tmp/iso/horcrux.db HORCRUX_SSL_DIR=/tmp/iso/ssl HORCRUX_CONSOLE_SETTINGS=/tmp/iso/console.json \\
HORCRUX_VM_STORAGE=/tmp/iso/vms ADMIN_PASSWORD=admin RUST_LOG=info,horcrux_vm::console=debug RATE_LIMIT_MAX_REQUESTS=100000 AUTH_RATE_LIMIT_MAX_REQUESTS=1000 \\
  nohup horcrux-api >> /tmp/iso/api.log 2>&1 &
echo $! > /tmp/iso/api.pid
for i in $(seq 1 90); do curl -skf https://127.0.0.1:8006/api/health >/dev/null && exit 0; sleep 1; done
echo "API did not start"; tail -50 /tmp/iso/api.log; exit 1
""")
sh("ip link add hxz-work type bridge && ip addr add 10.9.0.1/24 dev hxz-work && ip link set hxz-work up")
check(os.path.exists("/dev/vhost-vsock"), "host has /dev/vhost-vsock")
r = sh("bash /tmp/iso/start-api.sh")
check(r.returncode == 0, "API started " + r.stdout[-200:])
_, r = call("POST", "/auth/login", {"username": "admin", "password": "admin"}, ok=(200,), token=None)
TOKEN = r.get("ticket") or r.get("token")
_, cs = call("GET", "/console/settings")
cs.update(guest_tools=True)
call("PUT", "/console/settings", cs)

call("POST", "/domains/templates", {"name": "deb", "source_path": os.path.realpath("/tmp/guest.qcow2")}, timeout=900)
for name, cls, zone in (("work", "work", None), ("personal", "personal", "work")):
    body = {"name": name, "class": cls, "template": "deb", "memory_mb": 768, "cpus": 1}
    if zone:
        body["zone"] = zone
    _, d = call("POST", "/domains", body)
    DOM[name] = d["id"]
check(all(DOM.values()), f"two domains created ({DOM})")
POLICY = """version = 1

[[rule]]
from = "work"
to = "desktop"
clipboard = "ask"

[[rule]]
from = "desktop"
to = "personal"
clipboard = "ask"

[[rule]]
from = "work"
to = "personal"
clipboard = "ask"
"""
st, r = call("POST", "/occlumency/policy/apply", {"text": POLICY}, ok=None)
check(st == 200, f"policy with the desktop party applied ({st} {r})")

# accounts: console-only grant, a user of the screen, an owner of the OTHER domain, the owner of WORK
WID, PID = DOM["work"], DOM["personal"]
for name, role, privs, path in (
    ("conly", "role-conly", ["VM.Console", "VM.Console.Input", "VM.Console.Clipboard", "VM.Console.Files"], f"/vms/{WID}"),
    ("screen", "VMUser", None, f"/vms/{WID}"),
    ("other", "VMAdmin", None, f"/vms/{PID}"),
    ("owner", "VMAdmin", None, f"/vms/{WID}"),
):
    if privs:
        st, v = call("POST", "/roles", {"name": role, "privileges": privs}, ok=None)
        check(st in (200, 201), f"role {role} ({st} {v})")
    call("POST", "/users", {"username": name, "realm": "pam"})
    call("POST", "/acl", {"path": path, "subject_type": "user", "subject": f"{name}@pam", "role": role})
# the owner of PERSONAL may paste into it (VM.Config on personal): admin does that below; `other` owns personal only.
call("POST", "/acl", {"path": f"/vms/{PID}", "subject_type": "user", "subject": "owner@pam", "role": "VMAdmin"})

for d in ("work", "personal"):
    call("POST", f"/domains/{DOM[d]}/start", timeout=300)
for d in ("work", "personal"):
    wait_guest(d)
print("ok - both guests booted and answer the guest agent", flush=True)
for d in ("work", "personal"):
    gsh(d, "id hxuser >/dev/null 2>&1 || useradd -m -s /bin/sh hxuser; mkdir -p /usr/local/bin")
    gsh(d, "pkill -x horcrux-guest-agent; sleep 1; rm -f /usr/local/bin/horcrux-guest-agent; true")
    put_file(d, "/usr/local/bin/horcrux-guest-agent.musl", "/usr/local/bin/horcrux-guest-agent", "0755")
    gsh(d, "su hxuser -c 'nohup env HOME=/home/hxuser Xvfb :7 -screen 0 1024x768x24 >/tmp/xvfb.log 2>&1 &' ; sleep 2; "
           "su hxuser -c 'nohup env HOME=/home/hxuser DISPLAY=:7 sleep 100000 >/dev/null 2>&1 &'")
    gsh(d, "nohup /usr/local/bin/horcrux-guest-agent --port=/dev/virtio-ports/org.horcrux.console.0 >/tmp/agent.log 2>&1 &")
time.sleep(5)
# PERSONAL holds a known text (so "unchanged" means something). WORK starts EMPTY: the agent tells the node what the guest clipboard
# holds when a session starts, which would be a question of its own.
check(set_clip("personal", "before") and get_clip("personal").strip() == "before", "personal: the guest has a real X clipboard (xclip) holding 'before'")
check(set_clip("work", "") and get_clip("work") == "", "work: the guest's real X clipboard is empty")

# a plain VM (not a domain) on this host that has domains: the node says so
call("POST", "/vms", {"id": "plain1", "name": "plain1", "hypervisor": "qemu", "architecture": "x86_64", "cpus": 1, "memory": 128,
                      "disk_size": 1, "status": "stopped", "display": {"protocol": "none", "video": "std", "sound": "none"}, "hardware": {"nets": []}})
_, fr = call("GET", "/console/plain1/hxc/frame")
check(fr == {"mode": "nodomain"}, f"the node's frame record for a VM that is not a domain: {fr}")
_, fr = call("GET", f"/console/{WID}/hxc/frame")
check(fr.get("mode") == "domain" and fr.get("verified") is True and fr.get("text") == "WORK" and fr.get("trust") == "blue" and "colour" not in fr,
      f"the node's frame record for WORK is the signed one, with no colour string ({fr})")
call("DELETE", "/vms/plain1")

# ---------------------------------------------------------------------------------------------------- web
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

CLIPHOOK = """
window.__clips = [];
const orig = RTCPeerConnection.prototype.createDataChannel;
RTCPeerConnection.prototype.createDataChannel = function (label, o) {
  const dc = orig.call(this, label, o);
  if (label === 'clip') dc.addEventListener('message', e => { try { const m = JSON.parse(e.data); if (m.t === 'text') window.__clips.push(m.text); } catch (_) {} });
  return dc;
};
"""


def web_open(browser, vm, user, tag_):
    ctx = browser.new_context(ignore_https_errors=True, viewport={"width": 1280, "height": 800})
    ctx.add_init_script(CLIPHOOK)
    body = {"username": user, "password": PW[user]}
    if user != "admin":
        body["realm"] = "pam"
    r = ctx.request.post(BASE + "/api/auth/login", data=body)
    assert r.ok, (user, r.status, r.text())
    page = ctx.new_page()
    page.on("pageerror", lambda e: print("[pageerror]", e, flush=True))
    page.goto(f"{BASE}/api/console/{vm}/hxc")
    page.wait_for_selector("#trust")
    page.wait_for_function("window.hxc && (window.hxc.state === 'connected' || window.hxc.state === 'failed')", timeout=120000)
    assert page.evaluate("window.hxc.state") == "connected", "console did not connect"
    # the guest tools say hello a moment later with the clipboard capability
    page.wait_for_function("window.hxc.hello && window.hxc.hello.clipboard === true", timeout=90000)
    page.screenshot(path=f"{OUT}/web-{tag_}.png")
    return ctx, page


def ask_visible(page, secs=40):
    page.wait_for_selector("#ask:not([hidden]) button.allow", timeout=secs * 1000)
    return page.inner_text("#ask")


def clips(page):
    return page.evaluate("window.__clips")


try:
    pw_ctx = sync_playwright().start()
    browser = pw_ctx.chromium.launch(args=["--autoplay-policy=no-user-gesture-required"])
except Exception as e:  # noqa: BLE001
    raise SystemExit(f"FAIL no Chromium: {e}")

T = tag()
web = {}
# ---- WORK -> owner's screen, as the owner of WORK
ctx, page = web_open(browser, WID, "owner", "owner-work")
check("WORK" in page.inner_text("#trust") and "blue" in page.inner_text("#trust"), "web: the bar of WORK says WORK and blue (text and colour name)")
a1 = f"web-no-{T}"
check(set_clip("work", a1), "web: the guest copies text (xclip in WORK, seen by the REAL agent)")
q = ask_visible(page)
check("WORK" in q and "copy text to your clipboard" in q, f"web: the viewer is asked ({q.splitlines()[0][:100]!r})")
time.sleep(2)
check(clips(page) == [], "web: until it is answered nothing arrives")
page.locator("#ask button.deny").click()
time.sleep(6)
check(clips(page) == [] and page.evaluate("window.hxc.guestClipboard") is None, "web: ANSWER NO -> nothing arrived on the owner's side")
a2 = f"web-yes-{T}"
check(set_clip("work", a2), "web: the guest copies other text")
ask_visible(page)
page.locator("#ask button.allow").click()
until(lambda: clips(page), 30, "web: the text arrives after YES")
time.sleep(6)
check(clips(page) == [a2], f"web: ANSWER YES -> exactly that text, exactly once ({clips(page)})")
a3 = f"web-again-{T}"
set_clip("work", a3)
ask_visible(page)
check(clips(page) == [a2], "web: a second copy asks again (nothing arrived before the answer)")
page.locator("#ask button.deny").click()
web["copy_out"] = True
ctx.close()
time.sleep(4)

# ---- the owner's screen -> PERSONAL (paste in), as an owner of PERSONAL
ctx, page = web_open(browser, PID, "owner", "owner-personal")
p1 = f"paste-no-{T}"
page.evaluate("t => window.hxc.sendClipboard(t)", p1)
q = ask_visible(page)
check("paste text from your clipboard" in q, f"web: pasting into PERSONAL asks ({q.splitlines()[0][:100]!r})")
page.locator("#ask button.deny").click()
time.sleep(5)
check(get_clip("personal").strip() == "before", "web: ANSWER NO -> PERSONAL's guest clipboard is unchanged")
p2 = f"paste-yes-{T}"
page.evaluate("t => window.hxc.sendClipboard(t)", p2)
ask_visible(page)
n_audit = len(audit_lines())
page.locator("#ask button.allow").click()
until(lambda: get_clip("personal") == p2, 30, "web: pasted text arrives in PERSONAL")
check(True, "web: ANSWER YES -> exactly that text is PERSONAL's clipboard (xclip -o in the guest)")
ctx.close()
time.sleep(4)

# ---- who may not answer: 403, and the copy stays a no (live ask from the real guest)
forbidden = {}
for user in ("conly", "screen"):
    ctx, page = web_open(browser, WID, user, f"{user}-work")
    t = f"web-403-{user}-{T}"
    set_clip("work", t)
    ask_visible(page)
    page.locator("#ask button.allow").click()
    page.wait_for_function("document.getElementById('ask').innerText.includes('Only the owner')", timeout=20000)
    time.sleep(5)
    forbidden[f"web:{user}"] = clips(page) == []
    check(clips(page) == [], f"web: {user} clicked Allow -> the page says only the owner may answer, and nothing arrived")
    ctx.close()
    time.sleep(4)
# the owner of ANOTHER domain cannot even open WORK's console; with a LIVE ask id (from the owner's viewer) every one of them is refused
ctx, page = web_open(browser, WID, "owner", "owner-work-403")
t = f"web-403-direct-{T}"
set_clip("work", t)
ask_visible(page)
ask_id = page.evaluate("window.hxc.asks[0].id")
for user in ("conly", "screen", "other"):
    _, tk = call("POST", "/auth/login", {"username": user, "password": PW[user], "realm": "pam"}, ok=(200,), token=None)
    st, body = call("POST", f"/console/{WID}/hxc/asks/{ask_id}", {"answer": "allow"}, ok=None, token=tk.get("ticket") or tk.get("token"))
    forbidden[f"web:{user}:direct"] = st == 403
    check(st == 403, f"web: {user} POSTs Allow for the live ask of WORK -> {st}")
time.sleep(5)
check(clips(page) == [], "web: and the live ask is still open and nothing arrived")
page.locator("#ask button.deny").click()
ctx.close()
PROOF["forbidden_user_403_web"] = all(v for k, v in forbidden.items() if k.startswith("web:"))
proof("clipboard_e2e_web", web.get("copy_out") is True, "web: real guest agent, live WebRTC session, two domains: ask, no, yes once, ask again, paste NO/YES, 403")
browser.close()
pw_ctx.stop()

# ---------------------------------------------------------------------------------------------------- native
def fingerprint():
    der = ssl.PEM_cert_to_DER_cert(ssl.get_server_certificate(("127.0.0.1", 8006)))
    return hashlib.sha256(der).hexdigest()


def vm_sessions(vm):
    st, body = call("GET", f"/console/{vm}/hxc/sessions", ok=None)
    return body if st == 200 and isinstance(body, list) else []


def settle(vm):
    """The guest tools talk to ONE session at a time and the node keeps a vanished viewer's session until it times out (30 s,
    session_idle_timeout_secs), so a copy in the guest meanwhile is asked of a viewer that is gone (run 68284: the web page's session
    still held the link, the audit had `ask-created`, the native client was linked 5 s later and never heard of it). End what is left
    the way an administrator does, then wait until the link is free."""
    for _ in range(3):
        old = vm_sessions(vm)
        if not old:
            return
        for s in old:
            call("DELETE", f"/console/{vm}/hxc/sessions/{s['id']}", ok=None)
        end = time.time() + 15
        while time.time() < end and vm_sessions(vm):
            time.sleep(0.5)
    until(lambda: not vm_sessions(vm), 20, f"no console session left on {vm[:8]}")


def after_link(vm, fn):
    """Run `fn` (a copy in the guest) once a session of this VM has the guest tools linked: before that nobody could be asked."""
    def run():
        end = time.time() + 60
        while time.time() < end and not any((s.get("stats") or {}).get("guest_tools") for s in vm_sessions(vm)):
            time.sleep(0.5)
        fn()
    return run


def native(vm, user, answers, extra, actions=(), timeout=300):
    """Run the real horcrux-console headless; `actions` = [(seconds after start, fn)] run in the background. Returns the report."""
    settle(vm)
    work = f"/tmp/native-{tag()}"
    os.makedirs(work + "/cfg", exist_ok=True); os.makedirs(work + "/home", exist_ok=True)
    env = dict(os.environ, HORCRUX_PASSWORD=PW[user], XDG_CONFIG_HOME=work + "/cfg", HOME=work + "/home")
    argv = [DESKTOP, "--headless", "--node", BASE, "--user", user, "--vm", vm, "--cert-sha256", fingerprint(), "--warmup-secs", "4",
            "--ask-answer", answers] + extra
    t0 = time.time()
    for at, fn in actions:
        threading.Timer(at, after_link(vm, fn)).start()
    p = subprocess.run(argv, env=env, capture_output=True, text=True, timeout=timeout)
    lines = [ln for ln in p.stdout.strip().splitlines() if ln.startswith("{")]
    rep = json.loads(lines[-1]) if lines else {}
    open(f"{OUT}/native-{user}-{int(t0)}.json", "w").write(json.dumps(rep, indent=1))
    print(f"native {user}@{vm[:8]} rc={p.returncode} asks={len(rep.get('asks', []))} results={rep.get('ask_results')} clips={rep.get('clips')} "
          f"frame={(rep.get('frame') or {}).get('line')} err={p.stderr.strip()[-200:]!r}", flush=True)
    return rep


# a realistic user logs in with their own name: the headless client asks for the realm through the user's login (pam users are the same name)
T = tag()
n_no = f"nat-no-{T}"
SNAP = f"{OUT}/native-window-{T}.ppm"
rep = native(WID, "owner", "deny", ["--clip-wait", "25", "--hold-secs", "8", "--window-snapshot", SNAP, "--window-size", "1280x800"], [(14, lambda: set_clip("work", n_no))])


def ppm(path):
    d = open(path, "rb").read()
    m = re.match(rb"P6\n(\d+) (\d+)\n255\n", d)
    w, h = int(m.group(1)), int(m.group(2))
    body = d[m.end():]
    return w, h, (lambda x, y: tuple(body[3 * (y * w + x):3 * (y * w + x) + 3]))


# the WINDOW as the real native client draws it for this session: label bar and frame strips in the domain's colour (blue), the guest's picture inside
w_, h_, px = ppm(SNAP)
BLUE = (0x15, 0x65, 0xC0)
edge = [(0, 0), (w_ // 2, 0), (w_ - 1, 0), (0, h_ // 2), (w_ - 1, h_ // 2), (0, h_ - 1), (w_ // 2, h_ - 1), (w_ - 1, h_ - 1), (4, h_ // 2), (w_ - 5, h_ // 2), (w_ // 2, h_ - 5)]
bad = [(e, px(*e)) for e in edge if px(*e) != BLUE]
check(not bad, f"native: the window's bar and all four frame strips are the signed blue ({bad})")
bar_white = sum(1 for x in range(0, w_, 2) for y in range(0, 22) if px(x, y) == (255, 255, 255))
check(bar_white > 40, f"native: the bar carries text in the foreground colour ({bar_white} text pixels)")
inside = {px(x, y) for x in range(40, w_ - 40, 37) for y in range(60, h_ - 40, 29)}
check(len(inside) > 1 or inside != {BLUE}, "native: the picture area shows the guest, not the frame colour")
print("PROOF native_frame_linux_real_session true", flush=True)
check((rep.get("frame") or {}).get("line") == "WORK | blue | work", f"native: the client's frame record for the domain VM is {(rep.get('frame') or {}).get('line')!r}")
check(len(rep.get("asks", [])) == 1 and rep["asks"][0]["dir"] == "out" and rep["asks"][0]["kind"] == "clipboard", f"native: the viewer is asked once ({rep.get('asks')})")
check((rep.get("sync") or {}).get("clip_received") in ([], None) and not rep.get("clips"), f"native: ANSWER NO -> nothing arrived ({rep.get('clips')})")
time.sleep(4)
n_yes, n_again = f"nat-yes-{T}", f"nat-again-{T}"
rep = native(WID, "owner", "allow,deny", ["--clip-wait", "30", "--hold-secs", "50"],
             [(14, lambda: set_clip("work", n_yes)), (26, lambda: set_clip("work", n_again))])
check(rep.get("clips") == [n_yes], f"native: ANSWER YES -> exactly that text, exactly once, and the second copy was refused by 'deny' ({rep.get('clips')})")
check(len(rep.get("asks", [])) == 2 and rep["ask_results"][0].startswith("allow:") and rep["ask_results"][1].startswith("deny:"),
      f"native: the second identical-kind copy asked again ({rep.get('ask_results')})")
time.sleep(4)
# paste into PERSONAL (its clipboard holds what the web run pasted: back to the known text first)
check(set_clip("personal", "before") and get_clip("personal").strip() == "before", "native: PERSONAL's guest clipboard is reset to 'before'")
q1 = f"nat-paste-no-{T}"
rep = native(PID, "owner", "deny", ["--clip-send", q1])
check(len(rep.get("asks", [])) == 1 and rep["asks"][0]["dir"] == "in", f"native: pasting into PERSONAL asks ({rep.get('asks')})")
time.sleep(3)
check(get_clip("personal").strip() == "before", "native: ANSWER NO -> PERSONAL's guest clipboard is unchanged")
time.sleep(4)
q2 = f"nat-paste-yes-{T}"
rep = native(PID, "owner", "allow", ["--clip-send", q2])
until(lambda: get_clip("personal") == q2, 20, "native: pasted text arrives in PERSONAL")
check(True, "native: ANSWER YES -> exactly that text is PERSONAL's clipboard")
nat_ok = True
# 403 for people who may not answer, against a live ask
nforb = {}
for user in ("conly", "screen"):
    time.sleep(4)
    t = f"nat-403-{user}-{T}"
    rep = native(WID, user, "allow", ["--clip-wait", "20", "--hold-secs", "5"], [(14, lambda t=t: set_clip("work", t))])
    res = rep.get("ask_results") or []
    nforb[user] = bool(res) and all(r.endswith(":403") for r in res) and not rep.get("clips")
    check(nforb[user], f"native: {user} answered Allow -> 403 and nothing arrived ({res}, clips {rep.get('clips')})")
# the owner of another domain has no console on WORK at all: no session, no ask
env_o = dict(os.environ, HORCRUX_PASSWORD=PW["other"], XDG_CONFIG_HOME="/tmp/nat-o/cfg", HOME="/tmp/nat-o/home")
os.makedirs("/tmp/nat-o/cfg", exist_ok=True); os.makedirs("/tmp/nat-o/home", exist_ok=True)
po = subprocess.run([DESKTOP, "--headless", "--node", BASE, "--user", "other", "--vm", WID, "--cert-sha256", fingerprint(), "--warmup-secs", "2"],
                    env=env_o, capture_output=True, text=True, timeout=120)
nforb["other"] = po.returncode != 0
check(po.returncode != 0, f"native: the owner of another domain cannot even open WORK's console (rc {po.returncode}: {po.stderr.strip()[-120:]!r})")
proof("clipboard_e2e_native", nat_ok, "native: real guest agent, live WebRTC session through horcrux-console: ask, no, yes once, ask again, paste NO/YES")
proof("forbidden_user_403", all(nforb.values()) and PROOF.get("forbidden_user_403_web") is True, "console-only, user of the screen and owner of another domain get 403 on web and native, against a live ask")

# ---------------------------------------------------------------------------------------------------- domain to domain (vsock broker)
def send(frm, kind, to, *extra, stdin=None):
    return g(frm, "/usr/local/bin/horcrux-guest-agent", "send", kind, to, *extra, timeout=90, stdin=stdin)


def asks():
    return call("GET", "/occlumency/policy/asks")[1]["asks"]


v1 = f"d2d-{T}"
res = {}
th = threading.Thread(target=lambda: res.update(r=send("work", "copy", "personal", stdin=v1)))
th.start()
a = until(asks, 30, "an ask from WORK to PERSONAL is waiting")[0]
ok_users = {}
for user in ("conly", "other"):
    _, tk = call("POST", "/auth/login", {"username": user, "password": PW[user], "realm": "pam"}, ok=(200,), token=None)
    st, body = call("POST", f"/occlumency/policy/asks/{a['id']}", {"answer": "allow"}, ok=None, token=tk.get("ticket") or tk.get("token"))
    ok_users[user] = st
    print(f"NOTE vsock broker ask answered by {user}: {st}", flush=True)
check(all(s == 403 for s in ok_users.values()), f"vsock: a user without SysModify gets 403 on the broker's ask ({ok_users})")
check(get_clip("personal").strip() != v1, "vsock: and nothing arrived in PERSONAL")
st, _ = call("POST", f"/occlumency/policy/asks/{a['id']}", {"answer": "allow"}, ok=None)
check(st == 200, f"vsock: the admin may answer ({st})")
th.join()
until(lambda: get_clip("personal") == v1, 30, "vsock: the text arrives")
check(True, "vsock: domain-to-domain copy WORK -> PERSONAL after the admin's yes: exactly that text")
print("PROOF done", json.dumps(PROOF), flush=True)
json.dump(PROOF, open(f"{OUT}/proof.json", "w"))
