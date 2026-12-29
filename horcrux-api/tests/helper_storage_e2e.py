#!/usr/bin/env python3
"""Driven by helper_storage_init_e2e.sh against REAL ZFS (loop-file pools, never a disk). `prepare`: the API runs as root with the
switch off. `run`: the API runs as the account `horcrux` and the root helper does the ZFS work. Same lifecycle both times (a
volume, snapshots, resize, rollback, delete through the REST API); `run` also asks the helper, as the API's account, for everything it
must refuse (the system pool, another product's data, an unmarked dataset, a volume that is mounted) and shows nothing changed."""
import json, os, socket, ssl, struct, subprocess, sys, time, urllib.error, urllib.request

API = "https://127.0.0.1:8006/api"
SOCK = "/run/horcrux-helper/helper.sock"
CTX = ssl.create_default_context(); CTX.check_hostname = False; CTX.verify_mode = ssl.CERT_NONE
TOKEN = None
ROOT_DS = "hxpool/horcrux"          # the helper policy's zfs_roots entry
PHASE = sys.argv[1]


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


def wait_node(path, secs=15):
    # containers have no udev: the init script runs a small loop that makes the node, so give it a moment
    end = time.time() + secs
    while time.time() < end and not os.path.exists(path):
        time.sleep(0.2)
    return os.path.exists(path)


def sh(cmd):
    return subprocess.run(cmd, shell=True, capture_output=True, text=True)


def zfs_exists(name):
    return sh(f"zfs list -H -o name {name}").returncode == 0


def mark(name):
    return sh(f"zfs get -H -o value,source horcrux:managed {name}").stdout.strip().replace("\t", " ")


def login():
    global TOKEN
    _, r = call("POST", "/auth/login", {"username": "admin", "password": "admin"}, ok=(200,))
    TOKEN = r.get("ticket") or r.get("token")


CLIENT = r'''
import json, socket, struct, sys
op = json.loads(sys.argv[1])
s = socket.socket(socket.AF_UNIX); s.connect("/run/horcrux-helper/helper.sock")
b = json.dumps({"v": 1, "id": 1, "call": op}).encode()
s.sendall(struct.pack(">I", len(b)) + b)
n = struct.unpack(">I", s.recv(4))[0]; d = b""
while len(d) < n: d += s.recv(n - len(d))
print(d.decode())
'''


def as_api(op):
    """One frame to the helper socket from the account horcrux (what a taken-over API could send)."""
    r = sh("setpriv --reuid=horcrux --regid=horcrux --groups=horcrux python3 -c '%s' '%s'" % (CLIENT, json.dumps(op)))
    if r.returncode != 0:
        raise SystemExit("FAIL helper client: " + r.stderr)
    return json.loads(r.stdout)


def refused(op, what):
    r = as_api(op)
    check(r["code"] in ("refused", "malformed"), f"{what}: the helper says {r['code']} ({r.get('message', '')[:90]})")


def lifecycle(tag):
    _, p = call("POST", "/storage/pools", {"name": f"zfs-{tag}", "storage_type": "zfs", "path": ROOT_DS})
    pid = p["id"]
    base = f"/storage/pools/{pid}/volumes"
    v = f"{tag}-v1"
    call("POST", base, {"name": v, "size": 1})
    ds = f"{ROOT_DS}/{v}"
    check(zfs_exists(ds), f"{tag}: the volume exists as a real zvol")
    check(mark(ds) == "1 local", f"{tag}: the helper marked the volume it created ({mark(ds)})")
    check(wait_node(f"/dev/zvol/{ds}"), f"{tag}: its device node is there")
    # the snapshot routes answer with a volume-chain view, which a ZFS pool has none of (400 after the work is done, as on main):
    # the real state of the pool is what counts here
    st, _ = call("POST", f"{base}/{v}/snapshots", {"name": "s1"}, ok=None)
    check(f"{ds}@s1" in sh(f"zfs list -t snapshot -H -o name -r {ds}").stdout, f"{tag}: the snapshot exists ({st})")
    call("POST", f"{base}/{v}/resize", {"size": 2})
    check(sh(f"zfs get -H -p -o value volsize {ds}").stdout.strip() == str(2 << 30), f"{tag}: grown to 2 GiB")
    if tag != "prepare":
        # with the switch off the API runs the same zfs call as before (no shrink guard, as on main); the helper refuses it
        st, _ = call("POST", f"{base}/{v}/resize", {"size": 1}, ok=None)
        check(st in (400, 409, 422, 424), f"{tag}: shrinking is refused ({st})")
    st, _ = call("POST", f"{base}/{v}/snapshots/s1/rollback", ok=None)
    check(zfs_exists(ds), f"{tag}: the rollback left the volume ({st})")
    sh(f"zfs destroy {ds}@s1")  # no ZFS snapshot-delete route exists (the DELETE route is chain-only)
    check("s1" not in sh(f"zfs list -t snapshot -H -o name -r {ds}").stdout, f"{tag}: the snapshot is gone")
    return pid, base, v, ds


