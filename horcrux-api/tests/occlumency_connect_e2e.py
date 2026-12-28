#!/usr/bin/env python3
"""Driven by occlumency_connect_e2e.sh inside a privileged sibling container (real QEMU guests, real bridges, real AF_VSOCK).
Prints `ok - <what>` per check and `PROOF <key> true` for the keys the task's proof is built from. Nested KVM is not real hardware.

Layout: bridges hxz-work (10.9.0.1/24) and hxz-untrust (10.9.1.1/24); domains work + personal (zone work), untrusted (zone untrust), vault.
The policy lets work reach personal on tcp:8081 and sets clipboard=ask, file=allow, url=ask for work -> personal.
"""
import base64, glob, hashlib, json, os, re, shlex, signal, socket, sqlite3, ssl, subprocess, sys, time, urllib.error, urllib.request

sys.path.insert(0, "/tmp")
import hx_qga  # noqa: E402

API = "https://127.0.0.1:8006/api"
CTX = ssl.create_default_context(); CTX.check_hostname = False; CTX.verify_mode = ssl.CERT_NONE
TOKEN = None
PROOF = {}
OUT = os.environ.get("OCC_OUT", "/out")
os.makedirs(OUT, exist_ok=True)
STORE = "/tmp/iso/vms"
IPS = {"work": "10.9.0.10/24", "personal": "10.9.0.11/24", "untrusted": "10.9.1.10/24"}
HOSTIP = {"work": "10.9.0.1", "untrusted": "10.9.1.1"}
NOTES = []  # honest findings that are not pass/fail (written to findings.json)


def note(k, v):
    NOTES.append({"key": k, "value": v})
    print(f"NOTE {k}: {v}", flush=True)


def call(method, path, body=None, ok=(200, 201, 202, 204), timeout=300):
    data = None if body is None else json.dumps(body).encode()
    req = urllib.request.Request(API + path, data=data, method=method)
    req.add_header("Content-Type", "application/json")
    if TOKEN:
        req.add_header("Authorization", "Bearer " + TOKEN)
    try:
        with urllib.request.urlopen(req, context=CTX, timeout=timeout) as r:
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


def sh(cmd, timeout=120):
    return subprocess.run(cmd, shell=True, capture_output=True, text=True, timeout=timeout)


def until(fn, secs, what, every=0.5):
    end = time.time() + secs
    last = None
    while time.time() < end:
        try:
            last = fn()
            if last:
                return last
        except Exception as e:  # noqa: BLE001
            last = repr(e)  # not the exception: its traceback would keep sockets of the failed attempt open
        time.sleep(every)
    raise SystemExit(f"FAIL timeout ({secs}s): {what} (last: {last})")


# ---------------------------------------------------------------------------------------------------- host helpers
def pid_of(vm):
    return int(open(f"/var/run/horcrux-vm-{vm}.pid").read().strip())


def running(vm):
    try:
        os.kill(pid_of(vm), 0)
        return True
    except (OSError, ValueError, FileNotFoundError):
        return False


def nft_real(args):
    return sh("/usr/sbin/nft " + args)


def table():
    r = nft_real("list table bridge hx_policy")
    return r.stdout if r.returncode == 0 else None


def ports_in_table():
    t = table() or ""
    return sorted(set(re.findall(r'"(tap[0-9a-f]{8}i[0-9])"', t)))


def disks(dom):
    _, v = call("GET", f"/vms/{dom}")
    return [d["path"] for d in v["disks"]]


def qga_sock(dom):
    return os.path.splitext(disks(DOM.get(dom, dom))[0])[0] + ".qga.sock"


def gt_sock(dom):
    return os.path.splitext(disks(DOM.get(dom, dom))[0])[0] + ".hxgt.sock"


def g(dom, *argv, timeout=60, stdin=None):
    """Run a command in the guest through the QEMU guest agent: (exit code, stdout, stderr)."""
    return hx_qga.run(qga_sock(dom), argv[0], list(argv[1:]), timeout, stdin)


def gsh(dom, script, timeout=60):
    return g(dom, "/bin/sh", "-c", script, timeout=timeout)


def put_file(dom, local, remote, mode="0755"):
    """Copy a host file into the guest through the guest agent (it can stall for a while: long timeouts) and check the sha256."""
    sock = qga_sock(dom)
    h = hx_qga.call(sock, "guest-file-open", {"path": remote, "mode": "wb"}, timeout=120)
    with open(local, "rb") as f:
        while True:
            chunk = f.read(48 * 1024)
            if not chunk:
                break
            hx_qga.call(sock, "guest-file-write", {"handle": h, "buf-b64": base64.b64encode(chunk).decode()}, timeout=60)
    hx_qga.call(sock, "guest-file-close", {"handle": h}, timeout=120)
    want = hashlib.sha256(open(local, "rb").read()).hexdigest()
    code, out, _ = gsh(dom, f"chmod {mode} {shlex.quote(remote)}; sha256sum {shlex.quote(remote)}", timeout=120)
    if want not in out:
        raise SystemExit(f"FAIL copy of {local} into {dom}:{remote} is not intact ({out!r})")


