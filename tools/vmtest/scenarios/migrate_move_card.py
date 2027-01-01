"""The network card moves to the network VM, with a way back: ONE case per run, on a REAL installed Horcrux (a disk made by migrate_cluster.py mode=base).

    python3 -m vmtest run scenarios/migrate_move_card.py --arg case=good|netvm_down|wrong_vlan|no_dhcp|powercut|unconfirmed|reboot_kept|bootoff
        --arg base=BASE.qcow2 --arg key=BASE.key --arg art=DIR [--arg init=openrc|systemd] --out DIR

Three machines: `hx` = the installed Horcrux (a user-mode NIC for the test's own control channel, and the CARD: an emulated e1000e on the LAN, under an
emulated Intel IOMMU, so the real vfio-pci claim and the real net VM start run), `lan` = Alpine on the same LAN: DHCP + DNS + gateway (dnsmasq,
untagged and VLAN 20) and THE OWNER: once a second it logs in to the machine over the LAN with ssh (`probe.log`: time, 1 = got in, 0 = did not).
The number that matters is the time during which the owner could NOT get in: from the last probe that worked before the first one that failed,
to the first one that worked again (0 = never lost). The test is judged on the probe log, not on what the tool says about itself.

Cases (each one real, nothing mocked except the card and the LAN):
  good         `horcrux migrate start --move-card`: rehearsal ok, card moves, owner confirms THROUGH the network VM (ssh to the same address)
  netvm_down   the network VM image is broken: the card goes back by itself
  wrong_vlan   the owner names VLAN 30 but the LAN carries 20: the rehearsal says no, nothing moves
  no_dhcp      the rehearsal works, then the LAN's DHCP dies before the network VM asks: the new path does not work, the card goes back
  powercut     QEMU is killed (SIGKILL) while the card is moved: after the boot the card is back without anybody touching the machine
  unconfirmed  everything works but the owner never confirms: the card goes back at the deadline
  reboot_kept  good + a reboot after the owner confirmed: the move is still there, the owner still gets in (through the network VM)
Not covered: real hardware DMA isolation, a real card's reset behaviour (an emulated e1000e resets cleanly), real switches.
"""
import http.server
import json
import os
import re
import socketserver
import sys
import threading
import time

sys.path.insert(0, os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))
from vmtest import CommandFailed, Disk, Network, Nic, NodeSpec, Test, Timeout, cache  # noqa: E402

ALPINE = ("https://dl-cdn.alpinelinux.org/alpine/v3.24/releases/x86_64/alpine-virt-3.24.4-x86_64.iso",
          "157d353f8e54252cad2d9812a0d56bb7fa2231fc154a110e1d180d7480ef8b4f")
CARD_MAC = "52:54:00:50:00:09"
LAN_MAC = "52:54:00:50:00:01"
CARD_IP = "10.50.0.50"
HTTP_PORT = 18101
HERE = os.path.dirname(os.path.abspath(__file__))
FILES = os.path.join(HERE, "..", "..", "..", "gentoo", "sys-apps", "horcrux-occlumency", "files")
NETVM_DIR = "/var/lib/horcrux/occlumency/netvm"
CONFIRM = 120          # seconds the owner has in the cases that confirm
SHORT = 60             # the shortest deadline the tool accepts (unconfirmed)

PROBE = r"""#!/bin/sh
# the owner: once a second, can I log in to the machine over the LAN?
while :; do
	t=$(cut -d' ' -f1 /proc/uptime)
	if ssh -i /tmp/k -o BatchMode=yes -o StrictHostKeyChecking=no -o UserKnownHostsFile=/dev/null -o ConnectTimeout=2 -o ServerAliveInterval=2 -o LogLevel=ERROR root@%(ip)s true >/dev/null 2>&1; then echo "$t 1"; else echo "$t 0"; fi
	sleep 0.5
done >> /tmp/probe.log
"""

