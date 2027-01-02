"""A save that the node database confirmed survives a power cut (2027-01-01, migrate-old-installs run 74920: the API answered ok for memory 256, the power
went 1 s later and after the boot the older value was back: SQLite in WAL mode with synchronous=NORMAL appends to the log without fsync).

What it does, in one small Alpine guest with an ext4 disk and a ZFS pool:
  - a writer commits one row every 0.5 s with the SAME pragmas the node database uses (journal_mode=WAL, synchronous=<mode>) and reports each commit it
    was told about ("acked") to the host over a socket, the way the API confirms a save to its caller;
  - the host waits 0..2 s after the last ack (random) and SIGKILLs QEMU (the power cut), boots the guest again (journal replay / txg recovery) and reads the
    highest row that is on the disk;
  - lost = acked - present; age = how long before the last ack the newest surviving commit was acked.
Modes: `normal` (the old setting, measured, a NOTE: the loss is the evidence) and `full` (the product setting: must lose nothing, a CHECK).
Args: rounds=N (per filesystem and mode, default 2), modes=normal,full, fs=ext4,zfs, seed=N.
"""
import base64
import json
import os
import random
import socket
import sys
import threading
import time

sys.path.insert(0, os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))
from vmtest import Disk, Nic, NodeSpec, Test, cache  # noqa: E402

ALPINE = ("https://dl-cdn.alpinelinux.org/alpine/v3.24/releases/x86_64/alpine-virt-3.24.4-x86_64.iso",
          "157d353f8e54252cad2d9812a0d56bb7fa2231fc154a110e1d180d7480ef8b4f")
PORT = 18444
ROWS = 60
PERIOD = 0.5

WRITER = r'''
import os, socket, sqlite3, sys, time
path, mode, rows, period, host, port = sys.argv[1], sys.argv[2], int(sys.argv[3]), float(sys.argv[4]), sys.argv[5], int(sys.argv[6])
s = socket.create_connection((host, port), timeout=30)
c = sqlite3.connect(path, isolation_level=None)
c.execute("PRAGMA journal_mode=WAL")
c.execute("PRAGMA synchronous=" + mode)
c.execute("CREATE TABLE IF NOT EXISTS saves(k INTEGER PRIMARY KEY, v INTEGER)")
base = c.execute("SELECT COALESCE(MAX(k), 0) FROM saves").fetchone()[0]
os.sync()      # the file and its table exist on disk before the first save; only the saves are at stake
for i in range(1, rows + 1):
    k = base + i
    c.execute("INSERT INTO saves VALUES (?, ?)", (k, 256 + k))     # committed: the API would now answer ok
    s.sendall(("ACK %d\n" % k).encode())
    time.sleep(period)
s.sendall(b"DONE\n")
time.sleep(3600)   # like the node: the connection stays open (a clean close would checkpoint and fsync, which hides the loss)
'''
READER = r'''
import os, sqlite3, sys
try:
    c = sqlite3.connect(sys.argv[1])
    print("PRESENT", c.execute("SELECT COALESCE(MAX(k), 0) FROM saves").fetchone()[0], c.execute("PRAGMA integrity_check").fetchone()[0])
except Exception as e:      # a database whose first commits never reached the disk: no file, or no table yet
    print("PRESENT", 0, "unreadable:" + type(e).__name__, "file-exists=" + str(os.path.exists(sys.argv[1])))
'''


def put(node, path, data, mode="0755"):
    b = base64.b64encode(data).decode()
    node.succeed(f": > {path}.b64")
    for i in range(0, len(b), 1500):
        node.succeed(f"printf %s '{b[i:i + 1500]}' >> {path}.b64")
    node.succeed(f"base64 -d {path}.b64 > {path} && rm {path}.b64 && chmod {mode} {path}")


class Acks:
    """the host side of the confirmation channel: (k, host time) of every ack, and whether the writer finished"""
    def __init__(self):
        self.srv = socket.socket()
        self.srv.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
        self.srv.bind(("0.0.0.0", PORT))
        self.srv.listen(4)
        self.acks, self.done = [], False
        threading.Thread(target=self._run, daemon=True).start()

    def _run(self):
        while True:
            try:
                c, _ = self.srv.accept()
            except OSError:
                return
            threading.Thread(target=self._one, args=(c,), daemon=True).start()

    def _one(self, c):
        buf = b""
        while True:
            d = c.recv(4096)
            if not d:
                return
            buf += d
            while b"\n" in buf:
                ln, buf = buf.split(b"\n", 1)
                if ln.startswith(b"ACK "):
                    self.acks.append((int(ln[4:]), time.time()))
                elif ln == b"DONE":
                    self.done = True

    def reset(self):
        self.acks, self.done = [], False


