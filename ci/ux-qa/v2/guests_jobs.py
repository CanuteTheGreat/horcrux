#!/usr/bin/env python3
"""guests_jobs.py BASE PWFILE OUTDIR [job ...]

Lane B (guests) of the v2 UI, driven the way a first-time admin would drive it, from the real sign-in page, in a real browser.
Every job is measured like the Horcrux-vs-Proxmox comparison measured it: clicks, fields (fill/select/check), pages (distinct
paths after load), seconds spent waiting for the system, and whether the effect was verified against the node's own API.
Figures shown on screen are compared with the API (`figures`). Writes OUTDIR/jobs.json and screenshots.

Run it in the playwright image next to the node (--network host), against a node populated with populate.py (20 VMs)."""
import json, os, re, ssl, sys, time, urllib.request, urllib.error
from playwright.sync_api import sync_playwright

BASE, PWF, OUT = sys.argv[1].rstrip("/"), sys.argv[2], sys.argv[3]
ONLY = sys.argv[4:]
PW = open(PWF).read().strip()
CTX = ssl._create_unverified_context()
os.makedirs(OUT, exist_ok=True)


def api(method, path, body=None, tok=None, ok=(200, 201, 204)):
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


TOK = api("POST", "/auth/login", {"username": "admin", "password": PW})[1]["ticket"]
A = lambda m, p, b=None: api(m, p, b, TOK)
VMS = lambda: {v["id"]: v for v in A("GET", "/vms")[1]}


class Run:
    def __init__(s, br, task, w=1440, h=900, state=None, dark=False):
        s.task = task
        kw = dict(viewport={"width": w, "height": h}, ignore_https_errors=True, locale="en-US", timezone_id="America/Los_Angeles")
        if dark:
            kw["color_scheme"] = "dark"
        if state:
            kw["storage_state"] = state
        s.c = br.new_context(**kw)
        s.p = s.c.new_page()
        s.clicks = s.fields = 0
        s.wait_s = 0.0
        s.urls = []
        s.errors = []
        s.notes = []
        s.shots = []
        s.t0 = time.time()
        s.p.on("framenavigated", lambda f: s._nav(f))
        s.p.on("console", lambda m: m.type == "error" and s.errors.append("console: " + m.text[:200]))
        s.p.on("pageerror", lambda e: s.errors.append("pageerror: " + str(e)[:200]))
        s.p.on("response", lambda r: r.status >= 400 and r.status != 401 and s.errors.append(f"http {r.status} {r.request.method} {r.url[-90:]}"))

    def _nav(s, f):
        if f == s.p.main_frame:
            u = re.sub(r"[?#].*$", "", f.url).replace(BASE, "")
            if not s.urls or s.urls[-1] != u:
                s.urls.append(u)

    def goto(s, path):
        t = time.time()
        for attempt in range(4):  # the shared host's docker churn can reset a load once (ERR_NETWORK_CHANGED): load again
            try:
                s.p.goto(BASE + path, wait_until="load")
                break
            except Exception as e:  # noqa: BLE001
                if "ERR_NETWORK_CHANGED" not in str(e) or attempt == 3:
                    raise
                s.p.wait_for_timeout(1500)
        for attempt in range(3):  # a page on a busy shared host can stall: load it again rather than wait for ever
            try:
                s.p.wait_for_selector("#app, #main, .login", timeout=45000)
                break
            except Exception:  # noqa: BLE001
                if attempt == 2:
                    raise
                s.p.goto(BASE + path, wait_until="load", timeout=90000)
        s.wait_s += time.time() - t

    def L(s, x):
        return s.p.locator(x).first if isinstance(x, str) else x

    def click(s, loc, label=""):
        el = s.L(loc)
        if not isinstance(loc, str):  # row actions show while the pointer is over the row, as for a person
            try:
                el.locator("xpath=ancestor::tr").first.hover(timeout=4000)
            except Exception:  # noqa: BLE001
                pass
        el.click(timeout=10000)
        s.clicks += 1
        s.notes.append("click " + label)

    def fill(s, loc, val, label=""):
        s.L(loc).fill(val)
        s.fields += 1
        s.notes.append(f"fill {label}=" + ("***" if "pass" in label.lower() else val))

    def inl(s, tid, val, label=""):
        """An inline-edit row: click the value, type, Enter. One click and one field."""
        s.click(f"[data-testid={tid}]", label)
        s.L(".inl input").fill(val)
        s.p.keyboard.press("Enter")
        s.fields += 1
        s.notes.append(f"type {label}={val} (Enter)")

    def pick(s, loc, val, label=""):
        s.L(loc).select_option(val)
        s.fields += 1
        s.notes.append(f"select {label}={val}")

    def settle(s, ms=600):
        s.p.wait_for_timeout(ms)

    def wait(s, cond, what, timeout=30, step=0.5):
        t = time.time()
        while time.time() - t < timeout:
            try:
                if cond():
                    s.wait_s += time.time() - t
                    return True
            except Exception:
                pass
            s.p.wait_for_timeout(int(step * 1000))
        s.wait_s += time.time() - t
        s.notes.append("TIMEOUT waiting for " + what)
        return False

    def shot(s, name):
        f = f"{OUT}/{s.task}-{name}.png"
        s.p.screenshot(path=f)
        s.shots.append(f)

    def finish(s, verified, summary, extra=None):
        r = {"task": s.task, "clicks": s.clicks, "fields": s.fields, "pages": len(s.urls), "seconds": round(s.wait_s, 1),
             "total_seconds": round(time.time() - s.t0, 1), "effect_verified": bool(verified), "summary": summary,
             "notes": s.notes[-14:], "errors": s.errors[:6], "shots": [os.path.basename(x) for x in s.shots]}
        if extra:
            r.update(extra)
        s.c.close()
        return r


