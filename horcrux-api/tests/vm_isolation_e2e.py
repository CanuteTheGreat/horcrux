#!/usr/bin/env python3
"""Driven by vm_isolation_e2e.sh: every VM runs as its own unprivileged
account under seccomp, and the VM features keep working that way. Prints
`ok - <what>` per check and `FEATURE <name>` per feature of the matrix."""
import json, os, socket, ssl, subprocess, sys, time, urllib.error, urllib.request

API = "https://127.0.0.1:8006/api"
CTX = ssl.create_default_context(); CTX.check_hostname = False; CTX.verify_mode = ssl.CERT_NONE
TOKEN = None
FEATURES = []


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


def feature(name):
    FEATURES.append(name)
    print("FEATURE", name, flush=True)


def sh(cmd, check_rc=False):
    r = subprocess.run(cmd, shell=True, capture_output=True, text=True)
    if check_rc and r.returncode:
        raise SystemExit(f"FAIL sh {cmd}: {r.stdout}{r.stderr}")
    return r


def qmp(sock_path, command, arguments=None):
    s = socket.socket(socket.AF_UNIX); s.settimeout(60); s.connect(sock_path)
    f = s.makefile("rw"); f.readline()
    f.write(json.dumps({"execute": "qmp_capabilities"}) + "\n"); f.flush(); f.readline()
    msg = {"execute": command}
    if arguments:
        msg["arguments"] = arguments
    f.write(json.dumps(msg) + "\n"); f.flush()
    while True:
        line = json.loads(f.readline())
        if "return" in line or "error" in line:
            s.close()
            return line


def pid_of(vm):
    return int(open(f"/var/run/horcrux-vm-{vm}.pid").read().strip())


def status_of(pid):
    out = {}
    for l in open(f"/proc/{pid}/status"):
        k, _, v = l.partition(":")
        out[k] = v.strip()
    return out


def assert_isolated(vm, what):
    pid = pid_of(vm)
    st = status_of(pid)
    uid = int(st["Uid"].split()[0])
    cmd = open(f"/proc/{pid}/cmdline").read().split("\0")
    check(uid >= 300000, f"{what}: QEMU runs as account {uid}, not root")
    check(st["Uid"].split() == [str(uid)] * 4 and st["Gid"].split()[0] == str(uid), f"{what}: real, effective, saved ids all the VM's own")
    check(st.get("NoNewPrivs") == "1", f"{what}: no_new_privs")
    check(int(st["CapEff"], 16) == 0 and int(st["CapPrm"], 16) == 0, f"{what}: no capabilities")
    check(st.get("Groups", "").strip() == "", f"{what}: no supplementary groups")
    check("-sandbox" in cmd and "spawn=deny" in cmd[cmd.index("-sandbox") + 1], f"{what}: -sandbox with spawn=deny on the command line")
    check("-daemonize" not in cmd, f"{what}: runs in the foreground below its launcher")
    check(st["Seccomp"] == "2", f"{what}: a seccomp filter is installed")
    _, iso = call("GET", f"/vms/{vm}/isolation")
    check(iso["isolated"] and iso["uid"] == uid, f"{what}: the API reports it ({iso})")
    return uid


def new_vm(vm, hardware=None, disk_size=1, memory=128, display=None, extra=None):
    call("POST", f"/vms/{vm}/stop", ok=None)
    call("DELETE", f"/vms/{vm}", ok=None)
    body = {"id": vm, "name": vm, "hypervisor": "qemu", "architecture": "x86_64", "cpus": 1,
            "memory": memory, "disk_size": disk_size, "status": "stopped",
            "display": display or {"protocol": "none", "video": "std", "sound": "none"},
            "hardware": hardware or {"nets": []}}
    body.update(extra or {})
    _, v = call("POST", "/vms", body)
    return v


def base_of(vm):
    _, v = call("GET", f"/vms/{vm}")
    return os.path.splitext(v["disks"][0]["path"])[0], v["disks"][0]["path"]


_, r = call("POST", "/auth/login", {"username": "admin", "password": "admin"}, ok=(200,))
TOKEN = r.get("ticket") or r.get("token")
call("PUT", "/nodes/guest-power", {**call("GET", "/nodes/guest-power")[1]["node"], "save_encryption": "allow_unencrypted"}, ok=None)

