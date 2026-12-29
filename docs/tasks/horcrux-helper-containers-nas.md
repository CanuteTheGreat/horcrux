# Task: Horcrux without root, last family: containers and NAS (ratchet 563)

Read first: `docs/HORCRUX-PRIVILEGES.md`, the storage landing (`ops/{zfs,lvm,btrfs,ceph,mounts,image}.rs`, `tests/storage_*.rs`) and
`docs/tasks/horcrux-helper-services.md` (it adds `ServiceControl`, which this task uses ~45 times).

This is the largest surface: 563 `Command::new` sites. The way to cut the number is **not** to write 563 typed ops. Most calls repeat a
few shapes; the number falls by changing what is called, in this order of payoff.

## Count by what the call is (`python3 ci/privilege-ratchet.py list containers_nas`)

| shape | sites | how to cut it |
|---|---|---|
| container CLIs: `podman` 39, `docker` 34, `incus` 9, `lxc` 9, `cli` 24, `runtime` 3, `lxc-info` 3 (about 120) | ~120 | **Use the engine's own API instead of its CLI.** Podman and Docker both serve a REST API on a unix socket (`/run/podman/podman.sock`, `/var/run/docker.sock`), Incus/LXD on `/var/lib/incus/unix.socket`. One typed API client per engine (the repo already has the `docker` API integration, `docs/DOCKER_API_INTEGRATION.md`) removes every `Command::new` of those four programs: the call count goes from ~120 to 0, and arguments become JSON fields that are checked, not strings. **The privilege point:** access to the Docker socket is root-equivalent (anyone who can create a container can bind-mount `/`). So the socket is not handed to the API user. Two choices, in order of preference: (a) Podman **rootless** under a dedicated `horcrux-ct` account (no root at all; its socket belongs to that account); (b) the helper owns the engine socket and exposes a typed `ContainerCreate/Start/Stop/Remove/Exec/Logs` op set that refuses `privileged`, host namespaces, device and capability adds, and host bind mounts outside policy roots, and only touches containers that carry the label `horcrux.managed=1` (the same mark rule as ZFS). |
| `systemctl` 27, `rc-service` 18, `rc-update` 3, `pkill` 6, `pgrep` 6, `kill` 3 (~60) | ~60 | `ServiceControl` from the services task (units/services from a policy enum; one op, one code path for systemd and OpenRC). pgrep/pkill/kill: replaced by service control or by pidfiles the helper owns. |
| NAS config and user tools: `smbpasswd` 10, `usermod` 9, `groupadd` 3, `setfacl` 7, `chown` 7, `chmod` 8, `htpasswd` 4, `exportfs` 4, `nginx` 4, `openssl` 3, `cp` 4 (~65) | ~65 | Collapse into **three** ops: `NasUser{add|remove|setpw|group_member}` limited to accounts with the prefix/group `horcrux-nas`; `PathAcl{path, owner, group, mode, acl}` limited to paths below policy `nas_roots` (never `/`, `/etc`, `/var/lib/horcrux`); `ConfigInstall{service enum, rendered text}` writing `/etc/samba/horcrux.d/*.conf`-style include files only (the NAS crate renders, the helper validates syntax with the service's own checker, e.g. `testparm -s`, `exportfs` parse, and installs atomically). The `chmod`/`chown`/`cp` sites become `std::fs` calls inside the helper op, not spawns. |
| ZFS from the NAS crate: `zfs` 35, `zpool` 11, `btrfs` 6 (~52) | ~52 | The storage ops already exist (`zfs_snapshot`, `zfs_send_to_file`, `zfs_set_compression`, quotas via a new `ZfsSetQuota{dataset, quota|refquota|userquota}` limited to marked datasets, `ZfsQuery`). Most NAS sites are quota/snapshot/replication/list calls: convert, do not invent. `zpool create` on whole disks is the one new dangerous op: **disk guard first** (see below). |
| iSCSI/SAN targets: `targetcli` 16, `tgtadm` 13 (~29, plus `horcrux-nas/iscsi.rs` 45 wrappers) | ~45 | The SAN fork's typed target ops (storage landing) cover targetcli backstores on managed paths; `tgtadm` is a second backend: pick targetcli only and drop `tgtadm`, or write the same op for it. |
| AD / LDAP / Kerberos (`active_directory.rs` 50, `ldap_server.rs` 16, `kerberos.rs` 15, `ldap.rs` 12, `wbinfo` 15, `net` 12, `kinit` 5, `ktutil` 4, `klist` 3, `ldapsearch` 3, `getent` 3: ~140) | ~140 | Split by privilege: **queries** (`wbinfo -u`, `klist`, `getent`, `ldapsearch`, `net ads info`) are unprivileged: they stay as API-user calls but go through ONE probe function with a fixed program list (counted once). **Changes** (`net ads join`, `kinit` with the admin password, `ktutil` keytab writes, ldap server config) become `DirectoryJoin{...}`, `KeytabInstall{...}` with the password passed on a pipe, never an argument, and keytabs written root-owned 0600 in a root-owned directory. Consider dropping the embedded LDAP *server* management (16 sites) if the product only needs the client. |
| container state (CRIU save/restore `savestate.rs` 31, `transfer.rs` 31, `volume.rs` 8, `image.rs` 10, `stack.rs` 5: ~85) | ~85 | `savestate` is `criu`/engine checkpoint calls: with the engine API (row 1) it is one REST call each; `transfer.rs` is tar/ssh/rsync of a container root: the typed backup ops (archive/extract, storage landing) plus API-user ssh. `volume.rs` -> existing storage ops. |
| the rest: `sh -c` 12, `which` 9, `sudo` 3, `smartctl` 3, `nice`/`ionice`, ... (~40) | ~40 | `which` -> a Rust PATH lookup (no spawn); `sudo` -> delete (the API is not root; the helper is the one path); `sh -c` -> never; `smartctl` -> typed read-only `DiskHealth{device}` limited to policy disks. |

Expected result: containers_nas **563 -> about 30** (the probe function, the unprivileged queries, a few engine bootstraps), each
remaining site listed with its reason in `docs/HORCRUX-PRIVILEGES.md`.

## Disk guard (the part that cannot be skipped)
No storage-family code wipes or partitions a disk today; `zpool create` (NAS pools) and the SAN `vgcreate` are the first callers.
Before any op that writes to a whole disk exists, write `own::disk_guard(ctx, dev)`: the device is on the policy list
(`pool_devices`), is a block device, is not the disk behind `/`, `/boot`, `/boot/efi` or any mounted partition, has no holders
(device-mapper, md), is not a member of an active ZFS pool (`zpool status -P`), LVM PV or md array, is not swap, is not in the
running-VM ledger, and has **no existing signature** (`wipefs -n` empty) unless the helper itself recorded it (a root-owned record,
like the disk-owner records). Test with loop devices and a fake sysfs, including "the system pool's disk", "a disk with a mounted
partition", "a disk another product's LVM/ZFS uses" and "a disk with an unknown filesystem": all refused, nothing written.
(Encryption: LUKS keys live in a root-owned directory the helper reads; a `LuksOpen{device, keyname}` op never takes a key on the
wire.)

## Steps
1. Engine API client (Docker, Podman, Incus) in `horcrux-container` + decision (a) rootless podman / (b) helper-owned socket with
   typed container ops; tests against the engines' own API in a container (rw-man-03 for x86; arm64 hosts for the rest).
2. `ConfigInstall`, `NasUser`, `PathAcl`, `ZfsSetQuota`; NAS crate rewritten to call them; NAS ZFS sites onto existing ops.
3. Disk guard and `ZpoolCreate`/`DiskWipe` with the loop-device hostile tests.
4. Directory services (AD/LDAP/Kerberos) split into probe + typed changes.
5. Container state (savestate/transfer/volume/image/stack) onto the engine API and the storage/backup ops.
6. Real end-to-end runs on OpenRC and systemd, new and upgraded install, switch off and on; with the services task done, flip the
   switch to **on by default** in the packages (deploy units, policy defaults, postinst `adopt`, the upgrade note) as the last landing.

## Done when
containers_nas <= 30 in `ci/privilege-ratchet.json`, services <= 10, vm and network at their documented floors, every hostile test
green, the switch on by default in the deploy files, and the e2e green on both init systems for new and upgraded installs.