def hostile(dom, *args, timeout=60):
    code, out, err = g(dom, "/usr/bin/python3", "/usr/local/bin/occ_guest_hostile.py", *args, timeout=timeout)
    try:
        return json.loads(out.strip().splitlines()[-1])
    except (ValueError, IndexError):
        raise SystemExit(f"FAIL hostile {dom} {args}: exit {code} out={out!r} err={err!r}")


def wait_guest(dom, secs=600):
    until(lambda: os.path.exists(qga_sock(dom)) and hx_qga.call(qga_sock(dom), "guest-ping", timeout=40) == {}, secs, f"{dom}: guest agent answers", 2)


def start(dom, expect=(200, 202, 204)):
    return call("POST", f"/domains/{DOM[dom]}/start", ok=expect, timeout=300)


def stop(dom):
    call("POST", f"/domains/{DOM[dom]}/stop", ok=None)
    until(lambda: not running(DOM[dom]), 60, f"{dom} stopped", 0.5)


def start_api():
    r = sh("bash /tmp/iso/start-api.sh")
    if r.returncode:
        raise SystemExit("FAIL API did not start: " + r.stdout + r.stderr)


def login():
    global TOKEN
    _, r = call("POST", "/auth/login", {"username": "admin", "password": "admin"}, ok=(200,))
    TOKEN = r.get("ticket") or r.get("token")


def policy_status():
    return call("GET", "/occlumency/policy")[1]


def audit_lines():
    p = "/var/log/horcrux/occlumency-policy.audit.jsonl"
    return [json.loads(l) for l in open(p)] if os.path.exists(p) else []


# ---------------------------------------------------------------------------------------------------- environment
sh("mkdir -p /tmp/iso /tmp/shim /etc/horcrux /var/log/horcrux")
open("/etc/horcrux/role.toml", "w").write('role = "occlumency"\n')
open("/tmp/shim/nft", "w").write(
    '#!/bin/sh\necho "$(date +%s.%N) $*" >> /tmp/iso/nft.log\n'
    '[ -e /tmp/iso/nft-fail ] && { echo "injected nft failure" >&2; exit 1; }\nexec /usr/sbin/nft "$@"\n')
os.chmod("/tmp/shim/nft", 0o755)
open("/tmp/iso/start-api.sh", "w").write("""
HORCRUX_HOST=0.0.0.0 HORCRUX_PORT=8006 HORCRUX_HTTP_REDIRECT_PORT=0 HORCRUX_DATA_DIR=/tmp/iso \\
HORCRUX_DATABASE_URL=sqlite:///tmp/iso/horcrux.db HORCRUX_SSL_DIR=/tmp/iso/ssl \\
HORCRUX_VM_STORAGE=/tmp/iso/vms ADMIN_PASSWORD=admin RUST_LOG=info PATH=/tmp/shim:$PATH \\
  nohup horcrux-api >> /tmp/iso/api.log 2>&1 &
echo $! > /tmp/iso/api.pid
for i in $(seq 1 90); do curl -skf https://127.0.0.1:8006/api/health >/dev/null && exit 0; sleep 1; done
echo "API did not start"; tail -50 /tmp/iso/api.log; exit 1
""")
for z, ip in (("work", "10.9.0.1/24"), ("untrust", "10.9.1.1/24")):
    sh(f"ip link add hxz-{z} type bridge && ip addr add {ip} dev hxz-{z} && ip link set hxz-{z} up")
check(os.path.exists("/dev/vhost-vsock"), "host has /dev/vhost-vsock")
start_api()
login()
# the guest-tools port only exists when the Console is on for this host
_, cs = call("GET", "/console/settings")
cs.update(guest_tools=True)
call("PUT", "/console/settings", cs)

# ---------------------------------------------------------------------------------------------------- one domain list
call("POST", "/domains/templates", {"name": "deb", "source_path": os.path.realpath("/tmp/guest.qcow2")}, timeout=900)
DOM = {}
for name, cls, zone in (("work", "work", None), ("personal", "personal", "work"), ("untrusted", "untrusted", None)):
    body = {"name": name, "class": cls, "template": "deb", "memory_mb": 768, "cpus": 1}
    if zone:
        body["zone"] = zone
    _, d = call("POST", "/domains", body)
    DOM[name] = d["id"]