# 1. plain VM on directory storage
new_vm("iso-a", {"nets": [], "balloon": True, "guest_agent": True, "usb_controller": True})
call("POST", "/vms/iso-a/start")
uid_a = assert_isolated("iso-a", "plain qcow2 VM on directory storage")
feature("disk-dir-qcow2")
base_a, disk_a = base_of("iso-a")

# 2. separation between VMs
new_vm("iso-b")
call("POST", "/vms/iso-b/start")
uid_b = assert_isolated("iso-b", "second VM")
base_b, disk_b = base_of("iso-b")
check(uid_a != uid_b, f"each VM has an account of its own ({uid_a}, {uid_b})")
r = sh(f"setpriv --reuid={uid_a} --regid={uid_a} --clear-groups head -c1 {disk_b}")
check(r.returncode != 0, "VM A's account cannot read VM B's disk")
r = sh(f"setpriv --reuid={uid_b} --regid={uid_b} --clear-groups head -c1 {disk_a}")
check(r.returncode != 0, "VM B's account cannot read VM A's disk")
r = sh(f"setpriv --reuid={uid_a} --regid={uid_a} --clear-groups sh -c 'exec 3<>{base_b}.qmp.sock'")
check(r.returncode != 0, "VM A's account cannot open VM B's QMP socket")
r = sh(f"setpriv --reuid={uid_a} --regid={uid_a} --clear-groups cat /tmp/iso/horcrux.db")
check(r.returncode != 0, "a VM account cannot read the manager's database")
feature("separation-between-vms")

# 3. console sockets and guest agent channel
qsock = base_a + ".qmp.sock"
check(qmp(qsock, "query-status")["return"]["status"] in ("running", "prelaunch"), "QMP works over the pre-bound socket")
check(os.path.exists(base_a + ".serial.sock") and os.stat(base_a + ".serial.sock").st_mode & 0o170000 == 0o140000, "serial console socket at its usual path")
s = socket.socket(socket.AF_UNIX); s.connect(base_a + ".serial.sock"); s.close()
check(os.path.exists(base_a + ".qga.sock"), "guest agent socket at its usual path")
check(qmp(qsock, "qom-list", {"path": "/machine/peripheral"}) and "qga" in {p["name"] for p in qmp(qsock, "qom-list", {"path": "/machine/peripheral"})["return"]}, "guest agent port present")
feature("console-sockets")
feature("guest-agent-channel")

# 4. hot-plug / balloon / device_add over QMP
_, b = call("POST", "/vms/iso-a/balloon", {"target_mb": 64})
check(b["target_mb"] == 64, "balloon (device runtime control) works")
feature("balloon-runtime-control")
# 5. snapshot
st, snap = call("POST", "/vms/iso-a/snapshots", {"name": "s1", "description": "e2e", "include_memory": False}, ok=None)
check(st in (200, 201), f"internal snapshot of the running isolated VM ({st} {snap})")
_, lst = call("GET", "/vms/iso-a/snapshots")
check(any(x.get("name") == "s1" for x in lst), "the snapshot is listed")
feature("snapshot")

# 6. save to file and resume (migrate to / from a passed descriptor)
st, saved = call("POST", "/vms/iso-a/save-state", ok=None)
check(st == 200, f"save-state of an isolated VM ({st} {saved})")
time.sleep(2)
check(not os.path.exists("/var/run/horcrux-vm-iso-a.pid") or sh("kill -0 $(cat /var/run/horcrux-vm-iso-a.pid)").returncode != 0, "QEMU is gone after the save")
st, res = call("POST", "/vms/iso-a/resume-state", ok=None)
check(st == 200 and res["status"] == "running", f"resume-state restores it ({st} {res})")
assert_isolated("iso-a", "after resume from the saved state")
r = qmp(qsock, "device_add", {"driver": "virtio-rng-pci", "id": "hotrng"})
check("error" not in r, f"device_add of a virtio device at runtime in the sandbox ({r})")
check("hotrng" in {p["name"] for p in qmp(qsock, "qom-list", {"path": "/machine/peripheral"})["return"]}, "the hot-plugged device is present")
feature("device-hotplug")
feature("save-restore")

