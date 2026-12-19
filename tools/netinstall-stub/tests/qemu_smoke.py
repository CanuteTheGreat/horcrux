#!/usr/bin/env python3
"""qemu_smoke.py DIST TESTDIR OUT [--only a,b] [--pxe]: boot the netinstall boot stub in QEMU and prove what it does.

DIST    = ci-build.sh's dist/ (horcrux-netinstall-stub.img, unsigned-stub.img, horcrux-netinstall-boot-x86_64.tar)
TESTDIR = throw-away test disks: next-efi.img (FAT, EFI/BOOT/BOOTX64.EFI = an iPXE that prints HXNI-NEXT-DEVICE-REACHED) and
          next.usb (the same for BIOS), built by ci-build.sh (bin/test)
Scenarios (default: every one that the host can run; --pxe adds the root-only proxyDHCP/TFTP ones):
  efi-nonic       OVMF, stub on USB (qemu-xhci), no NIC: banner "no wired network card", then the FIRMWARE boots the next device
  bios-nonic      SeaBIOS, same
  efi-usbnet      OVMF, stub + a USB NIC (QEMU usb-net, CDC-ECM; OVMF has no driver for it: only iPXE's own xHCI + ECM drivers can
                  use it) on a plain router network (QEMU user networking) without a netinstall server: lease, "no netinstall server",
                  the firmware boots the next device
  efi-sb-signed   Secure Boot ON (OVMF secboot, Microsoft keys, the stub's certificate enrolled as MOK): shim starts the signed iPXE
  efi-sb-unsigned Secure Boot ON, the same stub with the UNSIGNED iPXE: shim refuses it (no banner)
  --pxe (root: network namespaces, a bridge with NO uplink, tap): a fake router (dnsmasq, full DHCP, no boot options) and the
  netinstall side (dnsmasq in proxyDHCP mode + TFTP from the payload tar + the test HTTP server) on an isolated bridge:
  efi-usbnet-proxy  stub + USB NIC: the server is found through proxyDHCP only; it receives the DMI query (manufacturer/product/
                    serial/UUID from -smbios/-uuid), answers "not armed" and the firmware boots the next device
  efi-pxe-fw        firmware PXE (OVMF virtio-net): proxyDHCP -> TFTP shimx64.efi -> TFTP grubx64.efi (signed snponly iPXE) -> server -> exit
  bios-pxe-fw       SeaBIOS PXE (QEMU's e1000 option ROM): proxyDHCP -> TFTP undionly.0 -> server -> exit
  bios-usbnet-proxy SeaBIOS, BIOS stick (syslinux -> ipxe.lkrn) + an e1000 NIC that is not a boot device: server via proxyDHCP,
                    "not armed" -> sanboot of the next BIOS disk
Exit 0 only when every scenario run passed. Nothing touches the host's real network: user-mode networking or private namespaces.
"""
import atexit
import tempfile
import argparse
import http.server
import json
import os
import shutil
import subprocess
import sys
import tarfile
import threading
import time
import urllib.parse

SMBIOS = {"manufacturer": "HXTEST Vendor", "product": "HXTEST Model 7", "serial": "HXT-0001"}
UUID = "4e584948-5354-4553-5400-000000000001"
SMB_ARG = "type=1," + ",".join(f"{k}={v}" for k, v in SMBIOS.items())
OVMF = ("/usr/share/OVMF/OVMF_CODE_4M.fd", "/usr/share/OVMF/OVMF_VARS_4M.fd")
OVMF_SB = ("/usr/share/OVMF/OVMF_CODE_4M.secboot.fd", "/usr/share/OVMF/OVMF_VARS_4M.ms.fd")
MOK_OWNER = "605dab50-e046-4300-abb6-3dd810dd8b23"
NOT_ARMED = "#!ipxe\necho HXNI-TEST-SERVER-ANSWER: this test machine is not armed; booting the next device in 1 s\nsleep 1\n"


