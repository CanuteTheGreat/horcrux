#!/usr/bin/env python3
"""l1-run.py HOST_KERNEL L1.img BUNDLE_DIR OUT_DIR [steps]: boot the nested net VM test and judge it.

L0 (this machine, KVM) runs L1 = the hardened reference host kernel + the Debian rootfs of make-l1.sh, under an emulated Intel IOMMU with one virtio NIC (user-mode
network). Inside L1, /l1-init claims that NIC with vfio-pci, runs the REAL supervisor (`horcrux netvm run`), which starts the net VM (L2) through the unprivileged
launcher with the card; domains (L2) get their network only from it; then hostile net VM images take turns. This script serves what the guests fetch
(on 127.0.0.1, reached by the guests as 10.0.2.2) and reads the `OCC1|key|value` report from the serial console.
Nested KVM with an emulated IOMMU: NOT real hardware, NOT real DMA isolation (docs/NETVM.md "What this does not prove")."""
import http.server, json, os, re, socketserver, subprocess, sys, threading, time

kernel, l1img, bundles, out = sys.argv[1:5]
steps = sys.argv[5] if len(sys.argv) > 5 else "all"
os.makedirs(out, exist_ok=True)

class H(http.server.SimpleHTTPRequestHandler):
    def __init__(self, *a, **k): super().__init__(*a, directory=bundles, **k)
    def log_message(self, *a): pass
    def do_GET(self):
        if self.path.startswith("/hello"):
            body = b"hello-from-L0\n"
            self.send_response(200); self.send_header("Content-Length", str(len(body))); self.end_headers(); self.wfile.write(body); return
        super().do_GET()
srv = socketserver.ThreadingTCPServer(("127.0.0.1", 0), H); srv.daemon_threads = True
port = srv.server_address[1]
threading.Thread(target=srv.serve_forever, daemon=True).start()
# The update feed is HTTPS only (the host refuses an http:// upstream, there is no lab switch for it). make-bundles.py made the certificate; the net VM
# image trusts exactly that one and curl verifies it.
import ssl
_ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER); _ctx.load_cert_chain(os.path.join(bundles, "lab-feed-cert.pem"), os.path.join(bundles, "lab-feed-key.pem"))
tsrv = socketserver.ThreadingTCPServer(("127.0.0.1", 0), H); tsrv.daemon_threads = True
tsrv.socket = _ctx.wrap_socket(tsrv.socket, server_side=True)
tport = tsrv.server_address[1]
threading.Thread(target=tsrv.serve_forever, daemon=True).start()

log = os.path.join(out, "l1-serial.log")
cmd = ["qemu-system-x86_64", "-machine", "q35,accel=kvm,kernel-irqchip=split", "-cpu", "host", "-smp", "4", "-m", "3072", "-nographic", "-no-reboot",
       "-device", "intel-iommu,intremap=on,caching-mode=on",
       "-kernel", kernel, "-append", f"console=ttyS0 root=/dev/vda rw init=/l1-init intel_iommu=on iommu.strict=1 iommu.passthrough=0 panic=-1 loglevel=3 hx_port={port} hx_tls_port={tport} hx_steps={steps}",
       "-drive", f"file={l1img},if=none,id=d0,format=raw,snapshot=on", "-device", "virtio-blk-pci,drive=d0",
       "-netdev", "user,id=n0", "-device", "e1000e,netdev=n0,mac=52:54:00:aa:00:09"]  # an emulated Intel NIC: its DMA goes through the emulated IOMMU as a real card's does (a plain virtio-net-pci bypasses it); L1 has no e1000e driver
idle = float(os.environ.get("L1_IDLE_SECS", "600"))
t0 = time.time()
with open(log, "wb") as lf:
    p = subprocess.Popen(cmd, stdout=lf, stderr=subprocess.STDOUT, stdin=subprocess.DEVNULL)
    last, size = time.time(), 0
    while p.poll() is None:
        time.sleep(2)
        s = os.path.getsize(log)
        if s != size: size, last = s, time.time()
        elif time.time() - last > idle:
            p.kill(); print(f"STALL: no console output for {idle}s"); break
txt = open(log, errors="replace").read().replace("\r", "")
rep = {}
for m in re.finditer(r"^OCC1\|([\w.-]+)\|(.*)$", txt, re.M):
    rep.setdefault(m.group(1), []).append(m.group(2).strip())
def g(k, i=0, d=None):
    v = rep.get(k); return v[i] if v and len(v) > i else d
def num(k, d=-1):
    try: return int(re.sub(r"\D", "", g(k, 0, "") or "") or d)
    except ValueError: return d