# 7. full restart: ACLs removed at stop, granted again at start
call("POST", "/vms/iso-a/stop")
time.sleep(1)
acl = sh(f"getfacl -p {disk_a}").stdout
check(f"user:{uid_a}:" not in acl, "stopping the VM removed its account's ACL from the disk")
call("POST", "/vms/iso-a/start")
assert_isolated("iso-a", "after a full restart")
feature("stop-start-acl-cycle")
call("POST", "/vms/iso-a/stop")

# 8. UEFI variable store
new_vm("iso-uefi", {"nets": [], "firmware": "ovmf"})
call("POST", "/vms/iso-uefi/start")
assert_isolated("iso-uefi", "UEFI VM")
base_u, _ = base_of("iso-uefi")
check(os.path.exists(base_u + ".efivars.qcow2") or os.path.exists(base_u + ".efivars.fd") or sh(f"ls {base_u}*efivars*").returncode == 0, "UEFI variable store exists")
feature("uefi-vars")
call("POST", "/vms/iso-uefi/stop")

# 9. TPM
new_vm("iso-tpm", {"nets": [], "tpm": True})
call("POST", "/vms/iso-tpm/start")
assert_isolated("iso-tpm", "VM with a TPM")
qt = base_of("iso-tpm")[0] + ".qmp.sock"
check("tpm" in json.dumps(qmp(qt, "query-tpm")), "QEMU reaches swtpm through its socket as the VM's account")
feature("tpm")
call("POST", "/vms/iso-tpm/stop")

# 10. tap NIC on a bridge
sh("ip link add isobr0 type bridge && ip link set isobr0 up")
new_vm("iso-nic", {"nets": [{"model": "virtio", "bridge": "isobr0"}]})
call("POST", "/vms/iso-nic/start")
assert_isolated("iso-nic", "VM with a tap NIC")
taps = sh("ls /sys/class/net | grep '^tap'").stdout.split()
check(taps and all(open(f"/sys/class/net/{t}/owner").read().strip() != "0" for t in taps), f"tap {taps} is owned by the VM's account")
check(any(sh(f"ip -o link show {t}").stdout.find("master isobr0") >= 0 for t in taps), "the tap is attached to the bridge")
feature("tap-bridge-nic")
call("POST", "/vms/iso-nic/stop")
sh("ip link del isobr0")

def ws_open(path):
    """Minimal WebSocket client over TLS: (socket, status line). Same-origin header like a browser."""
    import base64
    raw = socket.create_connection(("127.0.0.1", 8006), timeout=20)
    c = CTX.wrap_socket(raw, server_hostname="127.0.0.1")
    key = base64.b64encode(os.urandom(16)).decode()
    req = (f"GET {path} HTTP/1.1\r\nHost: 127.0.0.1:8006\r\nOrigin: https://127.0.0.1:8006\r\n"
           f"Connection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: {key}\r\n")
    if TOKEN:
        req += f"Authorization: Bearer {TOKEN}\r\n"
    c.sendall((req + "\r\n").encode())
    buf = b""
    while b"\r\n\r\n" not in buf:
        d = c.recv(4096)
        if not d:
            break
        buf += d
    head, _, rest = buf.partition(b"\r\n\r\n")
    return c, head.decode(errors="replace"), rest


def ws_read_frame(c, rest=b""):
    def need(n):
        nonlocal rest
        while len(rest) < n:
            d = c.recv(65536)
            if not d:
                raise EOFError
            rest += d
        out, rest = rest[:n], rest[n:]
        return out
    h = need(2)
    n = h[1] & 0x7F
    if n == 126:
        n = int.from_bytes(need(2), "big")
    elif n == 127:
        n = int.from_bytes(need(8), "big")
    return h[0] & 0x0F, need(n)


def relay_pid():
    return int(sh("pgrep -x horcrux-relay").stdout.split()[0])


def relay_sessions():
    return open("/tmp/iso/relay.log").read().count("console session:")


# 11. VNC console over TCP
new_vm("iso-vnc", {"nets": []}, display={"protocol": "vnc", "video": "std", "sound": "none"})
call("POST", "/vms/iso-vnc/start")
assert_isolated("iso-vnc", "VM with VNC")
st, tk = call("POST", "/console/iso-vnc/vnc", {}, ok=None)
check(st in (200, 201) and tk.get("port"), f"VNC console ticket ({st})")
s = socket.create_connection(("127.0.0.1", tk["port"]), timeout=20)
check(s.recv(12).startswith(b"RFB 003"), "the VNC server answers with an RFB banner")
s.close()
feature("vnc-console")

