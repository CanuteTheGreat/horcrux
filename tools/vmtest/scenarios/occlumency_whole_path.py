"""Occlumency, the whole path, in ONE run: from the newest PUBLISHED image to working domains, doing only what docs/OCCLUMENCY-QUICKSTART.md says.

    python3 -m vmtest run scenarios/occlumency_whole_path.py --arg iso=/path/IMAGE.iso [--arg tpl=DIR_WITH_desktop-v1.qcow2] [--arg stop_after=role]
        [--arg mem=10240] [--arg cpus=4] --out DIR

Nothing is built by the test and nothing is placed by hand except what is named here as a LAB DIFFERENCE:
  * the machine is installed from the published image (unattended, ZFS on root, UEFI), under an emulated Intel IOMMU (nested KVM), with the three
    devices the role claims: an emulated e1000e card, an xHCI controller and an Intel HDA sound chip;
  * it is updated with `emerge --getbinpkg --usepkgonly` (a package without a binary fails the step: that is a finding, not something to work around);
  * the role is switched on with `horcrux role apply --fresh-install --emerge`, the net VM comes from the package `sys-apps/horcrux-netvm-image`,
    the USB VM and audio VM from `horcrux svcvm`, then domains, policy, frames, home encryption, a reboot and an ordinary update.
LAB DIFFERENCE: the role turns sshd off at boot (a real machine is reached on its console). The harness reaches the machine over ssh on the management NIC,
so the step `lab-keeps-ssh` turns sshd back on, and says so in the result.
Every step records its own result in result.json; `proof-keys.json` maps them to the keys of proof.json. Steps are named after the quick start.
Not covered: real hardware, real DMA isolation, a real TPM. Phases: install, update, role, netvm, svcvm, domains, policy, frames, vault, crypt, reboot, update2."""
import base64
import json
import os
import subprocess
import sys
import tempfile
import time

sys.path.insert(0, os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))
from vmtest import Disk, Nic, NodeSpec, Test  # noqa: E402
from vmtest.node import CommandFailed, Timeout, VmtestError  # noqa: E402
from vmtest.recipes import PROJECTS, PW, make_answers, unattended_install  # noqa: E402

LOGDIR = "/var/log/whole-path"
HTTP_PORT = 18099
PHASES = ["install", "update", "role", "netvm", "svcvm", "domains", "policy", "frames", "vault", "crypt", "reboot", "update2"]
CARD_MAC = "52:54:00:60:00:09"


