"""USB VM / audio VM package on a MIGRATED-style OLD install: published old image -> NORMAL update -> the svcvm package files -> nothing changes.

    python3 -m vmtest run scenarios/occlumency_svcvm_migrated.py --arg iso=/path/OLD.iso [--arg fs=zfs|ext4] [--arg bin=/path/horcrux] [--arg update=1] --out DIR

Proves, on a real old installation (installed from a published image, as a user has it), with the files of gentoo/sys-apps/horcrux-svcvm (the OpenRC script or the systemd
unit, exactly what the ebuild's src_install installs) and the `horcrux` CLI of the branch (`bin=`, it carries `horcrux svcvm`) put on it AFTER the normal update:
  1. the host keeps its own USB and sound: the loaded modules, /sys/bus/usb devices, sound cards and PCI driver bindings are identical before and after
  2. the service is NOT enabled and NOT running; starting the unit on a host with no svcvm.toml does nothing (systemd: the condition skips it; OpenRC: status stays stopped)
  3. no svcvm.toml, no /var/lib/horcrux/migrate/m7/svcvm, no /run/horcrux/occlumency files appear; `horcrux svcvm status|check-config|pending|audio list` say "not configured" and write nothing
  4. the guests of the old install (one guest with data, made through its own API) and sshd are exactly as before
It does NOT prove: that the ebuild installs these files (tools/svcvm/test_package.py checks the ebuild text; no emerge of the unpublished package is run), a real USB controller
on the old host, the Occlumency role itself (that is occlumency-migrate's test: migrate_old_install.py).
"""
import json
import re
import os
import shutil
import subprocess
import sys
import tempfile
import time

sys.path.insert(0, os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))
from vmtest import Disk, Nic, NodeSpec, Test  # noqa: E402
from vmtest.node import Timeout  # noqa: E402
from vmtest.recipes import PROJECTS, PW, make_answers, unattended_install  # noqa: E402

HTTP_PORT = 18098
LOGDIR = "/var/log/svcvm-test"
HERE = os.path.dirname(os.path.abspath(__file__))
PKG = os.path.join(HERE, "..", "..", "..", "gentoo", "sys-apps", "horcrux-svcvm", "files")

FINGERPRINT = r"""
# only the modules that decide who owns USB and sound (a host loads unrelated modules lazily, so the whole list differs between two boots: run 68508)
echo "modules $(cut -d' ' -f1 /proc/modules | grep -E '^(vfio|usbcore|usb_common|usbhid|usb_storage|uas|xhci|ehci|ohci|uhci|snd|soundcore|hid)' | sort | sha256sum | cut -c1-16)"
echo "usb $(ls /sys/bus/usb/devices 2>/dev/null | sort | sha256sum | cut -c1-16)"
echo "snd $(cat /proc/asound/cards 2>/dev/null | sha256sum | cut -c1-16)"
echo "pcidrv $(for d in /sys/bus/pci/devices/*; do echo $(basename $d) $(basename $(readlink $d/driver 2>/dev/null) 2>/dev/null); done | sha256sum | cut -c1-16)"
echo "input $(ls /sys/class/input 2>/dev/null | sort | sha256sum | cut -c1-16)"
echo "etc-horcrux $(find /etc/horcrux -type f 2>/dev/null | sort | xargs -r sha256sum | sha256sum | cut -c1-16)"
echo "state-m7 $(ls -A /var/lib/horcrux/migrate/m7 2>&1 | sha256sum | cut -c1-16)"
echo "run-occ $(ls -A /run/horcrux/occlumency 2>&1 | sha256sum | cut -c1-16)"
"""


