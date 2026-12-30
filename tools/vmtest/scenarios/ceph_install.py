"""Ceph install from the Horcrux API on three installed nodes: pick a release, create the cluster on node 1, join nodes 2 and 3,
one OSD per node, HEALTH_OK, then an RBD pool that a VM's disk lives on (Horcrux, OpenRC and systemd).

Each node is a real ISO install (unattended answer file) with a second disk for its OSD and a second NIC on the hub `ceph`
(10.88.0.0/24, the Ceph public network). The manager under test is dropped in (`--arg bin=`), Ceph itself comes from the node's
package repositories through `POST /api/ceph/install` (a task), exactly as an administrator would do it from the UI.

    python3 -m vmtest run scenarios/ceph_install.py --arg iso=/iso/horcrux-server-openrc-daily-x86_64.iso \\
        --arg bin=/w/horcrux-api --arg cirros=/w/cirros.img --arg repo=/repo [--arg release=21] --out DIR

Init systems: `--arg inits=openrc,systemd,systemd` picks the init system of hx1,hx2,hx3 (default all openrc); `--arg iso_openrc=...
--arg iso_systemd=...` name the two ISOs (`iso` is the default of both). A mixed cluster is one Horcrux/Ceph cluster over both. Every
Ceph install/join task is checked for source builds (`>>> Emerging (` without `binary` in its log): there must be none.
`--arg update_to=21` (with `--arg release=20`): at the end, with the VM still running from the pool, Ceph is updated to that release one
node at a time through `POST /api/ceph/upgrade` (packages + mon + mgr on each node in turn, then every OSD node in turn, then finish),
health and the VM's disk are checked after every node.

Then, on the same cluster: the three nodes form a Horcrux cluster, the VM (booting cirros from its RBD disk) live-migrates
hx1 -> hx2 and stays up, hx3 loses power and comes back (cluster keeps serving I/O with two monitors/OSDs, HEALTH_OK again
afterwards), and the OSD on hx2 is removed through `DELETE /api/ceph/osds/:id`, its disk wiped and re-added (disk replacement).
`--arg pkgdir=DIR` serves a local binary package directory (PKGDIR of a build of sys-cluster/ceph + app-emulation/qemu[rbd] on the
ISO's own rootfs) to the nodes as an extra binhost, so the install takes minutes instead of hours.

The install itself refuses to compile Ceph unasked (exit 3 before anything starts); the run passes allow_source only with `--arg allow_source=1` (a functional run while the binhost lacks a package: the source builds are listed, not failed).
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
from concurrent.futures import ThreadPoolExecutor

sys.path.insert(0, os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))
from vmtest import Disk, Network, Nic, NodeSpec, Test  # noqa: E402
from vmtest.recipes import PW, make_answers, unattended_install  # noqa: E402

NET, PREFIX = "10.88.0", 24
NAMES = ["hx1", "hx2", "hx3"]
HTTP_PORT = 18098


def define(args):
    binary, cirros, repo = args["bin"], args["cirros"], args["repo"]
    inits = (args.get("inits") or "openrc,openrc,openrc").split(",")
    isos = {"openrc": args.get("iso_openrc") or args.get("iso"), "systemd": args.get("iso_systemd") or args.get("iso")}
    update_to = int(args["update_to"]) if args.get("update_to") else 0
    allow_source = args.get("allow_source", "") == "1"   # functional runs while the binhost still lacks a package: sources are recorded, not failed
    hx1_cache = args.get("hx1_cache", "") == "1"   # old lab shortcut: nodes 2 and 3 take the packages hx1 built (hides missing binaries; off)
    assert len(inits) == 3 and all(isos.get(i) for i in inits), f"inits={inits} isos={isos}"
    pkgdir = args.get("pkgdir", "")
    want = args.get("release", "")
    loop = args.get("loop", "")   # DIR: after the cluster join snapshot all nodes and retry only the OSD step for every horcrux-api.N dropped in DIR
    mem = int(args.get("mem", 4096))
    keys, nodes = {}, []
    for i, name in enumerate(NAMES, 1):
        answers, key = make_answers("horcrux")
        keys[name] = key
        nodes.append(NodeSpec(name=name, mem=mem + (1024 if i == 1 else 0), cpus=2, iso=isos[inits[i - 1]], iso_media="usb", firmware="uefi",
                              disks=[Disk("34G"), Disk("12G")], extra_drives=[(answers, "usb")],
                              nics=[Nic("user", forwards={"ssh": 22, "web": 8006, "web443": 443}), Nic("ceph", mac=f"52:54:00:0c:00:0{i}", speed=10000, duplex="full")],
                              ssh_key=key, console="none", boot_timeout=600, cpu="host"))

    def run(m):
        ns = [getattr(m, x) for x in NAMES]
        ip = {n.name: f"{NET}.1{i}" for i, n in enumerate(ns, 1)}
        port = {}

        resumed = bool(os.environ.get("VMTEST_REUSE_DIR"))   # base image of an earlier run: disks copied, every node loads its "joined" snapshot
        if not resumed:
            m.phase("install three nodes")
            for n in ns:
                unattended_install(m, n, install_timeout=4000)
            for n in ns:
                n.start()
            def up(n):      # the three nodes bring themselves up to the newest packages at the same time (45 min each, one after the other = 2 h)
                n.wait_for_ssh(600)
                n.wait_for_unit("horcrux-api", 300)
            with ThreadPoolExecutor(max_workers=3) as ex:
                for f in [ex.submit(up, n) for n in ns]:
                    f.result()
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

        if resumed:
            for n in ns:
                n.eject_media()   # the saved VM state was taken after the installer media were gone
                n.start()
            for n in ns:
                # this run made a new ssh key; the saved nodes know the one of the run that built them: log in on the serial console
                n.spec.login_user, n.spec.login_password = "hxadmin", PW      # root has no password on an installed node
                n.wait_for_shell(600)
                pub = open(n.spec.ssh_key + ".pub").read().strip()
                n.succeed(f"echo '{PW}' | sudo -S sh -c \"mkdir -p /root/.ssh; echo '{pub}' >> /root/.ssh/authorized_keys; chmod 600 /root/.ssh/authorized_keys\"", via="serial")
                n.wait_for_ssh(600)
                for lbl, prt in (("web443", 443), ("web", 8006)):
                    try:
                        if n.http(lbl, "/api/health")[0] == 200:
                            port[n.name] = prt
                            break
                    except Exception:  # noqa: BLE001
                        pass
            # the saved state carries an older manager: put the binary under test in its place
            dres = tempfile.mkdtemp(prefix="hxceph-res-")
            shutil.copy(binary, os.path.join(dres, "horcrux-api"))
            shutil.copy(os.path.join(repo, "horcrux-api/tests/hx_node.py"), os.path.join(dres, "hx_node.py"))
            srv3 = subprocess.Popen([sys.executable, "-m", "http.server", str(HTTP_PORT), "--directory", dres, "--bind", "0.0.0.0"],
                                    stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
            try:
                time.sleep(1)
                for n in ns:
                    n.succeed(f"curl -sf --retry 8 --retry-connrefused --retry-delay 5 http://10.0.2.2:{HTTP_PORT}/horcrux-api -o /tmp/horcrux-api.new && chmod 755 /tmp/horcrux-api.new; "
                              f"curl -sf --retry 8 --retry-connrefused --retry-delay 5 http://10.0.2.2:{HTTP_PORT}/hx_node.py -o /root/hx_node.py", timeout=600)
                    n.stop_unit("horcrux-api")
                    n.succeed("install -m755 /tmp/horcrux-api.new /usr/bin/horcrux-api")
                    n.start_unit("horcrux-api")
                    n.wait_until(lambda n=n: n.http("web443" if port[n.name] == 443 else "web", "/api/health")[0] == 200, 300, 5, "api health")
            finally:
                srv3.terminate()
                shutil.rmtree(dres, ignore_errors=True)
        env = f"HX_USER=hxadmin HX_PASS='{PW}' "
        m.note("manager-ports", True, json.dumps(port))

        def hx(n, method, path, body=None, ok=True, timeout=300):
            c = f"{env}HX_API=https://127.0.0.1:{port[n.name]} python3 /root/hx_node.py api {method} '{path}'" + (f" '{json.dumps(body)}'" if body is not None else "")
            r = json.loads(n.succeed(c, timeout=timeout).strip().splitlines()[-1])
            if ok and r["status"] >= 300:
                raise AssertionError(f"{n.name} {method} {path}: {r}")
            return r

        def ceph_units(n, kinds):
            """Service names of the Ceph daemons on a node (ids from /var/lib/ceph/<kind>/ceph-<id>): ceph-mon.hx1 on OpenRC, ceph-mon@hx1 on systemd."""
            out = []
            for kind in kinds:
                for i in n.succeed(f"ls /var/lib/ceph/{kind} 2>/dev/null | sed -n 's/^ceph-//p'").split():
                    out.append(f"ceph-{kind}@{i}" if n.init.name == "systemd" else f"ceph-{kind}.{i}")
            return out

        def wait_health(secs, what):
            try:
                ns[0].wait_until(lambda: hx(ns[0], "GET", "/ceph/status")["body"].get("health") == "HEALTH_OK", secs, 10, what)
            except Exception:
                print("[diag-health] " + ns[0].execute("ceph -s 2>&1 | head -25; ceph health detail 2>&1 | head -30", timeout=120)[1][-2500:], flush=True)
                raise

        def run_task(n, body, secs):
            """POST the install and wait. The shared host may kill a QEMU (earlyoom): start that node again and ask again; portage
            keeps what it merged, so the repeat continues where the kill happened."""
            for attempt in range(1, 5):
                if not n.q.alive():
                    m.note(f"{n.name}-restarted-{attempt}", True, "QEMU was gone")
                    n.start()
                    n.wait_for_ssh(900)
                    n.wait_until(lambda: n.http("web443" if port[n.name] == 443 else "web", "/api/health")[0] == 200, 900, 5, "api health")
                r = hx(n, "POST", "/ceph/install", dict(body, **({"allow_source": True} if allow_source else {})))
                try:
                    return task(n, r["body"]["upid"], 5400)
                except AssertionError as e:
                    if "QEMU is gone" not in str(e) or attempt == 4:
                        raise
            raise AssertionError("unreachable")

        def why(n, t, log):
            """A failed install/join task: keep everything the node knows (full task log, emerge.log, libraries) in the run output."""
            if t.get("status") == "ok" and t.get("exit_code") == 0:
                return
            d = os.path.join(m.out, n.name)
            os.makedirs(d, exist_ok=True)
            open(os.path.join(d, "task-log.txt"), "w").write("\n".join((log or {}).get("lines") or []) if isinstance(log, dict) else str(log))
            open(os.path.join(d, "emerge-state.txt"), "w").write(n.execute(
                "qlist -Iv libfmt ceph boost openblas; ls -la /usr/lib64/libfmt* /usr/lib/libfmt* 2>&1; "
                "grep -E 'libfmt' /var/log/emerge.log | tail -30; tail -n 60 /var/log/emerge.log; ldd /usr/lib64/librados.so.2 2>&1 | grep -i 'not found'",
                120)[1])

        sources = {}

        def no_source(n, t, log):
            """The install must compile nothing: a `>>> Emerging (n of m) cat/pkg` line (no `binary`) in the task log is a source build."""
            lines = (log or {}).get("lines") or [] if isinstance(log, dict) else []
            src = [l.strip()[:120] for l in lines if re.search(r">>> Emerging \(\d+ of \d+\)", l)]
            binary = sum(1 for l in lines if re.search(r">>> Emerging binary \(\d+ of \d+\)", l))
            sources[n.name] = src
            d = os.path.join(m.out, n.name)
            os.makedirs(d, exist_ok=True)
            open(os.path.join(d, "install-merges.txt"), "w").write("\n".join(l for l in lines if ">>> Emerging" in l) + "\n")
            (m.note if allow_source else m.check)(f"{n.name}-install-source-builds-0", not src or allow_source, f"{binary} binary merges, {len(src)} source builds: {src[:8]}")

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
                    if not n.q.alive():
                        raise AssertionError(f"{n.name}: task {upid}: node unreachable: its QEMU is gone (host memory kill?)")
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

        if resumed:
            names = {n.name: n.name for n in ns}
            major = 21
        else:
            m.phase("release catalog")
            cat = hx(ns[0], "GET", "/ceph/releases")["body"]
            majors = [r["major"] for r in cat["releases"] if r["available"]]
            m.check("catalog-lists-releases", bool(majors), json.dumps([(r["major"], r["newest"], r["repo"]) for r in cat["releases"]]))
            major = int(want) if want else cat.get("recommended") or max(majors)
            m.check("chosen-release-available", major in majors, f"release {major} of {majors}")
            unknown = hx(ns[0], "POST", "/ceph/install", {"release": "99"}, ok=False)
            m.check("unavailable-release-is-424", unknown["status"] == 424, str(unknown)[:300])
            m.phase(f"install Ceph {major}: new cluster on hx1")
            # hx1 keeps the binary packages it has to build (openblas, Boost with Python): hx2 and hx3 take them from it
            if hx1_cache:
                ns[0].succeed("printf 'FEATURES=\"${FEATURES} buildpkg\"\n' >> /etc/portage/make.conf; mkdir -p /var/cache/binpkgs")
            t, log = run_task(ns[0], {"release": str(major), "bootstrap": {
                "mode": "new", "public_network": f"{NET}.0/{PREFIX}", "mon_ip": ip["hx1"]}}, 5400)
            why(ns[0], t, log)
            m.check("hx1-install-task-ok", (t.get("status") == "ok" and t.get("exit_code") == 0), str(t) + "\n" + json.dumps(log)[-1500:])
            no_source(ns[0], t, log)
            st = hx(ns[0], "GET", "/ceph/releases")["body"]
            m.check("hx1-installed-release", st.get("installed_major") == major and st.get("pinned") == major, json.dumps(st)[:300])

            # small test guests: an OSD aims at 4 GiB of cache by default and would starve the node
            ns[0].succeed("ceph config set osd osd_memory_target 1073741824", timeout=60)
            ns[0].succeed("ceph config set mon mon_data_avail_warn 5", timeout=60)   # 24 GB lab disks: do not let a space warning hide the real health
            m.phase("hx2 and hx3 join")
            if hx1_cache:
                ns[0].succeed("emaint binhost --fix >/dev/null 2>&1; ls /var/cache/binpkgs | head -3; "
                              "nohup python3 -m http.server 8099 --directory /var/cache/binpkgs --bind " + ip["hx1"] + " >/dev/null 2>&1 &")
            for n in ns[1:]:
                if hx1_cache:
                    n.succeed("mkdir -p /etc/portage/binrepos.conf; printf '[hx1-built]\\npriority = 60\\nsync-uri = http://" + ip["hx1"] +
                              ":8099\\nlocation = /var/cache/binhost/hx1-built\\nverify-signature = false\\n' > /etc/portage/binrepos.conf/hx1-built.conf")
                t, log = run_task(n, {"release": str(major), "bootstrap": {
                    "mode": "join", "peer": f"{ip['hx1']}:{port['hx1']}", "username": "hxadmin", "password": PW, "mon_ip": ip[n.name]}}, 5400)
                why(n, t, log)
                m.check(f"{n.name}-join-task-ok", (t.get("status") == "ok" and t.get("exit_code") == 0), str(t) + "\n" + json.dumps(log)[-1500:])
                no_source(n, t, log)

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

        if loop:
            m.phase("fast loop: snapshot, then one OSD trial per binary in " + loop)
            m.snapshot_all("joined")
            trial = 0
            while not os.path.exists(os.path.join(loop, "stop")):
                nxt = os.path.join(loop, f"horcrux-api.{trial + 1}")
                if not os.path.exists(nxt):
                    time.sleep(10)
                    continue
                trial += 1
                res = os.path.join(loop, f"result.{trial}")
                try:
                    m.restore_all("joined")
                    srv2 = subprocess.Popen([sys.executable, "-m", "http.server", str(HTTP_PORT), "--directory", loop, "--bind", "0.0.0.0"],
                                            stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
                    try:
                        time.sleep(1)
                        for n in ns:
                            n.succeed(f"curl -sf --retry 3 http://10.0.2.2:{HTTP_PORT}/horcrux-api.{trial} -o /tmp/horcrux-api.new && chmod 755 /tmp/horcrux-api.new", timeout=600)
                            n.stop_unit("horcrux-api")
                            n.succeed("install -m755 /tmp/horcrux-api.new /usr/bin/horcrux-api")
                            n.start_unit("horcrux-api")
                            n.wait_until(lambda n=n: n.http("web443" if port[n.name] == 443 else "web", "/api/health")[0] == 200, 300, 5, "api health")
                    finally:
                        srv2.terminate()
                    out = []
                    for n in ns:
                        dev = n.succeed("lsblk -dnpo NAME,SIZE | awk '$2==\"12G\"{print $1}' | head -1").strip()
                        r = hx(n, "POST", "/ceph/osds", {"device": dev, "confirm": dev}, ok=False, timeout=900)
                        out.append(f"{n.name} create: {json.dumps(r)[-1500:]}")
                        if r["status"] >= 300:
                            break
                        n.wait_until(lambda n=n: n.execute("ceph osd stat 2>&1 | grep -E '[0-9]+ osds: [0-9]+ up'", timeout=60)[0] == 0, 120, 5, "osd stat")
                        out.append(n.execute("ceph osd tree; ls /etc/init.d | grep ceph; " + n.init.status_all() + " | grep -i ceph", timeout=60)[1])
                    ok = len(out) == 2 * len(ns) and "up" in out[-1]
                    open(res, "w").write(("OK\n" if ok else "FAIL\n") + "\n".join(out))
                except Exception as e:  # noqa: BLE001
                    open(res, "w").write(f"ERROR {e}\n")
            m.check("loop-stopped", True, f"{trial} trials")
            return

        m.phase("one OSD per node, HEALTH_OK")
        for n in ns[:1]:
            print("[diag] " + n.execute("ls /etc/init.d /etc/systemd/system/multi-user.target.wants 2>/dev/null | grep -i ceph; ldd /usr/lib64/ceph/compressor/libceph_zlib.so | grep -i -E 'isal|not found'; "
                                       "qlist -Iv isa-l; echo done", timeout=60)[1], flush=True)
        for n in ns:
            dev = n.succeed("lsblk -dnpo NAME,SIZE | awk '$2==\"12G\"{print $1}' | head -1").strip()
            hx(n, "POST", "/ceph/osds", {"device": dev, "confirm": dev}, timeout=900)
        try:
            ns[0].wait_until(lambda: len([o for o in hx(ns[0], "GET", "/ceph/osds")["body"] if o.get("status") == "up"]) == 3, 900, 10, "3 OSDs up")
        except Exception:
            print("[diag-osd] " + json.dumps(hx(ns[0], "GET", "/ceph/osds", ok=False))[:1500], flush=True)
            for n in ns:
                print(f"[diag-osd] {n.name}: " + n.execute("ceph -s 2>&1 | head -20; ceph osd tree 2>&1; ls /var/lib/ceph/osd/ 2>&1; tail -n 25 /var/log/ceph/ceph-osd.*.log 2>&1 | cut -c1-200", timeout=120)[1][-2500:], flush=True)
            raise
        mons = hx(ns[0], "GET", "/ceph/monitors")["body"]
        m.check("three-monitors", len(mons) == 3, json.dumps(mons)[:300])
        hx(ns[0], "POST", "/ceph/pools", {"name": "hxrbd", "pg_num": 32, "size": 3, "application": "rbd"})
        wait_health(900, "HEALTH_OK")
        m.check("cluster-health-ok", True, "3 mon, 3 osd, pool hxrbd")
        vers = hx(ns[0], "GET", "/system/versions")["body"]
        ceph_v = next((c for c in vers["components"] if c["id"] == "ceph"), {})
        m.check("about-reports-ceph", str(ceph_v.get("version", "")).startswith(f"{major}."), json.dumps(ceph_v))

        m.phase("a VM whose disk is on the RBD pool")
        sp = hx(ns[0], "POST", "/storage/pools", {"name": "hxrbd", "storage_type": "ceph", "path": "hxrbd"})["body"]
        pool_id = sp.get("id") or "hxrbd"
        print(f"[diag] storage pool: {json.dumps(sp)[:400]}", flush=True)
        vm = "rbdvm"
        hx(ns[0], "POST", "/vms", {"id": vm, "name": vm, "hypervisor": "qemu", "architecture": "x86_64", "cpus": 1, "memory": 256,
                                   "disk_size": 1, "status": "stopped", "display": {"protocol": "none"}, "hardware": {}})
        r = hx(ns[0], "POST", f"/vms/{vm}/disks", {"size_gb": 1, "storage": pool_id}, ok=False)
        m.check("vm-disk-on-rbd-pool", r["status"] < 300 and "rbd:" in json.dumps(r["body"]), str(r)[:400])
        # cirros boots from the pool: copy the image into the RBD image the disk created
        spec = re.search(r"rbd:([\w./-]+)", json.dumps(r["body"]))
        if spec:
            ns[0].succeed(f"qemu-img convert -n -f qcow2 -O raw /var/lib/horcrux/images/cirros.img rbd:{spec.group(1)}", timeout=300)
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
        ns[0].wait_until(lambda: len([o for o in hx(ns[0], "GET", "/ceph/osds")["body"] if o.get("status") == "up"]) == 2, 300, 10, "2 OSDs up")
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
        # the Ceph network address of this lab is added by hand after every boot, so the Ceph daemons that started before it did not
        # bind to it: start them again now that the address is there (an installed node has it from its network configuration)
        for u in ceph_units(ns[2], ("mon", "mgr")):
            ns[2].succeed(ns[2].init.restart(u), timeout=180)
        # the OSD comes back on its own at boot: with OpenRC through the boot script Horcrux wrote when it made the OSD (`local` runs it at boot;
        # here the address was missing at that moment, so run it again now), with systemd through the ceph-osd@ unit (restart it for the same reason)
        if ns[2].init.name == "openrc":
            ns[2].succeed("test -x /etc/local.d/50-horcrux-ceph-osd.start && /etc/local.d/50-horcrux-ceph-osd.start", timeout=300)
        else:
            for u in ceph_units(ns[2], ("osd",)):
                ns[2].succeed(ns[2].init.restart(u), timeout=300)
        try:
            ns[0].wait_until(lambda: len([o for o in hx(ns[0], "GET", "/ceph/osds")["body"] if o.get("status") == "up"]) == 3, 600, 10, "3 OSDs up again")
        except Exception:
            print("[diag-back] " + ns[2].execute(ns[2].init.status_all() + " | grep -i ceph; ceph -s 2>&1 | head -12; ceph osd tree 2>&1; tail -n 20 /var/log/ceph/ceph-osd.*.log 2>&1 | cut -c1-200", timeout=120)[1][-3000:], flush=True)
            raise
        wait_health(900, "HEALTH_OK after hx3 is back")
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
        ns[0].wait_until(lambda: len([o for o in hx(ns[0], "GET", "/ceph/osds")["body"] if o.get("status") == "up"]) == 3, 600, 10, "3 OSDs up again")
        wait_health(1200, "HEALTH_OK after the disk replacement")
        m.check("disk-replaced-health-ok", True, "new OSD on the wiped disk, data rebalanced")
        m.check("vm-still-runs", "running" in qmp(ns[1], "query-status"), "")

        if update_to:
            m.phase(f"update Ceph {major} -> {update_to} one node at a time, the VM keeps running from the pool")
            # a client that keeps writing through the whole update: every object put is logged with its result
            ns[0].succeed("cat > /root/ioloop.sh <<'EOF'\n#!/bin/sh\ni=0\nwhile [ ! -e /root/ioloop.stop ]; do\n  if [ -e /root/ioloop.pause ]; then touch /root/ioloop.paused; sleep 1; continue; fi\n  rm -f /root/ioloop.paused; i=$((i+1)); s=$(date +%s)\n"
                          "  if timeout 120 rados -p hxrbd put upd-$i /etc/hostname >/dev/null 2>&1; then r=ok; else sleep 3; "
                          "if timeout 120 rados -p hxrbd put upd-$i /etc/hostname >/dev/null 2>&1; then r=retried; else r=FAIL; fi; fi\n"
                          "  echo \"$i $r $(( $(date +%s) - s )) $s\" >> /root/ioloop.log; sleep 1\ndone\nEOF\n"
                          "rm -f /root/ioloop.stop /root/ioloop.pause /root/ioloop.paused /root/ioloop.log; chmod 755 /root/ioloop.sh; (setsid nohup /root/ioloop.sh >/dev/null 2>&1 &)")
            vmnode = ns[1]   # the VM was live-migrated to hx2

            def vm_fine(what):
                st = qmp(vmnode, "query-status")
                blk = qmp(vmnode, "query-block")
                stats = qmp(vmnode, "query-blockstats")
                failed = sum(int(x) for x in re.findall(r'"failed_(?:rd|wr|flush)_operations":\s*(\d+)', stats))
                m.check(f"vm-fine-{what}", "running" in st and "rbd" in blk and '"io-status": "failed"' not in blk and failed == 0,
                        f"status {st.strip()[-60:]}, failed block operations {failed}")

            def upgrade(n, steps, secs=5400):
                r = hx(n, "POST", "/ceph/upgrade", dict({"release": str(update_to), "steps": steps, "wait_secs": 600}, **({"allow_source": True} if allow_source else {})), ok=False)
                m.check(f"{n.name}-upgrade-{'+'.join(steps)}-accepted", r["status"] < 300, json.dumps(r)[:300])
                t, log = task(n, r["body"]["upid"], secs)
                why(n, t, log)
                m.check(f"{n.name}-upgrade-{'+'.join(steps)}-ok", t.get("status") == "ok" and t.get("exit_code") == 0, str(t) + "\n" + json.dumps(log)[-1500:])
                no_source(n, t, log)

            before = hx(ns[0], "GET", "/ceph/upgrade")["body"]
            m.check("upgrade-status-says-packages-first", before.get("next_step") == "packages" and before.get("installed_major") == major, json.dumps(before)[:300])
            vm_fine("before-update")
            for n in ns:       # one node at a time: its packages, then its monitor and manager, before the next node is touched
                if n is ns[0]:
                    # the writer is a rados command on hx1: it must not run while hx1's own ceph libraries are being
                    # replaced (that tests the package manager, not the cluster); it runs through everything else
                    ns[0].succeed("touch /root/ioloop.pause; for i in $(seq 1 150); do [ -e /root/ioloop.paused ] && exit 0; sleep 1; done; exit 1")
                    upgrade(n, ["packages"])
                    ns[0].succeed("rm -f /root/ioloop.pause")
                    upgrade(n, ["restart-mon", "restart-mgr"])
                else:
                    upgrade(n, ["packages", "restart-mon", "restart-mgr"])
                ns[0].wait_until(lambda: len(json.loads(ns[0].succeed("ceph quorum_status -f json --connect-timeout 5"))["quorum"]) == 3, 300, 5, "three monitors in quorum")
                vm_fine(f"after-{n.name}-mon-mgr")
            # a restarted manager reports its new version only once it has registered again: give the status
            # a short window to catch up; it must never stay on restart-mgr
            for _ in range(36):
                mid = hx(ns[0], "GET", "/ceph/upgrade")["body"]
                if mid.get("next_step") != "restart-mgr":
                    break
                time.sleep(5)
            m.check("upgrade-status-says-osds-next", mid.get("next_step") == "restart-osd", json.dumps(mid)[:300])
            for n in ns:       # then every OSD node in turn
                upgrade(n, ["restart-osd"])
                ns[0].wait_until(lambda: len([o for o in hx(ns[0], "GET", "/ceph/osds")["body"] if o.get("status") == "up"]) == 3, 600, 10, "3 OSDs up")
                vm_fine(f"after-{n.name}-osd")
            fin = hx(ns[0], "GET", "/ceph/upgrade")["body"]
            m.check("upgrade-status-says-finish", fin.get("next_step") == "finish", json.dumps(fin)[:300])
            upgrade(ns[0], ["finish"])
            done = hx(ns[0], "GET", "/ceph/upgrade")["body"]
            m.check("upgrade-status-done", done.get("next_step") is None and done.get("installed_major") == update_to, json.dumps(done)[:300])
            wait_health(1200, f"HEALTH_OK on Ceph {update_to}")
            vers = json.loads(ns[0].succeed("ceph versions -f json --connect-timeout 8"))
            m.check("every-daemon-on-new-release", len(vers.get("overall", {})) == 1 and all(f"ceph version {update_to}." in k for k in vers["overall"]), json.dumps(vers.get("overall"))[:300])
            ns[0].succeed("touch /root/ioloop.stop; sleep 3")
            lines = [l.split() for l in ns[0].succeed("cat /root/ioloop.log").splitlines() if l.strip()]
            worst = max((int(l[2]) for l in lines), default=0)
            bad = [l for l in lines if l[1] not in ("ok", "retried")]
            # the writer runs on hx1, whose own ceph client files are swapped by the package step: one put that
            # fails and then succeeds 3 s later is that swap, not the cluster. Two failures in a row is real.
            retried = sum(1 for l in lines if l[1] == "retried")
            m.check("client-io-through-the-update", len(lines) > 30 and not bad and worst < 90, f"{len(lines)} writes, {len(bad)} failed, {retried} needed one retry, slowest {worst}s; slow or failed: {[l for l in lines if l[1] != 'ok' or int(l[2]) > 20][:6]}")
            vm_fine("after-update")
            inst = hx(ns[0], "GET", "/ceph/releases")["body"]
            m.check("installed-and-pinned-new-release", inst.get("installed_major") == update_to and inst.get("pinned") == update_to, json.dumps(inst)[:300])
        hx(ns[1], "POST", f"/vms/{vm}/stop", ok=False)
        for n in ns:
            n.power_off()
        for k in keys.values():
            shutil.rmtree(os.path.dirname(k), ignore_errors=True)

    return Test("ceph-install-3-nodes", nodes=nodes, networks=[Network("ceph")], run=run, timeout=6 * 3600,
                description="Ceph from the API on 3 nodes: install, join, OSDs, pool, VM on RBD, live migration, node loss and return, disk replaced")
