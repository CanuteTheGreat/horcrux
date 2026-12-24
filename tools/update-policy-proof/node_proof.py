#!/usr/bin/python3
"""Proof of the settings side on a real horcrux-api node (throwaway container; see tools/e2e/node-up.sh): database, API, CLI, migration, admin rights.

Run inside the node container (the node's env points the engine at /proofroot):
  docker exec -i -e PATH=/opt/hx:$PATH hxe-hxup python3 - https://127.0.0.1:18961 /run/hx.pw < node_proof.py
Part 2 (no web service) runs `horcrux-api update-policy` against throwaway databases with NO server involved.
"""
import json
import os
import shutil
import ssl
import subprocess
import sys
import urllib.error
import urllib.request

BASE, PWFILE = sys.argv[1], sys.argv[2]
ROOT = "/proofroot/root"
REPO = "/proofroot/repo"
CTX = ssl._create_unverified_context()
RES = []


def rec(name, ok, detail=""):
    RES.append({"case": name, "ok": bool(ok), "detail": str(detail)[:300]})
    print(("ok   " if ok else "FAIL ") + name + (f": {detail}" if detail and not ok else ""), flush=True)


def call(method, path, body=None, token=None):
    h = {"Content-Type": "application/json"}
    if token:
        h["Authorization"] = "Bearer " + token
    r = urllib.request.Request(BASE + "/api" + path, data=json.dumps(body).encode() if body is not None else None, headers=h, method=method)
    try:
        with urllib.request.urlopen(r, context=CTX) as f:
            t = f.read().decode()
            return f.status, (json.loads(t) if t else None)
    except urllib.error.HTTPError as e:
        t = e.read().decode()
        try:
            return e.code, json.loads(t)
        except ValueError:
            return e.code, t


def ebuild(pkg, ver, extra=""):
    cat, pn = pkg.split("/")
    os.makedirs(f"{REPO}/{cat}/{pn}", exist_ok=True)
    open(f"{REPO}/{cat}/{pn}/{pn}-{ver}.ebuild", "w").write(f'{extra}\nEAPI=8\nKEYWORDS="amd64"\n')


def install(pkg, ver):
    cat, pn = pkg.split("/")
    shutil.rmtree(f"{ROOT}/var/db/pkg/{cat}", ignore_errors=True)
    os.makedirs(f"{ROOT}/var/db/pkg/{cat}/{pn}-{ver}", exist_ok=True)
    open(f"{ROOT}/var/db/pkg/{cat}/{pn}-{ver}/repository", "w").write("horcrux\n")


def mask():
    try:
        return open(f"{ROOT}/etc/portage/package.mask/horcrux-update-policy").read()
    except OSError:
        return ""


def hapi(args, env=None):
    e = dict(os.environ, **(env or {}))
    r = subprocess.run(["/opt/hx/horcrux-api", "update-policy"] + args, capture_output=True, text=True, env=e)
    return r.returncode, r.stdout.strip(), r.stderr.strip()


# ------------------------------------------------------------------------------------------------ part 1: the running node
shutil.rmtree(REPO, ignore_errors=True)
shutil.rmtree(ROOT, ignore_errors=True)
os.makedirs(ROOT + "/etc/horcrux", exist_ok=True)
BIN = "app-emulation/horcrux-bin"
for v in ("0.1.0_p202611262351", "0.2.0_pre202612230000", "0.2.0_pre202612240000", "0.2.1_pre202612250000"):
    ebuild(BIN, v)
install(BIN, "0.2.0_pre202612230000")
pw = open(PWFILE).read().strip()
s, v = call("POST", "/auth/login", {"username": "admin", "password": pw})
tok = v["ticket"]

