#!/usr/bin/env python3
"""populate.py URL PWFILE [--vms 20]: create exactly 20 guests through the real API (all VMs: the node container has no
container runtime). Mix: 11 running (QEMU TCG, 64-256 MiB, no OS), 2 paused, 7 stopped 2 are on the extra directory pool "bulk".
NOTE: no honest recorded start failure could be made (missing disk -> 422 before start; corrupt/truncated disk, huge -m and kill -9 leave last-exit empty). Idempotent: skips ids that exist. Prints a JSON summary."""
import json, os, ssl, sys, time, urllib.request, urllib.error
URL, PW = sys.argv[1].rstrip("/"), open(sys.argv[2]).read().strip()
CTX = ssl._create_unverified_context()
def call(m, p, body=None, tok=None, ok=(200, 201, 204)):
    h = {"Content-Type": "application/json"}
    if tok: h["Authorization"] = "Bearer " + tok
    r = urllib.request.Request(URL + "/api" + p, method=m, headers=h, data=json.dumps(body).encode() if body is not None else None)
    try:
        with urllib.request.urlopen(r, context=CTX, timeout=120) as x:
            raw = x.read(); return x.status, (json.loads(raw) if raw else None)
    except urllib.error.HTTPError as e:
        return e.code, e.read().decode()[:300]
s, v = call("POST", "/auth/login", {"username": "admin", "password": PW}); tok = v["ticket"]
pools = {}
for name in ("fast", "bulk"):
    path = f"/data/pool-{name}"; os.makedirs(path, exist_ok=True) if os.path.isdir("/data") else None
    s, v = call("POST", "/storage/pools", {"name": name, "storage_type": "directory", "path": path}, tok)
    pools[name] = (s, v if s >= 300 else v.get("id"))
names = ["web-01","web-02","db-primary","db-replica","cache-01","mail","build-runner","monitoring","dns-01","vpn-gw",
         "win11-desktop","files","git","ci-agent","staging-app","backup-target","media","iot-hub","test-bed","old-erp"]
plan = []  # (name, want)
want = ["run"]*11 + ["pause"]*2 + ["stop"]*7
for i, (n, w) in enumerate(zip(names, want)):
    plan.append((n, w))
failer = "old-erp"
made = {}
for i, (n, w) in enumerate(plan):
    mem = [64, 96, 128, 192, 256][i % 5]
    body = {"id": f"g{i+1:02d}", "name": n, "hypervisor": "qemu", "architecture": "x86_64", "cpus": 1 + i % 2, "memory": mem,
            "disk_size": 1, "status": "stopped"}
    if n in ("backup-target", "media") and isinstance(pools["bulk"][1], str):
        body["disks"] = [{"path": "", "size_gb": 1, "disk_type": "virtio", "cache": "", "pool": pools["bulk"][1]}]
    s, v = call("POST", "/vms", body, tok)
    made[n] = (body["id"], s)
res = {"pools": {k: v[0] for k, v in pools.items()}, "created": sum(1 for x in made.values() if x[1] in (200, 201)), "states": {}}
for n, w in plan:
    gid = made[n][0]
    if w == "stop": continue
    s, v = call("POST", f"/vms/{gid}/start", None, tok); res["states"][n] = ("start", s)
    if w == "pause":
        time.sleep(2); s, v = call("POST", f"/vms/{gid}/pause", None, tok); res["states"][n] = ("pause", s, v if s >= 300 else "")
time.sleep(5)
s, vms = call("GET", "/vms", None, tok)
cnt = {}
for v in vms: cnt[v["status"]] = cnt.get(v["status"], 0) + 1
res["total"] = len(vms); res["by_status"] = cnt
print(json.dumps(res, indent=1))