checks = []
def chk(name, ok, detail=""): checks.append({"name": name, "ok": bool(ok), "detail": str(detail)[:300]})
def phase(n): return steps == "all" or n in steps.split(",")

chk("l1-finished", g("done") == "all", g("done"))
# --- the host has no network driver
chk("host_has_no_nic_driver.kernel-has-no-nic-config", num("host-nic-config") == 0, g("host-nic-config"))
chk("host_has_no_nic_driver.no-hardware-netdev", g("host-netdevs") is not None and (g("host-netdevs") or "").split() == [], g("host-netdevs"))
chk("host_has_no_nic_driver.no-nic-module-loaded", g("host-modules") is not None and not re.search(r"e1000|virtio_net|r8169|igb|ixgbe|iwl|ath|rtl|tg3|bnx", " ".join(rep.get("host-modules", []))), g("host-modules"))
chk("host_has_no_nic_driver.card-has-no-driver-before-claim", g("nic-driver-before") == "none", g("nic-driver-before"))
chk("host-no-route", num("host-routes") == 0, g("host-routes"))
chk("host-no-listening-socket", num("host-listeners") == 0, g("host-listeners"))
chk("lockdown-integrity", "[integrity]" in (g("lockdown") or "") or "[confidentiality]" in (g("lockdown") or ""), g("lockdown"))
chk("claim-by-vfio-pci", "-> vfio-pci" in (g("claim") or "") and g("nic-driver-after") == "vfio-pci", f"{g('claim')} {g('nic-driver-after')}")
chk("vIOMMU-groups", num("iommu-groups") > 0, g("iommu-groups"))
# --- the net VM
chk("netvm-up", g("netvm-up") == "yes", g("netvm-up"))
chk("netvm-unprivileged-uid", num("netvm-uid") >= 300000, g("netvm-uid"))
chk("netvm-seccomp-filter", g("netvm-seccomp") == "2", g("netvm-seccomp"))
chk("netvm-no-new-privs", g("netvm-nonewprivs") == "1", g("netvm-nonewprivs"))
chk("netvm-empty-capabilities", (g("netvm-capeff") or "x").strip("0") == "", g("netvm-capeff"))
chk("netvm-owns-the-vfio-group", num("netvm-vfio-fd") >= 1, g("netvm-vfio-fd"))
chk("netvm-has-no-disk", g("netvm-cmdline-has-disk") == "0", g("netvm-cmdline-has-disk"))
chk("supervisor-reports-isolated", (g("netvm-isolated") or "").lower() == "true", g("netvm-isolated"))
chk("zone-bridges-exist-without-address", "hxz-work" in (g("zone-bridges") or "") and "hxz-untrusted" in (g("zone-bridges") or "") and g("bridge-addresses") == "0", f"{g('zone-bridges')} addr={g('bridge-addresses')}")
try: nj = json.loads(g("netvm-json") or "{}")
except Exception: nj = {}
chk("netvm.json-for-policy", nj.get("cid") == 10 and [p["ifname"] for p in nj.get("ports", [])] == ["hxn-work", "hxn-untrusted"] and nj["ports"][0]["mac"] == "52:54:00:48:58:01", g("netvm-json"))
# --- domains online through the net VM
chk("domains_online_through_netvm.work", g("domain-w1-online") == "yes" and "hello-from-L0" in (g("domain-w1-hello") or ""), g("domain-w1-hello"))
chk("domains_online_through_netvm.untrusted", g("domain-u1-online") == "yes", g("domain-u1-online"))
chk("domain-got-an-address-from-the-netvm", "10.99.1." in (g("domain-w1-address") or ""), g("domain-w1-address"))
chk("domain-ports-isolated-on-the-bridge", num("domain-ports-isolated") >= 2, g("domain-ports-isolated"))
chk("netvm-port-not-isolated", g("netvm-port-isolated") == "0", g("netvm-port-isolated"))
# --- update proxy
if phase("update"):
    # the live net VM is the PACKAGED Patronus image, checked by the host, not a test initramfs
    chk("boots_packaged_image.patronus-image-booted", "patronus image" in (g("image-banner") or "") and "firewall loaded (patronus)" in (g("image-firewall") or ""), f"{g('image-banner')} | {g('image-firewall')}")
    chk("boots_packaged_image.host-verified-it-first", re.search(r"image \d+ verified \([0-9A-F]{40}\)", g("image-host-verdict") or "") is not None and "active:" in (g("image-status") or ""), f"{g('image-host-verdict')} | {g('image-status')}")
    # when the package carries its own kernel (the image workflow builds it into the signed manifest), the net VM must have been started with THAT one
    if g("image-package-has-kernel") == "yes":
        chk("boots_packaged_image.own-kernel", re.search(r"-kernel /var/lib/horcrux/occlumency/netvm/images/\d+/vmlinuz", g("image-kernel") or "") is not None, g("image-kernel"))
    chk("boots_packaged_image.no-test-initramfs-for-the-good-net-vm", g("image-no-test-initramfs") == "yes", g("image-no-test-initramfs"))
    chk("update_proxy_signature_checked.good-bundle-accepted", g("update-good-rc") == "0", g("update-good-out"))
    # A refusal only counts when (1) the SAME live net VM accepted the good bundle before (no restart in between), (2) the fetch did not fail for a
    # transport reason, (3) the host's own log names the real reason, and (4) the VM is still running and the domain still reaches L0 through it
    # AFTER the refusal, unchanged. "Connection reset by peer" / "did not answer" is a dead agent, not a refusal.
    why = {"replay": r"ERR manifest: .*replay or downgrade", "tampered": r"ERR file .*sha256", "wrongkey": r"ERR signature", "nosig": r"ERR missing signature"}
    for b in ("replay", "tampered", "wrongkey", "nosig"):
        fout, hl = g(f"update-{b}-out") or "", g(f"update-{b}-hostlog") or ""
        same_vm = bool(g("update-netvm-pid-before")) and g(f"update-{b}-pid") == g("update-netvm-pid-before")
        transport = re.search(r"did not answer|Connection reset|Broken pipe|timed out|No such file", fout, re.I)
        chk(f"update_proxy_signature_checked.{b}-refused",
            g("update-good-rc") == "0" and same_vm and g(f"update-{b}-rc") not in (None, "0") and not transport and re.search(why[b], hl) is not None,
            f"rc={g(f'update-{b}-rc')} samevm={same_vm} hostlog={hl} out={fout}")
        chk(f"update_proxy_signature_checked.{b}-refusal-leaves-vm-and-network-unharmed",
            g(f"update-{b}-state") in ("up", "running") and g(f"update-{b}-domain-reach") == "yes" and g(f"update-{b}-domain-same") == "yes",
            f"state={g(f'update-{b}-state')} reach={g(f'update-{b}-domain-reach')} same={g(f'update-{b}-domain-same')}")
    nsame = bool(g("update-netvm-pid-before")) and g("update-newer-pid") == g("update-netvm-pid-before")
    chk("update_proxy_signature_checked.good-newer-bundle-accepted-after-the-refusals", g("update-good-rc") == "0" and g("update-newer-rc") == "0" and nsame and g("update-newer-domain-reach") == "yes", f"rc={g('update-newer-rc')} samevm={nsame} out={g('update-newer-out')}")
    chk("update-spool-only-the-good-bundles", g("spool-verified") == "2" and g("spool-incoming") == "0", f"verified={g('spool-verified')} incoming={g('spool-incoming')}")
    chk("update-spool-content", "pkgs/a.gpkg.tar" in (g("spool-files") or "") and "Packages" in (g("spool-files") or ""), g("spool-files"))
    want = open(os.path.join(bundles, "a.sha256")).read().strip() if os.path.exists(os.path.join(bundles, "a.sha256")) else None
    chk("update-spool-hash-matches-the-signed-manifest", want is not None and g("spool-hash") == want, f"{g('spool-hash')} vs {want}")
