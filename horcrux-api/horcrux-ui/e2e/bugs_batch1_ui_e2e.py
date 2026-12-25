#!/usr/bin/env python3
"""Everyday-use bugs found by using Horcrux next to Proxmox (real Chromium, real horcrux-api).

  * Times: Tasks, Snapshots and Users show the browser's time zone and clock style, name the zone,
    and keep the UTC value in the tooltip (never a bare UTC clock time).
  * Migrate: a node with no other cluster member offers no Migrate button (the Migration page
    says why once); with a second online node the buttons are there.
  * Packages: no Remove button on every row; Remove is in a row menu behind a confirm, and not
    offered at all for the C library, init, kernel or Horcrux itself (the API refuses it too).
  * A failed VM start: the reason is next to that VM (not only at the top of a long list) and the
    VM's task carries it, with a link from the row to that task.
"""
import json
import os
import re
import ssl
import sys
import urllib.error
import urllib.request
from datetime import datetime, timezone
from zoneinfo import ZoneInfo

from playwright.sync_api import expect, sync_playwright

BASE = os.environ.get("BASE_URL", "https://localhost:8006")
_CA = os.environ.get("HORCRUX_CA_FILE")
SSL = ssl.create_default_context(cafile=_CA) if _CA else ssl._create_unverified_context()
PREFIX = "e2e-bb1"
_T = []
fails = []


def check(name, ok, detail=""):
    print(f"{'ok' if ok else 'FAIL'} - {name} {detail}", flush=True)
    if not ok:
        fails.append(name)


def token():
    if not _T:
        r = urllib.request.Request(f"{BASE}/api/auth/login", method="POST",
                                   data=json.dumps({"username": "admin", "password": "admin"}).encode(),
                                   headers={"Content-Type": "application/json"})
        with urllib.request.urlopen(r, context=SSL) as resp:
            _T.append(json.load(resp)["ticket"])
    return _T[0]


def api(method, path, body=None):
    r = urllib.request.Request(f"{BASE}/api{path}", method=method,
                               data=json.dumps(body).encode() if body is not None else None,
                               headers={"Authorization": f"Bearer {token()}", "Content-Type": "application/json"})
    try:
        with urllib.request.urlopen(r, context=SSL) as resp:
            raw = resp.read()
            return resp.status, (json.loads(raw) if raw else None)
    except urllib.error.HTTPError as e:
        raw = e.read()
        try:
            return e.code, json.loads(raw)
        except Exception:
            return e.code, raw[:300].decode(errors="replace")


def make_vm(name, broken=False):
    st, _ = api("POST", "/vms", {"id": name, "name": name, "hypervisor": "qemu", "architecture": "x86_64",
                                 "cpus": 1, "memory": 128, "disk_size": 1, "status": "stopped"})
    assert st in (200, 201), (name, st)
    if broken:
        # remove the disk image: QEMU refuses to start the VM whether the host has QEMU (CI) or not
        st, vm = api("GET", f"/vms/{name}")
        assert st == 200, (name, st)
        for d in vm.get("disks") or []:
            try:
                os.remove(d["path"])
            except FileNotFoundError:
                pass


def cleanup():
    st, vms = api("GET", "/vms")
    for v in vms if st == 200 and isinstance(vms, list) else []:
        if v["name"].startswith(PREFIX):
            api("DELETE", f"/vms/{v['id']}")


def new_ctx(browser, **kw):
    """A browser context that tolerates a loaded CI host: the first page load (the wasm bundle) can take far longer than 30 s."""
    ctx = browser.new_context(**kw)
    ctx.set_default_navigation_timeout(180000)
    ctx.set_default_timeout(60000)
    return ctx


def login(page):
    page.goto(f"{BASE}/login")
    page.fill("#login-username", "admin")
    page.fill("#login-password", "admin")
    page.locator("#login-submit").click()
    page.wait_for_url(f"{BASE}/", timeout=60000)