DNSMASQ = """interface=eth1
interface=eth1.20
bind-interfaces
no-resolv
dhcp-range=set:plain,10.50.0.100,10.50.0.120,12h
dhcp-range=set:v20,10.50.20.100,10.50.20.120,12h
dhcp-host=%(mac)s,%(ip)s
address=/gentoo.org/10.50.0.9
log-dhcp
"""


def outage(log, t0):
    """seconds without access after t0 from a probe log of '<uptime> <0|1>' lines; None when the owner is still locked out at the end."""
    rows = [(float(a), b == "1") for a, b in (l.split() for l in log.splitlines() if len(l.split()) == 2)]
    rows = [r for r in rows if r[0] >= t0]
    if not rows:
        return None
    bad = [i for i, r in enumerate(rows) if not r[1]]
    if not bad:
        return 0.0
    if not rows[-1][1]:
        return None
    first, last = bad[0], bad[-1]
    start = rows[first - 1][0] if first > 0 else rows[first][0]
    return round(rows[last + 1][0] - start, 1)


def define_base(args):
    """mode=base: STAGE A of the prepared images (vmtest/imgstore.py): one Horcrux installed from an ISO (unattended, ZFS, UEFI), first boot finished,
    powered off; its disk and its ssh key are the base of the cases. Written once per image + recipe by `python3 -m vmtest.imgstore ensure`
    (the daily run writes it again from the published image); the cases take an overlay of it."""
    from vmtest.recipes import build_stage_a, make_answers
    answers, key = make_answers("horcrux", fs="zfs", disks=["/dev/vda"], hostname="hxa.test.lan")
    node = NodeSpec(name="hxa", mem=int(args.get("mem", 4096)), cpus=3, iso=args["iso"], iso_media="usb", firmware="uefi", disks=[Disk("40G")], extra_drives=[(answers, "usb")],
                    nics=[Nic("user", forwards={"ssh": 22, "web": 8006})], ssh_key=key, console="none", boot_timeout=600, cpu="host")

    def run_base(m):
        build_stage_a(m, m["hxa"], args["out_base"], args["out_key"], key)   # vmtest: install-ok (builds stage A, run through imgstore)
    return Test("migrate-move-card-base", nodes=[node], run=run_base, timeout=7200, description="stage A: one Horcrux installed from an ISO and first-booted: its disk and key are the base of the move-card cases")