# --- hostile net VM
if phase("crash"):
    chk("netvm_crash_contained.crash-restarted", num("crash-restarts", 0) >= 1 and re.search(r"QEMU exited|guest kernel panic", g("crash-last") or "") is not None and "hung" not in (g("crash-last") or ""), f"{g('crash-restarts')} {g('crash-last')}")
    chk("netvm_crash_contained.crash-domain-untouched", g("crash-domain-untouched") == "yes", g("crash-domain-untouched"))
if phase("hang"):
    chk("netvm_crash_contained.hang-killed-and-restarted", num("hang-restarted", 0) >= 1 and "hung" in (g("hang-last") or ""), f"{g('hang-restarted')} {g('hang-last')}")
    chk("netvm_crash_contained.hang-domain-untouched", g("hang-domain-untouched") == "yes", g("hang-domain-untouched"))
if phase("frames"):
    chk("netvm_crash_contained.spoofed-mac-dropped-on-the-host", num("nft-drop_spoofed_mac", 0) >= 20, g("nft-drop_spoofed_mac"))
    chk("netvm_crash_contained.vlan-tagged-dropped-on-the-host", num("nft-drop_vlan", 0) >= 20, g("nft-drop_vlan"))
    # 20 STP + 20 LLDP frames were sent. A Linux bridge never forwards link-local control frames (01:80:c2:00:00:0x) at all; at least one of the two kinds
    # still passes the table's hook and must be dropped there, and no domain may receive either (the sniffers below)
    chk("netvm_crash_contained.non-ip-ethertypes-dropped-on-the-host", num("nft-drop_ethertype", 0) >= 20, g("nft-drop_ethertype"))
    sn = rep.get("domain-w1-sniff", []) + rep.get("domain-u1-sniff", [])
    def total(key):
        return sum(int(m.group(1)) for l in sn for m in [re.search(rf"\b{key}=(\d+)", l)] if m)
    chk("netvm_crash_contained.domains-never-received-a-hostile-frame", sn and total("spoof") == 0 and total("m_vlan") == 0 and total("m_stp") == 0 and total("m_lldp") == 0, f"spoof={total('spoof')} vlan={total('m_vlan')} stp={total('m_stp')} lldp={total('m_lldp')}")
    chk("legitimate-frames-still-pass", total("m_arp") + total("m_ip") > 0, f"arp={total('m_arp')} ip={total('m_ip')}")
    chk("netvm_crash_contained.frames-domain-untouched", g("frames-domain-untouched") == "yes", g("frames-domain-untouched"))
