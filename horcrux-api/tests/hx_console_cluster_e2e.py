#!/usr/bin/env python3
"""Horcrux Console in a cluster, phase C4 (driven by hx_console_cluster_e2e.sh).

Three Horcrux nodes and a client; the clients only ever use the cluster's
floating address (VIP). Two clients watch the same guest the whole time: the
desktop client (horcrux-console, headless; its core is the one the Android
and iOS apps run) and the web client in Chromium as an Android phone (the
page every browser, phone and tablet uses).

 1. Cluster: node1 creates it, node2/node3 join. The console endpoint (VIP)
    is set on node2 and pushed to every member; exactly one node holds the
    address (node1, the lowest name), visible in `ip addr` and in every
    node's GET /api/cluster/console-endpoint; ARP on the client resolves it.
 2. Redirect to the owning node: an HA guest runs on node2. Both clients
    open it through the VIP (held by node1): the session runs on node2 (its
    session list, not node1's), the media goes to node2 directly.
 3. FAILOVER of the guest's node: node2 is killed (node3 is in maintenance).
    HA restarts the guest on node1; both clients lose the session and
    re-establish it on node1 by themselves, with their resume grant, and
    show pictures again; node1 audits "console session resumed".
 4. FAILOVER of the node holding the VIP AND the guest: node2 comes back
    (it does not take the VIP: sticky), then node1 is killed. node2 takes
    the VIP (gratuitous ARP), HA restarts the guest on node2, both clients
    resume through the VIP on node2, where the user never signed in.
    node1 returns and does not take the VIP back.
 5. MIGRATION: a second guest on node1, opened by a desktop client through
    the VIP, is live-migrated to node3; the client resumes on node3.
 6. A session an administrator stops cannot be resumed: its grant is
    revoked on every node (the client gets 403 and stops).
 7. A forged/expired grant is refused (403) and audited.
"""
import json
import os
import subprocess
import time

N = {k: os.environ[f"N{k}"] for k in (1, 2, 3)}
IPS = {k: os.environ[f"IP{k}"] for k in (1, 2, 3)}
NET = os.environ["NET"]
CLIENT = os.environ["CLIENT"]
VIP_CIDR = os.environ["VIP"]
VIP = VIP_CIDR.split("/")[0]
OUT = os.environ.get("HXCC_OUT", "/tmp/hxcc-e2e")
NAME = {k: f"node{k}" for k in (1, 2, 3)}
VM = "hxc-ha"
MVM = "hxc-mig"
BASE = f"https://{VIP}:8006"
RESULTS = {}


def log(m):
    print(m, flush=True)


def check(c, what):
    if c:
        log(f"  ok: {what}")
    else:
        log(f"  FAIL: {what}")
        raise SystemExit(f"check failed: {what}")


def dexec(container, cmd, ok=True, timeout=120):
    r = subprocess.run(["docker", "exec", container, "bash", "-c", cmd], capture_output=True, text=True,
                       timeout=timeout)
    if ok and r.returncode != 0:
        raise SystemExit(f"{container}: {cmd}: {r.stderr}{r.stdout}")
    return r.stdout.strip()


def sh(k, cmd, ok=True):
    return dexec(N[k], cmd, ok)


def api(k, method, path, body=None):
    args = ["docker", "exec", N[k], "python3", "/hx/hx_node.py", "api", method, path]
    if body is not None:
        args.append(json.dumps(body))
    r = subprocess.run(args, capture_output=True, text=True)
    if r.returncode != 0:
        raise SystemExit(f"node{k} {method} {path}: {r.stderr}")
    out = json.loads(r.stdout)
    return out["status"], out["body"]


