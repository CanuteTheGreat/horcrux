#!/usr/bin/env python3
"""Driven by nas_zfs_auto_e2e.sh inside node A. Prints `ok - <what>` per check and `PROOF <key> true` lines.
Real ZFS: pools PA (source), PC (a second pool of this node), PB (on node B, reached over ssh)."""
import json, os, re, sqlite3, ssl, subprocess, sys, time, urllib.error, urllib.request

API = "https://127.0.0.1:8006/api"
CTX = ssl.create_default_context(); CTX.check_hostname = False; CTX.verify_mode = ssl.CERT_NONE
PA, PB, PC, NODEB = (os.environ[k] for k in ("PA", "PB", "PC", "NODEB"))
TOKEN = None


def call(method, path, body=None, ok=(200, 201, 202, 204)):
    data = None if body is None else json.dumps(body).encode()
    req = urllib.request.Request(API + path, data=data, method=method)
    req.add_header("Content-Type", "application/json")
    if TOKEN:
        req.add_header("Authorization", "Bearer " + TOKEN)
    try:
        with urllib.request.urlopen(req, context=CTX, timeout=120) as r:
            status, text = r.status, r.read().decode()
    except urllib.error.HTTPError as e:
        status, text = e.code, e.read().decode()
    if ok is not None and status not in ok:
        raise SystemExit(f"FAIL {method} {path} -> {status}: {text}")
    try:
        return status, json.loads(text) if text else None
    except ValueError:
        return status, text


def check(cond, what):
    if not cond:
        raise SystemExit("FAIL " + what)
    print("ok -", what, flush=True)


def proof(key, cond, what):
    check(cond, what)
    print(f"PROOF {key} true", flush=True)


def sh(cmd, check_rc=True):
    r = subprocess.run(cmd, shell=True, capture_output=True, text=True)
    if check_rc and r.returncode != 0:
        raise SystemExit(f"FAIL `{cmd}` -> {r.returncode}: {r.stderr.strip()}")
    return r.stdout


def on_b(cmd, check_rc=True):
    return sh(f"ssh -o BatchMode=yes -o StrictHostKeyChecking=accept-new root@{NODEB} {json.dumps(cmd)}", check_rc)


def remount(ds, run=None):
    """(Re)mount ds and its children: replication receives with -u, so nothing is mounted."""
    run = run or sh
    names = run(f"zfs list -H -t filesystem -o name -r {ds}").split()
    for d in reversed(names):
        run(f"zfs umount {d} 2>/dev/null || true", check_rc=False)
    # Only this dataset tree: `zfs mount -a` also walks every other pool on the host (stale
    # pools of earlier lanes in the same kernel answer "mountpoint or dataset is busy").
    for d in names:  # parents first
        run(f"zfs mount {d}")


def wait(what, fn, secs=120, every=2):
    end = time.time() + secs
    last = None
    while time.time() < end:
        last = fn()
        if last:
            return last
        time.sleep(every)
    raise SystemExit(f"FAIL timeout waiting for {what} (last: {last})")


def snaps(ds, prefix="", node_b=False):
    run = on_b if node_b else sh
    out = run(f"zfs list -H -t snapshot -d 1 -o name {ds} 2>/dev/null || true", check_rc=False)
    return [l.split("@", 1)[1] for l in out.split() if "@" in l and l.split("@", 1)[1].startswith(prefix)]


def task_state(tid):
    return call("GET", f"/nas/replication/tasks/{tid}")[1]


def run_task_and_wait(tid, expect="success"):
    before = len(call("GET", f"/nas/replication/tasks/{tid}/history")[1])
    st, r = call("POST", f"/nas/replication/tasks/{tid}/run")
    check(r["status"] == "started" and isinstance(r["history_id"], int), "run answers started with a history id")
    def done():
        h = call("GET", f"/nas/replication/tasks/{tid}/history")[1]
        return h[0] if len(h) > before and h[0]["status"] != "running" else None
    h = wait("the replication run to end", done, 180)
    check(h["status"] == expect, f"replication run ended {expect} (got {h['status']}: {h.get('error_message')})")
    return h, task_state(tid)