if phase("hostvsock"):
    probes = rep.get("netvm-probe", [])
    chk("netvm_crash_contained.vsock-probes-ran", len(probes) >= 9, len(probes))
    # positive control: the one port the host DOES offer to the net VM (4040) connects, so a "refused" on the others is the host's answer and not a
    # dead vsock path; every other port must answer with a refusal, never CONNECTED
    ctl = [p for p in probes if "vsock-probe|4040 " in p]
    others = [p for p in probes if "vsock-probe|4040 " not in p]
    chk("netvm_crash_contained.vsock-control-4040-connects", len(ctl) == 1 and "CONNECTED" in ctl[0], "; ".join(ctl))
    chk("netvm_crash_contained.host-offers-no-other-vsock-port", len(others) >= 8 and not any("CONNECTED" in p for p in others), "; ".join(others))
    chk("netvm_crash_contained.garbage-and-unsigned-pushes-refused", len([v for v in rep.get("netvm-push-verdict", []) if "ERR" in v]) >= 2 and g("hostvsock-spool-changed") == "no", f"{rep.get('netvm-push-verdict')} changed={g('hostvsock-spool-changed')}")
    chk("netvm_crash_contained.hostvsock-domain-untouched", g("hostvsock-domain-untouched") == "yes", g("hostvsock-domain-untouched"))
if phase("flood"):
    chk("netvm_crash_contained.flood-host-keeps-running", num("flood-host-10s-took-ms") < 15000 and g("flood-status-fresh") == "yes", f"{g('flood-host-10s-took-ms')}ms fresh={g('flood-status-fresh')}")
    chk("netvm_crash_contained.flood-domain-untouched", g("flood-domain-untouched") == "yes", g("flood-domain-untouched"))
if phase("loop"):
    chk("netvm_crash_contained.reboot-loop-ends-failed-and-stays-down", g("loop-state") == "failed" and g("loop-netvm-json") == "absent" and g("loop-ports") == "0", f"{g('loop-state')} {g('loop-netvm-json')} ports={g('loop-ports')}")
    chk("netvm_crash_contained.bridges-and-domains-survive-the-loop", num("loop-bridges") == 2 and g("loop-domain-untouched") == "yes", f"bridges={g('loop-bridges')} {g('loop-domain-untouched')}")
    chk("fail-closed-no-uplink-no-host-route", num("loop-domain-reach-lost") >= 1 and g("loop-host-routes") == "0" and g("loop-host-forwarding") == "0", f"lost={g('loop-domain-reach-lost')} routes={g('loop-host-routes')} fwd={g('loop-host-forwarding')}")
    chk("netvm_crash_contained.restart-gives-the-network-back-without-touching-the-domain", g("recovery-domain-online") == "yes" and g("recovery-domain-untouched") == "yes", f"{g('recovery-domain-online')} {g('recovery-domain-untouched')}")
ok = all(c["ok"] for c in checks)
json.dump({"ok": ok, "steps": steps, "secs": round(time.time() - t0), "checks": checks, "report": rep}, open(os.path.join(out, "result.json"), "w"), indent=1)
for c in checks: print(("PASS " if c["ok"] else "FAIL ") + c["name"] + (f"  [{c['detail']}]" if not c["ok"] or len(sys.argv) > 6 else ""))
print("RESULT", "PASS" if ok else "FAIL", f"({sum(c['ok'] for c in checks)}/{len(checks)})")
sys.exit(0 if ok else 1)
