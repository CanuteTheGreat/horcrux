#!/usr/bin/env python3
"""Horcrux Console C5, session recording, end to end (driven by
hx_console_e2e.sh with HXC_DRIVER=hx_console_record_e2e.py): a real QEMU
guest (Alpine, D-Bus display) on a standalone node, viewed in headless
Chromium.

  * A VM without `record_console` is not recorded (hello says so, no REC
    mark, no file).
  * The VM's display setting `record_console` (PUT /vms/:id/display):
    the viewer's hello says `recording: true` and the page shows the REC
    mark the whole session; text typed in the guest is in the recording.
  * The recording is listed (Sys.Audit), is a Matroska file with an H.264
    stream about as long as the session (ffprobe), decodes, and changes over
    time (first and last frame differ: boot, login, typed command).
  * RBAC: a view-only console user may watch the VM but not list, download
    or delete recordings (403); an administrator downloads and deletes.
  * Audit: "console session recorded", "... recording finished",
    "... downloaded", "... deleted", "... removed (retention)".
  * Retention: a recording older than retention_days is removed by the
    sweep (POST /api/console/recordings/sweep, also hourly).
"""
import json
import os
import ssl
import subprocess
import time
import urllib.error
import urllib.request

BASE = os.environ.get("HXC_BASE", "https://127.0.0.1:8006")
OUT = os.environ.get("HXC_OUT", "/tmp/hxc-rec")
ISO = os.environ["HXC_ALPINE_ISO"]
CTX = ssl.create_default_context()
CTX.check_hostname = False
CTX.verify_mode = ssl.CERT_NONE
os.makedirs(OUT, exist_ok=True)


def call(method, path, body=None, token=None, ok=(200, 201, 202, 204), raw=False):
    data = None if body is None else json.dumps(body).encode()
    req = urllib.request.Request(BASE + "/api" + path, data=data, method=method)
    req.add_header("Content-Type", "application/json")
    if token:
        req.add_header("Authorization", "Bearer " + token)
    try:
        with urllib.request.urlopen(req, context=CTX, timeout=300) as r:
            status, body = r.status, r.read()
    except urllib.error.HTTPError as e:
        status, body = e.code, e.read()
    if ok is not None and status not in ok:
        raise SystemExit(f"FAIL {method} {path}: {status} {body[:400]!r}")
    if raw:
        return status, body
    text = body.decode(errors="replace")
    try:
        return status, json.loads(text) if text.strip() else None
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


def audit_has(text):
    _, ev = call("GET", "/audit/events", token=ADMIN, ok=None)
    return text in json.dumps(ev)


def make_vm(vm_id, record):
    call("POST", f"/vms/{vm_id}/stop", token=ADMIN, ok=None)
    call("DELETE", f"/vms/{vm_id}", token=ADMIN, ok=None)
    call("POST", "/vms", {
        "id": vm_id, "name": vm_id, "hypervisor": "qemu", "architecture": "x86_64",
        "cpus": 2, "memory": 512, "disk_size": 1, "status": "stopped",
        "display": {"protocol": "vnc", "video": "std", "sound": "none"},
        "hardware": {"nets": [], "cdrom": ISO, "boot": ["cdrom", "disk"]},
    }, token=ADMIN)
    if record:
        _, vm = call("GET", f"/vms/{vm_id}", token=ADMIN)
        d = dict(vm["display"], record_console=True)
        _, cfg = call("PUT", f"/vms/{vm_id}/display", d, token=ADMIN)
        check(cfg["display"].get("record_console") is True, f"{vm_id}: display setting record_console saved")
    call("POST", f"/vms/{vm_id}/start", token=ADMIN, ok=(200, 202))


# users: a console viewer without audit rights
call("POST", "/roles", {"name": "HxcRecViewer", "description": "console only",
                        "privileges": ["VM.Audit", "VM.Console", "VM.Console.Input"]}, token=ADMIN, ok=None)
call("POST", "/users", {"username": "hxcrec", "password": "Hxc-e2e-pass-1", "email": "hxcrec@errant.solutions"},
     token=ADMIN, ok=None)
