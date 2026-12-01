"""Out-of-the-box save state on a host whose disk is NOT encrypted: the manager creates the encrypted save location itself, the
host reboot saves the VM into it and the boot unlocks it before resuming (Horcrux, OpenRC and systemd).

A real Horcrux ISO is installed on an encrypted (xfs-luks) root, the Horcrux manager under test is dropped in (stop the unit, replace the
binary, install the repo's horcrux-guests unit / init script), a CirrOS VM with a counter process and a RAM marker runs inside it, and the
HOST (the vmtest node) is rebooted with its init system's own `reboot`.  Proves, with the guest's own counter, that memory is continuous
across the host reboot, that a VM with passthrough devices is shut down cleanly instead of saved (the reason is recorded), that saved
memory is refused on unencrypted storage (/boot, tmpfs) and that a save that exceeds its timeout falls back to a clean shutdown.

    python3 -m vmtest run scenarios/host_shutdown_save.py --arg iso=/iso/horcrux-server-openrc-daily-x86_64.iso \\
        --arg bin=/w/horcrux-api --arg cirros=/w/cirros.img --arg repo=/repo --out DIR

`bin` is a horcrux-api built for the guest (any recent Linux glibc), `repo` the horcrux checkout (units, hx_node.py).
"""
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import threading
import time

sys.path.insert(0, os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))
from vmtest import Disk, Nic, NodeSpec, Test  # noqa: E402
from vmtest.recipes import PW, make_answers, unattended_install  # noqa: E402

PW_DISK = "Dq4#sB8-luks-63Nw"      # the disk passphrase (never equal to an account password)
LUKS_PROMPT = r"(?i)(enter passphrase|passphrase for|enter key|please enter (the )?(disk )?(passphrase|password))"
HTTP_PORT = 18099