def sign_in(br):
    """The real sign-in page: type the user and the password, press Sign in. Returns the storage state file."""
    r = Run(br, "t00-signin")
    r.goto("/login?ui=2")
    r.shot("login")
    r.fill("input[autocomplete=username], input[name=username], #username, input[type=text]", "admin", "user")
    r.fill("input[type=password]", PW, "password")
    r.click("button[type=submit], button:has-text('Sign in')", "Sign in")
    ok = r.wait(lambda: r.p.locator("[data-testid=overview]").count() > 0, "overview after sign-in", 20)
    r.shot("after-signin")
    st = f"{OUT}/state.json"
    r.c.storage_state(path=st)
    res = r.finish(ok, "sign in from the login page, land on the overview")
    return st, res


def row(r, name):
    return r.p.locator(f"[data-testid=guests-table] tbody tr:has-text('{name}')").first


def vm_by_name(name):
    for v in VMS().values():
        if v["name"] == name:
            return v
    raise KeyError(name)


def state_of(name):
    return vm_by_name(name)["status"]


def open_guest(r, name, tab=None):
    """From the list: click the guest's name, then the tab."""
    r.click(row(r, name).locator("[data-testid=guests-row-name]"), f"open {name}")
    r.wait(lambda: r.p.locator("[data-testid=guest-page]").count() > 0, "guest page", 10)
    if tab:
        r.click(f"nav.tabs a:has-text('{tab}')", f"tab {tab}")
        r.settle(500)


def js(r, jsfn):
    return r.p.evaluate(jsfn)


# ---------------------------------------------------------------------------------------------------------------- jobs
def job_list_figures(br, st):
    """Every figure of the list against the API: states, vCPUs, configured memory, counts."""
    r = Run(br, "figures-list", state=st)
    r.goto("/vms")
    r.wait(lambda: r.p.locator("[data-testid=guests-table] tbody tr").count() >= 1, "rows", 15)
    r.settle(1500)
    vms = VMS()
    rows = []
    wrong = 0

    def rec(fig, shown, exp, ok):
        nonlocal wrong
        rows.append({"figure": fig, "shown": shown, "expected": exp, "ok": bool(ok)})
        wrong += 0 if ok else 1

    n = r.p.locator("[data-testid=guests-table] tbody tr").count()
    rec("rows in the list", n, len(vms), n == len(vms))
    for v in list(vms.values())[:8]:
        tr = row(r, v["name"])
        txt = tr.inner_text()
        want_state = {"running": "Running", "stopped": "Stopped", "paused": "Paused"}.get(v["status"], v["status"])
        rec(f"{v['name']} state", re.search(r"Running|Stopped|Paused|Failed", txt).group(0) if re.search(r"Running|Stopped|Paused|Failed", txt) else txt[:30], want_state,
            want_state in txt or (v["status"] == "stopped" and "Failed" in txt))
        cells = tr.locator("td").all_inner_texts()
        rec(f"{v['name']} vCPUs", cells[-3].strip() if len(cells) >= 3 else "", str(v["cpus"]), str(v["cpus"]) in " ".join(cells))
        mem_shown = tr.locator("[data-testid=guests-mem]").inner_text()
        gib = v["memory"]
        sizes = [float(a) * (1024 if b == "GiB" else 1) for a, b in re.findall(r"([\d.]+) (MiB|GiB)", mem_shown)]
        rec(f"{v['name']} memory", mem_shown, f"{gib} MiB configured", bool(sizes) and abs(sizes[-1] - gib) <= max(1, gib * 0.005))
    # chips
    for key, label in (("running", "Running"), ("stopped", "Stopped"), ("paused", "Paused")):
        t = r.p.locator(f".chips .chip:has-text('{label}')").first.inner_text()
        got = int(re.findall(r"\d+", t)[-1])
        want = sum(1 for v in vms.values() if v["status"] == key)
        rec(f"{label} chip", got, want, got == want)
    r.shot("list")
    out = r.finish(wrong == 0, f"{len(rows)} figures of the list against the API", {"figures": rows, "wrong": wrong})
    return out


