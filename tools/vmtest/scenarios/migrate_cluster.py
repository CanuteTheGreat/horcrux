"""Real 3-node cluster, migrated ONE NODE AFTER THE OTHER (Occlumency M3 part 2).

Three Horcrux nodes (ZFS root, a published image) form one cluster. Each node runs one live CirrOS guest. In turn (a, b, c):
the node enters maintenance (its guest live-migrates away, the guest's uptime continues), `horcrux role migrate check|start` runs on
it, it leaves maintenance with return=origin (the guest comes back live), and the cluster must show three nodes online and exactly
one QEMU per guest. With --arg powercut=1, node b loses power in the middle of `migrate start` (resume finishes it); node c is frozen before guests are seeded
to prove a second node refuses migration without a spare vote. `migrate back` on node a ends the run.

    python3 -m vmtest run scenarios/migrate_cluster.py --arg iso=ISO --arg bin=horcrux-api --arg cli=horcrux --arg cirros=cirros.img \\
        --arg repo=REPO --out DIR

NOT shown: the host's network card hand-over (not part of `migrate start`), mixed editions, real hardware. The adoption of guests that
come back from another node is recorded as a note, not asserted.
"""
import json
import os
import shutil
import subprocess
import sys
import tempfile
import threading
import time

sys.path.insert(0, os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))
from vmtest import Disk, Network, Nic, NodeSpec, Test  # noqa: E402
from vmtest.recipes import PROJECTS, PW, make_answers, unattended_install  # noqa: E402

API_PORT = PROJECTS["horcrux"]["port"]
NAMES = ("hxa", "hxb", "hxc")
LAN = {"hxa": "10.88.0.11", "hxb": "10.88.0.12", "hxc": "10.88.0.13"}
MAC = {"hxa": "52:54:00:88:00:11", "hxb": "52:54:00:88:00:12", "hxc": "52:54:00:88:00:13"}
HTTP_PORT = 18099
CLI = "/usr/local/bin/horcrux-migrate-cli"


