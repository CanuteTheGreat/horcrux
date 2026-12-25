#!/usr/bin/env python3
"""Container half of the save-state end to end test (runs INSIDE the
privileged sibling of guest_state_ct_e2e.sh; real LXC, real API).

 A. WITHOUT CRIU: the node reports CRIU unavailable and each container's
    "state can't be saved" reason; a manual save is refused (the container keeps
    running); the HOST SHUTDOWN path falls back to a clean shutdown with the
    reason recorded, and the BOOT path starts the container again (start action
    Resume-if-running + the shutdown manifest).
 B. WITH CRIU (`criu check` passing): Save state checkpoints the container
    (it stops), Resume restores it - the same process keeps counting with the
    same PID - and the same through the host shutdown / boot paths. When
    `criu check` fails on this runner the half is SKIPPED, loudly, after
    checking that the API shows the reason CRIU reports. On a nested node
    (this sibling is a container: its cgroup-namespace root has controllers
    enabled, so LXC cannot move CRIU into its base cgroup) the API runs
    lxc-checkpoint from its own fresh cgroup with lxc.cgroup.relative=1 and the
    round trip is real; only a host kernel whose CRIU cannot dump a fresh
    network namespace (fallback tunnel devices such as erspan0 when ip_gre is
    loaded) skips the round trip, loudly, after the cgroup escape has passed.
"""
import json
import os
import re
import subprocess
import sys
import time
import urllib.error
import urllib.request
import ssl

API = "https://127.0.0.1:8006/api"
CTX = ssl._create_unverified_context()
LXC_PATH = os.environ["HORCRUX_LXC_PATH"]
TOKEN = [None]


def log(m):
    print(f"[gs-ct-e2e] {m}", flush=True)


def fail(m):
    log(f"FAIL: {m}")
    subprocess.run("tail -60 /tmp/api.log", shell=True)
    sys.exit(1)


def check(c, m):
    if not c:
        fail(m)
    log(f"ok: {m}")


def req(method, path, body=None, expect=200, timeout=900):
    data = None if body is None else json.dumps(body).encode()
    r = urllib.request.Request(API + path, data=data, method=method)
    r.add_header("Content-Type", "application/json")
    if TOKEN[0]:
        r.add_header("Authorization", "Bearer " + TOKEN[0])
    # /lxc/templates* talks to the real internet (images.linuxcontainers.org); its
    # transient 5xx (run 16260: catalog 503) must not fail the run: retry with backoff.
    upstream = path.startswith("/lxc/templates")
    for attempt in range(6):
        try:
            with urllib.request.urlopen(r, timeout=timeout, context=CTX) as resp:
                status, text = resp.status, resp.read().decode()
        except urllib.error.HTTPError as e:
            status, text = e.code, e.read().decode()
        if upstream and status in (500, 502, 503, 504) and attempt < 5:
            log(f"transient upstream error {status} on {method} {path}, retry {attempt + 1}/5")
            time.sleep(10 * (attempt + 1))
            continue
        break
    if expect is not None and status != expect:
        fail(f"{method} {path} -> {status} (expected {expect}): {text[:600]}")
    try:
        return status, json.loads(text) if text else None
    except ValueError:
        return status, text


def sh(cmd, rc_ok=False):
    p = subprocess.run(cmd, shell=True, capture_output=True, text=True, executable="/bin/bash")
    if p.returncode != 0 and not rc_ok:
        fail(f"`{cmd}` -> {p.returncode}: {p.stderr.strip()} {p.stdout.strip()}")
    return (p.stdout + p.stderr).strip()


def exec_ct(ct, cmd):
    _, b = req("POST", f"/containers/{ct}/exec", {"command": ["sh", "-c", cmd]})
    return b["output"].strip()


def state(ct):
    return sh(f"lxc-info -P {LXC_PATH} -n {ct} -s", rc_ok=True)


def wait_for(desc, fn, timeout=120):
    end = time.time() + timeout
    while time.time() < end:
        try:
            v = fn()
            if v:
                return v
        except Exception:  # noqa: BLE001
            pass
        time.sleep(2)
    fail(f"timed out waiting for {desc}")


def guest(ct):
    _, o = req("GET", "/nodes/guest-power")
    return next(g for g in o["guests"] if g["id"] == ct), o


def host_stop():
    return sh(". /tmp/env.sh; horcrux-api guests stop")


def reboot_host():
    sh("echo boot-$RANDOM$RANDOM > /tmp/gsct-data/bootid; bash /tmp/start-api.sh")
    login()


def login():
    _, b = req("POST", "/auth/login", {"username": "admin", "password": "admin"})
    TOKEN[0] = b.get("ticket") or b.get("token")


