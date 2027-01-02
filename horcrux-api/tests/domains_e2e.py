#!/usr/bin/env python3
"""Driven by domains_e2e.sh. Prints `ok - <what>` per check; `PROOF <key> true` lines are the ones the
task's proof is built from. Guest writes are simulated with qemu-io on the STOPPED overlay (there is no
guest OS in this test): what is real is the QEMU process, the files, the template store and the API."""
import glob, hashlib, json, os, re, shutil, sqlite3, ssl, subprocess, sys, time, urllib.error, urllib.request

API = "https://127.0.0.1:8006/api"
CTX = ssl.create_default_context(); CTX.check_hostname = False; CTX.verify_mode = ssl.CERT_NONE
TOKEN = None
STORE = "/tmp/iso/vms"
PROOF = {}


def call(method, path, body=None, ok=(200, 201, 202, 204)):
    data = None if body is None else json.dumps(body).encode()
    req = urllib.request.Request(API + path, data=data, method=method)
    req.add_header("Content-Type", "application/json")
    if TOKEN:
        req.add_header("Authorization", "Bearer " + TOKEN)
    try:
        with urllib.request.urlopen(req, context=CTX, timeout=300) as r:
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
    PROOF[key] = True
    print(f"PROOF {key} true", flush=True)


def sh(cmd):
    return subprocess.run(cmd, shell=True, capture_output=True, text=True)


def sha(path):
    return hashlib.sha256(open(path, "rb").read()).hexdigest()


def pid_of(vm):
    return int(open(f"/var/run/horcrux-vm-{vm}.pid").read().strip())


def cmdline(vm):
    return open(f"/proc/{pid_of(vm)}/cmdline").read().split("\0")


def uid_of(vm):
    for l in open(f"/proc/{pid_of(vm)}/status"):
        if l.startswith("Uid:"):
            return int(l.split()[1])


def make_image(path, pattern):
    sh(f"rm -f {path}")
    r = sh(f"qemu-img create -q -f qcow2 {path} 64M && qemu-io -f qcow2 -c 'write -P {pattern} 0 4k' {path}")
    if r.returncode:
        raise SystemExit("FAIL make_image " + r.stderr)


def reads(path, pattern, fmt="qcow2"):
    """True when the first 4 KiB of the (stopped) image is all `pattern`."""
    return sh(f"qemu-io -f {fmt} -c 'read -P {pattern} 0 4k' {path}").returncode == 0


def disks(dom):
    _, v = call("GET", f"/vms/{dom}")
    return [d["path"] for d in v["disks"]]


def wait_stopped(vm):
    for _ in range(100):
        if sh(f"test -e /var/run/horcrux-vm-{vm}.pid && kill -0 $(cat /var/run/horcrux-vm-{vm}.pid)").returncode != 0:
            return
        time.sleep(0.2)
    raise SystemExit(f"FAIL {vm} still running")


def leftovers(ident):
    """Everything on disk, in the database and in the kernel that still names `ident`."""
    out = []
    for root in ("/tmp/iso", "/var/run", "/var/lib/horcrux", "/etc", "/run"):
        if os.path.isdir(root):
            r = sh(f"find {root} -xdev -name '*{ident}*' -not -path '/tmp/iso/api.log' 2>/dev/null")
            out += r.stdout.split()
    # files whose CONTENT names it (an account claim file holds the VM id); the database is checked row by row below
    r = sh(f"grep -rl --exclude=api.log --exclude=access-log.jsonl --exclude='audit*' --exclude='horcrux.db*' --exclude='*.qcow2' --exclude='*.sock' -e {ident} /tmp/iso /var/run /run 2>/dev/null")
    out += ["content:" + x for x in r.stdout.split()]
    db = sqlite3.connect("/tmp/iso/horcrux.db")
    for (name,) in db.execute("select name from sqlite_master where type='table'").fetchall():
        for (col,) in [(c[1],) for c in db.execute(f'pragma table_info("{name}")').fetchall()]:
            try:
                n = db.execute(f'select count(*) from "{name}" where cast("{col}" as text) like ?', (f"%{ident}%",)).fetchone()[0]
            except sqlite3.Error:
                continue
            if n:
                out.append(f"db:{name}.{col}={n}")
    db.close()
    tap = "tap" + hashlib.sha256(ident.encode()).hexdigest()[:8]
    out += [l for l in sh("ip -o link").stdout.splitlines() if ident in l]
    out += [l for l in sh("ps -eo args").stdout.splitlines() if ident in l and "e2e" not in l]
    return out


_, r = call("POST", "/auth/login", {"username": "admin", "password": "admin"}, ok=(200,))
TOKEN = r.get("ticket") or r.get("token")

# a host with no domain: nothing exists and a read creates nothing
_, lst = call("GET", "/domains")
check(lst == [], "no domain, empty list")
check(not os.path.exists(STORE + "/domains"), "a host that never created a domain has no domain directory or key")