def main():
    login()
    pid, base, v, ds = lifecycle(PHASE)
    # a volume an older Horcrux made (no mark)
    sh(f"zfs create -V 16M {ROOT_DS}/{PHASE}-old")
    if PHASE == "prepare":
        call("DELETE", f"{base}/{PHASE}-old")
        check(not zfs_exists(f"{ROOT_DS}/{PHASE}-old"), "switch off: an old unmarked volume is deleted as always")
        call("DELETE", f"{base}/{v}")
        check(not zfs_exists(ds), "switch off: the volume is deleted")
        # the volume the 'run' phase will find: made by the old version, unmarked
        sh(f"zfs create -V 16M {ROOT_DS}/upgraded-disk")
        return
    # ---- run: the API is the plain account, the helper does it ------------------------------------------------------------
    pid_api = sh("pgrep -x horcrux-api | head -1").stdout.strip()
    check(sh(f"ps -o user= -p {pid_api}").stdout.strip() == "horcrux", "the API runs as the account horcrux")
    check(sh("setpriv --reuid=horcrux --regid=horcrux --clear-groups zfs destroy hxpool/decoy/data").returncode != 0,
          "the account cannot run zfs destroy itself")
    keep = ["hxpool", "hxpool/decoy", "hxpool/decoy/data", "hxsys", "hxsys/ROOT", "hxsys/ROOT/os", ROOT_DS, f"{ROOT_DS}/{PHASE}-old"]
    for d in keep[2:]:
        for rec in (False, True):
            refused({"op": "zfs_destroy", "dataset": d, "recursive": rec}, f"destroy {d} recursive={rec}")
    # a scrub only reads: allowed for a pool that holds a root of the policy, refused for the system pool
    r = as_api({"op": "zpool_scrub", "pool": "hxpool", "stop": False})
    check(r["code"] == "ok", f"scrub hxpool (holds the root): the helper says {r['code']}")
    refused({"op": "zpool_scrub", "pool": "hxsys", "stop": False}, "scrub hxsys")
    refused({"op": "zfs_volume_create", "dataset": "hxpool/evil", "size_bytes": 1 << 20, "sparse": False, "vm_id": None}, "create outside the root")
    refused({"op": "zfs_volume_create", "dataset": "hxsys/ROOT/evil", "size_bytes": 1 << 20, "sparse": False, "vm_id": None}, "create in the system pool")
    refused({"op": "zfs_rollback", "dataset": "hxsys/ROOT/os", "snap": "x"}, "rollback the system dataset")
    refused({"op": "zfs_destroy", "dataset": "hxpool/horcrux/../decoy/data", "recursive": False}, "dotdot name")
    refused({"op": "zfs", "args": ["destroy", "-r", "hxsys"]}, "a free command line")
    for d in keep:
        check(zfs_exists(d), f"still there: {d}")
    # an unmarked volume below the root: the API's delete is refused (upgrade not adopted yet), then adopted, then fine
    st, _ = call("DELETE", f"{base}/{PHASE}-old", ok=None)
    check(st >= 400 and zfs_exists(f"{ROOT_DS}/{PHASE}-old"), f"an unmarked volume is not deleted by the API ({st})")
    st, body = call("DELETE", f"{base}/upgraded-disk", ok=None)
    check(st >= 400 and zfs_exists(f"{ROOT_DS}/upgraded-disk"), f"the upgraded install's volume waits for adoption ({st}): {str(body)[:100]}")
    out = sh("horcrux-helperd adopt --policy /etc/horcrux/helper/policy.toml")
    check(out.returncode == 0 and "upgraded-disk" in out.stdout, "adopt marks what the old version made: " + out.stdout.strip().replace("\n", "; "))
    check(mark(f"{ROOT_DS}/upgraded-disk") == "1 local", "the adopted volume carries the mark")
    check(mark("hxpool/decoy/data") == "- -", "adopt left the other product's data alone")
    call("DELETE", f"{base}/upgraded-disk")
    check(not zfs_exists(f"{ROOT_DS}/upgraded-disk"), "after adoption the API deletes it")
    # a mounted volume is in use
    wait_node(f"/dev/zvol/{ds}")
    sh(f"mkfs.ext4 -q -F /dev/zvol/{ds} && mkdir -p /mnt/hxbusy && mount /dev/zvol/{ds} /mnt/hxbusy")
    st, body = call("DELETE", f"{base}/{v}", ok=None)
    check(st >= 400 and zfs_exists(ds), f"a mounted volume is not deleted ({st}): {str(body)[:120]}")
    sh("umount /mnt/hxbusy")
    call("DELETE", f"{base}/{v}")
    check(not zfs_exists(ds), "unmounted, the volume is deleted")
    # the helper stops: storage calls fail, they are not done by the API
    if os.environ.get("HX_STOP_HELPER"):
        sh(os.environ["HX_STOP_HELPER"]); time.sleep(1)
        st, body = call("POST", base, {"name": "nohelper", "size": 1}, ok=None)
        check(st >= 400 and not zfs_exists(f"{ROOT_DS}/nohelper"), f"without the helper nothing is created ({st})")
    print("STORAGE E2E OK")


main()