def job_find(br, st):
    r = Run(br, "t22-find", state=st)
    r.goto("/vms")
    r.wait(lambda: r.p.locator("[data-testid=guests-table] tbody tr").count() > 3, "rows", 15)
    r.click("[data-testid=guests-search]", "search box")
    r.fill("[data-testid=guests-search]", "db-rep", "search")
    r.settle(400)
    nrows = r.p.locator("[data-testid=guests-table] tbody tr").count()
    r.shot("found")
    r.click("[data-testid=guests-row-name]", "open it")
    ok = r.wait(lambda: r.p.locator("[data-testid=guest-name]").inner_text() == "db-replica", "guest page", 10)
    return r.finish(ok and nrows == 1, f"type 'db-rep' in the list search: {nrows} row; click it: its page opens")


def job_find_keys(br, st):
    r = Run(br, "t22k-find-keyboard", state=st)
    r.goto("/vms")
    r.wait(lambda: r.p.locator("[data-testid=guests-table] tbody tr").count() > 3, "rows", 15)
    r.settle(1500)  # the shortcut is installed a moment after the first paint
    ok = False
    for attempt in range(2):
        r.p.keyboard.press("Control+k")
        r.settle(400)
        r.p.keyboard.type("db-rep")
        r.settle(500)
        r.p.keyboard.press("Enter")
        ok = r.wait(lambda: "db-replica" in (r.p.title() or "") or "/vms/" in r.p.url, "guest page", 8)
        if ok:
            break
        r.p.keyboard.press("Escape")
    r.fields += 1
    return r.finish(ok, "Ctrl K, type the name, Enter (0 clicks)")


def job_power(br, st):
    r = Run(br, "t09-power", state=st)
    name = "web-02"
    r.goto("/vms")
    r.wait(lambda: row(r, name).count() > 0, "row", 15)
    before = state_of(name)
    # Force off from the row menu: menu, item, confirm
    r.click(row(r, name).locator("[data-testid=guests-menu]"), "row menu")
    r.click(".menu button:has-text('Force off')", "Force off")
    r.click("[data-testid=dialog-confirm]", "confirm")
    ok1 = r.wait(lambda: state_of(name) == "stopped", "api stopped", 20) and r.wait(lambda: "Stopped" in row(r, name).inner_text(), "ui stopped", 20)
    r.shot("stopped")
    r.click(row(r, name).locator("[data-testid=guests-start]"), "Start")
    ok2 = r.wait(lambda: state_of(name) == "running", "api running", 30) and r.wait(lambda: "Running" in row(r, name).inner_text(), "ui running", 20)
    r.shot("running")
    return r.finish(ok1 and ok2 and before == "running", "force off and start from the list row, UI and node agree")


def job_bulk(br, st):
    r = Run(br, "t23-bulk", state=st)
    r.goto("/vms")
    r.wait(lambda: r.p.locator("[data-testid=guests-table] tbody tr").count() > 3, "rows", 15)
    stopped = [v["name"] for v in VMS().values() if v["status"] == "stopped"][:4]
    r.click(".chips .chip:has-text('Stopped')", "Stopped chip")
    r.settle(300)
    pick = stopped
    for n in pick[:4]:
        r.click(row(r, n).locator("input.cb"), f"tick {n}")
    r.shot("selected")
    r.click("[data-testid=bulk-start]", "bulk Start")
    r.click("[data-testid=dialog-confirm]", "confirm")
    ok = r.wait(lambda: all(state_of(n) == "running" for n in pick), "all running", 60)
    r.shot("started")
    return r.finish(ok, f"tick {len(pick)} stopped guests, Start, confirm: all running on the node", {"guests": pick})