# ---------------------------------------------------------------- login
_, r = call("POST", "/auth/login", {"username": "admin", "password": "admin"}, ok=(200,))
TOKEN = r.get("ticket") or r.get("token")

# ---------------------------------------------------------------- data
sh(f"zfs create {PA}/data && zfs create {PA}/data/sub && zfs create {PA}/other")
sh(f"echo one > /{PA}/data/f1 && echo sub1 > /{PA}/data/sub/s1")
sh(f"zfs snapshot -r {PA}/data@keepme")            # a snapshot nobody's policy made
POL = "hxe"

# ---------------------------------------------------------------- policy: create / list / edit / delete, refusals
st, r = call("POST", "/nas/snapshot-policies", {"name": "bad", "dataset": "tank/$(x)"}, ok=(400, 422))
check(st in (400, 422), "a dataset that is not a ZFS path is refused")
st, r = call("POST", "/nas/snapshot-policies", {"name": "bad", "dataset": f"{PA}/data", "schedule": "every day"}, ok=(400, 422))
check(st in (400, 422), "a schedule that is not cron is refused")
st, pol = call("POST", "/nas/snapshot-policies", {
    "name": "e2e-data", "dataset": f"{PA}/data", "recursive": True, "schedule": "* * * * *",
    "retention": {"count": 3}}, ok=(200, 201))
pid = pol["id"]
# the policy was created at an arbitrary second: set its prefix through an edit, which is also the edit test
st, pol = call("PUT", f"/nas/snapshot-policies/{pid}", {"prefix": POL})
check(pol["prefix"] == POL and pol["retention"]["count"] == 3 and pol["dataset"] == f"{PA}/data", "edit changes the prefix and keeps the rest")
st, dup = call("POST", "/nas/snapshot-policies", {"name": "e2e-data", "dataset": f"{PA}/other"}, ok=(409,))
check(st == 409, "a second policy with the same name is a conflict, not a 500")
st, scrap = call("POST", "/nas/snapshot-policies", {"name": "scrap", "dataset": f"{PA}/other"})
lst = call("GET", "/nas/snapshot-policies")[1]
check({p["name"] for p in lst} == {"e2e-data", "scrap"}, "list shows both policies")
call("DELETE", f"/nas/snapshot-policies/{scrap['id']}")
check([p["name"] for p in call("GET", "/nas/snapshot-policies")[1]] == ["e2e-data"], "delete removes it")
st, _ = call("GET", f"/nas/snapshot-policies/{scrap['id']}", ok=(404,))
check(st == 404, "a deleted policy is 404")

# ---------------------------------------------------------------- policy runs ON ITS SCHEDULE (no manual call)
def first_scheduled():
    p = call("GET", f"/nas/snapshot-policies/{pid}")[1]
    return p if p["last_status"] == "success" else None
p = wait("the schedule to run the policy", first_scheduled, 150, 3)
made = snaps(f"{PA}/data", POL + "-")
check(len(made) >= 1, "the scheduled run made snapshots with the policy prefix")
check(p["last_created"] == 1 and p["last_run"] and "created" in p["last_message"], "the policy row shows the last result")
proof("snapshot_policy_runs", len(snaps(f"{PA}/data/sub", POL + "-")) >= 1,
      "the recursive snapshot also exists on the child dataset (created by the schedule)")

# stop the schedule so the rest is exact; a manual run is the same code path as the scheduled one
call("PUT", f"/nas/snapshot-policies/{pid}", {"enabled": False})
# a held old policy snapshot, which retention must never destroy
sh(f"zfs snapshot {PA}/data@{POL}-19990101-000000 && zfs hold hx-e2e {PA}/data@{POL}-19990101-000000")
sh(f"zfs snapshot {PA}/data@{POL}x-20200101-000000")   # another policy's prefix (hxex): not ours
for i in range(6):
    st, _ = call("POST", f"/nas/snapshot-policies/{pid}/run")
    wait("manual policy run", lambda: not call("GET", f"/nas/snapshot-policies/{pid}")[1]["running"], 60, 0.5)
    time.sleep(1.1)
