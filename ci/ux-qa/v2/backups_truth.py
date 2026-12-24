#!/usr/bin/env python3
"""truth_f.py URL PWFILE: run INSIDE the node container. Prints the system's own figures for the backup and update pages as JSON:
archives on disk (real file sizes), free/total space of every backup directory (statvfs), the packages apt says are upgradable,
whether /var/run/reboot-required exists. These are compared with what the pages show and with the API."""
import json, os, ssl, sys, subprocess, urllib.request
URL, PW = sys.argv[1].rstrip("/"), open(sys.argv[2]).read().strip()
C = ssl._create_unverified_context()
def api(path, tok=None, data=None):
    h = {"Content-Type": "application/json"}
    if tok: h["Authorization"] = "Bearer " + tok
    r = urllib.request.Request(URL + "/api" + path, data=json.dumps(data).encode() if data is not None else None, headers=h)
    return json.load(urllib.request.urlopen(r, context=C, timeout=60))
tok = api("/auth/login", data={"username": "admin", "password": PW})["ticket"]
out = {"archives": {}, "storages": {}}
for b in api("/backups", tok):
    p = b["path"]
    out["archives"][b["id"]] = {"path": p, "exists": os.path.exists(p), "bytes": os.path.getsize(p) if os.path.exists(p) else None}
for s in api("/backup-storages", tok):
    try:
        pth = s["path"]
        while not os.path.exists(pth): pth = os.path.dirname(pth)  # the API measures the parent while the directory is not made yet
        v = os.statvfs(pth); out["storages"][s["id"]] = {"total_gb": v.f_blocks * v.f_frsize // 10**9, "avail_gb": v.f_bavail * v.f_frsize // 10**9, "path": pth}
    except OSError as e:
        out["storages"][s["id"]] = {"error": str(e)}
try:
    t = subprocess.run(["apt", "list", "--upgradable"], capture_output=True, text=True, timeout=60).stdout
    out["upgradable"] = sorted(l.split("/")[0] for l in t.splitlines() if "/" in l and "upgradable" in l)
except Exception as e:
    out["upgradable_error"] = str(e)
out["reboot_required_file"] = os.path.exists("/var/run/reboot-required")
print(json.dumps(out))