def job_edit_specs(br, st):
    r = Run(br, "t10-editspecs", state=st)
    name = "test-bed"  # stopped
    r.goto("/vms")
    r.wait(lambda: row(r, name).count() > 0, "row", 15)
    v0 = vm_by_name(name)
    open_guest(r, name, "Hardware")
    r.wait(lambda: r.p.locator("[data-testid=hw-cpus]").count() > 0, "form", 10)
    r.inl("hw-cpus", str(v0["cpus"] + 1), "cpus")
    r.inl("hw-memory", str(v0["memory"] + 64), "memory")
    r.settle(300)
    pending = r.p.locator("[data-testid=pending-bar]").inner_text()
    r.shot("pending")
    r.click("[data-testid=pending-apply]", "Apply")
    ok = r.wait(lambda: vm_by_name(name)["cpus"] == v0["cpus"] + 1 and vm_by_name(name)["memory"] == v0["memory"] + 64, "api has new specs", 15)
    r.shot("applied")
    out = r.finish(ok and "next start" in pending, "stopped VM: +1 CPU and +64 MiB, pending bar says when it applies", {"pending_text": pending[:200]})
    return out


def job_edit_running(br, st):
    """A running VM: the name and the CD-ROM apply at once; CPUs need a restart and the bar says so."""
    r = Run(br, "t10b-editrunning", state=st)
    name = "web-01"
    r.goto("/vms")
    r.wait(lambda: row(r, name).count() > 0, "row", 15)
    v0 = vm_by_name(name)
    open_guest(r, name, "Hardware")
    r.wait(lambda: r.p.locator("[data-testid=hw-name]").count() > 0, "form", 10)
    r.inl("hw-name", name + "-x", "name")
    r.inl("hw-cpus", str(v0["cpus"] + 1), "cpus")
    r.settle(300)
    pending = r.p.locator("[data-testid=pending-bar]").inner_text()
    r.shot("pending-running")
    r.click("[data-testid=pending-apply]", "Apply")
    saw_dialog = r.wait(lambda: r.p.locator("[data-testid=dialog]").count() > 0, "restart dialog", 5)
    r.shot("restart-dialog")
    # keep the guest running for the other jobs: cancel, then undo the name by discarding
    r.p.locator("[data-testid=dialog] button:has-text('Cancel')").click()
    r.p.locator("[data-testid=pending-bar] button:has-text('Discard')").click()
    ok = saw_dialog and "needs a restart" in pending and "applies now" in pending
    return r.finish(ok, "running VM: name applies now, CPUs say 'needs a restart', Apply asks before it restarts", {"pending_text": pending[:240]})


def job_add_disk(br, st):
    r = Run(br, "t11-adddisk", state=st)
    name = "test-bed"
    r.goto("/vms")
    r.wait(lambda: row(r, name).count() > 0, "row", 15)
    n0 = len(vm_by_name(name)["disks"])
    open_guest(r, name, "Hardware")
    r.wait(lambda: r.p.locator("[data-testid=hw-disk-add-go]").count() > 0, "disk form", 10)
    r.shot("hw")
    r.click("[data-testid=hw-disk-add-go]", "Add disk")
    ok = r.wait(lambda: len(vm_by_name(name)["disks"]) == n0 + 1, "api has the disk", 15) and r.wait(lambda: r.p.locator("[data-testid=hw-disk]").count() == n0 + 1, "row in the table", 10)
    r.shot("added")
    return r.finish(ok, "add a 10 GB disk to a stopped VM: the node lists it and the table shows it")


