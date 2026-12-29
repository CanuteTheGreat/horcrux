# Horcrux: taking root away from the manager service

Status: family 1 (VM start) is built; family 3 (storage) is built for ZFS, images and the cloud-init seed, network mounts, LVM, BtrFS and Ceph RBD (iSCSI/SAN and backup below); family 2 (network) is built for Linux bridges, VLAN links, taps, default route and the Horcrux nftables tables, and not yet for VXLAN, Open vSwitch, CNI, host routes and nft scripts fed through `-f -` (see below); the service switch is **off by default** until every
family is done. Families 3 to 5 are not started. The live count of what is left is `ci/privilege-ratchet.json`.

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
| 2 | **Network** | `link_*`/`bridge_*` (bridges, ports, VLAN filtering, state, VLAN links), `route_default_set`, `nft` in tables Horcrux owns, `nft_ruleset` (a whole ruleset of a strict shape), `module_load` (a module of the policy's list) | built, with the gaps listed in "Family 2 in detail" |
| 3 | **Storage** | `zfs_volume_create`, `zfs_destroy`, `zfs_snapshot`, `zfs_snapshot_destroy`, `zfs_rollback`, `zfs_clone`, `zfs_volume_resize`, `zfs_set_compression`, `zfs_send_to_file`, `zfs_receive_from_file`, `zpool_scrub`, `zfs_query`, `disk_owner_release`; `image_*`, `cloud_init_iso`, `mount`/`umount`/`show_mount`/`gluster_query`, `lv_*`/`lvm_query`, `btrfs_*`, `rbd_*`/`ceph_query` (see "Family 3 in detail") | built |
| 4 | **Services** | start/stop/restart of a fixed list of units, host time and hostname, package-update trigger, kernel module load from a list, firewall of the host itself | not started |
| 5 | **Containers and NAS** | container runtime calls with the runtime's socket kept root-only (a docker group membership is root), Samba/NFS/targetcli exports on dataset paths | not started |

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

**Not converted yet (still counted by the ratchet as network calls):** VXLAN links, Open vSwitch, CNI, host route handling in `host.rs` other than the default route, other callers that load whole rulesets with `nft -f -` (the inter-domain policy store and its `vhost_vsock` load are converted, see below), macvtap and the rx-filter calls of the VM start path. A whole-ruleset `-f` load is a script, so it goes through one typed operation, `nft_ruleset`, whose script must have a strict top level: only `table F T`, `delete table F T` and `table F T { ... }` blocks (the block ends with a line that is exactly `}`, so `} table x {` is refused), every table on the policy's `nft_tables` list (default `horcrux`, `horcrux_*`, `hx_policy`), no `include`, `$`, backslash, backtick or control character, at most 40 KiB (the frame limit is 64 KiB). The inter-domain policy store (`horcrux-policy`) uses it for check, apply and remove and `list table` for its generation stamp. `module_load` loads only modules of the policy's `modules` list (default `vhost_vsock`, `vhost_net`, `tun`); the API's `vhost_vsock` load uses it. Limit: a ruleset in an allowed table can still be a bad ruleset for that table; the helper bounds *which* tables, not what rules they hold.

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
* Fuzz targets `helper_request` (the parser) and `helper_command_line` (the command-line check) run in `fuzz.yml`.

## Files the package ships, and how they were tried

| file | what |
|---|---|
| `deploy/systemd/horcrux-helper.service`, `deploy/openrc/horcrux-helper` | the root helper (`horcrux-helperd --policy /etc/horcrux/helper/policy.toml`), idle until the switch is on |
| `deploy/helper/policy.toml` | `/etc/horcrux/helper/policy.toml`, root-owned (`api_user = "horcrux"`; the other keys have documented defaults) |
| `deploy/systemd/horcrux-unprivileged.conf` | the systemd drop-in: `User=horcrux`, `HORCRUX_HELPER=on`, only `CAP_NET_BIND_SERVICE` |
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
