#!/usr/bin/env python3
"""c_e2e.py BASE PWFILE OUTDIR [TRUTH.json]: lane C click-through in a real browser, starting at the login page.

Runs in the playwright image on the build host (--network host). Writes OUTDIR/c_e2e.json {"steps":[{"id","ok","note"}], "figures":[{"figure","shown","expected","ok"}], "errors":[...]}
and screenshots OUTDIR/shots/<page>-<size>-<theme>.png.
Real node = no container runtime, so the container list/detail/runtime pages are also driven with the browser's network answers replaced
(page.route / route_web_socket) by the API's documented shapes; those steps are named "mock:" and never count towards figures."""
import json, os, re, ssl, sys, time, urllib.request, urllib.error
from playwright.sync_api import sync_playwright

BASE, PWF, OUT = sys.argv[1:4]
PW = open(PWF).read().strip()
os.makedirs(OUT + "/shots", exist_ok=True)
CTX = ssl._create_unverified_context()
steps, figures, errors = [], [], []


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


def go(pg, url, **kw):
    """goto with a retry: Chromium aborts a load with ERR_NETWORK_CHANGED when the shared host's docker veths come and go."""
    for i in range(5):
        try:
            return pg.goto(url, **kw)
        except Exception as e:
            if "ERR_NETWORK_CHANGED" in str(e) or "ERR_CONNECTION" in str(e):
                time.sleep(2)
                continue
            raise
    return pg.goto(url, **kw)


def step(id, ok, note=""):
    steps.append({"id": id, "ok": bool(ok), "note": str(note)[:300]})
    print(("PASS " if ok else "FAIL ") + id + ("  " + str(note)[:200] if note and not ok else ""), flush=True)


def fig(name, shown, expected, ok):
    figures.append({"figure": name, "shown": str(shown), "expected": str(expected), "ok": bool(ok)})
    print(("fig ok   " if ok else "fig WRONG ") + f"{name}: shown={shown} expected={expected}", flush=True)


status, v = api("POST", "/auth/login", {"username": "admin", "password": PW})
TOK = v["ticket"]


def _session_cookie():
    """the session_id cookie a real sign-in sets: the noVNC iframe is a plain page load and needs it (a token in localStorage is not sent)"""
    r = urllib.request.Request(BASE + "/api/auth/login", method="POST", headers={"Content-Type": "application/json"}, data=json.dumps({"username": "admin", "password": PW}).encode())
    with urllib.request.urlopen(r, context=CTX, timeout=60) as x:
        for h in x.headers.get_all("Set-Cookie") or []:
            if h.startswith("session_id="):
                return h.split(";")[0].split("=", 1)[1]
    return None


SESSION = _session_cookie()
vms = api("GET", "/vms", tok=TOK)[1]
by_state = {}
for g in vms:
    by_state.setdefault(g["status"], []).append(g)
running = by_state.get("running", [None])[0]
stopped = by_state.get("stopped", [None])[0]
print("guests:", {k: len(x) for k, x in by_state.items()}, flush=True)

SIZES = {"desktop": (1440, 900), "phone": (390, 844)}


def newctx(b, size="desktop", theme="dark", token=True):
    w, h = SIZES[size]
    ctx = b.new_context(viewport={"width": w, "height": h}, ignore_https_errors=True, is_mobile=size == "phone", has_touch=size == "phone",
                        device_scale_factor=2 if size == "phone" else 1, locale="en-US", timezone_id="America/Los_Angeles")
    init = f"localStorage.setItem('hx-theme','{theme}');localStorage.setItem('hx-ui2','1');"
    if token:
        init += f"localStorage.setItem('horcrux_auth_token', {json.dumps(TOK)});"
    ctx.add_init_script(init)
    if token and SESSION:
        ctx.add_cookies([{"name": "session_id", "value": SESSION, "url": BASE}])
    return ctx


def watch(pg, tag):
    pg.on("pageerror", lambda e: errors.append((tag, "pageerror", str(e)[:200])))
    pg.on("console", lambda m: errors.append((tag, "console", m.text[:200])) if m.type == "error" else None)


def shot(pg, name, size, theme):
    pg.screenshot(path=f"{OUT}/shots/{name}-{size}-{theme}.png")