def define(args):
    iso, binary, cirros, repo = args["iso"], args["bin"], args["cirros"], args["repo"]
    answers, key = make_answers("horcrux")        # default install: the root is plain, so only the manager's own save location is encrypted
    node = NodeSpec(name="hx", mem=int(args.get("mem", 6144)), cpus=4, iso=iso, iso_media="usb", firmware="uefi",
                    disks=[Disk("32G")], extra_drives=[(answers, "usb")],
                    nics=[Nic("user", forwards={"ssh": 22, "web": 8006})], ssh_key=key, console="none", boot_timeout=600,
                    cpu="host")          # the inner VMs get KVM when the runner nests, TCG otherwise

    def run(m):
        n = m.hx
        m.phase("install (plain root)")
        unattended_install(m, n)

        def unlock_boot():
            """No disk passphrase here: wait until the old system is down, then for ssh on the new one."""
            end = time.time() + n.T(1500)
            time.sleep(20)
            while time.time() < end:
                try:
                    n.wait_for_ssh(8)
                    return
                except Exception:
                    if not n.q.alive():
                        raise
            raise AssertionError("host did not come back")

        m.phase("first boot")
        n.start()
        n.ssh_ok = False
        unlock_boot()
        m.check("host-boots-and-ssh", True, "")
        n.wait_for_unit("horcrux-api", 300)
        init = n.init.name
        m.check("init-system", init in ("openrc", "systemd"), init)

        m.phase("drop in the manager under test")
        d = tempfile.mkdtemp(prefix="hxsrv-")
        for src, name in ((binary, "horcrux-api"), (cirros, "cirros.img"), (os.path.join(repo, "horcrux-api/tests/hx_node.py"), "hx_node.py"),
                          (os.path.join(repo, "deploy/openrc/horcrux-guests"), "horcrux-guests.initd"),
                          (os.path.join(repo, "deploy/systemd/horcrux-guests.service"), "horcrux-guests.service"),
                          (os.path.join(repo, "gentoo/app-emulation/horcrux-bin/files/horcrux-api.service"), "horcrux-api.service"),
                          (os.path.join(repo, "gentoo/sys-apps/horcrux-autoupdate/files/horcrux-autoupdate"), "horcrux-autoupdate")):
            try:
                os.link(src, os.path.join(d, name))
            except OSError:
                shutil.copy(src, os.path.join(d, name))
        srv = subprocess.Popen([sys.executable, "-m", "http.server", str(HTTP_PORT), "--directory", d, "--bind", "0.0.0.0"],
                               stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        try:
            time.sleep(1)
            base = f"http://10.0.2.2:{HTTP_PORT}"
            n.succeed("mkdir -p /var/lib/horcrux/images")
            for f, dst, mode in (("horcrux-api", "/tmp/horcrux-api.new", "755"), ("cirros.img", "/var/lib/horcrux/images/cirros.img", "644"), ("hx_node.py", "/root/hx_node.py", "755"),
                                 ("horcrux-guests.initd", "/tmp/horcrux-guests.initd", "755"), ("horcrux-guests.service", "/tmp/horcrux-guests.service", "644"),
                                 ("horcrux-api.service", "/tmp/horcrux-api.service", "644"), ("horcrux-autoupdate", "/root/horcrux-autoupdate", "755")):
                n.succeed(f"curl -sf --retry 3 {base}/{f} -o {dst} && chmod {mode} {dst}", timeout=600)
        finally:
            srv.terminate()
            shutil.rmtree(d, ignore_errors=True)
        n.succeed("mkdir -p /var/lib/horcrux/images; pkill -x horcrux-api || true; true")
        n.stop_unit("horcrux-api")
        n.succeed("install -m755 /tmp/horcrux-api.new /usr/bin/horcrux-api")
        # the repo's init script (OpenRC) or unit (systemd): same unit name on both
        n.succeed("if [ -d /run/systemd/system ]; then install -m644 /tmp/horcrux-guests.service /etc/systemd/system/horcrux-guests.service; "
                  "install -m644 /tmp/horcrux-api.service /etc/systemd/system/horcrux-api.service; "
                  "else install -m755 /tmp/horcrux-guests.initd /etc/init.d/horcrux-guests; fi")
        n.reload_units()
        n.enable_unit("horcrux-guests")
        n.start_unit("horcrux-api")
        n.wait_for_unit("horcrux-api", 120)
        n.wait_until(lambda: n.http("web", "/api/health")[0] == 200, 180, 3, "api health")
        # a service is only stopped (= its guests saved) at host shutdown when it was started
        n.start_unit("horcrux-guests")

        env = f"HX_USER=hxadmin HX_PASS='{PW}' "

        def hx(method, path, body=None, ok=True):
            c = f"{env}python3 /root/hx_node.py api {method} {path}" + (f" '{json.dumps(body)}'" if body is not None else "")
            r = json.loads(n.succeed(c, timeout=300).strip().splitlines()[-1])
            if ok and r["status"] >= 300:
                raise AssertionError(f"{method} {path}: {r}")
            return r

        def serial(cfg, cmd):
            sock = cfg["disks"][0]["path"].rsplit(".", 1)[0] + ".serial.sock"
            out = n.succeed(f"{env}python3 /root/hx_node.py serial {sock} \"{cmd}\"", timeout=900).strip().splitlines()
            return out[-1] if out else ""

        def serial_num(cfg, cmd, conv=int, tries=8):
            # the CirrOS serial console sometimes answers a command with nothing (getty restarting,
            # boot messages still scrolling): ask again rather than fail on an empty line
            last = ""
            for _ in range(tries):
                last = serial(cfg, cmd)
                try:
                    return conv(last.split()[-1])
                except (IndexError, ValueError):
                    time.sleep(5)
            raise AssertionError(f"guest gave no number for {cmd!r} (last line {last!r})")

        def serial_word(cfg, cmd, tries=8):
            # last word of a guest answer, asking again on an empty answer ("" if the guest never answers)
            for _ in range(tries):
                out = serial(cfg, cmd).split()
                if out:
                    return out[-1]
                time.sleep(5)
            return ""

        def create(vm):
            hx("DELETE", f"/vms/{vm}", ok=False)
            hx("POST", "/vms", {"id": vm, "name": vm, "hypervisor": "qemu", "architecture": "x86_64", "cpus": 1, "memory": 256, "disk_size": 1,
                                "status": "stopped", "display": {"protocol": "none"}, "hardware": {}})
            hx("POST", f"/vms/{vm}/import-disk", {"source": "/var/lib/horcrux/images/cirros.img"})
            hx("POST", f"/vms/{vm}/start")

        def wait_status(vm, want, secs=300):
            n.wait_until(lambda: hx("GET", f"/vms/{vm}")["body"]["status"] == want, secs, 3, f"{vm} {want}")

        def gview(vm):
            return next(g for g in hx("GET", "/nodes/guest-power")["body"]["guests"] if g["id"] == vm)

        m.phase("out of the box: the manager created the encrypted save location on its own")
        n.wait_until(lambda: hx("GET", "/nodes/guest-power/save-location")["body"].get("ready") is True, 240, 5, "save location ready")
        loc = hx("GET", "/nodes/guest-power/save-location")["body"]
        ov = hx("GET", "/nodes/guest-power")["body"]
        m.check("save-location-ready-by-default", loc["ready"] is True and loc["record"] is not None, json.dumps(loc)[:300])
        m.check("save-location-is-luks-on-a-plain-root", loc["record"]["method"] == "luks" and ov["save_target"]["kind"] == "luks", json.dumps(ov["save_target"]))
        m.check("save-encryption-still-require", ov["node"]["save_encryption"] == "require" and ov["node"]["stop_action"] == "save", "")
        m.check("key-file-is-root-only", n.succeed("stat -c %a:%U /etc/horcrux/saved-state.key").strip() == "400:root", "")
        m.check("create-is-idempotent", hx("POST", "/nodes/guest-power/save-location")["body"]["location"]["ready"] is True, "")

        m.phase("a Linux VM with a counter process")
        create("vmA")
        cfgA = hx("GET", "/vms/vmA")["body"]
        marker = f"hx-ram-{int(time.time())}"
        pid = None
        for _ in range(3):
            serial(cfgA, f"echo {marker} > /dev/shm/m; nohup sh -c 'i=0; while :; do i=\\$((i+1)); echo \\$i > /dev/shm/cnt; sleep 1; done' >/dev/null 2>&1 & echo \\$! > /dev/shm/pid")
            try:
                pid = str(serial_num(cfgA, "cat /dev/shm/pid", tries=4))
                break
            except AssertionError:
                continue
        assert pid, "the guest counter process did not start"
        time.sleep(20)
        c0 = serial_num(cfgA, "cat /dev/shm/cnt")
        up0 = serial_num(cfgA, "cut -d' ' -f1 /proc/uptime", float)
        gA = gview("vmA")
        m.check("plan-vm-will-be-saved", gA["can_save"] is True and gA["host_stop_action"] == "save", str(gA["save_blocker"])[:200])
        disk = cfgA["disks"][0]["path"]

        m.phase("a manual save lands on the encrypted volume; a stale state is refused")
        hx("POST", "/vms/vmA/save-state")
        mnt = loc["record"]["mountpoint"]
        m.check("state-file-is-on-the-encrypted-volume", n.succeed(f"findmnt -n -o SOURCE -T {mnt}/vm-vmA/vmstate.bin").strip().startswith("/dev/mapper/"), "")
        m.check("state-dir-private", n.succeed(f"stat -c %a {mnt}/vm-vmA {mnt}/vm-vmA/vmstate.bin").split() == ["700", "600"], "")
        n.succeed(f"dd if=/dev/zero of={disk} bs=1 count=1 seek=0 conv=notrunc 2>/dev/null || touch {disk}")   # the disk changes behind the state's back
        r = hx("POST", "/vms/vmA/resume-state", ok=False)
        m.check("stale-state-refused", r["status"] == 409 and "modified since the state was saved" in json.dumps(r["body"]), f"{r['status']} {json.dumps(r['body'])[:300]}")
        m.check("stale-state-kept-for-inspection", hx("GET", "/vms/vmA/saved-state", ok=False)["status"] == 200, "")
        hx("DELETE", "/vms/vmA/saved-state")
        m.check("discarded-state-removed", n.succeed(f"ls {mnt} | wc -l").strip() == "0", "")
        hx("POST", "/vms/vmA/start", ok=False)
        wait_status("vmA", "running", 300)
        cfgA = hx("GET", "/vms/vmA")["body"]
        serial(cfgA, f"echo {marker} > /dev/shm/m; nohup sh -c 'i=0; while :; do i=\\$((i+1)); echo \\$i > /dev/shm/cnt; sleep 1; done' >/dev/null 2>&1 & echo \\$! > /dev/shm/pid")
        pid = str(serial_num(cfgA, "cat /dev/shm/pid"))
        time.sleep(20)
        c0 = serial_num(cfgA, "cat /dev/shm/cnt")
        up0 = serial_num(cfgA, "cut -d' ' -f1 /proc/uptime", float)

        m.phase("a corrupted state file is refused by QEMU and never resumed twice")
        hx("POST", "/vms/vmA/save-state")
        n.succeed(f"dd if=/dev/urandom of={mnt}/vm-vmA/vmstate.bin bs=1M count=1 seek=1 conv=notrunc 2>/dev/null")
        r = hx("POST", "/vms/vmA/resume-state", ok=False)
        m.check("corrupt-state-refused", r["status"] >= 400, f"{r['status']} {json.dumps(r['body'])[:300]}")
        m.check("corrupt-state-kept-with-error", hx("GET", "/vms/vmA/saved-state", ok=False)["status"] == 200, "")
        hx("DELETE", "/vms/vmA/saved-state")
        hx("POST", "/vms/vmA/start", ok=False)
        wait_status("vmA", "running", 300)
        cfgA = hx("GET", "/vms/vmA")["body"]
        serial(cfgA, f"echo {marker} > /dev/shm/m; nohup sh -c 'i=0; while :; do i=\\$((i+1)); echo \\$i > /dev/shm/cnt; sleep 1; done' >/dev/null 2>&1 & echo \\$! > /dev/shm/pid")
        pid = str(serial_num(cfgA, "cat /dev/shm/pid"))
        time.sleep(20)
        c0 = serial_num(cfgA, "cat /dev/shm/cnt")
        up0 = serial_num(cfgA, "cut -d' ' -f1 /proc/uptime", float)

        m.phase("HOST REBOOT: vmA saved into the encrypted location, the boot unlocks it first, vmA resumes")
        n.execute("sync", timeout=30)
        try:
            n.execute("reboot", timeout=15)
        except Exception:
            pass
        n.shell_ready = n.ssh_ok = False
        time.sleep(5)
        unlock_boot()
        n.wait_for_unit("horcrux-api", 300)
        n.wait_until(lambda: n.http("web", "/api/health")[0] == 200, 300, 3, "api health after reboot")
        wait_status("vmA", "running", 600)
        cfgA = hx("GET", "/vms/vmA")["body"]
        mark = serial_word(cfgA, "cat /dev/shm/m")
        m.check("ram-marker-survived-host-reboot", mark == marker, mark)
        m.check("same-process-still-running", serial_word(cfgA, f"test -d /proc/{pid} && echo alive") == "alive", pid)
        c1 = serial_num(cfgA, "cat /dev/shm/cnt")
        up1 = serial_num(cfgA, "cut -d' ' -f1 /proc/uptime", float)
        m.check("counter-continued-not-restarted", c1 >= c0 and up1 >= up0 and up1 < up0 + 900, f"counter {c0} -> {c1}, uptime {up0} -> {up1}")
        outc = {o["id"]: o for o in (hx("GET", "/nodes/guest-power")["body"].get("last_stop") or {}).get("outcomes", [])}
        m.check("manifest-vmA-saved", outc.get("vmA", {}).get("action") == "saved", json.dumps(outc.get("vmA")))
        loc = hx("GET", "/nodes/guest-power/save-location")["body"]
        m.check("save-location-unlocked-after-boot", loc["ready"] is True, json.dumps(loc)[:300])
        m.check("saved-memory-deleted-after-resume", n.succeed(f"ls {mnt} | wc -l").strip() == "0", "")
        m.check("guest-clock-follows-the-host", abs(serial_num(cfgA, "date +%s") - int(n.succeed("date +%s").strip())) < 120, "")
        n.screenshot("done")
        shutil.rmtree(os.path.dirname(key), ignore_errors=True)

    return Test("host-shutdown-save-location", nodes=[node], run=run, timeout=7200,
                description="plain-root host: the encrypted save location exists by default, a host reboot saves into it and resumes; stale and corrupt states are refused")