# ---------------------------------------------------------------------------------- times
def times(browser):
    first = f"{PREFIX}-time"
    make_vm(first)
    st, snap = api("POST", f"/vms/{first}/snapshots", {"name": "bb1-snap", "description": None, "include_memory": False})
    check("a snapshot to look at", st in (200, 201), f"{st} {str(snap)[:120]}")
    st, tasks = api("GET", "/tasks?limit=200")
    mine = [t for t in tasks if t.get("target") == first or (t.get("target") or "").startswith(first)] if st == 200 else []
    for label, zone, locale, want_ampm in [("Los Angeles, US clock", "America/Los_Angeles", "en-US", True),
                                           ("Kolkata, UK clock", "Asia/Kolkata", "en-GB", False)]:
        ctx = new_ctx(browser, ignore_https_errors=True, timezone_id=zone, locale=locale, viewport={"width": 1440, "height": 900})
        page = ctx.new_page()
        login(page)
        tz = ZoneInfo(zone)

        def expect_local(cell, epoch, what):
            txt = cell.inner_text().strip()
            when = datetime.fromtimestamp(epoch, tz)
            ok_zone = bool(re.search(r"\b(PST|PDT|GMT[+-]\d|IST|UTC[+-]\d)", txt)) and "UTC" not in txt.replace("UTC+", "").replace("UTC-", "")
            check(f"{what}: {label}: zone is named, not UTC", ok_zone, repr(txt))
            hour12 = when.strftime("%I").lstrip("0")
            hour24 = when.strftime("%H")
            ok_clock = (re.search(r"\b0?%s:%s" % (hour12, when.strftime("%M")), txt) and re.search(r"[AP]M", txt)) if want_ampm \
                else (re.search(r"\b0?%s:%s" % (hour24.lstrip("0") or "0", when.strftime("%M")), txt) and not re.search(r"[AP]M", txt))
            check(f"{what}: {label}: browser clock style and hour", bool(ok_clock), repr(txt))
            title = cell.get_attribute("title") or ""
            check(f"{what}: {label}: UTC in the tooltip", title.endswith("UTC") and re.match(r"\d{4}-\d\d-\d\d \d\d:\d\d:\d\d UTC", title) is not None, repr(title))

        # Tasks
        page.goto(f"{BASE}/tasks")
        row = page.locator("tr.task-row").first
        expect(row).to_be_visible(timeout=30000)
        if mine:
            newest = max(mine, key=lambda t: t["start_time"])
            r = page.locator(f"tr.task-row[id='{newest['upid']}']")
            expect(r).to_be_visible(timeout=30000)
            expect_local(r.locator("td").first.locator("time"), newest["start_time"], "Tasks") if r.locator("td").first.locator("time").count() else \
                check(f"Tasks: {label}: time is a <time> with the zone", False, repr(r.locator("td").first.inner_text()))
        else:
            check("a task for the VM exists", False)
        # Snapshots
        page.goto(f"{BASE}/snapshots")
        page.locator(".vm-selector select").select_option(first)
        srow = page.locator("tr[data-snapshot-name='bb1-snap']")
        expect(srow).to_be_visible(timeout=30000)
        created = snap.get("created_at") if isinstance(snap, dict) else None
        epoch = int(datetime.fromisoformat(created.replace("Z", "+00:00")).timestamp()) if isinstance(created, str) else int(created)
        cell = srow.locator("time")
        if cell.count():
            expect_local(cell.first, epoch, "Snapshots")
        else:
            check(f"Snapshots: {label}: time is a <time> with the zone", False, repr(srow.inner_text()[:160]))
        # Users
        page.goto(f"{BASE}/auth/users")
        urow = page.locator("tr", has_text="admin").first
        expect(urow).to_be_visible(timeout=30000)
        ut = urow.locator("time")
        if ut.count():
            title = ut.first.get_attribute("title") or ""
            epoch = int(datetime.strptime(title, "%Y-%m-%d %H:%M:%S UTC").replace(tzinfo=timezone.utc).timestamp())
            expect_local(ut.first, epoch, "Users")
        else:
            check(f"Users: {label}: last sign-in is a <time> with the zone", False, repr(urow.inner_text()[:200]))
        ctx.close()
    api("DELETE", f"/vms/{first}")