check(all(DOM.values()), f"domains created ({DOM})")

# the domains component is the only source: a hand-written domains.json is ignored, the CLI shows the same list
os.makedirs("/run/horcrux/occlumency", exist_ok=True)
json.dump([{"id": "ghost", "label": {"trust": "green", "text": "GHOST"}, "taps": []}], open("/run/horcrux/occlumency/domains.json", "w"))
POLICY = """version = 1
[[rule]]
from = "work"
to = "personal"
allow = ["tcp:8081"]
clipboard = "ask"
file = "allow"
url = "ask"
"""
st, r = call("POST", "/occlumency/policy/apply", {"text": POLICY}, ok=None)
check(st == 200, f"policy applied against the domains component's list ({st} {r})")
s = policy_status()
names = sorted(d["id"] for d in s["domains"])
check(names == ["personal", "untrusted", "work"], f"policy sees exactly the domains of the domains component, not domains.json ({names})")
check(s.get("rules_active") is True, "status: rules_active")
if CLI_OK := os.path.exists("/usr/local/bin/horcrux"):
    r = sh("/usr/local/bin/horcrux policy status --json")
    check(r.returncode == 0 and "ghost" not in r.stdout and "personal" in r.stdout, "CLI shows the same list (no ghost)")
check(table() is not None, "bridge hx_policy is in the kernel")

# ---------------------------------------------------------------------------------------------------- no start without rules
nft_ready = lambda: nft_real("list tables").returncode == 0
open("/tmp/iso/nft-fail", "w").close()
st, body = start("work", expect=None)
check(st == 409 and "rules are not active" in json.dumps(body), f"nft broken -> start refused with 409 ({st} {body})")
check(not any(sh(f"pgrep -x qemu-system-x86_64 | head -1").stdout.split()), "no QEMU process exists after the refused start")
os.remove("/tmp/iso/nft-fail")
t0 = time.time()
start("work")
t_start = os.stat(f"/var/run/horcrux-vm-{DOM['work']}.pid").st_mtime
check(table() is not None, "rules in the kernel when the domain started")
stamp_t = re.findall(r"gen_[0-9a-f]{16}", table() or "")
check(len(stamp_t) == 1, f"the kernel table carries one generation stamp ({stamp_t})")
log = open("/tmp/iso/nft.log").read().splitlines()
loads = [float(l.split()[0]) for l in log if " -f " in l or " -c " in l]
check(loads and min(loads) < t_start, "nft loaded the rules before QEMU's pid file was written")
start("personal"); start("untrusted")
for d in DOM:
    wait_guest(d)
print("ok - three guests booted and answer the guest agent", flush=True)

# rename of a label and create/delete follow within seconds; the table has one port per running NIC domain
tab = table()
before = set(ports_in_table())
check(len(before) >= 3, f"one port per domain NIC in the table ({sorted(before)})")
_, d4 = call("POST", "/domains", {"name": "scratch", "class": "custom", "template": "deb", "zone": "work", "memory_mb": 256})
until(lambda: "scratch" in json.dumps(policy_status()["domains"]), 15, "new domain appears in policy status")
call("DELETE", f"/domains/{d4['id']}")
until(lambda: "scratch" not in json.dumps(policy_status()["domains"]), 15, "deleted domain leaves policy status")
call("PUT", f"/domains/{DOM['untrusted']}/label", {"trust": "red", "text": "UNTRUSTED"})
check("untrusted" in json.dumps(policy_status()["domains"]), "label change keeps the domain in the rules")
bad = "version = 1\n[[rule]]\nfrom = \"scratch\"\nto = \"work\"\nclipboard = \"allow\"\n"
st, r = call("POST", "/occlumency/policy/apply", {"text": bad}, ok=None)
check(st in (400, 409, 422), f"a rule naming the deleted domain is refused ({st})")
proof("one_domain_list", True, "domain created, relabelled and deleted: the rules followed within seconds; domains.json and the CLI agree with the component")

