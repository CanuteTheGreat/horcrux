# Horcrux host watchdog

Horcrux core enables `horcrux-watchdog` on new and upgraded Gentoo servers and
desktops. It uses an existing hardware watchdog when available and tries
iTCO, sp5100 and i6300esb before falling back to softdog. Softdog can recover
some stalls while the kernel is still running. A hardware timer can also
reset a machine whose kernel has stopped executing.

The daemon opens the device after the first successful health check and sets
a 90-second timer. A feed requires a new successful synchronous 4 KiB write
on the root filesystem and a successful local manager liveness response.
The daemon uses `/.horcrux-watchdog` regardless of where `/var` is mounted.
Leave synchronous writes enabled on the root dataset. A delayed check gets
no credit after half the watchdog timeout has elapsed. The daemon disarms
the device with magic close on a normal stop. The device must support
disarming and be available for exclusive use.

OpenRC uses `rc-service horcrux-watchdog start` and systemd uses
`systemctl start horcrux-watchdog.service`. Configure either init through
`/etc/conf.d/horcrux-watchdog`. Set `enabled=no` to opt out, `softdog=no` to
require hardware, or set `manager_url` to the manager's configured loopback
HTTP(S) liveness URL if it uses a different listener. For planned manager
maintenance that can exceed the watchdog timeout, stop the service first
and bring it back after the manager is healthy. Assign the device exclusively
to the daemon. On systemd this means leaving PID 1's `RuntimeWatchdogSec`
at zero when the Horcrux service owns the device. On OpenRC the old
`hw-watchdog` loader, if present, only loads the driver.

Check `state` and `timeout` in `/sys/class/watchdog/watchdog0/` and sample
`wdctl /dev/watchdog0` across several probe intervals. The active device
reports a repeating countdown if its driver supports reading time left.
Core also enables kernel panics on oopses, soft lockups and tasks stuck for
180 seconds, with a 10-second panic reboot delay. Site overrides belong in
a site-managed `/etc/sysctl.d/` file. Set `panic_sysctls=no` when
using site-managed panic settings. Horcrux skips keys the running kernel
does not expose.

## NVMe power-state stalls

If the kernel reports NVMe I/O timeouts or controller resets on an affected
drive such as Kingston OM8TAP41024K1, set
`nvme_core.default_ps_max_latency_us=0` on the boot entry. This disables
Autonomous Power State Transition (APST) when Linux initializes the controller
and can increase idle power. It applies to all NVMe controllers on that host.

For fresh installs, supply that argument through the installer's extra
kernel command line setting. For Horcrux boot environments add it to
`CMDLINE` in `/etc/horcrux/be.conf` and regenerate the menu with
`horcrux-be grubcfg`. For a conventional GRUB install add it to
`GRUB_CMDLINE_LINUX` and use the Horcrux kernel hook to refresh the boot menu.
For a systemd-boot Type #1 entry add it to `options` on the ESP and carry it
forward when replacing kernel entries. Verify that the parameter is present
after the next scheduled boot.

A sysfs write to the global module parameter applies to new controllers.
A per-controller PM QoS change on a live controller may send an NVMe admin
command. On hosts with a suspect root-disk admin queue, apply the boot option
at the next authorized reboot. Leave PCIe ASPM unchanged unless there is
separate evidence of a link-power issue.

## QEMU proof

Run the `hardware_watchdog.py` scenario through `tools/vmtest`. It verifies
startup gating, repeated feeding, magic close, and an i6300esb reset after
a forced userspace freeze with kernel panic reboot disabled. Keep crash testing inside a
disposable guest.
