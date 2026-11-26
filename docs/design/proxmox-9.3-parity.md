# Proxmox VE 9.3 parity review

Status: review of `main` at 9d581e04 (2026-11-25) plus a live probe of the
published daily manager build. Each row was checked against the code and the
running API, not against docs or older comparison files.

Proxmox VE 9.3 shipped eight user-visible changes. This page records where
Horcrux stands on each one, what is missing, and the plan to close the gap.
Every item follows the project rules: nothing hard-coded (every value is a
typed key in the declarative config, the API and the UI), OpenRC and systemd
behave the same, standard ports, Incus/Podman preferred where a runtime is
involved, and features that need something the node lacks answer a
structured 424 with a reason instead of a 500.

## Summary

| # | Proxmox VE 9.3 feature | Horcrux today | Verdict |
|---|---|---|---|
| 1 | Installer: bond/LACP + VLAN-tagged management network | Installer management step takes one NIC with DHCP or a static address (`liveinst/app.py` `s_mgmt`); bonds are filtered out of the NIC list (`liveinst/system.py` `NIC_SKIP`); no VLAN field. Runtime bonds/VLANs exist after install (`crates/horcrux-cluster/src/cluster/nic.rs`, `crates/horcrux-sdn`). Now: management step and answer file take several NICs, bond mode (active-backup, 802.3ad with hash policy + LACP rate, balance-alb/tlb), miimon, VLAN id, DHCP/static; the live system builds the same link before the install; written as netifrc (OpenRC), systemd-networkd (systemd) or NetworkManager keyfiles (desktop) (`liveinst/netlayout.py`, `app.py`, `gui.py`, `consolemenu.py`, `tests/test_netlayout.py`); recorded in `/etc/horcrux/management-network.json`, shown and edited by `GET`/`PUT /api/network/management` (`horcrux-api/src/api/mgmt_net.rs`), page `/network/management` (`pages/mgmt_link.rs`) and declarative `management_network`; vmtest `tools/vmtest/scenarios/install_bond_vlan.py` (VLAN-only trunks, 802.3ad, HTTPS on the VLAN address at first boot, NIC failover) for both inits; it checks the port the node serves (8006 until the standard-ports change, which moves the web UI to 443, is on main). | done |
| 2 | Node maintenance mode per node in the UI, evacuates HA resources, back on exit | Any member from any member: `GET/POST /api/nodes/:node/maintenance`, `GET /api/nodes/:node/maintenance/plan` (forwarded over the peer channel, Sys.Audit/Sys.Modify on `/nodes/<node>`), `GET/PUT /api/cluster/maintenance` (typed `cluster.maintenance.return_policy`, default `origin`) in `horcrux-api/src/api/drain.rs`; drain moves running guests live and stopped HA guests offline, refuses unplaceable guests unless `force`, records origins; exit `return = origin | rebalance | none` (planner `crates/horcrux-cluster/src/cluster/drain.rs` `plan_return`/`origins_of`); HA treats a maintenance node going down as expected (`api/ha_loop.rs` `report_offline_as_failure`); UI: Cluster > Nodes badge + Enter/Exit panel with plan and progress, `/ha/maintenance?node=` picker (`pages/ha/maintenance.rs` `NodeMaintenancePanel`, `pages/ha/cluster_management.rs`); declarative `cluster.maintenance` / `nodes.<name>.maintenance` (`declarative/mod.rs`, `exec.rs`); CLI `horcrux node maintenance` (`horcrux-cli/src/commands/node.rs`); docs `docs/NODE-MAINTENANCE.md`; tests: planner units, `tests/it/node_maintenance_tests.rs`, `horcrux-ui/e2e/node_maintenance_ui_e2e.py`, vmtest `tools/vmtest/scenarios/cluster_maintenance.py` (3 ISO-installed nodes, passes on the OpenRC and the systemd ISO). | done |
| 3 | Notification matchers: nested AND/OR trees, drag-and-drop editor, calendar (weekdays + start/end), severity/type match | Channels exist (e-mail, Slack, Teams, Discord, PagerDuty, webhook; `crates/horcrux-monitoring/src/notification_channels.rs`), alert silences exist. `NotificationChannelStore::dispatch` sends every alert to every enabled channel: matchers (`notification_matchers.rs`, `/api/notifications/matchers`, nested all/any/not, severity, event, field regex, calendar) now route it; UI tree editor with drag-and-drop still missing. | partial |
| 4 | Cluster-managed SAN multipath (iSCSI, FC, NVMe-oF), synced config, discovery wizard, per-node path view, LVM with snapshot volume chain, wipe/discard removed volumes | iSCSI pool with one portal (`crates/horcrux-storage/src/storage/iscsi.rs`: discovery, login, LUN listing), thick LVM with snapshots (`storage/lvm.rs`). Phase 1 shipped: `crates/horcrux-storage/src/san/` (iSCSI targets on every advertised portal, CHAP in the secrets store, Horcrux-owned dm-multipath drop-in, per-node path view, shared LVM with lvmlockd + sanlock), `horcrux-api/src/api/san.rs` (cluster-wide `/api/san`, peer sync + pull on join, 424 reasons), `wipe_removed`/`discard_removed` in `storage/lvm.rs`, declarative `san:` section, USE=san, docs/SAN.md, KVM e2e `horcrux-api/tests/san_vm_e2e.sh` (4 paths, NIC loss under I/O, UNMAP reaches the array). Phase 2 shipped: NVMe over Fabrics (`san/nvme.rs`: NVMe/TCP and RDMA subsystems by NQN, `nvme discover` on every listed address, connect on every advertised I/O controller, persistent host NQN, native NVMe multipath with typed `iopolicy`, dm-multipath grouping when native multipath is off, `/api/san/nvme/...`, NVMe paths in the per-node view; e2e: 2 NVMe/TCP paths, I/O survives one NIC). Phase 3 shipped: Fibre Channel (`san/fc.rs`: HBA ports and remote ports from sysfs with the LUNs behind each target port, FC paths in the same multipath maps and path view, `/api/san/fc` + rescan with scan/LIP; fixture-tested, QEMU has no FC HBA), snapshots as a qcow2 volume chain on thick LVM (`storage/lvm_chain.rs`, `snapshot_as_volume_chain` on LVM pools and shared VGs, `/api/storage/pools/:pool/volumes/:vol/snapshots` take/delete/rollback-to-newest; e2e on the shared VG), Storage > SAN page per node (`horcrux-ui/src/pages/storage/san.rs`: path view, targets, shared LVM, FC HBAs) and the Add SAN storage wizard (portal or NQN -> discovered paths -> LUN -> LVM storage + volume chain -> review). Not yet: VM disks on block pools (Create VM offers file pools only), so VM-level snapshots on the volume chain wait for that; the two-installed-node vmtest scenario. | done (VM disks on block pools: follow-up) |
| 5 | System log viewer: structured, colour by priority, live mode, timespan, min priority, unit, syslog identifier with wildcard, kernel only, reboot separators | `/api/system/logs` (+ boots, live stream, export, clear; `horcrux-api/src/api/system_admin/logs/`) returns structured entries (priority, unit, identifier, pid, boot) from journald or the syslog file; filters are minimum priority, unit, identifier with wildcard, kernel only, boot, exact time range; live follow by websocket; reboot separators; typed limits in the declarative config; page `/system/logs`. Docs: `docs/SYSTEM-LOGS.md`. Per-node choice in a cluster is not done. | done (single node) |
| 6 | API access log: who/where/what failed, precise timespans, request detail, instant statistics by client/user/token/path group/status, click-through filters | Audit log of explicit security events (logins, permission changes; `crates/horcrux-auth/src/audit/`, `/api/audit/*`, page `/audit`). The per-request audit middleware (`audit/middleware.rs`) is not wired into the router. Live: 7 authenticated GETs left the audit log at 2 events (the logins). No per-request record, no token/method/status/duration fields, no statistics. | missing |
| 7 | Third-party storage plugins configurable in the UI, form generated from a backend-declared schema, plugin SDK + docs + API changelog | Storage types are a closed enum (`StorageType` in `crates/horcrux-storage/src/storage/mod.rs`); the pool form is hand-written per type (`pages/storage/pool_management.rs`). No plugin interface, no schema, no SDK. | missing |
| 8 | Ceph release selection at install, opt-in newer kernel line, current QEMU / containers / OpenZFS | Ceph install with the release chosen from what this node's repositories carry for its arch: UI wizard on the Ceph page (`horcrux-ui/src/pages/ceph_install.rs`), CLI `horcrux ceph releases|install|upgrade`, declarative `ceph.release`, API `/api/ceph/releases|install|join-material|upgrade` (`horcrux-api/src/api/ceph_install.rs`); Horcrux-owned Portage pins keep the chosen major; new cluster / join / packages only; upgrades in Ceph's order, never a downgrade; 424 when the release is unavailable. Kernel line `system.kernel_line` = `default` | `newest` (capped at the newest kernel the installed OpenZFS supports) in the UI (System > Packages), CLI, declarative, API (`api/system_admin/kernel_line.rs`) and both installers + answer file (`liveinst/kernelline.py`); reboot left to the admin. Platform versions on System > About (`api/system_admin/versions.rs`). QEMU, Incus and OpenZFS track `~arch`. Open: `::gentoo` carries Ceph 20.x only (21.2 overlay ebuild + binhost packages in progress), VM disks on RBD pools, the 3-node Ceph vmtest (`tools/vmtest/scenarios/ceph_install.py`, needs Ceph binpkgs), and an ISO run that boots the newer kernel (the ISO test checks the pins). | partial (install, release choice and kernel line done) |

