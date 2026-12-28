"""Ceph install from the Horcrux API on three installed nodes: pick a release, create the cluster on node 1, join nodes 2 and 3,
one OSD per node, HEALTH_OK, then an RBD pool that a VM's disk lives on (Horcrux, OpenRC and systemd).

Each node is a real ISO install (unattended answer file) with a second disk for its OSD and a second NIC on the hub `ceph`
(10.88.0.0/24, the Ceph public network). The manager under test is dropped in (`--arg bin=`), Ceph itself comes from the node's
package repositories through `POST /api/ceph/install` (a task), exactly as an administrator would do it from the UI.

    python3 -m vmtest run scenarios/ceph_install.py --arg iso=/iso/horcrux-server-openrc-daily-x86_64.iso \\
        --arg bin=/w/horcrux-api --arg cirros=/w/cirros.img --arg repo=/repo [--arg release=21] --out DIR

Then, on the same cluster: the three nodes form a Horcrux cluster, the VM (booting cirros from its RBD disk) live-migrates
hx1 -> hx2 and stays up, hx3 loses power and comes back (cluster keeps serving I/O with two monitors/OSDs, HEALTH_OK again
afterwards), and the OSD on hx2 is removed through `DELETE /api/ceph/osds/:id`, its disk wiped and re-added (disk replacement).
`--arg pkgdir=DIR` serves a local binary package directory (PKGDIR of a build of sys-cluster/ceph + app-emulation/qemu[rbd] on the
ISO's own rootfs) to the nodes as an extra binhost, so the install takes minutes instead of hours.

The install itself refuses to compile Ceph unasked (exit 3 before anything starts); this scenario never passes allow_source.
Needs a binary package of sys-cluster/ceph (and app-emulation/qemu[rbd]) on the configured binhost: a source build of Ceph
inside three 2-vCPU guests takes many hours, so the install itself refuses to compile unasked.
Memory: 3 x `mem` (default 4096) + the runner; run it on a host with a 16 GiB+ slice.
"""
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import time

sys.path.insert(0, os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))
from vmtest import Disk, Network, Nic, NodeSpec, Test  # noqa: E402
from vmtest.recipes import PW, make_answers, unattended_install  # noqa: E402

NET, PREFIX = "10.88.0", 24
NAMES = ["hx1", "hx2", "hx3"]
HTTP_PORT = 18098