s, v = call("GET", "/system/updates/policy", token=tok)
rec("existing-system-migrated-to-all-daily", s == 200 and (v["track"], v["updates"], v["source"]) == ("daily", "all", "migrated"), (s, v))
s, v = call("GET", "/system/updates/status", token=tok)
tr = {t["track"]: t for t in v["tracks"]}
rec("stable-not-offered-until-a-release-exists", s == 200 and tr["stable"]["available"] is False and tr["testing"]["available"] is False and tr["daily"]["available"] is True, (s, tr))
rec("each-available-track-shows-newest-version-and-date", tr["daily"]["version"] == "0.2.1_pre202612250000" and tr["daily"]["date"] == "2026-12-25T00:00:00Z", tr["daily"])
rec("installed-build-and-series-shown", v["installed"] == "0.2.0_pre202612230000" and v["series"] == "0.2", (v["installed"], v["series"]))
s, v = call("PUT", "/system/updates/policy", {"track": "stable"}, token=tok)
rec("a-track-without-a-build-is-refused", s == 422 and "no release yet" in json.dumps(v), (s, v))
s, v = call("PUT", "/system/updates/policy", {"updates": "in-series"}, token=tok)
rec("admin-can-set-in-series", s == 200 and v["updates"] == "in-series" and v["updated_by"] == "admin", (s, v))
rec("portage-mask-written-by-the-change", "track daily, updates in-series" in mask(), mask()[:300])
s, v = call("GET", "/system/updates/policy", token=tok)
rec("policy-persisted", v["updates"] == "in-series" and v["track"] == "daily", v)
s, v = call("PUT", "/system/updates/policy", {"updates": "bogus"}, token=tok)
rec("bad-value-refused", s == 422, (s, v))

# the first release appears (synced overlay): Stable becomes available with its date, and can be chosen
ebuild(BIN, "0.1.9", "# horcrux-release-date: 2026-12-29")
s, v = call("GET", "/system/updates/status", token=tok)
tr = {t["track"]: t for t in v["tracks"]}
rec("stable-offered-when-the-first-release-exists", tr["stable"]["available"] and tr["stable"]["version"] == "0.1.9" and tr["stable"]["date"] == "2026-12-29", tr["stable"])
s, v = call("PUT", "/system/updates/policy", {"track": "stable"}, token=tok)
rec("stable-can-be-chosen", s == 200 and v["track"] == "stable", (s, v))
s, v = call("GET", "/system/updates/status", token=tok)
rec("no-downgrade-says-so", any("Staying on 0.2.0_pre202612230000" in n for n in v["notes"]) and v["installed"] == "0.2.0_pre202612230000", v["notes"])
m = mask()
rec("mask-holds-dailies-on-stable-but-not-the-installed-build", "=app-emulation/horcrux-bin-0.2.0_pre202612240000" in m and "0.2.0_pre202612230000" not in m.replace("#", ""), m[:400])

# admin rights and the log
s, v = call("POST", "/users", {"username": "up-auditor", "password": "auditor-pass-1", "email": "a@example.invalid"}, token=tok)
s2, v2 = call("POST", "/acl", {"path": "/", "subject_type": "user", "subject": "up-auditor", "role": "Auditor"}, token=tok)
s3, v3 = call("POST", "/auth/login", {"username": "up-auditor", "password": "auditor-pass-1"})
atok = v3.get("ticket") if isinstance(v3, dict) else None
s, v = call("PUT", "/system/updates/policy", {"updates": "none"}, token=atok)
rec("non-admin-cannot-change", s == 403, (s, v))
s, v = call("GET", "/system/updates/policy", token=atok)
rec("auditor-can-read", s == 200, s)
s, v = call("PUT", "/system/updates/policy", {"updates": "none"})
rec("anonymous-refused", s == 401, s)
s, v = call("POST", "/ha/peer/update/state", {}, token=tok)
rec("peer-route-is-for-peers-only", s in (401, 403), s)
s, v = call("GET", "/audit/search?search=update%20policy&limit=20", token=tok)
txt = json.dumps(v)
rec("change-is-in-the-audit-log", "update policy changed" in txt and "admin" in txt, txt[:200])
s, v = call("GET", "/system/updates/status", token=tok)
rec("history-lists-who-and-what", len(v["history"]) >= 2 and v["history"][0]["by"] == "admin", v["history"][:2])
s, v = call("PUT", "/system/updates/policy", {"updates": "none"}, token=tok)
rec("admin-sets-none", s == 200 and v["updates"] == "none", (s, v))
rec("none-mask-holds-newer-builds", "updates none" in mask() and "=app-emulation/horcrux-bin-0.2.1_pre202612250000" in mask(), mask()[:300])
s, v = call("GET", "/system/updates/status", token=tok)
rec("none-says-plainly-security-fixes-will-not-arrive", any("Security fixes will not arrive" in n for n in v["notes"]) and v["next_run"] is None, v["notes"])
# the engine (used by the updater) reads the same database
r = subprocess.run([os.environ["HX_UP_TOOL"], "policy"], capture_output=True, text=True, env=dict(os.environ, PATH="/opt/hx:" + os.environ["PATH"], HX_AU_STATE="/tmp/au-engine"))
rec("updater-engine-reads-the-database", r.returncode == 0 and json.loads(r.stdout)["updates"] == "none" and json.loads(r.stdout)["track"] == "stable", r.stdout + r.stderr)

