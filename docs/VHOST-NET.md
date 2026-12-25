# vhost-net

Horcrux does not use vhost-net. A virtio NIC runs on QEMU's userspace virtio-net path.

Why: CVE-2026-137688 (QEMU issue 4940). A guest with root, on a virtio-net card backed by vhost-net, can make the
host kernel's vhost worker write into QEMU memory that QEMU has already freed (host code execution is demonstrated by
the reporter). No QEMU release carries the fix yet (2026-12-24). Proxmox VE and libvirt turn vhost-net on by default
for speed, so guests coming from them were exposed there.

## What guarantees it

* `qemu_command` never writes `vhost` on a `-netdev`; `generated_command_line_never_enables_vhost` runs every NIC
  model x attachment x machine x architecture and fails on any `vhost=`/`vhostfd`.
* The importers never copy it: Proxmox `args:` is not carried (the plan row says so when the line names vhost, and
  every virtio `netN` row notes that Proxmox's default vhost-net is dropped); libvirt `<driver name='vhost'>` or no
  driver on a virtio card adds an import warning.
* `vm::vhost_guard` checks the FINAL command line at every start. If any path ever puts vhost on it while the
  installed QEMU is not known to carry the fix, the start still happens (a node must not stop booting guests), a
  warning is logged and `GET /api/vms/:id/isolation` shows it under `vhost_net`.
* `vhost_guard::FIXED_FROM` is `None` until upstream releases the fix; set it to that release (or set
  `HORCRUX_QEMU_VHOST_FIXED=1` on a node whose QEMU package carries the patch, e.g. our `app-emulation/qemu`
  revision) to retire the warning.

Incus/LXD virtual machines are started by Incus/LXD itself, which does set vhost-net for their NICs: that is their QEMU
and their configuration, outside this guard. Keep their QEMU updated (see the advisory watch).

## Later feature: opt-in vhost-net for speed (only with the fixed QEMU)

Proxmox/libvirt use vhost-net because it moves packet copies out of QEMU's main loop. Before offering it:

1. Land the fix in our `app-emulation/qemu` (or wait for the upstream release) and set `FIXED_FROM`.
2. Measure on the fixed build, same host and bridge: iperf3 single and 4-stream TCP, UDP pps with small packets,
   guest-to-guest and guest-to-LAN, userspace virtio-net vs vhost=on with the same queue count. Record the numbers
   in this file (not guessed here: none are measured yet).
3. Then add a per-NIC opt-in setting, off by default, refused while `vhost_guard::has_fix` is false.