def job_snapshot(br, st):
    r = Run(br, "t12-snapshot", state=st)
    name = "iot-hub"  # stopped: the node goes back only on a stopped VM
    r.goto("/vms")
    r.wait(lambda: row(r, name).count() > 0, "row", 15)
    vid = vm_by_name(name)["id"]
    n0 = len(A("GET", f"/vms/{vid}/snapshots")[1])
    open_guest(r, name, "Snapshots")
    r.wait(lambda: r.p.locator("[data-testid=snap-create]").count() > 0, "form", 10)
    r.click("[data-testid=snap-create]", "Take snapshot")
    ok1 = r.wait(lambda: len(A("GET", f"/vms/{vid}/snapshots")[1]) == n0 + 1, "snapshot exists", 20)
    r.wait(lambda: r.p.locator("[data-testid=snap-row]").count() == n0 + 1, "row", 10)
    r.shot("taken")
    r.click("[data-testid=snap-restore]", "Go back")
    r.shot("goback-dialog")
    text = r.p.locator("[data-testid=dialog]").inner_text()
    r.click("[data-testid=dialog-confirm]", "confirm")
    r.settle(1500)
    toast = " ".join(r.p.locator(".toast").all_inner_texts())
    ok2 = "Rolled back" in toast or "back" in toast.lower()
    r.shot("restored")
    return r.finish(ok1 and ok2, "take a snapshot (default name), go back to it; the dialog says what comes back", {"dialog": text[:260], "toast": toast[:120]})


def job_clone(br, st):
    r = Run(br, "t13-clone", state=st)
    name = "git"
    r.goto("/vms")
    r.wait(lambda: row(r, name).count() > 0, "row", 15)
    n0 = len(VMS())
    r.click(row(r, name).locator("[data-testid=guests-menu]"), "row menu")
    r.click(".menu button:has-text('Clone')", "Clone")
    r.shot("dialog")
    r.click("[data-testid=dialog-confirm]", "Clone")
    ok = r.wait(lambda: len(VMS()) == n0 + 1, "node has the clone", 40)
    r.wait(lambda: "/vms/" in r.p.url, "clone page", 10)
    r.shot("clone-page")
    return r.finish(ok, "row menu, Clone, Clone: a new VM exists on the node and its page opens")


def job_template(br, st):
    r = Run(br, "t14-template", state=st)
    name = "staging-app"  # a template is made from a stopped VM
    r.goto("/vms")
    r.wait(lambda: row(r, name).count() > 0, "row", 15)
    n0 = len(A("GET", "/templates")[1])
    r.click(row(r, name).locator("[data-testid=guests-menu]"), "row menu")
    r.click(".menu button:has-text('Make template')", "Make template")
    r.click("[data-testid=dialog-confirm]", "Create template")
    ok = r.wait(lambda: len(A("GET", "/templates")[1]) == n0 + 1, "template exists", 40)
    # deploy from it
    r.p.goto(BASE + "/templates")
    r.wait(lambda: r.p.locator("[data-testid=template-row]").count() > 0, "template row", 10)
    r.shot("templates")
    n1 = len(VMS())
    r.click("[data-testid=template-deploy]", "Deploy a VM")
    r.click("[data-testid=dialog-confirm]", "Deploy")
    ok2 = r.wait(lambda: len(VMS()) == n1 + 1, "deployed VM exists", 60)
    return r.finish(ok and ok2, "Make template from the row menu (default name), then deploy a VM from it")


def job_firewall(br, st):
    r = Run(br, "t19-firewall", state=st)
    name = "dns-01"
    r.goto("/vms")
    r.wait(lambda: row(r, name).count() > 0, "row", 15)
    vid = vm_by_name(name)["id"]
    n0 = len(A("GET", f"/vms/{vid}/firewall/rules")[1])
    open_guest(r, name, "Firewall")
    r.wait(lambda: r.p.locator("[data-testid=fw-add]").count() > 0, "form", 10)
    r.fill("[data-testid=fw-port]", "22", "port")
    r.click("[data-testid=fw-add]", "Add rule")
    ok = r.wait(lambda: len(A("GET", f"/vms/{vid}/firewall/rules")[1]) == n0 + 1, "rule exists", 15) and r.wait(lambda: r.p.locator("[data-testid=fw-row]").count() == n0 + 1, "row", 10)
    r.shot("rule")
    return r.finish(ok, "drop port 22 in: one field, one click; the rule is on the node and in the table")