class Server:
    """the netinstall server's boot.ipxe endpoint, as far as the stub can see it"""
    def __init__(self, bind, port, log):
        self.reqs, self.log = [], log
        outer = self

        class H(http.server.BaseHTTPRequestHandler):
            def do_GET(self):
                u = urllib.parse.urlsplit(self.path)
                q = dict(urllib.parse.parse_qsl(u.query, keep_blank_values=True))
                outer.reqs.append({"path": u.path, "q": q, "client": self.client_address[0]})
                with open(outer.log, "a") as f:
                    f.write(json.dumps(outer.reqs[-1]) + "\n")
                body = NOT_ARMED.encode() if u.path == "/ni/v1/boot.ipxe" else b""
                self.send_response(200 if body else 404)
                self.send_header("Content-Type", "text/plain")
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)

            def log_message(self, *a):
                pass
        self.httpd = http.server.ThreadingHTTPServer((bind, port), H)
        self.port = self.httpd.server_address[1]
        threading.Thread(target=self.httpd.serve_forever, daemon=True).start()

    def stop(self):
        self.httpd.shutdown()


def wait_for(path, pats, timeout, proc):
    """every regex-free marker in pats must appear in order in the serial log; returns (ok, why)"""
    t0, i = time.time(), 0
    while time.time() - t0 < timeout:
        try:
            s = open(path, "rb").read().decode("utf-8", "replace")
        except FileNotFoundError:
            s = ""
        pos = 0
        for i, p in enumerate(pats):
            j = s.find(p, pos)
            if j < 0:
                break
            pos = j + len(p)
        else:
            return True, "all markers seen"
        if proc.poll() is not None:
            time.sleep(0.5)
            s = open(path, "rb").read().decode("utf-8", "replace")
            if all(p in s for p in pats):
                return True, "all markers seen"
            return False, f"QEMU exited before marker {pats[i]!r}"
        time.sleep(1)
    return False, f"timeout waiting for {pats[i]!r}"


USB_RACE = "USB HARDDRIVE 1-0000:00:02.0-1\" from PciRoot(0x0)/Pci(0x2,0x0)/USB(0x0,0x0): Not Found"
STUB_STARTED = "BdsDxe: starting Boot"
# shim read garbage from the stick (relocation block size 0xAFAFAFAF = OVMF's freed-memory fill: a USB mass-storage read that
# returned no data); seen once on the CI KVM runner, never in 15 + 6 local runs of the same image: the same xHCI flakiness
USB_BAD_READ = ("Relocation failed", "Certificate size is too small for certificate data")  # the second: shim reading the signed stub's
# certificate table off the stick got a short/garbage read (main run 14799, efi-sb-signed, right after a missed-stick re-run)


def qemu(name, out, args, pats, timeout=180, absent=None, netns=None):
    """one scenario; a firmware that looked for the USB stick before xHCI had enumerated it (OVMF: 'failed to load ... USB HARDDRIVE
    ...: Not Found', seen on fast KVM hosts) is re-run, at most twice, and that is said in the result"""
    why_extra = ""
    for attempt in range(3):
        ok, why = _qemu(name, out, args, pats, timeout, absent, netns)
        s = open(os.path.join(out, name, "serial.log"), "rb").read().decode("utf-8", "replace")
        race = USB_RACE in s and not (STUB_STARTED in s and "USB HARDDRIVE" in s.split(STUB_STARTED, 1)[1][:200])
        bad_read = any(m in s for m in USB_BAD_READ)
        if ok or not (race or bad_read):
            return ok, why + why_extra
        shutil.copy(os.path.join(out, name, "serial.log"), os.path.join(out, name, f"serial.usb-race-{attempt}.log"))
        print(f"  {name}: attempt {attempt + 1}: " + ("the firmware missed the USB stick" if race else
              "shim read garbage from the USB stick (Relocation failed / Certificate size too small)") + "; re-running", flush=True)
        why_extra = f" (after {attempt + 1} re-run(s): USB stick not seen / misread by the firmware at first)"
    return ok, why + why_extra