# ------------------------------------------------------------------------------------------------ part 2: no web service (laptop, desktop)
def nows(name, conf=None, dropin=None):
    d = f"/tmp/nows-{name}"
    shutil.rmtree(d, ignore_errors=True)
    os.makedirs(d + "/root/etc/horcrux/autoupdate.conf.d", exist_ok=True)
    os.makedirs(d + "/data", exist_ok=True)
    if conf is not None:
        open(d + "/root/etc/horcrux/autoupdate.conf", "w").write(conf)
    if dropin is not None:
        open(d + "/root/etc/horcrux/autoupdate.conf.d/10-installer.conf", "w").write(dropin)
    return {"HORCRUX_SYSROOT": d + "/root", "HORCRUX_DATA_DIR": d + "/data", "HORCRUX_DATABASE_URL": f"sqlite://{d}/data/horcrux.db", "HX_UP_TOOL": "/nonexistent"}, d


def show(env):
    rc, out, err = hapi(["show", "--json"], env)
    return rc, (json.loads(out) if out.startswith("{") else out), err


env, d = nows("default", conf="# ENABLED=no\n")
rc, v, err = show(env)
rec("nows-existing-system-all-daily", rc == 0 and (v["track"], v["updates"], v["source"]) == ("daily", "all", "migrated"), (rc, v, err))
env, d = nows("off", conf="ENABLED=no\nINTERVAL_HOURS=12\n")
rc, v, err = show(env)
rec("nows-enabled-no-becomes-none", rc == 0 and (v["track"], v["updates"]) == ("daily", "none"), (rc, v, err))
env, d = nows("hand", conf="ENABLED=no\nTRACK=stable\nUPDATES=in-series\n")
rc, v, err = show(env)
rec("nows-hand-set-values-are-kept", rc == 0 and (v["track"], v["updates"]) == ("stable", "in-series"), (rc, v, err))
env, d = nows("installer", conf="", dropin="# written by the installer\nTRACK=stable\nUPDATES=in-series\n")
rc, v, err = show(env)
rec("nows-new-install-seed-from-the-installer", rc == 0 and (v["track"], v["updates"]) == ("stable", "in-series"), (rc, v, err))
# a hand edit AFTER the migration is imported once and never lost; the page's later choice is not overwritten by the same line
env, d = nows("later", conf="")
show(env)
open(d + "/root/etc/horcrux/autoupdate.conf", "a").write("ENABLED=no\n")
rc, v, err = show(env)
rec("nows-later-hand-edit-imported", rc == 0 and v["updates"] == "none" and v["source"] == "conf", (rc, v, err))
rc, out, err = hapi(["set", "--updates", "in-series", "--json"], env)
rc2, v2, _ = show(env)
rec("nows-cli-set-wins-over-the-old-line", rc == 0 and v2["updates"] == "in-series" and v2["source"] == "user", (rc, out, err, v2))
rc, v3, _ = show(env)
rec("nows-the-same-conf-line-is-not-imported-twice", v3["updates"] == "in-series", v3)
rc, out, err = hapi(["set", "--track", "nightly"], env)
rec("nows-bad-track-refused", rc == 1 and "unknown track" in err, (rc, err))
rc, out, err = hapi(["set"], env)
rec("nows-set-needs-an-argument", rc == 2, (rc, err))

# the CLI the owner types (horcrux updates ...) works against the same database
r = subprocess.run(["/opt/hx/horcrux", "updates", "status"], capture_output=True, text=True, env=dict(os.environ, PATH="/opt/hx:" + os.environ["PATH"]))
rec("cli-updates-status", r.returncode == 0 and "Track:" in r.stdout and "Updates:" in r.stdout and "Installed:" in r.stdout, (r.returncode, r.stdout[-400:], r.stderr[-200:]))
r = subprocess.run(["/opt/hx/horcrux", "updates", "set", "--track", "stable", "--updates", "all"], capture_output=True, text=True, env=dict(os.environ, PATH="/opt/hx:" + os.environ["PATH"]))
s, v = call("GET", "/system/updates/policy", token=tok)
rec("cli-set-is-seen-by-the-api", r.returncode == 0 and (v["track"], v["updates"]) == ("stable", "all"), (r.returncode, r.stdout, r.stderr, v))

bad = [r for r in RES if not r["ok"]]
print(json.dumps({"cases": len(RES), "failed": len(bad), "failures": bad}, indent=1))
sys.exit(1 if bad else 0)
