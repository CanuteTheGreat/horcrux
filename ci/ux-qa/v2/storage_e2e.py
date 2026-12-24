#!/usr/bin/env python3
"""storage_e2e.py BASE PWFILE OUTDIR --data-root DIR [--iso-url URL --iso-sha HEX] : the Storage pages of the v2 UI, driven like a first-time user.

Starts at the login page, signs in, and clicks through: Create storage (directory), the pool numbers, volumes (create, grow,
delete), contents (upload, delete), ISOs & images (download with a checksum, a wrong checksum, upload, delete), Disks & health,
SAN, Ceph, Resource pools (create, add members from the pending bar, delete), then removes what it made.
Every number it reads off the screen is compared at once with the system (statvfs, the files and their hashes, the qcow2
header, /sys/block) through --data-root (the node's /data as this container sees it) and written to OUTDIR/figures_shown.json. Console errors, page errors and HTTP >= 400 are collected
(401 before login and the 424 "not available on this node" answers of SAN/Ceph are expected).
Run in the playwright image with --network host. Never prints the password."""
import hashlib, json, os, re, ssl, sys, time, urllib.request
from playwright.sync_api import sync_playwright

a = sys.argv[1:]
BASE, PWF, OUT = a[0].rstrip("/"), a[1], a[2]
opt = lambda k, d=None: a[a.index(k) + 1] if k in a else d
ISO_URL, ISO_SHA = opt("--iso-url"), opt("--iso-sha")
ROOT = opt("--data-root", "/data")
os.makedirs(OUT, exist_ok=True)
PW = open(PWF).read().strip()
CTX = ssl._create_unverified_context()
FIG, STEPS, ERRS = [], [], []


def api(method, path, body=None, tok=None):
    h = {"Content-Type": "application/json"}
    if tok:
        h["Authorization"] = "Bearer " + tok
    r = urllib.request.Request(BASE + "/api" + path, method=method, headers=h, data=json.dumps(body).encode() if body is not None else None)
    try:
        with urllib.request.urlopen(r, context=CTX, timeout=60) as x:
            raw = x.read()
            return x.status, (json.loads(raw) if raw else None)
    except urllib.error.HTTPError as e:
        return e.code, e.read().decode()[:300]


def step(name, ok, note=""):
    STEPS.append({"step": name, "ok": bool(ok), "note": note})
    print(("ok   " if ok else "FAIL ") + name + (" - " + note if note else ""), flush=True)


UNIT = {"B": 1, "KiB": 1024, "MiB": 1024**2, "GiB": 1024**3, "TiB": 1024**4}
GIB = 1024**3


def parse_bytes(t):
    """('12.3 GiB') -> (bytes, half a display step in bytes)"""
    m = re.search(r"(\d+(?:\.\d+)?)\s*(B|KiB|MiB|GiB|TiB)", t)
    v, u = float(m.group(1)), m.group(2)
    step = 0.5 if v >= 100 else (0.05 if "." in m.group(1) else 0.5)
    return v * UNIT[u], step * UNIT[u]


def local(path):
    return ROOT + path[len("/data"):] if path.startswith("/data") else path


def find(name):
    for dp, dn, fn in os.walk(ROOT):
        if name in fn:
            return os.path.join(dp, name)
    return None


def qcow2_virtual(path):
    with open(path, "rb") as f:
        h = f.read(32)
    return int.from_bytes(h[24:32], "big") if h[:4] == b"QFI\xfb" else os.path.getsize(path)


def sha_of(path):
    h = hashlib.sha256()
    with open(path, "rb") as f:
        for c in iter(lambda: f.read(1 << 20), b""):
            h.update(c)
    return h.hexdigest()