def _qemu(name, out, args, pats, timeout, absent, netns):
    d = os.path.join(out, name)
    os.makedirs(d, exist_ok=True)
    ser = os.path.join(d, "serial.log")
    open(ser, "w").close()
    kvm = os.access("/dev/kvm", os.W_OK)
    cmd = (["ip", "netns", "exec", netns] if netns else []) + ["qemu-system-x86_64", "-m", "512", "-display", "none",
          "-serial", f"file:{ser}", "-monitor", "none", "-no-reboot", "-smbios", SMB_ARG, "-uuid", UUID] + (["-enable-kvm", "-cpu", "host"] if kvm else []) + args
    with open(os.path.join(d, "cmd.txt"), "w") as f:
        f.write(" ".join(cmd) + "\n")
    p = subprocess.Popen(cmd, stdout=open(os.path.join(d, "qemu.out"), "w"), stderr=subprocess.STDOUT)
    try:
        if absent:
            # negative test: the banner must NOT appear (wait the whole window), and something must have run (firmware output)
            time.sleep(timeout)
            s = open(ser, "rb").read().decode("utf-8", "replace")
            started = "starting Boot" in s and "USB HARDDRIVE" in s
            ok = absent not in s and started
            why = (f"the firmware started the stick, {absent!r} never appeared in {timeout} s" if ok else
                   f"{absent!r} appeared" if absent in s else "the firmware never started the stick (test proves nothing)")
        else:
            ok, why = wait_for(ser, pats, timeout * (1 if kvm else 3), p)
    finally:
        p.kill()
        p.wait()
    return ok, why


def ovmf_vars(out, name, template, mok=None):
    v = os.path.join(out, name, "OVMF_VARS.fd")
    os.makedirs(os.path.dirname(v), exist_ok=True)
    if mok:
        subprocess.run(["virt-fw-vars", "-i", template, "-o", v, "--add-mok", MOK_OWNER, mok], check=True, capture_output=True)
    else:
        shutil.copy(template, v)
    return v


def efi_args(code, vars_, sb=False):
    m = "q35,smm=on" if sb else "q35"
    a = ["-machine", m, "-drive", f"if=pflash,format=raw,unit=0,readonly=on,file={code}", "-drive", f"if=pflash,format=raw,unit=1,file={vars_}"]
    if sb:
        a += ["-global", "driver=cfi.pflash01,property=secure,value=on"]
    return a


def usb_stub(img, boot=1):
    return ["-device", "qemu-xhci,id=xhci", "-drive", f"if=none,id=stub,format=raw,file={img},snapshot=on",
            "-device", f"usb-storage,bus=xhci.0,drive=stub,bootindex={boot}"]


def next_disk(img, boot=2, bus="virtio"):
    dev = "virtio-blk-pci" if bus == "virtio" else "ide-hd"
    return ["-drive", f"if=none,id=nx,format=raw,file={img},snapshot=on", "-device", f"{dev},drive=nx,bootindex={boot}"]


BANNER_NONIC = "no wired network card found (Wi-Fi is not supported); booting the next device in 5 s"
NEXT = "HXNI-NEXT-DEVICE-REACHED"
ASKING = "asking the netinstall server"
ANSWER = "HXNI-TEST-SERVER-ANSWER"


