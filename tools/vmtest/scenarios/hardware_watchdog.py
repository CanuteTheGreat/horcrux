"""Exercise the shipped feeder against a QEMU i6300esb, then wedge the guest."""

from pathlib import Path
import sys

sys.path.insert(0, str(Path(__file__).resolve().parent))
from autoupdate_openrc import ALPINE, put
from vmtest import Disk, Nic, NodeSpec, Test, cache

FILES = Path(__file__).resolve().parents[3] / "gentoo/sys-apps/horcrux-core/files"
HEARTBEAT = b"""from http.server import BaseHTTPRequestHandler, HTTPServer

class Handler(BaseHTTPRequestHandler):
    def do_GET(self):
        self.send_response(200)
        self.end_headers()
        self.wfile.write(b'{"alive":true}')

HTTPServer(("127.0.0.1", 8080), Handler).serve_forever()
"""


def define(args):
    iso = args.get("iso") or cache.fetch(*ALPINE)
    nodes = [
        NodeSpec(
            name="n1", mem=768, cpus=1, iso=iso, disks=[Disk("1G")],
            nics=[Nic("user", forwards={})], boot_timeout=240,
            extra_args=["-device", "i6300esb", "-watchdog-action", "reset"],
        )
    ]

    def run(m):
        n = m.n1
        m.start_all()
        # Boot explicitly on the serial port; the stock ISO defaults to VGA.
        assert n.q.expect(r"boot:", n.T(45)), "Alpine boot prompt did not appear"
        n.q.send("virt console=ttyS0,115200 loglevel=7 modprobe.blacklist=iTCO_wdt\n")
        assert n.q.expect(r"login:", n.T(120)), "Alpine login did not appear"
        n.wait_for_shell()
        n.succeed("setup-interfaces -ar >/dev/null 2>&1; "
                  "echo https://dl-cdn.alpinelinux.org/alpine/v3.24/main > /etc/apk/repositories")
        n.wait_until_succeeds("apk add --no-cache python3 >/dev/null 2>&1", 180)
        n.succeed("modprobe i6300esb; grep -qi i6300esb /sys/class/watchdog/watchdog0/identity")
        put(n, "/usr/sbin/horcrux-watchdog", (FILES / "horcrux-watchdog").read_bytes())
        put(n, "/etc/init.d/horcrux-watchdog", (FILES / "horcrux-watchdog.initd").read_bytes())
        put(n, "/tmp/heartbeat.py", HEARTBEAT)
        n.succeed("printf 'timeout=20\\ninterval=2\\nsoftdog=no\\n"
                  "manager_url=http://127.0.0.1:8080/api/health/live\\n' > /etc/conf.d/horcrux-watchdog")
        state = "/sys/class/watchdog/watchdog0/state"
        n.succeed(n.init.start("horcrux-watchdog") + f"; sleep 3; grep -qx inactive {state}")
        m.check("unhealthy-startup-does-not-arm", True, "manager offline")
        n.succeed("python3 /tmp/heartbeat.py </dev/null >/tmp/heartbeat.log 2>&1 &")
        n.wait_until_succeeds(f"grep -qx active {state}", 30)
        n.succeed(f"sleep 22; grep -qx active {state}")
        m.check("fed-past-timeout", True, "i6300esb armed and fed for longer than its timeout")
        n.succeed(n.init.stop("horcrux-watchdog") + f"; grep -qx inactive {state}")
        m.check("magic-close", True, "watchdog disarmed on normal service stop")

        n.succeed(n.init.start("horcrux-watchdog"))
        n.wait_until_succeeds(f"grep -qx active {state}", 30)
        boot_count = n.q.serial_text().count("ISOLINUX ")
        assert boot_count > 0
        # Freeze the guest userspace with SIGSTOP. Unlike pausing the VM in
        # QMP, this leaves the emulated PCI timer's virtual clock running.
        n.succeed("echo 0 > /proc/sys/kernel/panic; "
                  "(sleep 2; kill -STOP -1) </dev/null >/dev/null 2>&1 &")
        n.wait_until(lambda: n.q.serial_text().count("ISOLINUX ") > boot_count,
                     timeout=45, what="hardware watchdog reset and next boot")
        m.check("watchdog-reset", True, "i6300esb reset a guest with frozen userspace")

    return Test("hardware-watchdog", nodes=nodes, networks=[], run=run, timeout=600,
                description="i6300esb feeds, disarms, and resets a hung guest")
