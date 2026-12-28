#!/usr/bin/env python3
"""Driven by unprivileged_api_e2e.sh. `prepare` runs against a root API (creates VM records and disks);
`run` runs against the API as the plain account `horcrux` with the root helper. Prints `ok - <what>`."""
import json, os, pwd, socket, ssl, struct, subprocess, sys, time, urllib.error, urllib.request

API = "https://127.0.0.1:8006/api"
SOCK = "/run/horcrux-helper/helper.sock"
CTX = ssl.create_default_context(); CTX.check_hostname = False; CTX.verify_mode = ssl.CERT_NONE
TOKEN = None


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


def sh(cmd):
    return subprocess.run(cmd, shell=True, capture_output=True, text=True)


def login():
    global TOKEN
    _, r = call("POST", "/auth/login", {"username": "admin", "password": "admin"}, ok=(200,))
    TOKEN = r.get("ticket") or r.get("token")


def new_vm(vm, nets):
    body = {"id": vm, "name": vm, "hypervisor": "qemu", "architecture": "x86_64", "cpus": 1, "memory": 128,
            "disk_size": 1, "status": "stopped", "display": {"protocol": "none", "video": "std", "sound": "none"},
            "hardware": {"nets": nets}}
    call("POST", "/vms", body)


def status_of(pid):
    out = {}
    for l in open(f"/proc/{pid}/status"):
        k, _, v = l.partition(":")
        out[k] = v.strip()
    return out


def gone(pid):
    """Not running any more (the container's PID 1 does not reap, so a dead child stays a zombie)."""
    try:
        st = open(f"/proc/{pid}/stat").read().rsplit(")", 1)[1].split()[0]
    except OSError:
        return True
    return st in ("Z", "X")


def pid_of(vm):
    return int(open(f"/var/run/horcrux-vm-{vm}.pid").read().strip())


# ---- raw talk to the helper, as a given uid (the taken-over API process is the model) ----
def helper_ask(body, uid=None, gid=None, timeout=5):
    """Send one frame (bytes) and return the parsed reply, or None when the helper closed the connection."""
    r, w = os.pipe()
    pid = os.fork()
    if pid == 0:
        try:
            os.close(r)
            if uid is not None:
                os.setgroups([]); os.setgid(gid); os.setuid(uid)
            s = socket.socket(socket.AF_UNIX); s.settimeout(timeout); s.connect(SOCK)
            s.sendall(body)
            hdr = b""
            while len(hdr) < 4:
                c = s.recv(4 - len(hdr))
                if not c:
                    break
                hdr += c
            out = b""
            if len(hdr) == 4:
                n = struct.unpack(">I", hdr)[0]
                while len(out) < n:
                    c = s.recv(n - len(out))
                    if not c:
                        break
                    out += c
            os.write(w, out)
        except Exception as e:  # connect refused / reset: "no answer"
            os.write(w, b"")
        finally:
            os._exit(0)
    os.close(w)
    data = b""
    while True:
        c = os.read(r, 65536)
        if not c:
            break
        data += c
    os.waitpid(pid, 0)
    os.close(r)
    return json.loads(data) if data else None


def frame(obj):
    b = obj if isinstance(obj, bytes) else json.dumps(obj).encode()
    return struct.pack(">I", len(b)) + b


def req(op):
    return frame({"v": 1, "id": 1, "call": op})


def prepare():
    login()
    new_vm("up-a", [])
    new_vm("up-nic", [{"model": "virtio", "bridge": "isobr0"}])
    print("ok - VM records and disks created by the root API (storage family: still root)")