def counter_start(ct):
    # setsid: a process started through exec (lxc-attach) otherwise keeps the attach helper's session, whose
    # leader is outside the container's pid namespace, and CRIU refuses the dump ("A session leader of N is
    # outside of its pid namespace"). Real container services have their session inside; so does this one now.
    # The loop records its own PID: `pgrep -f 'while :'` also matches the exec wrapper shell (lower PID, gone
    # a second later), which made the "same PID restored" check depend on how PIDs happen to be numbered.
    # A counter from an earlier step may still be running (the restored one): stop it first, by its recorded PID, or
    # two loops write the same /tmp/count and which one wrote last decides a "count >= c0" check (6.8 colo runs,
    # run 57428/57432: the old loop was at 17, the new one at 8, both alive and both restored correctly).
    # `echo > file` empties the file first: a read in that instant got "" (run 60533); write beside it and rename.
    exec_ct(ct, "[ -f /tmp/counter.pid ] && kill $(cat /tmp/counter.pid) 2>/dev/null; rm -f /tmp/counter.pid /tmp/count; sleep 1; true")
    exec_ct(ct, "setsid nohup sh -c 'echo $$ > /tmp/counter.pid; i=0; while :; do i=$((i+1)); echo $i > /tmp/count.new; mv /tmp/count.new /tmp/count; sleep 1; done' </dev/null >/dev/null 2>&1 &"
                " sleep 1")
    time.sleep(4)
    return exec_ct(ct, "cat /tmp/counter.pid"), int(exec_ct(ct, "cat /tmp/count"))


login()
log("--- setup: alpine template + a privileged container (CRIU can't dump user-namespaced ones) with the checkpoint feature (no console/ttys)")
_, cat = req("GET", "/lxc/templates/catalog?arch=amd64")
rel = max([e for e in cat if e["distro"] == "alpine" and e["variant"] == "default"
           and re.fullmatch(r"\d+\.\d+", e["release"])], key=lambda e: tuple(int(x) for x in e["release"].split(".")))["release"]
req("POST", "/lxc/templates", {"distro": "alpine", "release": rel})
req("POST", "/containers", {"id": "gsct", "name": "gsct", "runtime": "lxc", "memory": 256, "cpus": 1,
                            "rootfs": f"alpine/{rel}", "status": "stopped", "lxc": {"unprivileged": False, "features": {"checkpoint": True}}})
req("POST", "/containers/gsct/start", {})
pid, c0 = counter_start("gsct")
log(f"counter pid {pid} at {c0}")

log("=== A. without CRIU: graceful fallback with a reason")
# a CI node has no encrypted storage: allow plain saves so the CRIU reason is the one reported
_g, _ov = guest("gsct")
req("PUT", "/nodes/guest-power", {**_ov["node"], "save_encryption": "allow_unencrypted"})
g, ov = guest("gsct")
check(not ov["capabilities"]["criu"]["available"], "node reports CRIU unavailable")
check(g["can_save"] is False and "CRIU" in (g["save_blocker"] or ""), f"guest shows why state can't be saved: {g['save_blocker']}")
st, b = req("POST", "/containers/gsct/save-state", {}, expect=None)
check(st >= 400 and "CRIU" in json.dumps(b), f"manual save refused with the reason ({st})")
check("RUNNING" in state("gsct"), "container keeps running after the refused save")
req("PUT", "/nodes/guest-power", {**ov["node"], "stop_action": "save", "start_action": "resume_if_running", "save_encryption": "allow_unencrypted"})
out = host_stop()
log("guests stop:\n  " + out.replace("\n", "\n  "))
check("shutdown container gsct" in out and "CRIU" in out, "host shutdown: clean shutdown fallback, reason printed")
check("STOPPED" in state("gsct"), "container is stopped")
g, _ = guest("gsct")
check(g["saved"] is None and g["last_result"]["action"] == "shutdown" and "CRIU" in g["last_result"]["message"],
      "UI data: no saved state, last result = shutdown with the CRIU warning")
reboot_host()
wait_for("container started by the boot path", lambda: "RUNNING" in state("gsct"))
check(True, "boot path started the container again (it was running when the host went down)")
check(exec_ct("gsct", "ps | grep '[w]hile :' >/dev/null && echo running || echo none") == "none",
      "it is a fresh start (the counter process is gone: nothing was resumed)")

log("=== B. with CRIU")
sh("DEBIAN_FRONTEND=noninteractive apt-get install -y -qq criu >/dev/null", rc_ok=True)
chk = sh("criu check", rc_ok=True)
log("criu check: " + chk.replace("\n", " | ")[:300])
if "Looks good" not in chk:
    time.sleep(32)  # the API caches its CRIU probe for 30 s
    g, ov = guest("gsct")
    check(not ov["capabilities"]["criu"]["available"] and ov["capabilities"]["criu"]["error"], "API reports CRIU's own failure")
    log("SKIP: CRIU cannot run on this runner (kernel/container lacks checkpoint-restore); the real "
        "checkpoint/restore half is not exercised here. The fallback half above ran for real.")
    req("POST", "/containers/gsct/stop", {})
    req("DELETE", "/containers/gsct", None, expect=204)
    sys.exit(0)