def three(b, name, path, ready, route=None, after=None):
    """The page in dark, light and phone (dark). `route(ctx)` installs mocks, `after(pg)` acts before the shot."""
    for size, theme in (("desktop", "dark"), ("desktop", "light"), ("phone", "dark")):
        ctx = newctx(b, size, theme)
        if route:
            route(ctx)
        pg = ctx.new_page()
        watch(pg, f"{name}-{size}-{theme}")
        go(pg, BASE + path + ("&" if "?" in path else "?") + "ui=2", wait_until="load")
        ok = False
        for attempt in range(3):
            try:
                pg.wait_for_selector(ready, timeout=60000)
                ok = True
                break
            except Exception as e:
                if attempt == 2:
                    step(f"shot {name} {size} {theme}", False, f"{ready} not found: {str(e)[:100]}")
                else:
                    pg.reload(wait_until="load")  # the load was cut by the host's network churn (ERR_NETWORK_CHANGED): load again
        pg.wait_for_timeout(1500)
        if after:
            after(pg)
        overflow = pg.evaluate("document.documentElement.scrollWidth - document.documentElement.clientWidth")
        if ok:
            step(f"shot {name} {size} {theme}: no sideways scroll", overflow <= 1, f"overflow {overflow}px")
        shot(pg, name, size, theme)
        ctx.close()


from console_mocks import CT, RUNTIMES, MOCKS, install_mocks
mock_ctx_routes = install_mocks