for z in ("work", "untrust"):
    sh(f"ip link add hxz-{z} type bridge && ip link set hxz-{z} up")

# ---- templates -----------------------------------------------------------------------------------------
make_image("/tmp/t1.qcow2", "0x11")
make_image("/tmp/t2.qcow2", "0x22")
st, _ = call("POST", "/domains/templates", {"name": "Bad Name", "source_path": "/tmp/t1.qcow2"}, ok=None)
check(st in (400, 422), f"bad template name refused ({st})")
st, _ = call("POST", "/domains/templates", {"name": "deb", "source_path": "relative.qcow2"}, ok=None)
check(st in (400, 422), f"relative source refused ({st})")
sh("ln -sf /tmp/t1.qcow2 /tmp/link.qcow2")
st, _ = call("POST", "/domains/templates", {"name": "deb", "source_path": "/tmp/link.qcow2"}, ok=None)
check(st in (400, 422), f"symlink source refused ({st})")
_, t = call("POST", "/domains/templates", {"name": "deb", "source_path": "/tmp/t1.qcow2"})
check(t["current"] == 1 and t["backend"] == "qcow2", f"template added as version 1 ({t})")
v1 = f"{STORE}/domains/templates/deb/v1.qcow2"
check(os.stat(v1).st_mode & 0o777 == 0o444, "template version file is read-only (0444)")
check(os.stat(STORE + "/domains/label.key").st_mode & 0o777 == 0o600, "label key is 0600")
v1_hash = sha(v1)

# ---- work domain: root is rebuilt at every start, home is kept -------------------------------------------
st, _ = call("POST", "/domains", {"name": "work", "class": "work", "template": "deb", "zone": "waytoolongzonename"}, ok=None)
check(st in (400, 422), "bad zone refused")
st, _ = call("POST", "/domains", {"name": "work", "class": "work", "template": "nope"}, ok=None)
check(st == 404, f"unknown template refused ({st})")
_, w = call("POST", "/domains", {"name": "work", "class": "work", "template": "deb", "memory_mb": 128})
wid = w["id"]
check(w["label"] == {"trust": "blue", "text": "WORK"} and w["zone"] == "work", f"class defaults: blue/WORK on zone work ({w['label']})")
check(w["sig"] and len(w["sig"]) == 64, "the host signed the record")
root, home = disks(wid)
check(root.endswith("/root.qcow2") and home.endswith("/home.qcow2"), f"root and home volumes ({root}, {home})")
st, _ = call("POST", f"/vms/{wid}/start", ok=None)
check(st == 409, f"the VM API refuses to start a domain's VM (root would not be rebuilt) ({st})")
st, _ = call("DELETE", f"/vms/{wid}", ok=None)
check(st == 409, f"the VM API refuses to delete a domain's VM ({st})")
call("POST", f"/domains/{wid}/start")
c = cmdline(wid)
check(uid_of(wid) >= 300000 and "-sandbox" in c, "the domain's QEMU runs unprivileged under seccomp (reused M0 isolation)")
check(any(a.startswith("tap,") and "ifname=" in a for a in c), "the work domain has its one tap NIC")
check(sh("bridge link | grep -c 'master hxz-work'").stdout.strip() == "1", "its tap is on bridge hxz-work and nowhere else")
call("POST", f"/domains/{wid}/stop")
wait_stopped(wid)
check(reads(root, "0x11"), "a fresh root reads as the template")
# the guest "writes" into root and home while it ran
sh(f"qemu-io -f qcow2 -c 'write -P 0xaa 0 4k' {root}")
sh(f"qemu-io -f qcow2 -c 'write -P 0xbb 0 4k' {home}")
check(reads(root, "0xaa") and reads(home, "0xbb"), "guest writes are in root and home")
call("POST", f"/domains/{wid}/start")
call("POST", f"/domains/{wid}/stop")
wait_stopped(wid)
proof("root_discarded", reads(root, "0x11") and not reads(root, "0xaa"), "after a restart the root is the template again: the guest's write to root is gone")
check(reads(home, "0xbb"), "the home volume kept the guest's data")
check(sha(v1) == v1_hash, "the template version file is byte-identical after domains ran on it")