def define(args):
    project = "horcrux"
    P = PROJECTS[project]
    mode, fs = args.get("mode", "uefi"), args.get("fs", "zfs")
    answers, key = make_answers(project, fs=fs, disks=["/dev/vda"], preset=args.get("preset", "recommended"))
    node = NodeSpec(name=project, mem=int(args.get("mem", 6144)), cpus=int(args.get("cpus", 4)), iso=args["iso"], iso_media="usb", firmware=mode,
                    disks=[Disk(args.get("disk", "60G"))], extra_drives=[(answers, "usb")],
                    nics=[Nic("user", forwards={"ssh": 22, "web": P["port"]})], ssh_key=key, console="none", boot_timeout=420, cpu="host")

    def run(m):
        n = m[project]
        out = m.out
        env = f"HX_API=https://127.0.0.1:{P['port']} HX_USER={P['web_user']} HX_PASS='{PW}' "

        def bg(name, cmd, timeout):
            n.succeed(f"mkdir -p {LOGDIR}; rm -f {LOGDIR}/{name}.rc; (setsid sh -c '{cmd} > {LOGDIR}/{name}.log 2>&1; echo $? > {LOGDIR}/{name}.rc' </dev/null >/dev/null 2>&1 &)")
            n.wait_until(lambda: n.execute(f"test -s {LOGDIR}/{name}.rc", 30)[0] == 0, timeout, 10, name)
            rc = int(n.succeed(f"cat {LOGDIR}/{name}.rc").strip())
            n.get_file(f"{LOGDIR}/{name}.log", os.path.join(out, f"svcvm-{name}.log"))
            return rc, open(os.path.join(out, f"svcvm-{name}.log"), errors="replace").read()

        def hx(method, path, body=None):
            c = f"{env}python3 /root/hx_node.py api {method} {path}" + (f" '{json.dumps(body)}'" if body is not None else "")
            return json.loads(n.succeed(c, timeout=300).strip().splitlines()[-1])

        def serve_and_fetch(files, timeout=900):
            """files: {name_on_guest_url: (local_path, guest_path, mode)}; served from this machine on 10.0.2.2"""
            d = tempfile.mkdtemp(prefix="hxsvc-")
            try:
                for name, (src, _, _) in files.items():
                    shutil.copy(src, os.path.join(d, name))
                srv = subprocess.Popen([sys.executable, "-m", "http.server", str(HTTP_PORT), "--directory", d, "--bind", "0.0.0.0"], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
                try:
                    time.sleep(1)
                    for name, (_, dst, mode_) in files.items():
                        n.succeed(f"mkdir -p $(dirname {dst}) && curl -sf --retry 3 http://10.0.2.2:{HTTP_PORT}/{name} -o {dst} && chmod {mode_} {dst}", timeout=timeout)
                finally:
                    srv.terminate()
            finally:
                shutil.rmtree(d, ignore_errors=True)

        def boot_again():
            n.wait_for_ssh(600)
            n.wait_for_unit(P["svc"], 300)
            n.wait_until(lambda: n.http("web", "/api/health")[0] == 200, 240, 3, "api health")

        m.phase("install from the OLD image")
        unattended_install(m, n, install_timeout=int(args.get("install_timeout", 5400)))
        n.start()
        m.check("old-image-boots", n.q.expect(r"login:", n.T(420)), "")
        boot_again()
        init = n.init.name
        m.note("old-install-state", True, f"init={init} rootfs={n.succeed('findmnt -no FSTYPE /').strip()}\n" + n.succeed("uname -r; qlist -Iv app-emulation/horcrux-bin 2>&1; true")[:300])
        serve_and_fetch({"hx_node.py": (os.path.join(HERE, "../../../horcrux-api/tests/hx_node.py"), "/root/hx_node.py", "755")}, 120)

        m.phase("one guest with data, through the old install's own API")
        n.succeed(r"""set -e
mkdir -p /root/seed/g1; cd /root/seed; head -c 2097152 /dev/urandom > g1/blob; seq 1 3000 > g1/numbers; truncate -s 64M /root/g1.img; mkfs.ext4 -q -F -d g1 /root/g1.img
mkdir -p /var/lib/horcrux/images; mv /root/g1.img /var/lib/horcrux/images/g1.img""", timeout=300)
        br = n.succeed("for b in /sys/class/net/*/bridge; do basename $(dirname $b); done | head -1").strip()
        hx("DELETE", "/vms/g1")
        hx("POST", "/vms", {"id": "g1", "name": "g1", "hypervisor": "qemu", "architecture": "x86_64", "cpus": 1, "memory": 256, "disk_size": 1, "status": "stopped",
                            "display": {"protocol": "none"}, "hardware": {"nets": [{"bridge": br, "model": "virtio"}]}})
        hx("POST", "/vms/g1/import-disk", {"source": "/var/lib/horcrux/images/g1.img"})

        def guest_sig():
            v = [x for x in hx("GET", "/vms")["body"] if x["id"] == "g1"]
            disk = n.succeed("sha256sum /var/lib/horcrux/images/g1.img | cut -d' ' -f1").strip()
            sshd = n.execute("pgrep -x sshd >/dev/null", 30)[0] == 0
            return json.dumps({"vm": {k: v[0].get(k) for k in ("id", "name", "memory", "cpus")} if v else None, "disk": disk, "sshd": sshd}, sort_keys=True)

        sig0 = guest_sig()
        m.check("guest-with-data-created", '"vm": {' in sig0, sig0[:200])

        if args.get("update", "1") not in ("", "0"):
            m.phase("the NORMAL update (emerge @world) and a reboot")

            def firstboot_over():
                return n.execute("! pgrep -f '[h]orcrux-firstboot' >/dev/null && ! pgrep -x emerge-webrsync >/dev/null", 30)[0] == 0
            try:
                n.wait_until(firstboot_over, int(args.get("firstboot_timeout", 2700)), 15, "the first boot (tree sync) to finish")
            except Timeout:
                m.note("first-boot-still-running", False, n.execute("tail -c 1500 /var/log/horcrux-firstboot.log", 30)[1])
            rc, log = 1, ""
            for i in range(3):
                name = "emerge-sync" if i == 0 else f"emerge-sync-retry{i}"
                try:
                    rc, log = bg(name, "emaint sync -a", int(args.get("sync_timeout", 1500)))
                except Timeout:
                    rc, log = 124, n.execute(f"tail -c 600 {LOGDIR}/{name}.log", 30)[1]
                    n.execute("pkill -x emaint; pkill -x rsync; sleep 2; pkill -9 -x emaint; pkill -9 -x rsync; true", 60)
                if rc == 0 and n.execute("test -e /etc/portage/make.profile", 30)[0] == 0:
                    break
                if rc == 0:
                    rc = 1  # the sync said ok but left no profile (dangling make.profile, run 68508 baseline leg): try again
                n.execute("rm -rf /var/db/repos/gentoo/.tmp-unverified-download-quarantine", 30)
                time.sleep(120)
            m.check("emaint-sync-ok", rc == 0, log[-600:])
            rc, log = bg("emerge-world", "emerge -vuUND --with-bdeps=y @world", int(args.get("update_timeout", 14400)))
            failed_pkgs = re.findall(r">>> Failed to emerge (\S+)", log)
            complete, merged = rc == 0, len(re.findall(r">>> Installing", log))
            if not complete:
                # an unrelated package of the world can fail to build (2026-12-28: sys-apps/fwupd, sys-fs/zfs built from source): the owner runs the same command with --keep-going
                m.note("emerge-world-first-try-failed", False, f"failed packages: {failed_pkgs}\n" + log[-400:])
                rc, log = bg("emerge-world-keep-going", "emerge -vuUND --with-bdeps=y --keep-going @world", int(args.get("update_timeout", 14400)))
                failed_pkgs = re.findall(r">>> Failed to emerge (\S+)", log) or failed_pkgs
                merged += len(re.findall(r">>> Installing", log))
            m.check("normal-update-applied", complete or merged > 0, f"complete={complete} failed={failed_pkgs} merged={merged}\n" + log[-500:])
            bg("etc-update", "( etc-update --automode -5 || dispatch-conf || true )", 600)
            n.execute("reboot", 10)
            time.sleep(20)
            n.q.expect(r"login:", n.T(120))   # a hint only: the ssh wait below decides. A 900 s wait here cost 15 min per reboot when the console no longer prints the prompt (run 443127: 6 reboots, 90 of 190 min)
            boot_again()
        else:
            m.note("update-skipped", True, "update=0: no normal update was run in this leg")

        # ---------------------------------------------------------------- the svcvm package files, as the ebuild installs them
        m.phase("package files put on the updated host")
        fp0 = n.succeed(FINGERPRINT).strip()
        sig1 = guest_sig()
        files = {}
        if init == "openrc":
            files["svc"] = (os.path.join(PKG, "horcrux-svcvm.initd"), "/etc/init.d/horcrux-svcvm", "755")
        else:
            files["svc"] = (os.path.join(PKG, "horcrux-svcvm.service"), "/usr/lib/systemd/system/horcrux-svcvm.service", "644")
        binpath = args.get("bin")
        if binpath:
            files["horcrux"] = (binpath, "/usr/local/bin/horcrux-svcvm-cli", "755")
        serve_and_fetch(files)
        cli = "/usr/local/bin/horcrux-svcvm-cli" if binpath else "horcrux"
        rc, o = n.execute(f"{cli} svcvm --help", 30)
        if rc != 0 and not binpath:
            m.note("svcvm-cli-not-published-yet", True, f"the packaged horcrux has no `svcvm` yet (pass bin=)\n{o[:200]}")
        else:
            m.check("svcvm-cli-present", rc == 0 and "pending" in o, o[:300])
        if init == "systemd":
            n.reload_units()

        # 2. not enabled, not running; starting it on a host with no svcvm.toml does nothing
        if init == "openrc":
            rc1, st = n.execute("rc-service horcrux-svcvm status; true", 30)  # vmtest:init-ok (the two init systems are asked in their own words on purpose: runlevels vs ConditionResult)
            rc2, lv = n.execute("rc-update show -v | grep horcrux-svcvm | sed 's/^[^|]*|//' | tr -d ' [:space:]' | wc -c; true", 30)  # `show -v` lists EVERY script; the part after the bar names its runlevels: empty = in none vmtest:init-ok
            m.check("service-not-running-not-in-any-runlevel", "stopped" in st and lv.strip().splitlines()[-1] == "0", f"{st.strip()} | runlevels={lv.strip()}")
        else:
            rc1, en = n.execute("systemctl is-enabled horcrux-svcvm; true", 30)  # vmtest:init-ok (the two init systems are asked in their own words on purpose: runlevels vs ConditionResult)
            rc2, ac = n.execute("systemctl is-active horcrux-svcvm; true", 30)  # vmtest:init-ok (the two init systems are asked in their own words on purpose: runlevels vs ConditionResult)
            m.check("service-not-enabled-not-active", "enabled" not in en.split() and ac.strip() in ("inactive", "unknown"), f"enabled={en.strip()} active={ac.strip()}")
            n.execute("systemctl start horcrux-svcvm; true", 60)  # vmtest:init-ok (the two init systems are asked in their own words on purpose: runlevels vs ConditionResult)
            rc3, ac2 = n.execute("systemctl is-active horcrux-svcvm; true", 30)  # vmtest:init-ok (the two init systems are asked in their own words on purpose: runlevels vs ConditionResult)
            rc4, res = n.execute("systemctl show horcrux-svcvm -p ConditionResult -p ActiveState -p Result; true", 30)  # vmtest:init-ok (the two init systems are asked in their own words on purpose: runlevels vs ConditionResult)
            m.check("start-without-svcvm-toml-is-skipped-by-the-condition", "ConditionResult=no" in res and ac2.strip() == "inactive", res.strip())

        # 3. the CLI says "not configured" and writes nothing
        if rc == 0:
            texts = []
            for sub in ("status", "check-config", "pending", "audio list", "audit"):
                r, t = n.execute(f"{cli} svcvm {sub}; echo rc=$?", 60)
                texts.append(f"{sub}: {t.strip()[:200]}")
            m.note("svcvm-cli-on-an-unconfigured-host", True, "\n".join(texts))
            m.check("cli-says-not-configured", "not configured" in texts[0] and "absent" in texts[1], "\n".join(texts)[:500])
            r, t = n.execute(f"{cli} svcvm allow nothing --domain x; echo rc=$?", 60)
            m.check("cli-refuses-changes-when-not-configured", "rc=0" not in t, t.strip()[:300])

        # 1 + 3 + 4. the host did not change in any way
        fp1 = n.succeed(FINGERPRINT).strip()
        m.check("host-keeps-its-usb-and-sound-nothing-written", fp0 == fp1, f"before:\n{fp0}\nafter:\n{fp1}")
        none = n.execute("ls /etc/horcrux/occlumency/svcvm.toml /var/lib/horcrux/migrate/m7/svcvm /run/horcrux/occlumency/svcvmd.pid 2>&1; true", 30)[1]
        m.check("no-svcvm-config-or-state-exists", none.count("No such file") == 3, none.strip())
        m.check("guest-and-sshd-unchanged", sig1 == guest_sig() and json.loads(sig0)["disk"] == json.loads(sig1)["disk"], f"{sig0} vs {sig1}")
        n.execute("reboot", 10)
        time.sleep(20)
        n.q.expect(r"login:", n.T(120))   # a hint only: the ssh wait below decides. A 900 s wait here cost 15 min per reboot when the console no longer prints the prompt (run 443127: 6 reboots, 90 of 190 min)
        boot_again()
        # what to look at when this fails: the service unit's own state (enabled? active?) and WHICH fingerprint line or guest value moved
        if init == "systemd":
            unit_state = n.execute("systemctl is-enabled horcrux-svcvm; systemctl is-active horcrux-svcvm; systemctl list-units --all --no-legend 'horcrux-svcvm*' 2>&1; ls /etc/systemd/system/*.wants/ 2>/dev/null | grep -i svcvm", 60)[1]  # vmtest:init-ok (the unit state is branch-specific here)
        else:
            unit_state = n.execute("rc-service horcrux-svcvm status 2>&1; rc-update show -v 2>&1 | grep svcvm", 60)[1]  # vmtest:init-ok (the unit state is branch-specific here)
        fp2 = n.succeed(FINGERPRINT).strip()
        sig2 = guest_sig()
        moved = [f"{a!r} -> {b!r}" for a, b in zip(fp0.splitlines(), fp2.splitlines()) if a != b]
        if len(fp0.splitlines()) != len(fp2.splitlines()):
            moved.append("the fingerprint has another number of lines")
        if sig2 != sig1:
            moved.append(f"guest {sig1} -> {sig2}")
        m.check("still-inactive-after-a-reboot", not moved, "service units: " + unit_state.strip() + "\nmoved: " + ("; ".join(moved) or "nothing"))

    return Test(f"occlumency-svcvm-migrated-{fs}-{mode}", nodes=[node], run=run, timeout=int(args.get("test_timeout", 28800)),
                description="old image -> normal update -> svcvm package files + CLI -> inactive, host USB/sound/guests unchanged, also after a reboot")