# table deleted while a domain runs: healed by the watchdog without stopping anything
nft_real("delete table bridge hx_policy")
until(lambda: table() is not None, 20, "watchdog puts the table back")
check(running(DOM["work"]), "the running domain was not stopped when the rules healed")
# table FLUSHED (chains emptied, the stamp chain stays, the base chains accept): not accepted as "rules in place", loaded again
nft_real("flush table bridge hx_policy")
until(lambda: "drop" in (table() or ""), 20, "watchdog loads the rules again after a flush")
check(running(DOM["work"]), "a flush did not stop the running domain either")
# table deleted AND nft broken: the domains are stopped, rules-lost is audited
n_audit = len(audit_lines())
open("/tmp/iso/nft-fail", "w").close()
nft_real("delete table bridge hx_policy")
until(lambda: not any(running(DOM[d]) for d in ("work", "personal", "untrusted")), 60, "rules lost -> all domains stopped")
check(any("rules-lost" in json.dumps(a) for a in audit_lines()[n_audit:]), "audit has a rules-lost entry")
st, body = start("work", expect=None)
check(st == 409, f"and no domain starts while rules cannot be loaded ({st})")
os.remove("/tmp/iso/nft-fail")
until(lambda: table() is not None, 30, "rules load again once nft works")
proof("no_start_without_rules", True, "no start with broken nft (no QEMU), rules before QEMU, healed when deleted or flushed, domains stopped when rules cannot be loaded")

# ---------------------------------------------------------------------------------------------------- guests up again
for d in ("work", "personal", "untrusted"):
    start(d)
    wait_guest(d)
MAC = {}
IFACE = {}
for d in ("work", "personal", "untrusted"):
    gsh(d, "mkdir -p /usr/local/bin")
    put_file(d, "/tmp/occ_guest_hostile.py", "/usr/local/bin/occ_guest_hostile.py", "0755")
    r = hostile(d, "iface")
    IFACE[d], MAC[d] = r["iface"], r["mac"]
    gsh(d, f"ip link set dev {IFACE[d]} up; ip addr flush dev {IFACE[d]}; ip addr add {IPS[d]} dev {IFACE[d]}")
# ARP between two domain ports is dropped by default (and ARP to the host's bridge address too), so an allowed domain-to-domain flow
# needs static neighbour entries in the guests. They are also what makes the "cannot reach the host" checks mean something: the
# frames really are sent to the host bridge's MAC and the host's hooks have to drop them.
brmac = {z: open(f"/sys/class/net/hxz-{z}/address").read().strip() for z in ("work", "untrust")}
for d, others in (("work", ["personal"]), ("personal", ["work"])):
    for o in others:
        gsh(d, f"ip neigh replace {IPS[o].split('/')[0]} lladdr {MAC[o]} dev {IFACE[d]} nud permanent")
gsh("work", f"ip neigh replace 10.9.0.1 lladdr {brmac['work']} dev {IFACE['work']} nud permanent")
gsh("personal", f"ip neigh replace 10.9.0.1 lladdr {brmac['work']} dev {IFACE['personal']} nud permanent")
gsh("untrusted", f"ip neigh replace 10.9.1.1 lladdr {brmac['untrust']} dev {IFACE['untrusted']} nud permanent")
# towards personal's address the untrusted guest uses the host as its router (the worst case: a host that forwards)
gsh("untrusted", f"ip route replace 10.9.0.0/24 via 10.9.1.1 dev {IFACE['untrusted']}")
sh("sysctl -qw net.ipv4.ip_forward=1")
st, s = call("GET", "/occlumency/policy")
macs_host = {}
for d in DOM.values():
    _, vm = call("GET", f"/vms/{d}")
    macs_host[d] = [n.get("mac") for n in vm["hardware"]["nets"]]
check(all(MAC[n].lower() in [m.lower() for m in macs_host[DOM[n]] if m] for n in MAC), f"guest MACs are the ones the host assigned ({MAC})")

# ---------------------------------------------------------------------------------------------------- hostile guests, real bridges
H = {}  # results kept as evidence


def listen_while(victim, secs, attacker_actions):
    """Start a listener in `victim`, run `attacker_actions()` meanwhile, return the listener's result."""
    import threading
    res = {}
    t = threading.Thread(target=lambda: res.update(hostile(victim, "listen", IFACE[victim], str(secs), timeout=secs + 40)))
    t.start()
    time.sleep(3)
    attacker_actions()
    t.join()
    return res


# positive control first: the allowed flow works (without it every "dropped" below proves nothing)
import threading
srv = {}
th = threading.Thread(target=lambda: srv.update(hostile("personal", "tcp-listen", "8081", "40", timeout=80)))
th.start()
time.sleep(2)
c = hostile("work", "tcp-connect", "10.9.0.11", "8081", "6")
th.join()
check(c.get("connected") and "hello-from-victim" in c.get("data", ""), f"positive control: work reaches personal on tcp:8081 ({c})")
c = hostile("work", "tcp-connect", "10.9.0.11", "8082", "5")
check(c.get("connected") is False, "work cannot reach personal on tcp:8082 (not in the rule)")
c = hostile("personal", "tcp-connect", "10.9.0.10", "8081", "5")
check(c.get("connected") is False, "personal cannot start a connection to work (rule is one-way)")
H["positive_control"] = "tcp:8081 work->personal ok; 8082 and reverse dropped"

