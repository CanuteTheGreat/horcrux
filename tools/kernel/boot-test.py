#!/usr/bin/env python3
"""boot-test.py KERNEL ROOT.img FLAVOUR(openrc|systemd) LOGFILE: boot the hardened reference kernel with a Gentoo rootfs under QEMU/KVM with an emulated
Intel IOMMU (q35 + intel-iommu, interrupt remapping) and one virtio NIC, read the `OCC|key|value` report of guest-check.sh from the serial console, and judge it.
Exit 0 only when every expectation holds. This is nested/emulated: it proves the kernel boots and holds its settings, NOT real hardware."""
import json, os, re, subprocess, sys, time

kernel, root, flavour, logf = sys.argv[1:5]
init = {"openrc": "/sbin/init", "systemd": "/lib/systemd/systemd"}[flavour]
cmd = ["qemu-system-x86_64", "-machine", "q35,accel=kvm,kernel-irqchip=split", "-cpu", "host", "-smp", "2", "-m", "1024", "-nographic", "-no-reboot",
       "-device", "intel-iommu,intremap=on,caching-mode=on",
       "-kernel", kernel, "-append", f"console=ttyS0 root=/dev/vda rw init={init} intel_iommu=on iommu.strict=1 iommu.passthrough=0 panic=-1 systemd.log_level=info",
       "-drive", f"file={root},if=none,id=d0,format=raw,snapshot=on", "-device", "virtio-blk-pci,drive=d0",
       "-netdev", "user,id=n0", "-device", "virtio-net-pci,netdev=n0,mac=52:54:00:aa:00:09"]
t0 = time.time()
with open(logf, "wb") as lf:
    p = subprocess.Popen(cmd, stdout=lf, stderr=subprocess.STDOUT, stdin=subprocess.DEVNULL)
    limit = float(os.environ.get("BOOT_IDLE_SECS", "300"))  # no output for this long = stalled (not a total time cap)
    last, size = time.time(), 0
    while p.poll() is None:
        time.sleep(2)
        s = os.path.getsize(logf)
        if s != size: size, last = s, time.time()
        elif time.time() - last > limit:
            p.kill(); print(f"STALL: no console output for {limit}s"); break
txt = open(logf, errors="replace").read().replace("\r", "")
rep = {}
for m in re.finditer(r"OCC\|([\w-]+)\|([^\r\n]*)", txt, re.M):
    rep.setdefault(m.group(1), m.group(2).strip())
want = {
    "init-flavour": lambda v: v == flavour,
    "pid1": lambda v: v == ("systemd" if flavour == "systemd" else "init"),
    "lockdown": lambda v: "[integrity]" in v or "[confidentiality]" in v,
    "fragment-in-running-kernel": lambda v: v == "ok",
    "no-devmem-kcore-kexec-debugfs": lambda v: v == "ok",
    "iommu-groups": lambda v: v.isdigit() and int(v) > 0,
    "irq-remapping": lambda v: v.isdigit() and int(v) > 0,
    "nic-functions": lambda v: v == "1",
    # the host kernel has no NIC driver: the card is bound by nothing, or only by the virtio PCI *transport* (this lab's virtual card);
    # what matters is that no network device exists (next line)
    "nic-driver-bound": lambda v: v.split() in ([], ["virtio-pci"]),
    "netdevs": lambda v: v.split() == [],
    "nic-after-claim": lambda v: v.strip() == "vfio-pci",
    "netdevs-after-claim": lambda v: v.split() == [],
    "done": lambda v: v == flavour,
}
res = {"flavour": flavour, "kernel": rep.get("kernel"), "checks": {}, "secs": round(time.time() - t0)}
for k, f in want.items():
    ok = k in rep and bool(f(rep[k]))
    res["checks"][k] = {"ok": ok, "value": rep.get(k)}
res["ok"] = all(c["ok"] for c in res["checks"].values())
res["report"] = rep
json.dump(res, open(logf + ".json", "w"), indent=1)
for k, c in res["checks"].items():
    print(("PASS " if c["ok"] else "FAIL ") + f"{flavour}: {k} = {c['value']!r}")
print("RESULT", flavour, "PASS" if res["ok"] else "FAIL")
sys.exit(0 if res["ok"] else 1)