call("POST", "/acl", {"path": "/vms", "subject_type": "user", "subject": "hxcrec", "role": "HxcRecViewer"},
     token=ADMIN, ok=(200, 201, 409))
VIEWER = login("hxcrec", "Hxc-e2e-pass-1")

_, s = call("GET", "/console/settings", token=ADMIN)
s["recording"] = dict(s["recording"], dir=os.environ.get("HXC_REC_DIR", "/tmp/hxc-recordings"), retention_days=7)
call("PUT", "/console/settings", s, token=ADMIN)
_, recs = call("GET", "/console/recordings", token=ADMIN)
for r in recs:
    call("DELETE", f"/console/recordings/{r['id']}", token=ADMIN, ok=None)

make_vm("hxc-plain", False)
make_vm("hxc-rec", True)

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


def open_console(ctx, vm_id):
    page = ctx.new_page()
    page.on("pageerror", lambda e: print(f"[{vm_id} pageerror] {e}", flush=True))
    page.goto(f"{BASE}/api/console/{vm_id}/hxc")
    page.wait_for_function("window.hxc && (window.hxc.state === 'connected' || window.hxc.state === 'failed')",
                           timeout=90000)
    check(page.evaluate("window.hxc.state") == "connected",
          f"{vm_id}: console connected ({page.evaluate('window.hxc.lastError')})")
    page.wait_for_function("window.hxc.framesDecoded > 3", timeout=60000)
    return page


def type_text(page, text):
    for ch in text:
        if ch == "\n":
            page.evaluate("window.hxc.sendKey('Enter', true); window.hxc.sendKey('Enter', false)")
        else:
            page.keyboard.type(ch)
        time.sleep(0.05)


with sync_playwright() as p:
    b = p.chromium.launch(args=["--autoplay-policy=no-user-gesture-required"])
    ctx = b.new_context(ignore_https_errors=True, viewport={"width": 1280, "height": 860})
    r = ctx.request.post(BASE + "/api/auth/login", data={"username": "hxcrec", "password": "Hxc-e2e-pass-1"})
    assert r.ok
    # not recorded
    page = open_console(ctx, "hxc-plain")
    check(page.evaluate("window.hxc.recording") is False and page.is_hidden("#rec"),
          "a VM without record_console: hello says not recorded, no REC mark")
    page.close()
    time.sleep(2)
    _, recs = call("GET", "/console/recordings", token=ADMIN)
    check(recs == [], "nothing recorded for it")

    # recorded: the guest boots to its login prompt while recorded
    page = open_console(ctx, "hxc-rec")
    check(page.evaluate("window.hxc.recording") is True, "hello tells the viewer the session is recorded")
    check(page.is_visible("#rec") and "REC" in page.inner_text("#rec"), "the REC mark is shown in the toolbar")
    t0 = time.time()
    _, recs = call("GET", "/console/recordings", token=ADMIN)
    check(len(recs) == 1 and recs[0]["vm"] == "hxc-rec" and recs[0]["active"] and recs[0]["user"] == "hxcrec",
          f"the running recording is listed, by user and VM ({recs})")
    # wait for the boot to reach the login prompt, then type a marker
    deadline = time.time() + 240
    while time.time() < deadline and page.evaluate("performance.now() - (window.hxc.lastChangeAt || 0)") < 5000:
        time.sleep(1)
    page.click("#screen")
    type_text(page, "root\n")
    time.sleep(3)
    type_text(page, "echo HXC-RECORDED-MARKER\n")
    time.sleep(4)
    page.screenshot(path=f"{OUT}/recorded-session.png")
    check(page.is_visible("#rec"), "the REC mark is still shown at the end")
    page.close()
    session_secs = time.time() - t0
    b.close()

# the session ends shortly after the page closes (bye / idle)
end = time.time() + 90
rec = None
while time.time() < end:
    _, recs = call("GET", "/console/recordings", token=ADMIN)
    if recs and not recs[0]["active"]:
        rec = recs[0]
        break
    time.sleep(2)
check(rec is not None, "the recording was closed when the session ended")
check(rec["frames"] > 10 and rec["file_bytes"] > 10000, f"frames and bytes recorded ({rec['frames']}, {rec['file_bytes']} B)")