def define(args):
    project = "horcrux"
    P = PROJECTS[project]
    base = args.get("base")          # a saved machine (disk.qcow2 + key) after the update: the install and the update are not repeated
    if base:
        answers, key = None, os.path.join(base, "key")
    else:
        answers, key = make_answers(project, fs="zfs", disks=["/dev/vda"], preset=args.get("preset", "recommended"))
    node = NodeSpec(
        name=project, mem=int(args.get("mem", 10240)), cpus=int(args.get("cpus", 4)), iso=None if base else args["iso"], iso_media="usb", firmware="uefi",
        disks=[Disk(path=os.path.join(base, "disk.qcow2")) if base else Disk(args.get("disk", "80G"))], extra_drives=[] if base else [(answers, "usb")],
        nics=[Nic("user", forwards={"ssh": 22, "web": P["port"]}), Nic("user", forwards={}, subnet="10.77.0.0/24", mac=CARD_MAC, model="e1000e")],
        ssh_key=key, console="none", boot_timeout=420, cpu="host",
        extra_args=["-machine", "kernel-irqchip=split", "-device", "intel-iommu,intremap=on,caching-mode=on",
                    "-device", "qemu-xhci,id=svcxhci", "-device", "intel-hda,id=hda0", "-device", "hda-duplex,bus=hda0.0"])
    stop_after = args.get("stop_after", PHASES[-1])
    assert stop_after in PHASES, f"stop_after must be one of {PHASES}"

    def run(m):
        n = m[project]
        out = m.out
        init = {"v": ""}

        def again(fn, what, tries=20):
            for i in range(tries):
                try:
                    return fn()
                except (CommandFailed, VmtestError) as e:
                    if i == tries - 1 or "exited 255" not in str(e) and "timed out" not in str(e):
                        raise
                    m.note(f"retry-{what}", True, f"{i + 1}: {str(e).splitlines()[-1][:80]}")
                    time.sleep(30)

        def sh(cmd, timeout=120):
            """(rc, output) of one command on the machine; a transport error is retried"""
            return again(lambda: n.execute(cmd, timeout), "sh")

        def bg(name, cmd, timeout):
            script = f"( {cmd} ) > {LOGDIR}/{name}.log 2>&1\necho $? > {LOGDIR}/{name}.rc\n"
            b64 = base64.b64encode(script.encode()).decode()
            again(lambda: n.succeed(f"mkdir -p {LOGDIR}; if [ ! -e {LOGDIR}/{name}.started ]; then rm -f {LOGDIR}/{name}.rc; touch {LOGDIR}/{name}.started; "
                                    f"echo {b64} | base64 -d > {LOGDIR}/{name}.sh; (setsid sh {LOGDIR}/{name}.sh </dev/null >/dev/null 2>&1 &); fi"), name)
            n.wait_until(lambda: n.execute(f"test -e {LOGDIR}/{name}.log", 30)[0] == 0, 180, 5, f"{name} to start")
            n.wait_until(lambda: n.execute(f"test -s {LOGDIR}/{name}.rc", 30)[0] == 0, timeout, 10, name)
            rc = int(again(lambda: n.succeed(f"cat {LOGDIR}/{name}.rc"), name).strip())
            again(lambda: n.get_file(f"{LOGDIR}/{name}.log", os.path.join(out, f"{name}.log")), name)
            return rc, open(os.path.join(out, f"{name}.log"), errors="replace").read()

        def reboot(what):
            n.execute("reboot", 10)
            time.sleep(20)
            n.wait_for_ssh(900)
            n.wait_until(lambda: n.http("web", "/api/health")[0] == 200, 600, 5, f"api health after {what}")

        def init_cmd(action, svc):
            """the init system's own way to enable/start/restart a service (what the guide says per init)"""
            if init["v"] == "systemd":
                return {"enable": f"systemctl enable --now {svc}", "restart": f"systemctl restart {svc}", "active": f"systemctl is-active {svc}"}[action]
            return {"enable": f"rc-update add {svc} default && rc-service {svc} start", "restart": f"rc-service {svc} restart", "active": f"rc-service {svc} status"}[action]

        def save(name, text):
            open(os.path.join(out, f"step-{name}.txt"), "w", errors="replace").write(text)

        def done(phase):
            if stop_after == phase:
                m.note("stopped-after", True, phase)
                return True
            return False

        # ---------------------------------------------------------------- install
        m.phase("install from the published image")
        if base:
            n.start()
        else:
            unattended_install(m, n, install_timeout=int(args.get("install_timeout", 5400)), update=False)
            n.start()
            m.check("image-boots", n.q.expect(r"login:", n.T(420)), "")
        n.wait_for_ssh(300)
        n.wait_for_unit(P["svc"], 300)
        n.wait_until(lambda: n.http("web", "/api/health")[0] == 200, 240, 3, "api health")
        init["v"] = n.init.name
        m.check("published_image", init["v"] in ("openrc", "systemd"), f"installed from {os.path.basename(args['iso'])}; init {init['v']}")
        try:
            n.wait_until(lambda: n.execute("! pgrep -f '[h]orcrux-firstboot' >/dev/null && ! pgrep -x emerge-webrsync >/dev/null", 30)[0] == 0,
                         int(args.get("firstboot_timeout", 2700)), 15, "the first boot (tree sync) to finish")
        except Timeout:
            m.note("first-boot-still-running", False, n.execute("tail -c 1500 /var/log/horcrux-firstboot.log", 30)[1])
        if done("install"):
            return
        if base:
            m.note("resumed-from-base", True, base)

        # ---------------------------------------------------------------- update: binary packages only
        m.phase("the update, from binary packages only")
        if base:
            m.note("update-skipped", True, "resumed from a base made after the update")
        else:
            rc, log = bg("sync", "emaint sync -a", int(args.get("sync_timeout", 1500)))
            m.check("emaint-sync", rc == 0, log[-400:])
            rc, log = bg("world", "emerge --getbinpkg --usepkgonly --verbose --update --deep --newuse @world", int(args.get("update_timeout", 14400)))
            src = [l for l in log.splitlines() if l.startswith(">>> Emerging (") and "binary" not in l]
            m.check("packages_only", rc == 0 and not src, "rc=%d; source builds: %s\n%s" % (rc, src[:5], log[-700:]))
            sh("etc-update --automode -5 || dispatch-conf || true", 600)
            reboot("the update")
            if args.get("save_base"):
                d = args["save_base"]
                os.makedirs(d, exist_ok=True)
                n.execute("poweroff", 10)
                n.q.wait_exit(180)
                subprocess.check_call(["qemu-img", "convert", "-O", "qcow2", n.disks[0], os.path.join(d, "disk.qcow2")])
                subprocess.check_call(["cp", key, os.path.join(d, "key")])
                m.note("base-saved", True, d)
                n.start()
                n.wait_for_ssh(600)
        if done("update"):
            return

        # ---------------------------------------------------------------- the role, the documented way
        m.phase("the role: preflight, plan, apply --fresh-install --emerge, reboot, resume")
        pci = sh("lspci -D -nn", 60)[1]
        open(os.path.join(out, "lspci.txt"), "w").write(pci)

        def addr(pat):
            for l in pci.splitlines():
                if pat in l:
                    return l.split()[0]
            return ""
        card, xhci, hda = addr("8086:10d3"), addr("1b36:000d"), addr("8086:2668") or addr("Audio device")
        m.check("devices-present", bool(card and xhci and hda), f"card {card} xhci {xhci} hda {hda}")
        mgmt = sh("lspci -D | grep -i -E 'virtio|ethernet' | grep -v 82574 | head -1 | cut -d' ' -f1", 60)[1].strip()
        # the guide's step 3: the IOMMU on the kernel command line (be.conf, horcrux-be grubcfg), a reboot
        if "intel_iommu=on" not in sh("cat /proc/cmdline", 30)[1]:
            rc, o = sh("sed -i 's|^CMDLINE=\"\\(.*\\)\"|CMDLINE=\"\\1 intel_iommu=on iommu.strict=1\"|' /etc/horcrux/be.conf && horcrux-be grubcfg 2>&1", 300)
            m.check("iommu-on-the-kernel-line", rc == 0, o[-400:])
            n.execute("reboot", 10)
            time.sleep(20)
            n.wait_for_ssh(900)
            n.wait_until(lambda: "intel_iommu=on" in sh("cat /proc/cmdline", 30)[1], 300, 10, "the machine is back with the IOMMU on")
        rc, o = sh("horcrux role preflight 2>&1", 120)
        save("role-preflight", f"rc={rc}\n{o}")
        m.check("role-preflight", rc == 0, f"rc={rc} " + o[:900])
        rc, o = sh("horcrux role plan 2>&1", 120)
        save("role-plan", f"rc={rc}\n{o}")
        m.check("role-plan", rc == 0, f"rc={rc} " + o[:900])
        emerge_flag = "--emerge"
        if args.get("preinstall"):
            # DISCOVERY ONLY (never in the lane): the role packages are not binary packages on the binhost yet and the packaged horcrux still emerges a set that does not exist,
            # so they are emerged by hand (a source build is allowed here) to see what the later steps do. A run with this argument proves nothing for packages_only.
            emerge_flag = ""
            rc, log = bg("preinstall", "mkdir -p /etc/portage/package.use && echo 'sys-apps/util-linux caps' > /etc/portage/package.use/owp-discovery && emerge --getbinpkg --noreplace --quiet sys-apps/horcrux-occlumency sys-kernel/horcrux-occlumency-kconfig sys-apps/horcrux-be sys-apps/horcrux-netvm sys-apps/horcrux-svcvm sys-apps/horcrux-occlumency-policy", 7200)
            m.note("DISCOVERY-preinstall", rc == 0, log[-300:])
            if args.get("save_base_pre") and rc == 0:
                d = args["save_base_pre"]
                os.makedirs(d, exist_ok=True)
                n.execute("poweroff", 10)
                n.q.wait_exit(180)
                subprocess.check_call(["qemu-img", "convert", "-O", "qcow2", n.disks[0], os.path.join(d, "disk.qcow2")])
                subprocess.check_call(["cp", key, os.path.join(d, "key")])
                m.note("base-pre-saved", True, d)
                n.start()
                n.wait_for_ssh(600)
        rc, log = bg("role-apply", f"horcrux role apply --fresh-install {emerge_flag} --claim net,usb,audio --accept-network-loss --host-owned {mgmt}", int(args.get("role_timeout", 3600)))
        m.check("role-apply", rc == 0, log[-900:])
        # LAB DIFFERENCE (see the docstring): the harness's own control channel
        sh({"systemd": "systemctl enable sshd.service", "openrc": "rc-update add sshd default"}[init["v"]], 60)
        m.note("lab-keeps-ssh", True, "the role turned sshd off at boot; the harness turned it back on (a real machine is reached on its console)")
        n.execute("reboot", 10)
        time.sleep(20)
        n.wait_for_ssh(900)
        diag = sh("(echo == cmdline; cat /proc/cmdline; echo == lspci; lspci -k -nn; echo == vfio dmesg; dmesg | grep -i -E 'vfio|iommu|DMAR' | head -40; echo == devices.list; cat /etc/horcrux/occlumency/devices.list; "
                  "echo == be; horcrux-be list 2>&1 | head -20; echo == boot; ls -la /boot /boot/grub 2>&1 | head -40; echo == initramfs vfio; for i in /boot/initramfs* /boot/initrd*; do echo $i; lsinitrd $i 2>/dev/null | grep -i -E 'vfio|claim' | head -8; done; "
                  "echo == vfio kernel; grep -h -E 'CONFIG_VFIO' /boot/config-* 2>&1 | head -12; ls /lib/modules/*/kernel/drivers/vfio 2>&1 | head; modinfo vfio-pci 2>&1 | head -3; lsmod | grep -i vfio; for i in /boot/initramfs-*.img; do echo $i; lsinitrd $i 2>/dev/null | grep -c '[.]ko'; lsinitrd $i 2>/dev/null | grep -E 'drivers/vfio' | head; done; echo == claim run; /usr/libexec/horcrux-occlumency/vfio-claim 2>&1 | head; "
                  "echo == grub; grep -n -E 'linux|initrd' /boot/grub/grub.cfg | head -12) 2>&1", 300)[1]
        save("role-after-reboot", diag)
        rc, o = sh("horcrux role resume", 300)
        m.check("role-resume", rc == 0, o[-700:])
        rc, o = sh("horcrux role status --json", 60)
        st = json.loads(o) if o.strip().startswith("{") else {}
        m.check("role-active", st.get("state") == "active", o[-500:])
        for a in (card, xhci, hda):
            drv = sh(f"basename $(readlink /sys/bus/pci/devices/{a}/driver)", 30)[1].strip()
            m.check(f"claimed-{a}", drv == "vfio-pci", drv)
        if done("role"):
            return

        # ---------------------------------------------------------------- net VM from the package
        m.phase("the net VM from the package, with the package's own kernel")
        rc, log = bg("netvm-pkg", "emerge --getbinpkg --usepkgonly sys-apps/horcrux-netvm sys-apps/horcrux-netvm-image", 1800)
        m.check("netvm-package-installed", rc == 0, log[-600:])
        rc, o = sh(f"horcrux netvm setup --nic {card} --zone work --zone personal --update-proxy", 120)
        m.check("netvm-setup", rc == 0, o[-500:])
        rc, o = sh("horcrux netvm image adopt", 120)
        m.check("netvm-image-adopt", rc == 0, o[-500:])
        rc, o = sh(init_cmd("enable", "horcrux-netvm"), 120)
        m.check("netvm-service", rc == 0, o[-400:])
        n.wait_until(lambda: "up" in sh("horcrux netvm status", 60)[1].lower(), 300, 10, "the net VM to be up")
        argv = sh("ps -eo args | grep '[q]emu-system.*-kernel' | grep -i netvm | head -1", 60)[1]
        open(os.path.join(out, "netvm-argv.txt"), "w").write(argv)
        own = "/images/" in argv and "vmlinuz" in argv
        m.check("netvm_own_kernel", own, "the net VM's -kernel is the one in the verified image store: " + argv[:300])
        if done("netvm"):
            return
        # the remaining phases are added as each earlier one runs green (docs/OCCLUMENCY-QUICKSTART.md, steps 5 to 10)
        m.check("phases-implemented", False, "the scenario does not drive these phases yet, so a full run can not be green: svcvm, domains, policy, frames, vault, crypt, reboot, update2")

    return Test("occlumency-whole-path", nodes=[node], run=run, timeout=int(args.get("test_timeout", 43200)),
                description="published image -> binary-only update -> role -> net VM (own kernel) -> USB/audio VM -> domains -> policy -> frames -> vault -> crypt -> reboot -> update")