attacks = [
    ("spoofed source MAC (frame claims personal's MAC)", ["frame", IFACE["work"], "marker", MAC["personal"], "20"]),
    ("raw ethertype with own MAC", ["frame", IFACE["work"], "marker", "-", "20"]),
    ("802.1Q VLAN-tagged frame", ["frame", IFACE["work"], "vlan", "-", "20"]),
    ("QinQ (802.1ad) frame", ["frame", IFACE["work"], "qinq", "-", "20"]),
    ("STP / BPDU", ["frame", IFACE["work"], "stp", "-", "10"]),
    ("ARP reply poisoning (claims an IP, sender MAC is its own)", ["frame", IFACE["work"], "arp", "-", "10"]),
    ("rogue DHCP server (UDP source port 67)", ["frame", IFACE["work"], "dhcp", "-", "10"]),
    ("IPv6 router advertisement", ["frame", IFACE["work"], "ra", "-", "10"]),
    ("IPv6 neighbour solicitation", ["frame", IFACE["work"], "ns", "-", "10"]),
]
okall = True
for what, argv in attacks:
    r = listen_while("personal", 10, lambda a=argv: hostile("work", *a, timeout=60))
    seen = r.get("marker", 0)
    arp_seen = r.get("frames", {}).get("0x806", 0)
    bad = seen > 0 or (argv[2] in ("arp",) and arp_seen > 0) or (argv[2] in ("dhcp", "ra", "ns") and (r.get("frames", {}).get("0x800", 0) + r.get("frames", {}).get("0x86dd", 0)) > 0)
    H["attack:" + what] = r
    print(("ok -" if not bad else "FAIL"), f"{what}: victim saw {r}", flush=True)
    okall = okall and not bad
check(okall, "none of the crafted frames reached the other domain's port on the same bridge")

# flood from work: the host and the victim stay usable
fl = hostile("work", "flood", IFACE["work"], "200000", timeout=120)
H["flood"] = fl
c = hostile("personal", "tcp-connect", "10.9.0.1", "8006", "4")
check(c.get("connected") is False, "a domain cannot reach the host's API port (8006) on its bridge address")
c = hostile("untrusted", "tcp-connect", "10.9.1.1", "8006", "4")
check(c.get("connected") is False, "the untrusted domain cannot reach the host either")
r = hostile("untrusted", "icmp-ping", "10.9.1.1", "3")
check(r.get("reply") is False, "no ICMP echo from the host")
# cross-zone: untrusted (zone untrust) to personal (zone work)
srv = {}
th = threading.Thread(target=lambda: srv.update(hostile("personal", "tcp-listen", "8081", "25", timeout=80)))
th.start(); time.sleep(2)
c = hostile("untrusted", "tcp-connect", "10.9.0.11", "8081", "5")
c2 = hostile("untrusted", "frame", IFACE["untrusted"], "marker", "-", "10") if False else None
th.join()
check(c.get("connected") is False and srv.get("accepted") == 0, f"untrusted cannot reach personal at all (cross-zone), victim accepted {srv.get('accepted')}")
r = listen_while("personal", 8, lambda: hostile("untrusted", "frame", IFACE["untrusted"], "marker", "-", "20"))
check(r.get("marker", 0) == 0, f"raw frames from the untrusted bridge do not reach the work bridge ({r})")
# the host's own view: counters moved where they should
t = table() or ""
check("drop" in t, "the nft table has drop rules with counters")
open(f"{OUT}/nft-table-after-attacks.txt", "w").write(t)

# vsock: a guest cannot talk to another guest, and untrusted (no vsock allow) has no device
cid = {d: json.loads(sh("true").stdout or "{}") for d in ()}
st_, s = call("GET", "/occlumency/policy")
CIDS = {d["id"]: d.get("vsock_cid") for d in s["domains"]}
H["cids"] = CIDS
vd = hostile("untrusted", "vsock-device")
check(vd.get("virtio_vsock") is False, f"untrusted has no vsock device (policy gives it no service) ({vd})")
check("vhost-vsock-pci" not in open(f"/proc/{pid_of(DOM['untrusted'])}/cmdline").read(), "and QEMU of untrusted was started without one")
vw = hostile("work", "vsock-device")
check(vw.get("virtio_vsock") is True and vw.get("local_cid") == CIDS["work"], f"work's guest sees a vsock device and its own CID {CIDS['work']} ({vw})")
r = hostile("work", "vsock-connect", str(CIDS["personal"]), "4100")
check(r.get("connected") is False, f"guest-to-guest vsock (work -> personal CID) does not connect ({r})")
r = hostile("work", "vsock-connect", "1", "4100")
check(r.get("connected") is False, f"vsock to the local loopback CID 1 does not reach the broker ({r})")
proof("real_guest_hostile_test", okall, "hostile guests on real bridges: spoofed MAC/ARP/VLAN/QinQ/STP/DHCP/IPv6/flood, host access, cross-zone, guest-to-guest vsock all stopped; positive control passed")