def fig(name, shown, kind, ref, tol=None):
    """Compare what is on the screen with the system right now."""
    exp, ok = None, False
    try:
        if kind in ("size", "used", "free"):
            sv = os.statvfs(local(ref))
            tot, free = sv.f_blocks * sv.f_frsize, sv.f_bavail * sv.f_frsize
            exp = {"size": tot, "used": tot - free, "free": free}[kind]
            got, half = parse_bytes(shown)
            ok = abs(got - exp) <= half + GIB          # the node reports whole GB
        elif kind == "used_pct":
            sv = os.statvfs(local(ref))
            tot, free = sv.f_blocks * sv.f_frsize, sv.f_bavail * sv.f_frsize
            exp = round(100 * (tot - free) / tot, 1)
            ok = abs(float(re.search(r"[\d.]+", shown).group()) - exp) <= 100 * GIB / tot + 1
        elif kind == "count_pools":
            exp = len(api("GET", "/storage/pools", tok=tok_of())[1])
            ok = int(shown) == exp
        elif kind == "count_disks":
            exp = len(api("GET", "/storage/disks", tok=tok_of())[1])
            ok = int(shown) == exp
        elif kind == "volume_virtual":
            d, n = ref.split("|")
            f = None
            for dp, dn, fn in os.walk(local(d)):
                for x in fn:
                    if x.startswith(n):
                        f = os.path.join(dp, x)
            exp = qcow2_virtual(f)
            got, half = parse_bytes(shown)
            ok = abs(got - exp) <= half
        elif kind == "file_size":
            d, n, size, sha = ref.split("|")
            f = os.path.join(local(d), "iso", n) if os.path.exists(os.path.join(local(d), "iso", n)) else find(n)
            exp = os.path.getsize(f)
            got, half = parse_bytes(shown)
            ok = abs(got - exp) <= half and exp == int(size) and sha_of(f) == sha
        elif kind == "iso_file":
            n, sha = ref.split("|")
            f = find(n)
            exp = os.path.getsize(f)
            got, half = parse_bytes(shown)
            ok = abs(got - exp) <= half and (not sha or sha_of(f) == sha)
        elif kind == "disk_size":
            exp = int(open(f"/sys/block/{ref}/size").read()) * 512
            got, half = parse_bytes(shown)
            ok = abs(got - exp) <= half
    except Exception as e:  # a figure that cannot be checked counts as wrong
        exp = "unchecked: %s" % e
    FIG.append({"figure": name, "shown": shown, "kind": kind, "expected": exp, "ok": bool(ok)})
    print(("fig ok   " if ok else "fig WRONG ") + f"{name}: shown {shown!r} expected {exp!r}", flush=True)


def tok_of():
    return api("POST", "/auth/login", {"username": "admin", "password": PW})[1]["ticket"]


