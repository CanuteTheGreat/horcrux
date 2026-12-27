# The Occlumency host kernel: what is built, booted and counted

M1 shipped the hardened kernel fragment
(`gentoo/sys-kernel/horcrux-occlumency-kconfig/files/occlumency.config`) but only compared it as text. Since
M2 (net VM lane) CI **builds a kernel with it and boots it** with both of Horcrux's inits, and measures the
size of what was compiled. Workflow: `.forgejo/workflows/occlumency-kernel.yml` (kvm-x86_64 lane).

## The number

Measured on the reference build (kernel.org 6.18.71, pinned by hash in `tools/kernel/kernel.pin`):

| | files | lines of code |
|---|---|---|
| built in (runs at the host's privilege) | 1,725 | **1,049,974** |
| loadable modules | 32 | 30,619 |

Counting rules (`tools/kernel/loc.py`): the `.c`/`.S` file of every object that went into `vmlinux.a`, and of every
other compiled `.ko` object; code lines = not blank, not comment (own counter, no `cloc`). Only files that are in the pristine kernel.org tarball are counted:
the 7 sources the build generates (vdso image, cpu capflags, ASN.1 tables) depend on the compiler and are left out, so the same number comes out on every build host
(checked with gcc 13.3 and gcc 15.2, two builds each). **Headers are not counted** either, so the true figure is somewhat higher. The config has about 995 options set
(990 to 996 depending on the compiler's feature tests; not published as a checked number),
of which the fragment (73 lines with comments) fixes the security-relevant ones; every option line of the fragment, the base
and the netless overlay (173 in all) is checked against the built `.config` (`tools/kernel/check-fragment.py`, "m" is satisfied by "y", "is not set" by absent).
The published file `docs/occlumency-kernel-count.json` is compared with the number each CI run measures, and the
job fails when they differ.

**What this number is not.**

* It is the *reference* build: `allnoconfig` + `tools/kernel/base.config` (what the lab VM and the net VM need:
  virtio, vsock, nftables, IOMMU, ext4, KVM) + the hardened fragment + the "netless" overlay (no network drivers).
  A distribution kernel (Gentoo dist-kernel with the fragment merged) is much bigger because it carries drivers for
  all hardware. The size of the kernel a real host runs depends on its hardware; measure it with `tools/kernel/loc.py`.
* The Linux kernel is 10^6 lines here, not 10^5: it is **not** a small TCB. The design says so (host kernel in the
  TCB, "isolation: KVM, host kernel in TCB"). The number is published so that nobody quotes a paper instead.
* The code reachable from a guest is a subset of it; this count does not say which subset.

## What boots

`tools/kernel/make-rootfs.sh` turns the current Gentoo stage3 of each init (OpenRC and systemd) into an ext4 root;
`tools/kernel/boot-test.py` boots the built kernel on it under QEMU/KVM with an emulated Intel IOMMU (q35,
`intel-iommu` with interrupt remapping) and one virtio NIC, with the Occlumency command line
(`intel_iommu=on iommu.strict=1 iommu.passthrough=0`). Inside, `tools/kernel/guest-check.sh` reports and the test
judges, per init:

* PID 1 is the init under test; lockdown is on; the fragment holds in the *running* kernel (`/proc/config.gz`);
* no `/dev/mem`, `/proc/kcore`, kexec, debugfs;
* IOMMU groups exist and interrupt remapping is on;
* the NIC has no hardware network device behind it (the host kernel has no NIC driver), `vfio-claim` (the real
  script of the role) moves it to `vfio-pci`, and still no network device exists.

Honest limits: the NIC is a virtual virtio card, the IOMMU is QEMU's emulation, the userland is a stable stage3
and not an installed Horcrux. This is nested/emulated, not real hardware.