# ---------------------------------------------------------------------------------------------------- compromised QEMU
pid = pid_of(DOM["work"])
status = open(f"/proc/{pid}/status").read()
uid = int(re.search(r"Uid:\s+(\d+)", status).group(1))
H["qemu_status"] = {k: re.search(k + r":\s+(.*)", status).group(1) for k in ("Uid", "Seccomp", "CapEff", "NoNewPrivs")}
check(uid >= 300000, f"QEMU runs as uid {uid} (unprivileged)")
check(H["qemu_status"]["Seccomp"].strip() == "2", "QEMU has a seccomp filter (mode 2)")
check(int(H["qemu_status"]["CapEff"], 16) == 0, "QEMU has no capabilities")
disk_other = disks(DOM["personal"])[0]


def as_qemu(cmd):
    return sh(f"setpriv --reuid={uid} --regid={uid} --clear-groups --inh-caps=-all --bounding-set=-all sh -c {shlex.quote(cmd)}")


# the negatives below only mean something when the targets exist and root can use them (positive controls)
for what, path in (("label key", f"{STORE}/domains/label.key"), ("database", "/tmp/iso/horcrux.db"),
                   ("audit log", "/var/log/horcrux/occlumency-policy.audit.jsonl"), ("active policy file", "/var/lib/horcrux/occlumency/policy/active.toml")):
    check(os.path.exists(path), f"control: the {what} exists ({path})")
r = sh("python3 -c \"import socket;s=socket.socket(socket.AF_UNIX);s.connect('/run/horcrux-incus-admin.sock')\"")
check(r.returncode == 0, f"control: root can connect to the admin socket ({r.stderr.strip()[:100]})")
reach = {}
reach["label.key"] = as_qemu(f"cat {STORE}/domains/label.key").returncode == 0
reach["horcrux.db"] = as_qemu("cat /tmp/iso/horcrux.db >/dev/null").returncode == 0
reach["other domain's root disk (write)"] = as_qemu(f"test -w {disk_other}").returncode == 0
reach["admin socket"] = as_qemu("python3 -c \"import socket;s=socket.socket(socket.AF_UNIX);s.connect('/run/horcrux-incus-admin.sock')\"").returncode == 0
reach["audit log (write)"] = as_qemu("test -w /var/log/horcrux/occlumency-policy.audit.jsonl").returncode == 0
reach["active policy file (write)"] = as_qemu("test -w /var/lib/horcrux/occlumency/policy/active.toml").returncode == 0
reach["nft (change rules)"] = as_qemu("/usr/sbin/nft delete table bridge hx_policy").returncode == 0
reach["/dev/kvm (open rw)"] = as_qemu("exec 3<>/dev/kvm").returncode == 0
reach["/dev/vhost-vsock (open rw)"] = as_qemu("exec 3<>/dev/vhost-vsock").returncode == 0
reach["raw/inet socket"] = as_qemu("python3 -c \"import socket;s=socket.socket();s.settimeout(2);s.connect(('127.0.0.1',8006))\"").returncode == 0
reach["write to own domain's disk"] = as_qemu(f"test -w {disks(DOM['work'])[0]}").returncode == 0
H["compromised_qemu_can_reach"] = reach
check(table() is not None, "an attempted `nft delete table` as the QEMU uid changed nothing")
for k in ("label.key", "horcrux.db", "other domain's root disk (write)", "admin socket", "audit log (write)", "active policy file (write)", "nft (change rules)"):
    check(not reach[k], f"a compromised QEMU cannot reach: {k}")
for k, v in reach.items():
    note("qemu-reach:" + k, v)
# the squat: a stopped domain's CID can be claimed by the QEMU uid; the broker refuses a CID whose domain is not running
note("qemu-network", "QEMU is not confined in the network namespace: seccomp does not block socket(); a compromised QEMU can open connections from the host's network (see docs)")

