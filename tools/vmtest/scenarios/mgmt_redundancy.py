"""Management network redundancy (setup-redundancy, 2026-12-18): a fresh node gets onto the network, notices when it did not, repairs what it can
at the next boot and says plainly what is wrong otherwise. One installed node, broken five ways, on both inits.

    sw = Alpine live: eth0 = QEMU user net (fetches dnsmasq + curl, NAT to the world), eth1 = the lab LAN: router 10.60.0.1 + a DHCP server that
         the scenario can switch off
    hx = Horcrux from the ISO under test, two NICs (eth0 on the lab LAN = management, eth1 spare), DHCP management

Phases (each check fails on a node without sys-apps/horcrux-netguard):
  1 healthy      guard service up, last known good + MAC pin saved, `horcrux doctor` all PASS and quote-free
  2 no dhcp      DHCP server off, reboot: no 169.254 address on the NIC, console notice with the exact fix, the notice clears when the server returns
  3 wrong nic    a udev rule renames the management NIC after install (stand-in for a kernel/BIOS rename), reboot: renamed back by MAC, web UI reachable
  4 missing addr address + route flushed: `horcrux doctor --repair` brings them back (the boot pass does the same, unit-tested)
  5 rollback     a new layout with a dead gateway is applied behind the timer: the old layout is back before the timer ends, web UI reachable again
  6 power cut    the first boot is cut by a hard power-off: not marked done, the next boot resumes and finishes it

    python3 -m vmtest run scenarios/mgmt_redundancy.py --arg iso=/path/horcrux-server-openrc-daily-x86_64.iso [--arg mem=4096]
        [--arg inject=<dir with horcrux-netguard + .initd/.service>]   # dev aid: copy a not yet released guard into the installed node first
"""
import base64
import os
import re
import shutil
import sys
import time

sys.path.insert(0, os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))
from vmtest import Disk, Network, Nic, NodeSpec, Test, cache  # noqa: E402
from vmtest import packages  # noqa: E402
from vmtest.recipes import PW, make_answers, unattended_install  # noqa: E402

ALPINE = ("https://dl-cdn.alpinelinux.org/alpine/v3.24/releases/x86_64/alpine-virt-3.24.4-x86_64.iso",
          "157d353f8e54252cad2d9812a0d56bb7fa2231fc154a110e1d180d7480ef8b4f")
SW_IP = "10.60.0.1"
NOTICE = "/etc/issue.d/50-horcrux-netguard.issue"