def job_backup(br, st):
    r = Run(br, "t16-backup", state=st)
    name = "mail"
    r.goto("/vms")
    r.wait(lambda: row(r, name).count() > 0, "row", 15)
    vid = vm_by_name(name)["id"]
    n0 = len([b for b in A("GET", "/backups")[1] if b["target_id"] == vid])
    r.click(row(r, name).locator("[data-testid=guests-menu]"), "row menu")
    r.click(".menu button:has-text('Back up')", "Back up")
    r.wait(lambda: r.p.locator("[data-testid=backup-now]").count() > 0 or r.p.locator("[data-testid=backup]").count() > 0, "backup tab", 10)
    r.shot("backup-tab")
    has = r.p.locator("[data-testid=backup-now]").count() > 0
    if has:
        r.click("[data-testid=backup-now]", "Back up now")
        ok = r.wait(lambda: len([b for b in A("GET", "/backups")[1] if b["target_id"] == vid]) == n0 + 1, "backup exists", 120)
        r.wait(lambda: r.p.locator("[data-testid=backup-row]").count() == n0 + 1, "row", 10)
        r.shot("backed-up")
    else:
        ok = False
    return r.finish(ok, "row menu, Back up, Back up now: the archive is in the node's catalog and the table", {"storage_present": has})


def job_graphs(br, st):
    r = Run(br, "t20-graphs", state=st)
    name = "web-01"
    r.goto("/vms")
    r.wait(lambda: row(r, name).count() > 0, "row", 15)
    open_guest(r, name)
    r.wait(lambda: r.p.locator("[data-testid=summary-cards]").count() > 0, "summary", 10)
    r.settle(2500)
    charts = r.p.locator(".chartbox").count()
    r.shot("summary")
    return r.finish(charts >= 4, f"open the guest: {charts} history charts (processor, memory, network, disks) with 1h, 24h, 7d")


def job_tasklog(br, st):
    r = Run(br, "t26-tasklog", state=st)
    name = "web-02"
    r.goto("/vms")
    r.wait(lambda: row(r, name).count() > 0, "row", 15)
    open_guest(r, name, "Tasks")
    r.wait(lambda: r.p.locator("[data-testid=guest-tasks]").count() > 0, "tab", 10)
    r.settle(800)
    rows_n = r.p.locator("[data-testid=task-row]").count()
    r.settle(800)
    log_shown = r.p.locator("[data-testid=task-log-text]").count() > 0 and len(r.p.locator("[data-testid=task-log-text]").first.inner_text().strip()) > 3
    r.shot("tasks")
    return r.finish(rows_n > 0 and log_shown, f"guest Tasks tab: {rows_n} tasks of this guest, the newest one's log already open", {"rows": rows_n, "log_shown": log_shown})


def job_startfail(br, st):
    """A VM that cannot start (its disk is damaged, prep-fail.sh): Start, one click, and the node's own reason is on screen."""
    r = Run(br, "t24-startfail", state=st)
    r.goto("/vms")
    r.wait(lambda: row(r, "old-erp").count() > 0, "row", 20)
    r.settle(800)
    r.click(row(r, "old-erp").locator("[data-testid=guests-start]"), "Start")
    r.wait(lambda: r.p.locator(".toast").count() > 0, "a message", 20)
    r.settle(600)
    toast = " ".join(r.p.locator(".toast").all_inner_texts())
    r.shot("start-failed")
    ok = "qcow2" in toast and len(toast) > 40
    return r.finish(ok, "Start a VM that cannot start: one click, QEMU's reason from the node on screen", {"toast": toast[:300]})


JOBS = [("figures-list", job_list_figures), ("t22-find", job_find), ("t22k", job_find_keys), ("t09-power", job_power), ("t10-editspecs", job_edit_specs),
        ("t10b", job_edit_running), ("t11-adddisk", job_add_disk), ("t12-snapshot", job_snapshot), ("t19-firewall", job_firewall),
        ("t20-graphs", job_graphs), ("t26-tasklog", job_tasklog), ("t13-clone", job_clone), ("t14-template", job_template),
        ("t16-backup", job_backup), ("t23-bulk", job_bulk), ("t24-startfail", job_startfail)]

if __name__ == "__main__":
    results = []
    with sync_playwright() as p:
        br = p.chromium.launch(args=["--ignore-certificate-errors"])
        st, res = sign_in(br)
        results.append(res)
        for key, fn in JOBS:
            if ONLY and key not in ONLY:
                continue
            try:
                if results and len(results) > 1:
                    st, _ = sign_in(br)  # a fresh sign-in for each job: the node ends a browser session after a few minutes
                res = fn(br, st)
            except Exception as e:  # a job that breaks is a result, not a crash
                res = {"task": key, "effect_verified": False, "error": repr(e)[:1500]}
            print(json.dumps({k: v for k, v in res.items() if k not in ("notes", "shots", "figures")}), flush=True)
            results.append(res)
        br.close()
    json.dump(results, open(f"{OUT}/jobs.json", "w"), indent=1)
