# Horcrux: taking root away from the manager service

Status: family 1 (VM start) is built; family 3 (storage) is built for ZFS, images and the cloud-init seed, network mounts, LVM, BtrFS and Ceph RBD (iSCSI/SAN and backup below); family 2 (network) is built for Linux bridges, VLAN links, taps, default route and the Horcrux nftables tables, and not yet for VXLAN, Open vSwitch, CNI, host routes and nft scripts fed through `-f -` (see below); the service switch is **off by default** until every
family is done. Family 4 is in progress. The live count of what is left is `ci/privilege-ratchet.json`.

## The target

```
 browser / CLI / API clients
          |  HTTPS (443, CAP_NET_BIND_SERVICE only)
 +--------v---------+        /run/horcrux-helper/helper.sock         +------------------------+
 | horcrux-api      |  typed request, one frame, SO_PEERCRED checked | horcrux-helperd (root) |
 | account horcrux  | ---------------------------------------------> | named operations only  |
 | no capabilities  | <--------------------------------------------- | root-owned policy file |
 +------------------+            typed answer                        +-----------+------------+
                                                                                 | setfacl, tap, setsid+setpriv, ip, nft ...
                                                                       QEMU as one account per VM, seccomp
```

* `horcrux-api` runs as its own account (`horcrux`), owns its database, certificates and state, holds no capability except
  binding ports 80/443, and starts no privileged command itself.
* `horcrux-helperd` is a small root daemon (crate `horcrux-helper`, no async runtime, no HTTP, no database, no shell). It
  knows **named operations**, nothing else. A request is one frame: 4-byte length, then one JSON object that deserialises
  straight into a Rust enum (`proto::Op`). There is no "run this command", no argument vector the caller composes, no
  environment, no working directory.
* The helper decides what is allowed from `/etc/horcrux/helper/policy.toml`, a file that must belong to root and not be
  writable by group or others (as must its directory), otherwise the daemon refuses to start. The API's own configuration is
  never consulted, so a taken-over API cannot widen what it may ask for.
* The helper checks who is asking with `SO_PEERCRED`: the API account and root only. The socket is `0660 root:horcrux` in a
  `0750` directory, created closed (umask 0177) and opened to the group afterwards.

A pass-through "run this as root" proxy would be root with extra steps and is not what this is. Each operation below states what it
checks; adding one means adding a variant, its checks, a hostile test and a line here.

## What the helper checks, for every request

1. **Shape** (`proto`): frame at most 64 KiB (the length is checked before the body is read), unknown fields and unknown
   operations refused, version checked, argument counts and lengths bounded, `u32`/`u16` ranges checked. Names are validating
   types: a VM id is `[A-Za-z0-9-]{1,64}` not starting with `-`; an interface name is a Linux interface name; a path is absolute and
   normalised (no `.`, `..`, `//`, trailing `/`, control characters). The parser is fuzzed (`fuzz/fuzz_targets/helper_request.rs`).
2. **Time and load**: a started frame must be complete within 10 s (cut-off and trickling peers are dropped), idle connections
   are closed after 60 s, at most 32 connections, at most one operation at a time per VM.
3. **Paths** (`paths`): below a root of the policy for what it is wanted for; no symbolic link in any component below the root; every
   directory from the root down closed to the API (not owned by it, not group or world writable), so the API cannot swap a component
   between check and use; a regular file or block device at the end (a file with several hard links is not given read-write); device
   nodes only from the policy's list (`/dev/kvm`, `/dev/vfio/*`, `/dev/zvol/**`, ...), resolved to a real node under `/dev`.
4. **Ownership by name**: the helper derives names itself (tap names from the VM id and NIC index, pidfile and log from the VM id)
   and refuses the runtime files of another VM, a file or socket another running VM holds read-write (its ledger), and a
   socket path that exists as anything but a socket.
5. **No root fallback**: what cannot run unprivileged (a Ceph keyring, a 9p share of a host directory, a bridge helper, vhost-net)
   is answered `needs_root` with the reason. The unprivileged API shows the reason; it never retries as root.

Honest limits. The helper does not read the VM database; it keeps its own owner record per disk (family 3) and a taken-over API can create taps on existing bridges. What it cannot do: read or write a host file outside the
roots, get a root process, start anything but a policy-listed QEMU, change a running VM's files, touch another running VM's
resources, or make the helper run a program of its choosing.

## The operation families, in order

| # | family | operations (typed) | status |
|---|---|---|---|
| 1 | **VM start** | `vm_launch`, `vm_stop`, `vm_release`, `vm_forget`, `vm_grant`, `vm_grant_via_socket`, `vm_grant_usb`, `tap_create`, `tap_remove_all` | built |
| 2 | **Network** | `link_*`/`bridge_*` (bridges, ports, VLAN filtering, state, VLAN links), `route_default_set`, `nft` in tables Horcrux owns, `nft_ruleset` (a whole ruleset of a strict shape), `module_load` (a module of the policy's list) | built (links, bridges, routes, nft, `nft_ruleset`, Open vSwitch, VXLAN); 2 calls left, see "every call that is left" |
| 3 | **Storage** | `zfs_volume_create`, `zfs_destroy`, `zfs_snapshot`, `zfs_snapshot_destroy`, `zfs_rollback`, `zfs_clone`, `zfs_volume_resize`, `zfs_set_compression`, `zfs_send_to_file`, `zfs_receive_from_file`, `zpool_scrub`, `zfs_query`, `disk_owner_release`; `image_*`, `cloud_init_iso`, `mount`/`umount`/`show_mount`/`gluster_query`, `lv_*`/`lvm_query`, `btrfs_*`, `rbd_*`/`ceph_query` (see "Family 3 in detail") | built |
| 4 | **Services** | start/stop/restart of a fixed list of units, host time and hostname, package-update trigger, kernel module load from a list, firewall of the host itself | service control and reboot policy implemented |
| 5 | **Containers and NAS** | container runtime calls with the runtime's socket kept root-only (a docker group membership is root), Samba/NFS/targetcli exports on dataset paths | containers: `engine` (below) built; NAS in progress |

Order reasoning: VM start first because it is already separated (`horcrux-isolate` gives every VM its own account; the helper
adds only the part that needs root). Network second because every VM start needs a tap and a bridge. Storage third because
disk creation is what the unprivileged API cannot do next. Services and containers last: they are the largest surface (the
container and NAS code alone has about 560 command call sites) and need the most operation design.

### Family 1 in detail (VM start)

`vm_launch { vm_id, binary, args }`: `binary` must be one of the policy's QEMU binaries; `args` is the final QEMU command line, and
the helper reads it with the same analysis the in-process code always used (`horcrux-isolate::scan`) and checks every path it names
against rule 3, refuses options that reach outside what is understood (`-readconfig`, `-plugin`, `-fw_cfg`, `-incoming exec:`,
`-runas`, ...) and any host path in an option the analysis does not know. Then it grants the VM's own account (uid reserved per VM, never from
the request) exactly the files and devices named, binds the Unix sockets QEMU listens on (QMP, serial, guest agent) and hands
them to QEMU as descriptors and to the API as owner, opens the QEMU log and gives it to QEMU as stderr, and starts QEMU under
`setsid -f setpriv` with seccomp (`-sandbox on,...,spawn=deny,elevateprivileges=deny`), `no_new_privs`, no capabilities, no groups. The API waits for
QEMU's monitor, as it always did.

`vm_stop` signals only processes whose executable is a policy-listed QEMU and whose command line carries exactly that VM's pidfile
argument (SIGTERM, then SIGKILL after the grace periods) and answers when none is left; it then removes the pidfile and sockets and
the ACL entries. `vm_grant*` give a running VM's account one more path (hot-plug, a live-copy target, a USB node); the
same path rules apply.

**Family 1, what is not through the helper yet (API-side, counted as left):** creating a VM's disk (`qemu-img create`, storage family), swtpm and virtiofsd side processes, hook scripts, EFI variable copies, the cloud-init image, macvtap NICs and rx-filter changes, and the same-host frame ring (a root-made file the API cannot create; with `HORCRUX_HELPER=on` the VM starts without it and the viewer uses the stream). A VM that needs one of these is refused with `needs_root` in helper mode; it is never started as root behind the caller's back.

### Family 2 in detail (network)

Bridges, ports, links, VLAN filtering, routes: one operation per verb, interface names validated, the bridge or link must follow
the policy's name patterns, a port can only be added to a bridge that exists. nftables: the helper only touches tables whose names
match the policy (`horcrux*`), statements are typed (`add table`, `add chain`, `add rule` with a rule text restricted to a
character class that has no statement separator, `delete rule handle`, `flush table`), never a free `nft` argument list; the host's
own tables and other products' tables (names not on the list) are refused.

**Not converted yet (still counted by the ratchet as network calls):** CNI (containers plan), the zone bridge runner in `netvm/zones.rs`, host route handling in `host.rs` other than the default route, (Open vSwitch, VXLAN and the other `nft -f -` callers are converted, see family 3 notes below), macvtap and the rx-filter calls of the VM start path. A whole-ruleset `-f` load is a script, so it goes through one typed operation, `nft_ruleset`, whose script must have a strict top level: only `table F T`, `delete table F T` and `table F T { ... }` blocks (the block ends with a line that is exactly `}`, so `} table x {` is refused), every table on the policy's `nft_tables` list (default `horcrux`, `horcrux_*`, `hx_policy`), no `include`, `$`, backslash, backtick or control character, at most 40 KiB (the frame limit is 64 KiB). The inter-domain policy store (`horcrux-policy`) uses it for check, apply and remove and `list table` for its generation stamp. `module_load` loads only modules of the policy's `modules` list (default `vhost_vsock`, `vhost_net`, `tun`); the API's `vhost_vsock` load uses it. Limit: a ruleset in an allowed table can still be a bad ruleset for that table; the helper bounds *which* tables, not what rules they hold.

### Family 3 in detail (storage)

The rule for everything that destroys or overwrites data: **the helper decides from facts only root can create, never from what the
API says.** Three checks, in this order, before `zfs destroy`, rollback, resize, overwrite by receive or removal of a snapshot:

1. **Root.** The dataset must lie strictly below an entry of `zfs_roots` in the root-owned policy (`tank/horcrux`, or a pool name for
   its direct children). The list is empty by default: until the owner writes an entry every ZFS change is refused. A pool itself, the
   system datasets, another product's datasets and the root entry are never below a root. There is no pool-destroy operation.
2. **Mark.** The dataset (with `recursive`, everything below it) must carry the helper's own mark, the ZFS user property
   `horcrux:managed=1` **set locally** (an inherited value does not count: a dataset another tool created below a marked one is not
   Horcrux's). Only root can set a user property. The helper sets it when it creates a volume, a clone or a receive target;
   `horcrux-helperd adopt` (run once by the administrator after an upgrade, never reachable by a request) sets it on what older versions
   created below the roots. A volume the old version made and nobody adopted is refused with the reason, never destroyed.
3. **In use.** A volume that a running VM holds (the helper's own VM ledger, resolved to the real device), that is mounted or swapped on,
   or has another block device stacked on it (`/sys/class/block/*/holders`: device-mapper, md, a LUKS mapping) is not destroyed, rolled
   back or resized; a mounted filesystem dataset is not destroyed.

More: sizes are bytes in a typed range, a volume is only **grown** (shrinking cuts off data), `zfs destroy` never gets `-f`, `-R` or `-p`
(a dataset with clones outside the request is refused by ZFS), every name argument goes after `--` and names are validating types
(`ZfsName`, `SnapLabel`, `PoolName`, `ZfsCompression`: no `-` first, no `@`, no `..`, no whitespace). `zfs send` writes into a **new** file
in a closed directory below the policy's write roots (never an existing file, never a link) and `zfs receive` reads a file below the
roots; no stream ever crosses the socket. Reads (`zfs_query`) are typed questions about pools and datasets the policy knows.

**Which disk belongs to which VM.** The helper records the owner of a disk in a root-owned file (`<sidecar dir>/.isolation/disk-owners/`,
keyed by the name the disk has on a QEMU command line): at creation when the creator names the VM (`zfs_volume_create { vm_id }`; the
volume route takes an optional `vm_id`), otherwise by the first VM that starts on it (policy `disk_owner = "claim"`, the default so
that an upgraded node keeps working) or never (`disk_owner = "require"`: every read-write disk must have been made for its VM through the
helper). `vm_launch` refuses a read-write disk recorded for another VM ("made for VM X, not for Y"). `vm_forget` frees the disks of a
VM that is gone; `disk_owner_release` frees one disk (a detach) and is refused while its owner runs. Honest limit: the API decides which
VMs exist, and it can delete a VM and then claim its disk. That is the API's job and the helper cannot tell it from an attack without
taking the VM database into root. What the record closes: a VM starting on another VM's disk by mistake or by a request that is not part
of a delete, and an unrecorded cross-attach of a running or recorded VM's disk; what it leaves: a taken-over API that first forgets the
owner. The audit log shows every `vm_forget` and `disk_owner_release`.

**Images and the cloud-init seed.** `image_create/resize/convert/copy/info/delete`, `image_snapshot` and `cloud_init_iso` run
`qemu-img` and the ISO writer for the API. Every path is below a write root (`rw_roots`) with each directory closed to the API; a
backing file or a source is below a read or write root; sizes are bytes in a typed range; an image is only grown; an image a running VM
holds (the ledger) is never resized, deleted or snapshotted; a new image is recorded for its VM when the creator names one. The seed
files are staged by the helper in a directory beside the output and removed again, the API sends text (at most 56 KiB), not paths.
Password hashing (`sha512-crypt`) happens in the API's own process. Direct-pool volume files (`.qcow2` on a directory, NFS, CIFS,
GlusterFS, CephFS pool) use the same ops, which is why the pool directories must be in `rw_roots` and root-owned.

**Network file systems.** `mount` takes a typed spec (`nfs`, `cifs`, `glusterfs`: server, export or share, version, account names; no
free-form option). The server must be in policy `mount_servers` (empty = no mount), the target a **new or empty** directory the helper
makes below `mount_roots` (default `/var/lib/horcrux/mnt`) with every directory above it closed to the API and not a link. The layout is
fixed (`mount -t TYPE -o nosuid,nodev,... -- SOURCE TARGET`); a CIFS password travels in the environment of the one `mount` process,
never in an argument list. `umount` accepts only a network mount of the helper's roots (not the system's mounts, not an ext4 mount below
the root), never with `-f` or `-l`, and is refused while a running VM has a disk below the mount. `show_mount` and `gluster_query` are
read-only and also need a listed server. Limit: with root squash the helper cannot write to an export; a pool on NFS needs an export
whose directory is root-owned and writable by root (`no_root_squash`), the same as the root API needed before.

**LVM.** `lv_create/remove/rename/snapshot/merge/extend/activate/image/rebase/copy`, `lvm_query`, `image_measure`. The volume group must
be in policy `lvm_vgs` (empty = every change refused), and a volume is only changed when it carries the helper's own LVM tag `horcrux`
(put on at creation; `horcrux-helperd adopt --lvm-vg VG` tags what older versions made). A volume of another product in the same group,
an open volume (`lvs` attr), one a running VM holds, one that is mounted, swap or stacked on by another device, and an origin that still
has snapshots are not removed, renamed, merged or deactivated; a snapshot is only merged when its origin is idle. `lvremove` runs with
`-y` (never `-f`), extend only grows. The volume-chain planners keep their argument lists; the executor maps each step to one typed op
and rejects every other shape (`lvm_chain::to_op`). `dd` between two volumes is `lv_copy`, done by the helper without a shell.

**BtrFS.** `btrfs_subvol_create/delete`, `btrfs_snapshot`, `btrfs_query`, `btrfs_set_compression`, `btrfs_defrag`: paths below the write
roots, the helper's own root-owned record for every subvolume or snapshot it makes (delete, snapshot source, defrag and compression
refuse anything without it), never a path a running VM holds a disk below. Subvolumes older versions made have no record and are
refused until recreated (no `adopt` for BtrFS yet). The compression property now gets the real value (`zstd`); the old code passed
`compress=zstd`, which BtrFS rejects.