Gaps: 6 (rows 1 and 4 done).

Beyond 9.3 (Proxmox has no map at all): the infrastructure map (`/map`, docs/design/infra-map.md) draws
this node's VMs, containers, storage and bridges with live state, merges a Patronus router's network map
(VM NICs linked to the devices the router sees) and a read-only Proxmox import, exports PNG/SVG/Mermaid,
and has read-only share keys for a live view and a Homepage-style stats widget.

## Plan

Order of work, highest value first: 2, 4, 6, 5, 1, 3, 7, 8. Each item is its
own branch and lands on `main` only after CI is green.

### 2. Node maintenance from the cluster view

- `POST /api/nodes/:node/maintenance` and `GET /api/nodes/:node/maintenance`
  for any member; the serving node forwards to the target over the existing
  peer channel. The current local routes stay as aliases.
- Record each guest's origin node when a drain moves it. Exiting maintenance
  offers `return = origin | rebalance | none` (default `origin`, a typed key),
  so guests go back where they came from.
- Evacuate every HA resource on the node (VMs and containers, running and
  stopped-but-HA-managed), keep the plan/preview, and refuse with the reason
  when no member can take a guest.
- Cluster > Nodes list: maintenance badge and Enter/Exit actions per node,
  linked to the plan.
- Declarative: `nodes.<name>.maintenance` (state and return policy).
- Proof: vmtest 3-node scenario (drain node B, guests on A/C, HA does not
  place on B, exit returns them to B), OpenRC and systemd ISOs.