def public(k, path, body):
    """POST without a sign-in (the resume endpoints), from node k's shell."""
    code = ("import json,ssl,sys,urllib.request,urllib.error;c=ssl._create_unverified_context();"
            f"r=urllib.request.Request('https://{IPS[k]}:8006/api{path}',data=sys.stdin.read().encode(),"
            "method='POST',headers={'Content-Type':'application/json'})\n"
            "try:\n  x=urllib.request.urlopen(r,context=c,timeout=30);print(x.status);print(x.read().decode())\n"
            "except urllib.error.HTTPError as e:\n  print(e.code);print(e.read().decode())")
    r = subprocess.run(["docker", "exec", "-i", N[k], "python3", "-c", code], input=json.dumps(body),
                       capture_output=True, text=True)
    lines = r.stdout.split("\n", 1)
    st = int(lines[0]) if lines[0].strip().isdigit() else 0
    try:
        b = json.loads(lines[1]) if len(lines) > 1 else None
    except json.JSONDecodeError:
        b = lines[1] if len(lines) > 1 else None
    return st, b


def wait(what, fn, timeout=120, every=2):
    end = time.time() + timeout
    last = None
    while time.time() < end:
        try:
            last = fn()
            if last:
                log(f"  ok: {what}")
                return last
        except SystemExit:
            raise
        except Exception as e:  # noqa: BLE001
            last = e
        time.sleep(every)
    raise SystemExit(f"timeout: {what} (last: {last})")


def alive(k):
    r = subprocess.run(["docker", "inspect", "-f", "{{.State.Running}}", N[k]], capture_output=True, text=True)
    return r.stdout.strip() == "true"


def qemu_running(k, vm=VM):
    return alive(k) and sh(k, f"pgrep -f '[q]emu-system.*{vm}' >/dev/null && echo y || echo n", ok=False) == "y"


def running_on(vm=VM, nodes=(1, 2, 3)):
    return [k for k in nodes if qemu_running(k, vm)]


def vip_holders():
    out = []
    for k in (1, 2, 3):
        if alive(k):
            addrs = sh(k, "ip -4 -o addr show | awk '{print $4}'", ok=False).split()
            if VIP_CIDR in addrs or any(a.split("/")[0] == VIP for a in addrs):
                out.append(k)
    return out


def ha_res(k, vm=VM):
    st, b = api(k, "GET", "/ha/status")
    if st != 200:
        return None
    return next((r for r in b["resources"] if r["vm_id"] == vm), None)


def sessions(k, vm=VM):
    if not alive(k):
        return []
    st, b = api(k, "GET", f"/console/{vm}/hxc/sessions")
    return b if st == 200 else []


def audit(k, needle):
    st, b = api(k, "GET", "/audit/events")
    rows = b if isinstance(b, list) else (b or {}).get("events", [])
    return [e for e in rows if needle in json.dumps(e)]


def client_sh(cmd, ok=True):
    return dexec(CLIENT, cmd, ok)


# --- clients (background processes in the client container) ---------------

def start_desktop(tag, vm, resumes):
    client_sh(f"rm -f /tmp/hxcc-{tag}.json /tmp/hxcc-{tag}.err; "
              f"(HORCRUX_PASSWORD=admin XDG_CONFIG_HOME=/nonexistent nohup horcrux-console --headless "
              f"--node {BASE} --user admin --vm {vm} --cert-sha256 {FP} "
              f"--warmup-secs 3 --hold-secs 1500 --hold-until-resumes {resumes} "
              f"> /tmp/hxcc-{tag}.json 2> /tmp/hxcc-{tag}.err &)")


def desktop_lines(tag):
    return client_sh(f"cat /tmp/hxcc-{tag}.err 2>/dev/null", ok=False)


def desktop_resumes(tag):
    return desktop_lines(tag).count("HXC resumed ")


def desktop_report(tag):
    txt = client_sh(f"cat /tmp/hxcc-{tag}.json 2>/dev/null", ok=False).strip()
    return json.loads(txt.splitlines()[-1]) if txt else None