p = call("GET", f"/nas/snapshot-policies/{pid}")[1]
check(p["last_status"] == "success", f"manual runs succeed ({p['last_message']})")
mine = [s for s in snaps(f"{PA}/data", POL + "-") if re.match(rf"{POL}-\d", s)]
non_held = [s for s in mine if not s.startswith(f"{POL}-1999")]
check(len(non_held) == 3, f"retention keeps the newest 3 of the policy's snapshots (has {non_held})")
sub_non_held = [s for s in snaps(f"{PA}/data/sub", POL + "-") if not s.startswith(f"{POL}-1999")]
check(len(sub_non_held) == 3, "the child dataset is pruned too")
check(f"{POL}-19990101-000000" in mine, "a held snapshot survives retention")
check(f"{POL}x-20200101-000000" in snaps(f"{PA}/data"), "another prefix's snapshot is not touched")
check("keepme" in snaps(f"{PA}/data"), "a manual snapshot is not touched")
proof("snapshot_prune_runs", p["last_pruned"] >= 1, "the policy row reports what retention destroyed")

# ---------------------------------------------------------------- replication to a second pool of this node
st, bad = call("POST", "/nas/replication/tasks", {"name": "bad", "source_dataset": f"{PA}/data", "target_dataset": "nopool"}, ok=(400, 422))
check(st in (400, 422), "a destination that is not below a pool is refused")
st, t1 = call("POST", "/nas/replication/tasks", {
    "name": "e2e-local", "source_dataset": f"{PA}/data", "target_dataset": f"{PC}/copy", "schedule": ""}, ok=(200, 201))
check(t1["transport"] == "local" and t1["target_host"] is None and t1["schedule"] in (None, ""), "empty target host = this node; empty schedule = manual")
h, t = run_task_and_wait(t1["id"])
check(t["last_status"] == "success" and t["last_message"].startswith("full"), f"first run is a full send ({t['last_message']})")
# A global `zfs mount -a` would also bring this unrelated filesystem back online (75540).
sh(f"zfs unmount {PA}/other")
remount(f"{PC}/copy")
check(sh(f"zfs get -H -o value mounted {PA}/other").strip() == "no",
      "remount leaves unrelated filesystems offline")
check(open(f"/{PC}/copy/f1").read().strip() == "one" and open(f"/{PC}/copy/sub/s1").read().strip() == "sub1",
      "the destination pool has the data, children included")
sh(f"echo two > /{PA}/data/f2")
h, t = run_task_and_wait(t1["id"])
check(t["last_message"].startswith("incremental") and h["bytes_transferred"] > 0, f"second run is incremental ({t['last_message']})")
remount(f"{PC}/copy")
check(open(f"/{PC}/copy/f2").read().strip() == "two", "the new file arrived")
tag1 = "hxrepl-" + t1["id"].replace("-", "")[:8]
check(len(snaps(f"{PA}/data", tag1)) == 1, "the source keeps one replication snapshot (the next base)")
check(len(snaps(f"{PC}/copy", tag1)) == 2, "the destination keeps its history")
check(t["last_run"] and t["last_snapshot"] and t["last_bytes"] is not None, "the task row shows run, snapshot and bytes")
proof("replication_local", True, "replication to a second pool: full, then incremental")

# a failing run says why and leaves nothing behind
st, t2 = call("POST", "/nas/replication/tasks", {
    "name": "e2e-missing", "source_dataset": f"{PA}/nothere", "target_dataset": f"{PC}/x", "schedule": ""})
h, t = run_task_and_wait(t2["id"], expect="failed")
check(t["last_status"] == "failed" and "nothere" in t["last_message"], f"a failed run shows its reason ({t['last_message']})")
check(h["error_message"] and not snaps(f"{PA}/other", "hxrepl-"), "the failure is in the history")

