#!/usr/bin/env python3
# On-device QA of SSHerpa's ssh_config import with ProxyJump (Settings > Import from SSH config).
# Vendored into the real-phone lane (ci/phone-lane/ssherpa). Usage (always under the phone lock): qa-ssh-config-import.py OUT_DIR [wildcard|order]
# The helpers (adb, nodes, find, tap, ...) come from dev-scripts/qa-device-evidence.py of the SAME app commit the lane tests:
# $PL_SRC/dev-scripts/qa-device-evidence.py (PL_SRC is set by the lane; QA_EVIDENCE_PY overrides). Needs no sshd.
#   wildcard: `Host *.x / ProxyJump jump-<tag>.invalid` + `Host jump-*.invalid` (jump host has no alias)
#   order:    `Host app` with `ProxyJump bastion` written ABOVE `Host bastion`
# Proof: snackbar "Imported 2 connection(s)", both rows in the host list with the config's
# addresses, and the app row's edit screen shows the jump host. Both rows are deleted afterwards.
# Exit 0 pass, 1 app finding (result.json + screenshots), 2 environment (phone/app missing).
# Both orders failed with "FOREIGN KEY constraint failed (code 787)" before SSHerpa 1687b3b.
import sys, os, time, json, secrets, importlib.util
EVPY = os.environ.get("QA_EVIDENCE_PY") or os.path.join(os.environ.get("PL_SRC", "."), "dev-scripts", "qa-device-evidence.py")
if not os.path.isfile(EVPY):
    print(f"INFRA qa-device-evidence.py not found at {EVPY}", file=sys.stderr); sys.exit(2)
spec = importlib.util.spec_from_file_location("ev", EVPY)
ev = importlib.util.module_from_spec(spec); spec.loader.exec_module(ev)
adb, nodes, find, tap, shot, type_text = ev.adb, ev.nodes, ev.find, ev.tap, ev.shot, ev.type_text
PKG = ev.PKG
OUT = sys.argv[1]; os.makedirs(OUT, exist_ok=True)
if adb("get-state", check=False).stdout.strip() != "device" or PKG not in adb("shell", "pm", "list", "packages", PKG, check=False).stdout:
    print(f"INFRA environment: phone not attached or {PKG} not installed", file=sys.stderr)
    sys.exit(2)
TAG = os.environ.get("QA_TAG") or "q" + secrets.token_hex(3)
APP, JUMP = f"app-{TAG}.qapj.test", f"jump-{TAG}.invalid"
FNAME = f"ssherpa-qa-pj-{TAG}.config"
CFG = f"""Host *.qapj.test
    Port 2222
    ProxyJump {JUMP}
Host {APP}
    HostName 10.9.9.9
Host jump-*.invalid
    HostName 192.0.2.77
    Port 2200
"""
VARIANT = sys.argv[2] if len(sys.argv) > 2 else "wildcard"
APP_ADDR, JUMP_ADDR = "10.9.9.9:2222", "192.0.2.77:2200"
if VARIANT == "order":
    # A host written ABOVE the Host block of its jump host (the other ordering that hit the FK).
    APP, JUMP = f"app-{TAG}.qaorder.test", f"bastion-{TAG}"
    CFG = f"""Host {APP}
    HostName 10.9.9.8
    ProxyJump {JUMP}
Host {JUMP}
    HostName 192.0.2.78
    Port 2201
"""
    APP_ADDR, JUMP_ADDR = "10.9.9.8:22", "192.0.2.78:2201"
res = {"tag": TAG, "variant": VARIANT, "steps": []}
def log(*a):
    m = " ".join(str(x) for x in a); print(m, flush=True); res["steps"].append(m)
def texts(): return [(a.get("text") or a.get("content-desc") or "") for a in nodes()]
def scroll_find(label, n=6):
    for _ in range(n):
        a = find(label, timeout=3)
        if a: return a
        adb("shell", "input", "swipe", "540", "1700", "540", "1100", "900"); time.sleep(1.5)
    return None
def go_home():
    adb("shell", "input", "keyevent", "KEYCODE_WAKEUP"); adb("shell", "wm", "dismiss-keyguard", check=False)
    adb("shell", "am", "force-stop", PKG)
    adb("shell", "monkey", "-p", PKG, "-c", "android.intent.category.LAUNCHER", "1")
    # The home screen is the one with the Quick Connect row; a restored session/settings screen or a
    # still-shown keyguard are not (Settings' gear label also exists on the Settings screen itself).
    end = time.time() + 30
    while time.time() < end:
        labels = set(texts())
        if "Quick Connect" in labels and "Settings" in labels: return
        if "Back" in labels or "Close" in labels or any(l.startswith("Close ") for l in labels):
            adb("shell", "input", "keyevent", "KEYCODE_BACK")
        elif not labels or not (labels & {"Settings", "Quick Connect"}):
            adb("shell", "input", "keyevent", "KEYCODE_WAKEUP"); adb("shell", "wm", "dismiss-keyguard", check=False)
        time.sleep(1.5)
    raise RuntimeError("home screen (Quick Connect + Settings) not found")