# ---- template update applies at the next start -----------------------------------------------------------------
call("POST", f"/domains/{wid}/start")
_, t = call("POST", "/domains/templates/deb/update", {"source_path": "/tmp/t2.qcow2"})
check(t["current"] == 2 and len(t["versions"]) == 2, "template has version 2")
_, view = call("GET", f"/domains/{wid}")
check(view["update_pending"] and view["template_version"] == 1 and view["state"] == "running", "the running domain is marked 'update pending' and keeps running")
info = json.loads(sh(f"qemu-img info --output=json -U {root}").stdout)
check(info["backing-filename"].endswith("/v1.qcow2"), "the running domain still sits on version 1")
call("POST", f"/domains/{wid}/stop")
wait_stopped(wid)
call("POST", f"/domains/{wid}/start")
call("POST", f"/domains/{wid}/stop")
wait_stopped(wid)
info = json.loads(sh(f"qemu-img info --output=json -U {root}").stdout)
check(info["backing-filename"].endswith("/v2.qcow2") and reads(root, "0x22"), "at its next start the domain moved to version 2")
check(reads(home, "0xbb"), "home still kept")
_, view = call("GET", f"/domains/{wid}")
check(not view["update_pending"] and view["template_version"] == 2, "no update pending any more")
check(sha(v1) == v1_hash and os.stat(f"{STORE}/domains/templates/deb/v2.qcow2").st_mode & 0o777 == 0o444, "old and new versions are read-only and the old one is unchanged")

# ---- the zone bridge must exist: fail closed ---------------------------------------------------------------------
_, z = call("POST", "/domains", {"name": "lanbox", "class": "custom", "template": "deb", "zone": "nobridge", "memory_mb": 128})
st, body = call("POST", f"/domains/{z['id']}/start", ok=None)
check(st == 409 and "bridge" in json.dumps(body), f"start refused when the zone's bridge is missing, no fallback network ({st})")
call("DELETE", f"/domains/{z['id']}")

# ---- vault: no network device at all ---------------------------------------------------------------------------------
st, _ = call("POST", "/domains", {"name": "v0", "class": "vault", "template": "deb", "zone": "work"}, ok=None)
check(st in (400, 422), "a vault with a zone is refused at creation")
_, v = call("POST", "/domains", {"name": "vault", "class": "vault", "template": "deb", "memory_mb": 128})
vid = v["id"]
check(v["zone"] == "none" and v["label"] == {"trust": "black", "text": "VAULT"}, "vault: zone none, black, VAULT")
_, vvm = call("GET", f"/vms/{vid}")
check(vvm["hardware"]["nets"] == [], "the vault's VM config has no network card")
call("POST", f"/domains/{vid}/start")
vc = cmdline(vid)
check("-nic" in vc and vc[vc.index("-nic") + 1] == "none", "QEMU was started with -nic none")
check(not [a for a in vc if a in ("-netdev", "-net") or a.startswith(("virtio-net", "e1000", "rtl8139"))] and not any("net" in a.split(",")[0] and a.startswith("virtio-net") for a in vc), "no -netdev and no NIC device on the vault's QEMU command line")
import socket as _s
def qmp(sock_path, command):
    s = _s.socket(_s.AF_UNIX); s.settimeout(30); s.connect(sock_path)
    f = s.makefile("rw"); f.readline()
    f.write(json.dumps({"execute": "qmp_capabilities"}) + "\n"); f.flush(); f.readline()
    f.write(json.dumps({"execute": command}) + "\n"); f.flush()
    while True:
        line = json.loads(f.readline())
        if "return" in line or "error" in line:
            s.close(); return line
vroot = disks(vid)[0]
base = os.path.splitext(vroot)[0]
check(qmp(base + ".qmp.sock", "query-rx-filter") == {"return": []}, "QEMU itself reports zero network cards (query-rx-filter)")
pci = json.dumps(qmp(base + ".qmp.sock", "query-pci"))
check(not re.search(r"Ethernet|virtio-net|network", pci, re.I), "no network controller on the guest's PCI bus (query-pci)")
check(sh(f"ip -o link | grep -c {hashlib.sha256(vid.encode()).hexdigest()[:8]}").stdout.strip() == "0", "no host tap device exists for the vault")
# someone adds a NIC to the stored config behind the domain's back: the start is refused, then the VM stays down
call("POST", f"/domains/{vid}/stop")
wait_stopped(vid)
db = sqlite3.connect("/tmp/iso/horcrux.db")
hw = json.loads(db.execute("select hardware from vms where id=?", (vid,)).fetchone()[0])
hw["nets"] = [{"bridge": "hxz-work", "model": "virtio"}]
db.execute("update vms set hardware=? where id=?", (json.dumps(hw), vid)); db.commit(); db.close()
sh(f"kill -9 $(cat /tmp/iso/api.pid); sleep 1; bash /tmp/iso/start-api.sh")
_, r = call("POST", "/auth/login", {"username": "admin", "password": "admin"}, ok=(200,)); TOKEN = r.get("ticket") or r.get("token")
st, body = call("POST", f"/domains/{vid}/start", ok=None)
check(st == 409, f"a vault whose VM config got a NIC is not started ({st}: {body})")
check(not os.path.exists(f"/var/run/horcrux-vm-{vid}.pid") or sh(f"kill -0 $(cat /var/run/horcrux-vm-{vid}.pid)").returncode != 0, "and no QEMU is running for it")
db = sqlite3.connect("/tmp/iso/horcrux.db")
hw["nets"] = []
db.execute("update vms set hardware=? where id=?", (json.dumps(hw), vid)); db.commit(); db.close()
sh(f"kill -9 $(cat /tmp/iso/api.pid); sleep 1; bash /tmp/iso/start-api.sh")
_, r = call("POST", "/auth/login", {"username": "admin", "password": "admin"}, ok=(200,)); TOKEN = r.get("ticket") or r.get("token")
call("POST", f"/domains/{vid}/start")
call("POST", f"/domains/{vid}/stop")
PROOF["vault_has_no_nic"] = True
print("PROOF vault_has_no_nic true", flush=True)