def check_query(reqs, platform):
    if not reqs:
        return False, "the server saw no request"
    q = reqs[-1]["q"]
    want = {"mfr": SMBIOS["manufacturer"], "product": SMBIOS["product"], "serial": SMBIOS["serial"], "platform": platform, "arch": "x86_64"}
    bad = {k: (q.get(k), v) for k, v in want.items() if q.get(k) != v}
    if q.get("uuid", "").lower() != UUID:
        bad["uuid"] = (q.get("uuid"), UUID)
    if bad or not q.get("mac") or not q.get("ip"):
        return False, f"query mismatch {bad} / {q}"
    return True, f"server got DMI {q['mfr']!r}/{q['product']!r}/{q['serial']!r} mac {q['mac']} ip {q['ip']} uuid {q['uuid']}"


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("dist"); ap.add_argument("testdir"); ap.add_argument("out")
    ap.add_argument("--only", default=""); ap.add_argument("--pxe", action="store_true")
    ap.add_argument("--ramdir", default="/dev/shm", help="tmpfs for the disk images and QEMU's snapshot overlays")
    ap.add_argument("--cert", default=None, help="certificate the stub is signed with (MOK for the Secure Boot scenarios)")
    a = ap.parse_args()
    a.out, a.dist, a.testdir = (os.path.abspath(x) for x in (a.out, a.dist, a.testdir))   # dnsmasq resolves its tftp-root from /
    os.makedirs(a.out, exist_ok=True)
    stub = os.path.join(a.dist, "horcrux-netinstall-stub.img")
    unsigned = os.path.join(a.dist, "unsigned-stub.img")
    nefi, nbios = os.path.join(a.testdir, "next-efi.img"), os.path.join(a.testdir, "next.usb")
    # disks (and QEMU's snapshot overlays) in RAM: on a busy CI host slow disk reads made OVMF's USB mass-storage driver miss
    # the stick, read garbage or stall (never seen on an idle host)
    need = sum(os.path.getsize(f) for f in (stub, unsigned, nefi, nbios) if os.path.exists(f)) + (96 << 20)
    if os.path.isdir(a.ramdir) and os.access(a.ramdir, os.W_OK) and shutil.disk_usage(a.ramdir).free > need:
        ram = tempfile.mkdtemp(prefix="hx-smoke-", dir=a.ramdir)
        atexit.register(shutil.rmtree, ram, True)
        os.environ["TMPDIR"] = ram
        copies = []
        for f in (stub, unsigned, nefi, nbios):
            if os.path.exists(f):
                copies.append(shutil.copy(f, os.path.join(ram, os.path.basename(f))))
            else:
                copies.append(f)
        stub, unsigned, nefi, nbios = copies
        print(f"qemu_smoke: disks + overlays in RAM ({a.ramdir})", flush=True)
    else:
        print(f"qemu_smoke: {a.ramdir} too small or not writable: disks stay on disk", flush=True)
    only = set(filter(None, a.only.split(",")))
    results = []

    def run(name, fn):
        if only and name not in only:
            return
        t0 = time.time()
        try:
            ok, why = fn()
        except Exception as e:  # noqa
            ok, why = False, f"{type(e).__name__}: {e}"
        results.append((name, ok, why))
        print(f"{'PASS' if ok else 'FAIL'} {name} ({time.time() - t0:.0f} s): {why}", flush=True)

    def efi_nonic():
        v = ovmf_vars(a.out, "efi-nonic", OVMF[1])
        return qemu("efi-nonic", a.out, efi_args(OVMF[0], v) + ["-nic", "none"] + usb_stub(stub) + next_disk(nefi), [BANNER_NONIC, NEXT])
    run("efi-nonic", efi_nonic)

    def bios_nonic():
        return qemu("bios-nonic", a.out, ["-machine", "pc", "-nic", "none"] + usb_stub(stub) + next_disk(nbios, bus="ide"), [BANNER_NONIC, NEXT])
    run("bios-nonic", bios_nonic)

    def efi_usbnet():
        # a plain "router" network with no netinstall server (QEMU user networking: its DHCP hands out next-server = itself, a
        # router default): the stub's own USB NIC driver gets a lease, finds no server and the firmware boots the next device
        v = ovmf_vars(a.out, "efi-usbnet", OVMF[1])
        net = ["-netdev", "user,id=n0", "-device", "usb-net,bus=xhci.0,netdev=n0"]
        return qemu("efi-usbnet", a.out, efi_args(OVMF[0], v) + ["-nic", "none"] + usb_stub(stub) + net + next_disk(nefi),
                    ["(cdc-ecm); asking DHCP", "DHCP next-server 10.0.2.2 from 10.0.2.2", "no netinstall server on this network", NEXT])
    run("efi-usbnet", efi_usbnet)

    if a.cert and shutil.which("virt-fw-vars"):
        def sb(name, img, signed):
            v = ovmf_vars(a.out, name, OVMF_SB[1], mok=a.cert)
            args = efi_args(OVMF_SB[0], v, sb=True) + ["-nic", "none"] + usb_stub(img)
            if signed:
                return qemu(name, a.out, args, [BANNER_NONIC])
            return qemu(name, a.out, args, [], timeout=60, absent="Horcrux netinstall stub")
        run("efi-sb-signed", lambda: sb("efi-sb-signed", stub, True))
        run("efi-sb-unsigned", lambda: sb("efi-sb-unsigned", unsigned, False))
    elif not only or only & {"efi-sb-signed", "efi-sb-unsigned"}:
        results.append(("efi-sb", False, "no --cert or no virt-fw-vars: Secure Boot scenarios not run"))
        print("FAIL efi-sb: no --cert or no virt-fw-vars", flush=True)

    if a.pxe:
        pxe_scenarios(a, stub, nefi, nbios, run)

    print(json.dumps([{"scenario": n, "ok": o, "why": w} for n, o, w in results]), file=open(os.path.join(a.out, "results.json"), "w"))
    bad = [n for n, o, _ in results if not o]
    print(f"qemu_smoke: {len(results) - len(bad)}/{len(results)} passed" + (f"; FAILED: {', '.join(bad)}" if bad else ""))
    sys.exit(1 if bad or not results else 0)