def start_browser(tag, vm, phone=True):
    client_sh(f"rm -f /tmp/hxcc-{tag}-web.json*; (nohup /opt/pw/bin/python /usr/local/bin/hxcc-browser.py "
              f"{BASE} {vm} /tmp/hxcc-{tag}-web.json {'phone' if phone else ''} >> /tmp/hxcc-browser.log 2>&1 &)")


def browser(tag):
    txt = client_sh(f"cat /tmp/hxcc-{tag}-web.json 2>/dev/null", ok=False)
    return json.loads(txt) if txt else {}


def stop_browser(tag):
    client_sh(f"touch /tmp/hxcc-{tag}-web.json.stop")
    time.sleep(3)
    client_sh(f"mkdir -p /tmp/hxcc-shots && cp /tmp/hxcc-{tag}-web.json.*.png /tmp/hxcc-shots/ 2>/dev/null || true", ok=False)
    subprocess.run(["docker", "cp", f"{CLIENT}:/tmp/hxcc-shots/.", OUT], capture_output=True)


def make_vm(k, vm_id):
    st, b = api(k, "POST", "/vms", {
        "id": vm_id, "name": vm_id, "hypervisor": "qemu", "architecture": "x86_64", "cpus": 1, "memory": 384,
        "disk_size": 1, "status": "stopped",
        "display": {"protocol": "vnc", "video": "std", "sound": "none"},
        "hardware": {"nets": [], "cdrom": "/var/lib/hx/images/alpine-virt.iso", "boot": ["cdrom", "disk"]},
    })
    check(st in (200, 201), f"{vm_id} created on node{k} ({st} {b if st >= 300 else ''})")
    st, b = api(k, "GET", f"/vms/{vm_id}")
    d0 = b["disks"][0]["path"] if b.get("disks") else ""
    check(d0.startswith("/shared/vms/"), f"{vm_id}: disk on shared storage ({d0})")
    st, b = api(k, "POST", f"/vms/{vm_id}/start")
    check(st == 200, f"{vm_id} started on node{k} ({st} {b if st != 200 else ''})")
    argv = sh(k, f"ps -eo args | grep '[q]emu-system.*{vm_id}' | head -1")
    check("-display dbus,p2p=yes" in argv, f"{vm_id} runs with QEMU's D-Bus display")


def both_back(tag, prev_resumes, prev_web, node):
    """Both clients resumed (one more time than before) and show pictures
    from `node` again."""
    d = desktop_resumes(tag)
    w = browser(tag)
    return (d > prev_resumes and w.get("resumes", 0) > prev_web and w.get("state") == "connected"
            and w.get("node") == NAME[node] and (w.get("frames") or 0) > 0)


# --- 1. cluster + floating address ------------------------------------------
log("== 1. cluster, console endpoint, one holder of the floating address")
st, b = api(1, "POST", "/cluster/create", {"name": "hxcc", "address": IPS[1]})
check(st == 201, f"node1 creates the cluster ({st} {b})")
for k in (2, 3):
    st, b = api(k, "POST", "/cluster/join", {"peer": IPS[1], "username": "admin", "password": "admin", "address": IPS[k]})
    check(st == 200, f"node{k} joins ({st} {b})")


def all_online():
    for k in (1, 2, 3):
        st, nodes = api(k, "GET", "/cluster/nodes")
        if st != 200 or sorted(n["name"] for n in nodes) != ["node1", "node2", "node3"]:
            return False
        if any(n["status"].lower() != "online" for n in nodes):
            return False
    return True


wait("every node sees node1..3 online", all_online, 90)
st, b = api(2, "PUT", "/cluster/console-endpoint", {"vip": VIP_CIDR, "name": os.environ.get("HXCC_NAME", ""),
                                                    "share_certificate": True})
check(st == 200, f"console endpoint set on node2, one certificate for the cluster ({st} {b})")
FP = b["certificate_sha256"].replace(":", "").lower()
check(VIP in b["certificate_names"] and "node1" in b["certificate_names"] and IPS[3] in b["certificate_names"],
      f"the certificate names the floating address and every member ({b['certificate_names']})")