# ---- label: stored and signed on the host, a guest (or anyone below the host) cannot forge it --------------------------
_, lab = call("GET", f"/domains/{wid}/label")
check(lab["verified"] and lab["colour"] == "#1565c0" and lab["text"] == "WORK" and lab["name"] == "work", f"viewer label comes from the signed record ({lab})")
# the page a viewer opens carries the bar and frame the node draws from the signed record
_, page = call("GET", f"/console/{wid}/hxc")
check('id="trust"' in page and '<span class="t-text">WORK</span><span class="t-colour">blue</span><span class="t-name">work</span>' in page and "--trust-bg: #1565c0" in page and 'data-verified="true"' in page, "the console page shows the trust bar: text WORK, colour name blue, domain name, palette colour")
st, _ = call("PUT", f"/domains/{wid}/label", {"trust": "green", "text": "<img src=x onerror=alert(1)>"}, ok=None)
check(st in (400, 422), "label text with markup refused")
st, _ = call("PUT", f"/domains/{wid}/label", {"trust": "mauve", "text": "X"}, ok=None)
check(st in (400, 422), "colour outside the fixed palette refused")
_, d2 = call("PUT", f"/domains/{wid}/label", {"trust": "yellow", "text": "WORK 2"})
check(d2["label"] == {"trust": "yellow", "text": "WORK 2"} and d2["sig"] != w["sig"], "an administrator can relabel: colour AND text, signed again")
# what the hostile guest's QEMU account can reach
call("POST", f"/domains/{wid}/start")
uid = uid_of(wid)
for what, cmd in (("read the label key", f"cat {STORE}/domains/label.key"), ("read the database", "cat /tmp/iso/horcrux.db"),
                  ("write the database", "sh -c 'echo x >> /tmp/iso/horcrux.db'"), ("replace the key", f"sh -c 'echo x > {STORE}/domains/label.key'"),
                  ("list the domain directory of another VM", f"ls {STORE}/domains/vms/{vid}")):
    r = sh(f"setpriv --reuid={uid} --regid={uid} --clear-groups {cmd}")
    check(r.returncode != 0, f"the VM's own account cannot {what}")
call("POST", f"/domains/{wid}/stop")
wait_stopped(wid)
# the stored record is changed outside the API (colour to green, name to 'bank'): verification fails everywhere
db = sqlite3.connect("/tmp/iso/horcrux.db")
(data,) = db.execute("select data from config_objects where kind='domain' and id=?", (wid,)).fetchone()
rec = json.loads(data); rec["label"]["trust"] = "green"; rec["name"] = "bank"
db.execute("update config_objects set data=? where kind='domain' and id=?", (json.dumps(rec), wid)); db.commit(); db.close()
_, lab = call("GET", f"/domains/{wid}/label")
check(not lab["verified"] and lab["colour"] == "#c62828" and lab["text"] == "UNVERIFIED LABEL" and lab["name"] == "UNVERIFIED", f"a tampered record shows red UNVERIFIED, never the forged colour or name ({lab})")
_, view = call("GET", f"/domains/{wid}")
check(view["verified"] is False, "the list says unverified")
_, page = call("GET", f"/console/{wid}/hxc")
check('data-verified="false"' in page and "UNVERIFIED LABEL" in page and "--trust-bg: #c62828" in page and "bank" not in page and "#2e7d32" not in page, "the console page of a tampered record shows red UNVERIFIED LABEL, not the forged name or colour")
call("POST", "/vms", {"id": "plain1", "name": "plain1", "hypervisor": "qemu", "architecture": "x86_64", "cpus": 1, "memory": 128,
                      "disk_size": 1, "status": "stopped", "display": {"protocol": "none", "video": "std", "sound": "none"}, "hardware": {"nets": []}})