def define(args):
    iso, binary, cirros, repo = args["iso"], args["bin"], args["cirros"], args["repo"]
    pkgdir = args.get("pkgdir", "")
    want = args.get("release", "")
    mem = int(args.get("mem", 4096))
    keys, nodes = {}, []
    for i, name in enumerate(NAMES, 1):
        answers, key = make_answers("horcrux")
        keys[name] = key
        nodes.append(NodeSpec(name=name, mem=mem + (1024 if i == 1 else 0), cpus=2, iso=iso, iso_media="usb", firmware="uefi",
                              disks=[Disk("24G"), Disk("12G")], extra_drives=[(answers, "usb")],
                              nics=[Nic("user", forwards={"ssh": 22, "web": 8006, "web443": 443}), Nic("ceph", mac=f"52:54:00:0c:00:0{i}", speed=10000, duplex="full")],
                              ssh_key=key, console="none", boot_timeout=600, cpu="host"))

    def run(m):
        ns = [getattr(m, x) for x in NAMES]
        ip = {n.name: f"{NET}.1{i}" for i, n in enumerate(ns, 1)}
        port = {}

        m.phase("install three nodes")
        for n in ns:
            unattended_install(m, n, install_timeout=4000)
        for n in ns:
            n.start()
        for n in ns:
            n.wait_for_ssh(600)
            n.wait_for_unit("horcrux-api", 300)
        m.check("three-nodes-up", True, ", ".join(f"{n.name}:{n.init.name}" for n in ns))

        m.phase("Ceph network + the manager under test")
        d = tempfile.mkdtemp(prefix="hxceph-")
        for src, nm in ((binary, "horcrux-api"), (cirros, "cirros.img"), (os.path.join(repo, "horcrux-api/tests/hx_node.py"), "hx_node.py")):
            shutil.copy(src, os.path.join(d, nm))
        if pkgdir:
            os.symlink(pkgdir, os.path.join(d, "pk"))
        srv = subprocess.Popen([sys.executable, "-m", "http.server", str(HTTP_PORT), "--directory", d, "--bind", "0.0.0.0"],
                               stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        try:
            time.sleep(1)
            for i, n in enumerate(ns, 1):
                mac = f"52:54:00:0c:00:0{i}"
                # first boot writes the manager's settings (ports); replacing the binary before it ends races it
                n.wait_until(lambda n=n: n.execute("pgrep -f '[h]orcrux-firstboot'", timeout=30)[0] != 0, 1500, 5, "first-boot job finished")
                n.succeed(f"dev=$(ip -o link | awk -F': ' '/{mac}/{{print $2}}' | cut -d@ -f1); ip link set $dev up; "
                          f"ip addr add {ip[n.name]}/{PREFIX} dev $dev")
                base = f"http://10.0.2.2:{HTTP_PORT}"
                n.succeed(f"curl -sf --retry 3 {base}/horcrux-api -o /tmp/horcrux-api.new && chmod 755 /tmp/horcrux-api.new; "
                          f"curl -sf --retry 3 {base}/hx_node.py -o /root/hx_node.py; mkdir -p /var/lib/horcrux/images; "
                          f"curl -sf --retry 3 {base}/cirros.img -o /var/lib/horcrux/images/cirros.img", timeout=900)
                if pkgdir:
                    n.succeed("mkdir -p /etc/portage/binrepos.conf; printf '[hx-ceph]\\npriority = 50\\nsync-uri = %s/pk\\n"
                              "location = /var/cache/binhost/hx-ceph\\nverify-signature = false\\n' " + f"{base}" + " > /etc/portage/binrepos.conf/hx-ceph.conf")
                # every fresh install is called horcrux-vmt; a Horcrux/Ceph cluster needs distinct names
                n.succeed(f"hostname {n.name}; echo {n.name} > /etc/hostname; echo 'hostname=\"{n.name}\"' > /etc/conf.d/hostname; "
                          f"grep -q ' {n.name}$' /etc/hosts || echo '127.0.1.1 {n.name}' >> /etc/hosts")
                n.stop_unit("horcrux-api")
                n.succeed("install -m755 /tmp/horcrux-api.new /usr/bin/horcrux-api")
                n.start_unit("horcrux-api")
                # a fresh install answers on 443, an upgraded one keeps 8006: use whichever the manager really serves
                def up(n=n):
                    for lbl, prt in (("web443", 443), ("web", 8006)):
                        try:
                            if n.http(lbl, "/api/health")[0] == 200:
                                port[n.name] = prt
                                return True
                        except Exception:  # noqa: BLE001
                            pass
                    return False
                n.wait_until(up, 900, 5, "api health")
            for a in ns:
                for b in ns:
                    if a is not b:
                        a.wait_until_succeeds(f"ping -c1 -W2 {ip[b.name]}", 60, 2)
            # the KVM host is shared and heavily loaded: a starved vCPU looks like a soft lockup, and the guest's default
            # (panic and reboot) killed the install task in the middle of the package merge. Warn, do not reboot.
            for n in ns:
                n.succeed("sysctl -w kernel.softlockup_panic=0 kernel.hung_task_panic=0 kernel.panic_on_oops=0 kernel.watchdog_thresh=60; "
                          "sysctl kernel.softlockup_panic kernel.panic")
            m.check("ceph-network", True, ", ".join(f"{k}={v}" for k, v in ip.items()))
        finally:
            srv.terminate()
            shutil.rmtree(d, ignore_errors=True)

        env = f"HX_USER=hxadmin HX_PASS='{PW}' "
        m.note("manager-ports", True, json.dumps(port))

        def hx(n, method, path, body=None, ok=True, timeout=300):
            c = f"{env}HX_API=https://127.0.0.1:{port[n.name]} python3 /root/hx_node.py api {method} {path}" + (f" '{json.dumps(body)}'" if body is not None else "")
            r = json.loads(n.succeed(c, timeout=timeout).strip().splitlines()[-1])
            if ok and r["status"] >= 300:
                raise AssertionError(f"{n.name} {method} {path}: {r}")
            return r

        def task(n, upid, secs):
            """Wait for a task. The node's ssh and API may blink while packages are replaced: retry, and keep what the node says."""
            end = time.time() + n.T(secs)
            blips = 0
            tick = 0
            while time.time() < end:
                try:
                    t = hx(n, "GET", f"/tasks/{upid}")["body"]
                except Exception as e:  # noqa: BLE001
                    blips += 1
                    m.note(f"{n.name}-task-poll-blip-{blips}", True, str(e)[:300])
                    if blips in (1, 4):
                        d = n.execute(n.init.status_all() + " | grep -i horcrux; ss -ltnp 2>&1 | head -15; echo ==; tail -n 40 /var/log/horcrux/horcrux-api.log 2>&1; "
                                      "echo ==; tail -n 25 /var/log/emerge.log 2>&1; echo ==; ps -eo pid,etimes,args | grep -E '[e]merge|[c]c1plus|[h]orcrux' | head; "
                                      "echo ==; free -m; dmesg | tail -n 15", 60)
                        m.note(f"{n.name}-diag-{blips}", True, d[1][-3500:] if isinstance(d, tuple) else str(d)[-3500:])
                    if blips > 12:
                        diag = n.execute("tail -n 60 /var/log/horcrux/horcrux-api.log; echo ==; dmesg | tail -n 30; echo ==; " + n.init.status_all() + " | head -40", 60)
                        raise AssertionError(f"{n.name}: task {upid}: node unreachable {blips} times: {e}\n{diag}")
                    try:
                        n.wait_for_ssh(300)
                    except Exception:  # noqa: BLE001
                        pass
                    time.sleep(15)
                    continue
                if t.get("status") not in (None, "running"):
                    log = hx(n, "GET", f"/tasks/{upid}/log?start=0", ok=False)["body"]
                    return t, log
                tick += 1
                if tick % 20 == 1:      # every ~5 minutes: where is it? (the run log is the only record when it hangs)
                    try:
                        lg = hx(n, "GET", f"/tasks/{upid}/log?start=0", ok=False)["body"]
                        print(f"[{n.name}] task running, {lg.get('total')} log lines; last: "
                              f"{json.dumps((lg.get('lines') or [''])[-2:])[:300]}", flush=True)
                    except Exception:  # noqa: BLE001
                        pass
                time.sleep(15)
            lg = hx(n, "GET", f"/tasks/{upid}/log?start=0", ok=False)["body"]
            ps = n.execute("ps -eo pid,etimes,pcpu,args --sort=-pcpu | head -15; free -m", 60)
            raise AssertionError(f"{n.name}: task {upid} still running after {secs}s\nlast log lines: "
                                 f"{json.dumps((lg.get('lines') or [])[-25:])}\n{ps}")

        m.phase("release catalog")
        cat = hx(ns[0], "GET", "/ceph/releases")["body"]
        majors = [r["major"] for r in cat["releases"] if r["available"]]
        m.check("catalog-lists-releases", bool(majors), json.dumps([(r["major"], r["newest"], r["repo"]) for r in cat["releases"]]))
        major = int(want) if want else cat.get("recommended") or max(majors)
        m.check("chosen-release-available", major in majors, f"release {major} of {majors}")
        unknown = hx(ns[0], "POST", "/ceph/install", {"release": "99"}, ok=False)
        m.check("unavailable-release-is-424", unknown["status"] == 424, str(unknown)[:300])
        m.phase(f"install Ceph {major}: new cluster on hx1")
        r = hx(ns[0], "POST", "/ceph/install", {"release": str(major), "bootstrap": {
            "mode": "new", "public_network": f"{NET}.0/{PREFIX}", "mon_ip": ip["hx1"]}})
        t, log = task(ns[0], r["body"]["upid"], 5400)
        m.check("hx1-install-task-ok", (t.get("status") == "ok" and t.get("exit_code") == 0), str(t) + "\n" + json.dumps(log)[-1500:])
        st = hx(ns[0], "GET", "/ceph/releases")["body"]
        m.check("hx1-installed-release", st.get("installed_major") == major and st.get("pinned") == major, json.dumps(st)[:300])

        # small test guests: an OSD aims at 4 GiB of cache by default and would starve the node
        ns[0].succeed("ceph config set osd osd_memory_target 1073741824", timeout=60)
        m.phase("hx2 and hx3 join")
        for n in ns[1:]:
            r = hx(n, "POST", "/ceph/install", {"release": str(major), "bootstrap": {
                "mode": "join", "peer": f"{ip['hx1']}:{port['hx1']}", "username": "hxadmin", "password": PW, "mon_ip": ip[n.name]}})
            t, log = task(n, r["body"]["upid"], 5400)
            m.check(f"{n.name}-join-task-ok", (t.get("status") == "ok" and t.get("exit_code") == 0), str(t) + "\n" + json.dumps(log)[-1500:])

        m.phase("one Horcrux cluster over the Ceph network")
        names = {n.name: hx(n, "GET", "/nodes/maintenance")["body"]["node"] for n in ns}
        r = hx(ns[0], "POST", "/cluster/create", {"name": "hxceph", "address": ip["hx1"]}, ok=False)
        m.check("cluster-created", r["status"] in (200, 201), json.dumps(r)[:300])
        for n in ns[1:]:
            r = hx(n, "POST", "/cluster/join", {"peer": f"{ip['hx1']}:{port['hx1']}", "username": "hxadmin", "password": PW, "address": ip[n.name]}, ok=False)
            m.check(f"{n.name}-joined", r["status"] == 200, json.dumps(r)[:300])
        ns[0].wait_until(lambda: sum(1 for x in hx(ns[0], "GET", "/cluster/nodes")["body"] if x["status"].lower() == "online") == 3,
                         240, 5, "three nodes online")
        m.check("cluster-three-online", True, json.dumps(names))

        # OSDs are only allowed on storage nodes with a 10 Gbit link (the NIC above reports 10000)
        for n in ns:
            hx(n, "PUT", f"/cluster/nodes/{names[n.name]}/caps", {"role": "storage", "labels": [], "max_guest_vcpus": None, "max_guest_memory": None, "quorum_votes": None})

        m.phase("one OSD per node, HEALTH_OK")
        for n in ns:
            dev = n.succeed("lsblk -dnpo NAME,SIZE | awk '$2==\"12G\"{print $1}' | head -1").strip()
            hx(n, "POST", "/ceph/osds", {"device": dev, "confirm": dev}, timeout=900)
        ns[0].wait_until(lambda: len([o for o in hx(ns[0], "GET", "/ceph/osds")["body"] if o.get("up")]) == 3, 900, 10, "3 OSDs up")
        mons = hx(ns[0], "GET", "/ceph/monitors")["body"]
        m.check("three-monitors", len(mons) == 3, json.dumps(mons)[:300])
        hx(ns[0], "POST", "/ceph/pools", {"name": "hxrbd", "pg_num": 32, "size": 3, "application": "rbd"})
        ns[0].wait_until(lambda: hx(ns[0], "GET", "/ceph/status")["body"].get("health", {}).get("status") == "HEALTH_OK", 900, 10,
                         "HEALTH_OK")
        m.check("cluster-health-ok", True, "3 mon, 3 osd, pool hxrbd")
        vers = hx(ns[0], "GET", "/system/versions")["body"]
        ceph_v = next((c for c in vers["components"] if c["id"] == "ceph"), {})
        m.check("about-reports-ceph", str(ceph_v.get("version", "")).startswith(f"{major}."), json.dumps(ceph_v))

        m.phase("a VM whose disk is on the RBD pool")
        hx(ns[0], "POST", "/storage/pools", {"name": "hxrbd", "storage_type": "ceph", "path": "hxrbd"})
        vm = "rbdvm"
        hx(ns[0], "POST", "/vms", {"id": vm, "name": vm, "hypervisor": "qemu", "architecture": "x86_64", "cpus": 1, "memory": 256,
                                   "disk_size": 1, "status": "stopped", "display": {"protocol": "none"}, "hardware": {}})
        r = hx(ns[0], "POST", f"/vms/{vm}/disks", {"size_gb": 1, "storage": "hxrbd"}, ok=False)
        m.check("vm-disk-on-rbd-pool", r["status"] < 300 and "rbd:" in json.dumps(r["body"]), str(r)[:400])
        # cirros boots from the pool: copy the image into the RBD image the disk created
        spec = re.search(r"rbd:([\w./-]+)", json.dumps(r["body"]))
        if spec:
            ns[0].succeed(f"qemu-img convert -f qcow2 -O raw /var/lib/horcrux/images/cirros.img rbd:{spec.group(1)}", timeout=300)
        hx(ns[0], "POST", f"/vms/{vm}/start")
        ns[0].wait_until(lambda: hx(ns[0], "GET", f"/vms/{vm}")["body"]["status"] == "running", 300, 3, "VM running")
        qmp = lambda n, c: n.succeed(f"{env}python3 /root/hx_node.py qmp /var/lib/horcrux/vms/{vm}.qmp.sock {c}")
        blk = qmp(ns[0], "query-block")
        m.check("vm-runs-from-rbd", "rbd" in blk, blk[-400:])

        m.phase("live migration hx1 -> hx2 with the disk on RBD")
        r = hx(ns[0], "POST", f"/migrate/{vm}", {"target_node": names["hx2"], "migration_type": "live"}, ok=False, timeout=600)
        m.check("migrate-accepted", r["status"] < 300, json.dumps(r)[:400])
        ns[1].wait_until(lambda: hx(ns[1], "GET", f"/vms/{vm}", ok=False)["body"].get("status") == "running"
                         and "running" in qmp(ns[1], "query-status"), 600, 5, "VM running on hx2")
        gone = ns[0].execute(f"test -S /var/lib/horcrux/vms/{vm}.qmp.sock && {env}python3 /root/hx_node.py qmp /var/lib/horcrux/vms/{vm}.qmp.sock query-status")
        m.check("migrated-vm-runs-on-hx2-only", "running" not in gone[1], gone[1][-200:])
        m.check("migrated-vm-still-on-rbd", "rbd" in qmp(ns[1], "query-block"), "")

        m.phase("hx3 loses power, the cluster keeps working, hx3 comes back")
        ns[2].crash()
        ns[0].wait_until(lambda: len(json.loads(ns[0].succeed("ceph quorum_status -f json --connect-timeout 5"))["quorum"]) == 2, 120, 5,
                         "two monitors in quorum")
        ns[0].wait_until(lambda: len([o for o in hx(ns[0], "GET", "/ceph/osds")["body"] if o.get("up")]) == 2, 300, 10, "2 OSDs up")
        m.check("cluster-degraded-but-up", True, ns[0].succeed("ceph -s --connect-timeout 5")[-400:])
        # I/O still works with a node missing (size 3, min_size 2): write through the pool and read it back
        ns[0].succeed("rados -p hxrbd put hx-loss-probe /etc/hostname && rados -p hxrbd get hx-loss-probe /tmp/probe.out && cmp /tmp/probe.out /etc/hostname",
                      timeout=120)
        m.check("io-with-node-lost", True, "rados put/get on the 2 remaining nodes")
        m.check("vm-survives-node-loss", "running" in qmp(ns[1], "query-status"), "")
        ns[2].start()
        ns[2].wait_for_ssh(600)
        ns[2].wait_for_unit("horcrux-api", 300)
        ns[2].succeed(f"dev=$(ip -o link | awk -F': ' '/52:54:00:0c:00:03/{{print $2}}' | cut -d@ -f1); ip link set $dev up; "
                      f"ip addr add {ip['hx3']}/{PREFIX} dev $dev")
        ns[0].wait_until(lambda: len([o for o in hx(ns[0], "GET", "/ceph/osds")["body"] if o.get("up")]) == 3, 600, 10, "3 OSDs up again")
        ns[0].wait_until(lambda: hx(ns[0], "GET", "/ceph/status")["body"].get("health", {}).get("status") == "HEALTH_OK", 900, 10,
                         "HEALTH_OK after hx3 is back")
        m.check("node-back-health-ok", True, "3 mon, 3 osd")

        m.phase("replace the disk of hx2: remove its OSD, wipe, add the disk again")
        osds = hx(ns[1], "GET", "/ceph/osds")["body"]
        oid = ns[1].succeed("ls /var/lib/ceph/osd | sed 's/ceph-//' | head -1").strip()
        dev = ns[1].succeed("lsblk -dnpo NAME,SIZE | awk '$2==\"12G\"{print $1}' | head -1").strip()
        bad = hx(ns[1], "DELETE", f"/ceph/osds/{oid}", ok=False)
        m.check("osd-remove-needs-confirm", bad["status"] == 400, json.dumps(bad)[:200])
        other = hx(ns[0], "DELETE", f"/ceph/osds/{oid}?confirm=osd.{oid}&allow_degraded=true", ok=False)
        m.check("osd-remove-refused-on-wrong-node", other["status"] == 409, json.dumps(other)[:200])
        r = hx(ns[1], "DELETE", f"/ceph/osds/{oid}?confirm=osd.{oid}&allow_degraded=true", ok=False, timeout=900)
        m.check("osd-removed", r["status"] == 200, json.dumps(r)[:300])
        ns[1].succeed(f"! ls /var/lib/ceph/osd/ceph-{oid} >/dev/null 2>&1")
        m.check("old-osd-gone-from-cluster", all(str(o.get("id")) != oid for o in hx(ns[0], "GET", "/ceph/osds")["body"]), "")
        hx(ns[1], "POST", "/ceph/osds", {"device": dev, "confirm": dev}, timeout=900)
        ns[0].wait_until(lambda: len([o for o in hx(ns[0], "GET", "/ceph/osds")["body"] if o.get("up")]) == 3, 600, 10, "3 OSDs up again")
        ns[0].wait_until(lambda: hx(ns[0], "GET", "/ceph/status")["body"].get("health", {}).get("status") == "HEALTH_OK", 1200, 10,
                         "HEALTH_OK after the disk replacement")
        m.check("disk-replaced-health-ok", True, "new OSD on the wiped disk, data rebalanced")
        m.check("vm-still-runs", "running" in qmp(ns[1], "query-status"), "")
        hx(ns[1], "POST", f"/vms/{vm}/stop", ok=False)
        for n in ns:
            n.power_off()
        for k in keys.values():
            shutil.rmtree(os.path.dirname(k), ignore_errors=True)

    return Test("ceph-install-3-nodes", nodes=nodes, networks=[Network("ceph")], run=run, timeout=6 * 3600,
                description="Ceph from the API on 3 nodes: install, join, OSDs, pool, VM on RBD, live migration, node loss and return, disk replaced")