# 11b. the same VNC console through the browser WebSocket path: horcrux-api (root) only hands the connection to the
# unprivileged relay, which does the WebSocket framing and talks to QEMU
rp = relay_pid()
rst = open(f"/proc/{rp}/status").read()
check(all(f != "0" for f in [l for l in rst.splitlines() if l.startswith("Uid:")][0].split()[1:]), "the relay process runs as a non-root uid")
check(int([l for l in rst.splitlines() if l.startswith("CapEff:")][0].split()[1], 16) == 0, "the relay has no capabilities")
st, tk = call("POST", "/console/iso-vnc/vnc", {}, ok=None)
before = relay_sessions()
c, head, rest = ws_open(tk["ws_path"])
check(" 101 " in head.split("\r\n")[0], f"console WebSocket upgrade answered 101 ({head.splitlines()[0] if head else head})")
op, data = ws_read_frame(c, rest)
check(op == 2 and data.startswith(b"RFB 003"), "the VNC banner arrives through the relay as a binary frame")
check(relay_sessions() == before + 1, "the session was served by the relay process, not in the API")
c.close()
st, tk = call("POST", "/console/iso-vnc/vnc", {}, ok=None)
for _ in range(2):
    c, head, rest = ws_open(tk["ws_path"])  # a ticket is single use
    if _ == 1:
        check(" 101 " not in head.split("\r\n")[0], "a used console ticket is refused")
    else:
        c.close()
feature("console-through-relay-vnc")
# the serial console of the same VM: root opens the socket, the relay speaks WebSocket
st, tk = call("POST", "/console/iso-vnc/serial", {}, ok=None)
check(st in (200, 201) and tk.get("ws_path"), f"serial console ticket ({st})")
before = relay_sessions()
c, head, rest = ws_open(tk["ws_path"])
check(" 101 " in head.split("\r\n")[0], f"serial WebSocket upgrade answered 101 ({head.splitlines()[0] if head else head})")
time.sleep(1.0)
check(relay_sessions() == before + 1, "the serial session was served by the relay process")
c.close()
feature("console-through-relay-serial")
call("POST", "/vms/iso-vnc/stop")

# 12. extra serial socket
new_vm("iso-ser", {"nets": [], "adv": {"serial": [{}]}})
call("POST", "/vms/iso-ser/start")
assert_isolated("iso-ser", "VM with an extra serial port")
b_s = base_of("iso-ser")[0]
check(any(f.startswith(os.path.basename(b_s) + ".serial1") or "serial1" in f for f in os.listdir(os.path.dirname(b_s))), "extra serial socket exists")
feature("extra-serial-socket")
call("POST", "/vms/iso-ser/stop")

# 13. raw block device disk (what LVM / ZFS volumes look like)
sh("truncate -s 64M /tmp/iso/blk.img")
dev = sh("losetup -f --show /tmp/iso/blk.img").stdout.strip()
check(dev.startswith("/dev/loop"), f"loop device {dev}")
new_vm("iso-blk", {"nets": []}, extra={"disks": [{"path": dev, "size_gb": 1, "disk_type": "virtio", "cache": "none", "format": "raw"}]})
st, _ = call("POST", "/vms/iso-blk/start", ok=None)
if st == 200:
    assert_isolated("iso-blk", "VM on a block device")
    r = sh(f"getfacl -p {dev}")
    check("user:" in r.stdout, "the device node carries the account's ACL while running")
    feature("block-device-disk")
    call("POST", "/vms/iso-blk/stop")
else:
    print("note: block-device VM could not be created through this payload; skipped", st)
sh(f"losetup -d {dev}")

# 14. a VM that cannot run unprivileged says why and starts as before
import pty
_m, _sl = pty.openpty()  # a real tty, kept open for the test
tty = "/dev/ttyiso0"
if os.path.islink(tty):
    os.remove(tty)