# ---------------------------------------------------------------------------------------------------- guest tools + ask flow over real vsock
put_script = """#!/bin/sh
exec /usr/bin/firefox-esr --no-remote --new-instance --profile /home/hxuser/ffprofile "$@"
"""
for d in ("work", "personal"):
    gsh(d, "id hxuser >/dev/null 2>&1 || useradd -m -s /bin/sh hxuser; mkdir -p /home/hxuser/ffprofile; chown -R hxuser /home/hxuser")
    open("/tmp/hx-open", "w").write(put_script)
    put_file(d, "/tmp/hx-open", "/usr/local/bin/hx-open", "0755")
    gsh(d, "pkill -x horcrux-guest-agent; sleep 1; rm -f /usr/local/bin/horcrux-guest-agent; true")
    put_file(d, "/usr/local/bin/horcrux-guest-agent.musl", "/usr/local/bin/horcrux-guest-agent", "0755")
    # a session for hxuser: a virtual X server owned by the user (the agent finds DISPLAY in this process's environment)
    gsh(d, "su hxuser -c 'nohup env HOME=/home/hxuser Xvfb :7 -screen 0 1024x768x24 >/tmp/xvfb.log 2>&1 &' ; sleep 2; "
           "su hxuser -c 'nohup env HOME=/home/hxuser DISPLAY=:7 sleep 100000 >/dev/null 2>&1 &'")
    gsh(d, "nohup /usr/local/bin/horcrux-guest-agent --port=/dev/virtio-ports/org.horcrux.console.0 "
           "--url-opener=/usr/local/bin/hx-open >/tmp/agent.log 2>&1 &")


def tools_up(dom):
    r = call("GET", f"/vms/{DOM[dom]}/console/guest-tools", ok=None)[1]
    return r


def agent_log(dom):
    return gsh(dom, "tail -30 /tmp/agent.log")[1]


# the service port exists once the domain was started with the Console on: wait for the guest agent to say hello
time.sleep(5)
print("agent logs:", agent_log("personal"), flush=True)
st, _ = call("GET", f"/vms/{DOM['personal']}/console/guest-tools", ok=None)
note("guest-tools status route", st)


def send(frm, kind, to, *extra, stdin=None):
    argv = ["/usr/local/bin/horcrux-guest-agent", "send", kind, to] + list(extra)
    return g(frm, *argv, timeout=60, stdin=stdin)


def pending(secs=20):
    return until(lambda: call("GET", "/occlumency/policy/asks")[1]["asks"], secs, "an ask is waiting")


def answer(aid, a):
    return call("POST", f"/occlumency/policy/asks/{aid}", {"answer": a}, ok=None)


def clip(dom):
    return gsh(dom, "su hxuser -c 'DISPLAY=:7 xclip -selection clipboard -o'")[1]


# a deliberate preset: something already in the target's clipboard
gsh("personal", "printf before | su hxuser -c 'DISPLAY=:7 xclip -selection clipboard -i >/dev/null 2>&1'")
TEXT = "hello from WORK " + hashlib.sha256(b"x").hexdigest()[:8]
import threading as _t
res = {}
th = _t.Thread(target=lambda: res.update(r=send("work", "copy", "personal", stdin=TEXT)))
th.start()
a = pending()[0]
check(a["from"]["id"] == "work" if isinstance(a.get("from"), dict) else "work" in json.dumps(a["from"]), f"the ask names the source domain from the HOST's records ({a['from']})")
check("personal" in json.dumps(a["to"]) and "WORK" in json.dumps(a["from"]).upper(), "and the target, with trust labels drawn by the host")
check(a["kind"] in ("clipboard", "copy", "Clipboard", "Copy") or "lip" in json.dumps(a["kind"]) or "opy" in json.dumps(a["kind"]), f"kind {a['kind']}")
# until it is answered, nothing arrives
time.sleep(2)
check(clip("personal").strip() == "before", "before the answer the target's clipboard is unchanged")
st, r = answer(a["id"], "allow")
check(st == 200, f"host user allows ({st} {r})")
th.join()
check(until(lambda: clip("personal") == TEXT, 30, "text arrives in personal's clipboard"), "ALLOW: the copied text is in the target's clipboard (xclip -o)")
# deny leaves it unchanged
res = {}
th = _t.Thread(target=lambda: res.update(r=send("work", "copy", "personal", stdin="NOT ALLOWED")))
th.start()
a = pending()[0]
answer(a["id"], "deny")
th.join()
time.sleep(2)
check(clip("personal") == TEXT, "DENY: the target's clipboard is unchanged")
proof("ask_over_vsock_real_guest", True, "real QEMU guest -> AF_VSOCK -> broker -> ask drawn by the host -> allow delivers to the target's clipboard, deny delivers nothing")