def sh(*c, check=True):
    return subprocess.run(list(c), check=check, capture_output=True, text=True)


def pxe_scenarios(a, stub, nefi, nbios, run):
    """root only: three namespaces on one private bridge (no uplink, no route anywhere): lab (QEMU's tap), rt (the fake router:
    dnsmasq full DHCP, no boot options), px (the netinstall side: dnsmasq proxyDHCP + TFTP, test HTTP server on 10.99.0.3:8080)"""
    if os.geteuid() != 0:
        run("pxe", lambda: (False, "--pxe needs root"))
        return
    dnsmasq = os.environ.get("DNSMASQ", shutil.which("dnsmasq") or "dnsmasq")
    tftp = os.path.join(a.out, "tftp")
    shutil.rmtree(tftp, ignore_errors=True); os.makedirs(tftp)
    with tarfile.open(os.path.join(a.dist, "horcrux-netinstall-boot-x86_64.tar")) as t:
        t.extractall(tftp, filter="data")
    os.symlink("undionly.kpxe", os.path.join(tftp, "undionly.0"))
    os.chmod(tftp, 0o755)
    for f in os.listdir(tftp):
        os.chmod(os.path.join(tftp, f), 0o644)
    ns = ("hxni-lab", "hxni-rt", "hxni-px")
    for n in ns:
        sh("ip", "netns", "del", n, check=False)
        sh("ip", "netns", "add", n)
    procs = []
    try:
        L = ["ip", "-n", "hxni-lab"]
        sh(*L, "link", "add", "br0", "type", "bridge"); sh(*L, "link", "set", "br0", "up"); sh(*L, "link", "set", "lo", "up")
        for side, ip in (("rt", "10.99.0.1/24"), ("px", "10.99.0.3/24")):
            sh("ip", "-n", "hxni-lab", "link", "add", f"{side}b", "type", "veth", "peer", "name", f"{side}0", "netns", f"hxni-{side}")
            sh(*L, "link", "set", f"{side}b", "master", "br0"); sh(*L, "link", "set", f"{side}b", "up")
            sh("ip", "-n", f"hxni-{side}", "addr", "add", ip, "dev", f"{side}0")
            sh("ip", "-n", f"hxni-{side}", "link", "set", f"{side}0", "up"); sh("ip", "-n", f"hxni-{side}", "link", "set", "lo", "up")
        sh(*L, "tuntap", "add", "tap0", "mode", "tap"); sh(*L, "link", "set", "tap0", "master", "br0"); sh(*L, "link", "set", "tap0", "up")
        rlog, plog = os.path.join(a.out, "router-dnsmasq.log"), os.path.join(a.out, "proxy-dnsmasq.log")
        procs.append(subprocess.Popen(["ip", "netns", "exec", "hxni-rt", dnsmasq, "--no-daemon", "--conf-file=/dev/null", "--port=0",
                                       "--interface=rt0", "--bind-interfaces", "--dhcp-range=10.99.0.50,10.99.0.99,1h", "--dhcp-authoritative",
                                       "--log-dhcp", f"--dhcp-leasefile={a.out}/router.leases", "--pid-file="],
                                      stdout=open(rlog, "w"), stderr=subprocess.STDOUT))
        procs.append(subprocess.Popen(["ip", "netns", "exec", "hxni-px", dnsmasq, "--no-daemon", "--conf-file=/dev/null", "--port=0",
                                       "--interface=px0", "--bind-interfaces", "--dhcp-range=10.99.0.0,proxy", "--log-dhcp",
                                       "--enable-tftp", f"--tftp-root={tftp}", "--pxe-service=x86-64_EFI,Horcrux netinstall,shimx64.efi",
                                       "--pxe-service=BC_EFI,Horcrux netinstall,shimx64.efi", "--pxe-service=X86PC,Horcrux netinstall,undionly",
                                       "--pid-file="], stdout=open(plog, "w"), stderr=subprocess.STDOUT))
        slog = os.path.join(a.out, "pxe-server.jsonl")
        procs.append(subprocess.Popen(["ip", "netns", "exec", "hxni-px", sys.executable, "-I", os.path.abspath(__file__), "--serve", "10.99.0.3", "8080", slog]))
        time.sleep(2)
        nett = ["-netdev", "tap,id=n0,ifname=tap0,script=no,downscript=no"]

        def reqs():
            try:
                return [json.loads(l) for l in open(slog)]
            except FileNotFoundError:
                return []

        def proxy_seen(ok_why, plat):
            ok, why = ok_why
            if not ok:
                return ok, why
            ok, why2 = check_query(reqs(), plat)
            if not ok:
                return ok, why2
            r = reqs()[-1]
            if r["client"] == "" or not r["client"].startswith("10.99.0."):
                return False, f"request came from {r['client']}"
            return True, why2 + f"; from {r['client']} (router lease), server found via proxyDHCP"

        def usbnet_proxy():
            v = ovmf_vars(a.out, "efi-usbnet-proxy", OVMF[1])
            return proxy_seen(qemu("efi-usbnet-proxy", a.out, efi_args(OVMF[0], v) + ["-nic", "none"] + usb_stub(stub) + nett
                                   + ["-device", "usb-net,bus=xhci.0,netdev=n0"] + next_disk(nefi), [ASKING, ANSWER, NEXT], netns="hxni-lab"), "efi")
        run("efi-usbnet-proxy", usbnet_proxy)

        def pxe_fw():
            v = ovmf_vars(a.out, "efi-pxe-fw", OVMF[1])
            return proxy_seen(qemu("efi-pxe-fw", a.out, efi_args(OVMF[0], v) + nett + ["-device", "virtio-net-pci,netdev=n0,bootindex=1"]
                                   + next_disk(nefi), ["Horcrux netinstall stub", ASKING, ANSWER, NEXT], timeout=240, netns="hxni-lab"), "efi")
        run("efi-pxe-fw", pxe_fw)

        def bios_pxe():
            return proxy_seen(qemu("bios-pxe-fw", a.out, ["-machine", "pc"] + nett + ["-device", "e1000,netdev=n0,bootindex=1"]
                                   + next_disk(nbios, bus="ide"), ["Horcrux netinstall stub", ASKING, ANSWER, NEXT], timeout=240, netns="hxni-lab"), "pcbios")
        run("bios-pxe-fw", bios_pxe)

        def bios_stub_proxy():
            return proxy_seen(qemu("bios-usbnet-proxy", a.out, ["-machine", "pc"] + usb_stub(stub) + nett
                                   + ["-device", "e1000,netdev=n0,romfile="] + next_disk(nbios, bus="ide"), [ASKING, ANSWER, NEXT],
                                   netns="hxni-lab"), "pcbios")
        run("bios-usbnet-proxy", bios_stub_proxy)
    finally:
        for p in procs:
            p.kill()
        for n in ns:
            sh("ip", "netns", "del", n, check=False)


if __name__ == "__main__":
    if len(sys.argv) == 5 and sys.argv[1] == "--serve":
        Server(sys.argv[2], int(sys.argv[3]), sys.argv[4])
        while True:
            time.sleep(3600)
    main()