with sync_playwright() as p:
    b = p.chromium.launch(args=["--ignore-certificate-errors"])

    # ---------------------------------------------------------------- 1. the login page, then the overview
    ctx = newctx(b, "desktop", "dark", token=False)
    pg = ctx.new_page()
    watch(pg, "login")
    go(pg, BASE + "/?ui=2", wait_until="load")
    pg.wait_for_selector("[data-testid=login]", timeout=90000)
    step("login page shows", True)
    shot(pg, "login", "desktop", "dark")
    pg.fill("#login-username", "admin")
    pg.fill("#login-password", PW)
    pg.click("#login-submit")
    try:
        pg.wait_for_selector("[data-testid=overview]", timeout=45000)
        step("sign in lands on the overview", True)
    except Exception as e:
        step("sign in lands on the overview", False, e)
    tok_page = pg.evaluate("localStorage.getItem('horcrux_auth_token')")

    # ---------------------------------------------------------------- 2. VM console: from the overview by clicking
    if running:
        pg.wait_for_selector("[data-testid=tree-guest]", timeout=90000)
        pg.locator("[data-testid=tree-guest]", has_text=running["name"]).first.click()
        pg.wait_for_timeout(1500)
        link = pg.locator("a[href^='/vms/'][href$='/console']:visible").first
        if link.count():
            step("the VM page links to its console", True, link.get_attribute("href"))
            # the VM page on this build is still the classic one (lane B is not on main yet): its router would draw the classic console,
            # so follow the link as a full page load, which is what the v2 links do for a bare route
            go(pg, BASE + link.get_attribute("href") + "?ui=2", wait_until="load")
        else:
            step("the VM page links to its console", False, "no /console link on " + pg.url + " (lane B page not on this build); going by address")
            go(pg, BASE + f"/vms/{running['id']}/console?ui=2", wait_until="load")
        try:
            pg.wait_for_selector("[data-testid=console-toolbar]", timeout=90000)
            step("console opens full screen with a toolbar", True)
        except Exception as e:
            step("console opens full screen with a toolbar", False, e)
        pg.wait_for_timeout(2500)
        tb = pg.locator("[data-testid=console-toolbar]")
        step("toolbar names the VM", running["name"] in tb.inner_text(), tb.inner_text()[:80])
        step("toolbar shows state Running", "unning" in pg.locator("[data-testid=console-state]").inner_text())
        nm = pg.locator("[data-testid=console-name]").inner_text().strip()
        fig("running console: VM name", nm, running["name"], nm == running["name"])
        fig("console state chip", pg.locator("[data-testid=console-state]").inner_text().strip(), running["status"], "unning" in pg.locator("[data-testid=console-state]").inner_text())
        for tid in ("console-back", "console-power", "console-sendkeys", "console-fullscreen", "console-more"):
            step(f"toolbar has {tid}", pg.locator(f"[data-testid={tid}]").count() == 1)
        # nothing on top of the guest screen: the element at the middle of the screen is the frame
        frame = pg.locator("[data-testid=console-frame]")
        if frame.count():
            bb = frame.bounding_box()
            top = pg.evaluate("([x,y]) => { const e = document.elementFromPoint(x,y); return e ? (e.getAttribute('data-testid') || e.tagName) : null }", [bb["x"] + bb["width"] / 2, bb["y"] + bb["height"] / 2])
            step("nothing overlays the guest screen", top == "console-frame", top)
            tb_bb = tb.bounding_box()
            step("the screen starts below the toolbar", bb["y"] >= tb_bb["y"] + tb_bb["height"] - 1, f"screen y={bb['y']} toolbar bottom={tb_bb['y'] + tb_bb['height']}")
            step("the screen fills the page width", bb["width"] >= 1400, bb["width"])
        else:
            step("console frame present", False, pg.locator("[data-testid=console]").inner_text()[:200])
        shot(pg, "console", "desktop", "dark")
        # Power menu
        pg.click("[data-testid=console-power]")
        pg.wait_for_timeout(300)
        menu = pg.locator(".menu").inner_text() if pg.locator(".menu").count() else ""
        step("power menu offers shut down, restart, power off", all(x in menu for x in ("Shut down", "Restart", "Power off")), menu[:120])
        pg.keyboard.press("Escape")
        pg.click("[data-testid=console-sendkeys]")
        pg.wait_for_timeout(300)
        menu = pg.locator(".menu").inner_text() if pg.locator(".menu").count() else ""
        step("send keys offers Ctrl+Alt+Del", "Ctrl" in menu, menu[:80])
        pg.keyboard.press("Escape")
        pg.click("[data-testid=console-more]")
        pg.wait_for_timeout(300)
        menu = pg.locator(".menu").inner_text() if pg.locator(".menu").count() else ""
        step("more menu has connection details and console type", "details" in menu.lower() and ("VNC" in menu or "SPICE" in menu), menu[:200])
        pg.locator(".menu button, .menu a, .menu [role=menuitem]", has_text=re.compile("details", re.I)).first.click()
        pg.wait_for_timeout(500)
        det = pg.locator("[data-testid=console-details]")
        step("connection details open as a strip", det.count() == 1)
        if det.count() and frame.count():
            d_bb = det.bounding_box()
            f_bb = frame.bounding_box()
            step("details push the screen down, never cover it", f_bb["y"] >= d_bb["y"] + d_bb["height"] - 1, f"details bottom={d_bb['y'] + d_bb['height']} screen y={f_bb['y']}")
        shot(pg, "console-details", "desktop", "dark")
        # the console the API reports
        s, cinfo = api("GET", f"/vms/{running['id']}", tok=TOK)
        step("API still reports the VM running after the console opened", s == 200 and cinfo.get("status") == "running", cinfo.get("status") if isinstance(cinfo, dict) else cinfo)
    ctx.close()

    # console in light and phone
    if running:
        three(b, "console", f"/vms/{running['id']}/console", "[data-testid=console-toolbar]")
    if stopped:
        three(b, "console-stopped", f"/vms/{stopped['id']}/console", "[data-testid=console-stopped]")
        ctx = newctx(b)
        pg = ctx.new_page()
        watch(pg, "stopped console")
        go(pg, BASE + f"/vms/{stopped['id']}/console?ui=2", wait_until="load")
        pg.wait_for_selector("[data-testid=console-stopped]", timeout=90000)
        step("stopped VM: console says it is stopped and offers Start", "Start" in pg.locator("[data-testid=console-stopped]").inner_text())
        chip = pg.locator("[data-testid=console-state]").inner_text().strip()
        fig("stopped console: state chip", chip, stopped["status"], chip.lower() == stopped["status"])
        nm = pg.locator("[data-testid=console-name]").inner_text().strip()
        fig("stopped console: VM name", nm, stopped["name"], nm == stopped["name"])
        step("stopped VM: display settings form is there", pg.locator("[data-testid=display-settings]").count() >= 1)
        ctx.close()
    ctx = newctx(b)
    pg = ctx.new_page()
    watch(pg, "missing console")
    go(pg, BASE + "/vms/does-not-exist/console?ui=2", wait_until="load")
    try:
        pg.wait_for_selector("[data-testid=console-missing]", timeout=90000, state="attached")
        step("a VM that does not exist: plain message, no endless connecting", True)
    except Exception as e:
        step("a VM that does not exist: plain message, no endless connecting", False, pg.locator("body").inner_text()[:200])
    step("title of the console page", "Console" in pg.title() or "Horcrux" in pg.title(), pg.title())
    ctx.close()

    # ---------------------------------------------------------------- 3. create a VM (real node)
    mem0 = api("GET", "/nodes/memory", tok=TOK)[1]
    ctx = newctx(b)
    pg = ctx.new_page()
    watch(pg, "create-vm")
    go(pg, BASE + "/vms/create?ui=2", wait_until="load")
    pg.wait_for_selector("[data-testid=cv-name]", timeout=90000)
    pg.wait_for_timeout(2000)
    step("create VM page opens", True)
    shot(pg, "create-vm", "desktop", "dark")
    # figures: node impact panel against the API
    txt = pg.locator("[data-testid=cv-summary]").inner_text()
    print(txt.replace("\n", " | ")[:400])
    ram_total = mem0.get("ram_total_mb")
    committed = mem0.get("guests_committed_mb")
    running_n = mem0.get("guests_running")
    step("summary panel mentions the node memory", bool(re.search(r"\d", txt)), txt[:160])
    flat = re.sub(r"\s+", " ", txt)
    mm = re.search(r"Memory promised ([\d.]+) GiB → ([\d.]+) GiB of ([\d.]+) GiB", flat)
    ss = re.search(r"VM storage free (\d+) GiB → (\d+) GiB", flat)
    rg = re.search(r"Running guests (\d+) → (\d+)", flat)
    mem1 = api("GET", "/nodes/memory", tok=TOK)[1]
    hostopt = api("GET", "/vms/host-options", tok=TOK)[1]
    run_n = len([g for g in api("GET", "/vms", tok=TOK)[1] if g["status"] == "running"])
    meminfo = {l.split(":")[0]: int(l.split(":")[1].split()[0]) for l in open("/proc/meminfo")}
    if mm:
        before, after, total = map(float, mm.groups())
        gib = lambda mb: mb / 1024
        fig("create page: node memory total (GiB) vs /proc/meminfo", total, round(meminfo["MemTotal"] / 1048576, 1), abs(total - meminfo["MemTotal"] / 1048576) <= 0.06)
        fig("create page: node memory total (GiB) vs the API", total, round(gib(mem1["ram_total_mb"]), 1), abs(total - gib(mem1["ram_total_mb"])) <= 0.06)
        lo, hi = sorted((gib(mem0["guests_committed_mb"]), gib(mem1["guests_committed_mb"])))
        fig("create page: memory promised before (GiB) vs the API", before, f"{lo:.2f}..{hi:.2f}", lo - 0.06 <= before <= hi + 0.06)
        fig("create page: memory promised after = before + 4.0 GiB (the default size)", after, round(before + 4.0, 1), abs(after - (before + 4.0)) <= 0.11)
    else:
        step("summary memory line is readable", False, flat[:200])
    if ss:
        sb, sa = map(int, ss.groups())
        st = os.statvfs(os.path.dirname(PWF) + "/../data-c")
        sys_gb = st.f_bavail * st.f_frsize / 2**30
        fig("create page: VM storage free (GiB) vs the API", sb, hostopt["host"]["default_disk_available_gb"], abs(sb - hostopt["host"]["default_disk_available_gb"]) <= 1)
        fig("create page: VM storage free (GiB) vs statvfs of the node's data dir", sb, f"{sys_gb:.1f}", abs(sb - sys_gb) <= 1.5)
        fig("create page: storage after = before - 32 GiB disk", sa, sb - 32, sa == sb - 32)
    else:
        step("summary storage line is readable", False, flat[:200])
    if rg:
        rb, ra = map(int, rg.groups())
        fig("create page: running guests before vs the API", rb, run_n, rb == run_n)
        fig("create page: running guests after = before + 1", ra, rb + 1, ra == rb + 1)
    else:
        step("summary running-guests line is readable", False, flat[:200])
    pg.fill("[data-testid=cv-name]", "c-e2e-linux")
    pg.fill("[data-testid=cv-cpus-num]", "2")
    pg.fill("[data-testid=cv-memory-num]", "0.5")
    pg.fill("[data-testid=cv-disk-num]", "4")
    pg.wait_for_timeout(500)
    sumtxt = pg.locator("[data-testid=cv-summary]").inner_text()
    step("summary says what it will use: 2 cores, 512 MB", "2 cores" in sumtxt and ("512" in sumtxt or "0.5" in sumtxt), sumtxt[:200])
    # memory before -> after, shown vs API
    nums = [int(x.replace(",", "")) for x in re.findall(r"(\d[\d,]*)\s*MB", sumtxt)]
    m = re.search(r"(\d[\d,.]*)\s*(MB|GB|GiB|MiB)[^\n]*?(\d[\d,.]*)\s*(MB|GB|GiB|MiB)", sumtxt)
    pg.click("[data-testid=cv-create]")
    try:
        pg.wait_for_url(re.compile(r".*/vms/[^/]+(/console)?(\?.*)?$"), timeout=60000)
        step("Create goes to the new VM", True, pg.url)
    except Exception as e:
        step("Create goes to the new VM", False, pg.locator("[data-testid=cv-error], .formerr").first.inner_text() if pg.locator(".formerr").count() else pg.url)
    time.sleep(1)
    vm_list = api("GET", "/vms", tok=TOK)[1]
    made = next((g for g in vm_list if g["name"] == "c-e2e-linux"), None)
    step("the API has the new VM", made is not None)
    if made:
        s, full = api("GET", f"/vms/{made['id']}", tok=TOK)
        fig("created VM cores (typed 2)", full.get("cpus"), 2, full.get("cpus") == 2)
        fig("created VM memory MB (typed 0.5 GB)", full.get("memory"), 512, full.get("memory") == 512)
        fig("created VM disk GB (typed 4)", full.get("disk_size"), 4, full.get("disk_size") == 4)
        t06 = full
    ctx.close()

    # Windows 11 preset
    ctx = newctx(b)
    pg = ctx.new_page()
    watch(pg, "create-win")
    go(pg, BASE + "/vms/create?ui=2", wait_until="load")
    pg.wait_for_selector("[data-testid=cv-name]", timeout=90000)
    pg.wait_for_timeout(1500)
    pg.fill("[data-testid=cv-name]", "c-e2e-win11")
    pg.click("[data-testid=cv-os-windows]")
    pg.wait_for_timeout(800)
    wtxt = pg.locator("[data-testid=cv-summary]").inner_text()
    print(wtxt.replace("\n", " | ")[:400])
    shot(pg, "create-vm-windows", "desktop", "dark")
    step("Windows 11 tile: summary names UEFI, TPM", "UEFI" in wtxt and "TPM" in wtxt, wtxt[:300])
    if pg.locator("[data-testid=cv-verdict]").count():
        print("verdict:", pg.locator("[data-testid=cv-verdict]").inner_text()[:200])
    pg.click("[data-testid=cv-create]")
    try:
        pg.wait_for_url(re.compile(r".*/vms/[^/]+(/console)?(\?.*)?$"), timeout=60000)
        step("Windows VM created", True, pg.url)
    except Exception:
        step("Windows VM created", False, pg.locator(".formerr").first.inner_text() if pg.locator(".formerr").count() else pg.url)
    time.sleep(1)
    w = next((g for g in api("GET", "/vms", tok=TOK)[1] if g["name"] == "c-e2e-win11"), None)
    if w:
        s, full = api("GET", f"/vms/{w['id']}", tok=TOK)
        hw = full.get("hardware", {})
        print("windows hardware:", json.dumps({k: hw.get(k) for k in ("machine", "firmware", "tpm", "secure_boot")}), "disk bus:", [d.get("bus") for d in hw.get("disks", [])][:2])
        fig("Windows VM cores (summary said 2)", full.get("cpus"), 2, full.get("cpus") == 2)
        fig("Windows VM memory MB (summary said 4.0 GiB)", full.get("memory"), 4096, full.get("memory") == 4096)
        fig("Windows VM disk GB (summary said 64 GB)", full.get("disk_size"), 64, full.get("disk_size") == 64)
        step("Windows VM is Q35 + UEFI + TPM from the one tile", str(hw.get("machine")).lower().startswith("q35") and str(hw.get("firmware")).lower() == "ovmf" and bool(hw.get("tpm")), json.dumps({k: hw.get(k) for k in ("machine", "firmware", "tpm")}))
    ctx.close()

    three(b, "create-vm", "/vms/create", "[data-testid=cv-name]")
    three(b, "create-gaming", "/vms/gaming/new", "[data-testid=gaming-wizard]")

    ctx = newctx(b)
    pg = ctx.new_page()
    watch(pg, "gaming")
    go(pg, BASE + "/vms/gaming/new?ui=2", wait_until="load")
    pg.wait_for_selector("[data-testid=gaming-wizard]", timeout=90000)
    pg.wait_for_timeout(2500)
    step("gaming page shows the five steps", all(x in pg.locator("[data-testid=gaming-wizard]").inner_text() for x in ("GPU", "Size", "Installation media", "Windows", "Games")))
    pg.click("[data-testid=gaming-create]")
    pg.wait_for_timeout(500)
    err = pg.locator("[data-testid=gaming-error]").inner_text() if pg.locator("[data-testid=gaming-error]").count() else ""
    step("gaming: Create without media/account says what is missing", "Still needed" in err, err[:150])
    ctx.close()

    # ---------------------------------------------------------------- 4. containers: the real node (no runtime), then mocked
    ctx = newctx(b)
    pg = ctx.new_page()
    watch(pg, "containers-real")
    go(pg, BASE + "/containers?ui=2", wait_until="load")
    pg.wait_for_timeout(4000)
    body = pg.locator("main, .page").first.inner_text()
    step("containers list on a node without a runtime says so plainly", "HTTP" not in body and ("No containers" in body or "not available" in body or "runtime" in body.lower()), body[:200])
    shot(pg, "containers-noruntime", "desktop", "dark")
    go(pg, BASE + "/containers/create?ui=2", wait_until="load")
    pg.wait_for_timeout(3000)
    cbody = pg.locator(".page").first.inner_text()
    step("create container without a runtime: explains and offers Check again", "No container runtime" in cbody or "Create a container" in cbody, cbody[:200])
    shot(pg, "create-container-noruntime", "desktop", "dark")
    ctx.close()

    def mocked(name, path, ready, after=None, steps_fn=None):
        three(b, name, path, ready, route=install_mocks, after=after)

    mocked("containers", "/containers", "[data-testid=containers-table]")
    mocked("container-detail", "/containers/ct-web", "[data-testid=container-page], .page")
    mocked("container-logs", "/containers/ct-web/logs", "[data-testid=terminal], [data-testid=log-lines]")
    mocked("container-terminal", "/containers/ct-web/exec", "[data-testid=terminal]")
    mocked("container-console", "/containers/ct-old/console", "[data-testid=console], .contop")
    mocked("images", "/containers/images", "[data-testid=images-table]")
    mocked("volumes", "/containers/volumes", "[data-testid=volumes-table]")
    mocked("networks", "/containers/networks", "[data-testid=networks-table]")
    mocked("stacks", "/containers/stacks", "[data-testid=stacks-table]")
    mocked("events", "/containers/events", "[data-testid=events-table], [data-testid=runtime-page]")
    mocked("create-container", "/containers/create", "[data-testid=ct-name]")

    # click-through on the mocked list: filter chips, search, bulk, row -> detail -> tabs
    ctx = newctx(b)
    install_mocks(ctx)
    pg = ctx.new_page()
    watch(pg, "containers-click")
    go(pg, BASE + "/containers?ui=2", wait_until="load")
    pg.wait_for_selector("[data-testid=containers-table]", timeout=90000)
    rows = pg.locator("[data-testid=containers-table] tbody tr").count()
    fig("mock: container rows", rows, len(CT), rows == len(CT))
    pg.locator("[data-testid=containers-page] .chip:has-text('Stopped')").first.click()
    pg.wait_for_timeout(500)
    rows = pg.locator("[data-testid=containers-table] tbody tr").count()
    step("mock: Stopped chip filters to 1 row", rows == 1, rows)
    go(pg, BASE + "/containers?state=running&ui=2", wait_until="load")
    pg.wait_for_selector("[data-testid=containers-table]", timeout=90000)
    rows = pg.locator("[data-testid=containers-table] tbody tr").count()
    step("mock: ?state=running opens filtered (2 rows)", rows == 2, rows)
    pg.locator("[data-testid=containers-table] tbody tr a", has_text="web-proxy").first.click()
    pg.wait_for_url(re.compile(r".*/containers/ct-web.*"), timeout=15000)
    pg.wait_for_timeout(1500)
    step("mock: row opens the container page", "web-proxy" in pg.locator(".page").first.inner_text())
    for tab, tid in (("Logs", "[data-testid=log-lines]"), ("Terminal", "[data-testid=terminal]")):
        pg.locator(f"a:has-text('{tab}'), button:has-text('{tab}')").first.click()
        pg.wait_for_timeout(1500)
        step(f"mock: {tab} tab opens", pg.locator(tid).count() >= 1 or tab in pg.url, pg.url)
    ctx.close()

    b.close()

json.dump({"steps": steps, "figures": figures, "errors": errors}, open(OUT + "/c_e2e.json", "w"), indent=1)
bad = [s for s in steps if not s["ok"]]
badf = [f for f in figures if not f["ok"]]
print(f"\nsteps {len(steps)} failed {len(bad)}; figures {len(figures)} wrong {len(badf)}; browser errors {len(errors)}")
for s in bad:
    print("  FAILED:", s["id"], "-", s["note"])
for e in errors[:20]:
    print("  ERR:", e)