time.sleep(32)
g, ov = guest("gsct")
check(ov["capabilities"]["criu"]["available"], f"API sees CRIU ({ov['capabilities']['criu']})")
if not g["can_save"] and "cgroup namespace" in (g["save_blocker"] or ""):
    # This sibling is a container: LXC moves CRIU into its base cgroup (PID 1's, minus /init.scope) before
    # every checkpoint AND restore, and here that is a non-root cgroup with controllers enabled, which the
    # kernel refuses (EBUSY). Only reachable with HORCRUX_LXC_SPAWN_CGROUP=0 (fresh-cgroup mode off): the
    # API must say so up front instead of failing half way.
    log(f"nested node: {g['save_blocker']}")
    st, b = req("POST", "/containers/gsct/save-state", {}, expect=None)
    check(st == 422 and "cgroup namespace" in json.dumps(b), f"save refused up front with that reason ({st})")
    check("RUNNING" in state("gsct"), "the container keeps running after the refused save")
    out = host_stop()
    check("shutdown container gsct" in out and "cgroup namespace" in out,
          "host shutdown: clean shutdown fallback with the cgroup reason")
    check("STOPPED" in state("gsct"), "container stopped by the fallback")
    req("DELETE", "/containers/gsct", None, expect=204)
    log("ALL GUEST-STATE CONTAINER CHECKS PASSED (nested node: CRIU present, save refused with the reason)")
    sys.exit(0)
check(g["can_save"], f"the container can save state (blocker={g['save_blocker']})")
pid, c0 = counter_start("gsct")
st, saved = req("POST", "/containers/gsct/save-state", {}, expect=None)
if st != 200 and "Unsupported link" in json.dumps(saved):
    # CRIU 4.x cannot dump a network namespace that carries the kernel's fallback tunnel devices (erspan0,
    # present once ip_gre is in the runner host's kernel), and the host sysctl that stops the kernel making them
    # (net.core.fb_tunnels_only_for_init_net) is not this sibling's to change. The cgroup escape - what this half
    # proves on a nested node - has passed (CRIU got as far as the network namespace). The counter does not
    # need the network, so CRIU is told to leave the network namespace out and the save is tried again.
    check("Failed to escape" not in json.dumps(saved), "the CRIU cgroup escape worked on this nested node")
    check("fb_tunnels_only_for_init_net" in json.dumps(saved), "the error names the sysctl that fixes it")
    log("CRIU cannot dump this runner's network namespace (fallback tunnel devices): retrying with `empty-ns net`")
    check("RUNNING" in state("gsct"), "the failed dump left the container running")
    sh("mkdir -p /etc/criu && echo 'empty-ns net' >> /etc/criu/default.conf")
    st, saved = req("POST", "/containers/gsct/save-state", {}, expect=None)
check(st == 200, f"Save state ({st} {json.dumps(saved)[:300]})")
check("STOPPED" in state("gsct"), "container stopped by the checkpoint")
g, _ = guest("gsct")
check(g["saved"] and g["saved"]["size_bytes"] > 0, "guest list shows Saved with a size")
req("POST", "/containers/gsct/resume-state", {})
check("RUNNING" in state("gsct"), "Resume: running again")
check(exec_ct("gsct", "cat /tmp/counter.pid") == pid and exec_ct("gsct", f"test -d /proc/{pid} && echo y") == "y", "same process (same PID) restored")
c1 = wait_for(f"the restored counter to count past {c0}", lambda: (lambda n: n if n > c0 else 0)(int(exec_ct("gsct", "cat /tmp/count"))), timeout=60)
check(c1 > c0, f"the counter continued from its saved value ({c0} -> {c1}), it did not restart")
check(guest("gsct")[0]["saved"] is None, "saved state consumed")
log("--- host shutdown / boot with CRIU")
pid, c0 = counter_start("gsct")
out = host_stop()
log("guests stop:\n  " + out.replace("\n", "\n  "))
check("saved container gsct" in out, "host shutdown saved the container")
reboot_host()
wait_for("container resumed by the boot path", lambda: "RUNNING" in state("gsct"))
check(exec_ct("gsct", "cat /tmp/counter.pid") == pid, "boot path resumed the same process")
# The PID file alone proves nothing (it lives in the rootfs): the process must be alive and still counting.
check(exec_ct("gsct", f"test -d /proc/{pid} && echo y") == "y", "the restored process is alive")
c1 = wait_for(f"the resumed counter to count past {c0}", lambda: (lambda n: n if n > c0 else 0)(int(exec_ct("gsct", "cat /tmp/count"))), timeout=60)
check(c1 > c0, f"counter continued across the host shutdown/boot ({c0} -> {c1})")
req("POST", "/containers/gsct/stop", {})
req("DELETE", "/containers/gsct", None, expect=204)
log("ALL GUEST-STATE CONTAINER CHECKS PASSED")