_, plain = call("GET", "/console/plain1/hxc")
check('class="nodomain"' in plain and "NO DOMAIN LABEL" in plain and "TRUST_BAR" not in plain and "bank" not in plain, "a VM that is not a domain gets a grey bar that says NO DOMAIN LABEL (never a domain colour)")
call("DELETE", "/vms/plain1")
st, body = call("POST", f"/domains/{wid}/start", ok=None)
check(st == 409 and "signature" in json.dumps(body), f"a tampered domain is not started ({st})")
st, _ = call("PUT", f"/domains/{wid}/label", {"trust": "blue", "text": "OK"}, ok=None)
check(st == 409, "a tampered record cannot be re-signed through the label API")
db = sqlite3.connect("/tmp/iso/horcrux.db")
rec["label"]["trust"] = "yellow"; rec["name"] = "work"
db.execute("update config_objects set data=? where kind='domain' and id=?", (json.dumps(rec), wid)); db.commit(); db.close()
_, lab = call("GET", f"/domains/{wid}/label")
check(lab["verified"], "restoring the exact signed content verifies again")
# a key swapped for another one invalidates every label: refuse to silently re-key
PROOF["label_forgery_refused"] = True
print("PROOF label_forgery_refused true", flush=True)

# ---- RBAC ------------------------------------------------------------------------------------------------------------------
call("POST", "/roles", {"name": "AuditOnly", "description": "e2e", "privileges": ["VM.Audit"]}, ok=None)
call("POST", "/users", {"username": "viewer", "password": "Viewer-pass-123", "email": "viewer@example.org"}, ok=None)
call("POST", "/acl", {"path": "/vms", "subject_type": "user", "subject": "viewer", "role": "AuditOnly"}, ok=(200, 201, 409))
st, r = call("POST", "/auth/login", {"username": "viewer", "password": "Viewer-pass-123"}, ok=None)
check(st == 200, "the audit-only user can sign in")
if st == 200:
    admin = TOKEN
    TOKEN = r.get("ticket") or r.get("token")
    st, _ = call("POST", "/domains", {"name": "x", "class": "work", "template": "deb"}, ok=None)
    check(st == 403, f"a user without VM.Allocate cannot create a domain ({st})")
    st, _ = call("POST", "/domains/templates", {"name": "x", "source_path": "/tmp/t1.qcow2"}, ok=None)
    check(st == 403, f"a user without Sys.Modify cannot add a template ({st})")
    st, _ = call("PUT", f"/domains/{wid}/label", {"trust": "blue", "text": "x"}, ok=None)
    check(st == 403, f"a user without VM.Config cannot relabel ({st})")
    st, lst = call("GET", "/domains", ok=None)
    check(st == 200 and len(lst) >= 1, "an audit-only user can list domains")
    TOKEN = admin

# ---- disposable: leaves nothing behind -------------------------------------------------------------------------------------
_, dd = call("POST", "/domains", {"name": "scratch", "class": "disposable", "template": "deb", "memory_mb": 128})
did = dd["id"]
check(dd["disposable"] and dd["label"]["text"] == "DISPOSABLE" and len(disks(did)) == 1, "disposable: one disk (the root), no home volume")
call("POST", f"/domains/{did}/start")
during = leftovers(did)
check(len(during) >= 4, f"while it runs it has files, rows, a tap, a process ({len(during)} traces)")
duid = uid_of(did)
call("POST", f"/domains/{did}/stop")
wait_stopped(did)
left = leftovers(did)
acl = sh(f"getfacl -R -p /tmp/iso /var/run 2>/dev/null | grep -c 'user:{duid}:'").stdout.strip()
check(left == [], f"after stop nothing names the domain on disk, in the database, in links or processes: {left}")
check(acl == "0", f"no ACL entry for its account {duid} is left on any file ({acl})")
st, _ = call("GET", f"/domains/{did}", ok=None)
check(st == 404, "the API does not know it any more")
st, _ = call("GET", f"/vms/{did}", ok=None)
check(st == 404, "and neither does the VM API")
# the audit trail: it records WHO started WHICH domain, by its random id; the name the user chose stays out of every log
# (a name like "payroll" says what the user was doing; a random id does not)
secret = "payroll-" + hashlib.sha256(os.urandom(8)).hexdigest()[:8]
_, dn = call("POST", "/domains", {"name": secret, "class": "disposable", "template": "deb", "memory_mb": 128})
check(re.fullmatch(r"disposable-[0-9a-f]{6}", dn["name"]) is not None, f"a disposable domain gets a random name, not the one asked for ({dn['name']})")
call("POST", f"/domains/{dn['id']}/start")
call("POST", f"/domains/{dn['id']}/stop")
wait_stopped(dn["id"])
time.sleep(1)
hits = sh(f"grep -rlF -e {secret} /tmp/iso /var/log /var/run /run /var/lib/horcrux 2>/dev/null").stdout.split()
_, ev = call("GET", "/audit/events?limit=500", ok=(200,))
evs = json.dumps(ev)
check(secret not in evs, "the audit events never contain the name the user chose for a disposable domain")
check(hits == [], f"no file, log or database names the disposable domain's chosen name after it is gone: {hits}")
evl = ev if isinstance(ev, list) else ev.get("events", [])
check(dn["id"] not in evs, "the audit events do not name the random id of a disposable domain either (redacted)")
mine = [e for e in evl if "disposable-domain" in json.dumps(e)]
check(any(e.get("user") == "admin" for e in mine) and len(mine) >= 2, f"the audit log still says who did what to *a* disposable domain ({len(mine)} events)")
# crash: the API and QEMU die while a disposable domain runs; the next API start removes it
_, d3 = call("POST", "/domains", {"name": "scratch2", "class": "disposable", "template": "deb", "memory_mb": 128})
call("POST", f"/domains/{d3['id']}/start")
sh(f"kill -9 $(cat /tmp/iso/api.pid) $(cat /var/run/horcrux-vm-{d3['id']}.pid)")
time.sleep(1)
sh("bash /tmp/iso/start-api.sh")
_, r = call("POST", "/auth/login", {"username": "admin", "password": "admin"}, ok=(200,)); TOKEN = r.get("ticket") or r.get("token")
left = leftovers(d3["id"])
check(left == [], f"a disposable domain that was running when the host crashed is gone after the next API start: {left}")
_, lst = call("GET", "/domains")
check(sorted(x["name"] for x in lst) == ["vault", "work"], "the persistent domains survived the restart")
PROOF["disposable_leaves_nothing"] = True
print("PROOF disposable_leaves_nothing true", flush=True)