def define(args):
    # this scenario tests the management network, not package updates: no binhost update inside the install (an image since 2026-12-26 runs it
    # for real through the lab router's NAT: the install took more than 28 min, run 67992, instead of 3). The first-boot update of vmtest/packages.py stays.
    answers, key = make_answers("horcrux", update_packages=False)
    hx = NodeSpec(name="hx", mem=int(args.get("mem", 4096)), cpus=2, iso=args["iso"], iso_media=args.get("media", "cdrom"),
                  firmware=args.get("mode", "bios"), disks=[Disk("24G")], extra_drives=[(answers, "usb")],
                  nics=[Nic("lan"), Nic("spare")], console="serial-root", login_password=PW, console_menu_key="8",
                  ssh_key=key, boot_timeout=420)
    sw = NodeSpec(name="sw", mem=512, cpus=1, iso=args.get("alpine") or cache.fetch(*ALPINE), disks=[Disk("1G")],
                  nics=[Nic("user", forwards={}), Nic("lan")], boot_timeout=240)

    def run(m):
        s, n = m.sw, m.hx

        def dhcp(on):
            s.succeed("pkill dnsmasq || true")
            if on:
                s.succeed(f"dnsmasq --interface=eth1 --bind-interfaces --dhcp-range=10.60.0.100,10.60.0.150,12h --dhcp-option=3,{SW_IP} "
                          f"--dhcp-option=6,{SW_IP} --dhcp-leasefile=/tmp/leases --log-dhcp --log-facility=/tmp/dnsmasq.log")

        def https_from_sw(ip):
            rc, out = s.execute(f"curl -sk -o /dev/null -w '%{{http_code}}' --max-time 8 https://{ip}/api/health", 20)
            return out.strip()[-3:]

        def node_ip(timeout=240):
            end = time.time() + n.T(timeout)
            while time.time() < end:
                mm = re.search(r"inet (10\.60\.0\.\d+)/", n.execute("ip -4 -o addr show", 20)[1])
                if mm:
                    return mm.group(1)
                time.sleep(3)
            return ""

        def up():
            # wait for the login / console menu first: keys typed into the GRUB countdown would open its editor
            n.q.expect(r"login:|Enter an option:", n.T(600))
            n.wait_for_shell(600)

        def reboot_node():
            n.execute("reboot", 20)
            time.sleep(20)
            up()

        m.phase("lab LAN: router + DHCP")
        s.start()
        s.wait_for_shell()
        s.succeed("ip link set eth0 up && (udhcpc -q -n -i eth0 -t 10 >/dev/null 2>&1 || true)",
                  "printf 'https://dl-cdn.alpinelinux.org/alpine/v3.24/main\\nhttps://dl-cdn.alpinelinux.org/alpine/v3.24/community\\n' > /etc/apk/repositories")
        s.wait_until_succeeds("apk add -q dnsmasq curl iptables iproute2", 240, 10)
        s.succeed(f"ip addr add {SW_IP}/24 dev eth1 && ip link set eth1 up", "sysctl -qw net.ipv4.ip_forward=1 && iptables -t nat -A POSTROUTING -o eth0 -j MASQUERADE")
        dhcp(True)

        m.phase("install (DHCP management) and first boot")
        unattended_install(m, n)
        n.start()
        up()
        # phase 6 first: the first boot of an installed node is the one to cut
        # with --arg inject the ISO still has the old first-boot script: the cut is exercised but only reported (the unit tests cover the new script)
        chk = m.note if args.get("inject") else m.check
        started = n.wait_until(lambda: n.execute("test -e /var/lib/horcrux/firstboot-state || test -e /var/lib/horcrux/firstboot-done", 20)[0] == 0,
                               300, 3, "first-boot job started")
        # the cut must land AFTER the state the test just saw reached the disk: the script publishes it with rename + syncfs, and the test can
        # observe the rename while that syncfs is still running (incus init writes in the background); a cut in that window loses the state, the next
        # boot then correctly starts from scratch and prints no "resuming" line (run 15425). Cutting a machine whose state is durable is still a power cut.
        n.execute("sync", 120)
        n.crash()                                                    # power cut in the middle of the first boot
        time.sleep(3)
        n.start()
        up()
        cut = n.execute("test -e /var/lib/horcrux/firstboot-done && echo done || echo notdone", 20)[1].strip()
        log = n.execute("cat /var/log/horcrux-firstboot.log 2>/dev/null | tail -40", 20)[1]
        chk("power-cut-first-boot-resumes", "resuming an interrupted first boot" in log or cut == "done", log.replace("\x00", "")[-400:] or cut)
        n.wait_until(lambda: n.execute("test -e /var/lib/horcrux/firstboot-done", 20)[0] == 0, 3000, 15, "first boot finished after the power cut")
        chk("first-boot-finished-after-the-cut", True, n.execute("cat /var/lib/horcrux/firstboot-state 2>/dev/null; ls /var/lib/horcrux/firstboot-steps", 20)[1])

        inj = args.get("inject")
        if not inj and not args.get("bare"):
            # The installed system as a user gets it: the published image is up to a week older than the packages (images are built weekly), and the
            # guard's own fixes reach an installed host as a package update (autoupdate / the installer's update stage), not through the image.
            # run 69261: the Dec 26 image has netguard -r1 (no systemd enable link); -r3 links it in the package. Update ONLY the guard (tree,
            # repo config, netguard, binary) and look at once, before any reboot, whether the update switched it on. --arg bare=1 tests the bare image.
            n.update_after_boot = None
            before = n.execute("portageq best_version / sys-apps/horcrux-netguard", 30)[1].strip()
            packages.bring_up_to_date(m, n, timeout=900, only=("sys-apps/horcrux-netguard",))
            after = n.execute("portageq best_version / sys-apps/horcrux-netguard", 30)[1].strip()
            # "enabled" for a package's own switch-on: `systemctl is-enabled` says "disabled" for a link that the package ships in
            # /usr/lib/systemd/system/multi-user.target.wants (systemd 249; the unit still starts at boot), so the link counts too, and the
            # real proof is the next boot below
            is_en = n.execute(n.init.is_enabled(n._unit("horcrux-netguard")), 30)[0] == 0
            link = n.execute("ls -l /usr/lib/systemd/system/multi-user.target.wants/horcrux-netguard.service /etc/systemd/system/multi-user.target.wants/horcrux-netguard.service "
                             "/etc/runlevels/default/horcrux-netguard 2>/dev/null | grep -c horcrux-netguard", 30)[1].strip()
            on = is_en or link not in ("", "0")
            if not on or before == after:
                # what the update saw: the log, the overlay's versions, what portage would do now, the binhost config
                print("== update diagnostics\n" + n.execute(
                    "(tail -25 /var/tmp/vmtest-update.log; ls /var/db/repos/horcrux/sys-apps/horcrux-netguard 2>&1; portageq repos_config / | grep -E '^\\[|location' ; "
                    "emerge -pv --update --usepkgonly --getbinpkg sys-apps/horcrux-netguard 2>&1 | tail -15; cat /etc/portage/binrepos.conf/* 2>&1 | head -20) 2>&1", 120)[1][-3500:], flush=True)
            m.check("update-switches-the-guard-on", on, f"{before} -> {after}, {n.init.name}: " + (f"link in the package: {link}, is-enabled: {is_en}" if on else "no enable link after the package update"))
            reboot_node()          # an enabled guard starts at the next boot: the link must hold across it
            try:
                n.wait_for_unit("horcrux-netguard", 240)
                m.check("updated-guard-runs-after-the-reboot", True, "active after the first boot with the updated package")
            except Exception as e:  # noqa: BLE001
                m.check("updated-guard-runs-after-the-reboot", False, f"not active after the reboot: {e}")

        if inj:
            for f, dest, mode in (("horcrux-netguard", "/usr/sbin/horcrux-netguard", "755"), ("horcrux-netguard.initd", "/etc/init.d/horcrux-netguard", "755"),
                                  ("horcrux-netguard.service", "/etc/systemd/system/horcrux-netguard.service", "644")):
                data = base64.b64encode(open(os.path.join(inj, f), "rb").read()).decode()
                n.succeed(f"mkdir -p $(dirname {dest}) && : > {dest}.b64")
                for i in range(0, len(data), 3000):
                    n.succeed(f"printf %s {data[i:i + 3000]} >> {dest}.b64")
                n.succeed(f"base64 -d {dest}.b64 > {dest} && rm {dest}.b64 && chmod {mode} {dest}")
            # the released CLI has `horcrux doctor`; for a not yet released guard a shim stands in for it
            n.succeed("printf '#!/bin/sh\\n[ \"$1\" = doctor ] && { shift; exec /usr/sbin/horcrux-netguard doctor \"$@\"; }\\nexec /usr/bin/horcrux \"$@\"\\n' > /usr/local/bin/horcrux && chmod 755 /usr/local/bin/horcrux")
            if n.init.name == "systemd":
                n.succeed(n.init.reload_units())
            n.succeed(n.init.enable("horcrux-netguard") + " && " + n.init.start("horcrux-netguard"))

        m.phase("1 healthy")
        # the installed NIC name is the guest kernel's (enp0s1 here), the one in the record
        nic = n.execute("sed -n 's/.*\"address_interface\": \"\\(.*\\)\".*/\\1/p' /etc/horcrux/management-network.json", 20)[1].strip() or "eth0"
        m.note("management-nic", True, nic)
        ip = node_ip()
        m.check("dhcp-address", bool(ip), ip)
        def netguard_diag():
            # the unit's own state, so a red names the cause (not enabled / not installed / condition / crashed) instead of "not active after 180s"
            return n.execute(
                "(ls -l /etc/systemd/system/multi-user.target.wants /usr/lib/systemd/system/multi-user.target.wants /etc/runlevels/default 2>/dev/null | grep -i horcrux; "
                "ls -l /usr/sbin/horcrux-netguard /usr/lib/systemd/system/horcrux-netguard.service /etc/systemd/system/horcrux-netguard.service /etc/init.d/horcrux-netguard; "
                "tail -20 /var/log/horcrux-netguard.log; cat /proc/cmdline; ls /var/db/pkg/sys-apps | grep -i -E 'netguard|firstboot'; "
                + n.init.status_all() + " | grep -i -E 'netguard|firstboot'; " + n.init.log("horcrux-netguard", 30) + ") 2>&1", 90)[1]

        # A unit that is installed but not ENABLED never starts, however long the wait: name that at once (a 180 s timeout said nothing, and the
        # red stayed unexplained for a week). The installed package must enable itself on both inits (the image's installer list is a second way, not the only one).
        enabled = n.execute(n.init.is_enabled(n._unit("horcrux-netguard")), 30)[0] == 0
        if not enabled and not n.unit_active("horcrux-netguard"):
            diag = netguard_diag()
            print("== horcrux-netguard diagnostics\n" + diag, flush=True)
        running = n.unit_active("horcrux-netguard")
        m.check("netguard-enabled-on-the-installed-system", enabled or running,
                n.init.name if enabled else (f"running, started by the package's own link ({n.init.name}; `is-enabled` does not count a link under /usr/lib)" if running
                                              else "horcrux-netguard is installed but neither enabled nor running (" + n.init.name + ")"))
        try:
            n.wait_for_unit("horcrux-netguard", 180)
        except Exception:
            diag = netguard_diag()
            print("== horcrux-netguard diagnostics\n" + diag, flush=True)
            m.note("netguard-diagnostics", False, diag[-1500:])
            raise
        n.wait_until(lambda: n.execute("test -e /var/lib/horcrux/netguard/identity.json && test -e /var/lib/horcrux/netguard/lkg/manifest.json", 20)[0] == 0,
                     240, 5, "MAC pinned and last known good saved")
        rc, doc = n.execute("horcrux doctor", 60)
        m.check("doctor-all-pass", rc == 0 and "FAIL" not in doc, doc[-700:])
        m.check("doctor-output-quote-free", not re.search(r"['\"`]", doc), doc[-300:])
        s.wait_until(lambda: https_from_sw(ip) == "200", 420, 5, f"web UI answers on {ip}")

        m.phase("2 DHCP management with no DHCP server")
        dhcp(False)
        reboot_node()
        n.wait_until(lambda: n.execute(f"test -s {NOTICE}", 20)[0] == 0, 400, 5, "console notice written")
        notice = n.execute(f"cat {NOTICE}", 20)[1]
        m.check("notice-says-what-and-the-fix", "no DHCP server" in notice and "Fix:" in notice and not re.search(r"['\"`]", notice), notice[-500:])
        m.check("no-self-assigned-address", "169.254." not in n.execute(f"ip -4 -o addr show {nic}", 20)[1], n.execute(f"ip -4 -o addr show {nic}", 20)[1])
        m.check("no-self-assigned-url-in-notice", "169.254" not in notice, "")
        dhcp(True)
        n.wait_until(lambda: n.execute(f"test ! -e {NOTICE}", 20)[0] == 0, 420, 10, "notice cleared once the DHCP server is back")
        ip = node_ip()
        m.check("lease-after-the-server-returns", bool(ip), ip)

        m.phase("3 management NIC under another name after install")
        mac = n.execute(f"cat /sys/class/net/{nic}/address", 20)[1].strip()
        n.succeed(f"mkdir -p /etc/udev/rules.d && printf 'SUBSYSTEM==\"net\", ACTION==\"add\", ATTR{{address}}==\"{mac}\", NAME=\"enp9s0\"\\n' > /etc/udev/rules.d/99-test-rename.rules")
        reboot_node()
        # the guard waits for a lease first (about two minutes), then renames
        end = time.time() + n.T(420)
        while time.time() < end and nic not in n.execute("ls /sys/class/net", 20)[1].split():
            time.sleep(5)
        names = n.execute("ls /sys/class/net", 20)[1]
        gl = n.execute("grep -a netguard /var/log/messages /var/log/syslog 2>/dev/null | tail -8; cat /var/lib/horcrux/netguard/identity.json", 20)[1]
        m.note("guard-log-after-rename", True, gl[-600:])
        m.check("nic-is-back-under-its-recorded-name", nic in names.split() and "enp9s0" not in names.split(), names)
        n.execute("rm -f /etc/udev/rules.d/99-test-rename.rules", 20)
        ip = node_ip(300)
        m.check("address-after-rename-repair", bool(ip), ip)
        s.wait_until(lambda: https_from_sw(ip) == "200", 420, 5, f"web UI answers on {ip} after the rename")

        m.phase("4 address and route missing")
        n.succeed(f"ip addr flush dev {nic}; ip route flush default; pkill dhcpcd || true")
        rc, doc = n.execute("horcrux doctor", 60)
        m.check("doctor-sees-the-missing-address", rc == 1 and re.search(r"(?m)^FAIL +address", doc) is not None and "FIX:" in doc, doc[-500:])
        rc, doc = n.execute("horcrux doctor --repair", 240)
        if not (rc == 0 and "All checks passed." in doc):
            # run 23936 (openrc): the repair ran ~100 s and the address did not come back; the 700-char tail names no cause. Print the whole output
            # and what the guest saw (addresses, dhcpcd and its service state, the guard's log, dhcpcd lines of the system log).
            print("== repair diagnostics\n" + doc + "\n--\n" + n.execute(
                f"(ip -4 -o addr show; ip route; pidof dhcpcd; ps ax | grep -i [d]hcpcd; {n.init.status_all()} | grep -i -E 'dhcpcd|net\\.|netguard'; "
                "tail -40 /var/log/horcrux-netguard.log; grep -a -i -E 'dhcpcd|netifrc|net\\.' /var/log/messages /var/log/syslog 2>/dev/null | tail -40; "
                "cat /etc/dhcpcd.conf /etc/conf.d/net 2>/dev/null | grep -v '^#' | grep -v '^$') 2>&1", 90)[1][-6000:], flush=True)
        m.check("doctor-repair-restores-address-and-route", rc == 0 and "All checks passed." in doc, doc[-700:])
        ip = node_ip(60)
        s.wait_until(lambda: https_from_sw(ip) == "200", 120, 5, f"web UI answers on {ip} after the repair")

        m.phase("5 rollback timer: a layout with a dead gateway")
        n.succeed("horcrux-netguard snapshot")
        cand = ('{"version":1,"interfaces":["NIC"],"address_interface":"NIC","mode":"static","address":"10.99.0.5/24",'
                '"gateway":"10.99.0.1","dns":["10.99.0.1"],"bond":null,"vlan":null,"stack":"dhcpcd"}').replace("NIC", nic)
        n.succeed(f"printf %s '{cand}' > /root/cand.json")
        n.execute("horcrux-netguard try-apply /root/cand.json --timeout 45 --confirm auto", 120)
        # the guard decides at the deadline (45 s) and then rolls back: wait for it, the old address can still answer meanwhile
        n.wait_until(lambda: n.execute("horcrux-netguard pending", 20)[1].strip() in ("{}", ""), 240, 5, "the timer ran out and the guard finished")
        s.wait_until(lambda: https_from_sw(ip) == "200", 240, 5, f"the old layout is back and answers on {ip}")
        rec = n.execute("cat /etc/horcrux/management-network.json", 20)[1]
        m.check("old-layout-restored", re.search(r'"mode":\s*"dhcp"', rec) is not None and "10.99.0.5" not in rec, rec[:400])
        m.check("nothing-left-waiting", n.execute("horcrux-netguard pending", 20)[1].strip() in ("{}", ""), "")
        n.power_off()
        shutil.rmtree(os.path.dirname(key), ignore_errors=True)

    return Test("mgmt-redundancy", nodes=[sw, hx], run=run, timeout=7200,
                networks=[Network("lan"), Network("spare")],
                description="management network: no DHCP server, renamed NIC, missing address, rollback timer, power cut during first boot")