# ---------------------------------------------------------------------------------- migrate
def migrate(browser):
    for i in range(3):
        make_vm(f"{PREFIX}-mig{i}")
    ctx = new_ctx(browser, ignore_https_errors=True, viewport={"width": 1440, "height": 900})
    page = ctx.new_page()
    login(page)

    def visible_migrate():
        return page.get_by_role("button", name="Migrate", exact=True).filter(visible=True).count() + \
            page.get_by_role("link", name="Migrate", exact=True).filter(visible=True).count()

    page.goto(f"{BASE}/ha/migration")
    expect(page.locator("#migration-no-peers")).to_be_visible(timeout=30000)
    expect(page.get_by_text(f"{PREFIX}-mig0").first).to_be_visible(timeout=30000)
    page.wait_for_timeout(500)
    check("one node: Migration page says why there is nothing to migrate to", True)
    n = visible_migrate()
    check("one node: no Migrate button on any VM row", n == 0, f"{n} Migrate buttons shown")
    page.goto(f"{BASE}/vms/{PREFIX}-mig0")
    expect(page.locator("#vmd-status, .vm-detail").first).to_be_visible(timeout=30000)
    page.wait_for_timeout(1500)
    check("one node: no Migrate link on the VM page", page.locator("#vmd-migrate").count() == 0)

    # a second online node: the buttons are offered (cluster mocked in the browser)
    nodes = [{"id": 0, "name": "na", "ip": "192.0.2.10", "status": "online", "priority": 100, "is_local": True,
              "architecture": "x86_64", "cpu_cores": 4, "memory_total": 8 << 30},
             {"id": 1, "name": "nb", "ip": "192.0.2.11", "status": "online", "priority": 100, "is_local": False,
              "architecture": "x86_64", "cpu_cores": 4, "memory_total": 8 << 30}]
    ctx2 = new_ctx(browser, ignore_https_errors=True, viewport={"width": 1440, "height": 900})
    p2 = ctx2.new_page()
    p2.route("**/api/cluster/nodes", lambda r: r.fulfill(status=200, content_type="application/json", body=json.dumps(nodes))
             if r.request.method == "GET" else r.continue_())
    login(p2)
    p2.goto(f"{BASE}/ha/migration")
    expect(p2.get_by_role("button", name="Migrate", exact=True).first).to_be_visible(timeout=30000)
    check("two nodes: Migrate buttons are offered", True)
    p2.goto(f"{BASE}/vms/{PREFIX}-mig0")
    expect(p2.locator("#vmd-migrate")).to_be_visible(timeout=30000)
    check("two nodes: the VM page offers Migrate", True)
    ctx.close()
    ctx2.close()
    for i in range(3):
        api("DELETE", f"/vms/{PREFIX}-mig{i}")


# ---------------------------------------------------------------------------------- packages
def packages(browser):
    st, pk = api("GET", "/system/packages")
    if st != 200 or not isinstance(pk, list) or len(pk) < 5:
        check("the package list is there", False, f"{st} {str(pk)[:100]}")
        return
    ctx = new_ctx(browser, ignore_https_errors=True, viewport={"width": 1440, "height": 900})
    page = ctx.new_page()
    dialogs = []
    page.on("dialog", lambda d: (dialogs.append(d.message), d.dismiss()))
    posts = []
    page.on("request", lambda r: posts.append(r.url) if r.method == "POST" and "/remove" in r.url else None)
    login(page)
    page.goto(f"{BASE}/system/packages")
    rows = page.locator("tr.package-row")
    expect(rows.first).to_be_visible(timeout=60000)
    n = rows.count()
    loose = page.get_by_role("button", name=re.compile(r"^Remove")).filter(visible=True).count()
    check(f"no Remove button on each of the {n} package rows", loose == 0, f"{loose} visible Remove buttons")
    protected = [p["name"] for p in pk if p.get("remove_blocker")]
    check("the base system is marked as not removable by the API", bool(protected) or not any(re.search(r"libc6|glibc", p["name"]) for p in pk), str(protected[:3]))
    # a protected package has no menu at all; an ordinary one has Remove behind "More" and a confirm
    libc = page.locator("tr.package-row", has=page.locator("strong:text-is('libc6')")).first
    if libc.count():
        check("C library row offers no removal", libc.locator("details.row-menu").count() == 0 and libc.get_by_role("button", name=re.compile(r"Remove")).count() == 0)
    else:
        check("the C library is listed", False)
    plain = next((p["name"] for p in pk if not p.get("remove_blocker") and re.fullmatch(r"[a-z0-9][a-z0-9.+-]*", p["name"]) and p["status"] in ("installed", "upgradeable")), None)
    if plain:
        page.fill("input[type=search], input[placeholder*='earch']", plain) if page.locator("input[type=search], input[placeholder*='earch']").count() else None
        prow = page.locator("tr.package-row", has=page.locator(f"strong:text-is('{plain}')")).first
        if prow.count():
            prow.locator("details.row-menu summary").click()
            prow.get_by_role("button", name=re.compile(r"^Remove")).click()
            page.wait_for_timeout(300)
            check("Remove asks first, naming the package", any(plain in d for d in dialogs), str(dialogs[-1:]))
            check("...and sends nothing when dismissed", not posts, str(posts))
    if protected:
        st, body = api("POST", f"/system/packages/{protected[0].replace('/', '%2F')}/remove")
        check("the API refuses to remove a protected package", st == 422 and "base system" in json.dumps(body) or "Horcrux" in json.dumps(body), f"{st} {str(body)[:140]}")
    ctx.close()