**Ceph RBD.** `rbd_create/remove/snap_create/snap_protect/snap_rollback/clone/copy/resize/map/unmap`, `ceph_query`. Pool in policy
`ceph_pools` (empty = refused); the helper marks each image it creates with image metadata `horcrux.managed=1` and changes only marked
images (adopt marks a listed pool's images); remove, rollback and unmap are refused while a kernel mapping of the image is held by a
running VM, a mount, swap or a stacked device; resize only grows; clone and copy targets must not exist; the cephx conf, id and keyring
come from root-owned policy files, never from a request; `rbd export | rbd import` is piped by the helper, no shell. Limit: qemu opens
`rbd:` images through librbd, so an image a VM uses without a kernel mapping is not seen as held, and there is no owner record for RBD.

**What no op exists for, on purpose.** No storage-family code partitions or wipes a disk today, and the helper has no operation that
does: a taken-over API cannot ask for one. `zpool create` on whole disks and the SAN `vgcreate` are the first callers that will; the
disk guard (listed devices only, not the system or boot disk, nothing mounted, no holders, not a member of an active pool, LVM or md,
not swap, not in the VM ledger, no existing signature unless the helper recorded the disk itself) is part of the containers/NAS task
(`docs/tasks/horcrux-helper-containers-nas.md`) and must exist before that op does.


**SAN (iSCSI, NVMe-oF, multipath, shared LVM).**
Every call that used `san::iscsi::run`, `san::nvme::run`, `lvm_shared::run` or `storage/iscsi.rs`'s own
`Command` is now a typed op. The generic runner `san::iscsi::run` is gone from SAN code; one `pub(crate)` copy stays for
`storage/lvm_chain.rs` and `storage/lvm.rs` (read-only `lvs`/`dmsetup` plans) until the LVM landing removes it.

Ops (all in `crates/horcrux-helper/src/ops/{iscsi,san}.rs`, types in `proto/san_types.rs`):
| Op | Tool, fixed layout | Gate |
|---|---|---|
| `iscsi_discover/login/logout/remove_path/sessions/ensure_path/set_chap` | `iscsiadm -m ...` | portal in `iscsi_portals`, IQN in `iscsi_iqns` (empty = none); logout/remove refused while a running VM holds a disk of the target (`/dev/disk/by-path`) |
| CHAP secret | written into the root-owned node record (`/var/lib/iscsi/nodes/<iqn>/<portal>,<tpgt>/default`, 0600) | never in argv or the log; no NUL/CR/LF |
| `target_lun_create/delete` | `targetcli /backstores/fileio ...`, `/iscsi/<iqn>/tpg1/luns ...` | IQN in `iscsi_targets`; image `diskN.img` is a NEW file in `iscsi_target_roots` (root-owned, closed to the API); mark file `.horcrux-lun-<iqn>-<n>`; only marked LUNs are deleted. File backstores only: the helper never exports a block device |
| `nvme_load_transport/ensure_hostnqn/discover/connect/disconnect` | `modprobe nvme_tcp|nvme_rdma`, `nvme ...` | host in `nvme_hosts`, subsystem in `nvme_subsystems`; disconnect reads the controller's own `subsysnqn` |
| `multipath_tool` (`wwid_of`, `add_wwid`, `add_path`, `settle`, `reconfigure`, `show_maps`) | `udevadm`, `multipath -a`, `multipathd ...` | writes need `san_multipath = true`; devices must exist in sysfs |
| `lvm_vg_lock_type`, `lvm_lock`, `lvm_activate`, `lvm_scrub` (// san-lvm) | `vgs`, `vgchange --lockstart/--lockstop`, `lvchange -aey/-an`, `blkdiscard` | VG in `san_vgs`; scrub refused while the LV is open (`lv_attr`) or a running VM holds it; deactivate refused for a running VM's LV |
| `lvm_vg_create_shared` | `vgcreate --shared --locktype sanlock` | **disk guard**: path and its resolved path listed in `san_devices`, block device, known to sysfs, no holders on disk or partitions, no mounted partition (this covers the boot/root disk), not swap, not held by a running VM, not a ZFS pool member (`zpool list -v -P`), and `blkid -p` finds no signature (no `blkid` = refusal) |
| `san_conf_write/remove` | none (file write) | the helper renders `/etc/lvm/lvmlocal.conf` and `/etc/sanlock/sanlock.conf`; a file with settings that are not Horcrux's is never replaced |

Hostile tests: `crates/horcrux-helper/tests/storage_san.rs` (9 tests, fake tools that log every call; each refusal asserts the log is empty).

Honest limits:
- Allow-lists are policy-wide and exact/prefix: a taken-over API can still act on any listed portal/IQN/VG, e.g. log out of a listed session no running VM uses.
- `lvm_activate`/`lvm_scrub` do not know which VM an LV belongs to (same weak point as disks): they use the running-VM ledger and `lv_attr`.
- `lvs` for the "open" test runs as the helper; a race between the check and `blkdiscard` is closed only by the LV being exclusively active on this node.
- Still outside the typed ops (file writes, not spawns, so the ratchet does not count them): multipath.conf drop-in write (`san/multipath.rs`), FC rescan/LIP via sysfs (`san/fc.rs`), NVMe `iopolicy` sysfs write (`san/nvme.rs`). They need the helper before the API can drop root.
- The CHAP password reaches the helper over the socket (root-only, peer-checked) and sits in the node record as iscsiadm itself stores it.

**Backup archives.**

Ops: `backup_scratch` / `backup_scratch_remove` (a `.stage-*` or `.unpack-*` directory the helper makes below a backup or write root, owned by the API account), `backup_pack` (tar | compressor into a new archive, written as `.partial`, created exclusively, renamed), `backup_unpack` (decompressor | tar into an empty scratch directory; only plain top-level files are extracted, the result is checked and anything else removed and refused), `backup_restore_tree` (a volume tree into an existing directory below `rw_roots`; the listing is read first and `..`, absolute names and outward links refuse the whole restore; refused while a running VM holds a disk below the target), `backup_signal` (stop/continue the processes of a running job by token, so job.lock can be handed over), `backup_delete`, `disk_export` (qemu-img convert of a VM disk into a scratch directory), `disk_check`.
Policy: `backup_roots` (default `/var/lib/horcrux/backups`, directories closed to the API). Archives live only there; the API cannot write or delete in them any more, so deletion goes through `backup_delete`.
Limits: the scratch directory belongs to the API, so a taken-over API can swap a staged file for a link between the check and tar's read (tar then stores the link, it does not follow it) and can race `disk_export`'s destination name; dedup archives (chunk store written by the API itself) are not converted; `archive::run`/`run_async` stay as the single spawn site for container-engine commands (docker/podman/lxc), which belong to the containers_nas plan; loader-gap retry of the old wrapper is not repeated in the helper.

**Policy a node needs once the switch is on** (all in `/etc/horcrux/helper/policy.toml`, commented in `deploy/helper/policy.toml`; an empty list means every change in that area is refused): `zfs_roots`, `lvm_vgs`, `ceph_pools`, `mount_servers`, `mount_roots`, `backup_roots`, `ovs_bridges`, `nft_tables` (add `hx_netvm`, `hx_netvm_host` for the net VM supervisor), the SAN lists (`iscsi_portals`, `iscsi_iqns`, `iscsi_targets`, `iscsi_target_roots`, `nvme_hosts`, `nvme_subsystems`, `san_multipath`, `san_vgs`, `san_devices`) and `disk_owner = "claim"|"require"`. `horcrux-helperd adopt` marks what older versions made (ZFS datasets, LVM volumes via `--lvm-vg`, Ceph images of the listed pools); BtrFS and OVS have no adopt yet.

**Where helper mode differs from the switch-off path** (the switch-off path keeps its old behaviour; these are only in helper mode): BtrFS compression gets the real value `zstd` (the old `compress=zstd` is rejected by btrfs); `clone_ceph_full` only copies (`rbd import` creates the image; the old create-then-import failed); ZFS rollback passes `-r` only when the caller asks (`destroy_newer`, VM snapshots do); mounts, empty-directory and fstype checks are skipped in direct mode.

### Family 3: every call that is left, and why (item 3 of the task)

Network family (2 of 30 left):

- crates/horcrux-netvm/src/zones.rs:52 `System::run`: ip, bridge — convert later. It is a generic runner behind a test trait (`Runner`). Its call sites (zone bridge: `ip link add type bridge`, address flush, `sysctl`-style IPv6 off, STP off, up, default route via `ip route add`) map onto the existing `BridgeCreate`/`LinkSetState`/`RouteDefaultSet` ops plus two missing verbs (`addr flush`, per-link IPv6 disable). Left for the next landing: needs those two ops and a `ZoneBridge` op that derives the name `hxn-<zone>`, so the supervisor no longer has a runner that takes a program name.
- crates/horcrux-sdn/src/sdn/cni.rs:495 `run_plugin`: CNI plugin binary — stays for the containers family. A CNI plugin is arbitrary code run as root with the container's netns; it can only be a typed helper op if the plugin path must lie below a root-owned CNI bin directory the API cannot write (policy `cni_bin_dirs`), the netns path below `/var/run/netns` or `/proc/<pid>/ns/net` of a container the helper knows, and the environment (CNI_COMMAND, CNI_CONTAINERID, CNI_NETNS, CNI_IFNAME, CNI_PATH) is built by the helper from typed fields. That is part of the containers/NAS plan (563 calls), not this one.

Converted: sdn/ovs.rs (18) -> ovs_* ops, sdn/vxlan.rs (8) -> vxlan_* ops, sdn/policy_nft.rs:349 and netvm/real.rs:157 -> the existing `nft_ruleset` op.
Policy additions: `ovs_bridges` (empty = refused), `vxlan_devices` (default any name). The net VM supervisor needs `hx_netvm` and `hx_netvm_host` added to `nft_tables` (not on the default list: an existing helper test pins that they are refused by default).
Limits: a VXLAN link is recognised as the helper's by its derived name `vxlan<vni>` and sysfs type, not by a stored mark; OVS bridges/ports/flow-sets carry `external_ids:horcrux-managed=1`, so an OVS bridge made by an older version has no mark and is refused until it is re-created (there is no `adopt` for OVS yet). Flow words allow `( ) > : / . _ -`; actions needing `,` inside parentheses (e.g. `resubmit(,1)`) are not expressible yet. Nothing was run against a real Open vSwitch: fake tools only.

VM family (53 of 82 left; 29 converted: clone, resize, firmware vars, sidecar zvol destroy, snapshots, save-state, rbd, hot-plug NIC removal):

## Unprivileged by nature (stay)
- console/hxc/audio.rs:112 ~: ffmpeg — stays, decodes/encodes a user's own recording, no privilege needed, runs as the API user on files it owns.
- console/hxc/record.rs:111 ~meta_path: ffmpeg — stays, same: recording of the user's own console session.
- console/hxc/encode.rs:733 ~end: encoder (ffmpeg/gst) — stays, finishing the user's own stream, no privilege.
- console/hxc/encode.rs:902 try_encode: encoder probe — stays, capability probe (`-encoders`), reads nothing privileged.
- console/hxc/encode.rs:917 try_encode: encoder probe — stays, same.
- console/hxc/qemu_dbus.rs:819 connect_inner: qemu binary `-display help` — stays, a read-only capability probe of the installed binary.
- gpu.rs:59 scan_devices: lspci — stays, reads PCI ids (world-readable sysfs/lspci), no privilege.
- gpu.rs:142 get_device_name: lspci — stays, same.
- vm/advanced.rs:211 rust_virtiofsd: virtiofsd `--help` probe — stays, unprivileged probe of a binary.
- vm/vhost_guard.rs:149 check_and_note: vhost binary `--version` probe — stays, unprivileged probe.
- domain/backend.rs:27 run: virsh-style CLI — stays for now: the libvirt client talks to the libvirt socket as the API user (socket permission, not root). Revisit if the libvirt backend is ever used with `qemu:///system` needing root.
- vm/replication.rs:757 zfs_dataset_of_path: findmnt — stays, read-only mount table lookup, world-readable.
- app/nas_handlers.rs `nas_kerberos_kinit`: kinit — stays, it acts on the API user's OWN Kerberos credential cache; `kinit -k -t KEYTAB` runs as the API user, so it cannot read a root-only keytab whatever path the request names. `nas_kerberos_kdestroy` is no longer a command: it removes the API user's own ticket cache file (`$KRB5CCNAME`, else the cache `klist` names, else `/tmp/krb5cc_UID`; zeroed, then unlinked, only a regular file of this user, never through a symlink). A cache that is not a file (KEYRING, KCM, DIR, MEMORY) is refused with the advice to run `kdestroy` by hand.

#### Admin hook script (stays)
- vm/advanced.rs:336 rust_virtiofsd: the admin-configured script — stays. The administrator's own program; running it as root would hand root to whatever the admin (or a config edit) names. It must keep running as the API user.

#### Needs the API user's ssh keys (stay; propose typed ops)
Cross-node ssh/rsync use the API user's keys and known_hosts; the helper holds no peer keys and should not (a root helper that ssh's to arbitrary hosts is the opposite of least rights).
- vm/cross_node_clone.rs:122 verify_ssh_connectivity: ssh — stays, key.
- vm/cross_node_clone.rs:143 verify_ssh_connectivity: ssh — stays, key.
- vm/cross_node_clone.rs:174 create_target_directories: ssh — stays, key (remote side runs as the remote user).
- vm/cross_node_clone.rs:286 transfer_file_disk: rsync over ssh — stays, key. Reading the source image works while the API owns it; a helper-made image needs a typed `ImageRead`/export op that streams to a pipe the API owns.
- vm/cross_node_clone.rs:346 transfer_zfs_disk: ssh — stays, key.
- vm/cross_node_clone.rs:381 transfer_zfs_disk: `sh -c 'zfs send | ssh zfs recv'` — stays now; propose `ZfsSend{dataset,snap,from}` that streams to an fd the API passes, with the API running `ssh … zfs recv` itself, so root only does the local read half.
- vm/cross_node_clone.rs:396 transfer_zfs_disk: ssh — stays, key.
- vm/cross_node_clone.rs:429 transfer_lvm_disk: `sh -c 'dd | ssh dd'` — stays now; propose `LvRead{vg,lv}` (stream out, managed LV only), the ssh half stays with the API.
- vm/cross_node_clone.rs:457 transfer_lvm_disk: sh — same.
- vm/cross_node_clone.rs:473 transfer_lvm_disk: sh — same.
- vm/cross_node_clone.rs:526 transfer_ceph_disk: `sh -c 'rbd export | ssh rbd import'` — stays now; propose `RbdExport` stream op (managed image only), ssh half with the API.
- vm/cross_node_clone.rs:620 get_disk_size: ssh — stays, key (asks the remote node).
- vm/replication.rs:407 check_previous_snapshot: ssh zfs list — stays, key (remote).
- vm/replication.rs:449 ensure_source_snapshot: `zfs list` (local) — convert later: `ZfsQuery::Exists/SnapList`; left because replication's source datasets are not yet under `zfs_roots` for every setup and the function mixes in the ssh path.
- vm/replication.rs:459 ensure_source_snapshot: `zfs snapshot` (local) — convert later: `ZfsSnapshot` already exists; left with 449 so the replication state machine is changed once.
- vm/replication.rs:488 send_receive: local `zfs send` piped to ssh — stays now; propose `ZfsSend` as above.
- vm/replication.rs:500 send_receive: ssh `zfs receive` — stays, key.
- vm/replication.rs:593 get_last_replicated_snapshot: ssh — stays, key.
- vm/replication.rs:639 apply_retention_policy: ssh — stays, key (remote destroy).
- vm/replication.rs:679 apply_retention_policy: ssh — stays, key.

#### LXD / Incus CLI (stay)
The `lxc` / `incus` CLI talk to the daemon's unix socket; access is by group membership of the API user (`lxd`/`incus-admin`), not by root. Root would only make it work on a different (root's) client config. Better route to cut these: the daemon's REST API over its socket, not a helper op.
- vm/incus.rs:67 init_args: incus — stays.
- vm/incus.rs:117 start_vm: incus — stays.
- vm/incus.rs:150 stop_vm: incus — stays.
- vm/incus.rs:184 delete_vm: incus — stays.
- vm/incus.rs:208 delete_vm: incus — stays.
- vm/incus.rs:216 delete_vm: incus — stays.
- vm/lxd.rs:80 init_args: lxc — stays.
- vm/lxd.rs:128 start_vm: lxc — stays.
- vm/lxd.rs:161 stop_vm: lxc — stays.
- vm/lxd.rs:193 delete_vm: lxc — stays.
- vm/lxd.rs:217 delete_vm: lxc — stays.
- vm/lxd.rs:225 delete_vm: lxc — stays.

