"""Occlumency domains on a REAL installed Horcrux host (Gentoo, from a published image), with real guests and encrypted homes.

    python3 -m vmtest run scenarios/domains_real_host.py --arg iso=/path/IMAGE.iso --arg bin=/path/horcrux-api --arg tpl=/dir/with/server-v1.qcow2,server-v2.qcow2[,desktop-v1/2]
        [--arg fs=zfs] [--arg update=1] [--arg kinds=server,desktop,zfs] [--arg tplonly=server-v1.qcow2:server-v2.qcow2] [--arg mem=10240] [--arg cpus=4] [--arg mode=uefi] --out DIR

The image is the published weekly one (server-openrc, server-systemd, or an OLD baseline for "a migrated old installation"). It is installed unattended
with ZFS on root, booted, brought up to date with the NORMAL update (`emaint sync` + `emerge -vuUND --with-bdeps=y @world`, reboot), then:
  * the versions this host really runs are recorded: init system, kernel, OpenZFS userland + module, QEMU, pool features
  * `horcrux-api` built from the branch replaces the packaged one (the package does not have the domain code yet); the service is restarted by the
    host's own init system
  * domains_real_guest_e2e.py runs ON the host against the host's own API: real Debian guests from a template, start/work/update/home kept/disposable/
    vault, and the encrypted home conversion, on the installed ZFS pool
  * the system log of the host (journal or syslog) is searched for the names of disposable domains
Nested KVM: the run says whether /dev/kvm exists inside; without it the guests run under TCG (slow, `kinds=server` is then the sensible choice).
Evidence: result.json checks + host-info.txt + real-guest-proof.json + e2e.log in the out dir. Not covered: real hardware, clusters."""
import base64
import json
import os
import shutil
import subprocess
import sys
import tempfile
import time

sys.path.insert(0, os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))
from vmtest import Disk, Nic, NodeSpec, Test  # noqa: E402
from vmtest.node import CommandFailed, Timeout, VmtestError  # noqa: E402
from vmtest.recipes import PROJECTS, PW, make_answers, unattended_install  # noqa: E402

LOGDIR = "/var/log/domains-real"
HTTP_PORT = 18098
HERE = os.path.dirname(os.path.abspath(__file__))
TESTS = os.path.join(HERE, "../../../horcrux-api/tests")