### 4. SAN: multipath for iSCSI, Fibre Channel and NVMe over Fabrics

- A `san` module in `horcrux-storage`: targets (iSCSI portal list, NVMe-oF
  TCP/RDMA subsystem NQN + addresses, FC by WWPN), discovery of every
  advertised portal, logins on every path, dm-multipath configuration
  generated from typed settings (no hand-edited `multipath.conf`), native
  NVMe multipath where the kernel uses it.
- Cluster-wide SAN config replicated to all members and applied on each.
- Per-node view: for each LUN, the block devices, paths and their state.
- Shared LVM on a LUN with node locking, snapshots as a qcow2 volume chain
  on thick LVM, `wipe_removed` and `discard_removed` per storage.
- UI wizard: portal -> discovered portals/paths -> LUN -> LVM -> review.
- 424 reasons when `multipathd`, `iscsiadm` or `nvme` are missing.
- Proof: vmtest scenario with a LIO target (targetcli) on 4 portals and an
  nvmet TCP target, 2 Horcrux nodes, path failure (link down) keeps I/O
  running; FC through emulation where possible, otherwise unit-tested
  config generation plus a stated limit.

### 6. API access log

- Wire a per-request access-log layer: time, node, user, token id (never the
  secret), realm, client address (peer; forwarded header only from a
  configured trusted proxy list), method, path, path group, status,
  duration, bytes, user agent.