#### Network-family work (convert later, with the network family)
- vm/sandbox.rs:57 ip: `ip` (netns/veth) — convert, to the network family's link/netns ops; not storage.
- vm/sandbox.rs:63 nft: `nft -f -` — convert, to the network family's typed nft op (rule set built by the helper, not passed through).
- vm/sandbox.rs:100 nft: `nft list` — convert, to a typed nft query.
- vm/sandbox.rs:218 nft: `nft list` — convert, same.

#### VM-scope / cgroup (belongs to the launch op)
- vm/scope.rs:91 detect: `systemd-run --scope` capability probe — stays with the launch op; the probe decides how the launch op wraps the VM.
- vm/scope.rs:105 detect: scope probe — same.
- vm/scope.rs:129 detect: scope probe — same.

#### Other
- vm/gaming.rs:1055 ~: xorriso/genisoimage unattend ISO — convert later: extend `CloudInitIso` (or a sibling `IsoCreate{label,files}`) with a typed file list; the cloud-init op was already built the same way. Left because the ISO layout (Windows `autounattend`) is not a seed layout and the op needs its own file allow-list.

#### Converted in this change (29 sites, all gone from the ratchet list)
clone.rs (19: qemu-img convert/create/info, zfs snapshot/clone/destroy, lvs/lvcreate/dd/lvremove, btrfs snapshot/delete, genisoimage), hardware.rs resize_image, firmware.rs ensure_efivars, sidecar.rs destroy_owned_zvol (2), snapshot.rs (3 sites covering zfs/lvm/btrfs/ceph/qemu-img snapshot), savestate.rs zfs_out, rbd.rs (all rbd calls), pending.rs hotplug_nic `ip link del`.


### Family 4: host security and system tools (auditctl, horcrux-be, AIDE, SMART, scan mounts, role migration)

Ops (all in `crates/horcrux-helper/src/ops/sec.rs`, types in `proto/sec_types.rs`; none takes a path, an option or a shell string):