def edit_row(nick):
    # filter list via search, then tap the edit icon on the row of `nick`
    s = find("Search hosts", timeout=10); tap(s); type_text(TAG); time.sleep(1.5)
    adb("shell", "input", "keyevent", "KEYCODE_BACK"); time.sleep(1)
    ns = nodes(); row = next((a for a in ns if a.get("text") == nick), None)
    if not row: raise RuntimeError(f"row {nick} not in list: {texts()}")
    edits = [a for a in ns if a.get("content-desc") == "Edit connection"]
    e = min(edits, key=lambda a: abs(a["cy"] - row["cy"])); tap(e)
    if not find("Jump host", timeout=10): raise RuntimeError("edit screen not shown")
rc = 1
a11y_before = adb("shell", "settings", "get", "secure", "enabled_accessibility_services", check=False).stdout.strip()
try:
    m = adb("shell", "dumpsys", "package", PKG).stdout
    res["installed"] = [l.strip() for l in m.splitlines() if "versionCode" in l or "lastUpdateTime" in l][:2]
    log("installed", res["installed"])
    p = os.path.join(OUT, FNAME); open(p, "w").write(CFG)
    adb("push", p, f"/sdcard/Download/{FNAME}")
    adb("shell", "input", "keyevent", "KEYCODE_WAKEUP"); adb("shell", "wm", "dismiss-keyguard", check=False)
    go_home(); shot(OUT, "01-home.png")
    tap(find("Settings"))
    b = scroll_find("Import from SSH config", 20)
    if not b: raise RuntimeError("Import button not found")
    tap(b); time.sleep(2.5); shot(OUT, "02-picker.png")
    f = find(FNAME, timeout=5)
    if not f:
        r = find("Show roots", timeout=3)
        if r: tap(r); time.sleep(1)
        d = find("Downloads", timeout=5) or find("Download", timeout=3)
        if d: tap(d); time.sleep(2)
        f = scroll_find(FNAME, 4)
    if not f: shot(OUT, "02b-picker-nofile.png"); raise RuntimeError(f"file not in picker: {texts()[:40]}")
    tap(f)
    msg = None; end = time.time() + 12
    while time.time() < end and not msg:
        msg = next((t for t in texts() if "Imported" in t or "import" in t.lower() and "fail" in t.lower() or "No usable" in t), None)
    shot(OUT, "03-after-import.png"); log("snackbar:", msg); res["snackbar"] = msg
    ok_msg = bool(msg) and msg.startswith("Imported 2 connection")
    snack_missed = msg is None  # transient snackbar can vanish between uiautomator dumps; the list below is the proof
    adb("shell", "input", "keyevent", "KEYCODE_BACK"); time.sleep(1.5)
    if not find("Search hosts", timeout=8): go_home()
    s = find("Search hosts"); tap(s); type_text(TAG); time.sleep(1.5); adb("shell", "input", "keyevent", "KEYCODE_BACK"); time.sleep(1)
    t = texts(); shot(OUT, "04-list.png")
    res["list"] = [x for x in t if TAG in x or APP_ADDR.split(":")[0] in x or JUMP_ADDR.split(":")[0] in x]
    log("list:", res["list"])
    ok_list = APP in t and JUMP in t and any(APP_ADDR.split(":")[0] in x for x in t) and any(JUMP_ADDR in x for x in t)
    go_home(); edit_row(APP); shot(OUT, "05-edit-app.png")
    eds = [a.get("text") for a in nodes() if a.get("class","").endswith("EditText")]
    res["edit_fields"] = eds; log("edit fields:", eds)
    jf = {"text": JUMP if JUMP in eds else next((x for x in eds if x and "connect directly" in x), None)}
    ok_link = jf.get("text") == JUMP
    # cleanup: delete both imported connections
    for nick in (APP, JUMP):
        if nick != APP: go_home(); edit_row(nick)
        tap(find("Delete connection")); tap(find("Delete", timeout=5)); time.sleep(1.5)
    go_home(); s = find("Search hosts", timeout=5)
    if s:
        tap(s); type_text(TAG); time.sleep(1.5)
        left = [x for x in texts() if TAG in x and "Search" not in x and x != TAG and not x.startswith("No hosts match")]  # x == TAG is the typed search text itself
        adb("shell", "input", "keyevent", "KEYCODE_BACK")
    else:
        # No saved hosts left at all: the list shows its empty state, which has no search field.
        left = [x for x in texts() if TAG in x and x != TAG and not x.startswith("No hosts match")]
    res["left_after_cleanup"] = left; log("left after cleanup:", left)
    shot(OUT, "06-after-cleanup.png")
    res["ok"] = {"snackbar": ok_msg or (snack_missed and ok_list), "list": ok_list, "link": ok_link, "cleanup": not left}
    rc = 0 if all(res["ok"].values()) else 1
except Exception as e:
    import traceback; traceback.print_exc(); log("ERROR", repr(e))
    try: shot(OUT, "99-error.png")
    except Exception: pass
    # an adb command that itself failed (ev.sh: "adb -s SERIAL ... -> rc") is the phone/adb, not the app
    rc = 2 if str(e).startswith("adb -s") else 1
    if rc == 2: print("INFRA adb failed: " + str(e)[:200])
finally:
    adb("shell", "rm", "-f", f"/sdcard/Download/{FNAME}", check=False)
    adb("shell", "am", "force-stop", PKG, check=False)
    a11y_after = adb("shell", "settings", "get", "secure", "enabled_accessibility_services", check=False).stdout.strip()
    res["a11y_unchanged"] = a11y_before == a11y_after
    json.dump(res, open(os.path.join(OUT, "result.json"), "w"), indent=1)
    print("RC", rc, json.dumps(res.get("ok")))
sys.exit(rc)
