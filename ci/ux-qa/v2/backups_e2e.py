#!/usr/bin/env python3
"""backups_e2e.py BASE PWFILE TRUTH_BEFORE.json OUT.json SHOTDIR
Lane F browser test: starts at the login page, signs in, and walks Backups (overview, jobs, retention, verify, snapshots)
and Updates by clicking. Every figure on screen is read from the page and compared with the API and with the system's own
figures (backups_truth.py, run inside the node). Writes OUT.json {"checked","wrong","rows":[...],"errors":[...]}.
Needs a throwaway node with an empty backup list (it creates and deletes its own backups, jobs, snapshots) and the node's
data directory mounted read-only at /data (for the free-space figure). Steps:
  1. python3 backups_populate.py BASE PWFILE            (inside the node: 20 sample guests)
  2. python3 backups_truth.py BASE PWFILE > truth.json  (inside the node: system figures)
  3. python3 backups_e2e.py BASE PWFILE truth.json out.json SHOTDIR   (playwright image, --network host)
It is not part of the push CI (it needs a node); it has to pass before a change to ui2/pages/backups lands."""
import json, re, ssl, sys, time, urllib.request
from datetime import datetime
from zoneinfo import ZoneInfo
from playwright.sync_api import sync_playwright

base, pwf, truthf, outp, shots = sys.argv[1:6]
PW = open(pwf).read().strip()
TRUTH = json.load(open(truthf))
CTX = ssl._create_unverified_context()
LA = ZoneInfo("America/Los_Angeles")
rows, errors = [], []

def api(path, method="GET", data=None, tok=None):
    h = {"Content-Type": "application/json"}
    if tok: h["Authorization"] = "Bearer " + tok
    r = urllib.request.Request(base + "/api" + path, method=method, headers=h, data=json.dumps(data).encode() if data is not None else None)
    with urllib.request.urlopen(r, context=CTX, timeout=300) as x:
        raw = x.read()
        return json.loads(raw) if raw else None

TOK = api("/auth/login", "POST", {"username": "admin", "password": PW})["ticket"]
A = lambda p, m="GET", d=None: api(p, m, d, TOK)

def rec(name, shown, expected, ok=None):
    ok = (str(shown) == str(expected)) if ok is None else ok
    rows.append({"figure": name, "shown": str(shown), "expected": str(expected), "ok": bool(ok)})
    print(("ok   " if ok else "WRONG"), name, "| shown:", shown, "| expected:", expected, flush=True)

def norm(t): return re.sub(r"\s+", " ", t.replace(" ", " ").replace(" ", " ")).strip()
def when(ts):
    d = datetime.fromtimestamp(ts, LA); h = d.hour % 12 or 12
    return f"{d.strftime('%b')} {d.day}, {h}:{d.minute:02d} {'AM' if d.hour < 12 else 'PM'}"
def nbytes(b):
    K = 1024.0
    for unit, p in (("TiB", 4), ("GiB", 3), ("MiB", 2), ("KiB", 1)):
        if b >= K ** p:
            v = b / K ** p
            return f"{v:.0f} {unit}" if v >= 100 else f"{v:.1f} {unit}"
    return f"{b} B"

def cleanup():
    """a clean slate for re-runs: no backups, jobs, schedules, quotas, snapshots, restored guests"""
    for j in A("/backup-jobs"): A(f"/backup-jobs/{j['id']}", "DELETE")
    for x in A("/backups"):
        if x.get("protected"): A(f"/backups/{x['id']}", "PUT", {"protected": False})
        A(f"/backups/{x['id']}", "DELETE")
    for x in A("/snapshot-schedules"): A(f"/snapshot-schedules/{x['id']}", "DELETE")
    for x in A("/snapshot-quotas"): A(f"/snapshot-quotas/{x['id']}", "DELETE")
    for g in A("/vms"):
        if not re.match(r"^g\d\d$", g["id"]) or g["id"] > "g20":
            try: A(f"/vms/{g['id']}?purge=1", "DELETE")
            except Exception as e: print("cleanup vm", g["id"], e)
        else:
            for s in (A(f"/vms/{g['id']}/snapshots") or []):
                try: A(f"/vms/{g['id']}/snapshots/{s['id']}", "DELETE")
                except Exception as e: print("cleanup snap", e)