- Bounded retention (typed keys: days and size), rotation, cluster query.
- `GET /api/access-log` (filters: time range with exact start/end, user,
  token, client, method, path substring, status class) and
  `GET /api/access-log/stats` (counts over time and by client, user, token,
  path group, status).
- UI page: filter bar, request detail, statistics panel whose values are
  links back to the filtered list.
- Proof: integration tests, RBAC route scan, Playwright page check.

### 5. System log viewer

- Journald: `journalctl -o json` with `--since/--until`, `-p`, `-u`,
  `-t` (wildcards matched in the API), `-k`, `--list-boots` for separators,
  and a follow stream over WebSocket/SSE.
- OpenRC hosts with syslog-ng/metalog: the same filters on the syslog file
  (identifier, priority from the facility/level when logged), boot
  separators from `wtmp` / kernel boot lines, follow by tailing.
- Per-node selection in a cluster, priority colours, live mode toggle.
- Proof: unit tests for both sources, OpenRC + systemd ISO checks, ux crawl.

### 1. Installer: bonds and VLAN-tagged management

- Management step: interfaces (one or several), bond mode (active-backup,
  802.3ad LACP with hash policy, balance-alb), optional VLAN id, address mode.
- Same keys in the answer file; written for both init systems (netifrc and
  systemd-networkd), and the management bridge sits on top of bond/VLAN.
- Both front ends (text and graphical) and the console menu.
- Proof: vmtest scenario with two NICs into a hub that only carries tagged
  traffic: the installed node answers HTTPS on the VLAN at first boot;
  OpenRC and systemd.

### 3. Notification matchers

- Matchers as typed trees: `all` / `any` / `not` groups with leaves on
  severity, event type (alert rule, backup, update, HA, replication...),
  node, guest, calendar (weekdays + start/end time, timezone) and field
  regex; each matcher names its targets; an implicit default matcher keeps
  today's behaviour.
- Events that are not alerts (backup jobs, package updates, HA events) go
  through the same router.
- UI tree editor with drag-and-drop between groups and a test button that
  evaluates a sample event.
- Proof: unit tests of the evaluator, API tests, Playwright drag-and-drop.

### 7. Storage plugins

- Out-of-process plugin interface (an executable speaking JSON over stdio)
  that declares its schema: fields, types, hints, limits, secrets; plus the
  volume operations (create, delete, list, resize, snapshot, activate).
- The API validates pool config against the declared schema; the UI renders
  the form from it.
- SDK: a Rust crate and a reference plugin (SSHFS), development guide and a
  versioned storage-API changelog.
- Proof: plugin installed as a package, pool created in the UI, VM disk on it.

### 8. Ceph release and kernel line

- Ceph install from the UI/CLI/declarative config with the release chosen
  from the versions the package repository provides (overlay ebuild for the
  current upstream release when `::gentoo` lags), plus upgrade path.
- Installer and API choice of kernel line: default (current stable) or the
  newest kernel as an opt-in, recorded as a typed key and kept through
  updates and boot environments.
- Proof: ISO checks on both init systems; Ceph 3-node vmtest.
- Landed (branch feat/ceph-release-kernel-line): everything above except
  Ceph 21 (no `::gentoo` ebuild yet), VM disks on RBD and the 3-node vmtest
  run, which wait for Ceph binary packages. User docs:
  `docs/CEPH-KERNEL-VERSIONS.md`.