def run():
    login()
    api_pid = int(open("/tmp/api.pid").read()) if os.path.exists("/tmp/api.pid") else int(sh("pgrep -x horcrux-api | head -1").stdout)
    st = status_of(api_pid)
    uid = int(st["Uid"].split()[0])
    horcrux = pwd.getpwnam("horcrux")
    check(uid == horcrux.pw_uid and uid != 0, f"the API runs as account horcrux (uid {uid}), not root")
    check(st["Uid"].split() == [str(uid)] * 4, "real, effective, saved uid of the API are all the account's")
    # the units give it CAP_NET_BIND_SERVICE (bit 10) for ports 443/80 and nothing else
    check(int(st["CapEff"], 16) & ~0x400 == 0 and int(st["CapPrm"], 16) & ~0x400 == 0 and int(st["CapBnd"], 16) & ~0x400 == 0,
          f"the API process has no capability but (at most) bind-to-low-ports (eff {st['CapEff']}, bnd {st['CapBnd']})")
    check(st.get("NoNewPrivs") == "1", "the API process has no_new_privs")

    # --- family 1: VM start / stop ---
    call("POST", "/vms/up-a/start")
    time.sleep(1)
    pid = pid_of("up-a")
    s = status_of(pid)
    vm_uid = int(s["Uid"].split()[0])
    cmd = open(f"/proc/{pid}/cmdline").read().split("\0")
    check(vm_uid >= 300000, f"QEMU of up-a runs as its own account {vm_uid}")
    check(s["Seccomp"] == "2" and "-sandbox" in cmd, "QEMU of up-a runs under seccomp (-sandbox)")
    check(int(s["CapEff"], 16) == 0 and s.get("NoNewPrivs") == "1", "QEMU of up-a has no capabilities, no_new_privs")
    check(os.stat(f"/var/run/horcrux-vm-up-a.pid").st_uid == 0, "the pidfile belongs to root (the API cannot forge it)")
    _, v = call("GET", "/vms/up-a")
    check(v.get("status") == "running", f"the API reports it running ({v.get('status')})")
    call("POST", "/vms/up-a/stop")
    for _ in range(60):
        if gone(pid):
            break
        time.sleep(0.5)
    check(gone(pid), "stop: the QEMU process is gone")
    check(not os.path.exists("/var/run/horcrux-vm-up-a.pid"), "stop: the pidfile is gone")

    # --- family 2: tap on a bridge, nftables, all by the helper ---
    call("POST", "/vms/up-nic/start")
    time.sleep(1)
    link = sh("ip -o link show master isobr0").stdout
    check("tap" in link or "hx" in link, f"the tap of up-nic is on bridge isobr0: {link.strip()}")
    rule = {"id": "unpriv-1", "enabled": True, "action": "DROP", "direction": "in", "protocol": "tcp",
            "source": None, "dest": None, "sport": None, "dport": "9999", "comment": "unpriv", "log": False, "position": 0}
    call("POST", "/firewall/rules", rule)
    call("POST", "/firewall/datacenter/apply")
    rs = sh("nft list ruleset").stdout
    check("tcp dport 9999" in rs and "drop" in rs, "a firewall rule applied through the API reached the kernel (nft, via the helper)")
    call("POST", "/vms/up-nic/stop")
    time.sleep(1)
    check("tap" not in sh("ip -o link show master isobr0").stdout, "stop: the tap is removed from the bridge")

    # --- the helper refuses what a taken-over API process would try (as the API's own uid) ---
    h = (horcrux.pw_uid, horcrux.pw_gid)
    r = helper_ask(req({"op": "ping"}), *h)
    check(r and r["code"] == "ok", "the API account may talk to the helper")
    nobody = pwd.getpwnam("nobody")
    r = helper_ask(req({"op": "ping"}), nobody.pw_uid, nobody.pw_gid)
    check(r is None or r["code"] == "denied", "another account is refused (socket mode or peer credentials)")
    for op, what in [
        ({"op": "run", "argv": ["id"]}, "a free command is not an operation"),
        ({"op": "vm_launch", "vm_id": "up-a", "binary": "/bin/sh", "args": ["-c", "id"]}, "a binary that is not on the QEMU list"),
        ({"op": "vm_launch", "vm_id": "up-a", "binary": "/usr/bin/qemu-system-x86_64",
          "args": ["-drive", "file=/etc/shadow,format=raw"]}, "a disk outside the policy roots"),
        ({"op": "vm_launch", "vm_id": "up-a", "binary": "/usr/bin/qemu-system-x86_64",
          "args": ["-drive", "file=/var/lib/horcrux/vms/../../../etc/shadow,format=raw"]}, "a path with .."),
        ({"op": "vm_launch", "vm_id": "../x", "binary": "/usr/bin/qemu-system-x86_64", "args": []}, "a VM id with a path in it"),
        ({"op": "vm_launch", "vm_id": "up-a", "binary": "/usr/bin/qemu-system-x86_64",
          "args": ["-chardev", "pipe,id=x,path=/etc/cron.d/x"]}, "an option that is not allowed"),
        ({"op": "vm_grant", "vm_id": "up-a", "path": "/etc/shadow", "access": "rw"}, "an ACL grant outside the roots"),
        ({"op": "nft", "cmd": {"verb": "flush_table", "family": "inet", "table": "filter"}}, "an nft table that is not Horcrux's"),
        ({"op": "tap_create", "vm_id": "up-a", "index": 0, "bridge": "lo", "vlan": None, "rate_mbps": None}, "a tap on a device that is not a bridge"),
    ]:
        r = helper_ask(req(op), *h)
        check(r is not None and r["code"] in ("refused", "malformed", "needs_root", "failed"), f"hostile: {what} -> {r and r['code']}")
    # a symlink planted inside a policy root (root made it for the test; the API itself cannot write there)
    os.symlink("/etc/shadow", "/var/lib/horcrux/vms/evil.img")
    r = helper_ask(req({"op": "vm_grant", "vm_id": "up-a", "path": "/var/lib/horcrux/vms/evil.img", "access": "ro"}), *h)
    check(r is not None and r["code"] == "refused", "hostile: a symlink inside the roots is refused")
    os.unlink("/var/lib/horcrux/vms/evil.img")
    # huge, cut-off and garbage frames: the helper stays up and answers the next caller
    for what, data in [("a 10 MB frame", struct.pack(">I", 10_000_000) + b"x" * 1000),
                       ("a cut-off frame", struct.pack(">I", 500) + b'{"v":1,'),
                       ("garbage", b"\xff\xfe\x00\x01not json at all")]:
        helper_ask(data, *h, timeout=3)
        r = helper_ask(req({"op": "ping"}), *h)
        check(r and r["code"] == "ok", f"hostile: after {what} the helper still answers")
    check(sh("pgrep -x horcrux-helperd").returncode == 0, "the helper process is still up")

    # --- no silent fallback to root: without the helper a start fails and nothing runs ---
    sh(os.environ.get("HX_STOP_HELPER", "kill $(cat /tmp/helper.pid)")); time.sleep(1)
    s, body = call("POST", "/vms/up-a/start", ok=None)
    time.sleep(1)
    check(s >= 400, f"helper gone: the start is refused, not done as root (status {s})")
    check(sh("pgrep -f '[q]emu-system-x86_64.*up-a'").returncode != 0, "helper gone: no QEMU of up-a was started")
    print("ALL OK")


if __name__ == "__main__":
    {"prepare": prepare, "run": run}[sys.argv[1]]()