check(b.get("pushed", {}).get("node1") == "ok" and b.get("pushed", {}).get("node3") == "ok",
      f"pushed to node1 and node3 ({b.get('pushed')})")
for k in (1, 3):
    st, e = api(k, "GET", "/cluster/console-endpoint")
    check(st == 200 and e["vip"] == VIP_CIDR, f"node{k} has the floating address setting ({e.get('vip')})")
    check(e["certificate_sha256"].replace(":", "").lower() == FP, f"node{k} serves the cluster certificate")
wait("exactly one node holds the floating address: node1", lambda: vip_holders() == [1], 60)
wait("every node names node1 as the holder",
     lambda: all(api(k, "GET", "/cluster/console-endpoint")[1].get("holder") == "node1" for k in (1, 2, 3)), 30)
st, e = api(1, "GET", "/cluster/console-endpoint")
check(e["held_here"] is True and e.get("interface"), f"node1 reports it holds it on {e.get('interface')}")
mac1 = sh(1, f"cat /sys/class/net/{e['interface']}/address")
client_sh(f"curl -sk -m 5 {BASE}/api/health >/dev/null 2>&1 || true", ok=False)
neigh = client_sh(f"ip neigh show {VIP}", ok=False)
check(mac1 in neigh, f"the client resolves the floating address to node1's MAC ({neigh})")
st, b = api(1, "GET", "/health")
served = client_sh("python3 -c \"import ssl,hashlib;print(hashlib.sha256(ssl.PEM_cert_to_DER_cert("
                   f"ssl.get_server_certificate(('{VIP}',8006)))).hexdigest())\"", ok=False)
check(served == FP, f"the floating address serves the cluster certificate ({served[:16]}...)")

# --- 2. redirect to the owning node -------------------------------------------
log("== 2. a guest on node2, opened through the floating address (node1)")
make_vm(2, VM)
st, b = api(2, "POST", "/ha/groups", {"name": "g", "nodes": ["node1", "node2", "node3"], "restricted": False, "no_failback": True})
check(st in (200, 201), f"HA group ({st} {b})")
st, b = api(2, "POST", "/ha/resources", {"vm_id": VM, "group": "g", "priority": 2})
check(st == 201, f"{VM} is an HA resource ({st} {b})")
wait("node1 and node3 know the HA resource placed on node2",
     lambda: all((ha_res(k) or {}).get("current_node") == "node2" for k in (1, 3)), 60)
st, s = api(1, "GET", f"/console/{VM}/hxc/status")
check(st == 200 and s["available"] and s.get("node") == "node2", f"node1's status names node2 as the guest's node ({s})")
start_desktop("ha", VM, 2)
start_browser("ha", VM)
wait("the desktop client shows pictures (holding)", lambda: "HXC holding" in desktop_lines("ha"), 90)
wait("the web client (phone) is connected with pictures",
     lambda: browser("ha").get("state") == "connected" and (browser("ha").get("frames") or 0) > 0, 120)
first = desktop_lines("ha")
check("node=node2" in first, f"the desktop session runs on node2 ({first.strip().splitlines()[-1]})")
check(browser("ha").get("node") == "node2", f"the web session runs on node2 ({browser('ha').get('node')})")
check(len(sessions(2)) >= 2 and len(sessions(1)) == 0,
      f"node2 runs both sessions, node1 none ({len(sessions(2))}, {len(sessions(1))})")
paths = [x["stats"].get("path") for x in sessions(2)]
check(all(p == "direct" for p in paths), f"media goes to node2 directly ({paths})")
check(browser("ha").get("hasGrant"), "the web client holds a resume grant")