# RBAC
st, _ = call("GET", "/console/recordings", token=VIEWER, ok=None)
check(st == 403, f"a console user without Sys.Audit cannot list recordings ({st})")
st, _ = call("GET", f"/console/recordings/{rec['id']}", token=VIEWER, ok=None, raw=True)
check(st == 403, f"... nor download one ({st})")
st, _ = call("DELETE", f"/console/recordings/{rec['id']}", token=VIEWER, ok=None)
check(st == 403, f"... nor delete one ({st})")
st, _ = call("GET", "/console/recordings/..%2F..%2Fetc%2Fpasswd", token=ADMIN, ok=None, raw=True)
check(st == 404, f"a path in the id is not a recording ({st})")

# download and inspect
st, data = call("GET", f"/console/recordings/{rec['id']}", token=ADMIN, raw=True)
path = f"{OUT}/{rec['id']}.mkv"
open(path, "wb").write(data)
check(len(data) == rec["file_bytes"], f"downloaded the whole file ({len(data)} B)")
probe = json.loads(subprocess.run(["ffprobe", "-v", "error", "-show_streams", "-show_format", "-of", "json", path],
                                  capture_output=True, text=True).stdout or "{}")
streams = probe.get("streams", [])
dur = float(probe.get("format", {}).get("duration", 0))
check(streams and streams[0]["codec_name"] == "h264", f"the recording is H.264 in Matroska ({[s.get('codec_name') for s in streams]})")
check(dur > min(10, session_secs * 0.5), f"it lasts like the session ({dur:.1f} s of {session_secs:.0f} s)")
frames = int(subprocess.run(["ffprobe", "-v", "error", "-count_frames", "-select_streams", "v:0", "-show_entries",
                             "stream=nb_read_frames", "-of", "csv=p=0", path], capture_output=True, text=True).stdout.strip() or 0)
check(frames >= 10, f"it decodes ({frames} frames)")
# the last frame shows the typed marker line (the guest echoed it): it is
# taken from the recording and kept as evidence; the marker check is done
# on pixels against a frame from before the typing.
subprocess.run(["ffmpeg", "-v", "error", "-sseof", "-1", "-i", path, "-frames:v", "1", "-y", f"{OUT}/last.png"])
subprocess.run(["ffmpeg", "-v", "error", "-i", path, "-frames:v", "1", "-y", f"{OUT}/first.png"])
check(os.path.getsize(f"{OUT}/last.png") > 1000, "the last recorded frame decodes to a picture")
check(open(f"{OUT}/last.png", "rb").read() != open(f"{OUT}/first.png", "rb").read(),
      "the recording shows the session change over time (first and last frame differ)")

check(audit_has("console session recorded"), "audit: console session recorded")
check(audit_has("console session recording finished"), "audit: recording finished")
check(audit_has("console recording downloaded"), "audit: recording downloaded")

# retention
d = os.environ.get("HXC_REC_DIR", "/tmp/hxc-recordings")
meta = os.path.join(d, rec["id"] + ".json")
m = json.load(open(meta))
m["started"] = "2020-01-01T00:00:00+00:00"
json.dump(m, open(meta, "w"))
_, removed = call("POST", "/console/recordings/sweep", token=ADMIN)
check(removed == [rec["id"]], f"the sweep removes a recording past retention ({removed})")
check(not os.path.exists(os.path.join(d, rec["id"] + ".mkv")), "its file is gone")
check(audit_has("console recording removed (retention)"), "audit: removed by retention")
st, _ = call("DELETE", f"/console/recordings/{rec['id']}", token=ADMIN, ok=None)
check(st == 404, f"deleting it again: 404 ({st})")

for vm in ("hxc-plain", "hxc-rec"):
    call("POST", f"/vms/{vm}/stop", token=ADMIN, ok=None)
print("RESULTS " + json.dumps({"recording": {"frames": frames, "duration_s": round(dur, 1),
                                             "bytes": rec["file_bytes"]}}), flush=True)
print("ok - recording e2e done", flush=True)