# ---------------------------------------------------------------- replication over ssh to node B
st, t3 = call("POST", "/nas/replication/tasks", {
    "name": "e2e-ssh", "source_dataset": f"{PA}/data", "target_host": NODEB, "target_dataset": f"{PB}/copy",
    "ssh_key": "/root/.ssh/id_ed25519", "schedule": "", "rate_limit_kbps": 100000})
check(t3["transport"] == "ssh" and t3["target_host"] == NODEB, "a target host makes it an ssh task")
h, t = run_task_and_wait(t3["id"])
check(t["last_message"].startswith("full"), f"ssh: first run is a full send ({t['last_message']})")
remount(f"{PB}/copy", on_b)
check(on_b(f"cat /{PB}/copy/f2").strip() == "two" and on_b(f"cat /{PB}/copy/sub/s1").strip() == "sub1", "node B has the data (read over ssh)")
sh(f"echo three > /{PA}/data/f3")
h, t = run_task_and_wait(t3["id"])
check(t["last_message"].startswith("incremental"), f"ssh: second run is incremental ({t['last_message']})")
remount(f"{PB}/copy", on_b)
check(on_b(f"cat /{PB}/copy/f3").strip() == "three", "the new file arrived on node B")
tag3 = "hxrepl-" + t3["id"].replace("-", "")[:8]
# (a -R stream also carries the snapshots the dataset already had: the first task's, the policy's ...)
check(len(snaps(f"{PB}/copy", tag3, node_b=True)) == 2, "node B keeps the replication snapshots")
proof("replication_ssh", True, "replication over ssh to a second node: full, then incremental")

# an unreachable node fails with the reason
st, t4 = call("POST", "/nas/replication/tasks", {
    "name": "e2e-down", "source_dataset": f"{PA}/data", "target_host": "node-that-is-not-there.invalid", "target_dataset": f"{PB}/x", "schedule": ""})
h, t = run_task_and_wait(t4["id"], expect="failed")
check(t["last_message"], f"an unreachable node is a failed run with a message ({t['last_message'][:80]})")

# the replication schedule runs too
call("PUT", f"/nas/replication/tasks/{t3['id']}", {"schedule": "* * * * *"})
def sched_row():
    hh = call("GET", f"/nas/replication/tasks/{t3['id']}/history")[1]
    return next((x for x in hh if x["trigger"] == "schedule" and x["status"] != "running"), None)
row = wait("the replication schedule", sched_row, 150, 3)
check(row["status"] == "success", "a scheduled replication run succeeded")
call("PUT", f"/nas/replication/tasks/{t3['id']}", {"schedule": "", "enabled": False})

# ---------------------------------------------------------------- the rows outlive a restart, and every statement worked
sh("kill $(cat /tmp/iso/api.pid); sleep 2; bash /tmp/iso/start-api.sh")
_, r = call("POST", "/auth/login", {"username": "admin", "password": "admin"}, ok=(200,))
TOKEN = r.get("ticket") or r.get("token")
check(len(call("GET", "/nas/snapshot-policies")[1]) == 1 and len(call("GET", "/nas/replication/tasks")[1]) == 4,
      "policies and tasks are still there after a restart")
t = task_state(t3["id"])
check(t["last_status"] == "success" and t["last_message"], "the last result is still there")
call("DELETE", f"/nas/replication/tasks/{t4['id']}")
call("DELETE", f"/nas/replication/tasks/{t3['id']}")
call("DELETE", f"/nas/replication/tasks/{t2['id']}")
call("DELETE", f"/nas/replication/tasks/{t1['id']}")
check(call("GET", "/nas/replication/tasks")[1] == [], "delete removes the tasks")
db = sqlite3.connect("/tmp/iso/horcrux.db")
check(db.execute("select count(*) from nas_replication_history").fetchone()[0] == 0, "a deleted task's history goes with it")
log = open("/tmp/iso/api.log").read()
check("Internal API error" not in log, "no 'Internal API error' in the server log during all of this")
call("DELETE", f"/nas/snapshot-policies/{pid}")
sh(f"zfs release hx-e2e {PA}/data@{POL}-19990101-000000")
print("ALL OK", flush=True)