def define(args):
    if args.get("mode") == "base":
        return define_base(args)
    case = args["case"]
    base, key, art = args["base"], args["key"], args["art"]
    iso = args.get("alpine") or cache.fetch(*ALPINE)
    # 4608 MB: the product's own check wants >= 4096 MiB of RAM on the host (service VMs; preflight host.ram) and a 4096 MB guest reports less;
    # the case "good" measured 2087 MB really used of 4389. A CI job container is capped at 7168 MB and vmtest wants guests + 512 MB below it
    # (4608 + 768 for the LAN node + 512 = 5888). Never weaken either check to make a bigger guest fit.
    hx = NodeSpec(name="hx", mem=int(args.get("mem", 4608)), cpus=4, firmware="uefi", cpu="host", disks=[Disk(path=base)],
                  nics=[Nic("user", forwards={"ssh": 22}), Nic("lan", mac=CARD_MAC, model="e1000e")],
                  ssh_key=key, console="none", boot_timeout=900,
                  extra_args=["-machine", "kernel-irqchip=split", "-device", "intel-iommu,intremap=on,caching-mode=on"])
    lan = NodeSpec(name="lan", mem=768, cpus=1, iso=iso, disks=[Disk("1G")], nics=[Nic("user", forwards={}), Nic("lan", mac=LAN_MAC)], boot_timeout=300)

    def run(m):
        H, L = m.hx, m.lan
        out = m.out
        socketserver.ThreadingTCPServer.allow_reuse_address = True   # one process per case, one after the other on the same port: the last one's socket is still in TIME_WAIT
        srv = socketserver.ThreadingTCPServer(("0.0.0.0", HTTP_PORT), lambda *a, **k: http.server.SimpleHTTPRequestHandler(*a, directory=art, **k))
        srv.daemon_threads = True
        threading.Thread(target=srv.serve_forever, daemon=True).start()
        url = f"http://10.0.2.2:{HTTP_PORT}"
        ctx = {}

        def hx_log(name):
            try:
                H.get_file(name, os.path.join(out, "hx-" + os.path.basename(name)))
            except Exception:
                pass

        def diag():
            """what the machine knows, collected when a case fails (the harness's own artifacts do not include these)"""
            txt = ""
            if not (H.ssh_ok or H.shell_ready):
                # no channel to the machine: every ask below would wait for a serial shell for boot_timeout (900 s) and 6 times over = 108 min per case (run 73159)
                open(os.path.join(out, "hx-diag.txt"), "w").write("no diagnostics: the machine was never reachable (no ssh, no serial shell); see the serial log of this case\n")
                return
            t_diag = time.time()
            for _ in range(6):     # the machine may be busy (a nested net VM boots on it): ask again, do not give up on the first banner timeout
              if time.time() - t_diag > 600:
                  break            # the diagnostics never take more than about 10 minutes in all
              try:
                txt = H.execute(H.init.is_active(H._unit("horcrux-handover")) + "; echo handover-active-rc=$?; date +%s; cat /proc/uptime; horcrux-handover due; echo due-rc=$?; ps -eo pid,ppid,stat,wchan:20,args | grep -E '[h]orcrux-handover| D ' ; ps -eo pid,pcpu,etime,args --sort=-pcpu | head -8; for f in /var/lib/horcrux/migrate/handover.json /var/lib/horcrux/migrate/handover.log /var/lib/horcrux/migrate/handover.out /var/lib/horcrux/migrate/handover.cmds /var/log/mm.log "
                                "/var/log/horcrux/netvm-console.log /var/log/horcrux/netvmd.log /etc/horcrux/occlumency/netvm.toml; do echo \"=== $f\"; tail -40 $f 2>&1; done; "
                                "ls -la /var/log/horcrux /run/horcrux/occlumency; for f in /var/log/horcrux/*netvm* /var/log/horcrux/*qemu*; do echo \"=== $f\"; tail -30 $f; done; horcrux netvm status 2>&1; ip -br a; ip route; " + H.init.status_all() + " | head -30; dmesg | tail -30; "
                                "readlink /sys/bus/pci/devices/" + ctx.get("card", "x") + "/driver; ls /run/horcrux/occlumency; "
                                "echo == setpriv; command -v setpriv; ls -l $(command -v setpriv); setpriv --version 2>&1; for u in 65534 61000; do setpriv --reuid=$u --regid=$u --clear-groups -- sh -c 'echo as-$u-ok' 2>&1; echo setpriv-$u-rc=$?; done; ls -ld /usr/bin /bin /bin/sh /var/lib/horcrux /var/lib/horcrux/vms 2>&1; ls -ld /var/lib/horcrux/vms/.isolation 2>&1", 240)[1]
                break
              except Exception as e:
                txt = f"diag failed: {e}"
                time.sleep(20)
            open(os.path.join(out, "hx-diag.txt"), "w").write(txt)
            try:
                open(os.path.join(out, "lan-probe.log"), "w").write(L.execute("cat /tmp/probe.log; tail -30 /tmp/dnsmasq.out", 60)[1])
            except Exception as e:
                open(os.path.join(out, "lan-probe.log"), "w").write(f"failed: {e}")

        try:
            scenario(m, H, L, out, url, ctx, hx_log)
        except BaseException:
            diag()
            raise

    def scenario(m, H, L, out, url, ctx, hx_log):
        S = "ssh -i /tmp/k -o BatchMode=yes -o StrictHostKeyChecking=no -o UserKnownHostsFile=/dev/null -o ConnectTimeout=3 -o LogLevel=ERROR"
        # ------------------------------------------------------------------ the LAN and the owner
        m.phase("the LAN (DHCP, DNS, gateway) and the owner")
        m.start_all()
        L.wait_for_shell()
        L.succeed("ip link set eth0 up && (udhcpc -q -n -i eth0 -t 10 >/dev/null 2>&1 || true); echo https://dl-cdn.alpinelinux.org/alpine/v3.24/main > /etc/apk/repositories", timeout=120)
        L.wait_until_succeeds("apk add -q dnsmasq openssh-client", 240, 10)
        L.succeed("ip link set eth1 up; ip addr add 10.50.0.1/24 dev eth1; ip link add link eth1 name eth1.20 type vlan id 20; ip link set eth1.20 up; ip addr add 10.50.20.1/24 dev eth1.20")
        L.put_file(key, "/tmp/k", "600")
        L.succeed("cat > /etc/dnsmasq.conf <<'EOF'\n" + DNSMASQ % {"mac": CARD_MAC, "ip": CARD_IP} + "EOF\nsetsid dnsmasq -C /etc/dnsmasq.conf --pid-file=/run/dnsmasq.pid </dev/null >/tmp/dnsmasq.out 2>&1 &")
        L.succeed("cat > /tmp/probe.sh <<'EOF'\n" + PROBE % {"ip": CARD_IP} + "EOF\nchmod 755 /tmp/probe.sh")

        # ------------------------------------------------------------------ the installed machine
        def patient(node):
            """ssh answers 255 while the machine is busy (a nested net VM boots on it) or restarts sshd: ask again, never fail on that alone"""
            orig = node.execute

            def ex(cmd, timeout=60, via="auto"):
                for _ in range(8):
                    r = orig(cmd, timeout, via)
                    if r[0] != 255:
                        return r
                    time.sleep(10)
                return r
            node.execute = ex
        patient(H)
        m.phase("the installed Horcrux: tools, network VM image, the card on the LAN")
        H.wait_for_ssh(900)
        # the IOMMU must be on already (the migration's check says so, a reboot is the owner's): same as the owner who has it on the kernel line
        if "intel_iommu=on" not in H.succeed("cat /proc/cmdline"):
            H.succeed("sed -i 's|^CMDLINE=\"\\(.*\\)\"|CMDLINE=\"\\1 intel_iommu=on iommu=force iommu.strict=1\"|' /etc/horcrux/be.conf && horcrux-be grubcfg")
            H.execute("reboot", 10)
            time.sleep(20)
            H.wait_until(lambda: "intel_iommu=on" in H.execute("cat /proc/cmdline")[1], 900, 10, "the machine is back with the IOMMU on")
        m.check("iommu-on", H.execute("ls /sys/kernel/iommu_groups | wc -l")[1].strip() != "0", H.succeed("cat /proc/cmdline"))
        init = "openrc" if H.execute("test -x /sbin/openrc-run")[0] == 0 else "systemd"
        m.check("init-system", init == args.get("init", init), init)
        for f, dst, mode in [("horcrux", "/usr/bin/horcrux", "755"), ("guest.bzImage", f"{NETVM_DIR}/vmlinuz", "644"), ("initrd-netvm.gz", f"{NETVM_DIR}/initrd.img", "644")]:
            H.succeed(f"mkdir -p $(dirname {dst}) && curl -sf --retry 3 {url}/{f} -o {dst}.new && chmod {mode} {dst}.new && mv {dst}.new {dst}", timeout=600)
        # `horcrux netvm setup` (run by horcrux-handover) now writes image_source = "package": the lab has no signed image package, it stages the kernel and the
        # initramfs it built (files). /usr/bin/horcrux is a thin wrapper that puts that one line right after a setup and passes everything else through.
        H.succeed("mv /usr/bin/horcrux /usr/bin/horcrux.real && printf '%s\\n' '#!/bin/sh' '/usr/bin/horcrux.real \"$@\"; rc=$?' "
                  "'if [ \"$1 $2\" = \"netvm setup\" ] && [ -f /etc/horcrux/occlumency/netvm.toml ]; then sed -i \"s/^image_source = .*/image_source = \\\"files\\\"/\" /etc/horcrux/occlumency/netvm.toml; fi' "
                  "'exit $rc' > /usr/bin/horcrux && chmod 755 /usr/bin/horcrux && horcrux --version")
        # the installed image has no setpriv (util-linux without USE=caps; the ebuild now asks for it): the net VM's unprivileged start needs it
        H.succeed(f"command -v setpriv >/dev/null || {{ curl -sf {url}/setpriv -o /usr/bin/setpriv && chmod 755 /usr/bin/setpriv; [ -e /usr/lib64/libcap-ng.so.0 ] || curl -sf {url}/libcap-ng.so.0 -o /usr/lib64/libcap-ng.so.0; }}; setpriv --version")
        # the net VM's start checks the pinned release key; the published horcrux-netvm package does not ship it yet (horcrux-netvm-1-r1 does): stand-in
        H.succeed(f"test -s /usr/share/horcrux/keys/release-signing.asc || {{ mkdir -p /usr/share/horcrux/keys && curl -sf {url}/release-signing.asc -o /usr/share/horcrux/keys/release-signing.asc; }}; test -s /usr/share/horcrux/keys/release-signing.asc")
        lib = "/usr/libexec/horcrux-occlumency"
        H.succeed(f"mkdir -p {lib}")
        for f in ("horcrux-handover", "horcrux-handover-test", "vfio-claim"):
            H.succeed(f"curl -sf {url}/{f} -o {lib}/{f}.new && chmod 755 {lib}/{f}.new && mv {lib}/{f}.new {lib}/{f}")
        H.succeed(f"ln -sf {lib}/horcrux-handover /usr/sbin/horcrux-handover; curl -sf {url}/horcrux-occlumency-boot -o {lib}/boot && chmod 755 {lib}/boot")
        if init == "openrc":
            for f, dst in (("horcrux-handover.initd", "horcrux-handover"), ("horcrux-netvm.initd", "horcrux-netvm"), ("horcrux-occlumency.initd", "horcrux-occlumency")):
                H.succeed(f"curl -sf {url}/{f} -o /etc/init.d/{dst} && chmod 755 /etc/init.d/{dst}")
        else:
            for f in ("horcrux-handover.service", "horcrux-handover-revert.service", "horcrux-netvm.service", "horcrux-occlumency.service"):
                H.succeed(f"curl -sf {url}/{f} -o /etc/systemd/system/{f}")
            H.reload_units()
        card = H.succeed(f"for d in /sys/bus/pci/devices/*; do for n in $d/net/*; do [ \"$(cat $n/address 2>/dev/null)\" = {CARD_MAC} ] && basename $d; done; done; true").strip()
        ctx["card"] = card
        m.check("card-found", re.match(r"^[0-9a-f:.]{12}$", card), card)
        iface = H.succeed(f"ls /sys/bus/pci/devices/{card}/net").strip()
        card_net(H, init, iface)
        L.wait_until_succeeds(f"ping -c1 -W1 {CARD_IP}", 180)
        m.check("host-on-the-lan-before", True, f"{CARD_IP} on {iface} ({card})")

        # ------------------------------------------------------------------ the owner starts logging in
        L.succeed("rm -f /tmp/probe.log; (setsid sh /tmp/probe.sh </dev/null >/dev/null 2>&1 &)")
        L.wait_until_succeeds("tail -3 /tmp/probe.log | grep -q ' 1$'", 60)

        def up():
            return float(L.succeed("cut -d' ' -f1 /proc/uptime").strip())

        t0 = up()
        vlan = ""
        confirm_s = CONFIRM
        if case == "netvm_down":
            H.succeed(f"echo not-a-ramdisk > {NETVM_DIR}/initrd.img")
        if case == "wrong_vlan":
            vlan = " --vlan 30"
        if case == "unconfirmed":
            confirm_s = SHORT

        def state():
            return H.execute("horcrux-handover status 2>&1")[1].strip()

        def driver():
            return H.execute(f"basename $(readlink /sys/bus/pci/devices/{card}/driver)")[1].strip()

        def start_migrate():
            H.succeed(f"rm -f /var/log/mm.rc; (setsid sh -c 'horcrux role migrate start --move-card {card} --confirm-within {confirm_s}{vlan} > /var/log/mm.log 2>&1; echo $? > /var/log/mm.rc' </dev/null >/dev/null 2>&1 &)")

        owner_polls = os.path.join(out, "owner-polls.log")

        def owner(cmd, cap=12):
            # THROUGH the LAN, as the owner: at the host's own address, which since the move is the network VM's.
            # Every attempt has a hard cap, like a person who gives up on an ssh that hangs and tries again: run 69566 (and 69439-style flakes, 1 in 2):
            # the first poll opened its connection in the second the card left the host; its segments went into a path that no longer knew the
            # connection and TCP backed off (retransmits at 15, 30, then 121 s: pcap of the lab run), ConnectTimeout does not cover that, and the one
            # serial shell of the LAN node sat in that ssh while every later poll queued behind it: the owner "saw" pending only when the window
            # was over, and the test then waited 500 s for a state that had reverted long ago. A fresh connection works at once.
            t = time.time()
            rc, o = L.execute(f"timeout -s KILL {cap} {S} -o ServerAliveInterval=2 -o ServerAliveCountMax=2 root@{CARD_IP} '{cmd}'", cap + 25)
            o = o.strip()
            # every answer is kept (the red said "(last: False)" and nothing about what the owner had been told for 500 s)
            with open(owner_polls, "a") as f:
                f.write(f"{time.strftime('%H:%M:%S')} took={time.time() - t:.1f}s rc={rc} {cmd!r} -> {o[:300]!r}\n")
            return o

        def polls_tail(n=8):
            try:
                return "".join(open(owner_polls).readlines()[-n:])
            except OSError:
                return ""

        def owner_confirms():
            def pending():
                o = owner("horcrux-handover status")
                if o.startswith(("reverted", "refused")):
                    # the move is over: nothing more to wait for (500 s were spent here when it was only `startswith("pending")`)
                    raise CommandFailed(f"owner: the move ended before the owner could confirm: {o!r}\n{polls_tail()}")
                return o.startswith("pending")
            try:
                H.wait_until(pending, CONFIRM + 240, 2, "owner sees pending through the new path")
            except Timeout as e:
                raise Timeout(f"{e}\n{polls_tail()}") from None
            st = ""
            for _ in range(6):
                owner("horcrux-handover confirm")
                st = owner("horcrux-handover status")
                if st.endswith("confirmed"):
                    break
                time.sleep(1)
            return st

        m.phase(f"case {case}")
        if case == "diagcheck":      # only the failure diagnostics are wanted (hx-diag.txt): proves them on this init system
            raise RuntimeError("diagcheck: collected the diagnostics on purpose")
        if case in ("good", "reboot_kept", "bootoff"):
            start_migrate()
            conf = owner_confirms()
            m.check("confirmed-through-the-network-vm", conf.endswith("confirmed"), conf)
            H.wait_until_succeeds("test -s /var/log/mm.rc", 180)
            m.check("migrate-start-exit-0", H.succeed("cat /var/log/mm.rc").strip() == "0", H.execute("tail -20 /var/log/mm.log")[1])
            m.check("card-is-the-network-vms", driver() == "vfio-pci", driver())
            m.check("netvm-up", "up" in H.succeed("horcrux netvm status").lower(), H.execute("horcrux netvm status")[1])
            if case == "reboot_kept":
                tr = up()
                H.execute("reboot", 10)
                time.sleep(5)
                H.wait_until(lambda: owner("horcrux-handover status") == "confirmed", 900, 5, "owner back in after the reboot")
                m.check("reboot-keeps-the-move", True, "the owner got in again through the network VM; state confirmed")
                t0 = tr
            if case == "bootoff":
                # the owner, locked out of the network VM, picks the boot menu entry "handover off" (one-shot, as GRUB's next_entry does)
                H.succeed(f"curl -sf {url}/be.py -o /tmp/be.new && be=$(find /usr/lib/horcrux-be /usr/lib/python3* /usr/lib64 -name be.py 2>/dev/null); echo be-module=$be; "
                          "if [ -n \"$be\" ]; then for f in $be; do install -m 755 /tmp/be.new $f; done; else b=$(command -v horcrux-be); head -1 $b | grep -q python || { echo not-python: $b; head -3 $b; exit 1; }; (head -1 $b; cat /tmp/be.new) > $b.new && chmod 755 $b.new && mv $b.new $b; fi")   # this change's horcrux-be: the entry is made by it
                H.succeed("horcrux-be grubcfg")
                m.check("boot-menu-has-the-entry", H.execute("grep -c 'hx-handover-off' /boot/grub/grub.cfg")[1].strip() not in ("", "0"), H.execute("find /usr /boot /grub /opt \\( -name grub.cfg -o -name be.py \\) 2>/dev/null; ls -la /usr/libexec/horcrux-occlumency/horcrux-handover; grep -c menuentry /boot/grub/grub.cfg; grep -n 'menuentry' /boot/grub/grub.cfg | cut -c1-150 | head -8; horcrux-be grubcfg 2>&1 | tail -5; findmnt /boot", 300)[1])
                H.succeed("grub-editenv $(find /boot -name grubenv | head -1) set next_entry=hx-handover-off")
                tr = up()
                H.execute("reboot", 10)
                time.sleep(5)
                time.sleep(20)
                H.wait_for_ssh(900)    # as after the power cut: the harness must open a new ssh channel (it would stay on the dead one / fall back to the serial login)
                H.wait_until(lambda: "horcrux.handover=off" in H.execute("cat /proc/cmdline")[1], 900, 10, "the machine is back on the menu entry handover off")
                m.check("booted-with-handover-off", "horcrux.handover=off" in H.succeed("cat /proc/cmdline"), H.execute("cat /proc/cmdline")[1])
                t0 = tr
        elif case in ("netvm_down", "wrong_vlan", "unconfirmed"):
            start_migrate()
            want = "refused" if case == "wrong_vlan" else "reverted"
            H.wait_until(lambda: state().startswith(want), 700, 3, f"state {want}")
            m.check(f"state-{want}", True, state())
        elif case == "no_dhcp":
            start_migrate()
            # after the rehearsal worked and the card is being moved ("moving"), the LAN's DHCP dies: the network VM cannot get an address
            H.wait_until(lambda: state().startswith("moving"), 300, 1, "state moving")
            L.succeed("kill $(cat /run/dnsmasq.pid)")
            H.wait_until(lambda: state().startswith("reverted"), 700, 3, "state reverted")
            m.check("state-reverted", True, state())
            L.succeed("setsid dnsmasq -C /etc/dnsmasq.conf --pid-file=/run/dnsmasq.pid </dev/null >/tmp/dnsmasq.out 2>&1 &")   # the LAN's DHCP is back
        elif case == "powercut":
            start_migrate()
            # the middle of the real move: the state says moving AND the card already sits on vfio-pci
            H.wait_until(lambda: state().startswith("moving") and driver() == "vfio-pci", 300, 0.5, "mid move")
            tcut = up()
            H.crash()
            m.check("cut-in-the-middle", True, "QEMU SIGKILL with the card on vfio-pci and state moving")
            time.sleep(2)
            H.start()
            H.wait_for_ssh(900)    # after a crash the harness falls back to the serial login, which an installed machine does not offer
            t0 = tcut
        # ------------------------------------------------------------------ the verdict: only the probe log counts
        if case == "wrong_vlan":
            L.wait_until_succeeds("tail -4 /tmp/probe.log | grep -c ' 1$' | grep -q 4", 1500, 5)
        else:
            # the outage must have been SEEN and be over: four good rows at the end of the log are not enough (they may be the ones before it began).
            # The probe logs a failed login only after its own timeout, and a give-back that restarts nothing synchronously (systemd: --no-block)
            # reports "reverted" before the first failed row exists: look again only after the probe had time to log it.
            time.sleep(20)
            end = time.time() + 1500
            while True:
                lg = L.execute("cat /tmp/probe.log", 60)[1]
                rows = [(float(a), b == "1") for a, b in (l.split() for l in lg.splitlines() if len(l.split()) == 2)]
                rows = [r for r in rows if r[0] >= t0]
                if any(not r[1] for r in rows) and len(rows) >= 4 and all(r[1] for r in rows[-4:]):
                    break
                if time.time() > end:
                    break
                time.sleep(5)
        time.sleep(3)
        log = L.succeed("cat /tmp/probe.log")
        if case == "wrong_vlan":
            # the refused rehearsal's teardown can cost one probe right at the moment we look (run 71709: one bad row, good again 2.5 s later):
            # a log that ends on a failure is read again for up to two minutes; a real lockout stays failed and is still reported
            stop = time.time() + 120
            while outage(log, t0) is None and time.time() < stop:
                time.sleep(5)
                log = L.succeed("cat /tmp/probe.log")
        open(os.path.join(out, "probe.log"), "w").write(log)
        s = outage(log, t0)
        m.check(f"seconds-without-access-{case}", s is not None, f"{s}")
        if case == "bootoff":
            H.wait_until(lambda: state().startswith("reverted"), 300, 3, "reverted")
            m.check("card-back-on-the-host-driver", driver() != "vfio-pci", driver())
        elif case in ("good", "reboot_kept"):
            m.check("the-move-stayed", state() == "confirmed", state())
        elif case != "wrong_vlan":
            H.wait_until(lambda: state().startswith("reverted"), 600, 3, "reverted")
            m.check("card-back-on-the-host-driver", driver() != "vfio-pci", driver())
        for f in ("/var/lib/horcrux/migrate/handover.log", "/var/log/mm.log", "/var/lib/horcrux/migrate/handover.out", "/var/log/horcrux/netvm-console.log", "/var/log/horcrux/netvmd.log"):
            hx_log(f)
        # what the machine really used (not its page cache): the guest size above is chosen from this, never guessed
        used = H.execute("awk '/^MemTotal/{t=$2} /^MemAvailable/{a=$2} END{printf \"%d of %d MB\", (t-a)/1024, t/1024}' /proc/meminfo")[1].strip()
        m.note("guest-memory-used-at-the-end", True, used)
        json.dump({"case": case, "init": init, "seconds_without_access": s, "confirm_window": confirm_s}, open(os.path.join(out, "case.json"), "w"))

    return Test(f"migrate-move-card-{case}", nodes=[hx, lan], networks=[Network("lan")], run=run, timeout=7200,
                description="the network card moves to the network VM on a real installed Horcrux, and comes back by itself when access is not confirmed")


def card_net(H, init, iface):
    """The card needs no configuration of its own: the installed machine's DHCP client takes every interface that appears (dhcpcd on OpenRC; systemd-networkd gets a rule)."""
    if init == "systemd" and H.unit_active("systemd-networkd"):
        H.succeed(f"printf '[Match]\\nName={iface}\\n[Network]\\nDHCP=ipv4\\n' > /etc/systemd/network/50-card.network; networkctl reload")