# --- 3. the guest's node fails ------------------------------------------------
log("== 3. node2 (the guest's node) dies: HA restarts it on node1, both clients resume")
st, b = api(3, "POST", "/nodes/maintenance", {"enabled": True, "drain": False})
check(st == 200 and b["enabled"], f"node3 in maintenance ({st})")
time.sleep(3)
t0 = time.time()
subprocess.run(["docker", "kill", N[2]], check=True, capture_output=True)
wait("HA restarted the guest on node1", lambda: running_on() == [1], 150)
wait("both clients resumed on node1 and show pictures", lambda: both_back("ha", 0, 0, 1), 240)
RESULTS["failover_owner_resume_s"] = round(time.time() - t0, 1)
w = browser("ha")
RESULTS["web_resume_ms_after_loss"] = w.get("lastResumeMs")
log(f"  failover to pictures again: {RESULTS['failover_owner_resume_s']} s after the kill "
    f"(web client: {w.get('lastResumeMs')} ms from loss to resumed)")
check(vip_holders() == [1], f"node1 still holds the floating address ({vip_holders()})")
check(len(sessions(1)) >= 2, f"node1 runs the resumed sessions ({len(sessions(1))})")
check(audit(1, "console session resumed"), "node1 audits 'console session resumed'")

# --- 4. the VIP holder and guest's node fails -----------------------------------
log("== 4. node2 returns (keeps off the VIP); node1 (VIP + guest) dies")
subprocess.run(["docker", "start", N[2]], check=True, capture_output=True)
time.sleep(2)
sh(2, "bash /hx/start-api.sh")
wait("all three nodes online again", all_online, 120)
time.sleep(6)
check(vip_holders() == [1], f"node1 keeps the floating address after node2 returned ({vip_holders()})")
check(running_on() == [1], f"only node1 runs the guest ({running_on()})")
mac2 = sh(2, f"cat /sys/class/net/{e['interface']}/address")
t0 = time.time()
subprocess.run(["docker", "kill", N[1]], check=True, capture_output=True)
wait("node2 took the floating address", lambda: vip_holders() == [2], 60)
RESULTS["vip_takeover_s"] = round(time.time() - t0, 1)
client_sh(f"curl -sk -m 5 {BASE}/api/health >/dev/null 2>&1 || true", ok=False)
neigh = client_sh(f"ip neigh show {VIP}", ok=False)
check(mac2 in neigh, f"the floating address now answers from node2's MAC ({neigh})")
check("floating address" in sh(2, "grep 'console floating address' /var/lib/hx/api.log | tail -1"),
      "node2 logged taking the address (gratuitous ARP sent)")
wait("HA restarted the guest on node2 (node3 is in maintenance)", lambda: running_on((VM), (2, 3)) == [2], 150)
wait("both clients resumed on node2 through the floating address and show pictures",
     lambda: both_back("ha", 1, 1, 2), 240)
RESULTS["failover_vip_and_owner_resume_s"] = round(time.time() - t0, 1)
log(f"  VIP holder + guest node failure to pictures again: {RESULTS['failover_vip_and_owner_resume_s']} s")
check(audit(2, "console session resumed"), "node2 audits 'console session resumed' (the user never signed in there)")
wait("the desktop client finished after its second resume", lambda: desktop_report("ha") is not None, 60)
rep = desktop_report("ha")
RESULTS["desktop"] = {k: rep.get(k) for k in ("first_node", "resumes", "frames_decoded", "frames_since_last_resume",
                                              "decode_errors", "events")}
check(rep["first_node"] == "node2" and rep["resumes"] == 2 and rep["frames_since_last_resume"] >= 5,
      f"desktop client: started on node2, resumed twice, pictures after ({rep['resumes']}, "
      f"{rep['frames_since_last_resume']} frames)")