def define(args):
    binary, cli, cirros, repo = args.get("bin"), args.get("cli"), args.get("cirros"), args.get("repo")
    iso = args.get("iso")
    base = args.get("base")      # disk of ONE installed node (made by mode=base): the three nodes are overlays on it (disk budget per host)
    mem = int(args.get("mem", 4608))
    nodes = []
    if args.get("mode") == "base":
        answers, key = make_answers("horcrux", fs="zfs", disks=["/dev/vda"], hostname="hxa.test.lan")
        node = NodeSpec(name="hxa", mem=mem, cpus=3, iso=iso, iso_media="usb", firmware="uefi", disks=[Disk("40G")], extra_drives=[(answers, "usb")],
                        nics=[Nic("user", forwards={"ssh": 22, "web": API_PORT})], ssh_key=key, console="none", boot_timeout=600, cpu="host")

        def run_base(m):
            n = m["hxa"]
            unattended_install(m, n)
            m.check("base-installed", True, "")
            # The overlays inherit this authorized key. Keep the private half outside the logs.
            with open(key, "rb") as src, os.fdopen(os.open(args["out_base"] + ".key", os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600), "wb") as dst:
                shutil.copyfileobj(src, dst)
            path = n.disks[0]
            subprocess.check_call(["qemu-img", "convert", "-O", "qcow2", path, args["out_base"]])
            m.check("base-written", os.path.getsize(args["out_base"]) > 1 << 29, args["out_base"])
        return Test("migrate-cluster-base", nodes=[node], run=run_base, timeout=7200, description="one node installed, disk kept as the base of the overlays")
    for name in NAMES:
        if base:
            key = base + ".key"
        else:
            answers, key = make_answers("horcrux", fs="zfs", disks=["/dev/vda"], hostname=f"{name}.test.lan")
        nodes.append(NodeSpec(name=name, mem=mem, cpus=3, iso=None if base else iso, iso_media="usb", firmware="uefi",
                              disks=[Disk(path=base) if base else Disk("40G")],
                              extra_drives=[] if base else [(answers, "usb")],
                              nics=[Nic("user", forwards={"ssh": 22, "web": API_PORT}), Nic("lan", mac=MAC[name])],
                              ssh_key=key, console="none", boot_timeout=600, cpu="host"))

    def run(m):
        N = {name: m.nodes[name] for name in NAMES}
        out = m.out
        errs = {}

        m.phase("install three nodes in parallel" if not base else "three overlays on one installed base disk: no install")

        def inst(n):
            try:
                if not base:
                    unattended_install(m, n)
            except Exception as e:  # noqa: BLE001
                errs[n.name] = e
        ts = [threading.Thread(target=inst, args=(n,)) for n in N.values()]
        [t.start() for t in ts]
        [t.join() for t in ts]
        m.check("three-installs", not errs, repr(errs))

        def lan_up(n):
            ip = LAN[n.name]
            n.succeed(f"IF=$(ip -o link | awk -F': ' '/{MAC[n.name]}/ {{print $2}}' | cut -d@ -f1); "
                      f"ip link set $IF up; ip addr show dev $IF | grep -q '{ip}/' || ip addr add {ip}/24 dev $IF")

        m.phase("first boot, drop in the manager and the CLI under test")
        d = tempfile.mkdtemp(prefix="hxmc-")
        for src, fname in ((binary, "horcrux-api"), (cli, "horcrux"), (cirros, "cirros.img"),
                           (os.path.join(repo, "horcrux-api/tests/hx_node.py"), "hx_node.py")):
            try:
                os.link(src, os.path.join(d, fname))
            except OSError:
                shutil.copy(src, os.path.join(d, fname))
        srv = subprocess.Popen([sys.executable, "-m", "http.server", str(HTTP_PORT), "--directory", d, "--bind", "0.0.0.0"],
                               stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)

        def boot(n):
            try:
                n.start()
                n.wait_for_ssh(900)
                n.wait_for_unit("horcrux-api", 300)
                if base:     # the overlays share one installed system: give each its own name before the API records it
                    h = f"{n.name}.test.lan"
                    n.succeed(f"hostname {h}; echo {h} > /etc/hostname; echo 'hostname=\"{h}\"' > /etc/conf.d/hostname 2>/dev/null; true")
                    n.stop_unit("horcrux-api")
                    # A cloned manager must generate its own identity before its peers pin it.
                    n.succeed("""python3 - <<'PY'
import sqlite3
with sqlite3.connect("file:/var/lib/horcrux/horcrux.db?mode=rw", uri=True) as db:
    db.execute("DELETE FROM config_objects WHERE kind='node_identity'")
PY""")
                    n.start_unit("horcrux-api")
                base_url = f"http://10.0.2.2:{HTTP_PORT}"
                n.succeed("mkdir -p /var/lib/horcrux/images")
                for f, dst, mode in (("horcrux-api", "/tmp/horcrux-api.new", "755"), (("horcrux"), CLI, "755"),
                                     ("cirros.img", "/var/lib/horcrux/images/cirros.img", "644"), ("hx_node.py", "/root/hx_node.py", "755")):
                    n.succeed(f"curl -sf --retry 3 {base_url}/{f} -o {dst} && chmod {mode} {dst}", timeout=900)
                n.stop_unit("horcrux-api")
                n.succeed("install -m755 /tmp/horcrux-api.new /usr/bin/horcrux-api")
                n.start_unit("horcrux-api")
                n.wait_until(lambda: n.http("web", "/api/health")[0] == 200, 240, 3, "api health")
                lan_up(n)
            except Exception as e:  # noqa: BLE001
                errs[n.name] = e
        try:
            time.sleep(1)
            ts = [threading.Thread(target=boot, args=(n,)) for n in N.values()]
            [t.start() for t in ts]
            [t.join() for t in ts]
        finally:
            srv.terminate()
            shutil.rmtree(d, ignore_errors=True)
        m.check("three-nodes-run-the-manager-under-test", not errs, repr(errs))
        rootfs = {x: N[x].succeed("findmnt -no FSTYPE /").strip() for x in NAMES}
        m.check("all-nodes-on-zfs", all(v == "zfs" for v in rootfs.values()), json.dumps(rootfs))

        env = f"HX_API=https://127.0.0.1:{API_PORT} HX_USER=hxadmin HX_PASS='{PW}' "

        def hx(n, method, path, body=None, ok=True, timeout=300):
            c = f"{env}python3 /root/hx_node.py api {method} '{path}'" + (f" '{json.dumps(body)}'" if body is not None else "")
            r = json.loads(n.succeed(c, timeout=timeout).strip().splitlines()[-1])
            if ok and r["status"] >= 300:
                raise AssertionError(f"{n.name} {method} {path}: {r}")
            return r

        A, B, C = (N[x] for x in NAMES)
        names = {x: hx(N[x], "GET", "/nodes/maintenance")["body"]["node"] for x in NAMES}
        m.note("node-names", True, json.dumps(names))

        m.phase("one cluster over the LAN")
        r = hx(A, "POST", "/cluster/create", {"name": "hxmig", "address": LAN["hxa"]}, ok=False)
        m.check("cluster-created", r["status"] in (200, 201), json.dumps(r)[:300])
        for x in ("hxb", "hxc"):
            r = hx(N[x], "POST", "/cluster/join", {"peer": LAN["hxa"], "username": "hxadmin", "password": PW, "address": LAN[x]}, ok=False)
            m.check(f"{x}-joined", r["status"] == 200, json.dumps(r)[:300])

        def online_everywhere(on=NAMES, want=NAMES):
            for x in on:
                ns = hx(N[x], "GET", "/cluster/nodes")["body"]
                if sorted(n["name"] for n in ns if n["status"].lower() == "online") != sorted(names[w] for w in want):
                    with open(os.path.join(out, "membership.jsonl"), "a") as log:
                        print(json.dumps([time.time(), x, ns]), file=log)
                    return False
            return True
        A.wait_until(online_everywhere, 240, 5, "every node sees all three online")
        m.check("all-three-online-everywhere", True, "")

        def reboot_node(n, x):
            n.start()
            n.wait_for_ssh(900)
            n.wait_for_unit("horcrux-api", 300)
            lan_up(n)

        m.phase("lose one voter before starting guests")
        rc, text = A.execute(f"{CLI} role migrate check", 120)
        m.check("healthy-before-refusal", rc == 0 and "quorum survives its absence" in text, text[:500])
        C.freeze()
        A.wait_until(lambda: online_everywhere(on=("hxa", "hxb"), want=("hxa", "hxb")), 300, 5, "c offline on both survivors")
        rc, text = A.execute(f"{CLI} role migrate check", 120)
        with open(os.path.join(out, "quorum-refusal.txt"), "w") as log:
            log.write(text)
        m.check("quorum-refusal", rc == 2 and "without quorum" in text, text[:500])
        C.thaw()
        A.wait_until(online_everywhere, 300, 5, "c back online")

        # C remains up for the entire roll, including the power cut on B.
        C.succeed("""(setsid sh -c 'while ! test -e /tmp/end-quorum; do
            curl -q -fsS --max-time 5 --unix-socket /run/horcrux-incus-admin.sock http://localhost/api/cluster/nodes || echo null
            echo
            sleep 2
        done; touch /tmp/quorum-ended' </dev/null >/tmp/quorum.jsonl 2>/tmp/quorum.err &)""")
        m.phase("one live guest per node")
        GUEST = {"hxa": "g-a", "hxb": "g-b", "hxc": "g-c"}
        for x, g in GUEST.items():
            n = N[x]
            hx(n, "POST", "/vms", {"id": g, "name": g, "hypervisor": "qemu", "architecture": "x86_64", "cpus": 1, "memory": 192, "disk_size": 1,
                                  "status": "stopped", "display": {"protocol": "none"}, "hardware": {}})
            hx(n, "POST", f"/vms/{g}/import-disk", {"source": "/var/lib/horcrux/images/cirros.img"})
            hx(n, "POST", f"/vms/{g}/start")

        def where(g):
            res = []
            for x in NAMES:
                if (N[x].q and N[x].q.alive()):
                    r = hx(N[x], "GET", f"/vms/{g}", ok=False)
                    if r["status"] == 200:
                        res.append((names[x], r["body"]["status"]))
            return res

        def qemus(g):
            tot = 0
            for x in NAMES:
                if (N[x].q and N[x].q.alive()):
                    tot += int(N[x].execute(f"pgrep -fc '[q]emu-system.*{g}' || true", 30)[1].strip() or 0)
            return tot

        def guest_up(n, g):
            cfg = hx(n, "GET", f"/vms/{g}")["body"]
            sock = cfg["disks"][0]["path"].rsplit(".", 1)[0] + ".serial.sock"
            deadline = time.time() + n.T(600)
            while True:
                rc, o = n.execute(f"{env}python3 /root/hx_node.py serial {sock} \"cut -d' ' -f1 /proc/uptime\"", 900)
                try:
                    return float(o.split()[-1])
                except (IndexError, ValueError):
                    if time.time() > deadline:
                        raise AssertionError(f"{g}: no uptime (rc={rc}): {o[-300:]!r}")
                    time.sleep(10)

        def home(g):
            w = where(g)
            return next((x for x in NAMES if len(w) == 1 and names[x] == w[0][0]), None)

        time.sleep(30)
        up = {x: guest_up(N[x], GUEST[x]) for x in NAMES}

        def mig(n, cmd, name, timeout=1800):
            n.succeed(f"rm -f /tmp/{name}.rc; (setsid sh -c '{CLI} {cmd} > /tmp/{name}.log 2>&1; echo $? > /tmp/{name}.rc' </dev/null >/dev/null 2>&1 &)")
            n.wait_until(lambda: n.execute(f"test -s /tmp/{name}.rc", 30)[0] == 0, timeout, 10, name)
            rc = int(n.succeed(f"cat /tmp/{name}.rc").strip())
            n.get_file(f"/tmp/{name}.log", os.path.join(out, f"{n.name}-{name}.log"))
            return rc, open(os.path.join(out, f"{n.name}-{name}.log"), errors="replace").read()

        def status(n):
            return json.loads(n.succeed(f"{CLI} role migrate status --json"))

        def maint_enter(x, via):
            b = names[x]
            hx(N[via], "POST", f"/nodes/{b}/maintenance", {"enabled": True})
            N[via].wait_until(lambda: ((hx(N[via], "GET", f"/nodes/{b}/maintenance")["body"].get("drain") or {}).get("status") == "done"), 1800, 10,
                              f"{x} drain")

        def maint_exit(x, via):
            b = names[x]
            hx(N[via], "POST", f"/nodes/{b}/maintenance", {"enabled": False, "return": "origin"})
            N[via].wait_until(lambda: ((hx(N[via], "GET", f"/nodes/{b}/maintenance")["body"].get("exit") or {}).get("status") == "done"), 1800, 10,
                              f"{x} return")

        done = []
        for x, via in (("hxa", "hxb"), ("hxb", "hxa"), ("hxc", "hxa")):
            n, g = N[x], GUEST[x]
            m.phase(f"node {x}: check, maintenance, migrate, return")
            rc, text = n.execute(f"{CLI} role migrate check", 120)
            open(os.path.join(out, f"{x}-check.txt"), "w").write(text)
            m.check(f"{x}-check-go", rc == 0 and "quorum survives its absence" in text, text[:500])
            m.note(f"{x}-check-cluster-line", True, "\n".join(l for l in text.splitlines() if "cluster" in l.lower() or "quorum" in l.lower())[:500])
            maint_enter(x, via)
            m.check(f"{x}-guest-moved-away-live", home(g) not in (None, x) and qemus(g) == 1, json.dumps(where(g)))
            away_up = guest_up(N[home(g)], g)
            m.check(f"{x}-guest-uptime-continued", away_up > up[x], "")
            if x == "hxb" and args.get("powercut") == "1":
                # power cut in the middle of the migration of b
                n.succeed(f"rm -f /var/lib/horcrux/convert/*/paused-*; (HX_CONVERT_PAUSE=after:restore-point setsid {CLI} role migrate start "
                          f"> /tmp/cut.log 2>&1 </dev/null &)")
                n.wait_until(lambda: n.execute("ls /var/lib/horcrux/convert/*/paused-after-restore-point 2>/dev/null | grep -q .", 30)[0] == 0, 300, 2, "pause")
                n.crash()
                time.sleep(20)
                reboot_node(n, x)
                A.wait_until(lambda: online_everywhere(on=("hxa", "hxc"), want=NAMES), 300, 5, "b back online")
                rc, o = n.execute(f"{CLI} role migrate resume", 1800)
                m.check("hxb-power-cut-resume-finished", rc == 0 and status(n)["phase"] == "adopted", f"rc={rc} {o[-400:]}")
            else:
                # the node's guest lives on another node now: nothing here needs a label
                rc, o = mig(n, "role migrate start", "start")
                m.check(f"{x}-migrate-start", rc == 0 and status(n)["phase"] == "adopted", o[-500:])
            m.check(f"{x}-still-member-and-online", online_everywhere(), "")
            maint_exit(x, via)
            m.check(f"{x}-guest-back-live", home(g) == x and qemus(g) == 1, json.dumps(where(g)))
            m.check(f"{x}-uptime-continued-after-return", guest_up(n, g) > away_up, "")
            st = status(n)
            m.note(f"{x}-adopted-state", True, json.dumps([(gg["name"], gg["adopted"]) for gg in st["guests"]]))
            done.append(x)
            m.check(f"after-{x}-three-online", online_everywhere(), "")

        C.succeed("touch /tmp/end-quorum")
        C.wait_until(lambda: C.execute("test -e /tmp/quorum-ended", 10)[0] == 0, 30, 1, "quorum monitor finished")
        samples = os.path.join(out, "quorum.jsonl")
        C.get_file("/tmp/quorum.jsonl", samples)
        with open(samples) as log:
            views = [json.loads(line) for line in log if line.strip()]
        # All three nodes use the default one vote.
        m.check("rolling-majority", bool(views) and all(
            view and {node["name"] for node in view} == set(names.values())
            and sum(node["status"].lower() == "online" for node in view) >= 2 for view in views
        ), f"{len(views)} heartbeat samples")

        m.phase("the way back on one node")
        rc, o = mig(A, "role migrate back", "back")
        m.check("hxa-way-back", rc == 0 and status(A)["phase"] == "back", o[-400:])
        m.check("cluster-whole-at-the-end", online_everywhere() and all(qemus(g) == 1 for g in GUEST.values()), "")

    return Test("migrate-cluster", nodes=nodes, networks=[Network("lan")], run=run, timeout=int(args.get("test_timeout", 28800)),
                description="three real nodes migrated one after the other, guests move away and come back, refusal with one node down")