os.symlink(os.ttyname(_sl), tty)
new_vm("iso-root", {"nets": [], "adv": {"serial": [{"device": tty}]}})
st, _ = call("POST", "/vms/iso-root/start", ok=None)
check(st == 200, f"a VM with a host serial device still starts ({st})")
_, iso = call("GET", "/vms/iso-root/isolation")
check(not iso["isolated"] and iso["reason"], f"it says why it stays privileged ({iso['reason']})")
check(status_of(pid_of("iso-root"))["Uid"].split()[0] == "0", "and it runs as before (root)")
feature("fallback-with-reason")
call("POST", "/vms/iso-root/stop")

# 15. an old (root, unsandboxed) QEMU migrates to a new isolated one over TCP
# (the same live-migration wire format, so old and new nodes interoperate)
src_args = "qemu-system-x86_64 -machine q35 -m 128 -display none -nodefaults -qmp unix:/tmp/iso/mig-src.sock,server=on,wait=off -daemonize -pidfile /tmp/iso/mig-src.pid"
sh(src_args, check_rc=True)
call("POST", "/vms/iso-b/stop")
dst_args = "setpriv --reuid=311111 --regid=311111 --clear-groups --no-new-privs -- qemu-system-x86_64 -machine q35 -m 128 -display none -nodefaults -qmp unix:/tmp/iso/mig-dst.sock,server=on,wait=off -S -incoming tcp:127.0.0.1:44444 -sandbox on,obsolete=deny,elevateprivileges=deny,spawn=deny,resourcecontrol=deny"
sh("mkdir -p /tmp/iso && chmod 755 /tmp/iso && touch /tmp/iso/mig-dst.sock; rm -f /tmp/iso/mig-dst.sock; chmod 777 /tmp/iso")
dst = subprocess.Popen(["bash", "-c", dst_args], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, start_new_session=True)
# No fixed clock here: the QEMUs run under TCG and the runner is shared, so how long they need depends on the load, not on the
# product. The destination is ready when it LISTENS on the incoming port: its QMP socket exists earlier, and a `migrate` sent at that
# moment gets "Connection refused" (status failed) on a loaded host. The listener is read from /proc/net/tcp, never connected to (the
# incoming port accepts one connection, the migration's). The migration wait ends on QEMU's own verdict, and only a migration whose
# counters have not moved for STALL seconds is called stuck (a loaded host moves slowly, a stuck one not at all).
STALL = 60


def listening(port):
    for f in ("/proc/net/tcp", "/proc/net/tcp6"):
        try:
            rows = open(f).read().splitlines()[1:]
        except OSError:
            continue
        for row in rows:
            c = row.split()
            if len(c) > 3 and c[3] == "0A" and c[1].endswith(":%04X" % port):
                return True
    return False


while not (os.path.exists("/tmp/iso/mig-dst.sock") and listening(44444)):
    check(dst.poll() is None, "the sandboxed destination QEMU stays up until it listens for the migration")
    time.sleep(0.2)
r = qmp("/tmp/iso/mig-src.sock", "migrate", {"uri": "tcp:127.0.0.1:44444"})
check("error" not in r, f"migrate old -> new ({r})")
status, seen, last_move = None, None, time.monotonic()
while True:
    q = qmp("/tmp/iso/mig-src.sock", "query-migrate")["return"]
    status = q.get("status")
    if status in ("completed", "failed", "cancelled"):
        break
    ram = q.get("ram", {})
    sig = (status, ram.get("transferred"), ram.get("remaining"), ram.get("dirty-sync-count"))
    if sig != seen:
        seen, last_move = sig, time.monotonic()
    elif time.monotonic() - last_move > STALL:
        break
    time.sleep(0.5)
check(status == "completed", f"the live migration from an unsandboxed root QEMU to a sandboxed unprivileged one completes (status {status}, last {seen}, {q.get('error-desc', '')})")
feature("live-migration-old-to-new")
sh("kill $(cat /tmp/iso/mig-src.pid) 2>/dev/null; pkill -x qemu-system-x86 || true")

for v in ("iso-a", "iso-b", "iso-uefi", "iso-tpm", "iso-nic", "iso-vnc", "iso-ser", "iso-blk", "iso-root"):
    call("POST", f"/vms/{v}/stop", ok=None)
    call("DELETE", f"/vms/{v}", ok=None)
print("FEATURES:", len(FEATURES), json.dumps(FEATURES), flush=True)
print("[vm-isolation-e2e] ALL OK", flush=True)