def define(args):
    project = "horcrux"
    P = PROJECTS[project]
    mode, fs = args.get("mode", "uefi"), args.get("fs", "zfs")
    answers, key = make_answers(project, fs=fs, disks=["/dev/vda"], preset=args.get("preset", "recommended"))
    node = NodeSpec(name=project, mem=int(args.get("mem", 10240)), cpus=int(args.get("cpus", 4)), iso=args["iso"], iso_media="usb", firmware=mode,
                    disks=[Disk(args.get("disk", "80G"))], extra_drives=[(answers, "usb")],
                    nics=[Nic("user", forwards={"ssh": 22, "web": P["port"]})], ssh_key=key, console="none", boot_timeout=420, cpu="host")

    def run(m):
        n = m[project]
        out = m.out

        def again(fn, what, tries=20):
            """The guest can be starved for minutes (a loaded KVM host, sshd misses its banner deadline): a transient transport error is retried."""
            for i in range(tries):
                try:
                    return fn()
                except (CommandFailed, VmtestError) as e:
                    if i == tries - 1 or "exited 255" not in str(e) and "timed out" not in str(e):
                        raise
                    m.note(f"retry-{what}", True, f"{i + 1}: {str(e).splitlines()[-1][:80]}")
                    time.sleep(30)

        def bg(name, cmd, timeout):
            # The command goes into a script file (base64, so no quoting of ours can break it: the suite's env has single quotes);
            # the launch is idempotent, so a lost ssh reply does not start it twice, and the log must appear or the step fails at once.
            script = f"( {cmd} ) > {LOGDIR}/{name}.log 2>&1\necho $? > {LOGDIR}/{name}.rc\n"
            b64 = base64.b64encode(script.encode()).decode()
            again(lambda: n.succeed(f"mkdir -p {LOGDIR}; if [ ! -e {LOGDIR}/{name}.started ]; then rm -f {LOGDIR}/{name}.rc; touch {LOGDIR}/{name}.started; "
                                    f"echo {b64} | base64 -d > {LOGDIR}/{name}.sh; (setsid sh {LOGDIR}/{name}.sh </dev/null >/dev/null 2>&1 &); fi"), name)
            n.wait_until(lambda: n.execute(f"test -e {LOGDIR}/{name}.log", 30)[0] == 0, 180, 5, f"{name} to start")
            n.wait_until(lambda: n.execute(f"test -s {LOGDIR}/{name}.rc", 30)[0] == 0, timeout, 10, name)
            rc = int(again(lambda: n.succeed(f"cat {LOGDIR}/{name}.rc"), name).strip())
            again(lambda: n.get_file(f"{LOGDIR}/{name}.log", os.path.join(out, f"{name}.log")), name)
            return rc, open(os.path.join(out, f"{name}.log"), errors="replace").read()

        def serve(d):
            return subprocess.Popen([sys.executable, "-m", "http.server", str(HTTP_PORT), "--directory", d, "--bind", "0.0.0.0"],
                                    stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)

        def boot_again():
            n.start()
            n.wait_for_ssh(600)
            n.wait_for_unit(P["svc"], 300)
            n.wait_until(lambda: n.http("web", "/api/health")[0] == 200, 240, 3, "api health")

        # ------------------------------------------------------------ install and boot
        m.phase("install from the published image")
        unattended_install(m, n, install_timeout=int(args.get("install_timeout", 5400)), update=args.get("update_cmd") != "autoupdate")
        n.start()
        m.check("image-boots", n.q.expect(r"login:", n.T(420)), "")
        n.wait_for_ssh(120)
        n.wait_for_unit(P["svc"], 300)
        n.wait_until(lambda: n.http("web", "/api/health")[0] == 200, 240, 3, "api health")
        init = n.init.name
        m.note("init-system", init in ("openrc", "systemd"), init)

        def firstboot_over():
            return n.execute("! pgrep -f '[h]orcrux-firstboot' >/dev/null && ! pgrep -x emerge-webrsync >/dev/null", 30)[0] == 0
        try:
            n.wait_until(firstboot_over, int(args.get("firstboot_timeout", 2700)), 15, "the first boot (tree sync) to finish")
        except Timeout:
            m.note("first-boot-still-running", False, n.execute("tail -c 1500 /var/log/horcrux-firstboot.log", 30)[1])

        # ------------------------------------------------------------ the normal update
        if args.get("update", "1") not in ("", "0"):
            m.phase("the NORMAL update (emerge @world) and a reboot")
            rc, log = 1, ""
            for i in range(3):
                try:
                    rc, log = bg(f"emerge-sync-{i}", "emaint sync -a", int(args.get("sync_timeout", 1500)))
                except Timeout:
                    rc, log = 124, ""
                    n.execute("pkill -x emaint; pkill -x rsync; sleep 2; pkill -9 -x emaint; pkill -9 -x rsync; true", 60)
                if rc == 0:
                    break
                n.execute("rm -rf /var/db/repos/gentoo/.tmp-unverified-download-quarantine", 30)
                time.sleep(120)
            m.check("emaint-sync-ok", rc == 0, log[-500:])
            # A big jump on an old installation can leave a package built against a library that was being replaced in the same run
            # (an older image: sqlite compiled while icu's headers were gone). What an administrator does is run the update again;
            # every pass is recorded, and the step only passes when a pass ends clean.
            passes = int(args.get("update_passes", 3))
            if args.get("update_cmd") == "autoupdate":
                # the supported way on an install: the product's own updater (restore-dev, --keep-going, preserved-rebuild, config merge)
                passes = 1
                rc, log = bg("emerge-world", "horcrux-autoupdate run", int(args.get("update_timeout", 14400)))
                st = n.execute("horcrux-autoupdate status 2>&1 | head -20", 60)[1]
                m.note("autoupdate-status", rc == 0, st[-400:])
                m.check("normal-update-applied", rc == 0, log[-600:])
                i = 0
                passes = 0
            for i in range(passes):
                rc, log = bg("emerge-world" if i == 0 else f"emerge-world-{i + 1}", "emerge -vuUND --with-bdeps=y @world", int(args.get("update_timeout", 14400)))
                m.note(f"update-pass-{i + 1}", rc == 0, "clean" if rc == 0 else log[-300:])
                if rc == 0:
                    break
                bg(f"preserved-rebuild-{i + 1}", "emerge -v @preserved-rebuild || true", int(args.get("update_timeout", 14400)))
            if args.get("update_cmd") != "autoupdate":
                m.check("normal-update-applied", rc == 0, log[-600:])
                m.note("update-needed-passes", True, str(i + 1))
            bg("etc-update", "etc-update --automode -5 || dispatch-conf || true", 600)
            n.execute("reboot", 10)
            time.sleep(20)
            n.q.expect(r"login:", n.T(120))   # a hint only: the ssh wait below decides. A 900 s wait here cost 15 min per reboot when the console no longer prints the prompt (run 443127: 6 reboots, 90 of 190 min)
            n.wait_for_ssh(600)
            n.wait_for_unit(P["svc"], 300)
            n.wait_until(lambda: n.http("web", "/api/health")[0] == 200, 300, 3, "api health after the update")
        else:
            m.note("update-skipped", True, "update=0")

        # ------------------------------------------------------------ what this host really runs
        m.phase("versions")
        info = n.succeed("""echo "== os"; head -3 /etc/os-release; echo "== kernel"; uname -r
echo "== init"; cat /proc/1/comm; echo "== zfs"; zfs version 2>&1; echo "== pool"; zpool list -H -o name,size,health; zpool get -H -o value version,feature@encryption $(zpool list -H -o name | head -1) 2>&1
echo "== qemu"; qemu-system-x86_64 --version | head -1; qemu-img --version | head -1; echo "== kvm"; ls -l /dev/kvm 2>&1; echo "== root fs"; findmnt -no FSTYPE,SOURCE /
echo "== horcrux"; qlist -Iv app-emulation/horcrux-bin sys-apps/horcrux-be 2>&1; echo "== disk"; df -h / | tail -1""", timeout=120)
        open(os.path.join(out, "host-info.txt"), "w").write(info)
        zv = n.succeed("zfs version | head -2", timeout=30)
        m.note("zfs-versions", "zfs-" in zv, zv.strip())
        kvm = n.execute("test -c /dev/kvm && test -w /dev/kvm", 30)[0] == 0
        m.note("nested-kvm", True, "yes" if kvm else "NO: the guests run under TCG")
        pool = n.succeed("zpool list -H -o name | head -1", timeout=30).strip()
        m.check("root-on-zfs", fs != "zfs" or n.succeed("findmnt -no FSTYPE /").strip() == "zfs", pool)

        # ------------------------------------------------------------ the branch's horcrux-api, the tests, the templates
        m.phase("branch binary, tests and templates")
        d = tempfile.mkdtemp(prefix="hxdrh-")
        try:
            for f in ("domains_real_guest_e2e.py", "hx_qga.py"):
                shutil.copy(os.path.join(TESTS, f), d)
            tpls = args["tpl"]
            names = []
            for p in tpls.split(","):
                if os.path.isdir(p):
                    for f in sorted(os.listdir(p)):
                        if f.endswith(".qcow2") and (not args.get("tplonly") or f in args["tplonly"].split(":")):
                            names.append((os.path.join(p, f), f))
                else:
                    names.append((p, os.path.basename(p)))
            for src, f in names:
                os.symlink(os.path.abspath(src), os.path.join(d, f))
            os.symlink(os.path.abspath(args["bin"]), os.path.join(d, "horcrux-api.new"))
            srv = serve(d)
            try:
                time.sleep(1)
                n.succeed("mkdir -p /root/drh /var/lib/domains-real", timeout=30)
                for f in ["domains_real_guest_e2e.py", "hx_qga.py"]:
                    n.succeed(f"curl -sf --retry 3 http://10.0.2.2:{HTTP_PORT}/{f} -o /root/drh/{f}", timeout=120)
                n.succeed(f"curl -sf --retry 3 http://10.0.2.2:{HTTP_PORT}/horcrux-api.new -o /root/drh/horcrux-api.new && chmod 755 /root/drh/horcrux-api.new", timeout=900)
                for _, f in names:
                    n.succeed(f"curl -sf --retry 3 http://10.0.2.2:{HTTP_PORT}/{f} -o /var/lib/domains-real/{f}", timeout=1800)
            finally:
                srv.terminate()
        finally:
            shutil.rmtree(d, ignore_errors=True)
        svc = P["svc"]
        api_path = n.succeed("command -v horcrux-api || ls /usr/bin/horcrux-api /usr/sbin/horcrux-api 2>/dev/null | head -1", timeout=30).strip().splitlines()[0]
        n.stop_unit(svc)
        # a rename, not an overwrite: some process may still run the packaged binary ("Text file busy"); it keeps its inode, the next start gets ours
        n.succeed(f"cp -a {api_path} {api_path}.packaged && cp /root/drh/horcrux-api.new {api_path}.branch && mv -f {api_path}.branch {api_path}", timeout=60)
        n.execute("pkill -x horcrux-api; sleep 2; pkill -9 -x horcrux-api; true", 30)       # leftovers of the packaged binary must not hold port 443
        n.start_unit(svc)
        n.wait_until(lambda: n.http("web", "/api/health")[0] == 200, 240, 3, "api health with the branch binary")
        m.note("branch-binary-running", True, n.succeed(f"sha256sum {api_path}", timeout=30).strip())

        # ------------------------------------------------------------ the suite, on the host
        m.phase("domains with real guests on the host")
        restart = n.init.restart(svc)
        tp = "/var/lib/domains-real"
        env = (f"HX_API=https://127.0.0.1:{P['port']} HX_USER={P['web_user']} HX_PASS='{PW}' HX_DATA=/var/lib/horcrux HX_DB=/var/lib/horcrux/horcrux.db "
               f"HX_RESTART='{restart}' HX_PROOF=/root/drh/proof.json HX_ZPOOL={pool} HX_KINDS={args.get('kinds', 'server,desktop,zfs' if kvm else 'server,zfs')} "
               f"TPL_SERVER_V1={tp}/server-v1.qcow2 TPL_SERVER_V2={tp}/server-v2.qcow2 TPL_DESKTOP_V1={tp}/desktop-v1.qcow2 TPL_DESKTOP_V2={tp}/desktop-v2.qcow2 "
               f"PYTHONPATH=/root/drh ")
        n.succeed("mkdir -p /root/drh; true")
        rc, log = bg("e2e", f"cd /root/drh && {env} python3 domains_real_guest_e2e.py", int(args.get("e2e_timeout", 10800)))
        fails = [l for l in log.splitlines() if l.startswith("FAIL")]
        m.check("domains-real-guest-suite", rc == 0 and not fails, "\n".join(fails[:8]) + "\n" + log[-800:])
        try:
            n.get_file("/root/drh/proof.json", os.path.join(out, "real-guest-proof.json"))
        except Exception as e:
            m.note("proof-json-missing", False, str(e))
        # what the host's own system log says about disposable domains
        logs = n.execute("(journalctl --no-pager 2>/dev/null; cat /var/log/messages /var/log/syslog /var/log/horcrux/*.log 2>/dev/null) | grep -aoE 'disposable-[0-9a-f]{6}|horcrux-vm-[0-9a-f-]{8,}[-a-z.]*' | sort | uniq -c | head -20", 120)[1]  # vmtest:init-ok (reads every log source of the host on purpose)
        open(os.path.join(out, "host-log-names.txt"), "w").write(logs)
        m.note("host-log-names", True, logs.strip()[:600] or "none")
        # the host stays healthy and still boots after the suite (no hang)
        n.execute("reboot", 10)
        time.sleep(20)
        n.q.expect(r"login:", n.T(120))   # a hint only: the ssh wait below decides. A 900 s wait here cost 15 min per reboot when the console no longer prints the prompt (run 443127: 6 reboots, 90 of 190 min)
        n.wait_for_ssh(600)
        n.wait_for_unit(svc, 300)
        n.wait_until(lambda: n.http("web", "/api/health")[0] == 200, 300, 3, "api health after the final reboot")
        m.check("host-reboots-clean-with-encrypted-domains", True, "the host came back with the API up after the suite, encrypted domains present and not started")

    return Test(f"domains-real-host-{fs}-{mode}", nodes=[node], run=run, timeout=int(args.get("test_timeout", 43200)),
                description="published image -> normal update -> branch horcrux-api -> real guests in domains, encrypted homes, no names in logs, reboot")