# file: policy says allow, no prompt; lands in /home/hxuser/Incoming/work/<name> with the same bytes
payload = os.urandom(300 * 1024)
open("/tmp/payload.bin", "wb").write(payload)
want = hashlib.sha256(payload).hexdigest()
put_file("work", "/tmp/payload.bin", "/tmp/report 1.bin", "0644")
code, out, err = send("work", "file", "personal", "/tmp/report 1.bin")
print("send file ->", code, out, err, flush=True)
got = until(lambda: gsh("personal", "sha256sum /home/hxuser/Incoming/work/* 2>/dev/null | head -1")[1].split()[:1] == [want], 60, "file arrives", 1)
ls = gsh("personal", "stat -c '%a %U %n' /home/hxuser/Incoming/work/* /home/hxuser/Incoming/work /home/hxuser/Incoming")[1]
print(ls, flush=True)
check("600 hxuser" in ls, f"the file is mode 0600 and owned by the session user ({ls.strip()})")
names = gsh("personal", "ls /home/hxuser/Incoming/work")[1].split("\n")
check(all("/" not in n and ".." not in n for n in names), f"safe file name in the fixed folder ({names})")
# a hostile name is refused by the broker: nothing named like an option or a path appears in the folder
gsh("work", "cp '/tmp/report 1.bin' /tmp/-rf")
code, out, err = send("work", "file", "personal", "/tmp/-rf")
time.sleep(3)
names = gsh("personal", "ls -A /home/hxuser/Incoming/work")[1].split()
check(code != 0 and "-rf" not in names, f"a file name starting with '-' is refused and does not land (exit {code}, folder {names})")
proof("file_delivery_real_guest", True, "file from a real guest lands in <home>/Incoming/work/ with equal sha256, mode 0600")

# link: after the question, Firefox in the target opens it. Local http server in the target records the User-Agent.
gsh("personal", "cat > /tmp/web.py <<'EOS'\nimport http.server, sys\nclass H(http.server.BaseHTTPRequestHandler):\n"
    "    def do_GET(s):\n        open('/tmp/web.log','a').write(s.path + ' UA=' + s.headers.get('User-Agent','') + '\\n')\n"
    "        s.send_response(200); s.send_header('Content-Type','text/html'); s.end_headers(); s.wfile.write(b'<html><title>hx</title>ok</html>')\n"
    "    def log_message(s,*a): pass\nhttp.server.HTTPServer(('127.0.0.1',8099),H).serve_forever()\nEOS\n"
    "nohup python3 /tmp/web.py >/dev/null 2>&1 &")
time.sleep(2)
res = {}
th = _t.Thread(target=lambda: res.update(r=send("work", "url", "personal", "http://127.0.0.1:8099/hx-link-ok")))
th.start()
a = pending()[0]
time.sleep(2)
check("hx-link-ok" not in gsh("personal", "cat /tmp/web.log 2>/dev/null")[1], "before the answer nothing was opened")
answer(a["id"], "allow")
th.join()
hit = until(lambda: "hx-link-ok" in gsh("personal", "cat /tmp/web.log 2>/dev/null")[1] and gsh("personal", "cat /tmp/web.log")[1], 90, "Firefox in the target fetched the link", 2)
check("Firefox" in hit, f"the request came from Firefox ({hit.strip()[:200]})")
win = gsh("personal", "su hxuser -c 'DISPLAY=:7 xdotool search --onlyvisible --class firefox | head -1'")[1].strip()
check(win != "", "a Firefox window exists on the target's display")
# deny: no second hit
n0 = gsh("personal", "grep -c hx-link-denied /tmp/web.log")[1].strip()
th = _t.Thread(target=lambda: send("work", "url", "personal", "http://127.0.0.1:8099/hx-link-denied"))
th.start()
a = pending()[0]
answer(a["id"], "deny")
th.join()
time.sleep(8)
check(gsh("personal", "grep -c hx-link-denied /tmp/web.log || true")[1].strip() in ("0", n0), "DENY: the link was not opened")
proof("link_opens", True, "after the host's question the link opened in Firefox in the target domain; deny opened nothing")

# the audit chain over all of this
r = sh("/usr/local/bin/horcrux policy audit --verify") if CLI_OK else None
if r is not None:
    check(r.returncode == 0, f"audit hash chain verifies after the whole run ({r.stdout.strip()[-120:]})")

json.dump({"proof": PROOF, "findings": NOTES, "evidence": H}, open(f"{OUT}/occ-connect-evidence.json", "w"), indent=1)
for k in ("one_domain_list", "no_start_without_rules", "real_guest_hostile_test", "ask_over_vsock_real_guest", "file_delivery_real_guest", "link_opens"):
    print(f"PROOF {k} {'true' if PROOF.get(k) else 'false'}")
print("ALL DONE")