def define(args):
    iso = args.get("iso") or cache.fetch(*ALPINE)
    nodes = [NodeSpec(name="n1", mem=1024, cpus=2, iso=iso, disks=[Disk("1G"), Disk("2G")], nics=[Nic("user", forwards={})], boot_timeout=300)]
    rounds = int(args.get("rounds", 2))
    modes = [x for x in args.get("modes", "normal,full").split(",") if x]
    fss = [x for x in args.get("fs", "ext4,zfs").split(",") if x]
    rnd = random.Random(int(args.get("seed", 20270101)))

    def run(m):
        n = m.n1
        acks = Acks()

        def devs():
            # the live ISO may itself be a virtio/scsi disk: find our two blank disks by size (1G ext4, 2G zfs)
            _, o = n.execute("for d in /sys/block/*; do echo $(basename $d) $(( $(cat $d/size) * 512 )); done", 20)
            d = {}
            for ln in o.splitlines():
                f = ln.split()
                if len(f) == 2 and f[1].isdigit():
                    if int(f[1]) == 1 << 30:
                        d["ext4"] = "/dev/" + f[0]
                    elif int(f[1]) == 2 << 30:
                        d["zfs"] = "/dev/" + f[0]
            print("disks:", d, o.replace("\n", " | "), flush=True)
            return d

        def prepare():
            n.succeed("setup-interfaces -ar >/dev/null 2>&1; echo 'https://dl-cdn.alpinelinux.org/alpine/v3.24/main' > /etc/apk/repositories; "
                      "echo 'https://dl-cdn.alpinelinux.org/alpine/v3.24/community' >> /etc/apk/repositories")
            n.wait_until_succeeds("apk add --no-cache python3 e2fsprogs >/dev/null 2>&1 && python3 --version", 300)
            put(n, "/root/writer.py", WRITER.encode())
            put(n, "/root/reader.py", READER.encode())

        def zfs_ready(first):
            # ZFS needs a module built for the running kernel. The Alpine live ISO (a fixed release) is usually a few patch levels behind the repository's
            # zfs-virt and its /lib/modules is a read-only modloop, so this only works when the versions happen to match; otherwise the filesystem is
            # skipped and said so (the same loss on ZFS is shown by the installed-product matrix legs).
            rc, out = n.execute("apk add --no-cache zfs zfs-virt >/dev/null 2>&1; modprobe zfs 2>&1 && zpool list >/dev/null 2>&1", 300)
            if rc != 0:
                return False
            if first:
                n.succeed(f"zpool create -f -o ashift=12 tank {devs()['zfs']} && zfs set mountpoint=/mnt/zfs tank")
            else:
                n.succeed("zpool import -f tank")
            return True

        m.phase("boot, tools")
        m.start_all()
        n.wait_for_shell()
        prepare()
        first = {"ext4": True, "zfs": True}
        results = []
        skipped = set()
        for fs in fss:
            for mode in modes:
                for r in range(rounds):
                    m.phase(f"{fs} synchronous={mode} round {r + 1}")
                    if first[fs]:
                        if fs == "ext4":
                            n.succeed(f"modprobe ext4; mkfs.ext4 -q -F {devs()['ext4']} && mkdir -p /mnt/ext4 && mount {devs()['ext4']} /mnt/ext4")
                        elif not zfs_ready(True):
                            m.note("zfs-skipped", True, "no zfs module for the live ISO's kernel")
                            skipped.add(fs)
                        first[fs] = False
                    if fs in skipped:
                        continue
                    mnt = f"/mnt/{fs}"
                    db = f"{mnt}/node-{mode}.db"
                    acks.reset()
                    n.succeed(f"(setsid python3 /root/writer.py {db} {mode.upper()} {ROWS} {PERIOD} 10.0.2.2 {PORT} >/root/writer.log 2>&1 </dev/null &)")
                    end = time.time() + 120
                    while not acks.done and time.time() < end:
                        time.sleep(0.1)
                    last_ack = acks.acks[-1][1] if acks.acks else time.time()
                    d = rnd.uniform(0.0, 2.0)
                    time.sleep(d)
                    got = list(acks.acks)
                    n.crash()                                   # the power goes
                    n.start()
                    n.wait_for_shell()
                    prepare()
                    if fs == "ext4":
                        n.succeed(f"modprobe ext4; mkdir -p /mnt/ext4 && mount {devs()['ext4']} /mnt/ext4")
                    else:
                        zfs_ready(False)
                    rc, out = n.execute(f"python3 /root/reader.py {db}", 60)
                    present = int(out.split("PRESENT")[1].split()[0]) if "PRESENT" in out else -1
                    acked = max((k for k, _ in got), default=0)
                    lost = max(0, acked - present)
                    t_present = next((t for k, t in got if k == present), None)
                    age = round(last_ack - t_present, 2) if (lost and t_present) else (round(last_ack - got[0][1], 2) if lost and got else 0.0)
                    res = {"fs": fs, "mode": mode, "round": r + 1, "cut_after_last_ack_s": round(d, 2), "acked": acked, "present": present, "lost": lost,
                           "age_of_oldest_lost_s": age, "integrity": out.split("PRESENT")[1].split()[1] if "PRESENT" in out and len(out.split("PRESENT")[1].split()) > 1 else "?"}
                    results.append(res)
                    print(json.dumps(res), flush=True)
                    if mode == "full":
                        m.check(f"{fs}-full-loses-nothing-r{r + 1}", lost == 0 and present >= 0 and res["integrity"] == "ok", json.dumps(res))
                    else:
                        m.note(f"{fs}-normal-measured-r{r + 1}", True, json.dumps(res))
        with open(os.path.join(m.out, "db-power-cut.json"), "w") as f:
            json.dump(results, f, indent=1)

    return Test("db-power-cut", nodes=nodes, run=run)
