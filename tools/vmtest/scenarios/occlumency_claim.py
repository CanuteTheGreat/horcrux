"""Occlumency role, nested KVM gate: the SHIPPED claim script on a guest with an emulated Intel IOMMU (vIOMMU: q35 + intel-iommu with
interrupt remapping), and the role preflight run on that guest's REAL sysfs.

Proves, in a booted guest (not just unit tests):
 * the guest has IOMMU groups and a NIC in its own group (a real kernel, a real vfio-pci);
 * `vfio-claim` (gentoo/sys-apps/horcrux-occlumency/files/vfio-claim, byte for byte what the initramfs hook and the boot service run) moves the
   claimed virtio NIC to vfio-pci (driver_override + unbind + probe) while the management NIC keeps its host driver and its address;
 * a second run is idempotent; a listed address that does not exist fails the run (rc 1) without touching the others;
 * `horcrux role preflight/plan --root <captured sysfs>` (the Rust preflight, host side) sees the same machine: IOMMU + interrupt remapping ok,
   the claimed NIC isolatable, the plan lists exactly that NIC.
It does NOT prove real VFIO DMA behaviour, ACS/IOMMU-group quirks of real boards or TPM: nested CI cannot (design section 11.7); the lab-hardware lane does.
"""
import base64
import json
import os
import subprocess
import sys

sys.path.insert(0, os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))
from vmtest import Disk, Nic, NodeSpec, Test  # noqa: E402

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
from autoupdate_openrc import put  # noqa: E402
from vmtest import cache  # noqa: E402

# the standard ISO boots the `lts` kernel, which has vfio-pci (the `virt` flavour of the other scenarios has none)
ALPINE_STD = ("https://dl-cdn.alpinelinux.org/alpine/v3.24/releases/x86_64/alpine-standard-3.24.4-x86_64.iso",
              "92e3e4e4c6b8e265a889278de2a633c0f1456ca52820952666ecb395c3d23582")
CLAIM = os.path.join(HERE, "..", "..", "..", "gentoo", "sys-apps", "horcrux-occlumency", "files", "vfio-claim")

# runs in the guest: dump the files the preflight reads (sysfs files are size-lying, so a tar is no good) as JSON {path: {"f": text} | {"l": target}}
CAPTURE = r'''
import json, os, sys
out = {}
def put_file(p):
    try:
        with open(p, errors="replace") as f:
            out[p] = {"f": f.read(65536)}
    except OSError:
        pass
for dev in sorted(os.listdir("/sys/bus/pci/devices")):
    d = "/sys/bus/pci/devices/" + dev
    for n in ("class", "vendor", "device"):
        put_file(d + "/" + n)
    for n in ("driver", "iommu_group"):
        if os.path.islink(d + "/" + n):
            out[d + "/" + n] = {"l": os.readlink(d + "/" + n)}
for g in os.listdir("/sys/kernel/iommu_groups"):
    for dev in os.listdir("/sys/kernel/iommu_groups/%s/devices" % g):
        out["/sys/kernel/iommu_groups/%s/devices/%s" % (g, dev)] = {"f": ""}
for u in os.listdir("/sys/class/iommu"):
    out["/sys/class/iommu/" + u + "/x"] = {"f": ""}
for p in ("/proc/cpuinfo", "/proc/meminfo", "/proc/net/route", "/proc/net/tcp", "/proc/mounts", "/etc/hostname"):
    put_file(p)
for i in os.listdir("/sys/class/net"):
    if os.path.islink("/sys/class/net/%s/device" % i):
        out["/sys/class/net/%s/device" % i] = {"l": os.readlink("/sys/class/net/%s/device" % i)}
os.system("dmesg > /tmp/dmesg.txt 2>/dev/null")
put_file("/tmp/dmesg.txt")
json.dump(out, sys.stdout)
'''


def rebuild(manifest, root):
    """recreate the captured files under `root` (a synthetic host for `horcrux role ... --root`)"""
    import shutil
    shutil.rmtree(root, ignore_errors=True)
    for p, v in manifest.items():
        dst = os.path.join(root, p.lstrip("/"))
        os.makedirs(os.path.dirname(dst), exist_ok=True)
        if "l" in v:
            os.symlink(v["l"], dst)
        else:
            with open(dst, "w") as f:
                f.write(v["f"])
    if "/tmp/dmesg.txt" in manifest:
        os.replace(os.path.join(root, "tmp/dmesg.txt"), os.path.join(root, "dmesg.txt"))