# ---- persistent delete -----------------------------------------------------------------------------------------------------
call("DELETE", f"/domains/{wid}")
call("DELETE", f"/domains/{vid}")
check(leftovers(wid) == [] and leftovers(vid) == [], "deleting persistent domains removes root, home and records")
check(sha(v1) == v1_hash, "templates untouched by all of it")

# ---- the same on ZFS (real pool, real `zfs clone`) -----------------------------------------------------------------------
# The pool is a file on the HOST (the kernel opens the vdev path in the host's namespace, so the sibling container gets that
# directory bind-mounted at the same path) with a name that is unique to this run. HX_REQUIRE_ZFS=1 (CI) turns "cannot use
# ZFS here" from a NOTICE into a failure.
POOL = os.environ.get("HX_ZPOOL", "hxe2e")
ZIMG = os.environ.get("HX_ZIMG", "/tmp/zp.img")
zfs_ok = sh(f"zpool list >/dev/null 2>&1 && truncate -s 4G {ZIMG} && zpool create -f -m none {POOL} {ZIMG} && zfs create {POOL}/horcrux").returncode == 0
if not zfs_ok:
    if os.environ.get("HX_REQUIRE_ZFS") == "1":
        raise SystemExit("FAIL zfs is required (HX_REQUIRE_ZFS=1) but this container cannot create a pool: " + sh("zpool create -f -m none x /tmp/none 2>&1; ls -l /dev/zfs 2>&1").stdout)
    print("NOTICE zfs not usable in this container (no kernel module or no zfsutils): the ZFS backend is NOT proven by this run", flush=True)