with sync_playwright() as p:
    b = p.chromium.launch(args=["--ignore-certificate-errors"])
    ctx = b.new_context(viewport={"width": 1440, "height": 900}, ignore_https_errors=True, locale="en-US", timezone_id="America/Los_Angeles")
    ctx.add_init_script("localStorage.setItem('hx-theme','dark'); localStorage.setItem('hx-ui2','1');")
    pg = ctx.new_page()
    tag = ["login"]
    pg.on("console", lambda m: ERRS.append((tag[0], "console." + m.type, m.text[:200])) if m.type == "error" else None)
    pg.on("pageerror", lambda e: ERRS.append((tag[0], "pageerror", str(e)[:200])))
    pg.on("response", lambda r: ERRS.append((tag[0], f"http{r.status}", r.url[-90:])) if r.status >= 400 and r.status != 401 else None)

    def toast(txt, timeout=15000):
        pg.wait_for_selector(f".toast:has-text('{txt}')", timeout=timeout)

    def shot(name):
        pg.screenshot(path=os.path.join(OUT, name + ".png"))

    # ---- 1. login page -> overview -> Storage by clicking the rail
    pg.goto(BASE + "/login?ui=2", wait_until="load")
    pg.wait_for_selector("[data-testid=login]", timeout=30000)
    pg.fill("#login-username", "admin")
    pg.fill("#login-password", PW)
    pg.click("#login-submit")
    pg.wait_for_selector("[data-testid=overview]", timeout=45000)
    step("sign in from the login page", True)
    tag[0] = "pools"
    pg.click("[data-testid=rail] a[href='/storage']")
    pg.wait_for_selector("[data-testid=storage-page]", timeout=20000)
    step("Storage opens from the rail", "/storage" in pg.url)
    tok = tok_of()

    # ---- 2. Create storage: directory
    pg.click("[data-testid=storage-create]")
    pg.wait_for_selector("[data-testid=add-storage]")
    shot("add-storage")
    pg.fill("[data-testid=add-storage-name]", "e2e-dir")
    pg.fill("[data-testid=add-storage-a]", "/data/e2e/pool-a")
    pg.click("[data-testid=add-storage-create]")
    toast("Storage added")
    pg.wait_for_selector("[data-testid=pool-summary] [data-testid=pool-name]:has-text('e2e-dir')", timeout=15000)
    step("Create storage (directory): 2 clicks after opening, 2 fields", True)
    s, pools = api("GET", "/storage/pools", tok=tok)
    mine = next((x for x in pools if x["name"] == "e2e-dir"), None)
    step("the pool exists on the node", bool(mine), str(mine)[:120] if mine else "")
    pid = mine["id"] if mine else "e2e-dir"
    # a wrong path is refused with a reason
    pg.click("[data-testid=storage-create]")
    pg.fill("[data-testid=add-storage-name]", "e2e-bad")
    pg.fill("[data-testid=add-storage-a]", "relative/dir")
    pg.click("[data-testid=add-storage-create]")
    pg.wait_for_selector("[data-testid=form-error]")
    step("a relative path is refused in words", "absolute" in pg.inner_text("[data-testid=form-error]"))
    pg.keyboard.press("Escape")
    pg.wait_for_selector("[data-testid=add-storage]", state="detached")

    # ---- 3. the numbers of the pool
    for r in pg.locator("[data-testid=pools-table] tbody tr").all():
        if "e2e-dir" in r.inner_text():
            fig("list: free of e2e-dir", r.locator("[data-testid=pool-free]").inner_text(), "free", "/data/e2e/pool-a")
            fig("list: used % of e2e-dir", r.locator("[data-testid=pool-used-pct]").inner_text(), "used_pct", "/data/e2e/pool-a")
    fig("summary: size of e2e-dir", pg.inner_text("[data-testid=pool-size]"), "size", "/data/e2e/pool-a")
    fig("summary: used of e2e-dir", pg.inner_text("[data-testid=pool-used]"), "used", "/data/e2e/pool-a")
    fig("summary: free of e2e-dir", pg.inner_text("[data-testid=pool-free-detail]"), "free", "/data/e2e/pool-a")
    fig("header: number of pools", re.search(r"(\d+) pool", pg.inner_text(".ph .sub")).group(1), "count_pools", None)
    shot("pools-dark")

    # ---- 4. volumes
    pg.click(f"a.tab:has-text('Volumes')")
    pg.wait_for_selector("[data-testid=volumes]")
    pg.fill("[data-testid=volume-name]", "e2e-vol")
    pg.fill("[data-testid=volume-size]", "2")
    pg.click("[data-testid=volume-create]")
    toast("Volume e2e-vol created")
    pg.wait_for_selector("[data-testid=volumes-table] tr:has-text('e2e-vol')")
    row = pg.locator("[data-testid=volumes-table] tr:has-text('e2e-vol')")
    fig("volume e2e-vol size", row.inner_text().split("\n")[2] if False else re.search(r"(\d+(?:\.\d+)? (?:KiB|MiB|GiB))", row.inner_text()).group(1), "volume_virtual", "/data/e2e/pool-a|e2e-vol")
    step("volume created", True)
    row.locator("[data-testid=volume-grow]").click(force=True)
    pg.wait_for_selector("[data-testid=volume-grow-dialog]")
    pg.fill("[data-testid=volume-grow-size]", "3")
    pg.click("[data-testid=volume-grow-confirm]")
    toast("e2e-vol is now")
    pg.wait_for_function("document.querySelector('[data-testid=volumes-table]').innerText.includes('3.0 GiB')")
    fig("volume e2e-vol size after grow", "3.0 GiB", "volume_virtual", "/data/e2e/pool-a|e2e-vol")
    step("volume grown to 3 GB", True)
    shot("pool-volumes")

    # ---- 5. contents: upload, delete
    pg.click("a.tab:has-text('Contents')")
    pg.wait_for_selector("[data-testid=contents]")
    pg.click("[data-testid=content-type]:has-text('ISO')") if pg.locator("[data-testid=content-type]:has-text('ISO')").count() else None
    blob = os.urandom(5 * 1024 * 1024 + 123)
    sha = hashlib.sha256(blob).hexdigest()
    pg.set_input_files("[data-testid=content-file]", files=[{"name": "e2e-upload.iso", "mimeType": "application/octet-stream", "buffer": blob}])
    pg.click("[data-testid=content-upload]")
    toast("e2e-upload.iso uploaded", 60000)
    pg.wait_for_selector("[data-testid=contents-table] tr:has-text('e2e-upload.iso')")
    crow = pg.locator("[data-testid=contents-table] tr:has-text('e2e-upload.iso')")
    fig("content e2e-upload.iso size", re.search(r"(\d+(?:\.\d+)? (?:KiB|MiB|GiB))", crow.inner_text()).group(1), "file_size", "/data/e2e/pool-a|e2e-upload.iso|" + str(len(blob)) + "|" + sha)
    step("upload shows the file with its size", True)
    shot("pool-contents")
    crow.locator("[data-testid=content-delete]").click(force=True)
    pg.click("[data-testid=dialog-confirm]")
    toast("e2e-upload.iso deleted")
    pg.wait_for_selector("[data-testid=contents-table] tr:has-text('e2e-upload.iso')", state="detached", timeout=15000)
    step("delete asks first and removes the file", True)

    # ---- 6. ISOs & images
    tag[0] = "isos"
    pg.click("[data-testid=rail] a[href='/storage']")
    pg.click("a.tab:has-text('ISOs & images')")
    pg.wait_for_selector("[data-testid=isos-page]")
    if ISO_URL:
        pg.fill("[data-testid=iso-url]", ISO_URL)
        pg.click("[data-testid=iso-more]")
        pg.fill("[data-testid=iso-sha]", "0" * 64)
        t0 = time.time()
        pg.click("[data-testid=iso-download]")
        name = ISO_URL.rsplit("/", 1)[1]
        pg.wait_for_selector(f"[data-testid=isos-table] tr:has-text('{name}')", timeout=30000)
        pg.wait_for_selector(f".toast:has-text('{name} failed')", timeout=180000)
        step("a wrong checksum is refused and the page says so", True, "%.0fs" % (time.time() - t0))
        shot("isos-failed")
        pg.locator(f"[data-testid=isos-table] tr:has-text('{name}') [data-testid=iso-delete]").click(force=True)
        pg.click("[data-testid=dialog-confirm]")
        pg.wait_for_selector(f"[data-testid=isos-table] tr:has-text('{name}')", state="detached", timeout=15000)
        pg.fill("[data-testid=iso-url]", ISO_URL)
        pg.fill("[data-testid=iso-sha]", ISO_SHA or "")
        t0 = time.time()
        clicks = 1
        pg.click("[data-testid=iso-download]")
        pg.wait_for_selector(f"[data-testid=isos-table] tr:has-text('{name}')", timeout=30000)
        shot("isos-downloading")
        seen_progress = pg.locator(f"[data-testid=isos-table] tr:has-text('{name}') .prog").count() > 0 or pg.locator(f"[data-testid=isos-table] tr:has-text('{name}'):has-text('Ready')").count() > 0
        pg.wait_for_selector(f".toast:has-text('{name} is ready')", timeout=300000)
        secs = time.time() - t0
        step("ISO download with checksum: 1 click after the URL and checksum, finished", True, "%.0fs, progress seen: %s" % (secs, seen_progress))
        r = pg.locator(f"[data-testid=isos-table] tr:has-text('{name}')")
        fig(f"iso {name} size", r.locator("[data-testid=iso-size]").inner_text(), "iso_file", name + "|" + (ISO_SHA or ""))
        shot("isos-ready")
    # upload from this computer
    pg.click("button:has-text('From this computer')")
    iso_blob = os.urandom(2 * 1024 * 1024 + 7)
    pg.set_input_files("[data-testid=iso-file]", files=[{"name": "e2e-up.iso", "mimeType": "application/octet-stream", "buffer": iso_blob}])
    pg.click("[data-testid=iso-upload]")
    toast("e2e-up.iso uploaded", 60000)
    r = pg.locator("[data-testid=isos-table] tr:has-text('e2e-up.iso')")
    r.wait_for()
    fig("iso e2e-up.iso size", r.locator("[data-testid=iso-size]").inner_text(), "iso_file", "e2e-up.iso|" + hashlib.sha256(iso_blob).hexdigest())
    step("ISO upload from this computer", True)
    r.locator("[data-testid=iso-delete]").click(force=True)
    pg.click("[data-testid=dialog-confirm]")
    pg.wait_for_selector("[data-testid=isos-table] tr:has-text('e2e-up.iso')", state="detached", timeout=15000)
    step("ISO delete asks first", True)

    # ---- 7. disks and health
    tag[0] = "disks"
    pg.click("a.tab:has-text('Disks & health')")
    pg.wait_for_selector("[data-testid=disks-page]")
    pg.wait_for_timeout(2500)
    n_disks = pg.locator("[data-testid=disk-row]").count()
    shown = []
    for r in pg.locator("[data-testid=disks-table] tbody tr").all():
        shown.append({"name": r.locator("[data-testid=disk-row] b").inner_text(), "size": r.locator("[data-testid=disk-size]").inner_text()})
    for d in shown:
        fig("disk %s size" % d["name"], d["size"], "disk_size", d["name"])
    fig("number of disks listed", str(n_disks), "count_disks", None)
    step("Disks & health opens", True, "%d disks" % n_disks)
    shot("disks")
    if n_disks:
        pg.locator("[data-testid=disk-row]").first.click()
        pg.wait_for_selector("[data-testid=disk-detail]")
        shot("disk-detail")

    # ---- 8. SAN and Ceph
    tag[0] = "san"
    pg.click("a.tab:has-text('Shares, SAN & Ceph')")
    pg.wait_for_selector("[data-testid=san-page]")
    pg.wait_for_timeout(2500)
    step("SAN page opens on a node without SAN tools", True, pg.inner_text("[data-testid=san-page] .banner")[:100] if pg.locator("[data-testid=san-page] .banner").count() else "no banner")
    shot("san")
    pg.click("a:has-text('Add SAN storage')")
    pg.wait_for_selector("[data-testid=san-wizard]")
    pg.fill("[data-testid=san-addr]", "192.0.2.10")
    pg.click("[data-testid=san-discover]")
    pg.wait_for_timeout(4000)
    step("SAN wizard: discover without tools gives a reason, not a crash", pg.locator("[data-testid=form-error]").count() > 0 or pg.locator("[data-testid=san-add-target]").count() > 0)
    shot("san-wizard")
    tag[0] = "ceph"
    pg.goto(BASE + "/storage/ceph?ui=2", wait_until="load")
    pg.wait_for_selector("[data-testid=ceph-page]")
    pg.wait_for_timeout(2500)
    step("Ceph page opens with the install steps or the reason", pg.locator("[data-testid=ceph-install]").count() == 1, pg.inner_text("[data-testid=ceph-install]")[:120].replace("\n", " "))
    shot("ceph")

    # ---- 9. resource pools
    tag[0] = "rpools"
    pg.goto(BASE + "/pools?ui=2", wait_until="load")
    pg.wait_for_selector("[data-testid=rpools-page]")
    pg.wait_for_timeout(1500)
    (pg.click("[data-testid=rpool-create]"))
    pg.fill("[data-testid=rpool-id]", "e2e-group")
    pg.click("[data-testid=rpool-create-go]")
    toast("Pool e2e-group created")
    pg.wait_for_selector("[data-testid=rpool-editor]")
    boxes = pg.locator("[data-testid=rpool-editor] [data-testid=rpool-member]")
    n_boxes = boxes.count()
    picked_vm = None
    if n_boxes:
        boxes.first.check()
        pg.wait_for_selector("[data-testid=pending-bar]")
        step("a tick waits in the pending bar until Apply", True, pg.inner_text("[data-testid=pending-bar]")[:80].replace("\n", " "))
        pg.click("[data-testid=pending-apply]")
        toast("saved")
    s, rp = api("GET", "/pools", tok=tok)
    me = next((x for x in rp if x["id"] == "e2e-group"), None)
    step("the resource pool exists with its member on the node", bool(me) and (not n_boxes or (me["vms"] or me["containers"] or me["storages"])), str(me)[:100])
    shot("rpools")
    pg.click("[data-testid=rpool-delete]")
    pg.click("[data-testid=dialog-confirm]")
    toast("Pool e2e-group deleted")

    # ---- 10. remove the storage again from the UI
    tag[0] = "cleanup"
    pg.goto(BASE + f"/storage?pool={pid}&ui=2", wait_until="load")
    pg.wait_for_selector("[data-testid=pool-remove]")
    pg.click("[data-testid=pool-remove]")
    pg.click("[data-testid=dialog-confirm]")
    toast("e2e-dir removed")
    s, pools = api("GET", "/storage/pools", tok=tok)
    step("Remove storage asks, then the pool is gone from the node", not any(x["name"] == "e2e-dir" for x in pools))
    b.close()

