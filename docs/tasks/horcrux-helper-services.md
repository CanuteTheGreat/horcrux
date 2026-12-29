# Task: Horcrux without root, next family: services (ratchet 117)

Read first: `docs/HORCRUX-PRIVILEGES.md` (design, families, the owner-record and mark rules), the storage landing
(`crates/horcrux-helper/src/ops/{zfs,lvm,btrfs,ceph,mounts,image}.rs`, `tests/storage_*.rs`) for the style every op follows.

Owner rule: least rights by default. The switch (`HORCRUX_HELPER=on`) stays OFF until this task and the containers/NAS task are
done; this task is the first of the two that make it the default.

## What is left (`python3 ci/privilege-ratchet.py list services`, 117 sites, counted with the strict scanner)

| group | sites | what they do today | plan |
|---|---|---|---|
| NAS handlers in the API (`app/nas_handlers.rs` 18, part of `api/mod.rs` 11) | ~29 | zfs/zpool/mount calls made by the HTTP handlers instead of the NAS crate | route through the existing storage ops (`zfs_*`, `zpool_*`, `mount`); the handlers become one-line calls. Most disappear without a new op. |
| cluster: corosync (6), fencing (5), migration (3), block_migration (4), arch (1) | 19 | `corosync-quorumtool`/`cfgtool` (read-only), fence agents (`ipmitool`, `snmpset`, `virsh`), `ssh`/`qemu-img`/`zfs send` for migration | read-only corosync queries: a typed `ClusterQuery` (fixed verbs, text returned); fencing: typed `FenceAction{agent enum, target}` with the credentials in a root-owned file the helper reads (the API never passes a secret on a command line); migration: `ssh` stays an API-user call with the API's own key (the helper must never use or hold the API's ssh identity); the local halves (`qemu-img`, `zfs send` to a file or fd) are already ops. |
| monitoring (7+1) | 8 | `ipmitool`, `snmpget`, `dmesg`, `df`, `uname`, `logger` | `df`, `uname` become `statvfs`/`uname(2)` in Rust (no spawn). `dmesg`: typed read-only `KernelLog{lines}`. `ipmitool`/`snmp*`: unprivileged network clients (SNMP) or `/dev/ipmi0` (typed `IpmiQuery`, sensors only). `logger` becomes `syslog(3)`. |
| `api/host_net.rs` 3, `mgmt_net.rs` 3, `net_dhcp.rs` 2 | 8 | `ip`, `bridge` on the host | the network family ops (`bridge_*`, `link_*`, `route_default_set`) plus the new OVS/VXLAN ops. |
| adopt / import / import_cleanup / libvirt_import / vm_import / source / vmscan (~21) | 21 | `virsh`, `qemu-img`, `tar`, `mount` of foreign disks (vmscan mounts guest disks read-only to scan them) | `qemu-img` and `tar` become the image/backup ops; `virsh` is a client of libvirt's socket (group access, not root: stays, listed); vmscan: typed `ScanMount{image, ro}` that mounts only through a `nbd`/loop device the helper makes, `ro,nosuid,nodev,noexec`, below a scan root. |
| `auth/sysgroups.rs` 2, `wbinfo` (4), `net` (4), `klist` (3) | ~13 | `gpasswd`, `userdel`, Samba/Kerberos probes | `wbinfo`/`klist`/`net ... info` are read-only and unprivileged: they run as the API user and stay, but through ONE probe function with a fixed program list (one counted site). `gpasswd`/`userdel`: typed `SysGroupMember{group, user, add}` limited to groups named `horcrux-*`. |
| `systemctl` (2), `reboot` (1), `pkill`-like | ~5 | restart services, reboot the host | typed `ServiceControl{unit: enum from policy `services`, verb: start|stop|restart|reload|status}` and `HostPower{reboot}` (refused while a policy flag `allow_reboot` is off). `ServiceControl` is shared with the containers/NAS task (it needs it for 45 sites). |
| the rest (generic runners `bin`, `cmd`, `program`, `argv[0]`: ~25) | 25 | each is a wrapper that runs a configured tool | find the callers; a wrapper that only runs probes with a fixed list collapses to one counted site; the others get the typed op of their tool. |

Target after this task: **services <= 10** (each remaining site named in `docs/HORCRUX-PRIVILEGES.md` with its reason: unprivileged
by nature, or needs the API user's own identity such as its ssh key).

## Steps (each its own branch and landing, rebase only on origin/main, one full CI run per landing at the end)

1. `ServiceControl` and `HostPower` ops + policy `services` allow-list + hostile tests (a taken-over API cannot stop `sshd`,
   `horcrux-helperd` itself, or any unit not listed; no `--now`/`--force`; unit names are an enum from policy, not a string).
2. The handlers and the NAS-handler sites: move to existing ops; read-only queries (`ClusterQuery`, `KernelLog`, `IpmiQuery`).
3. Cluster fencing and migration halves; `SysGroupMember`; `ScanMount`.
4. Probe collapse: one `unprivileged_probe` function with a fixed program list and its own test that lists every program (so a new
   program is a visible diff).
5. Real run: the e2e of the storage landing extended with a service restart and a fence dry-run, systemd and OpenRC, new and
   upgraded install, switch off and on (`horcrux-api/tests/helper_storage_init_e2e.sh` shows the harness).
6. Ratchet written lower with each landing; `docs/HORCRUX-PRIVILEGES.md` family table and "what stays" list updated.

## Hostile cases to write for exactly this family
A taken-over API asks for: a restart of a unit that is not listed; a reboot while `allow_reboot` is off; fencing of a node that is
not in the cluster file; a group change on `root`, `wheel`, `sudo`, `docker`; a scan mount of a path that is not an image below the
scan root, or without `ro`; a kernel-log or IPMI request with a verb that is not in the enum. Each must be refused and the fake tool's
log must be empty.

## Done when
`proof.json`-style facts: services count <= 10 in `ci/privilege-ratchet.json`, all hostile tests green, OpenRC and systemd runs with
the switch on and off, new and upgraded install, nothing changed with the switch off.