# ---------------------------------------------------------------------------------- failed start
def failed_start(browser):
    names = [f"{PREFIX}-st{i}" for i in range(6)]
    for n in names:
        make_vm(n, broken=True)
    ctx = new_ctx(browser, ignore_https_errors=True, viewport={"width": 1440, "height": 700})
    page = ctx.new_page()
    login(page)
    page.goto(f"{BASE}/vms")
    last = names[-1]
    row = page.locator(f"tr[data-vm-id='{last}']")
    expect(row).to_be_visible(timeout=30000)
    row.scroll_into_view_if_needed()
    row.locator("button.vm-start").click()
    # whatever the host says (no libvirt, no disk): the VM never starts here
    notice = page.locator("#vm-notice")
    expect(notice).to_contain_text("Failed", timeout=60000)
    reason = re.sub(r"^Failed:\s*", "", notice.inner_text()).strip()
    cause = re.sub(r"\s*\(\d{3}\)\s*$", "", reason)[-30:]  # the end of the text is the real cause (without the HTTP status)
    inrow = page.locator(f"tr[data-vm-id='{last}'] [data-vm-error]")
    try:
        expect(inrow).to_be_visible(timeout=10000)
        check("the reason is shown next to the VM", True)
        text = inrow.inner_text()
        check("...and is the real reason", reason[:30] in text, f"{text[:160]!r} vs {reason[:60]!r}")
        check("...in view of the row (no scrolling to the top)", row.bounding_box() is not None and inrow.bounding_box() is not None
              and abs(inrow.bounding_box()["y"] - row.bounding_box()["y"]) < 400)
        link = inrow.get_by_role("link", name="Task log")
        check("...with a link to the task log", link.count() == 1)
        link.click()
        page.wait_for_url(re.compile(r"/tasks\?target="))
        log = page.locator(".task-log pre.log-output")
        expect(log).to_contain_text("failed", timeout=30000)
        check("the task of that VM holds the reason", cause in log.inner_text(), log.inner_text()[:200])
        rows = page.locator("tr.task-row").count()
        check("the Tasks page shows only that VM's tasks", rows >= 1 and all(
            (c or "").strip() == last for c in page.locator("tr.task-row td:nth-child(3)").all_inner_texts()))
    except AssertionError as e:
        check("the reason is shown next to the VM", False, str(e).splitlines()[0][:160])
        st, tasks = api("GET", "/tasks?limit=200")
        t = [x for x in tasks if x.get("target") == last and x.get("task_type") == "vm-start"] if st == 200 else []
        if t:
            st, lg = api("GET", f"/tasks/{max(t, key=lambda x: x['start_time'])['upid']}/log")
            check("(the task of that VM holds the reason)", cause in json.dumps(lg), json.dumps(lg)[:200])
    ctx.close()
    for n in names:
        api("DELETE", f"/vms/{n}")


def signed_out_quiet(browser):
    """The Migrate lookup is lazy: the login page asks the node for nothing and logs no console error
    (a 401 on /api/cluster/nodes there failed the user journey's first-login check)."""
    ctx = new_ctx(browser, ignore_https_errors=True)
    page = ctx.new_page()
    asked, errors = [], []
    page.on("request", lambda r: asked.append(r.url) if "/api/cluster/nodes" in r.url else None)
    page.on("console", lambda m: errors.append(m.text) if m.type == "error" else None)
    page.goto(f"{BASE}/login")
    expect(page.locator("#login-username")).to_be_visible()
    page.wait_for_timeout(3000)
    check("the login page does not ask for the cluster nodes", not asked, str(asked))
    check("the login page logs no console error", not errors, str(errors[:2]))
    ctx.close()


def main():
    cleanup()
    with sync_playwright() as p:
        browser = p.chromium.launch()
        for fn in (times, migrate, packages, failed_start, signed_out_quiet):
            try:
                fn(browser)
            except Exception as e:  # keep going: report every bug, not only the first
                check(f"{fn.__name__} ran to the end", False, f"{type(e).__name__}: {str(e).splitlines()[0][:200]}")
        browser.close()
    cleanup()
    if fails:
        print("FAILED:", "; ".join(fails))
        sys.exit(1)
    print("everyday bugs: times, migrate, packages, failed start, quiet login page passed")


if __name__ == "__main__":
    main()