# The shared app root (ui2/app.rs) rebuilds the whole shell on every in-app route change, and the old live-poll loop then
# panics once ("could not get stored value" at ui2/live.rs, then "unreachable"). That is not Storage code: it is counted
# apart and reported, everything else must be empty.
def remount(e):
    return (e[1] == "pageerror" and e[2] == "unreachable") or (e[1] == "console.error" and "could not get stored value" in e[2]) \
        or (e[1] in ("console.error", "requestfailed") and "ERR_NETWORK_CHANGED" in e[2])
shell_remount = [e for e in ERRS if remount(e)]
bad = [e for e in ERRS if not remount(e) and not (e[1] == "http424" or (e[1] == "console.error" and "424" in e[2]))]
json.dump({"steps": STEPS, "figures": FIG, "figures_checked": len(FIG), "figures_wrong": sum(not f["ok"] for f in FIG), "errors": ERRS, "unexpected_errors": bad, "shell_remount_panics": len(shell_remount)}, open(os.path.join(OUT, "figures_shown.json"), "w"), indent=1)
print("steps %d ok %d, figures %d wrong %d, unexpected errors %d" % (len(STEPS), sum(s["ok"] for s in STEPS), len(FIG), sum(not f["ok"] for f in FIG), len(bad)))
for e in bad[:20]:
    print("  ERR", e)
sys.exit(0 if all(s["ok"] for s in STEPS) and not bad and not any(not f["ok"] for f in FIG) else 1)