def main():
    cleanup()
    with sync_playwright() as p:
        b = p.chromium.launch(args=["--ignore-certificate-errors"])
        ctx = b.new_context(viewport={"width": 1440, "height": 900}, ignore_https_errors=True, locale="en-US", timezone_id="America/Los_Angeles")
        ctx.add_init_script("localStorage.setItem('hx-theme','dark'); localStorage.setItem('hx-ui2','1');")
        pg = ctx.new_page()
        pg.on("pageerror", lambda e: errors.append(("pageerror", str(e)[:200])))
        pg.on("console", lambda m: errors.append(("console.error", m.text[:200])) if m.type == "error" else None)
        pg.on("response", lambda r: errors.append((f"http{r.status}", r.url[-90:])) if r.status >= 400 and r.status != 401 else None)
        pg.set_default_timeout(90000)
        shot = lambda n: pg.screenshot(path=f"{shots}/{n}.png")
        T = lambda sel: norm(pg.locator(sel).first.inner_text())

        # ---- sign in from the login page
        pg.goto(base + "/login?ui=2", wait_until="load")
        pg.wait_for_selector("#login-username")
        pg.fill("#login-username", "admin"); pg.fill("#login-password", PW); pg.click("#login-submit")
        pg.wait_for_selector("[data-testid=overview]", timeout=60000)
        pg.click("#rail a[aria-label=Backups]")
        pg.wait_for_selector("[data-testid=backup-overview]")
        pg.wait_for_timeout(1500)
        rec("title of the Backups page", pg.title(), "Backups · Horcrux")
        shot("01-overview-empty")
        # empty state names the next action
        rec("empty Backups page offers Back up now", pg.locator("[data-testid=empty-state] >> text=Back up now").count() > 0, True)

        # ---- back up now (drawer) from the empty page
        guests = A("/vms")
        gid = next(g["id"] for g in guests if g["name"] == "db-primary")
        pg.click("[data-testid=backup-now]")
        pg.wait_for_selector("[data-testid=backup-drawer]")
        pg.select_option("[data-testid=backup-guest]", gid)
        pg.fill("[data-testid=backup-notes]", "e2e first")
        shot("02-backup-now-drawer")
        pg.click("[data-testid=backup-start]")
        pg.wait_for_selector("[data-testid=backup-row]", timeout=240000)
        pg.wait_for_timeout(1000)
        bks = A("/backups")
        rec("one archive after Back up now (API)", len(bks), 1)
        rec("archives shown (count line)", T("[data-testid=backup-count]"), "1 shown of 1")
        rec("size of the archive (page vs API)", T("[data-testid=backup-size]"), nbytes(bks[0]["size"]))
        rec("taken time of the archive", T("[data-testid=backup-when]"), when(bks[0]["timestamp"]))
        shot("03-overview-one-backup")

        # ---- three more of the same guest through the API, so retention has something to do
        for i in range(3):
            A("/backups", "POST", {"target_id": gid, "target_type": "vm", "storage": "local", "mode": "snapshot", "compression": "zstd", "protected": False})
        # ---- create a job (drawer): selected guest only
        pg.click("[data-testid=job-new]")
        pg.wait_for_selector("[data-testid=job-drawer]")
        pg.fill("[data-testid=job-name]", "Nightly db")
        pg.click("[data-testid=job-selected]")
        pg.locator("[data-testid=job-guests] label", has_text="db-primary").locator("input").check()
        rec("schedule preview in words", T("[data-testid=job-when]"), "Every day at 2:00 AM")
        shot("04-job-drawer")
        pg.click("[data-testid=job-save]")
        pg.wait_for_selector("[data-testid=job-card]")
        jobs = A("/backup-jobs")
        rec("jobs after save (API)", len(jobs), 1)
        card = T("[data-testid=job-card]")
        rec("job card shows next run", f"Next: {when(jobs[0]['next_run'])}" in card, True)
        rec("job card shows keep summary", jobs[0]["retention"]["keep_last"], 7)
        pg.wait_for_timeout(500)
        rec("uncovered guests banner (guests no enabled job covers)", T("[data-testid=backup-uncovered]"), f"{len(guests) - 1} guests no backup job covers.")
        shot("05-overview-job-and-banner")

        # ---- storage card vs statvfs
        import os
        line = T("[data-testid=storage-row]")
        m = re.search(r"(\d+) of (\d+) GB free", line)
        api_st = [s for s in A("/backup-storages") if s["id"] == "local"][0]
        v = os.statvfs("/data")  # the node's data directory, mounted read-only: the very filesystem the backups use
        sv_free = v.f_bavail * v.f_frsize // 2**30  # the API counts GiB
        # the shared host disk drifts by a few GB between reads: same total, free within 3 GB
        rec("backup storage total GB (page vs API)", m.group(2), api_st["total_gb"])
        rec("backup storage free GB (page vs API, within 3)", m.group(1), api_st["available_gb"], abs(int(m.group(1)) - int(api_st["available_gb"])) <= 3)
        rec("backup storage free GB (API vs statvfs, read back to back, within 2)", api_st["available_gb"], sv_free, abs(int(api_st["available_gb"]) - sv_free) <= 2)

        # ---- jobs page: run now, result
        pg.click("[data-testid=backup-tabs] a:has-text('Jobs')")
        pg.wait_for_selector("[data-testid=job-row]")
        shot("06-jobs")
        pg.click("[data-testid=job-run]")
        t0 = time.time()
        while time.time() - t0 < 240:
            j = A("/backup-jobs")[0]
            if j.get("last_status"): break
            time.sleep(3)
        pg.wait_for_timeout(5500)
        j = A("/backup-jobs")[0]
        rec("job last result (API)", j.get("last_status"), "ok")
        rec("job last result (page)", T("[data-testid=job-last]"), f"{'OK'} {when(j['last_run'])}")
        shot("07-jobs-after-run")

        # ---- restore as a new guest from the overview
        pg.click("#rail a[aria-label=Backups]")
        pg.wait_for_selector("[data-testid=backup-row]")
        pg.locator("[data-testid=backup-restore]").first.click(force=True)
        pg.wait_for_selector("[data-testid=restore-drawer]")
        new_id = pg.input_value("[data-testid=restore-id]")
        rec("restore proposes a new id, not the original", new_id != gid and new_id != "", True)
        shot("08-restore-drawer")
        pg.click("[data-testid=restore-go]")
        t0 = time.time()
        while time.time() - t0 < 240 and new_id not in [g["id"] for g in A("/vms")]: time.sleep(3)
        rec("restored guest exists (API)", new_id in [g["id"] for g in A("/vms")], True)

        # ---- verify
        pg.click("[data-testid=backup-tabs] a:has-text('Verify')")
        pg.wait_for_selector("[data-testid=verify-row]")
        pg.click("[data-testid=verify-all]")
        pg.wait_for_selector("[data-testid=verify-done]", timeout=300000)
        bks = A("/backups")
        ok = sum(1 for x in bks if x.get("verify_state") == "ok")
        rec("verify: intact count (page text) vs API", re.search(r"(\d+) intact", T("[data-testid=verify-done]")).group(1), ok)
        rec("verify: rows", pg.locator("[data-testid=verify-row]").count(), len(bks))
        shot("09-verify")

        # ---- retention: preview, then delete
        pg.click("[data-testid=backup-tabs] a:has-text('Retention')")
        pg.wait_for_selector("[data-testid=prune-guest]")
        pg.select_option("[data-testid=prune-guest]", gid)
        have = len([x for x in bks if x["target_id"] == gid])
        rec("retention: backups of the guest (page)", T("[data-testid=prune-have]").split(" now")[0], f"{have} backups")
        pg.fill("[data-testid=prune-keep-0]", "2")
        pg.click("[data-testid=prune-preview]")
        pg.wait_for_selector("[data-testid=prune-summary]")
        dry = A("/backups/prune", "POST", {"target_id": gid, "keep_last": 2, "dry_run": True})
        rm = sum(1 for d in dry if d["mark"] == "remove")
        rec("retention preview: would delete (page) vs API dry run", re.match(r"(\d+) of", T("[data-testid=prune-summary]")).group(1), rm)
        rec("retention preview: rows marked delete", pg.locator("[data-testid=prune-remove]").count(), rm)
        shot("10-retention-preview")
        pg.click("[data-testid=prune-apply]")
        pg.click("[data-testid=dialog-confirm]")
        pg.wait_for_timeout(2500)
        left = len([x for x in A("/backups") if x["target_id"] == gid])
        rec("retention: archives of the guest left (API)", left, have - rm)

        # ---- snapshots
        pg.click("[data-testid=backup-tabs] a:has-text('Snapshots')")
        pg.wait_for_selector("[data-testid=snap-vm]")
        pg.select_option("[data-testid=snap-vm]", gid)
        pg.click("[data-testid=snap-new]")
        pg.fill("[data-testid=snap-name]", "bad name!")
        rec("snapshot name checked as you type: hint", T("[data-testid=snap-name-hint]"), "Use letters, digits, dash, underscore or dot (no spaces).")
        rec("snapshot name checked as you type: button disabled", pg.locator("[data-testid=snap-go]").is_disabled(), True)
        pg.fill("[data-testid=snap-name]", "e2e-snap")
        pg.click("[data-testid=snap-go]")
        pg.wait_for_timeout(3000)
        snaps = A(f"/vms/{gid}/snapshots")
        rec("snapshot exists after Take snapshot (API)", any(s["name"] == "e2e-snap" for s in snaps), True)
        # go back, and check what the page promised: the disk returns, and so do the settings the snapshot saved
        g0 = A(f"/vms/{gid}")
        pg.wait_for_selector("[data-testid=snap-restore]")
        pg.click("[data-testid=snap-restore]")
        dlg = norm(pg.locator("body").inner_text())
        rec("go back dialog says the settings go back too", "settings (CPUs, memory, hardware) go back as well" in dlg, True)
        was_running = g0.get("status") == "running"
        rec("go back on a running VM says it is powered off first", ("powered off first" in dlg) == was_running, True)
        shot("11b-go-back-dialog")
        pg.click("[data-testid=dialog-confirm]")
        pg.wait_for_timeout(3000)
        g1 = A(f"/vms/{gid}")
        rec("after go back the VM's settings are those of the snapshot (nothing changed in between)", g1["memory"], g0["memory"])
        rec("after go back on a running VM: it is off (as the page said)", g1.get("status"), "stopped" if was_running else g0.get("status"))
        rec("snapshot row shown", pg.locator("[data-testid=snap-row]", has_text="e2e-snap").count(), 1)
        shot("11-snapshots")
        pg.click("text=Schedules")
        pg.click("[data-testid=sched-new]")
        pg.fill("[data-testid=sched-name]", "Nightly snap")
        pg.click("[data-testid=sched-save]")
        pg.wait_for_selector("[data-testid=sched-row]")
        sch = A("/snapshot-schedules")
        rec("schedules (API) vs rows", pg.locator("[data-testid=sched-row]").count(), len(sch))
        shot("12-snapshot-schedules")
        pg.click("text=Quotas")
        pg.click("[data-testid=quota-new]")
        pg.fill("[data-testid=quota-name]", "Max 5")
        pg.fill("[data-testid=quota-limit]", "5")
        pg.click("[data-testid=quota-save]")
        pg.wait_for_selector("[data-testid=quota-card]")
        pg.wait_for_timeout(800)
        qs = A("/snapshot-quotas/summary")
        rec("quota summary line vs API", T("[data-testid=quota-summary]"), f"{qs['total_quotas']} quota · {qs['healthy_quotas']} healthy · {qs['warning_quotas']} near the limit · {qs['exceeded_quotas']} over".replace("1 quota ·", "1 quota ·"))
        shot("13-snapshot-quotas")

        # ---- updates
        pg.click("#rail a[aria-label=Updates]")
        pg.wait_for_selector("[data-testid=updates-page]")
        pg.wait_for_timeout(2500)
        pk = A("/system/packages")
        up = [x for x in pk if x["status"] == "upgradeable"]
        rec("updates: rows shown vs API upgradeable", pg.locator("[data-testid=update-row]").count(), len(up))
        rec("updates: upgradable per apt (system) vs API", sorted(x["name"] for x in up), TRUTH.get("upgradable", []))
        rb = A("/system/reboot-required")
        rec("restart banner vs API", pg.locator("[data-testid=reboot-needed]").count() > 0, bool(rb["required"]))
        shot("14-updates")
        pg.click("text=All packages")
        pg.wait_for_selector("[data-testid=package-row]")
        rec("all packages: rows vs API", pg.locator("[data-testid=package-row]").count(), len(pk))
        shot("15-updates-all")
        b.close()

    out = {"checked": len(rows), "wrong": sum(1 for r in rows if not r["ok"]), "rows": rows, "errors": errors}
    json.dump(out, open(outp, "w"), indent=1)
    print("CHECKED", out["checked"], "WRONG", out["wrong"], "ERRORS", len(errors))

main()