nodes = [ev.get("node") for ev in rep["events"] if ev.get("t") == "resumed"]
check(nodes == ["node1", "node2"], f"desktop client resumed on node1, then node2 ({nodes})")
web = browser("ha")
RESULTS["web"] = {k: web.get(k) for k in ("resumes", "sessions", "frames", "lastResumeMs", "page_errors")}
check([s["node"] for s in web["sessions"]] == ["node2", "node1", "node2"],
      f"web client sessions node2 -> node1 -> node2 ({web['sessions']})")
check(not web.get("page_errors"), f"no script errors on the page ({web.get('page_errors')})")
subprocess.run(["docker", "start", N[1]], check=True, capture_output=True)
time.sleep(2)
sh(1, "bash /hx/start-api.sh")
wait("node1 back online", all_online, 120)
time.sleep(8)
check(vip_holders() == [2], f"node1 did not take the floating address back ({vip_holders()})")
check(running_on() == [2], f"no second copy of the guest ({running_on()})")

# --- 5. live migration ------------------------------------------------------------
log("== 5. a guest live-migrated to another node: the client follows it")
st, b = api(3, "POST", "/nodes/maintenance", {"enabled": False, "drain": False})
check(st == 200, "node3 leaves maintenance")
make_vm(1, MVM)
start_desktop("mig", MVM, 1)
wait("the desktop client shows the second guest (holding)", lambda: "HXC holding" in desktop_lines("mig"), 90)
check("node=node1" in desktop_lines("mig"), "its session runs on node1 (forwarded by node2, the VIP holder)")
st, job = api(1, "POST", "/migration/jobs", {"resource_type": "vm", "resource_id": MVM, "target_node": "node3",
                                            "migration_type": "live"})
check(st == 201, f"live migration to node3 started ({st} {job if st != 201 else ''})")


def job_done():
    st, jobs = api(1, "GET", "/migration/jobs")
    j = next((x for x in jobs if x["job_id"] == job["job_id"]), None)
    return j if j and j["status"] in ("completed", "failed", "cancelled") else None


j = wait("migration finished", job_done, 300)
check(j["status"] == "completed", f"migration completed ({j.get('error')})")
wait("the desktop client resumed on node3", lambda: desktop_report("mig") is not None, 180)
rep = desktop_report("mig")
nodes = [ev.get("node") for ev in rep["events"] if ev.get("t") == "resumed"]
check(nodes == ["node3"] and rep["frames_since_last_resume"] >= 5,
      f"after the migration the session runs on node3 with pictures ({nodes}, {rep['frames_since_last_resume']} frames)")
RESULTS["migration"] = {k: rep.get(k) for k in ("first_node", "resumes", "frames_since_last_resume", "events")}

# --- 6. a stopped session is not resumed -----------------------------------------------
log("== 6. an administrator stops a session: its grant is revoked cluster-wide")
web = browser("ha")
sid = web["session"]
st, _ = api(2, "DELETE", f"/console/{VM}/hxc/sessions/{sid}")
check(st == 204, f"node2 stops the web session ({st})")
wait("the web client stops instead of resuming (grant revoked)",
     lambda: browser("ha").get("state") == "failed" and "ended" in (browser("ha").get("lastError") or ""), 90)
check(audit(2, "console resume refused") or audit(1, "console resume refused") or audit(3, "console resume refused"),
      "the refused resume is audited")
stop_browser("ha")

# --- 7. forged grant ---------------------------------------------------------------
log("== 7. a forged grant is refused")
st, b = public(3, "/console/resume/ticket", {"grant": "eyJhbGciOiJIUzI1NiJ9.eyJ0eXAiOiJoeGMtZ3JhbnQifQ.x", "resume": True})
check(st == 403, f"forged grant: 403 ({st} {b})")
st, b = public(3, "/console/resume/offer", {"ticket": "hxc-nope", "sdp": "v=0"})
check(st == 404, f"unknown ticket: 404 ({st})")

log("RESULTS " + json.dumps(RESULTS))
with open(f"{OUT}/results.json", "w") as f:
    json.dump(RESULTS, f, indent=1)
log("ALL OK")