- `sec_block{table,change}`: `nft -f -` for the intrusion-block set. The helper renders one fixed layout (`add set`, `flush chain`, `add element`, `delete element`) from validated addresses and timeouts; the table must pass `nft_tables`. The existing `nft_ruleset` op could not carry this: its grammar only takes whole `table F T {...}` blocks.
- `audit_query`, `audit_delete{kind}`, `audit_load{rules,file}`, `audit_remove_file{file}`, `audit_search{reset}`: auditctl and ausearch. A rule set is a typed list (watch or syscalls, fixed key per kind) rendered by the helper; the drop-in is only `/etc/audit/rules.d/NAME.rules` (NAME one component) and is written by the helper, 0644 root, so the API needs no write access to `/etc/audit`. The ausearch checkpoint belongs to the helper. Policy: `audit` (default true).
- `integrity_run{verb,params}`: AIDE with a configuration the helper writes from typed fields (paths, excludes, nice, timeout). With enforcement the database directory must equal policy `integrity_dir` and be a root-owned directory closed to group and others; the helper moves `aide.db.new` to `aide.db` after a good init or accept. Large output is published as a 0644 file under `run/horcrux-helper-out`.
- `host_admin{verb}`: `sshd -T`, `nft list tables`, `nft list ruleset`, `journalctl --rotate`, `journalctl --vacuum-time=1s`. The journal verbs need policy `log_maintenance` (default true).
- `boot_env{verb}`: `horcrux-be` list, snapshot, rollback, activate, pin, destroy, destroy-snapshot; names are validated, no option can be passed. Writes need policy `boot_environments` (default true).
- `disk_smart{device,verb}`: `smartctl` info, test status, start test, enable. Whole disks only (partitions, loop, ram, dm, md, nbd and optical are refused; the node must be a block device when enforcing). Start and enable need `smart_control` (default true).
- `update_engine{verb,setting}`: the fixed `horcrux-update-policy` tool with a policy document the helper builds from typed fields.
- `role_migrate{verb}`: `horcrux role migrate start|back` with a closed set of labels. Converts the whole host, so policy `allow_role_migrate` defaults to **false**. Under systemd it runs as a transient unit (`horcrux-role-migrate`) outside the helper's sandbox; under OpenRC it is detached with setsid, log in `/var/log/horcrux/migrate.log`.
- `scan_mount` / `scan_unmount` (existing ops, extended): raw images through loop devices, qcow2 and other virtual disks through `qemu-nbd --read-only` (replaces the API's own `qemu-nbd`, `mount`, `umount`), more file systems (btrfs, ntfs, f2fs), encrypted volumes refused with the reason. Enforcing mode accepts only scan roots and `.raw`/`.img`/`.qcow2`; a root API (switch off) may name any file it can read.

Also removed from the API as a spawn: `dpkg-query` (the API reads `/var/lib/dpkg/status`), `lsblk`-based scan parsing (the helper does it). `AuditSettings::validate` now only takes a one-component rules file and printable extra watch paths.

Unit changes (`deploy/systemd/horcrux-helper.service`): capabilities `CAP_AUDIT_CONTROL`, `CAP_AUDIT_READ`, `CAP_SYS_RAWIO`; `ReadWritePaths=-/etc/audit/rules.d`.
Limits: `ProtectKernelModules=yes` stops `modprobe nbd`, so qcow2 scans need the `nbd` module loaded at boot; a custom AIDE `db_dir` needs a matching `integrity_dir` in the policy; up to four scan or import mounts at a time (see "Scan mounts, conversion progress and the ZFS mount race" below); smartctl and auditctl were run against fake tools only in the lab, not against a real disk or audit daemon; falco is converted in round 3, branch E (below).

### Family 4: every call that is left in security and system tools, and why

Unprivileged by nature (stay, in the counted API crate):
- security/mod.rs scanner `version`: now `Probe::Version(Scanner, PATH)` in `probes.rs` (the program path comes from the settings, never from a request; it must be absolute).
- security/mod.rs:546 grype/trivy scan: runs as the API user on images or guest trees it can read. Caveat: root-only files inside a container rootfs or guest tree are not readable by the API account when the switch is on, so those findings can be missing. Not hidden: converting it would mean running a scanner as root on untrusted data.
- security/pentest.rs:809 decompress: xz/gzip of the API's own download.
- security/pentest.rs:931 gpg verify: own keyring, own files.
- security/runtime.rs `falco --version`: now `Probe::Version(Falco, PATH)`.
- node_disks.rs `lsblk`: now `Probe::DiskList` (one fixed command line; the kernel's block device list is open to every account).
- `horcrux-convert` `probe.rs` kernel log: no longer `dmesg`; `klogctl(2)` (SYSLOG_ACTION_READ_ALL), the call `dmesg` makes. Under `dmesg_restrict` the account needs CAP_SYSLOG, as before.

Needs root and is NOT converted (open, stated plainly):
- security/runtime.rs falco: was a long-running eBPF/kmod sensor; now the typed `sensor_*` operations (round 3, branch E).
- system_admin/mod.rs:111 `run_secs`, the generic runner. After this change none of its callers runs auditctl, horcrux-be, sshd, journalctl-clear, nft in the security area or `sh -c` (non-Ceph). What still goes through it: network mutations (`ip`, `bridge`, `nft` in system_admin/host.rs and sdn_zones.rs, sdn_cni.rs; network family, root needed, not converted), unprivileged reads (df, apt list and search, timedatectl, locale, `ip route show`, `--version` probes, journalctl reads, rc-service and systemctl list, lxc-info, docker/podman image listing, qemu-img and xorriso on the API's own files) and Ceph (group 4 of the services plan). Those callers sit behind this one counted line: the count undercounts them, and the ratchet does not see them.


### The services family at the end of the second round: every site that is left

`python3 ci/privilege-ratchet.py list services` lists these and no others. The number fell only where a call became a typed operation (`sdn_*`, `vxlan_link`, `fdb_flood`, `image_ingest`, `lxc_init_pid`, `image_to_rbd`, `libvirt_undefine`, `zfs_adopt`), a fixed read of the probe list, or a real syscall (`klogctl(2)`); no root-needing caller was moved behind another function.

| Site | What it starts | Why it stays |
|---|---|---|
| `handlers/probes.rs` | the fixed probe programs | the one list of reads under the API account: no mutation, a test names every program, a new program is a visible diff |
| `security/mod.rs` scan | grype / trivy | runs as the API account on images and trees it can read, in the `helper_guard` cgroup; running a scanner as root on untrusted data is the wrong direction (root-only files in a guest tree are missed with the switch on, stated above) |
| `security/pentest.rs` unpack | xz, zstd, gzip, 7-Zip of the API's own download | unprivileged by nature (its own files, own staging directory), in the archive cgroup; no `xz2`/`zstd` crate is a dependency and a 7-Zip format has no crate we would trust with a hostile image |
| `security/pentest.rs` gpg | `gpg --verify` | the API's own keyring and files |
| ~~`security/runtime.rs` falco~~ | **gone in round 3 (branch E)** | typed `sensor_start` / `sensor_stop` / `sensor_status`, see "Round 3, branch E" below |
| ~~`system_admin/mod.rs` `run`/`run_secs`~~ | **deleted in round 3** | no caller is left, so the site is gone, not renamed; see "Round 3" below for where each of its callers went |
| ~~`init.rs`~~ | **gone in round 3** | every init call is `service_control` (a unit of the closed list) or `service_control_local` (any other service name; served only to a root API that runs the operations itself, refused by the daemon) |
| `horcrux-cluster/src/lib.rs` | `ssh` | the API user's own ssh client and keys (peer calls); a root ssh would be the wrong identity |
| `node_shell.rs` | the node shell | a login shell for the caller who asked for it, under the API account on purpose |
| `nas_handlers.rs` 2269 | `kinit` | the API user's own ticket cache (`kdestroy` is a file removal since round 3) |
| `convert/occlumency.rs` `Sh` | the conversion tool's steps (`emerge`, `rc-update`, ...) | the host administrator's conversion tool, run as root by hand or by the installer, never by the manager service; its steps are a fixed list under the rollback contract |
| ~~`monitoring/runtime_client.rs`~~ | **gone in containers round, group engines** | every request is a typed `engine` call (docs: "Container engines"); decision for item d in that section |
| `auth/sysgroups.rs` | `groupadd`, `useradd`, `userdel`, `chpasswd` | only when the API is itself root (direct mode); in helper mode only `gpasswd` of a `horcrux-*` group is reachable and it is the typed `sys_group_member`. Typed account creation would let a compromised API set any account's password |
| ~~`ct_move.rs` (2), `proxmox_import/mod.rs` `nice`~~ | **gone in round 3 (branch E)** | typed `tar_extract` / `tar_create`; the helper's image operations set idle priority themselves, the wrapper is deleted |
| ~~`guest_state/location.rs`~~ | **gone in round 3 (branch E)** | typed `crypt_volume_query` / `_create` / `_open` |

After branch E the count is 10 and every one of the ten is unprivileged by nature (table above and "What stays under the API account" below). None of them was folded behind another function.

## What stays root at the end, and why

Only `horcrux-helperd` and the things it starts for the moment they need it:

* **the helper itself** (small, no network, no shell, systemd: `NoNewPrivileges`, empty bounding set except what the operations
  need: `CAP_NET_ADMIN`, `CAP_SYS_ADMIN` (mount, ACL on others' files, namespaces), `CAP_CHOWN`, `CAP_DAC_OVERRIDE`, `CAP_FOWNER`, `CAP_KILL`, `CAP_SETUID`/`CAP_SETGID` for
  `setpriv`, `CAP_SYS_RESOURCE` for the memlock limit);
* **the container runtimes' daemons** (dockerd, podman's root socket, incus, lxd): they are root by design; the API never joins their
  group and never gets their socket, the helper does the named calls;
* **kernel storage and network state** (ZFS, LVM, bridges, nftables, VFIO binding): only the kernel can change them, and only with
  capabilities, so a helper operation does.

Not root any more: the HTTP server, the database, authentication, the web UI, the scheduler, backups' catalogue, metrics, clustering
protocol, the console relay (already its own account), and every guest.

## How an installed node moves over, and back

Everything arrives with a normal package update; nothing changes until the owner chooses.

1. **Update**: installs `horcrux-helperd` (units for systemd and OpenRC), `/etc/horcrux/helper/policy.toml` (defaults), the
   account `horcrux`, and the new API. The API still runs as root with `HORCRUX_HELPER` unset: it calls the same operations
   **in-process** (`Backend::Direct`, no policy check, today's behaviour), so a node that stays as it is behaves as before.
2. **Switch on** (after all families are built; the switch is off by default until then): start `horcrux-helperd`, give the account `horcrux`
   the API's own state (`/var/lib/horcrux`, `/etc/horcrux` except the helper's policy), set `User=horcrux` and `HORCRUX_HELPER=on` in a
   drop-in of the service (systemd: `horcrux-api.service.d/unprivileged.conf`; OpenRC: `command_user` in conf.d), restart the API. Guests keep running: QEMU
   processes are not children of the API (`KillMode=process`, own sessions). Guests started earlier as root can still be stopped by
   the helper (it finds them by executable and pidfile argument).
3. **Switch back**: remove the drop-in and the variable, hand the state back to root, restart. The helper may stay installed and
   idle. Nothing is converted on disk: the database format, VM definitions and the per-VM accounts and grants are the same in both modes.
4. A helper that does not answer makes the operation fail with "the privileged helper does not answer"; the API never does the
   operation itself.

## Proving it

* `ci/privilege-ratchet.py` (own CI job `privilege-ratchet`) counts the places where the API process still starts an external command
  (`Command::new` outside test code, per family; code inside `horcrux-helper` and `horcrux-isolate` is the helper side and does not
  count). It compares the tree with its **merge base on origin/main**: "this change adds N root-needing calls in family X" is red unless
  the branch says why on its own line in `ci/privilege-ratchet.txt` (`add <family> <N> <why>`; `merge=union`, so two branches never
  conflict; a line counts only while it is new relative to the merge base). A number somebody else lands first never breaks a branch.
  `ci/privilege-ratchet.json` is the count for people (what is left), refreshed by `write`, never compared.
* The CI lane `unprivileged-api` starts `horcrux-helperd` as root and `horcrux-api` as the plain account with `HORCRUX_HELPER=on`
  and runs the finished families end to end (a real VM start with disk, tap on a bridge, QMP, stop; bridge and nft operations; hostile
  requests). It is red when one of them needs root again.
* `crates/horcrux-helper/tests/hostile.rs` sends the helper, over the real socket, everything it must refuse: unknown operations,
  `..`, symlinks, other VMs' ids and files, oversized and cut-off frames, floods, and a path swapped while requests go in.
* `horcrux-api/tests/helper_storage_init_e2e.sh systemd|openrc API HELPERD` runs the storage family against **real ZFS** (kernel module
  of the host, userland in a privileged container, pools are loop files `hxpool` and `hxsys`, never a disk): switch off (API as root,
  in-process), switch on (API as the account `horcrux`, helper from the shipped unit or init script), the full volume lifecycle through
  the REST API in both, an "upgraded" volume made by an older version (refused until `adopt`), and every refusal (wipe the system
  pool, destroy another product's data in the same pool, a dataset without the mark, a mounted volume, `..`, a free command line),
  then back to switch off. Needs a host with the ZFS module, so it is a lab step, not part of CI. Traps met: the kernel opens a file
  vdev with the host's view of the path (bind-mount the pool directory at the same path), a container has no udev (the script makes
  the `/dev/zvol` nodes itself), pools belong to the host kernel (the script destroys its own pools on exit), Debian is the image for
  OpenRC (Ubuntu 24.04 and 26.04 have no `openrc` package for arm64).
* Fuzz targets `helper_request` (the parser) and `helper_command_line` (the command-line check) run in `fuzz.yml`.

## Files the package ships, and how they were tried

| file | what |
|---|---|
| `deploy/systemd/horcrux-helper.service`, `deploy/openrc/horcrux-helper` | the root helper (`horcrux-helperd --policy /etc/horcrux/helper/policy.toml`), idle until the switch is on |
| `deploy/helper/policy.toml` | `/etc/horcrux/helper/policy.toml`, root-owned (`api_user = "horcrux"`; the other keys have documented defaults) |
| `deploy/systemd/horcrux-unprivileged.conf` | the systemd drop-in: `User=horcrux`, `HORCRUX_HELPER=on`, only `CAP_NET_BIND_SERVICE` |
| `deploy/systemd/horcrux-helper-nas.conf` | optional systemd drop-in of the helper for a NAS node: `/etc` writable (`ProtectSystem=true`; account tools and share include files); install as `horcrux-helper.service.d/nas.conf` |
| `deploy/openrc/horcrux` (`HORCRUX_UNPRIVILEGED=yes` in conf.d) | the OpenRC switch: `setpriv` to the account with only bind-to-low-ports and `no_new_privs` |
| `acct-user/horcrux`, `acct-group/horcrux` | the account and its group (the helper socket belongs to the group) |

Tried under the real init systems (`horcrux-api/tests/unprivileged_init_e2e.sh systemd|openrc`, a privileged container with systemd as
PID 1, and one with OpenRC): the node starts as root with the packaged unit, a VM record is made, the switch is turned on (helper started,
drop-in or conf.d line), the manager comes up as the account `horcrux`, the same checks as the CI lane pass (VM start/stop under its own
account and seccomp, tap on a bridge, a firewall rule in nftables, hostile requests, no start without the helper), and the switch is turned
back: the manager is root again. Stopping the helper does not stop the manager (`Wants`/`use`, not `Requires`/`need`). On systemd the
helper starts QEMU in its own scope (`systemd-run --scope`), so restarting the helper never ends a guest.
The OpenRC container is Debian (its `openrc` package carries dpkg's `start-stop-daemon`, not OpenRC's), so there the shipped script runs
under `supervise-daemon`; every other line of the script is the shipped text.

## Limits that are still open (stated, not hidden)

* **Which disk belongs to which VM:** recorded by the helper at creation or first start (see "Family 3 in detail"). A taken-over API can still
  start a VM on a disk nobody has claimed yet (`claim` mode), or free a stopped VM's disk by forgetting that VM; it cannot attach a recorded
  disk of an existing VM to another VM, and never a running VM's files.
* **Layout:** the policy roots must be closed to the API *and so must their parent directories* for the check to be complete. The lane
  keeps the API's own state in its own directory (`HORCRUX_DATA_DIR=/var/lib/horcrux-data`) and `/var/lib/horcrux` with `vms` below it
  belongs to root. The packaged default keeps the database in `/var/lib/horcrux` as well: until that moves, the switch is for nodes that
  set `HORCRUX_DATA_DIR` as the lane does, and the helper does not yet refuse a policy root whose parent the API can write.
* **Disks and storage:** creating a VM's disk, snapshots of it, ISO/cloud-init images, swtpm, virtiofsd, hooks and EFI variable copies are
  API-side (the storage family). In helper mode the API cannot read the VM's disk or serial log: they belong to root and the VM's account.
* **Frame ring** for the same-host viewer is not created in helper mode (the viewer uses the stream).
* **Console state** (`display.json`) lives in `<sidecar dir>/api/` in helper mode (the API's own directory); the cleanup lists that name
  the file by extension next to the disk do not know it yet.

### Devices a guest may need (default policy `devices` list)

| Guest feature | Node | Who asks for it |
|---|---|---|
| hardware acceleration | `/dev/kvm` | granted by the helper's `prepare` |
| a NIC on a tap | `/dev/net/tun` | QEMU opens it itself (TUNSETIFF) |
| vhost networking | `/dev/vhost-net` | `vhost=on` on the tap |
| vsock (net VM, services between domains) | `/dev/vhost-vsock` | `vhost-vsock-pci` |
| PCI passthrough | `/dev/vfio/vfio`, `/dev/vfio/<group>` | `vfio-pci` |
| USB passthrough | `/dev/bus/usb/<bus>/<dev>` | `usb-host` |
| GPU render node | `/dev/dri/*` | `-display ...,rendernode=` |
| block-device disks | `/dev/zvol/**`, `/dev/mapper/*` | `-drive file=/dev/...` |

Not device nodes, so not on this list: the vTPM (swtpm socket in a socket root), macvtap (the API opens the node and passes the file descriptor), hugepage and ivshmem memory files (regular files; a VM that uses them is refused with the reason while the API runs without root). The test `every_device_a_guest_needs_is_on_the_default_policy_list` takes a command line per feature, lets `isolation::scan` say what it needs and fails when a node is not on the list. A policy refusal at VM start answers 424 `helper-policy` with the reason and the way out, not 500.


## Service control

The root policy defaults to `services = []` and `allow_reboot = false`, including on upgrade.
For example, `services = ["corosync", "pacemaker"]` permits only those two units.
Both policy and request must parse as `ServiceUnit`. The helper chooses the init system,
accepts start, stop, restart, reload and status, and never accepts flags or unit suffixes.
The API init adapter refuses runlevel and enablement changes in helper mode.
`host_power` accepts only the reboot action and requires explicit opt-in.
The independent HA emergency reset keeps its sysrq write. Its fallback is now the
reboot(2) system call made by the fence agent itself (the agent is its own root
service and does not depend on the helper), so no `reboot` process is started.

The helper accepts only quorum and version for `cluster_query` and local sensors for
`ipmi_query`. The Corosync configuration reload is a write and is excluded.
`kernel_log` accepts 1 through 20000 lines. Only Horcrux firewall records are
returned, with the newest complete records kept within the reply budget.
Storage metrics use policy-checked pool and volume group capacity queries.
Directory capacity, architecture and syslog use local system calls.

### Fencing and role changes

The helper reads a root-owned, mode 0600 `/etc/horcrux/helper/fence.toml`.
A table such as `[lab]` with `agent = "libvirt"` and `address = "lab-vm"`
maps a cluster node to a domain on the local system socket. The dry run checks
the same mapping and credentials without executing a tool. IPMI uses the
inventory's `user` and a password file at `/etc/horcrux/helper/lab/password`.
SNMP uses `oid`, an optional integer `reboot_value`, and the community in
`/etc/horcrux/helper/lab/snmp.conf`. Credential files must be private to root.
The API cannot supply a connection URI, address, OID, password or command.

The HA fencing manager (`FencingManager`) sends `fence_action` for the IPMI, iLO,
DRAC, SNMP PDU and libvirt device types, and nothing but the node name, the agent
and the verb (off, soft_off, on, reboot, status) leaves the API. The helper
refuses a node that is not in `fence.toml`, an agent that differs from the node's
entry, an inventory address that is not a plain host name or IP address (no URI),
and any credential file or credential directory that is not private to root. IPMI
reads its password through `-f FILE` and SNMP its community from a private
`SNMPCONFPATH`, so no secret is on a command line. Argument layouts are fixed, a
tool gets 30 seconds, and its output is capped.

With the helper switch on, the administrator writes `fence.toml` and the credential
files, as described above; the API never creates them. With the switch off the API
is root and calls the same operation in-process. Before each such call it renders a
private inventory from the device records (`ha/fence_inventory.rs`): `fence.toml`
and the credential files, root-owned, mode 0600, written by atomic rename, so the same
fence happens as before. Only records that map exactly onto the operation are
rendered: IPMI, iLO or DRAC with user, password, the standard port and the lanplus
interface; SNMP with `outlet_oid`, a plain community and the default on/off values
(`i 1`, `i 2`) and an optional `reboot_value` of the form `i N`; libvirt on the
local system socket (empty address or `qemu:///system`, domain from the `domain`
option or the node name). A record with another port, interface, URI, value layout
or no credentials is not rendered and its fence is refused. The inventory is keyed
by node, so one device per node is rendered (lowest priority number first). A
`fence.toml` without the renderer's marker line is the administrator's and is never
overwritten; the credentials of a record that disappears are removed. The operation
itself never takes an address, OID, URI or password from a request.
Redfish, SSH and watchdog devices are unchanged.

`sys_group_member` only adds or removes a non-root user in a `horcrux-*` group.
Provisioning accounts, changing passwords and creating groups require an administrator.
`scan_roots` defaults to empty. The helper accepts a closed regular raw image
(.raw or .img) under one of these roots. It allocates a read-only loop device,
mounts ext, XFS or FAT read-only with nosuid, nodev and noexec at
`/run/horcrux-scan`, and only releases the device it allocated.

### DHCP/DNS server, management link and rollback timer

`dnsmasq_run` takes a typed network (interface, server address and prefix, range, gateway, DNS servers, domain, lease time,
static leases, DNS records) and a directory. The helper writes `<id>.conf` itself from those fields, so no option the API did not
name can appear: no `conf-dir`, `dhcp-script`, `user` or `addn-hosts`, and no value can end a line (host names, domains, lease
times and MACs are character classes). The directory must lie below a `dhcp_roots` entry (default `/var/lib/horcrux/dhcp`), no
link on the way, every directory closed to the API. The interface must be a bridge or VLAN link and `<interface> <address>/<prefix>`
must be in `interface_addresses`. `dnsmasq` is found in the helper's fixed `PATH` and started with exactly
`--conf-file=<dir>/<id>.conf`. `dnsmasq_stop` signals only the process of the pid record in that directory whose command line is
`dnsmasq --conf-file=<dir>/<id>.conf`; `purge` also removes the configuration and leases. The API keeps reading pids and leases
(world readable) and keeps its own address notes in `<data_dir>/dhcp`.

`mgmt_apply`, `netguard_try_apply` and `netguard_answer` run the node's management link tool and the rollback timer. The programs
are the policy's `mgmt_tool` (default `/usr/bin/console-menu`) and `netguard_tool` (default `/usr/sbin/horcrux-netguard`), never
`[management_network] tool_path` or `HORCRUX_NETGUARD_TOOL` of the API (those still apply with the switch off). The arguments are
fixed (`--mgmt-apply - [--live]`, `try-apply /dev/stdin --timeout S --confirm auto|manual`, `confirm`, `rollback`), the verbs and
modes are enums, and the tool's stdin is the typed record serialised by the helper (at most 16 NICs, interfaces and addresses
validated, the frame at most 64 KiB). The tool runs with a cleared environment and a deadline; the answer is its exit code and the
end of both streams. The unit keeps `KillMode=process`, so the rollback guard that `try-apply` starts and the `dnsmasq` daemons
outlive a restart of the helper. The unit adds `CAP_NET_BIND_SERVICE` (ports 53 and 67) and write access to the
network configuration files the management tool edits (`ReadWritePaths`).

### Directory join and leave

`directory_join` runs exactly `net ads join -U USER DOMAIN`; `directory_leave` runs `net ads leave`.
`DOMAIN` is a DNS name (labels of letters, digits and inner `-`), `USER` an account name
(letters, digits, `.`, `_`, `-`, one `@`; no leading `-`, no `%`, which `net -U user%password` would read as a
password). Neither can be an option or a `key=value` argument, and the request has no field for a server or extra arguments.
The domain must be in `directory_domains` of the root policy (names, compared without case; default empty, so every join and
every leave is refused). A leave is refused unless `net ads testjoin` says the host is joined.
The password goes to `net` on standard input only: not into the argument list, not into the environment, not into a file;
`Debug` of the request shows `***`, and the text `net` answers is stripped of it before it is returned.
The run is bounded to 120 s (join and leave) and 30 s (testjoin), each stream is cut at the reply budget, and the environment
is fixed. Switch off (root API, in-process) runs the same code without the policy check.
Behaviour change: the old API code read the `password` field but never passed it on, so `net ads join` could only work when it
found a terminal to ask; the password now reaches `net` on standard input in both modes. Join also answers 400 for a refusal
(domain not listed, bad characters) instead of a 500 from `net`.

`kinit -k -t KEYTAB PRINCIPAL` and `kdestroy` (`nas_handlers.rs`) stay under the API account: they read and write the
API user's OWN Kerberos credential cache (`KRB5CCNAME`, default `/tmp/krb5cc_<uid>`), which is unprivileged by nature, and they
cannot be used to read something the API user cannot read. `kinit -k -t PATH` with an API-supplied keytab path opens that file
as the API user, so a root-only keytab is refused by the kernel; a helper running it as root would be the way to make it
readable, which is why it must not go there.

### Directory services in `horcrux-nas` (AD, Kerberos, LDAP client): 93 sites to 1

`crates/horcrux-nas/src/nas/auth/{active_directory,kerberos,ldap,ldap_server}.rs` had 93 `Command::new` sites (`net`, `wbinfo`,
`getent`, `klist`, `kinit`, `kdestroy`, `ktutil`, `kadmin`, `ldapsearch`, `systemctl`, `rc-service`, `sudo`, `which`, `host`, `ping`,
`nc`, `ntpdate`, `chmod`, `id`, `useradd`, `usermod`, `groupadd`, `groupmod`). Now one is counted: the probe. What each became:

| was | is now |
|---|---|
| questions: `wbinfo` (-u -g --user-groups --name-to-sid --sid-to-name -S -U --check-secret -p --all-domains --dsgetdcname), `getent passwd/group`, `net ads info`, `klist`, `ldapsearch` | `auth/probe.rs`: ONE function, a fixed list of eight programs (a test names each), an enum `Query` fixes every argument layout, no shell, no argument list from the caller. Values are refused when empty, longer than 256, control characters, or starting with `-`; SIDs, LDAP URIs (`ldap://`, `ldaps://`, `ldapi://` only), filters (start with `(`) and attribute names have their own rules. Counted once. |
| `wbinfo -a user%password`, `ldapsearch -w PASSWORD`, `net ads join -U user%password`, `kinit` | the password was on a command line in three of these. Now: `ntlm_auth --helper-protocol=squid-2.5-basic` (line on standard input), `ldapsearch -y /dev/stdin`, the join is the helper's `directory_join` (password on `net`'s standard input), `kinit` reads standard input. Nothing secret in an argument or the environment; the answer is cut of the secret. |
| `net ads join/leave` | the existing `directory_join` (now with optional `computer_ou` and `no_dns_updates`, both typed) and `directory_leave`. `kinit` before the join is gone: `net ads join` authenticates itself. `-S DC` is gone (the krb5 and smb configuration name the DC). `leave_domain` no longer takes credentials: `net ads leave` uses the machine account, as the handler already did. |
| `net ads dns register/unregister`, `changetrustpw`, `keytab create/add`, `net cache flush` | new `directory_machine{kind}`: one fixed verb each, refused unless the policy lists a domain (`directory_domains`) and `net ads testjoin` says the host is joined (cache flush: listed only). `keytab_create` copies the machine keytab into the NAMED keytab. |
| `ktutil` (create/add/remove keytab entries), `chmod 600` | new `keytab_install`, `keytab_remove`, `keytab_list`. A request names a keytab (`KeytabName`), never a path: `system` is `/etc/krb5.keytab` (read here, written only by `net ads keytab`, because the unit keeps `/etc` read-only and only `-/etc/krb5.keytab` is writable: it must exist when the unit starts), any other name is `/etc/horcrux/keytabs/NAME.keytab`, the only place `keytab_install` and `keytab_remove` write. The realm of the principal must be a listed `directory_domains` entry (empty list: no keytab change). The directory must be real (no link), not the API's, not writable by group or others, and is made 0700; a link or an API-owned file where the keytab goes is refused before the tool starts. `ktutil` writes a new file next to the keytab and a rename replaces the old one (0600, no window where it is open). Principal, key version (1 to 255) and encryption types (a closed list, no duplicates) are typed and cannot end a line of the `ktutil` script; the password is a line of that script on `ktutil`'s standard input and is cut from the answer. `keytab_install` replaces the principal's existing entries. |
| `systemctl`/`rc-service` for winbind, nslcd, chronyd, ntpd | `service_control`. `nslcd`, `chronyd` and `ntpd` are new `ServiceUnit` names; list the ones you use in the policy `services`. |
| `sudo -u USER test -r/-w/-x` | system calls: the owner, group and other bits of the file against the user's uid and group list (`getgrouplist`). Access control lists are not looked at (stated in the doc comment). |
| `which`, `host`, `ping`, `nc`, `ntpdate -q` | a PATH search, the resolver, TCP connects to 88/389/445/464 (the DC counts as reachable when one answers; ICMP needs a raw socket), one SNTP query in Rust. |
| `kinit`, `kinit -k -t`, `kinit -R`, `kdestroy`, `klist` | the probe: they work on the API account's OWN credential cache (see above). A keytab the API cannot read (the helper's are root-only) is not usable with `kinit -k -t` from here; `verify_keytab` now checks that the keytab holds the principal (`keytab_list`) and does not ask the KDC. |

Decisions, with reasons:

* **The embedded LDAP server management (`ldap_server.rs`, 16 sites) is dropped.** The product needs the client only: the routes
  under `/api/nas/directory/ldap/*` are client calls, and the handlers for the `ldap-server` feature are stubs ("Would store LDAP
  configuration"); nothing called the manager. Running `slapd` means root-owned configuration, a database and keys, which would need
  an operation set of its own for a feature nobody reaches. The Cargo feature `ldap-server` stays (handlers test for it); it now
  compiles no manager.
* **`LdapClient::sync_users` / `sync_groups` are dropped** (`useradd`, `usermod`, `groupadd`, `groupmod` with user and group
  numbers taken from the LDAP server: a server, or a man in the middle on an unencrypted link, could create uid 0). Users and groups
  of the directory reach the system through NSS (`nslcd`, `winbind`), which `configure_nss` sets up; no caller used the functions.
* **`KerberosManager::merge_keytab` and `kadmin_create_keytab` are dropped.** No caller; `kadmin ktadd` re-randomises the
  principal's key at the KDC and breaks every other keytab of it; a merge is `keytab_install` of the principals wanted.
* LDAP filters are built from a value escaped per RFC 4515 and an attribute name that is checked (the old code put user input
  in a filter as it came).
* The managers had no callers in the API (the handlers use the helper's `directory_join` and the probes of
  `crates/horcrux-api-handlers/src/handlers/probes.rs`); this crate's copy of the same code now has the same rules.

Not done here and still open: the managers write `/etc/krb5.conf`, `/etc/samba/smb.conf`, `/etc/nsswitch.conf`, `/etc/nslcd.conf`
(which holds the bind password), `/etc/pam.d/horcrux-ad`, `/etc/chrony.conf`, `/etc/ntp.conf` and `/etc/pam_ldap.conf` with
`tokio::fs::write`. Those are not spawns (the ratchet does not count them) but an API that is not root cannot write them; they wait
for the typed configuration install of the NAS configuration task.

Tests: `crates/horcrux-helper/tests/keytab_hostile.rs` (fake `ktutil` and `net`: every refusal leaves the fake's log empty), the
join option cases in the same file, and `nas::auth::probe::tests` (fake tools for all eight programs).

### iSCSI targets with `tgtadm` (dropped)

The `tgtd` backend of `horcrux-nas` is deleted (decision of PM item e, containers-and-NAS round): `targetcli` (LIO) is the kernel's own
target and the typed operations cover it; a second backend would double the operations to guard (tid, account, bind, conn have no counterpart)
for a daemon distributions are removing. A saved `"tgtd"` backend setting still reads as LIO. The LIO half is moved: see "NAS iSCSI target, quotas,
snapshots" below.

### NAS storage (containers-and-NAS round, group nasstorage)

**Disk guard, `own::disk_guard(ctx, dev)` (`ops/diskguard.rs`).** The one check every operation that writes a whole disk passes first (`zpool_create`, `disk_wipe`). All of: the path given and its resolved path match `pool_devices` (empty = refuse everything); a block device known to sysfs; neither the disk nor a partition is mounted (this is the disk behind `/`, `/boot`, `/boot/efi`; the refusal names the mount point) or swap; no holder (device-mapper, md, loop) on it or a partition, and no md array in `/proc/mdstat` lists it; not a member of an active ZFS pool (`zpool status -P`, which includes the system pool) or an LVM physical volume (`pvs`); not open in a running VM (the ledger); and **no signature** (`wipefs --no-act --parsable` prints nothing) unless the helper itself made exactly that signature: after `zpool_create` the helper stores, root-owned (0600, in `.isolation/disk-guard/` of the sidecar directory), what `wipefs` printed, and the disk passes only while it prints the same rows (UUIDs included), so another product's pool label or a foreign file system on the same disk is refused. A tool that cannot answer (`wipefs`) is a refusal; a missing `zpool` or `pvs` means nothing can be a member of such a thing.

| Operation | What it runs | Gate |
|---|---|---|
| `zpool_create {pool, layout, devices}` | `zpool create -o ashift=12 -O compression=lz4 -O atime=off -O xattr=sa POOL [mirror\|raidz\|raidz2\|raidz3] DISKS` (the guard's resolved paths; never `-f`) | layout is a word (`stripe`, `mirror`, `raidz`, `raidz2`, `raidz3`) with its minimum disk count, 1 to 64 disks, no duplicates; the pool name holds a `zfs_roots` name; every disk passes the guard before the first tool runs |
| `zpool_destroy {pool}` | `zpool destroy -- POOL` (no `-f`; with the switch off `-f` as before) | pool name as above; every disk in `zpool status -P` carries the record `zpool_create` wrote (a pool this helper made) |
| `disk_wipe {device}` | `wipefs --all --force` on the partitions, then the disk | daemon only; the guard (so a blank disk or the helper's own signature, never a foreign one); the record is forgotten |
| `zfs_fs_create {dataset}` | `zfs create -o horcrux:managed=1 -- DS` | strictly below a `zfs_roots` name |
| `zfs_set_prop {dataset, prop, value}` | `zfs set PROP=VALUE -- DS` | marked dataset; `prop` from a fixed list (compression, recordsize, atime, relatime, sync, dedup, copies, readonly, xattr, primarycache, secondarycache, logbias, snapdir, acltype, aclinherit, reservation, refreservation), value checked per property; `mountpoint`, `canmount`, `sharenfs`, `sharesmb`, `exec`, `setuid`, `devices` are not in the list (the old NAS route set any property the page sent) |
| `zfs_set_quota {dataset, kind, limit}` | `zfs set quota\|refquota\|userquota@U\|groupquota@G=BYTES\|none -- DS` | marked dataset; bytes 1 to 2^60 (0 would mean none to ZFS); names `[A-Za-z0-9_.@-]`, not starting with `-` |
| `zfs_hold {dataset, snap, tag, release}` | `zfs hold\|release -- TAG DS@SNAP` | marked dataset; plain tag |
| `zfs_nas_read {read}` | `zfs list` (share table), `zfs holds`, `zfs get userused@..,userquota@..`, `zfs userspace\|groupspace`, `zpool get all`, `zpool status -P`, `zfs diff` | `readable` (a policy root, below one or above one); the table drops rows the policy does not name |

**NAS crate moved onto these and the existing operations** (`horcrux-nas`: `nas/hx.rs` is a thin wrapper of `nas/privops.rs::call`, the NAS crate's one helper call): `pools.rs` (list and status onto `zfs_query`, scrub `zpool_scrub`, create/destroy as above), `datasets.rs`, ZFS half of `quotas.rs`, ZFS half of `snapshots.rs` (`zfs_snapshot`, `zfs_snapshot_destroy`, `zfs_rollback` with `destroy_newer`, `zfs_clone`, `zfs_query` snapshots/exists/dataset_names, send and receive to a file through `zfs_send_to_file` / `zfs_receive_from_file`). Behaviour that changed, stated: a recursive snapshot is one typed snapshot per file system (not atomic across them); the `compressed` flag of a send to file no longer adds a gzip layer and a `.gz` stream is refused on receive (no `sh -c` pipelines); rollback, destroy and the rest only work on datasets the helper marked, so existing NAS datasets must be adopted (`horcrux-helperd adopt`) and the pool root listed in `zfs_roots`; a dataset's properties are limited to the list above.

**The rest bucket.** The `which`, `sudo` and `smartctl` sites were moved by the NAS-operations landing (`probe::which`, `mode_access`, `privops::smart_info`); this branch kept `nas/sysutil.rs::find_in_path` for the storage files (snapshot capabilities, iSCSI backend detection, `command_exists`: a walk over `$PATH` plus the sbin directories, no spawn). `sh -c` in the scheduler's custom job and the replication pre/post script: the script is now the absolute path of an executable file run directly (`sysutil::script_path`: no blanks, not world-writable), never a shell line. `sh -c` that remains: the replication pipelines (`zfs send | ssh ... zfs receive`, `nc`, btrfs send/receive; 6 sites, see round 2) and `savestate.rs`/`lxc.rs` (other groups).

**Hostile tests** (`crates/horcrux-helper/tests/nas_hostile.rs`, 16): not listed / no sysfs / link to an unlisted disk; the system pool's disk (zpool status lists a partition); a disk with a mounted partition at `/`, `/boot`, `/boot/efi` and elsewhere; another product's LVM physical volume, ZFS pool or md array; a disk with ext4, LUKS, a partition table or an unknown signature (refused for create and wipe); holders on the disk and on a partition, swap, a running VM; a signature that differs from the helper's record; request shape (bad layout, too few disks, duplicates, option-like names, extra fields); a bad disk among good ones creates nothing; dataset operations (unmarked, outside the roots, property outside the list, bad values, quotas of 0 or with odd names, odd hold tags, reads of datasets the policy does not name, pool destroy of a pool the helper did not make). Each refusal asserts that the fake tool never logged a `zpool create`, `wipefs --all`, `zfs set` or `zpool destroy`. One test uses a real loop device and the real `wipefs`/`mkfs.ext4` (root only, skipped otherwise): a blank loop device passes the guard, the same device with ext4 is refused.

**End to end** (`horcrux-api/tests/helper_disk_init_e2e.sh` with `examples/disk_lab.rs`, run by `ci/helper-e2e-all.sh`): real helper daemon under systemd and under OpenRC, four REAL loop devices, real `wipefs`, `mkfs.ext4` and `mount`; a blank one becomes a pool (fake `zpool` logs the command with the resolved device), the ext4 one, the mounted one and `/dev/null` are refused and the file system is still on the ext4 disk, `disk_wipe` of the ext4 disk is refused, the upgraded install (policy without `pool_devices`) refuses everything, and with the switch off the same `zpool create` command line runs with no guard. Green on rw-man-04 for both init systems.

**Not proven:** `zpool create` and `zpool destroy` against real ZFS (no ZFS in the lab): the command line and the record round trip were tested with stand-in tools, and the claim that `wipefs --parsable` prints the same rows after the pool was created as right after is the design's assumption, not observed for a ZFS label. The `zfs` sites run through a fake. Linux quota tools (`setquota`, `quota`, `quotaon`, `quotacheck`, `repquota`, 9 sites in `quotas.rs`), btrfs/LVM snapshot sites and the replication pipelines are not moved. `LuksOpen` was not written: the NAS crate never opens LUKS (`crypt_volume_open` exists for the save location).
### NAS iSCSI target, quotas, snapshots (containers-and-NAS round 2, group nasstorage)

| Operation | What it runs | Gate |
|---|---|---|
| `nas_target {iqn, verb: create}` | `targetcli /iscsi create IQN`, `.../tpg1 set attribute authentication=0 generate_node_acls=1 demo_mode_write_protect=0`, `saveconfig` | `iscsi_targets` (exact, or a prefix ending `*`; empty = none) |
| `nas_target {verb: delete}`, `{enable: on}`, `{acl: initiator, add}`, `{acl_list}` | `/iscsi delete IQN`; `tpg1 set attribute demo_mode_write_protect=0\|1`; `tpg1/acls create\|delete INITIATOR`; `acls ls`; each change then `saveconfig` | same; initiator is an `IscsiIqn` (class `[A-Za-z0-9.:_-]`, `iqn.`/`eui.`/`naa.`) |
| `nas_target {verb: chap {user, secret}}` | `targetcli` with no argument; the commands `cd .../tpg1`, `set auth userid=U password=S`, `set attribute authentication=1`, `saveconfig`, `exit` go in on **standard input** | same; the secret has no blank, control character, quote, backslash, `#` or `;`; on failure the tool's text is not returned (it may repeat the line) |
| `nas_target {verb: lun_block {lun_id, zvol}}` | `targetcli /backstores/block create blk-NAME /dev/zvol/NAME`, `.../luns create /backstores/block/blk-NAME N`, save; writes the mark `.horcrux-lun-IQN-N` (`block:blk-NAME`) in `iscsi_target_roots[0]` | `iscsi_targets`; the zvol strictly below a `zfs_roots` name AND carrying the helper's mark; the LUN number unused |
| `nas_target {verb: lun_remove}`, `{backing_remove}` | `.../luns/lunN delete`; `/backstores/fileio\|block delete NAME` (and the image `diskN.img` for a file LUN), the mark removed, save | the mark must exist (the helper made the LUN); the name in the mark is `[A-Za-z0-9._-]` only |
| `nas_target_global {step: list\|sessions\|save\|restore}` | `targetcli ls /iscsi -d 1`, `sessions detail`, `saveconfig`, `restoreconfig` | `iscsi_targets` not empty |
| `nas_fs_quota {path, step}` | `setquota -u\|-g NAME SOFT HARD 0 0 PATH`, `quota -u\|-g NAME -w -p -f PATH`, `repquota -u\|-g -n -p PATH`, `quotaon -p PATH` (then `quotaon -vug PATH`), `quotacheck -vugm PATH` | PATH below a `[nas] roots` entry (never `/`, `/etc`, ...); NAME a `QuotaAccount` (no leading `-`); limits at most 2^50 KiB. The old `quotaon -a` and `quotacheck -a` (every file system of the host) are gone: a step names one path |

File LUNs use the existing `target_lun_create` / `target_lun_delete` (the helper makes the image below `iscsi_target_roots[0]`, so the
`path` of an `IscsiLun` of type file is not used) and zvol backings use `zfs_volume_create`, `zfs_set_prop` (compression) and `zfs_destroy`.
The LIO `target` unit is a `ServiceUnit` (`Target => "target"`); add `target` to `services` in the policy. Btrfs snapshots use
`btrfs_snapshot` and `btrfs_subvol_delete`; LVM snapshots `lv_snapshot`, `lv_remove` and `lvm_query lvs`. The Btrfs listing, the snapshot
info (`btrfs subvolume show`) and the size (`du -sb`) are plain `std::fs` (a subvolume's root directory has inode 256; the size is a walk).

**Changes in what the NAS offers** (the price of having no free command line): no tgtd; no ramdisk or pass-through (`pscsi`) LUN (use a
zvol or an image file); no zvol block size (`zfs create -b`); a block LUN must be a zvol the helper made, and a Btrfs snapshot only of a
subvolume the helper made below a write root (`rw_roots`); the LVM snapshot listing has no creation time (0); CHAP has one pair, as before
(`is_outgoing` made no difference); `list_sessions` still reports none (it did not parse LIO's output before either).

**Sites left in `replication.rs` (26) and why.** Not converted in this round: they are one design, not 26 small ones. The six `sh -c`
pipelines (`zfs send | pv | ssh host zfs receive`, the `nc` variant, local `zfs send | zfs receive`, and the two Btrfs send/receive
pipelines) need the helper to run both ends of a pipe and the remote end, which needs policy for destination hosts and the key the helper
may use (`replication_hosts`, a root-owned `replication_key`) and a streaming reply for progress; a request/reply helper that returns
after the transfer is a different protocol from the one the other operations use. The `ssh host zfs list/get/which zfs/df` checks, the
local `zfs list/get/bookmark/send -nP` reads, `rsync`, `pkill -f` for cancel, and `sendmail`/`mail` stay counted; the `nc` transport (clear
text, no authentication) should be deleted when that landing is made. No `sh -c` was added and none was hidden in another crate.

**Hostile tests** (`crates/horcrux-helper/tests/nas_target_hostile.rs`, 12): a target the policy does not manage for every verb (empty log); an
empty `iscsi_targets`; the create command lines; the CHAP secret on stdin and in no argument list; secrets that could carry a second command; a
LUN without the mark; a mark that names something else; a block LUN on an unmarked zvol, outside the roots, with an option as name, twice; request
shapes that carry a shell word or a tool; the ACL lines; a quota path outside the NAS roots (`/etc`, `/`, `..`), an option as account, a limit above
the ceiling, a host-wide `-a` never issued.

**End to end** (`horcrux-api/tests/helper_target_init_e2e.sh` with `examples/target_lab.rs`, run by `ci/helper-e2e-all.sh`): real helper
daemon under systemd and OpenRC, new and upgraded install, switch on and off; fake `targetcli` and quota tools log their call.

**Not proven:** anything against real LIO or real quota tools (fakes only). In particular that `targetcli` with no argument reads its
commands from a pipe the way the CHAP step needs (it does in configshell's non-interactive mode; not run here), and that the Btrfs inode-256
listing matches `btrfs subvolume list -s -o` on a real file system. Replication is not converted (above).

### What stays under the API account

`api/probes.rs` runs only fixed reads. The host link, address, port and VLAN
queries use ip and bridge. The directory and ticket queries use net, klist,
wbinfo, id, host, which and ldapsearch. These read public network state or
use the caller's own directory and Kerberos identity. The enum fixes each
argument layout, and the test enumerates every program. AD joins and leaves
are the typed `directory_join` / `directory_leave` operations (below); kinit and
kdestroy are excluded from this path and stay under the API account (below).

Cluster operations and Proxmox transfers construct SSH clients with
`horcrux_cluster::api_ssh`. The API account owns the SSH identity, agent and
known hosts. No SSH executable or SSH key is passed to the helper.
Import cleanup checks the dataset name and child list before requesting a
managed, idle dataset deletion. The sandbox reads image metadata through
`image_info`.

Host networking uses the network operations for bridges, VLANs, links and
ports. Address edits require the exact interface and CIDR in the root policy,
for example `interface_addresses = ["br0 192.0.2.5/24"]`. This list defaults
to empty. VLAN membership changes accept only IDs 1 through 4094 on a bridge
or its port. Bond creation remains unsupported in helper mode (`bond_create` exists for the root API that runs
the operations itself and answers `refused` in the daemon).
Remote play loads its table through the checked nftables ruleset operation.
The read probes also cover IP neighbors, findmnt and lsblk, and the address table
(`ip -j -4|-6 addr show`, `ip [-4] -o addr show dev X`) that the host network page and the
cluster console address read. The change calls of those pages are always typed operations, also
with the switch off: the root API runs the same code in its own process (`Ctx::direct`: no policy
check, no kind check by name, the tool's own answer for "exists" and "not found", as before). ZFS encryption
properties require a readable dataset. The zram service is policy-gated.

For local copies, `image_flatten` converts a readable source to a new qcow2
image under a write root. `image_compare` checks raw or qcow2 against a
readable qcow2. The helper refuses other import formats and direct RBD
overwrites. ZFS mountpoint queries are restricted to readable datasets.

Why each site that stays is unprivileged by nature (one line each; `python3 ci/privilege-ratchet.py list services` lists them):

- `handlers/probes.rs`: the one list of fixed reads (ip, bridge, klist, wbinfo, qemu/apt/systemd queries); read-only, public or own-identity state, every program named by a test, so it runs as the API account.
- `security/mod.rs` scan (grype, trivy): reads images and trees the API account can read and writes only into its own cache, inside the archive cgroup; running a scanner on untrusted data as root would be the wrong direction.
- `security/pentest.rs` unpack (xz, zstd, gzip, 7z): unpacks the API's own download into its own staging directory; no root file is read or written.
- `security/pentest.rs` gpg: verifies a signature with the API account's own keyring and files.
- `horcrux-cluster` `api_ssh` (ssh): peer calls use the API account's own keys, agent and known hosts; a root ssh would be the wrong identity.
- `node_shell.rs`: a login shell for the person who asked, under the API account on purpose; root here would be a root shell for the web page.
- `nas_handlers.rs` kinit: fills the API account's own Kerberos ticket cache; a root cache is of no use to the API.
- `auth/sysgroups.rs`: a spawn only when the API is itself root (direct mode); helper mode uses `sys_group_member`. Typed account creation and password setting would let a compromised API set any account's password.
- `convert/occlumency.rs` `Sh`: the host administrator's conversion tool (`emerge`, `rc-update`, ...), run by hand or by the installer as root, never by the manager service, under the rollback contract.
- ~~`monitoring/runtime_client.rs`~~: converted to typed `engine` calls (see "Container engines").

## Ceph administration, and every caller of the system-admin runner

`system_admin::run` / `run_secs` (`horcrux-api/src/api/system_admin/mod.rs`) is one function that starts any program as the API's account.
The ratchet counts it as one site (`Command::new` in `run_secs`), so none of the changes of this section lowers the ratchet number. **Moving a caller behind it is not a conversion**, and neither is deleting a caller from the ratchet
list: the number of root-needing callers behind it is what the table below keeps honest.

### Ceph: three typed operations

| Operation | What it is | Gate |
|---|---|---|
| `ceph_admin_read` | one verb of `status`, `mon_dump`, `osd_tree`, `osd_dump`, `pool_ls_detail`, `df`, `crush_rule_dump`, `versions`: `ceph VERB --connect-timeout 8 -f json` with the policy's cephx identity | none (a read); the answer must fit one reply, `osd_tree`, `pool_ls_detail` and `osd_dump` are cut down to what the console reads first |
| `ceph_admin` | one typed change: `flag` (ten fixed names), `osd_mark` in/out, `osd_check` ok-to-stop / safe-to-destroy, `osd_purge`, `tune` (four recovery throttles, a number), `pool_create`, `pool_delete`, `crush_rule` | `ceph_admin = true` (default **false**, also after an upgrade). Pool changes also need the pool name in `ceph_pools`; `pool_create` refuses an existing pool; `pool_delete` refuses a pool a kernel RBD mapping on this node holds; `osd_purge` only takes an OSD the cluster shows **down and out** |
| `ceph_osd_local` | the OSDs of this node: `present`, `stop`, `start_all_openrc`, `create`, `remove` | `ceph_admin = true` (not for `present`, a read: the API account cannot look into `/var/lib/ceph`) |

Names (pool, rule, root, class) are `[A-Za-z0-9_.-]{1,64}` not starting with `.` or `-`; OSD ids are 0 to 9999; no request carries an option, a
path of a tool, a shell string or a free argument list. Nothing runs through a shell: the old `sh -c` lines for stopping, wiping and
restarting OSDs are now fixed command lists the helper builds.

**Disks.** `ceph_osd_local create` turns a whole disk into an OSD (`ceph-volume lvm create --data`), which writes the disk, so it passes the
**disk guard** of the SAN `vgcreate` first (`san::disk_guard_in`): the device is listed in `ceph_osd_devices` (by the path given and the path it
resolves to; an empty list refuses everything), is a block device known to sysfs, has no holder on the disk or its partitions, no mounted
partition (this covers the boot and root disk), is not swap, not held by a running VM, not a ZFS pool member, and `blkid -p` finds no
signature (no `blkid` = refusal). `ceph_osd_local remove` wipes a disk, but never one the request names: after `osd_purge` it reads the OSD's own
`block` link, and goes on only if the cluster no longer lists the OSD, the link names `/dev/ceph-*/osd-block-*` (ceph-volume's layout; on OpenRC
that link is required), the volume group holds that one volume and nothing else, and the OSD directory is not still a mount. The
disk-wipe path therefore needs facts only root can read and cannot be pointed at another disk.

**Policy a node needs once the switch is on** (commented in `deploy/helper/policy.toml`): `ceph_admin = true`, `ceph_pools = [..]` for the pools the console may create
and delete, `ceph_osd_devices = [..]` for the disks that may become OSDs. The unit gets `ReadWritePaths=-/etc/lvm` (LVM keeps its metadata
backups there; `/etc` is read-only for the unit otherwise).

**Switch off** (a root API, `Ctx::direct`): the same operations run in the API's process with no policy and no guard on the pool list, the disk list or the
purge state, and with the same command lines as before; the API's own checks (OSD in the tree, blank disk by `lsblk`, `confirm`, node role) are unchanged.

**What is not proven** (stated, not hidden): the tests use stand-in `ceph`, `ceph-volume` and LVM tools that log their arguments; a real cluster, a real
OSD disk and a real `ceph-volume lvm create` were not available. `ceph-volume lvm list` has no operation because nothing calls it. The
`osd_purge` wait for "down" (up to 20 s) is not exercised by a test. One request is limited to the client's 900 s.

### Link edits of the node's network page

`link_mtu` (576 to 9216) and `addr_flush` (`ip -4 addr flush`) join the link operations. Like `link_set_state` they take only bridges, VLAN and VXLAN
links; `addr_flush` also needs the interface named in `interface_addresses`. `system_admin/host.rs` (`POST /api/system/network/interfaces/:name`) now sends its address,
route, MTU and link-state edits through `host_net::network_command` (typed operations when the API is its own account, the same `ip` call in
the API's process when it is root). A physical NIC is therefore refused in helper mode: edit it on the console of the node.

### Imports: disks, libvirt, Proxmox datasets (second round)

| Was | Now | Gate |
|---|---|---|
| `vm_import.rs` `qemu-img info/compare/convert/resize` of an imported disk | `image_info`, `image_compare`, `image_convert`, `image_resize` in both modes (`call_within` 4 h 10 min for convert and compare) | the existing path gates; under the switch only raw and qcow2 sources are read (`SourceFormat`: a VMDK/VHDX/VDI parser is not run as root) |
| `vm_import.rs` `rbd resize` + `qemu-img convert` into an RBD image | `image_to_rbd` (new): resize, then `qemu-img convert -n` to `rbd:POOL/IMAGE:conf=..:id=..:keyring=..` built by the helper from its own policy | `ceph_pools`, managed image only, the same source gate |
| `libvirt_import.rs`, `import_cleanup.rs` `virsh list/domstate/dumpxml/net-dumpxml` | `Probe::Virsh(VirshRead)` in `probes.rs`: four fixed read verbs, a name that is empty or starts with `-` is refused, the URI is the process's `HORCRUX_LIBVIRT_URI` | read-only, the libvirt socket decides |
| `import_cleanup.rs` `virsh undefine --keep-nvram --keep-tpm` | `libvirt_undefine` (new): the helper asks `domstate` itself and refuses a domain that is not `shut off` | policy `libvirt_cleanup` (default on); fixed URI `qemu:///system` |
| `adopt.rs` `zfs get/list/clone/rename/create/destroy`, `zfs send \| zstream dump` (3 scanner sites) | `zfs_adopt` (new), one typed step per verb: `props` (five fixed property names), `local_props`, `changed_since` (the helper counts the data records of the incremental stream and destroys its temporary snapshot), `ensure_parent`, `clone`, `rename`, `unrename`, `destroy` | sources only below policy `adopt_sources` (empty by default: nothing is adopted), everything made only below `zfs_roots`; the clone carries `horcrux:guest` and the helper's mark; `destroy`/`unrename` need the mark; no property value comes from the caller (the helper reads the local properties itself and drops placement, size, share, key and user properties) |

In direct mode (the API is root) the same operations run in its own process, without the policy, exactly as the old calls did. Not done and why:

- `ct_move.rs`, `proxmox_import/mod.rs` `nice` and `guest_state/location.rs` were converted in round 3 (branch E, below).
- `auth/sysgroups.rs`: in helper mode only `gpasswd -a/-d` of a `horcrux-*` group is reachable and it already goes through `sys_group_member` (a name outside `horcrux-*`, `root` as the user, or any other tool is refused). The remaining spawn runs only when the API is root (direct mode): `groupadd`, `useradd`, `userdel`, `chpasswd` of Add User. Typed account creation and password setting would let a compromised API set the password of any account, so it stays a host administrator's task in helper mode and one counted site in direct mode.

### Every caller of `run` / `run_secs`, classified

(a) = needs root: typed operation, or listed under "left". (b) = unprivileged by nature: stays, with the reason.

| Caller | Program | Class |
|---|---|---|
| `ceph_admin.rs` (8 `run_secs` sites: the `ceph` read and change wrappers, four `sh -c` lines, `ceph-volume` zap and create; they were reached by 28 calls: status, monitors, OSD tree, pools, rules, flags, tuning, OSD in/out/remove, OSD create) | `ceph`, `ceph-volume`, `sh` | (a) **converted** to `ceph_admin_read`, `ceph_admin`, `ceph_osd_local` |
| `ceph_install.rs` `ceph_json` (1 `run_secs` site, 3 calls: `versions`, `osd dump`) | `ceph` | (a) **converted** to `ceph_admin_read` |
| `ceph_admin.rs` `create_osd` | `lsblk` | (b) reads what the kernel and udev publish; the helper repeats the check with its own guard |
| `system_admin/host.rs` interface edits (7 sites) | `ip` | (a) **converted** (`link_mtu`, `addr_flush`, `interface_address`, `route_default_set`, `link_set_state`) |
| `system_admin/host.rs` `ip -j -d addr/route show`, `timedatectl list-timezones`, `locale -a` | `ip`, `timedatectl`, `locale` | (b) netlink dumps and the tzdata and locale lists are world-readable |
| `security/pentest.rs` `free_gb` | `df` | **now a real syscall**: `statvfs(2)` |
| `security/pentest.rs` download side (`qemu-img info`, `qemu-img convert` of the unpacked image, ISO tools `xorriso`/`genisoimage`/`mkisofs` for the answers disc) | `qemu-img`, `xorriso`, ... | (b) the files are the API's own, in its pentest library and staging directory |
| `security/pentest.rs` VM disk from the template (`qemu-img convert`, `qemu-img resize` into the VM's disk directory) | `qemu-img` | (a) **converted** to `image_ingest` (below); the call may run for hours, so its client waits `4 h + 10 min` instead of the usual 900 s |
| `system_admin/packages.rs` (`apt list`, `apt-cache search`, `dpkg-query`) | apt tools | (b) read the package database |
| `system_admin/services.rs` (`rc-service -l`, `rc-update show`, `systemctl list-units`/`list-unit-files`, `ps`) | init tools | round 3: `/etc/init.d` and `/etc/runlevels` are read, the systemd listings are fixed probes; changes go through `service_control` |
| `system_admin/logs/mod.rs` (`journalctl --list-boots`, `-F`) | `journalctl` | (b) needs the account to be in `systemd-journal`/`adm`, not root |
| `system_admin/diagnostics.rs` (`ip route show default`, `PROGRAM --version`) | `ip`, tool names | (b) |
| ~~`security/mod.rs` `docker images` / `podman images`~~ | **now the `engine` `image_list` call** | typed call of the helper |
| `sdn_zones.rs` (the 15 changes: carriers, `ip addr`, `bridge fdb`, `nft`) | `ip`, `bridge`, `nft` | (a) **converted** to typed operations (`bridge_create`, `vlan_create` with `protocol`, `vxlan_link`, `fdb_flood`, `link_mtu`, `bridge_port_add`, `link_set_state`, `link_delete`, `interface_address`, `nft` / `nft_ruleset`, `link_ipv6_off`, `ip_forward_on`); the status page's `ip -j ... show` and `bridge fdb show` stay (b): netlink dumps any account may read |
| `sdn_cni.rs` `lxc-info` (through `runtime_client`) | `lxc-info` | (a) **converted** to `lxc_init_pid` |

The security group's change (landed on main as `helper-rest-sec-20261230`) converted the callers `ids_api.rs` (`auditctl`, 5), `boot_environments.rs` (`horcrux-be`, 2), `security/mod.rs`
(`sshd -T`, `nft list tables`) and `diagnostics.rs` (`nft list ruleset`); they are no longer callers of the runner.

**Root-needing call sites left behind the runner: none.** The 15 change sites of `sdn_zones.rs` and the two `qemu-img` calls into a VM's disk directory
became typed operations in the change `helper-rest2-sdn`; what the runner still starts is a list of reads and of tools that work on the API's own files (the table
above, class (b)): `rc-service -l`, `rc-update show`, `systemctl list-*`, `ps`, `timedatectl list-timezones`, `locale -a`, `journalctl --list-boots` and `-F`, `ip route show default`,
`PROGRAM --version` of the diagnostics page, `docker images` / `podman images`, the SDN status reads, and the pentest download side (`qemu-img info`/`convert` of the
API's own library file, the ISO tools for the answers disc). A new caller that needs root must be a typed operation; it is not allowed to stand behind `run`.

### SDN zones: carriers, flood lists, gateway addresses and the SNAT table

| Operation | What it is | Gate |
|---|---|---|
| `bridge_create` (`up: false`) | the zone's bridge, left down until its IPv6 and addresses are set | as before (kind checks); `up` defaults to true |
| `vlan_create` (`protocol: dot1q\|dot1ad`) | the customer VLAN carrier, or the QinQ service device (802.1ad on the uplink) | the parent exists and is not a VXLAN link or a tap; an existing name must be a VLAN link |
| `vxlan_link` | `ip link add vx<vni> type vxlan id VNI dstport PORT [local L]`, enslaved to the zone's bridge | the name is `vx<vni>`; the bridge is a bridge and matches `sdn_bridges`; the local address is unicast; VNI 1 to 16777215, port not 0 |
| `fdb_flood` | one head-end replication entry `00:00:00:00:00:00 dev DEV dst D` (append or del) | `DEV` is a VXLAN link (sysfs); `D` is a unicast address; the MAC is fixed |
| `link_ipv6_off` | `disable_ipv6 = 1` of one zone bridge | the device is a bridge matching `sdn_bridges`; the file is `/proc/sys/net/ipv6/conf/DEV/disable_ipv6` |
| `ip_forward_on` | `net.ipv4.ip_forward = 1` for the node that masquerades SDN subnets | `sdn_bridges` is not empty |
| `interface_address` | the gateway address of a zone's subnet | the pair is in `interface_addresses`, or the device is a bridge matching `sdn_bridges` |
| `nft_ruleset` | `table inet horcrux_sdn` created, dropped and loaded in one transaction (the file `nft -f` of old, now on stdin, and atomic) | `horcrux_sdn` matches the default `nft_tables` (`horcrux_*`) |

MTU, link state, enslaving and deleting links use the operations of the node's network page (`link_mtu`, `link_set_state`, `bridge_port_add`, `link_delete`: bridges, VLAN and
VXLAN links only). Whether a link exists is read from `/sys/class/net`. **Policy**: `sdn_bridges = ["vn*"]` (default empty: a zone then gets its plain bridge and VLAN links, but no
VXLAN carrier, gateway address, IPv6 switch-off or IP forwarding, and the API says so). **Switch off** (a root API): the same code in the API's process, no policy, the tools' own
answers; the head-end list and the addresses are tolerated when they exist already, as before. The SNAT table is now replaced in one transaction instead of delete-then-load.

**What is not proven**: the lab runs real iproute2 on a dummy uplink in a container (VXLAN, 802.1ad and bridge links are the kernel's); the SNAT table is checked as text by the helper's
`nft_ruleset` validator and by fake `nft` in the unit tests, not loaded into a real nftables of a router.

### Template images into a VM disk (`image_ingest`)

The pentest template library is written by the API account, so it cannot be a read root (those must be closed to the API). `image_ingest` reads one file from a directory the policy
names in `ingest_roots` (default `/var/lib/horcrux/pentest-images`): `openat2` with `RESOLVE_NO_SYMLINKS` (no component may be a link, so the API cannot swap one for a link to a root
file), a regular file, copied by the helper into a private file `.NAME.ingest` next to the new disk (the copy cannot change under the helper), `qemu-img info -f qcow2` must show no backing file
and no external data file, then `qemu-img convert -f qcow2 -O qcow2` into the new disk below a write root and, only when the requested size is bigger, `qemu-img resize`. A failure removes the
copy and the new disk. The call has no helper-side time limit; the API's client waits `4 h + 10 min` for it (`call_within`). With the switch off the API converts into a temporary file and renames it, as before.

`lxc_init_pid` answers `lxc-info [-P PATH] -n NAME -p -H` (a read; the path must be in `lxc_paths`, default `/var/lib/lxc`).

### Round 3: what changed in the services family (branch `helper-rest3-real`)

Every change below is a typed operation, a real syscall, a read of the file the tool itself reads, or a request on the runtime's own socket. Nothing was moved behind another counted function, and no uncounted crate got a spawn.

| Was | Now |
|---|---|
| `gather.rs`: `docker ps -a`, `podman ps -a` | `horcrux_common::runtime_socket`: `GET /containers/json?all=1` over the runtime's unix socket with `std::os::unix::net::UnixStream`. Docker: `$DOCKER_HOST` or `/var/run/docker.sock`; Podman: `$CONTAINER_HOST`, `$XDG_RUNTIME_DIR/podman/podman.sock`, `/run/podman/podman.sock`. Only GET, request path checked, answer capped at 16 MiB, 30 s |
| `runtime_client.rs`: docker/podman `ps`, `inspect` PID, `lxc-ls`, `lxc-info -p`, `incus|lxc query` | socket reads (same module), `lxc-ls` = directory read of the LXC path (`lxc.lxcpath` of `/etc/lxc/lxc.conf`, default `/var/lib/lxc`), `lxc-info -p` = the helper's `lxc_init_pid`. The allow-list now also refuses `.` and `..` as a name. Incus/LXD state changes stay a command (see the table) |
| `security/mod.rs`: `docker|podman images` | `GET /images/json` over the socket |
| `init.rs` direct-mode fallback | `service_control` runs in the process of a root API (the `Direct` backend, no policy check) and in the daemon (policy `services`). New verbs `boot_enable`, `boot_disable`, `boot_enabled` (`systemctl enable|disable|is-enabled`, `rc-update add NAME default|del NAME|show`) are held to the same `services` list as start and stop. A service the closed list does not name (the services page of a root API, the GPU hand-off) uses `service_control_local`, which the daemon refuses always. Direct mode keeps behaving as before: the same tools with the same arguments, now with a cleared environment and a 15 minute limit |
| `system_admin` runner, `rc-service -l`, `rc-update show` | read of `/etc/init.d` and `/etc/runlevels/*` |
| runner: `timedatectl list-timezones`, `locale -a` | `tzdata.zi` / `zone1970.tab`, `usr/lib/locale` directories and the names in glibc's `locale-archive` |
| runner: `ip route show default`, `ip -j -d route show` | `/proc/net/route`, `/proc/net/ipv6_route` |
| runner: `ip -j -d addr show` | the existing `Links` and `AddrJson` probes, joined by interface name |
| runner: `dpkg-query -W` | `/var/lib/dpkg/status` |
| runner: `bridge fdb show`, status page `ip` reads | existing `Ports`, `Addresses` probes, new fixed probe `FdbShow` |
| runner: `systemctl list-units`/`list-unit-files`/`show`, `journalctl --list-boots`/`-F`, `apt list --upgradable`, `apt-cache search --names-only`, `qemu-system-* --version` | new fixed read probes in `probes.rs` (`SystemdUnits`, `SystemdUnitFiles`, `SystemdMainPids`, `JournalBoots`, `JournalUnits`, `AptUpgradable`, `AptSearch`, `Version(Qemu)`): no caller argument except a name that may not start with `-`. These have no file or syscall equivalent (D-Bus, the journal format, apt's cache). They are in the one probe list, the site `probes.rs` stays and is named |
| runner: `lsblk` of `create_osd` | the existing `DiskList` probe (now with the `RO` column), the entry of the device is picked from the tree; the helper checks the disk again |
| runner: pentest `qemu-img info`, `qemu-img convert` of the unpacked download | root API (switch off): `image_info` and `image_convert` run in the process, any format as before. Switch on: the header of the file is read (qcow2 magic, no backing file, no external data file, virtual size); **a template image that is not qcow2 is refused with a clear message under the switch** (the daemon reads qcow2 and raw only, and the helper roots do not include the pentest store). This is a narrowing with the switch on |
| runner: pentest `xorriso`/`genisoimage`/`mkisofs` for the answers disc | typed `answers_iso` (volume id `HXANSWERS`, one file whose name is `[A-Za-z0-9._-]{1,64}`, not starting with `.` or `-`, at most 24 KiB, only below a write root, new file only). This also fixes the disc for a VM directory the API cannot write |
| `nas_kerberos_kdestroy` | removal of the user's own ticket cache file, see above |

Scanner count of the services family after this branch: 15 (was 19). The runner is deleted, not left as a stub.

### Round 3, branch E: the last sites that needed root (`helper-rest3-root`)

Scanner count of the services family: 10 (was 15). Each was a real typed operation with hostile tests (a fake tool log that stays empty on refusal, or, where the refusal comes while an archive is read, a tool that never received the member); no call was moved behind another counted function.

**Runtime sensor (Falco): `sensor_start`, `sensor_stop`, `sensor_status`.** The API sends typed settings (program, plug-in directory, extra rule files, disabled rule names, CPU percent, memory MiB, nice, an opaque tag). The helper renders Falco's configuration itself (JSON lines to a file, standard output off, rules from the curated file that ships inside the helper), in `falco_dir` (root-owned, closed to the API), and supervises one process on a dedicated thread: its own cgroup (`cpu.max`, `memory.max`, swap 0; the reason is reported when cgroup v2 is missing), nice, pid record, death with the helper; the nice value is the setting's. The program must be in `falco_binaries`, the plug-in directory below `falco_plugin_dirs`, rule files below `falco_rules_dirs`, each root-owned and closed to the API, no link. The API tails `sensor-output.jsonl` (a name that is never the API's own event store `events.jsonl`; root:API group, 0640, so the API can read it and can neither write nor replace it; the helper rotates it at 32 MiB) and asks `sensor_status` every few seconds for exit text and stderr; one reader holds the open file, its inode, offset and the generation together (`runtime_reader.rs`): the same generation again changes nothing, a rotated file is read to its end before the new one, a new generation is read once from its start, and the position is saved in the API's own directory (`security/runtime/reader.json`) so a restart continues there; a running sensor with no saved position is adopted at the end of the file. The event store refuses a second copy of a line (key: generation, inode, byte offset). A request never carries an argument, an environment or a configuration path. With the switch off, the root API runs the same code in its process with a directory of its own.

**Container bundles: `tar_extract`, `tar_create`.** The API writes the bundle it received, or reads the one it sends, as a `.tar` FILE in a scratch directory (`.stage-*`, made by `backup_scratch`) directly below a `move_roots` directory; the stage is a directory below the same root that only root can write. Nothing streams over the socket. Extraction reads the archive once and checks every member before it is handed to GNU tar (`--numeric-owner --xattrs --same-owner -p`, cleared environment, archive cgroup, idle priority): no absolute name, no `..`, nothing written below a link the archive made, hard links only to earlier regular members, no block device, only a short list of character devices, no `g` extended header; a refused bundle leaves no stage. Creation is `tar -cSf -` of the stage's top level with numeric owners and xattrs; a top-level link (the LXC container directory) is followed only into `lxc_paths`. Residual, stated: the content of a peer's bundle (for example the container's own config file) is the peer's; the operation guarantees where files land and with what ownership, not that the content is trustworthy, and the move path stays in the root-only containers family. The unit now has `CAP_MKNOD` and `CAP_SETFCAP` (device nodes and file capabilities of a container file system).

**`nice` wrapper of `proxmox_import/mod.rs`: deleted.** The image operations (`image_convert`, `image_compare`) now set `setpriority` 19 and the idle I/O class themselves (`ioprio_set`), and the LXC mount-point copy is `treecopy.rs`, a syscall copier (FICLONE, else `SEEK_DATA`/`SEEK_HOLE` with `copy_file_range`; symlinks, hard links, devices, owners, xattrs, times) in its own thread at idle priority; a remote mount point arrives as a bundle through `tar_extract`. `libvirt_import.rs` lost its `nice` too. (The progress percentage of an image import that was lost here is back, see "Scan mounts, conversion progress and the ZFS mount race".)

**Encrypted save location: `crypt_volume_query`, `crypt_volume_create`, `crypt_volume_open`.** A volume is a LUKS2 FILE (`{kind: luks, image}`, below `crypt_roots`) or a ZFS dataset (`{kind: zfs, dataset}`, matching `crypt_datasets`, default `*/horcrux/saved-state`); never a device, so there is no disk to wipe and no disk guard beyond that. The mount point must be an exact entry of `crypt_mountpoints`. The key is a file only root can read: the first existing entry of `crypt_key_files` (regular, 0400, not owned by the API) or one created from `/dev/urandom` (0400, created once, never replaced); it is never on a command line, only its file name is. An existing image is opened only if it is a regular file (no link, no device) the API can neither own nor write. Creation allocates the space (not sparse), `luksFormat` (luks2, aes-xts-plain64, 512 bit, pbkdf2 with 1000 iterations because the key is 256 random bits), `open`, `mkfs.ext4`, and mounts with the mount(2) system call on a descriptor of the directory opened without following links; the top of the volume is then handed to the API account (0700). ZFS: parent dataset `canmount=off`, `zfs create -o encryption=aes-256-gcm -o keyformat=raw -o keylocation=file://KEY -o mountpoint=... -o quota=...`; `open` refuses when the dataset's own mount point is not the listed one. The ZFS mount goes through `zfs mount` (or `zfs create`), which resolves the mount point path itself; the race on that path is closed by checks around it, see "Scan mounts, conversion progress and the ZFS mount race". The LUKS file lives in `crypt_roots` (default `/var/lib/horcrux/saved-state/vault`) and the mount point is the save directory's default, so a node with a different data directory needs both lists in its policy. The node's own `findmnt` reads became a parser of `/proc/self/mountinfo`.

Not exercised against the real thing: cryptsetup, mkfs, mount(2) and ZFS encryption (no device-mapper or ZFS in the lab image): only the arguments and refusals, with fake tools (`crates/horcrux-helper/tests/root_hostile.rs`), and the refusals and a query against the real daemon (`helper_root_init_e2e.sh`). The sensor and the bundle operations ran against the real daemon under systemd and OpenRC, with a fake Falco.

## Scan mounts, conversion progress and the ZFS mount race (PM additions, 2027-01-01)

**Scan and import mounts.** `scan_mount` keeps up to four mounts at the same time (`scan::MAX_SCANS`), each in a directory of its own: `/run/horcrux-scan` for the first, then `/run/horcrux-scan-1` to `-3`. The answer names the mount point; `scan_unmount` takes `mountpoint` (the one that was answered; without it only when exactly one mount is held, with two or more it is refused). A mount point the helper does not hold is refused. Attaching (the free nbd device is picked from sysfs) is one at a time: a request that arrives while another is being attached, or when all four slots are taken, is answered at once with "waiting for another scan: ..."; the API asks again every 2 s for up to 60 s (`vmscan.rs`, `SLOT_WAIT`) and then shows that text to the user, so nothing hangs silently. The same code runs with the switch off, so on and off now behave alike.

**Conversion progress.** `image_convert` has a new optional field `progress` (default false). When a client sets it the daemon starts `qemu-img convert -p`, reads the percentage from the tool's output and sends an interim frame `{"code":"progress","data":{"percent":N}}` for every whole percent before the answer. A client that does not set it gets exactly one answer, as before. `Backend::call_progress` is the client side (the daemon: interim frames; the switch off: the same code reads the tool in process). The import (`vm_import::verified_image`, used by the Proxmox and libvirt imports) feeds the percentage into the job that the page and the command line (`horcrux import ... status`) already show. Test: `a_conversion_streams_its_percentage_only_to_a_client_that_asks` (real `qemu-img`).

**ZFS mount race (crypt volumes).** `zfs mount` and `zfs create -o mountpoint=` resolve the mount point path themselves. The helper now opens the listed mount point without following links (`openat2`, `RESOLVE_NO_SYMLINKS`) BEFORE the mount (device and inode noted; the directory must not belong to the API account nor be writable by others) and AFTER it, and the new handle must be (1) a different directory than before, and (2) the device `/proc/self/mountinfo` names as a `zfs` mount of exactly that dataset at exactly that path. Otherwise the dataset is unmounted again and nothing is handed over; the API account's ownership (`fchown` on the verified handle, never on the path) only lands on the verified mount. An already mounted dataset is verified the same way before the hand over. A swap cannot be prevented (`zfs` looks the path up itself), it fails closed. Hostile tests in `root_hostile.rs`: path swapped for a link while `zfs` mounts, swapped back, a replacement that `mountinfo` does not call the dataset, a link before the mount (`zfs mount` never runs).

**What still differs with the switch off** (`off_switch_changes_nothing`), as of this landing:
- scan mounts, image progress, ZFS mount race: no difference any more (same code, same limits, same percentage).
- directory join: the password now reaches `net ads join` on stdin in both modes (group `dir` owns that; check its landing).
- fencing: with the switch off the API renders `fence.toml` from the device records before each call (`ha/fence_inventory.rs`); records that do not map exactly (another port, interface, URI, value layout, a second device for one node) are refused with the switch off as well, where the old direct code would have run them. Not changed here.

## NAS accounts, paths and include files (`nas_user`, `path_acl`, `config_install`, `config_remove`)

Policy table `[nas]` (`roots`, `accounts`, `id_min`, `config`); defaults: no roots, accounts on, id_min 10000, every include target on.

- `nas_user` (acts `user_add`, `user_update`, `user_remove`, `user_lock`, `set_password`, `smb_*`, `group_add`, `group_remove`,
  `group_member`, `ssh_keys`): only accounts that are members of the group `horcrux-nas` with a uid at or above `id_min`, and groups
  with a gid at or above it; the helper puts every account it creates into `horcrux-nas` and allocates new gids in the NAS range.
  Names are `NasName` (no leading `-`, no `:`); passwords go to `chpasswd` / `smbpasswd` on standard input and are cut from answers;
  `ssh_keys` writes `~/.ssh/authorized_keys` with handles relative to the home (no link followed), home below a NAS root, key lines
  must start with a key type (no `command=` options). After an upgrade, accounts made earlier must be added to `horcrux-nas` once
  (`usermod -aG horcrux-nas NAME`).
- `path_acl`: path below `nas.roots` only (never `/`, `/etc`, `/var/lib/horcrux`, `/boot`, `/usr`, `/root`, `/proc`, nor a parent of
  them); opened with `openat2(RESOLVE_NO_SYMLINKS)`; `fchown`/`fchmod` on the handle, recursion by directory-relative handles that skip
  links; no setuid/setgid bits; owner and group must be NAS ids or one of nobody, nogroup, users, nginx, www-data, ftp, proftpd, rsync;
  `setfacl`/`nfs4_setfacl`/`getfacl` get `/proc/self/fd/N` of that handle, never a path.
- `config_install` / `config_remove`: fixed directory and extension per target (`/etc/samba/horcrux.d/*.conf`, `/etc/exports.d/*.exports`,
  `/etc/nfs.conf.d`, `/etc/nginx/conf.d`, `/etc/nginx/htpasswd`, `/etc/proftpd/conf.d`, `/etc/proftpd/*.passwd`, `/etc/netatalk/horcrux.d`,
  `/etc/avahi/services`, `/etc/rsyncd.d`, `/etc/ssh/sshd_config.d`). The text is parsed by the helper against a closed list of
  directives (no `root preexec`, `include`, `ExecScript`, `pre-xfer exec`, `load_module`, `ForceCommand` other than internal-sftp, paths
  outside the NAS roots), written beside the file and renamed, then the service's checker runs (`testparm -s`, `nginx -t`, `proftpd -t`,
  `sshd -t`, `exportfs -ra`); a refusal puts the old file back. Samba, Netatalk and rsyncd main files get one `include` line, once.
  A parameter outside the closed list (for example arbitrary `extra_parameters`) is refused, not passed on.
Tests: `crates/horcrux-helper/tests/nas_ops_hostile.rs` (fake tools, log empty on every refusal).

NAS crate conversion (`crates/horcrux-nas/src/nas/privops.rs` is the only place that calls the helper): smb, nfs, afp, ftp, webdav,
rsync, time machine, the auth module, ACLs and the scheduler now call typed ops; the share include files live at
`/etc/samba/horcrux.d/nas.conf`, `/etc/exports.d/horcrux.exports`, `/etc/netatalk/horcrux.d/nas.conf`, `/etc/proftpd/conf.d/horcrux.conf`,
`/etc/nginx/conf.d/webdav-<id>.conf`, `/etc/rsyncd.d/nas.conf`. `privops::probe` is the one counted `Command::new` of the crate, with a fixed
program list for unprivileged queries (`smartctl` only as `--scan --json`). Service start/stop/reload go through `service_control`;
pgrep became a /proc scan and session kills a checked `kill(2)`.
Sites left in this group and why: `auto.rs` 2 (generic node runner and ssh, unprivileged); `scheduler.rs` 2 (`sh -c` of a user job,
`zpool scrub -p` for which there is no pause op yet); `s3.rs` 4 (minio `--version` x2, mc client, the minio server child);
`afp.rs` 1 (`dbd -r`); `ftp.rs` and `webdav.rs` 1 each (`openssl req`, needs a TLS install target); `webdav.rs` 1 (`certbot`);
`smb.rs` 2 (`smbcontrol close-share`); `privops.rs` 1 (probe).
Known limits: `idmapd.conf` is still written directly; webdav enable/disable still use sites-available/enabled; digest auth files are
not supported; `$apr1$` htpasswd entries are not verified (bcrypt is written); rsync and proftpd secrets are group-readable by the API gid.
Upgrade note: NAS accounts made earlier must join `horcrux-nas`.

## Container engines: the `engine` operation (group engines of the containers and NAS task)

**Decision: (b), the helper owns the engine socket and exposes typed calls. Not (a), rootless Podman under a `horcrux-ct` account.**

Reasons, in the order they decided it:

1. The product runs four engines (Docker, Podman, Incus, LXD) and existing installs have containers in Docker and in Podman's root storage. Rootless Podman covers one of them, moves its containers into another account's storage and leaves every existing container where the API account cannot reach it; Docker, Incus and LXD have no rootless mode that keeps the containers the users already have.
2. Membership in `docker` or `incus-admin` is root (anyone who can create a container can mount `/`), so with the API as its own account there is no third option between "the API holds the socket" and "someone else holds it". The helper already is that someone, with a closed policy the API cannot change.
3. What the product asks an engine for is small and fixed (create with env, ports, volumes, network, command; start, stop, remove, pause, exec, logs, stats, commit, networks, volumes, images). A typed call set that has no field for the dangerous things is a smaller attack surface than a socket.

What the calls cannot say (there is no field, a request that carries one does not parse, `deny_unknown_fields`): `privileged`, a host PID/IPC/UTS/user/cgroup/network namespace, devices, capabilities, security options (seccomp, AppArmor, SELinux), `volumes_from`, an entry point, a driver or driver options of a network, a label in another namespace than `horcrux.*`, and the managed mark itself. What the helper checks on top:

* **Mark.** Everything it creates carries `horcrux.managed=1` (Docker, Podman: label; Incus, LXD: config `user.horcrux.managed`). It changes, reads the log of, executes in or inspects only marked containers; networks and volumes only when marked. A container older than the helper has only `horcrux.id`: it counts while the policy key `engine.legacy_label` is on (default), networks and volumes of that time are not managed and the helper refuses to remove them (remove them by hand once). Incus and LXD instances an administrator made are not marked: `start`, `stop`, `restart`, freeze and `migration.stateful` work on names listed in `engine.instances` (patterns); exec, copy, log and removal never.
* **Bind mounts.** A host directory must resolve (every symlink followed) below `engine.bind_roots` (default `/srv`, `/mnt`, `/var/lib/horcrux/container-data`, `/var/lib/horcrux/volumes`), must not be a socket and is never `/`. Named volumes need no entry. A path containing `:` is refused.
* **Namespaces are pinned private at create** (`IpcMode`, `CgroupnsMode`, `UTSMode`, `PidMode`, bridge network), not left to the engine's own defaults: real Podman images ship a `containers.conf` with host namespaces, found in the lab.
* **Audit before start and exec.** The helper reads the stored configuration of the container and refuses it when it is privileged, shares a host namespace, has devices, added capabilities, an unconfined seccomp/AppArmor/label option, `volumes_from`, sysctls, a cgroup parent, an unknown runtime, a mount type other than volume, tmpfs or an allowed bind. So a container somebody made by hand and labelled, or a directory swapped for a link after create, is found at the start. The request then uses the container's full id found by the check, not its name.
* **Exec** has no terminal, no input, no user, no environment and no workdir: the container's own user, a bounded time (default 30 s, at most 600) and at most 24 KiB of each output stream. Incus and LXD instances are audited (privileged, `raw.*`, devices other than disk below the roots, nic, proxy) before exec.
* Answers are typed and bounded (lists are cut to fit one frame, `truncated` says so).

With a root API (`HORCRUX_HELPER` off) the same calls run in the API process against the engine socket with no policy check, like every other operation; the command line client is not used in either mode. The client is `horcrux_container::engine::Engine` (`DOCKER`, `PODMAN`, `INCUS`, `LXD`), stable: calls are added, not changed.

Policy (`[engine]` table of `policy.toml`): `bind_roots`, `legacy_label`, `instances`, `docker_socket`, `podman_socket`, `incus_socket`, `lxd_socket`.

### A missing, moved or stopped engine socket

Before this round the API ran the engine's command line client. The Podman client needs no service at all, so a host that never enabled
`podman.socket` ran containers anyway; a normal update must not break that. The helper therefore behaves per engine:

| Engine | No socket | Socket file without a service behind it | Socket somewhere else (rootless, `DOCKER_HOST`) |
|---|---|---|---|
| Podman | **the helper starts `podman system service --time 120` itself**, on `<run_dir>/horcrux-podman/podman.sock` (directory of root, mode 0700, so nobody else reaches it); it ends by itself after 120 s without a request and the next call starts it again; a stale socket file is replaced. Under systemd the service is a transient unit `horcrux-podman-service` (KillMode=process, not inside the helper's sandbox: the helper's capability bounding set would be inherited by every container); under OpenRC a child of the helper. No permanent service, nothing to enable, nothing to migrate. Off with `podman_on_demand = false`. | replaced as stale | `podman_socket` under `[engine]`, or `CONTAINER_HOST` in the helper's own environment: then that choice is the answer and nothing is started |
| Docker, Incus, LXD | the answer says "no docker socket on this host (looked at ...)" and what to do: `systemctl enable --now docker` or `rc-service docker start`, or set `docker_socket` (`incus_socket`, `lxd_socket`) under `[engine]` in `/etc/horcrux/helper/policy.toml` | "the docker service does not answer on its socket: start it (systemd: ...; OpenRC: ...)" | `<engine>_socket` under `[engine]`; `DOCKER_HOST` with a non-unix value means no local engine |

The helper does not start Docker, Incus or LXD: those are daemons with state and the administrator's own configuration. These answers are
`Failed` (shown as the operation's error text), never an internal error. Tests: `engine_hostile.rs` (on-demand start, idle end and restart, a
foreign symlink as service directory refused, the messages), and the e2e (`helper_services_init_e2e.sh`): containers made before the update in a
host without any Podman socket are listed, started and stopped through the helper, on systemd and OpenRC, switch on and off.

### Item d: `runtime_client.rs` (incus/lxc start, stop, `migration.stateful`)

Decided: **moved into the helper.** The earlier reason to leave it ("the `incus-admin` group grants what the command needs, no root is involved") is wrong under the model above: `incus-admin` is a root-equivalent group, so an API account that is a member is not without root. The calls are now `engine` calls (`stop` with `force` or `stateful`, `start`, `instance_stateful`), refused for instances that neither carry the mark nor match `engine.instances`. The asynchronous operation of Incus is waited for inside the call (the helper follows `/1.0/operations/ID/wait`, at most the call's own time limit). Docker/Podman `ps` and `inspect` PID of the same facade are `list` and `inspect` calls.

### What changed in this round (sites)

| Was | Now |
|---|---|
| `podman.rs` (12), `docker.rs` (11), `incus.rs` (9), `lxd.rs` (9) | `Engine` calls; `docker create` pulled a missing image, so `create_pulling` pulls once on "no such image" |
| `cnetwork.rs` (12, bollard and CLI) | `network_*` calls; only bridge networks are created (a `--driver` other than `bridge` is refused with a message) |
| `veth.rs` (2) | `nic_names` (Docker, Podman: reads the container's own `/sys/class/net/*/iflink`, renames only a runtime-made `veth*` port) and `instance_host_name` (Incus, LXD: `host_name` of `eth0`) |
| `probe.rs` | Docker, Podman, Incus and LXD are probed by their `version` call (no socket and no client in `PATH`: "not installed"); the one spawn left is `lxc-start --version` of plain LXC, a fixed program list of one |
| `ws_handlers.rs` logs and events | polled typed calls (log `since` + RFC 3339 timestamps, events window), no stream on an engine socket |
| `runtime_client.rs` (item d) | typed calls |

### What is left, and why

* `ws_handlers.rs` `run_on_pty` (1): the terminal of an LXC container (`lxc-attach` on a PTY). **Interactive terminals in Docker and Podman containers are not available while the API runs without root** (they need a long-lived two-way stream on the engine socket, and a helper call is one request and one answer); the page says so, and the one-shot `exec` works. A PTY handed over by the helper (file descriptor passing on the helper socket) is the way to get them back; not done.
* `lxc.rs` (21 `Command::new` of the LXC tools and of the rootfs: `lxc-start/stop/attach/info/freeze/destroy/ls`, `e2fsck`, `resize2fs`, `losetup`, `mount`, `mkfs.ext4`, `zfs`, `tc`, `tar`, `cp`, `sh`): **LXC has no API**; its `lxc-*` tools run as root for a privileged container. Not converted in this round: a typed `lxc_ctl` operation (verbs start, stop, freeze, unfreeze, destroy, attach-exec with the name checked against `lxc_paths`) and the rootfs image operations are the work left; until then an API that runs without root cannot drive LXC containers beyond what `lxc_init_pid` reads. Documented, not hidden.
* `savestate.rs`, `transfer.rs`, `volume.rs`, `image.rs`, `stack.rs`: group `state`, built on the `engine` client (`commit`, `images`, `pull`, `volume_*`, `network_*` exist).
* `crates/horcrux-k8s` `helm/cli.rs` and `cluster/provisioner.rs` (2): the Helm client talks to a cluster's API with the API account's own kubeconfig, and `ssh` to a node uses the account's own keys; neither needs root or an engine.
* `convert/gather.rs`: the conversion tool, run by the host administrator as root, reads the engine sockets as that account (not the API). `metrics/container.rs` is now `engine` `list` and `stats` (Podman, then Docker).
* Not proven: Podman `stats` and `pause` (no cgroup in the nested lab container), Incus and LXD against the real daemon (no Incus or LXD in the lab; fake socket only), the switch-on-by-default flow.

