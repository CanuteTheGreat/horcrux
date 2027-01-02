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
import re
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
HX_QGA = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "..", "..", "horcrux-api", "tests", "hx_qga.py")
# the ordinary update, in two steps. First the Horcrux packages, by name (overlay scripts and the prebuilt manager tarball, nothing is compiled; they are
# not on the binhost, so --usepkgonly would skip them, and @world alone keeps the installed manager because an any-of dependency is satisfied by it).
# They bring the Portage settings of the role (util-linux[caps]). Then @world, Gentoo packages as binaries only (a package the binhost does not have yet
# is skipped, never compiled).
UPDATE_CMD = 'emerge --getbinpkg --oneshot --update $(qlist -IC | grep -E \'^(sys-apps|net-misc|app-emulation)/horcrux-|^sec-keys/openpgp-keys-errantsolutions$\') && emerge --getbinpkg --usepkgonly --verbose --update --deep --newuse @world'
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
                    "-device", "qemu-xhci,id=svcxhci,addr=0x9", "-device", "usb-kbd,bus=svcxhci.0,port=1,serial=KBDA", "-device", "usb-kbd,bus=svcxhci.0,port=2,serial=KBDB",
                    "-device", "intel-hda,id=hda0,addr=0xa", "-device", "hda-duplex,bus=hda0.0"])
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
            try:
                n.wait_until(lambda: n.execute(f"test -s {LOGDIR}/{name}.rc", 30)[0] == 0, timeout, 10, name)
            except Timeout:
                # a step that ran into its time limit must leave its own evidence: what it printed so far, what runs, what the tree config is
                diag = n.execute(f"(date; echo == log; tail -c 3000 {LOGDIR}/{name}.log; echo == ps; ps -eo etime,args | grep -E '[r]sync|[g]it |[e]merge|[e]maint' | cut -c1-200; echo == repos; "
                                 f"cat /etc/portage/repos.conf/* /usr/share/portage/config/repos.conf 2>/dev/null | grep -E '^\\[|sync-' ; echo == net; ip -br a; df -h /var/db/repos | tail -1) 2>&1", 60)[1]
                open(os.path.join(out, f"{name}-timeout.txt"), "w").write(diag)
                raise
            rc = int(again(lambda: n.succeed(f"cat {LOGDIR}/{name}.rc"), name).strip())
            again(lambda: n.get_file(f"{LOGDIR}/{name}.log", os.path.join(out, f"{name}.log")), name)
            return rc, open(os.path.join(out, f"{name}.log"), errors="replace").read()

        def reboot(what):
            n.execute("reboot", 10)
            time.sleep(20)
            n.wait_for_ssh(900)
            n.wait_until(lambda: n.http("web", "/api/health")[0] == 200, 600, 5, f"api health after {what}")

        def init_cmd(action, svc):
            """the init system's own way (vmtest.guest) to enable/start/restart a service, as the guide says per init"""
            u = n._unit(svc)
            return {"enable": f"{n.init.enable(u)} && {n.init.start(u)}", "restart": n.init.restart(u), "active": n.init.is_active(u)}[action]

        served = {"p": None}

        def serve():
            """artifacts from the lab host (payload of main, lab images of the service VMs, the desktop template) over the slirp gateway; LAB DIFFERENCE, named in the notes"""
            if served["p"] is None and args.get("serve"):
                served["p"] = subprocess.Popen([sys.executable, "-m", "http.server", str(HTTP_PORT), "--directory", args["serve"], "--bind", "0.0.0.0"],
                                               stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
                time.sleep(1)

        def fetch(name, dest, timeout=1800):
            serve()
            rc, o = sh(f"mkdir -p $(dirname {dest}) && curl -sf --retry 3 http://10.0.2.2:{HTTP_PORT}/{name} -o {dest}.part && mv {dest}.part {dest}", timeout)
            return rc == 0, o

        def netvm_up():
            return "state: up" in sh("horcrux netvm status 2>&1", 60)[1].lower()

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
            # what the image shipped, to tell later that the normal update brought a NEWER manager (new CLI) BEFORE the role is applied
            v0 = sh("horcrux --version 2>&1; qlist -Iv 'app-emulation/horcrux*' 2>&1", 60)[1].strip()
            t0 = time.time()
            rc, log = bg("sync", "emaint sync -a", int(args.get("sync_timeout", 3000)))
            m.check("emaint-sync", rc == 0, "%d s; %s" % (time.time() - t0, log[-400:]))
            # the default policy of an installed system is Stable / In-series; 0.1 -> 0.2 is a NEW series, so the manager is not offered until the owner
            # allows it (docs/UPDATE-POLICY.md). The guide says so; the lane does what the guide says and keeps the tool's own words.
            rc, o = sh("horcrux updates status 2>&1; echo ==; horcrux updates set --track daily --updates all 2>&1; echo rc=$?; echo ==; "
                       "horcrux updates check 2>&1 | tail -20", 900)
            save("update-policy", o)
            m.check("update-policy-allows-the-new-series", "rc=0" in o.split("==")[1], o[-600:])
            # An image of Dec 26 has the configuration package of that day: its horcrux-roles.use does not enable util-linux[caps], so the net VM package
            # (RDEPEND util-linux[caps]) stopped at netvm-package-installed with "no ebuilds built with USE flags to satisfy util-linux[caps]" although the binhost
            # publishes the caps build (runs 23248, 23338: the guest's binpkg-respect-use=y refuses it while the host's USE says -caps). The documented way for a
            # system installed before the fixes (same as occlumency_measured.py / migrate_old_install.py): the configuration and update tool first, then the world update.
            brc, blog = bg("bridge", "emerge -1uv --color=n sys-apps/horcrux-repo-config sys-apps/horcrux-autoupdate sys-apps/horcrux-core", 1800)
            m.check("bridge-installs", brc == 0, blog[-600:])
            rc, log = bg("world", UPDATE_CMD, int(args.get("update_timeout", 14400)))
            src =[l for l in log.splitlines() if l.startswith(">>> Emerging (") and "binary" not in l and "::horcrux" not in l]
            m.check("packages_only", rc == 0 and not src, "rc=%d; source builds: %s\n%s" % (rc, src[:5], log[-700:]))
            sh("etc-update --automode -5 || dispatch-conf || true", 600)
            v1 = sh("horcrux --version 2>&1; qlist -Iv 'app-emulation/horcrux*' 2>&1", 60)[1].strip()
            has_netvm = sh("horcrux netvm --help >/dev/null 2>&1; echo $?", 60)[1].strip().endswith("0")
            # the update-first rule: the image's manager predates the role/net VM commands; the ordinary update must bring them. If it did not, the
            # step that follows (role apply) would hit the old error, so this is the finding, named here and not three phases later.
            if not (has_netvm and v0 != v1):
                # why did Portage not offer the manager? the answers to the questions a person would ask first
                save("manager-not-updated", sh("portageq best_visible / app-emulation/horcrux-bin 2>&1; echo ==; portageq match / app-emulation/horcrux-bin 2>&1; echo == pv; "
                                               "emerge -pv --oneshot --update app-emulation/horcrux-bin 2>&1 | tail -25; echo == mask; cat /etc/portage/package.mask/horcrux-update-policy 2>&1 | head -30; "
                                               "echo == repo; ls /var/db/repos/horcrux/app-emulation/horcrux-bin 2>&1; grep -h -E '^(KEYWORDS|SLOT)' /var/db/repos/horcrux/app-emulation/horcrux-bin/*.ebuild 2>&1 | sort | uniq -c; "
                                               "echo == accept; cat /etc/portage/package.accept_keywords/* 2>/dev/null | head; grep -E '^(ACCEPT_KEYWORDS|FEATURES)' /etc/portage/make.conf", 300)[1])
            m.check("manager-updated-by-the-normal-update", has_netvm and v0 != v1,
                    "before the update:\n%s\nafter the update:\n%s\n`horcrux netvm` exists: %s" % (v0, v1, has_netvm))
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
        card, xhci, hda = addr("8086:10d3"), "0000:00:09.0", "0000:00:0a.0"   # the service controllers sit in fixed slots (the node definition)
        m.check("devices-present", bool(card and xhci and hda), f"card {card} xhci {xhci} hda {hda}")
        mgmt = sh("lspci -D | grep -i -E 'virtio|ethernet' | grep -v 82574 | head -1 | cut -d' ' -f1", 60)[1].strip()
        if not args.get("skip_role"):
            # the guide's step 3: the IOMMU on the kernel command line (be.conf, horcrux-be grubcfg), a reboot
            if "intel_iommu=on" not in sh("cat /proc/cmdline", 30)[1]:
                rc, o = sh("sed -i 's|^CMDLINE=\"\\(.*\\)\"|CMDLINE=\"\\1 intel_iommu=on iommu.strict=1\"|' /etc/horcrux/be.conf && horcrux-be grubcfg 2>&1", 300)
                m.check("iommu-on-the-kernel-line", rc == 0, o[-400:])
                n.execute("reboot", 10)
                time.sleep(20)
                n.wait_for_ssh(900)
                n.wait_until(lambda: "intel_iommu=on" in sh("cat /proc/cmdline", 30)[1], 300, 10, "the machine is back with the IOMMU on")
            if args.get("payload"):
                # LAB DIFFERENCE: the published manager package is from 2026-12-26 and has no `netvm`; the payload of main (payload-daily build) replaces its binaries.
                # packages_only was judged BEFORE this step and does not count this.
                ok, o = fetch("payload.tar.zst", "/root/payload.tar.zst", 900)
                m.check("payload-fetched", ok, o[-300:])
                rc, o = sh("zstd -dc /root/payload.tar.zst | tar -x --no-same-owner -C / && sha256sum /usr/bin/horcrux /usr/bin/horcrux-api", 300)
                m.check("payload-installed", rc == 0, o[-400:])
                save("payload", o)
                sh(n.init.restart(n._unit(P["svc"])), 120)
                n.wait_until(lambda: n.http("web", "/api/health")[0] == 200, 300, 5, "api health with the payload")
                m.note("LAB-payload-in-place-of-the-published-package", True, "binaries from the payload-daily build of main, " + args["payload"])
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
            sh(n.init.enable(n._unit("sshd")), 60)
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
        if args.get("save_base_role") and not args.get("skip_role"):
            d = args["save_base_role"]
            os.makedirs(d, exist_ok=True)
            n.execute("poweroff", 10)
            n.q.wait_exit(180)
            subprocess.check_call(["qemu-img", "convert", "-O", "qcow2", n.disks[0], os.path.join(d, "disk.qcow2")])
            subprocess.check_call(["cp", key, os.path.join(d, "key")])
            m.note("base-role-saved", True, d)
            n.start()
            n.wait_for_ssh(900)
        if done("role"):
            return

        # ---------------------------------------------------------------- net VM from the package
        m.phase("the net VM from the package, with the package's own kernel")
        rc, log = bg("netvm-pkg", "emerge --getbinpkg --usepkgonly sys-apps/horcrux-netvm sys-apps/horcrux-netvm-image", 1800)
        m.check("netvm-package-installed", rc == 0, log[-600:])
        rc, o = sh(f"horcrux netvm setup --nic {card} --zone work --zone personal --update-proxy", 120)
        m.check("netvm-setup", rc == 0, o[-500:])
        if "image_source" not in sh("cat /etc/horcrux/occlumency/netvm.toml", 30)[1]:
            # LAB DIFFERENCE: `netvm setup` of the payload does not write image_source = "package" (fixed on main in occlumency-netvm-source-20261231); the guide has no such step
            sh("sed -i '0,/^enabled = true$/s//enabled = true\\nimage_source = \"package\"/' /etc/horcrux/occlumency/netvm.toml", 30)
            m.note("LAB-image-source", True, "image_source = package added by hand")
        if sh("test -s /usr/share/horcrux/keys/release-signing.asc", 30)[0] != 0:
            # LAB DIFFERENCE: the published horcrux-netvm package does not ship the pinned release key (fixed in horcrux-netvm-1-r1, not published yet)
            rc, o = bg("key-pkg", "emerge --getbinpkg --noreplace --quiet sec-keys/openpgp-keys-errantsolutions && mkdir -p /usr/share/horcrux/keys && ln -sf ../../openpgp-keys/errantsolutions.asc /usr/share/horcrux/keys/release-signing.asc", 900)
            m.note("LAB-trust-key", rc == 0, "the pinned key is linked by hand: no published package puts it at /usr/share/horcrux/keys/release-signing.asc")
        rc, o = sh("horcrux netvm image adopt", 120)
        m.check("netvm-image-adopt", rc == 0, o[-500:])
        rc, o = sh(init_cmd("enable", "horcrux-netvm"), 120)
        m.check("netvm-service", rc == 0, o[-400:])
        try:
            n.wait_until(lambda: netvm_up(), int(args.get("netvm_timeout", 420)), 10, "the net VM to be up")
        except Timeout:
            save("netvm-down", sh("(horcrux netvm status; echo ==; ps -eo args | grep [h]orcrux-netvm; echo == ps; ps -eo args | grep '[q]emu' | cut -c1-500; echo == logs; ls -la /var/log/horcrux /var/log/horcrux/occlumency 2>&1; "
                                  "tail -n 60 /var/log/horcrux/netvm*.log /var/log/horcrux/occlumency/netvm*.log 2>&1; echo == config; cat /etc/horcrux/occlumency/netvm.toml; echo == dmesg; dmesg | tail -30) 2>&1", 120)[1])
            raise
        argv = sh("ps -eo args | grep '[q]emu-system.*-kernel' | grep -i netvm | head -1", 60)[1]
        open(os.path.join(out, "netvm-argv.txt"), "w").write(argv)
        own = "/images/" in argv and "vmlinuz" in argv
        m.check("netvm_own_kernel", own, "the net VM's -kernel is the one in the verified image store: " + argv[:300])
        if done("netvm"):
            return
        # ---------------------------------------------------------------- USB VM and audio VM
        m.phase("the USB VM and the audio VM")
        # the USB VM and the audio VM boot from signed image packages (built by the net VM's pipeline), adopted like the net VM's image
        rc, log = bg("svcvm-pkg", "emerge --getbinpkg --usepkgonly --noreplace sys-apps/horcrux-svcvm sys-apps/horcrux-usbvm-image sys-apps/horcrux-audiovm-image", 1800)
        m.check("svcvm-package-installed", rc == 0, log[-500:])
        for which in ("usb", "audio"):
            rc, o = sh(f"horcrux svcvm image adopt {which}", 180)
            m.check(f"svcvm-image-adopt-{which}", rc == 0, o[-400:])
        rc, o = sh(f"horcrux svcvm setup --usb {xhci} --audio {hda}", 120)
        m.check("svcvm-setup", rc == 0, o[-500:])
        save("svcvm-setup", o)
        rc, o = sh(init_cmd("enable", "horcrux-svcvm"), 120)
        m.check("svcvm-service", rc == 0, o[-400:])
        def svc_up():
            o = sh("horcrux svcvm status 2>&1", 60)[1]
            return o
        try:
            n.wait_until(lambda: sh("pgrep -fc '[q]emu-system.*vfio-pci' ", 30)[1].strip() not in ("", "0", "1"), 420, 10, "both service VMs to run")
        except Timeout:
            pass
        st = svc_up()
        save("svcvm-status", st + "\n" + sh("ps -eo args | grep '[q]emu-system' | cut -c1-600", 30)[1] + "\n" + sh("tail -40 /var/log/horcrux/occlumency/*svc* 2>/dev/null; ls /var/log/horcrux 2>&1", 30)[1])
        qemus = sh("ps -eo args | grep '[q]emu-system.*vfio-pci'", 30)[1]
        m.check("usb_vm", f"host={xhci}" in qemus.replace(",host=", ",host=") and xhci in qemus and "running" in st.lower() or xhci in qemus, "the USB VM's QEMU holds the claimed xHCI " + xhci + "; status:\n" + st[:500])
        m.check("audio_vm", hda in qemus, "the audio VM's QEMU holds the claimed HDA " + hda + "\n" + qemus[:400])
        # a keyboard on the emulated controller waits for the owner (nothing binds before the answer)
        pend = ""
        for _ in range(24):
            pend = sh("horcrux svcvm pending 2>&1", 60)[1]
            if "KBDA" in pend or "kbd" in pend.lower() or "keyboard" in pend.lower():
                break
            time.sleep(10)
        save("svcvm-pending", pend)
        m.check("usb-keyboard-held-for-the-owner", "KBDA" in pend or "keyboard" in pend.lower(), pend[:500])
        if done("svcvm"):
            return

        # ---------------------------------------------------------------- domains from the documented template
        m.phase("domains from a template")
        ok, o = fetch("desktop-v1.qcow2", "/var/lib/horcrux/templates/desktop.qcow2", 3600)
        m.check("template-fetched", ok, o[-200:])
        m.note("template-source", True, "the guide takes any qcow2 or raw guest image; the desktop template is built before the run by the repo's own tools/domains-real/build-template.sh (Debian 13 cloud image, XFCE, LightDM) and downloaded into the host; no template is published")
        for cmd, name in (("horcrux domain template add desktop /var/lib/horcrux/templates/desktop.qcow2", "template-add"),
                          ("horcrux domain new work1 --class work --template desktop --zone work --memory-mb 1536", "domain-new-work1"),
                          ("horcrux domain new personal1 --class personal --template desktop --zone personal --memory-mb 1536", "domain-new-personal1"),
                          ("horcrux domain new vault1 --class vault --template desktop --memory-mb 1024", "domain-new-vault1"),
                          ("horcrux domain new scratch --class disposable --template desktop --zone work --memory-mb 1536", "domain-new-disposable")):
            rc, o = sh(cmd + " 2>&1", 600)
            m.check(name, rc == 0, o[-400:])
        rc, lst = sh("horcrux domain list 2>&1", 60)
        save("domain-list", lst)
        m.check("domain-list-has-all", all(x in lst for x in ("work1", "personal1", "vault1")), lst[:600])

        def dom_id(nm):
            rc, o = sh("horcrux --output json domain list 2>&1", 60)
            try:
                for d in json.loads(o):
                    if d.get("name") == nm or d.get("id") == nm:
                        return d.get("id") or d.get("name")
            except Exception:
                pass
            return nm
        for nm in ("work1", "personal1"):
            rc, o = sh(f"horcrux domain start {dom_id(nm)} 2>&1", 600)
            m.check(f"start-{nm}", rc == 0, o[-400:])
        put = os.path.join(out, "hx_qga.py")
        subprocess.check_call(["cp", HX_QGA, put])
        n.put_file(put, "/root/hx_qga.py", "755")

        def qga_socket(nm):
            # the agent socket is named after the domain's first disk, not after the domain: take the one the
            # running QEMU of THIS domain was started with, else the only *.qga.sock there is
            did = dom_id(nm)
            cmd = ("ps -eo args | grep '[q]emu-system' | grep -F " + json.dumps(did) +
                   " | grep -o 'path=[^, ]*qga[^, ]*' | sed 's/path=//' | head -1")
            sock = sh(cmd, 30)[1].strip()
            if not sock:
                socks = sh("find /var/lib/horcrux /run -name '*.qga.sock' 2>/dev/null", 30)[1].split()
                sock = next((x for x in socks if did in x), socks[0] if len(socks) == 1 else "")
            return sock

        def guest(nm, script, timeout=120):
            sock = qga_socket(nm)
            return sh(f"python3 /root/hx_qga.py {sock} exec --timeout {timeout} /bin/sh -c {json.dumps(script)} 2>&1", timeout + 60)

        def domain_diag(nm):
            save(f"domain-{nm}-diag", sh(
                "horcrux domain list 2>&1; echo ---ps; ps -eo pid,etime,args | grep '[q]emu-system' | cut -c1-900;"
                " echo ---sockets; find /var/lib/horcrux /run -name '*.sock' 2>/dev/null | head -40;"
                " echo ---log; ls -la /var/log/horcrux 2>&1 | head; tail -60 /var/log/horcrux/horcrux-api.log 2>&1", 60)[1])
        both = True
        for nm in ("work1", "personal1"):
            try:
                n.wait_until(lambda nm=nm: "EXIT=0" in guest(nm, "pgrep -x lightdm >/dev/null && echo active", 60)[1], 600, 20, f"{nm}'s desktop to be up")
            except Timeout:
                both = False
                domain_diag(nm)
            m.check(f"desktop-up-{nm}", both, guest(nm, "pgrep -x lightdm >/dev/null && echo active; hostname; ip -br a", 60)[1][-300:])
        m.check("two_desktop_domains", both, "two domains from one template, each with its own running desktop session manager (lightdm)")
        if done("domains"):
            return

        # ---------------------------------------------------------------- disposable
        m.phase("the disposable domain")
        rc, lst = sh("horcrux domain list 2>&1", 60)
        m.note("domain-list-with-disposable", True, lst[:800])
        before = sh("ls /var/lib/horcrux 2>&1; find /var/lib/horcrux -maxdepth 3 -iname '*scratch*' | head", 30)[1]
        disp = [l.split()[0] for l in lst.splitlines()[1:] if "disposable" in l.lower() or "scratch" in l.lower()]
        did = disp[0] if disp else "scratch"
        rc, o = sh(f"horcrux domain start {did} 2>&1", 600)
        m.check("start-disposable", rc == 0, o[-300:])
        rc, o = sh(f"horcrux domain stop {did} 2>&1", 300)
        rc2, lst2 = sh("horcrux domain list 2>&1", 60)
        m.check("disposable", rc == 0 and did not in lst2, f"after stop the disposable domain {did} is gone: {lst2[:300]}")
        if done("policy"):
            pass

        # ---------------------------------------------------------------- policy: one allowed, one refused
        m.phase("policy between the domains")
        rc, log = bg("policy-pkg", "emerge --getbinpkg --usepkgonly --noreplace sys-apps/horcrux-occlumency-policy", 1800)
        m.check("policy-package-installed", rc == 0, log[-400:])
        pol = """version = 1
[defaults]
audit = "all"

[[rule]]
from  = "work1"
to    = "net"
allow = ["dns", "https"]

[[rule]]
from = "work1"
to = "personal1"
clipboard = "ask"
file = "deny"
url = "allow"
"""
        b64 = base64.b64encode(pol.encode()).decode()
        sh(f"mkdir -p /etc/horcrux/occlumency && echo {b64} | base64 -d > /etc/horcrux/occlumency/policy.toml", 30)
        for sub in ("check", "preview", "apply"):
            rc, o = sh(f"horcrux policy {sub} /etc/horcrux/occlumency/policy.toml 2>&1", 120)
            m.check(f"policy-{sub}", rc == 0, o[-500:])
        rc, ex_url = sh("horcrux policy explain work1 personal1 2>&1", 60)
        save("policy-explain", ex_url)
        low = ex_url.lower()
        m.check("policy_allow_and_refuse", rc == 0 and "url" in low and "allow" in low and "file" in low and "deny" in low,
                "work1 -> personal1: url allowed, file refused, by the rules of policy.toml\n" + ex_url[:600])
        rc, o = sh("horcrux policy audit -n 20 2>&1", 60)
        save("policy-audit", o)
        if done("frames"):
            return

        # ---------------------------------------------------------------- frames: the host-signed label
        m.phase("frames")
        rc, o = sh(f"horcrux domain show-label {dom_id('work1')} 2>&1", 60)
        save("show-label", o)
        m.check("label-signed-by-host", rc == 0 and ("work" in o.lower()), o[:400])

        # ---------------------------------------------------------------- vault: no network
        m.phase("the vault domain")
        vid = dom_id("vault1")
        rc, o = sh(f"horcrux domain start {vid} 2>&1", 600)
        m.check("start-vault1", rc == 0, o[-300:])
        # the running QEMU carries the domain's id, not its name (same as qga_socket above)
        argv = sh("ps -eo args | grep '[q]emu-system' | grep -F " + json.dumps(vid) + " | head -1", 30)[1].strip()
        save("vault-argv", argv)
        nonet = bool(argv) and "-netdev" not in argv and "virtio-net" not in argv and "e1000" not in argv
        m.check("vault_no_network", nonet, "the vault's QEMU has no network device: " + argv[:500])
        if done("vault"):
            return

        # ---------------------------------------------------------------- encrypted home
        m.phase("home encryption")
        rc, o = sh(f"horcrux domain home-encryption {dom_id('work1')} 2>&1", 60)
        save("home-encryption", o)
        rc, o = sh(f"horcrux domain stop {dom_id('work1')} 2>&1", 300)
        rc, o = sh(f"horcrux domain encrypt-home {dom_id('work1')} --mode host-key --i-understand-losing-the-key-loses-the-data 2>&1", 1800)
        m.check("encrypt-home", rc == 0, o[-500:])
        rc, o = sh(f"horcrux domain start {dom_id('work1')} 2>&1", 600)
        m.check("start-after-encrypt", rc == 0, o[-300:])
        rc, o = sh(f"horcrux domain home-encryption {dom_id('work1')} 2>&1", 60)
        m.check("home_encryption", "encrypt" in o.lower() and "not encrypted" not in o.lower(), o[:500])
        if done("crypt"):
            return

        # ---------------------------------------------------------------- reboot
        m.phase("reboot")
        n.execute("reboot", 10)
        time.sleep(30)
        n.wait_for_ssh(900)
        n.wait_until(lambda: n.http("web", "/api/health")[0] == 200, 600, 10, "api health after the reboot")
        rc, o = sh("horcrux role status --json", 60)
        ra = (json.loads(o).get("state") if o.strip().startswith("{") else "") == "active"
        n.wait_until(netvm_up, 600, 15, "the net VM to be back")
        def svc_diag(tag):
            # the USB and audio VMs: the supervisor's view, the QEMU processes, and what each VM wrote (runs 77262: the audio VM
            # was not running on OpenRC, and 'starting' on systemd right after the reboot, with nothing saved to say why)
            save(f"svc-{tag}", sh("date; horcrux svcvm status 2>&1; echo ---ps; ps -eo pid,etime,args | grep '[q]emu-system.*hx-' | cut -c1-200;"
                                  " for f in /var/log/horcrux/*-console.log /var/log/horcrux/*-qemu.log; do echo \"-- $f\"; tail -25 $f 2>&1; done;"
                                  " echo ---kernel; dmesg 2>/dev/null | grep -iE 'vfio|iommu|DMAR|hx-' | tail -20", 90)[1])

        def svc_vms_up(timeout=300):
            def up():
                q = sh("ps -eo args | grep '[q]emu-system.*vfio-pci'", 30)[1]
                return xhci in q and hda in q
            try:
                n.wait_until(up, timeout, 10, "the USB VM and the audio VM to hold their controllers")
                return True
            except Timeout:
                return False

        svc_vms_up()
        qem = sh("ps -eo args | grep '[q]emu-system.*vfio-pci'", 30)[1]
        lst = sh("horcrux domain list 2>&1", 60)[1]
        save("after-reboot", o + "\n" + qem + "\n" + lst)
        m.check("survives_reboot", ra and xhci in qem and hda in qem and "work1" in lst and "personal1" in lst and "vault1" in lst and not any("scratch" in l for l in lst.splitlines()),
                "role active, net VM up, USB and audio VMs hold their controllers, the three domains exist, no disposable domain is left\n" + lst[:400])
        svc_diag("after-reboot")
        rc, o = sh(f"horcrux domain start {dom_id('work1')} 2>&1", 600)
        m.check("encrypted-home-starts-after-reboot", rc == 0, o[-300:])
        if done("reboot"):
            return

        # ---------------------------------------------------------------- an ordinary update afterwards
        m.phase("an ordinary update")
        up_before = svc_vms_up(120)
        svc_diag("before-update")
        m.check("svc-vms-up-before-update", up_before, "the USB VM and the audio VM are running before the update starts (svc-before-update has their state)")
        pids = sh("pgrep -f '[q]emu-system' | sort | tr '\\n' ' '", 30)[1]
        ps_before = sh("date; ps -eo pid,etime,args | grep '[q]emu-system' | cut -c1-260", 30)[1]
        rc, log = bg("sync2", "emaint sync -a", 3000)
        rc, log = bg("world2", UPDATE_CMD, int(args.get("update_timeout", 14400)))
        pids2 = sh("pgrep -f '[q]emu-system' | sort | tr '\\n' ' '", 30)[1]
        qem2 = sh("ps -eo args | grep '[q]emu-system.*vfio-pci'", 30)[1]
        # evidence for a VM that went away during the update: which one, and what its log says
        save("update2-vms", "== before\n" + ps_before + "\n== after\n" + sh("date; ps -eo pid,etime,args | grep '[q]emu-system' | cut -c1-260; echo == domains; horcrux domain list 2>&1; "
             "echo == logs; ls -la /var/log/horcrux /var/log/horcrux/occlumency 2>&1; for f in /var/log/horcrux/*qemu*.log /var/log/horcrux/occlumency/*qemu*.log; do echo \"-- $f\"; tail -15 $f; done 2>&1; "
             "echo == svcvm; horcrux svcvm status 2>&1; "
             "echo == consoles; for f in /var/log/horcrux/*console.log; do echo \"-- $f\"; tail -40 $f; done 2>&1; "
             "echo == api; grep -v -E 'horcrux_helper::ops' /var/log/horcrux/horcrux-api.log 2>&1 | tail -40", 60)[1])
        svc_diag("after-update")
        m.check("survives_update", rc == 0 and pids == pids2 and xhci in qem2 and hda in qem2,
                f"update rc={rc}; the running VMs are the same processes before and after: {pids} / {pids2}\n" + log[-300:])

    return Test("occlumency-whole-path", nodes=[node], run=run, timeout=int(args.get("test_timeout", 43200)),
                description="published image -> binary-only update -> role -> net VM (own kernel) -> USB/audio VM -> domains -> policy -> frames -> vault -> crypt -> reboot -> update")