else:
    PD = f"{POOL}/horcrux"
    call("PUT", "/domains/settings", {"backend": "zfs", "dataset": PD})
    _, t = call("POST", "/domains/templates", {"name": "zdeb", "source_path": "/tmp/t1.qcow2"})
    check(t["backend"] == "zfs" and sh(f"zfs list -H -t snapshot -o name {PD}/templates/zdeb@v1").returncode == 0, "ZFS template: zvol with snapshot @v1")
    check(sh(f"zfs get -Hpo value readonly {PD}/templates/zdeb").stdout.strip() == "on", "the template zvol is readonly=on")
    _, zd = call("POST", "/domains", {"name": "zwork", "class": "work", "template": "zdeb", "memory_mb": 128})
    zid = zd["id"]
    zroot, zhome = disks(zid)
    ds = f"{PD}/domains/{zid}"
    check(zroot == f"/dev/zvol/{ds}/root" and sh(f"zfs get -Hpo value origin {ds}/root").stdout.strip() == f"{PD}/templates/zdeb@v1", "root is a zfs clone of the template snapshot")
    check(sh(f"/lib/udev/zvol_id $(readlink -f {zroot})").stdout.strip() == f"{ds}/root", "the device behind the root path is the root volume itself (not a recycled minor of another one)")
    def pat(dev, b):
        with open(dev, "rb", buffering=0) as volume:
            return volume.read(4096) == bytes([b]) * 4096

    def zdiag(why):
        """What every layer says about the root volume: the symlink and the node it points to, the volume by its real name (zvol_id on
        every host-side device node), and ZFS itself. Printed when the root is not what it should be, so a red run says WHICH layer lied."""
        lines = [f"---- zdiag: {why}", f"symlink {zroot} -> {os.path.realpath(zroot)}"]
        for n in sorted(glob.glob("/hostdev/zd[0-9]*")):
            if re.search(r"zd\d+p\d+$", n):
                continue
            name = sh(f"/lib/udev/zvol_id {n} 2>&1").stdout.strip()
            lines.append(f"{n} {os.stat(n).st_rdev:#x} {name} first4={sh(f'head -c 4 {n} | od -An -tx1').stdout.strip()}")
        lines.append(sh(f"zfs list -H -t all -o name,origin,volsize,written -r {ds}").stdout.strip())
        print("\n".join(lines), flush=True)

    SOAK_BAD = []

    def soft(cond, what, n):
        """In a soak every round is counted and the run goes on; a single run stops at the first failure like every other check."""
        if cond or REPEAT == 1:
            return check(cond, what)
        SOAK_BAD.append(n)
        print("BAD  -", what, f"(round {n})", flush=True)

    def cycle(n):
        call("POST", f"/domains/{zid}/start"); call("POST", f"/domains/{zid}/stop"); wait_stopped(zid)
        sh(f"dd if=/dev/zero bs=4k count=1 2>/dev/null | tr '\\0' '\\252' | dd of={zroot} bs=4k conv=notrunc 2>/dev/null")
        sh(f"dd if=/dev/zero bs=4k count=1 2>/dev/null | tr '\\0' '\\273' | dd of={zhome} bs=4k conv=notrunc 2>/dev/null")
        wrote = pat(zroot, 0xaa) and pat(zhome, 0xbb)
        if not wrote:
            zdiag(f"round {n}: the test's own write is not readable")
        soft(wrote, "zfs: guest data written to root and home", n)
        call("POST", f"/domains/{zid}/start"); call("POST", f"/domains/{zid}/stop"); wait_stopped(zid)
        first = sh(f"head -c 4096 {zroot} | od -An -tx1 | head -1").stdout.split()[:4]
        ok = not pat(zroot, 0xaa) and first == ["11"] * 4
        if not ok:
            zdiag(f"round {n}: root after restart reads {first}")
        soft(ok, f"zfs: root is the template again after a restart ({first})", n)
        soft(pat(zhome, 0xbb), "zfs: home kept", n)

    REPEAT = int(os.environ.get("HX_ZFS_REPEAT", "1"))     # a soak: HX_ZFS_REPEAT=30 repeats the cycle (under load, see HX_ZFS_LOAD)
    for i in range(REPEAT):
        cycle(i + 1)
    if REPEAT > 1:
        print(f"SOAK zfs restart: {REPEAT} rounds, {len(SOAK_BAD)} bad {SOAK_BAD}", flush=True)
        if SOAK_BAD:
            raise SystemExit(f"FAIL zfs restart soak: bad rounds {SOAK_BAD}")
    _, t = call("POST", "/domains/templates/zdeb/update", {"source_path": "/tmp/t2.qcow2"})
    call("POST", f"/domains/{zid}/start"); call("POST", f"/domains/{zid}/stop"); wait_stopped(zid)
    check(sh(f"zfs get -Hpo value origin {ds}/root").stdout.strip().endswith("@v2"), "zfs: after a template update the clone's origin is @v2 at the next start")

    def zfs_names(ident):
        """Every dataset, volume and snapshot of the pool whose name contains `ident`."""
        return [l for l in sh(f"zfs list -H -t all -o name -r {POOL}").stdout.splitlines() if ident in l]

    # disposable: no dataset, no snapshot, no /dev node left
    _, zdd = call("POST", "/domains", {"name": "zscratch", "class": "disposable", "template": "zdeb", "memory_mb": 128})
    call("POST", f"/domains/{zdd['id']}/start")
    check(len(zfs_names(zdd["id"])) >= 1, "zfs: while it runs its root is a dataset")
    call("POST", f"/domains/{zdd['id']}/stop"); wait_stopped(zdd["id"])
    check(zfs_names(zdd["id"]) == [] and leftovers(zdd["id"]) == [], f"zfs: a disposable domain leaves no dataset, snapshot or trace ({zfs_names(zdd['id'])} {leftovers(zdd['id'])})")
    # no leaked clone holds an old template snapshot (that would keep it from ever being destroyed)
    clones = lambda v: sh(f"zfs get -Hpo value clones {PD}/templates/zdeb@{v}").stdout.strip()
    check(clones("v1") in ("", "-") and zid in clones("v2") and zdd["id"] not in clones("v2"), f"zfs: only the persistent domain's clone is left on the template snapshots (v1={clones('v1')!r} v2={clones('v2')!r})")

    # ---- a crash in the middle of start and of stop -------------------------------------------------------------------
    # /usr/local/bin/zfs is a wrapper that stops (sleeps) before or after the subcommand named in /tmp/iso/hang; the API is
    # killed while it waits, which is a crash at exactly that step.
    def crash_at(when, sub, action):
        open("/tmp/iso/hang", "w").write(f"{when} {sub}")
        if os.path.exists("/tmp/iso/hung"):
            os.remove("/tmp/iso/hung")
        import threading
        th = threading.Thread(target=action, daemon=True)
        th.start()
        for _ in range(300):
            if os.path.exists("/tmp/iso/hung"):
                break
            time.sleep(0.1)
        else:
            raise SystemExit(f"FAIL the API never reached `zfs {sub}` ({when})")
        sh("kill -9 $(cat /tmp/iso/api.pid) $(cat /tmp/iso/hung); pkill -9 -x qemu-system-x86; pkill -9 -x qemu-system-aar; true")
        os.remove("/tmp/iso/hang")
        time.sleep(1)
        sh("bash /tmp/iso/start-api.sh")
        global TOKEN
        _, r = call("POST", "/auth/login", {"username": "admin", "password": "admin"}, ok=(200,))
        TOKEN = r.get("ticket") or r.get("token")

    # 1. crash in start of a DISPOSABLE domain, after its root clone exists
    _, c1 = call("POST", "/domains", {"name": "c1", "class": "disposable", "template": "zdeb", "memory_mb": 128})
    crash_at("after", "clone", lambda: call("POST", f"/domains/{c1['id']}/start", ok=None))
    check(zfs_names(c1["id"]) == [] and leftovers(c1["id"]) == [], f"zfs: crash in start (after the root clone): the next API start removes the disposable domain's dataset ({zfs_names(c1['id'])} {leftovers(c1['id'])})")
    # 2. crash in stop of a DISPOSABLE domain, before and after the destroy
    for when in ("before", "after"):
        _, c2 = call("POST", "/domains", {"name": "c2", "class": "disposable", "template": "zdeb", "memory_mb": 128})
        call("POST", f"/domains/{c2['id']}/start")
        crash_at(when, "destroy", lambda: call("POST", f"/domains/{c2['id']}/stop", ok=None))
        check(zfs_names(c2["id"]) == [] and leftovers(c2["id"]) == [], f"zfs: crash in stop ({when} the destroy): nothing of the disposable domain is left after the next API start ({zfs_names(c2['id'])} {leftovers(c2['id'])})")
    # 3. crash in start of a PERSISTENT domain, after the clone: its home is intact and the next start rebuilds the root
    sh(f"dd if=/dev/zero bs=4k count=1 2>/dev/null | tr '\\0' '\\273' | dd of={zhome} bs=4k conv=notrunc 2>/dev/null")
    sh(f"dd if=/dev/zero bs=4k count=1 2>/dev/null | tr '\\0' '\\252' | dd of={zroot} bs=4k conv=notrunc 2>/dev/null")
    crash_at("after", "clone", lambda: call("POST", f"/domains/{zid}/start", ok=None))
    check(pat(zhome, 0xbb) and sh(f"zfs list -H -o name {ds}/home").returncode == 0, "zfs: crash in the start of a persistent domain keeps its home")
    call("POST", f"/domains/{zid}/start"); call("POST", f"/domains/{zid}/stop"); wait_stopped(zid)
    with open(zroot, "rb", buffering=0) as volume:
        block = volume.read(4096)
    origin = sh(f"zfs get -Hpo value origin {ds}/root").stdout.strip()
    device = sh(f"/lib/udev/zvol_id $(readlink -f {zroot})").stdout.strip()
    check(block == b"\x22" * 4096 and origin == f"{PD}/templates/zdeb@v2" and device == f"{ds}/root",
          f"zfs: after that crash the next start rebuilds the root from the template's current version ({block[:4].hex()}, {origin=}, {device=})")

    # Inject a successful clone from the wrong snapshot, even though its device name is right.
    open("/tmp/iso/old-clone", "w").close()
    try:
        status, _ = call("POST", f"/domains/{zid}/start", ok=None)
        check(status == 409 and sh(f"zfs get -Hpo value origin {ds}/root").stdout.strip() == f"{PD}/templates/zdeb@v1",
              "zfs: a root cloned from the old version is refused before QEMU starts")
    finally:
        os.remove("/tmp/iso/old-clone")

    call("DELETE", f"/domains/{zid}")
    check(zfs_names(zid) == [], f"zfs: delete destroys root and home ({zfs_names(zid)})")
    check([n for n in sh(f"zfs list -H -t all -o name -r {PD}/domains").stdout.split() if n != f"{PD}/domains"] == [], "zfs: no domain dataset or snapshot is left under the pool")
    PROOF["zfs"] = True
    print("PROOF zfs true", flush=True)

json.dump(PROOF, open("/tmp/iso/domains-proof.json", "w"))
print("domains e2e done", json.dumps(PROOF), flush=True)