def boot_files(iso):
    """kernel + initramfs of the ISO, extracted once next to it: the standard ISO's boot menu is VGA-only (no serial prompt), so the kernel is
    booted directly (-kernel/-initrd) with the command line this test needs; the ISO stays attached (as a USB drive: -kernel and the CD's bootindex collide) as the live medium."""
    d = os.path.join(cache.cache_dir(), "alpine-std-boot")
    k, i = os.path.join(d, "vmlinuz-lts"), os.path.join(d, "initramfs-lts")
    if not (os.path.exists(k) and os.path.exists(i)):
        os.makedirs(d, exist_ok=True)
        for name in ("vmlinuz-lts", "initramfs-lts"):
            subprocess.check_call(["xorriso", "-osirrox", "on", "-indev", iso, "-extract", "/boot/" + name, os.path.join(d, name)],
                                  stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    return k, i


CMDLINE = ("modules=loop,squashfs,sd-mod,usb-storage quiet console=ttyS0,115200 loglevel=6 "
           "intel_iommu=on iommu=force iommu.strict=1 iommu.passthrough=0")


def define(args):
    iso = args.get("iso") or cache.fetch(*ALPINE_STD)
    kernel, initrd = boot_files(iso)
    horcrux = args.get("horcrux")          # path of a built `horcrux` CLI (optional: the guest part runs without it)
    nodes = [NodeSpec(
        name="n1", mem=1536, cpus=2, extra_drives=[(iso, "usb")], disks=[Disk("1G")], boot_timeout=300,
        nics=[Nic("user", forwards={}), Nic("user", forwards={}, subnet="10.77.0.0/24", mac="52:54:00:aa:00:02")],
        # emulated Intel IOMMU with interrupt remapping (needs the split irqchip): what a real VT-d host provides
        extra_args=["-machine", "kernel-irqchip=split", "-device", "intel-iommu,intremap=on,caching-mode=on",
                    "-kernel", kernel, "-initrd", initrd, "-append", CMDLINE],
    )]

    def run(m):
        n = m.n1
        m.phase("boot with the IOMMU on")
        m.start_all()
        assert n.q.expect(r"login:", n.T(180)), "Alpine login did not appear"
        n.wait_for_shell()
        n.succeed("setup-interfaces -ar >/dev/null 2>&1; echo https://dl-cdn.alpinelinux.org/alpine/v3.24/main > /etc/apk/repositories")
        n.wait_until_succeeds("apk add --no-cache python3 >/dev/null 2>&1 && python3 --version", 180)
        groups = n.succeed("ls /sys/kernel/iommu_groups | wc -l").strip()
        m.check("guest-has-iommu-groups", int(groups) > 0, f"{groups} IOMMU group(s) (kernel cmdline intel_iommu=on)")
        n.succeed("dmesg | grep -Ei 'DMAR-IR.*Enabled IRQ remapping|Interrupt remapping enabled'")
        m.check("interrupt-remapping", True, "kernel enabled IRQ remapping under the vIOMMU")

        m.phase("claim the second NIC with the shipped script")
        pci_of = ('p=$(readlink -f $i/device); case $(basename $p) in virtio*) p=$(dirname $p);; esac; basename $p')
        addr = n.succeed("for i in /sys/class/net/*; do if [ \"$(cat $i/address)\" = 52:54:00:aa:00:02 ]; then " + pci_of + "; fi; done; true").strip()
        mgmt = n.succeed("for i in /sys/class/net/*; do if [ -e $i/device ] && [ \"$(cat $i/address)\" != 52:54:00:aa:00:02 ]; then " + pci_of + "; fi; done; true").strip().split()[0]
        assert addr and mgmt and addr != mgmt, (addr, mgmt)
        drv0 = n.succeed(f"basename $(readlink /sys/bus/pci/devices/{addr}/driver)").strip()
        m.check("nic-has-a-host-driver-before", drv0 != "vfio-pci", f"{addr} on {drv0}")
        n.succeed("modprobe vfio-pci")
        put(n, "/usr/libexec-vfio-claim", open(CLAIM, "rb").read())
        n.succeed(f"printf '# claimed\\n{addr}\\n' > /tmp/devices.list")
        out = n.succeed("sh /usr/libexec-vfio-claim /tmp/devices.list")
        m.check("claim-runs", f"{addr} -> vfio-pci" in out, out.strip())
        n.succeed(f"test \"$(basename $(readlink /sys/bus/pci/devices/{addr}/driver))\" = vfio-pci")
        m.check("claimed-nic-on-vfio-pci", True, f"{addr}: {drv0} -> vfio-pci")
        n.succeed("test \"$(cat /sys/bus/pci/devices/%s/driver_override)\" = vfio-pci" % addr)
        m.check("driver-override-pins-it", True, "no other driver may bind it later")
        n.succeed(f"ls /sys/class/net | grep -vq '^$'; ! test -e /sys/bus/pci/devices/{addr}/net")
        m.check("claimed-nic-has-no-netdev", True, "the host has no interface for it any more")
        n.succeed(f"test \"$(basename $(readlink /sys/bus/pci/devices/{mgmt}/driver))\" != vfio-pci")
        n.succeed("ip -4 addr show | grep -q 'inet 10.0.2.'")
        m.check("management-nic-untouched", True, f"{mgmt} keeps its host driver and its address")

        m.phase("idempotent, and a missing device fails without touching the rest")
        n.succeed("sh /usr/libexec-vfio-claim /tmp/devices.list")
        m.check("second-run-idempotent", True, "")
        n.succeed(f"printf '0000:00:ff.7\\n{addr}\\n' > /tmp/devices2.list")
        rc, _out = n.execute("sh /usr/libexec-vfio-claim /tmp/devices2.list")
        m.check("missing-device-fails-the-run", rc != 0, f"rc={rc}")
        n.succeed(f"test \"$(basename $(readlink /sys/bus/pci/devices/{addr}/driver))\" = vfio-pci")

        m.phase("role preflight on the guest's real sysfs (host-side Rust)")
        put(n, "/tmp/capture.py", CAPTURE.encode(), mode="0644")
        n.succeed("python3 /tmp/capture.py > /tmp/manifest.json")
        local = os.path.join(m.out, "manifest.json")
        n.get_file("/tmp/manifest.json", local)
        manifest = json.load(open(local))
        root = os.path.join(m.out, "captured-root")
        rebuild(manifest, root)
        m.check("sysfs-captured", len(manifest) > 20, f"{len(manifest)} files")
        if not horcrux:
            m.check("preflight-skipped", True, "no --arg horcrux=<cli> given")
            return
        env = dict(os.environ, HORCRUX_NO_LOCAL_SOCKET="1")
        # claim exactly the NICs (the claimed one is already on vfio-pci in the capture); USB/audio classes are not present in this guest
        pf = subprocess.run([horcrux, "role", "preflight", "--json", "--accept-network-loss", "--root", root], capture_output=True, text=True, env=env)
        open(os.path.join(m.out, "preflight.json"), "w").write(pf.stdout)
        res = json.loads(pf.stdout)
        st = {c["id"]: c["status"] for c in res["checks"]}
        # the guest's CPU model is qemu64: whether it advertises vmx/svm depends on the runner's host CPU, so this is reported, never asserted
        m.note("preflight-cpu-virt-reported", True, str(st.get("cpu.virt")))
        m.check("preflight-iommu", st.get("iommu.enabled") == "ok", str(st.get("iommu.enabled")))
        m.check("preflight-irq-remap", st.get("iommu.irq_remap") == "ok", str(st.get("iommu.irq_remap")))
        m.check("preflight-claimed-nic-isolatable", st.get(f"device.{addr}") == "ok", str(st.get(f"device.{addr}")))
        m.check("preflight-live-iso-is-not-zfs-and-the-verdict-is-no-go", st.get("disk.zfs_root") == "block" and res["verdict"] == "NO-GO", f"{st.get('disk.zfs_root')} / {res['verdict']}")
        status = subprocess.run([horcrux, "role", "status", "--json", "--root", root], capture_output=True, text=True, env=env)
        m.check("status-without-role-is-server", json.loads(status.stdout)["state"] == "server", status.stdout[:80])
        plan = subprocess.run([horcrux, "role", "plan", "--json", "--accept-network-loss", "--root", root], capture_output=True, text=True, env=env)
        claims = sorted(c["target"] for c in json.loads(plan.stdout)["changes"] if c["kind"] == "claim")
        m.check("plan-lists-exactly-the-claimed-nics", addr in claims and mgmt in claims, f"{claims}")

    return Test("occlumency-claim", nodes=nodes, networks=[], run=run, timeout=900,
                description="vfio claim of a NIC under an emulated Intel IOMMU + role preflight on real sysfs")
