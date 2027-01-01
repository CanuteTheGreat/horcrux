# Horcrux and Proxmox: function parity

> Generated from `docs/parity/function-ledger.json` by `docs/parity/gen.py`. Do not edit by hand. Measured 2026-12-22 (Pacific).

This page lists what an administrator can do in Proxmox VE, Proxmox Backup Server, Proxmox Datacenter Manager and their commonly used add-ons, and whether Horcrux does the same today. Each row was tried on a running install of the newest published Horcrux package rather than read from code. It replaces the earlier comparison documents, which mixed plans with facts.

## Versions compared

- Proxmox VE: 9.3.1
- Proxmox Backup Server: 4.2.16-3
- Proxmox Datacenter Manager: 1.2.2
- bpg/proxmox Terraform provider: 0.127.0
- Telmate/proxmox Terraform provider: 3.0.2-rc10
- community.proxmox Ansible collection: 2.1.0
- Packer proxmox plugin: 1.2.4
- prometheus-pve-exporter: 3.12.0
- ProxLB: 2.4.0
- proxmox-offline-mirror: 0.8.0
- pve-zsync: 2.4.0
- Veeam plug-in for Proxmox VE: 5.0 (13.5.0.171)
- Proxmox CSI plugin: 0.23.0
- Proxmox cloud controller manager: 0.16.1
- cluster-api-provider-proxmox: 0.9.2
- Horcrux (tested build): daily ISO of 2026-12-22, package 0.1.0_p202612212230, built from main c85310db82, CLI 0.1.5

## How the status was decided

- **works**: tried on a running install and the real effect was seen (the QEMU command line, a file on disk, a firewall rule in the kernel, a guest that boots).
- **partial**: present, but part of the Proxmox function is missing; the note says what.
- **broken**: present but fails when used.
- **missing**: not present (no API route, no page, no command).
- **not-applicable**: does not apply to Horcrux; the note says why.
- **unproven**: could not be tried.
- **Weight** (1-5): how likely an administrator moving from Proxmox needs the function (5: cannot switch without it).

## Summary

986 functions: works 226, partial 371, broken 19, missing 352, not-applicable 18, unproven 0.

Weight 4-5 (345 functions): works 124, partial 149, broken 8, missing 63, not-applicable 1, unproven 0.

| area | functions | works | partial | broken | missing | other |
|---|---|---|---|---|---|---|
| addon-backup-3p | 3 | 0 | 0 | 0 | 3 | 0 |
| addon-capmox | 1 | 0 | 0 | 0 | 1 | 0 |
| addon-ceph | 7 | 0 | 5 | 1 | 1 | 0 |
| addon-clients | 9 | 1 | 5 | 0 | 2 | 1 |
| addon-crossplane-proxmox | 1 | 0 | 0 | 0 | 1 | 0 |
| addon-install | 3 | 0 | 2 | 0 | 1 | 0 |
| addon-k8s-ccm | 1 | 0 | 0 | 0 | 1 | 0 |
| addon-k8s-csi | 1 | 0 | 0 | 0 | 1 | 0 |
| addon-metrics | 5 | 4 | 1 | 0 | 0 | 0 |
| addon-mirror | 3 | 0 | 0 | 0 | 2 | 1 |
| addon-packer-proxmox | 2 | 0 | 0 | 0 | 2 | 0 |
| addon-proxlb | 3 | 1 | 2 | 0 | 0 | 0 |
| addon-proxmox-offline-mirror | 1 | 0 | 0 | 0 | 1 | 0 |
| addon-pve-exporter | 2 | 0 | 1 | 0 | 1 | 0 |
| addon-pve-zsync | 1 | 0 | 1 | 0 | 0 | 0 |
| addon-sync | 2 | 0 | 2 | 0 | 0 | 0 |
| addon-telmate-terraform | 4 | 1 | 0 | 3 | 0 | 0 |
| addon-veeam-proxmox | 1 | 0 | 0 | 0 | 1 | 0 |
| api | 23 | 13 | 7 | 1 | 2 | 0 |
| auth | 31 | 11 | 13 | 2 | 5 | 0 |
| automation | 19 | 3 | 2 | 3 | 10 | 1 |
| backup | 30 | 7 | 8 | 0 | 15 | 0 |
| ceph | 25 | 0 | 9 | 1 | 15 | 0 |
| certs | 12 | 3 | 5 | 0 | 4 | 0 |
| cli | 17 | 4 | 8 | 1 | 3 | 1 |
| cloudinit | 9 | 2 | 4 | 0 | 3 | 0 |
| cluster | 23 | 2 | 11 | 0 | 8 | 2 |
| console | 7 | 3 | 2 | 0 | 2 | 0 |
| ct | 47 | 16 | 17 | 1 | 13 | 0 |
| disks | 22 | 0 | 7 | 0 | 15 | 0 |
| firewall | 19 | 6 | 5 | 0 | 8 | 0 |
| guest-agent | 13 | 5 | 3 | 0 | 5 | 0 |
| gui | 2 | 0 | 1 | 0 | 1 | 0 |
| ha | 22 | 6 | 14 | 0 | 2 | 0 |
| import | 10 | 2 | 7 | 0 | 1 | 0 |
| install | 5 | 1 | 4 | 0 | 0 | 0 |
| monitoring | 12 | 5 | 7 | 0 | 0 | 0 |
| network | 15 | 7 | 7 | 0 | 1 | 0 |
| node-sys | 53 | 11 | 24 | 1 | 17 | 0 |
| notifications | 13 | 2 | 3 | 0 | 8 | 0 |
| passthrough | 7 | 1 | 3 | 1 | 2 | 0 |
| pbs-admin | 10 | 5 | 1 | 0 | 3 | 1 |
| pbs-api | 8 | 6 | 1 | 0 | 1 | 0 |
| pbs-auth | 20 | 6 | 12 | 0 | 2 | 0 |
| pbs-cli | 20 | 0 | 11 | 0 | 9 | 0 |
| pbs-datastore | 35 | 5 | 10 | 0 | 19 | 1 |
| pbs-disks | 1 | 0 | 1 | 0 | 0 | 0 |
| pbs-encryption | 10 | 0 | 0 | 0 | 10 | 0 |
| pbs-gc-prune | 6 | 1 | 3 | 0 | 2 | 0 |
| pbs-install | 2 | 0 | 1 | 0 | 0 | 1 |
| pbs-network | 2 | 0 | 0 | 0 | 2 | 0 |
| pbs-notify | 7 | 2 | 3 | 0 | 2 | 0 |
| pbs-restore | 13 | 2 | 1 | 0 | 10 | 0 |
| pbs-sync | 11 | 0 | 0 | 0 | 11 | 0 |
| pbs-sys | 26 | 10 | 8 | 0 | 5 | 3 |
| pbs-tape | 16 | 0 | 0 | 0 | 16 | 0 |
| pbs-verify | 4 | 0 | 2 | 0 | 2 | 0 |
| pdm-admin | 7 | 3 | 1 | 0 | 2 | 1 |
| pdm-auth | 8 | 2 | 5 | 0 | 1 | 0 |
| pdm-ceph | 1 | 0 | 1 | 0 | 0 | 0 |
| pdm-dashboard | 2 | 0 | 1 | 0 | 1 | 0 |
| pdm-firewall | 2 | 0 | 1 | 0 | 1 | 0 |
| pdm-guests | 3 | 0 | 2 | 0 | 1 | 0 |
| pdm-migrate | 5 | 2 | 2 | 0 | 1 | 0 |
| pdm-multicluster | 26 | 0 | 12 | 0 | 13 | 1 |
| pdm-pbs | 1 | 0 | 0 | 0 | 1 | 0 |
| pdm-remotes | 6 | 0 | 2 | 0 | 4 | 0 |
| pdm-sdn | 1 | 0 | 0 | 0 | 1 | 0 |
| pdm-subscriptions | 1 | 0 | 0 | 0 | 0 | 1 |
| pdm-sys | 9 | 1 | 5 | 0 | 3 | 0 |
| pdm-tasks | 1 | 0 | 1 | 0 | 0 | 0 |
| pdm-updates | 3 | 0 | 0 | 0 | 3 | 0 |
| replication | 9 | 1 | 7 | 0 | 1 | 0 |
| sdn | 29 | 3 | 10 | 0 | 16 | 0 |
| storage | 44 | 8 | 23 | 1 | 11 | 1 |
| tasks | 9 | 3 | 3 | 0 | 3 | 0 |
| templates | 5 | 2 | 2 | 0 | 1 | 0 |
| updates | 13 | 2 | 6 | 0 | 3 | 2 |
| vm-disk | 19 | 6 | 5 | 0 | 8 | 0 |
| vm-hw | 36 | 15 | 8 | 3 | 10 | 0 |
| vm-lifecycle | 21 | 6 | 12 | 0 | 3 | 0 |
| vm-migration | 10 | 3 | 6 | 0 | 1 | 0 |
| vm-net | 11 | 5 | 5 | 0 | 1 | 0 |
| vm-options | 22 | 8 | 4 | 0 | 10 | 0 |
| vm-snapshot | 5 | 2 | 3 | 0 | 0 | 0 |

## Where Horcrux does more

- **Per-guest power policy: save VM memory to disk at host shutdown and resume at boot, with start order/delay, depends_on, ...**: Proxmox only has startup order/delay/up and plain suspend; no policy-driven save/resume-at-host-reboot with dependency and health checks
- **Cloud-init seed that is deleted after first boot (secret: references resolved only while building)**: Proxmox keeps the cloud-init drive (with password hash) on the VM permanently
- **Vulnerability scan of stopped VM disks and running VM inventories built into the node**: Proxmox has no guest vulnerability scanning (side effect seen: a scan blocks starting that VM, blank 500 error)
- **VM Ctrl-Alt-Del, paste-as-keystrokes and recorded console sessions in the browser console**: Proxmox noVNC lacks typed paste and session recording
- **Offline LXC container cold migration between cluster nodes with automatic rollback to source on failure**: PVE needs shared storage or manual replication for CT moves; here a one-call copy with rollback
- **Storage volume snapshots as a qcow2 chain on thick LVM (shared-VG friendly), with free-space precheck**: Gives snapshots on thick LVM that PVE only added recently (volume chain tech preview)
- **ISO/vztmpl upload with streamed SHA-256 verification and atomic placement**: PVE upload verifies checksum only optionally after the fact
- **One-call OVF import (preview then create VM with converted disk) from a storage pool**: PVE needs qm importovf on the CLI plus manual disk steps; here API/UI wizard
- **Safe network apply with automatic revert timer on bridges**: PVE applies network config with no timed auto-rollback; a bad change over the same path locks the admin out
- **Host memory headroom guard (ZFS ARC ceiling, zram swap, PSI pressure, overcommit warnings, OOM protection of critical gu...**: PVE shows RAM use but never warns about committed-vs-physical overcommit or bounds ARC for you
- **Declarative host state: export, plan (diff, exit code 2 when changes pending) and apply**: PVE has no config-as-code diff/apply for datacenter state (needs external Terraform/Ansible)
- **Built-in OTLP metrics export plus Prometheus /metrics endpoint (no separate exporter)**: PVE needs prometheus-pve-exporter or a metric-server plugin; no OTLP
- **Native Slack, Teams, Discord and PagerDuty notification channels**: PVE offers only sendmail/SMTP/gotify/webhook targets; chat services need hand-written webhook templates
- **Kernel line choice with OpenZFS compatibility cap**: PVE lets you install an opt-in kernel but does not stop a kernel newer than the ZFS module supports
- **Management network self-check (horcrux doctor) with last-known-good record and PASS/FAIL per layer**: PVE has no built-in diagnostic that verifies management link, DNS and web UI reachability with fixes
- **Host hardening score and vulnerability scanner overview**: PVE ships no CIS-style host baseline report or integrated CVE scan of guests
- **Declarative export/plan/apply of the whole node (horcrux export -f spec.yaml)**: PVE has no built-in declarative desired-state export/apply for the node
- **Per-realm mandatory 2FA with forced enrollment session**: Forced first-login 2FA enrollment per realm without admin intervention
- **Session list and revoke per user**: PVE tickets cannot be listed or revoked centrally
- **Firewall log viewer over API with parsed fields**: PVE offers raw log lines only
- **Hardware-key and TOTP self-service with recovery codes in the same API, admin MFA overview**: Central MFA enforcement status view for admins
- **Built-in deduplicating backups (compression=dedup) with no separate backup server**: PVE needs a separate PBS server for dedup; here it is one switch on the node itself (limits: fixed 4MiB chunks, per directory)
- **Preinstalled encrypted restic host backup wrapper (ctg-restic) with cron schedule, prune and check**: PVE/PBS give no host-backup tooling on the hypervisor out of the box; PBS client needs separate install and setup
- **One API/CLI/UI for VM and container backups with live QMP snapshot, suspend and stop modes and protected/notes flags**: same workflow for LXC and QEMU on one node, no vzdump/pct split
- **Node maintenance with automatic return policy (guests come back to their origin node on exit)**: PVE maintenance mode has no origin-return policy or drain plan preview
- **Manager-independent HA dead-man fence service with first-hand attestation (horcrux-ha-fence)**: PVE relies on watchdog + LRM; no separate attestation endpoint a leader can use to recover without waiting
- **Import from Proxmox VE: directory of configs, SSH node, vzdump, or in-place adopt of a PVE ZFS install**: PVE has no importer for PVE guests with config mapping/ZFS adopt
- **Live migration of a VM with node-local disks without any extra flag, including TPM state and firewall rules**: PVE needs --with-local-disks and explicit target storage choices
- **Infrastructure map merging local guests with read-only graphs of other systems (Proxmox VE, Patronus) with share keys**: PVE has no multi-vendor map; PDM only manages Proxmox products
- **Per-guest placement rules including required node labels, pin and no_migrate; per-node quorum vote weights up to 10 with...**: PVE votes are per corosync node; no label-based placement
- **Cluster power management: Wake-on-LAN/BMC power-on and idle node power-down planning**: PVE has no built-in power-saving cluster scheduler
- **DHCP+DNS definitions replicated to all nodes with exactly one serving node per network**: PVE SDN dnsmasq is per node config applied cluster-wide with manual serving choice

## All functions by area

Sorted by weight within each area.

### addon-backup-3p

| function | in | Horcrux | w | note |
|---|---|---|---|---|
| Veeam Backup for Proxmox VE integration (PVE 8.2+): worker appliances, backup, restore, instant recovery | third-party-backup | missing | 3 | No third-party enterprise backup integration (Veeam) |
| Other third-party PVE backup (Vinchin, Nakivo, Storware, Commvault, Bacula) via API | third-party-backup | missing | 2 | No Vinchin/Nakivo/Storware/Commvault/Bacula integrations |
| Offsite push of PBS datastore via rclone/rsync (community) | third-party-backup | missing | 1 | No offsite push/sync of backup storage |

### addon-capmox

| function | in | Horcrux | w | note |
|---|---|---|---|---|
| Cluster API: provision k8s cluster VMs from templates with IP pools, multiple NICs, dual stack, template selec | capmox | missing | 3 | No CAPI machines |

### addon-ceph

| function | in | Horcrux | w | note |
|---|---|---|---|---|
| pveceph install/init, Ceph repositories (Ceph Squid/Tentacle) | ceph | broken | 3 | same |
| Create MDS and CephFS | ceph | missing | 3 | absent |
| Create/destroy Ceph monitors, managers, OSDs (incl. DB/WAL devices, encrypted OSD) | ceph | partial | 3 | no destroy, no DB/WAL, no encryption, no mgr/mon create |
| Create Ceph pools (size/min_size, PG autoscaler, crush rules, EC pools) | ceph | partial | 3 | Gap text says 'no crush rule choice' but ceph_admin.rs NewPool has crush_rule + min_size and there are /crush-rules routes (node returns 503 'Ceph is ... |
| RBD storage for VMs/CTs and external Ceph clusters | ceph | partial | 3 | Ceph cannot be installed through the product on the stock ISO today (boost USE python mismatch), so no live Ceph function could be exercised; stays pa... |
| Ceph health/status/log dashboard in GUI | ceph | partial | 3 | no log tab/IOPS |
| CRUSH map / device class rules | ceph | partial | 2 | see pve-ceph-crush |

### addon-clients

| function | in | Horcrux | w | note |
|---|---|---|---|---|
| noVNC/xterm.js consoles (built-in) | clients | works | 3 |  |
| Static Proxmox Backup Client for non-Debian Linux and PBS client via apt repo | clients | missing | 3 | Cannot back up to / restore from a Proxmox Backup Server; no standalone Linux file-level client with dedup |
| ESXi import wizard / vmware importer for migrating from vSphere | clients | partial | 3 | needs a real ESXi/vCenter/PVE source (outside system) to see live import; stays partial |
| qm/pct remote-migrate (cross-cluster CLI, experimental in PVE) | clients | partial | 3 | No remote-migrate to a separate cluster/standalone host by endpoint+token (cluster members only, as far as tried) |
| SPICE console via virt-viewer .vv file, spiceproxy | clients | partial | 3 | .vv points at 127.0.0.1 (spice_listen default loopback): no spiceproxy, needs an SSH tunnel; not usable by a remote virt-viewer by default; viewing wi... |
| Proxmox Mobile App (iOS/Android) to manage PVE/PBS/PDM | clients | partial | 2 | Mobile apps are consoles/UI only per README; not published on stores here; no push-notification/management parity with PVE app proven |
| vzdump hook scripts / backup notifications | clients | partial | 2 | No per-job hook scripts |
| pve-ha-simulator for HA testing | clients | missing | 1 | No HA simulator |
| Proxmox Mail Gateway (spam/virus filter, mail relay): mention only, out of scoring scope | clients | not-applicable | 1 | mention only: separate mail-gateway product, outside hypervisor scope |

### addon-crossplane-proxmox

| function | in | Horcrux | w | note |
|---|---|---|---|---|
| Crossplane: declarative managed resources for PVE objects via Upjet (bpg-based) | crossplane-proxmox | missing | 2 | No Crossplane resources |

### addon-install

| function | in | Horcrux | w | note |
|---|---|---|---|---|
| proxmox-auto-install-assistant: prepare ISO with answer file (TOML), fetch from HTTP/partition, validate | auto-installer | partial | 3 | no 'prepare-iso' command; keys include global/disk/network/user/services/hardening/use_flags/match |
| Answer file via HTTP server with certificate fingerprint and DMI/MAC matching | auto-installer | partial | 2 | not exercised (needs bare-metal/VM PXE); fingerprint pinning exists only in netinstall, not for the plain URL arg |
| First-boot hook script after auto install | auto-installer | missing | 2 | no user-supplied first-boot script/hook |

### addon-k8s-ccm

| function | in | Horcrux | w | note |
|---|---|---|---|---|
| Kubernetes CCM: node labels/taints from VM config and node cleanup on VM delete | k8s-ccm | missing | 3 | No CCM |

### addon-k8s-csi

| function | in | Horcrux | w | note |
|---|---|---|---|---|
| Kubernetes CSI: dynamic PV provisioning on PVE storage with topology (region/zone), expansion, snapshots, encr | k8s-csi | missing | 3 | No CSI dynamic provisioning |

### addon-metrics

| function | in | Horcrux | w | note |
|---|---|---|---|---|
| Grafana dashboards for PVE/PBS | metric-servers | partial | 3 | no Grafana dashboard import file for horcrux_* metrics; built-in dashboard list empty by default |
| Graphite metric server | metric-servers | works | 3 |  |
| PVE external metric server InfluxDB (v1/v2, HTTP/UDP) | metric-servers | works | 3 |  |
| prometheus-pve-exporter (community) for Prometheus/Grafana | metric-servers | works | 3 | scrape needs session or API key auth |
| OpenTelemetry metric export | metric-servers | works | 2 |  |

### addon-mirror

| function | in | Horcrux | w | note |
|---|---|---|---|---|
| Offline mirror of Debian/Proxmox repositories (proxmox-offline-mirror config) | proxmox-offline-mirror | missing | 2 | no offline repository mirror creation (distfiles/binpkg/overlay) |
| Offline subscription key handling / proxmox-offline-mirror-helper on offline systems | proxmox-offline-mirror | not-applicable | 2 | Horcrux has no subscription keys; offline updating of a Portage host is by pointing binrepos.conf/GENTOO_MIRRORS at an internal mirror |
| Mirror snapshots with retention, pull/ create medium (USB), sync | proxmox-offline-mirror | missing | 2 | no snapshot/medium for update mirrors |

### addon-packer-proxmox

| function | in | Horcrux | w | note |
|---|---|---|---|---|
| Packer: build from existing VM/template (proxmox-clone) | packer-proxmox | missing | 3 | No Packer builder |
| Packer: build template VM from ISO (proxmox-iso: boot_command, http dir, VNC typing, convert to template) | packer-proxmox | missing | 3 | No Packer builder (boot_command, http dir, ISO upload automation) |

### addon-proxlb

| function | in | Horcrux | w | note |
|---|---|---|---|---|
| Affinity / anti-affinity rules and best-node query for automation | proxlb | partial | 3 | No public API to manage affinity rules (peer route only) and no best-node query |
| Automatic rebalance of VMs/CTs by memory/disk/CPU using used, assigned or PSI pressure modes | proxlb | works | 3 | memory-only balancing (no CPU/disk/assigned vs used selection, no per-guest rules beyond placement/affinity); automatic mode auto/on_return not waited... |
| Node maintenance mode evacuating workloads to other nodes | proxlb | partial | 3 |  |

### addon-proxmox-offline-mirror

| function | in | Horcrux | w | note |
|---|---|---|---|---|
| Offline mirror: subscription key manage, mirror config of Debian/Proxmox repos, medium sync | proxmox-offline-mirror | missing | 3 | no mirror and no subscription-key concept |

### addon-pve-exporter

| function | in | Horcrux | w | note |
|---|---|---|---|---|
| Prometheus exporter collectors: node, cluster, resources, backup-info, qdevice, replication, subscription, gue | pve-exporter | partial | 3 | no replication/ha/quorum/guest-net-disk/version collectors (about 15 metric families vs ~60 in pve-exporter) |
| Multi-target scrape of many PVE hosts with credentials modules (user/password or token) | pve-exporter | missing | 3 | /metrics is per node; no /pve?target= multi-target scrape or credentials modules (Prometheus scrapes each node itself) |

### addon-pve-zsync

| function | in | Horcrux | w | note |
|---|---|---|---|---|
| pve-zsync: bandwidth limit, retention (maxsnap), source/dest on other host, cron-style job | pve-zsync | partial | 3 | source/destination outside the cluster (arbitrary other host over ssh) not supported by API |

### addon-sync

| function | in | Horcrux | w | note |
|---|---|---|---|---|
| PVE storage replication (built-in) between nodes | pve-zsync | partial | 3 |  |
| pve-zsync create/list/status/sync/destroy of ZFS replication jobs to another host | pve-zsync | partial | 3 | job source is a Horcrux VM only (no arbitrary dataset list/destroy-sync by dataset name in the tool); target must be a cluster node |

### addon-telmate-terraform

| function | in | Horcrux | w | note |
|---|---|---|---|---|
| IaC clients authenticate with API tokens against the REST API (token + TLS options) | telmate-terraform | works | 4 |  |
| Terraform: create/clone/update/destroy QEMU VM (cloud-init, disks, NICs, CPU/mem, boot, agent) | telmate-terraform | broken | 4 | Terraform VM create/clone/update/destroy impossible via provider |
| Terraform: manage LXC containers (proxmox_lxc) | telmate-terraform | broken | 3 | Status broken holds (provider cannot load) but the proof/gap text is wrong: docs/TERRAFORM.md documents `resource "horcrux_container"` (lines 130,158)... |
| Terraform: resource pools and standalone cloud-init disk (proxmox_pool, proxmox_cloud_init_disk) | telmate-terraform | broken | 2 | No pool / cloud-init resource |

### addon-veeam-proxmox

| function | in | Horcrux | w | note |
|---|---|---|---|---|
| Veeam plug-in: worker VMs deployed on hypervisor, image-level backup, instant/full/file restore, change tracki | veeam-proxmox | missing | 3 | No Veeam worker integration |

### api

| function | in | Horcrux | w | note |
|---|---|---|---|---|
| API token create (privilege separation, expiry, comment) | PVE | partial | 5 | No privilege-separation option; comment is the key name |
| API /access/* group (users, groups, roles, acl, domains, tfa, openid) | PVE | works | 5 |  |
| API /cluster/* group (ha, sdn, firewall, backup, replication, notifications, mapping, config) | PVE | partial | 5 | Different layout, no /cluster/resources / options / notifications tree equivalent |
| API /nodes/* group | PVE | partial | 5 | No per-node path hierarchy; single-node implicit routes; incompatible with PVE API clients |
| REST API on port 8006 with ticket/token auth | PVE | works | 5 |  |
| API /storage/* | PVE | works | 5 |  |
| REST API under /api2/json with full guest operations | PVE | works | 5 |  |
| Ticket + CSRFPreventionToken authentication | PVE | partial | 4 | CSRFPreventionToken not enforced |
| Token ACLs separate from user (privsep) | PVE | missing | 4 | Tokens cannot have an ACL narrower than their owner; workaround is a separate service-account user per job |
| Resource pools create/members (VMs and storage) | PVE | works | 4 |  |
| Pool-based permissions delegation | PVE | works | 4 |  |
| API task status/log: /nodes/{node}/tasks/{upid} | PVE | works | 4 |  |
| pvesh CLI (get/create/set/delete/ls/usage) | PVE | missing | 4 | No pvesh-style generic API shell; most API routes have no CLI command |
| VM-level permissions (ACLs on /vms/ID) | PVE | works | 4 |  |
| Add guest to resource pool | PVE | works | 4 |  |
| Token expiry date | PVE | works | 3 |  |
| Built-in API viewer docs | PVE | works | 3 |  |
| API /pools | PVE | works | 3 |  |
| Terraform/Ansible provider support for the API | PVE | broken | 3 | Provider cannot be loaded by Terraform or OpenTofu at all: it does not implement the plugin protocol (no handshake, no gRPC tfplugin6) |
| API self-describing schema (pvesh usage) | PVE | partial | 2 | Machine-readable schema covers ~5% of routes; no per-endpoint schema/usage query (pvesh usage) |
| API /version | PVE | partial | 2 | No /api/version route; version info lives in /api/system/versions |
| Execute multiple shell commands in order on a node via API (root only) | PVE | partial | 1 | No non-interactive node command execution API (deliberate; needs WebSocket) |
| API viewer docs endpoint | PVE | works | 1 |  |

### auth

| function | in | Horcrux | w | note |
|---|---|---|---|---|
| ACL entries per path, user/group/token, propagate | PVE | partial | 5 | ACL subjects are users and groups only (no API-token subject); privilege set is smaller than PVE (27 privileges) |
| API tokens with privilege separation and expiry (9.3 token lifetime policy) | PVE | partial | 5 | No privilege separation (key always acts with the full rights of its owner), no per-token ACL, no secret regenerate, no token lifetime policy |
| Manage groups and membership | PVE | works | 5 |  |
| Resource pools (members VMs, storage), pool-based ACLs | PVE | works | 5 |  |
| Active Directory realm with sync | PVE | partial | 5 | AD login/sync against a real Active Directory DC not testable (no DC, hardware/outside system); no user/group sync (users appear on first login) |
| LDAP realm with sync (users, groups, bind DN, TLS) | PVE | partial | 5 | No realm sync job (users appear on first login only, vanished users/groups are not removed, no group membership sync, no scheduled sync); no bind-DN s... |
| OpenID Connect realm (autocreate, scopes, claims) | PVE | works | 5 |  |
| PAM authentication realm | PVE | works | 5 |  |
| Proxmox VE authentication server realm | PVE | missing | 5 | No Horcrux-internal user database with its own passwords on a normal install (PAM host accounts instead). Admins moving from PVE must create Linux acc... |
| Custom roles with privilege selection | PVE | works | 5 |  |
| Two-factor TOTP | PVE | works | 5 |  |
| Create/edit/disable/delete user with expiry | PVE | partial | 5 | Users are host (PAM) accounts: Horcrux only pre-creates a record, the Linux account must exist (useradd) and be in horcrux-admin/wheel to log in (non-... |
| Change password for user | PVE | partial | 5 | Password change only exists for Horcrux-local accounts, which are disabled on a stock install; for PAM/LDAP users the admin must run passwd on the hos... |
| CSRF protection on cookie-authenticated write requests | PVE | broken | 4 | CSRF token is issued but never enforced |
| Create a user in the UI/API and have them log in at once | PVE | broken | 4 | new user cannot log in without hand-made host account; failure not explained to the admin |
| Permission path model and privilege list (VM.*, Datastore.*, Sys.*, SDN.*, Mapping.*) | PVE | partial | 4 | Much smaller privilege set than PVE (no VM.Config.* split, Sys.PowerMgmt/Syslog/Incoming, Datastore.AllocateTemplate, SDN.Use, Mapping.*, Realm.*); a ... |
| Realm sync job (scheduled, remove vanished, default permissions) | PVE | missing | 4 | No realm sync job (schedule, remove-vanished, default permissions) |
| Two-factor WebAuthn / security keys | PVE | works | 4 |  |
| Nested resource pools and pool update add/remove members API | PVE | partial | 3 | No nested pools |
| Ticket authentication and CSRF, ticket-based API access | PVE | partial | 3 | CSRF token is returned but never validated server-side (grep csrf: no checks); protection relies on SameSite=Lax. Login also has a global 5/min per-IP... |
| WebAuthn / TFA settings (rp, origin, id) | PVE | partial | 3 | No admin setting for rp-id / origin (derived from the request Host); no datacenter TFA options page (policy endpoint has allowed_methods, grace period... |
| Effective permission query (pveum user permissions) | PVE | works | 3 |  |
| Set default realm and TFA requirement per realm | PVE | partial | 3 | Per-realm TFA requirement works; default realm is hardcoded to pam (not settable) |
| Admin removes user TFA / TFA lockout reset | PVE | works | 3 |  |
| Two-factor recovery keys and yubico OTP | PVE | partial | 3 | Recovery codes work; Yubico OTP factor is absent (factor kinds are totp, webauthn, recovery only) |
| Recipes: auditor role, delegated user management, limited monitoring API token | PVE | works | 2 |  |
| API token regenerate secret and token index per user | PVE | partial | 2 | No in-place regenerate; key index per user is a uuid |
| User keys, email, comment | PVE | works | 2 |  |
| Login consent banner text | PVE | missing | 2 | No login consent banner text setting (the node only shows a fixed "Authorized use only" SSH/console banner, not configurable via API) |
| Legacy U2F appid setting | PVE | missing | 1 | No legacy U2F appid option (WebAuthn replaces it; low impact) |
| SAML realm | PVE | missing | 1 | No SAML realm |

### automation

| function | in | Horcrux | w | note |
|---|---|---|---|---|
| Ansible community.proxmox modules proxmox_kvm/proxmox/proxmox_snap/proxmox_template/proxmox_disk/proxmox_nic | ansible-proxmox-kvm | missing | 5 | No Ansible modules for VM/CT/snapshot/template management |
| Cloud-init golden template workflow (import cloud image, qm template) | cloudinit-templates | works | 5 |  |
| Terraform bpg/proxmox provider (vm, container, cloned_vm, file, download_file, oci_image, cloudinit_bootstrap) | terraform-bpg | broken | 5 | Terraform cannot use it; no cloned_vm/file/download resources; PVE-targeted providers cannot talk to the Horcrux API |
| Ansible proxmox dynamic inventory plugin | ansible-inventory | missing | 4 | No Ansible dynamic inventory plugin/script |
| Terraform Telmate/proxmox provider (proxmox_vm_qemu, proxmox_lxc) | terraform-telmate | broken | 4 | No working Terraform provider; no proxmox_vm_qemu/lxc equivalence |
| Ansible modules for cluster/HA/ceph/SDN/firewall/ACME/users/pools | ansible-cluster-modules | missing | 3 | No modules for cluster/HA/SDN/firewall/users/pools |
| Community Proxmox VE Helper Scripts (tteck/community-scripts) | helper-scripts | missing | 3 | No community helper-script ecosystem for Horcrux |
| Snippets storage content for hookscripts/cloud-init | hookscripts-snippets | works | 3 |  |
| Packer proxmox-iso and proxmox-clone builders | packer | missing | 3 | No proxmox-iso/proxmox-clone equivalent builder |
| prometheus-pve-exporter metrics | pve-exporter | works | 3 |  |
| Ansible proxmox_pct_remote and proxmox_qemu_api connection plugins | ansible-connection | missing | 2 | No ansible connection plugin using guest exec / container exec |
| Cluster API provider for Proxmox (CAPMOX) | capi | missing | 2 | No CAPI infrastructure provider |
| Proxmox CSI plugin and cloud controller manager for Kubernetes | k8s-csi | missing | 2 | No Kubernetes CSI for Horcrux storage |
| Proxmox Offline Mirror | offline-mirror | not-applicable | 2 | Debian apt mirror tool; Gentoo equivalent is the portage binhost/autoupdate (/etc/horcrux/autoupdate.conf, horcrux update); not exercised here (update... |
| OpenTofu compatible provider use | opentofu | broken | 2 | Provider cannot be used with Terraform/OpenTofu |
| ProxLB VM load balancer | proxlb | partial | 2 |  |
| Backup job hook scripts and notification | vzdump-hooks | partial | 2 | No pre/post backup hook scripts per job; notification via webhooks/channels only |
| Crossplane provider for Proxmox | crossplane | missing | 1 | No Crossplane provider |
| pve-ha-simulator | PVE | missing | 1 | No pve-ha-simulator equivalent |

### backup

| function | in | Horcrux | w | note |
|---|---|---|---|---|
| Scheduled backup job (Datacenter>Backup) with schedule, selection, storage, mode | PVE | works | 5 |  |
| Backup mode snapshot | PVE | works | 5 |  |
| Restore from backup (to new or existing VMID, unique, start after, bwlimit) | PVE | partial | 5 | no "unique" (new MAC/ids) option, no restore bandwidth limit, no per-disk storage mapping |
| Retention prune options keep-last/hourly/daily/weekly/monthly/yearly | PVE | works | 5 |  |
| Run backup job now / on-demand Backup now for a guest | PVE | works | 5 |  |
| Backup selection: all, include/exclude guests, by pool | PVE | partial | 5 | no selection by pool, tag or guest type (unknown fields pool/tag are silently dropped on create) |
| Compression selection (zstd, gzip, lzo, none), zstd threads | PVE | partial | 4 | lzo needs lzop which is not installed on the ISO (fails at run); no zstd thread count / pigz setting |
| Single file restore from backup (PBS) file browser | PVE | missing | 4 | no single-file restore/browse from a backup (archives only restorable as whole guests) |
| Backup mode stop | PVE | works | 4 |  |
| Client-side encryption key creation, master key (PBS storage) | PVE | missing | 4 | VM/CT backups are unencrypted |
| Protected backups flag | PVE | works | 4 |  |
| Preview which guests and disks a backup job includes and their backup status (included volumes) | PVE | missing | 3 | no preview of included guests/disks (/api/backup-jobs/included 404) |
| Prune simulator: preview which backups a retention policy would keep or remove before applying | PVE | partial | 3 | no UI simulator |
| Backup bandwidth limit and ionice, io-workers | PVE | missing | 3 | no backup bandwidth/ionice limit |
| Backup fleecing images to avoid guest slowdown | PVE | missing | 3 | no fleecing images |
| Per-disk backup=0 exclusion and exclude-path for CTs | PVE | missing | 3 | no per-disk backup=0 flag or exclude-path (grep none); all disks of a guest are archived |
| Backup job notification mode and mailto | PVE | partial | 3 | no per-job mailto address; recipients only via global notification channels |
| Backup mode suspend | PVE | works | 3 |  |
| Backup notes templates ({{guestname}}, {{vmid}}, {{node}}, {{cluster}}) | PVE | missing | 3 | no notes template variables |
| PBS change detection mode for containers (legacy/data/metadata) | PVE | missing | 3 | no change-detection mode; container backup always full tar (dedup only saves stored bytes) |
| Repeat missed jobs after downtime | PVE | missing | 3 | missed runs are skipped on restart (no repeat-missed behaviour, no option for it) |
| Backup Info: not-backed-up guests list | PVE | missing | 3 | no not-backed-up guest list route (probe 404); UI dashboard shows counts/failed jobs only |
| Failed restore handling: restore over existing guest, retry failed restore, guest identity check | PVE | partial | 2 | no retry/guest-identity handling beyond force |
| View/extract backup config (pvesm extractconfig) | PVE | missing | 2 | backup has config_included=true but no route to view/extract the config (/api/backups/:id/config 404) |
| vzdump hook script phases | PVE | missing | 2 | no hook script |
| Job concurrency and backup job order/list (Datacenter>Backup) | PVE | partial | 2 | no job ordering or concurrency setting |
| vzdump.conf options (tmpdir, pigz, lockwait, stopwait, script/hook) | PVE | missing | 2 | no node-level backup options (tmpdir, pigz, lockwait, stopwait, script) in API/code |
| pve-zsync ZFS snapshot replication to remote | PVE | partial | 2 | standalone ZFS send to remote not tested here |
| vzdump.conf | PVE | missing | 2 | no node-wide default backup config file/API |
| Backup providers (plugin API for 3rd party backup) | PVE | missing | 1 | stub only |

### ceph

| function | in | Horcrux | w | note |
|---|---|---|---|---|
| Ceph init: public/cluster network, size, min_size | PVE | partial | 4 | no public/cluster network, size, min_size inputs on init; blocked by the install failure |
| Install Ceph from node GUI (pveceph install, repos) | PVE | broken | 4 | Ceph cannot be installed on the stock ISO: boost needs USE=python; install route runs plain emerge with no USE change. Everything below could not be e... |
| Create/destroy Ceph Manager | PVE | missing | 4 | no Manager create/destroy |
| Create/destroy Ceph Monitor | PVE | partial | 4 | Ceph cannot be installed through the product on the stock ISO today (boost USE python mismatch), so no live Ceph function could be exercised; stays pa... |
| Create/destroy OSD with DB/WAL device, encryption, out/in, scrub | PVE | partial | 4 | Ceph cannot be installed through the product on the stock ISO today (boost USE python mismatch), so no live Ceph function could be exercised; stays pa... |
| Create/edit/delete pools (size, min_size, pg autoscale, crush rule, target ratio, EC) | PVE | partial | 4 | Ceph cannot be installed through the product on the stock ISO today (boost USE python mismatch), so no live Ceph function could be exercised; stays pa... |
| Ceph status dashboard (health, IOPS, usage, PG state) | PVE | partial | 4 | Ceph cannot be installed through the product on the stock ISO today (boost USE python mismatch), so no live Ceph function could be exercised; stays pa... |
| Rolling restart of all Ceph daemons of a type cluster-wide or all OSDs on a node, one at a time with health ch | PVE | missing | 3 | no standalone rolling restart |
| Safety check before stopping/destroying a Ceph OSD/MON/MDS (would it reduce redundancy or quorum) | PVE | missing | 3 | no 'would this lose quorum/data' check |
| Orderly shutdown/startup procedure of a whole hyper-converged PVE plus Ceph cluster | PVE | missing | 3 | no ordered HCI shutdown incl. Ceph flags |
| Mute/unmute a Ceph health check (code) and list muted checks | PVE | missing | 3 | no health mute/unmute |
| OSD details: metadata (device, backend, versions) and LV info of the OSD volume | PVE | missing | 3 | no OSD metadata/LV info |
| Ceph pool status view (PG states, usage, autoscale status per pool) | PVE | partial | 3 | no per-pool PG states/autoscale status shown (code lists name/size only) |
| Ceph configuration view/edit (ceph.conf) | PVE | missing | 3 | no ceph.conf view/edit |
| CRUSH map rules view and device classes | PVE | partial | 3 | Ceph cannot be installed through the product on the stock ISO today (boost USE python mismatch), so no live Ceph function could be exercised; stays pa... |
| Ceph log viewer | PVE | missing | 3 | no Ceph log viewer (system logs only) |
| OSD flags (noout) and replace failed OSD, ceph upgrade | PVE | partial | 3 | Ceph cannot be installed through the product on the stock ISO today (boost USE python mismatch), so no live Ceph function could be exercised; stays pa... |
| Create/destroy Ceph MDS, CephFS | PVE | missing | 3 | no MDS or CephFS create/destroy |
| Start/stop ceph services (pveceph start/stop) | PVE | missing | 3 | no pveceph start/stop |
| Cephx authentication: keyring locations, client keyrings, encrypted OSD lockbox keys, aes to aes256k key migra | PVE | missing | 2 | no cephx/keyring management |
| Ceph configuration database view (mon config-key/config db) and single value lookup | PVE | missing | 2 | no config-db view |
| Ceph daemon metadata/versions overview across nodes (mon/mgr/osd/mds versions) | PVE | partial | 2 | versions only in /api/ceph/upgrade; no metadata; not proven live |
| Purge Ceph config (pveceph purge) | PVE | missing | 2 | no purge |
| Trim/discard on Ceph RBD images (fstrim guidance, rbd sparsify) | PVE | missing | 1 | absent |
| Ceph NFS gateway, cephx, RGW (CLI only) | PVE | missing | 1 | not present (CLI-only in PVE too) |

### certs

| function | in | Horcrux | w | note |
|---|---|---|---|---|
| ACME (Let's Encrypt) account and certificate order per node | PVE | works | 5 | One account/one cert per node, HTTP-01 only |
| Upload custom certificate and key | PVE | works | 5 |  |
| ACME DNS challenge plugins (cloudflare etc.) and standalone HTTP | PVE | missing | 4 | No DNS-01 challenge (cloudflare/rfc2136 etc): nodes not reachable on port 80 from internet cannot get certificates; no wildcard certs |
| Automatic ACME renewal timer | PVE | partial | 4 | needs a publicly resolvable domain and reachable port 80 for a real Let's Encrypt/ACME CA (outside system; lab is on a private NAT bridge, no pebble);... |
| View node certificates | PVE | works | 4 |  |
| Delete custom certificate and fall back to self-signed | PVE | partial | 3 | No explicit 'delete custom cert'; fallback is local-CA re-issue (not self-signed, and ACME config stays stored) |
| pvecm updatecerts regenerate | PVE | partial | 3 | regenerates only the local node (no cluster-wide 'updatecerts' that redistributes CA/certs to all members) |
| pveproxy TLS config (ciphers, allow/deny, listen, tls versions) | PVE | partial | 3 | no cipher suite list, no allow/deny CIDR ACL for the web UI |
| Deactivate/update ACME account at CA, ACME TOS and CA meta/EAB requirement lookup | PVE | missing | 2 | No account management (deactivate, change contact, view TOS URL/EAB requirement); ACME config cannot be cleared either (PUT needs domains) |
| Revoke an ACME-issued node certificate at the CA | PVE | missing | 2 | No ACME revoke |
| pveproxy extras: response compression, real client IP logging (X-Forwarded-For), DH params, alternative HTTPS  | PVE | missing | 2 | no compression, X-Forwarded-For client-IP or DH-param settings in tls.rs/web_listeners.rs (access log records the peer address only) |
| Custom ACME directory/EAB | PVE | partial | 2 | External Account Binding not supported (needed for ZeroSSL/Google/Sectigo CAs) |

### cli

| function | in | Horcrux | w | note |
|---|---|---|---|---|
| pvesh API shell (get/create/set/delete/ls/usage) | PVE | missing | 5 | no pvesh equivalent |
| pct CLI | PVE | works | 5 |  |
| qm CLI | PVE | works | 5 | no qm monitor/terminal/sendkey/unlock/rescan |
| vzdump | PVE | works | 5 |  |
| ha-manager | PVE | partial | 4 | no migrate/relocate/crm-command/rules/config |
| pvenode: config, cert, task list, wakeonlan, startall/stopall, migrateall | PVE | partial | 4 | missing: task list, cert, wakeonlan, startall/stopall, migrateall, config |
| pvecm | PVE | partial | 4 | create/join/qdevice/expected-votes missing in CLI (API has /api/cluster/create and /join) |
| pvesm | PVE | partial | 4 | no status/scan/alloc/free/path, no volume list/move |
| pveum | PVE | partial | 4 | no group/role create/api-token/realm/TFA CLI (horcrux role is the host security role, not RBAC) |
| qm importovf / importdisk | PVE | partial | 4 | no CLI OVF/disk-image import |
| pve-firewall CLI | PVE | missing | 3 | no CLI to status/compile/localnet |
| pveam | PVE | missing | 3 | templates only via API/UI |
| pveceph | PVE | partial | 3 | no pool/osd/mon/status in CLI (API /api/ceph/* has them) |
| pvesr | PVE | broken | 3 | CLI model expects vm_id, API sends source_vm_id; repro: create any replication job then 'horcrux replication list' |
| pveversion -v | PVE | works | 3 |  |
| CLI output format options (text, json, json-pretty, yaml, table borders) across pve tools | PVE | partial | 2 | horcrux -o |
| pvesubscription | PVE | not-applicable | 2 | no subscriptions in Horcrux |

### cloudinit

| function | in | Horcrux | w | note |
|---|---|---|---|---|
| Add cloud-init drive | PVE | works | 5 | seed is a CD-ROM (NoCloud), regenerated per POST; deleted after first boot (differs from Proxmox persistent drive) |
| Cloud-init IP config (static, dhcp, gateway) per NIC | PVE | works | 5 | ipv6/gateway6 not in schema; seed content verified, not guest-applied |
| Cloud-init user, password, ssh keys | PVE | partial | 5 | seed is consumed by the guest but Alpine's tiny-cloud applied neither password nor hostname (limited cloud-config subset, no sudo group); a full cloud... |
| Custom cloud-init files via cicustom snippets (user/network/meta/vendor) | PVE | missing | 4 | CloudInitConfig fields: hostname,user,ssh_keys,network,packages,runcmd only; no cicustom user/network/meta/vendor snippet paths |
| Cloud-init DNS domain and servers | PVE | partial | 3 | no search domain field |
| Regenerate image and dump/pending cloud-init config | PVE | partial | 3 | no cloud-init dump/pending-vs-current view; GET /api/cloudinit/:id is 405 |
| Cloud-Init on Windows via Cloudbase-Init: template prep, sysprep, ISO config drive | PVE | missing | 3 | no Cloudbase-Init/Windows sysprep documentation or option (grep cloudbase in docs empty); NoCloud seed is generic |
| Cloud-init type (configdrive2, nocloud, opennebula) | PVE | missing | 2 | seed is always NoCloud ISO9660 label "cidata" (file command output); no configdrive2/opennebula option |
| Cloud-init automatic package upgrade (ciupgrade) | PVE | partial | 2 | ciupgrade cannot be turned off/on; fixed true |

### cluster

| function | in | Horcrux | w | note |
|---|---|---|---|---|
| Create a cluster (name, link addresses) from GUI/pvecm create | PVE | works | 5 | single address only, no corosync link addresses / multiple links (Horcrux-native membership, no corosync installed: `which corosync` empty) |
| Join node to cluster (pvecm add, GUI join, multiple corosync links) | PVE | partial | 5 | join works; no multiple corosync links, join is by API address+admin login |
| Show join information blob and join a node via GUI Join Information | PVE | partial | 5 | no copy/paste join-info blob with fingerprint; join needs admin credentials of an existing member typed on the joining node |
| Recover/move guests from a failed node (move config in /etc/pve/nodes), remove cluster configuration on lone n | PVE | partial | 4 | no manual 'recover/move guest config from a dead node' action in the API/GUI; local-disk guests of a dead node stay down until it returns; HA restart ... |
| Cluster file system pmxcfs (/etc/pve) replication and recovery | PVE | partial | 4 | no cluster file system: each subsystem replicates (or not) on its own; guest/VM list, SDN, storage, firewall, users are per node; no /etc/pve-style re... |
| Remove a node from cluster (pvecm delnode) | PVE | partial | 4 | removing a live member needs manual surgery: no leave/reset of the removed node so it cannot re-join, removal announcements are one-sided and can spli... |
| Show cluster status, nodes, quorum (pvecm status/nodes) | PVE | works | 4 |  |
| Datacenter migration settings (type secure/insecure, network CIDR, bandwidth) | PVE | missing | 4 | no datacenter migration type secure/insecure, no migration network CIDR; per-job bandwidth only (peer traffic goes over the address the node was regis... |
| Separate cluster (corosync) network, corosync over bonds, nodes with separated network join | PVE | missing | 3 | no separate cluster network/bonded links config |
| Edit corosync links/addresses, knet transport, link priority | PVE | missing | 3 | no link/knet/priority editor; corosync not used |
| Change expected votes / recover quorum (pvecm expected) | PVE | partial | 3 |  |
| Set up external QDevice vote (pvecm qdevice setup/remove) | PVE | partial | 3 | only config + generated corosync.conf plan; no qdevice setup/install (no corosync here) and no live vote proven; docs say `{"host":null}` clears but i... |
| Cluster SSH key/cert refresh (pvecm updatecerts) | PVE | missing | 3 | join does not set up node-to-node root SSH trust (replication needs it by hand) and there is no refresh-cluster-keys/certs action |
| Cluster resources overview, next free vmid, bulk guest ID assignment | PVE | partial | 3 | no cluster-wide guest list/resources overview and no next free id |
| Corosync link status in GUI Cluster>Info | PVE | partial | 3 | no per-link status (single heartbeat), no UI link view |
| corosync-qnetd external arbitrator | PVE | partial | 3 | no corosync-qnetd arbitrator support live |
| Cluster cold start ordering and quorum behaviour after full power loss | PVE | partial | 2 |  |
| Separate a node from cluster without reinstall | PVE | missing | 2 | no "leave cluster / separate node" action on the member; code has only DELETE /api/cluster/nodes/:name (grep cluster routes) |
| Multiple clusters in the same network (unique cluster name/ID, ports) | PVE | missing | 1 | no cluster id/port separation |
| Cluster SSH setup and behaviour with automatic .bashrc execution pitfalls | PVE | not-applicable | 1 | Gentoo/Horcrux nodes do not use pvecm SSH setup; no .bashrc interplay (node-to-node is HTTPS API) |
| pmxcfs special status files and debug enable/disable | PVE | not-applicable | 1 | no pmxcfs in Horcrux |
| Datacenter notes field | PVE | missing | 1 | no Datacenter notes field |
| Persistent unique guest identifier (9.3) | PVE | missing | 1 | absent |

### console

| function | in | Horcrux | w | note |
|---|---|---|---|---|
| Container console (noVNC/xterm.js/SPICE) | PVE | works | 5 | terminal (exec/console) only: no noVNC/SPICE for containers (not applicable) |
| noVNC browser console for VM | PVE | works | 5 |  |
| SPICE console (virt-viewer .vv file) | PVE | partial | 4 | no SPICE client (remote-viewer/virt-viewer) available in the lab to drive a real session; .vv points to 127.0.0.1 (no spiceproxy; only the ws relay /a... |
| xterm.js serial console for VM | PVE | works | 4 |  |
| Console toolbar: send Ctrl-Alt-Del, scale, clipboard, fullscreen | PVE | partial | 3 | clipboard sync needs spice-vdagent; hxc console unavailable on stock ISO (ffmpeg missing a library) |
| QEMU monitor (HMP) via qm monitor | PVE | missing | 2 | /api/vms/:id/monitor 404 (GET) / 405; no HMP/QMP shell in UI |
| Guest QMP via API (qmp / agent commands) | PVE | missing | 1 | no /qmp or guest-qmp route (404); only fixed agent actions |

### ct

| function | in | Horcrux | w | note |
|---|---|---|---|---|
| Container create wizard (General/Template/Disks/CPU/Memory/Network/DNS/Confirm) | PVE | works | 5 |  |
| Feature nesting | PVE | works | 5 | no apparmor profile on ISO so allow_nesting line not applicable; a full nested container runtime (podman-in-CT) not run |
| Container start/stop/shutdown/reboot/suspend/resume | PVE | works | 5 |  |
| Container memory and swap | PVE | works | 5 |  |
| Additional mount points mpN (size, backup, quota, replicate, ro, shared, acl) | PVE | partial | 5 | Mount point is a plain directory: no size/quota, backup flag, replicate, acl, ro per volume, no storage selection, no ZFS/LVM-backed volume |
| Container network (bridge, vlan, firewall, ip/gw, ip6, dhcp/slaac, rate, mtu, trunks, link_down, host-managed) | PVE | partial | 5 | no per-NIC firewall flag, no trunks/link_down; ip6/slaac fields not proven; VLAN tag needs a vlan-aware bridge (not re-run) |
| Resize rootfs/mountpoint | PVE | works | 5 | Grow only |
| Restore CT from backup (pct restore, unprivileged flag) | PVE | works | 5 | No unprivileged flag override or target storage for CT restore |
| Root disk storage/size/mountoptions/acl/quota/ro/shared | PVE | partial | 5 | Rootfs is always a loop image under /var/lib/lxc: no storage selection, mountoptions, acl, quota, ro, shared |
| CT snapshot create/rollback/delete | PVE | works | 5 | Delete route present but not separately exercised |
| Unprivileged container option | PVE | works | 5 | Cannot change after creation (422), like PVE |
| Bind mounts from host path (root only) | PVE | works | 4 |  |
| Clone CT full/linked and convert to template | PVE | partial | 4 | Full clones only; no linked clone; no convert-CT-to-template; clone keeps same static IP/hostname |
| Container cores, cpulimit, cpuunits | PVE | works | 4 | cores map to a CPU quota, not a cpuset |
| Container DNS domain and servers | PVE | works | 4 |  |
| pct enter and pct exec | PVE | works | 4 |  |
| CT migration (restart mode, offline, target storage) | PVE | partial | 4 | Offline copy only: no restart-mode, no target-storage choice; moved a stopped CT and it came up running on target |
| Move volume to other storage/container | PVE | missing | 4 | No move volume |
| Container start at boot and startup order | PVE | broken | 4 | onboot=true is not honored for a stopped container (only guests that were running at shutdown are restarted); lxc.start.auto lines are written but not... |
| CT Backup/Replication/Firewall/Permissions/HA/Pool tabs | PVE | partial | 4 | No HA for containers, no CT replication; permissions only via pool ACL |
| Device passthrough devN (path, mode, uid, gid, deny-write) | PVE | partial | 3 | Only a device path: no mode, uid/gid, deny-write |
| Feature FUSE | PVE | works | 3 |  |
| Feature keyctl | PVE | works | 3 |  |
| Feature mount (nfs/cifs filesystem types) | PVE | missing | 3 | No mount feature |
| UID/GID idmap and per-mount idmap | PVE | partial | 3 | Single contiguous range only; no custom lxc.idmap lines; fixed after creation |
| OCI image containers (pull from registry, entrypoint, env, application containers) | PVE | partial | 3 | OCI images only as Podman/Docker app containers, not as LXC system containers; no entrypoint field (command only); no registry credentials |
| Pull OCI image from registry to storage as template | PVE | partial | 3 | Pulled into runtime image store, not a template on a storage; embedded-tag input is a bug |
| Container protection and tags and description | PVE | partial | 3 | No container description/notes field |
| pct push/pull file transfer | PVE | missing | 3 | No pct push/pull |
| CT per-guest firewall and replication | PVE | partial | 3 | No container replication |
| Container security: AppArmor profile, cgroup device controller, lxc.cgroup2 raw settings | PVE | partial | 3 | No per-CT AppArmor profile choice or raw cgroup2/device-controller settings |
| Show container network interfaces and IP addresses as seen inside the running CT | PVE | missing | 3 | No interface/IP listing for a running CT |
| Console mode (shell/console/tty), tty count | PVE | partial | 2 | No console mode (shell/console/tty) or tty count setting; console-ticket without ?runtime=lxc wrongly says Podman |
| Container debug logging flag and raw lxc.* keys | PVE | missing | 2 | No debug logging flag, no raw lxc.* keys |
| Container entrypoint, env vars (OCI app containers) | PVE | partial | 2 | No entrypoint field distinct from command; none for LXC |
| pct fsck/mount/unmount/df | PVE | missing | 2 | No pct fsck/mount/unmount/df |
| pct fstrim | PVE | missing | 2 | No pct fstrim |
| Container hookscript | PVE | missing | 2 | No container hookscript |
| Container ostype/arch selection | PVE | partial | 2 | No ostype selector; arch only from template |
| pct remote-migrate | PVE | missing | 2 | No pct remote-migrate |
| Container timezone | PVE | missing | 2 | No per-container timezone |
| pct unlock, cpusets, rescan, pending | PVE | partial | 2 | No unlock, cpuset, or rescan |
| Container guest OS auto-configuration on start (hostname, network, DNS, ssh keys injected per ostype) | PVE | works | 2 |  |
| List tags of an OCI repository reference before pulling an OCI image | PVE | missing | 2 | No OCI repository tag listing |
| Container supported distributions and their template availability list (Alpine, Arch, Debian, Fedora, Gentoo,  | PVE | works | 2 |  |
| Feature force_rw_sys | PVE | missing | 1 | No force_rw_sys |
| Feature mknod | PVE | missing | 1 | No mknod feature |

### disks

| function | in | Horcrux | w | note |
|---|---|---|---|---|
| Create directory (ext4/xfs) from disk with storage | PVE | missing | 5 | No directory-from-disk (mkfs+mount+storage) |
| Disks list with type, usage, SMART status, serial, wearout | PVE | partial | 5 | No wearout; no used-by (LVM/ZFS/OSD) column; SMART health unknown because smartctl is not on the ISO |
| SMART details view | PVE | partial | 5 | No smartctl installed so no attributes/self-test on the ISO |
| Create ZFS pool (raid0/1/10/z1/z2/z3, draid, ashift, compression) | PVE | missing | 5 | No ZFS pool create (raidz/draid/ashift/compression) in the shipped build |
| Destroy node-level storage created from disks: remove LVM VG, LVM thin pool, directory mount unit, ZFS pool (r | PVE | missing | 4 | No destroy node storage from disks |
| Initialize disk with GPT | PVE | missing | 4 | No initialize-GPT action |
| Create LVM VG | PVE | missing | 4 | No create-VG-from-disk |
| Create LVM-thin pool | PVE | missing | 4 | No LVM-thin pool create |
| Wipe disk | PVE | missing | 4 | No wipe disk action |
| ZFS pool detail, status, scrub, replace/attach/add disk | PVE | missing | 4 | No pool status/scrub/replace/attach/add-disk on the ISO |
| Resize LVM-thin pool / extend VG, create extra LV for /var/lib/vz | PVE | missing | 3 | No LVM-thin or VG extend routes |
| ZFS special device (metadata allocation class), log (SLOG) and cache (L2ARC) vdev management | PVE | missing | 3 | No vdev management routes (nas pools absent on ISO) |
| proxmox-boot-tool format/init/refresh (ESP management) | PVE | missing | 3 | No ESP format/init/refresh management |
| smartd monitoring and mail | PVE | partial | 3 | No smartd config/mail; smartmontools not installed |
| ZFS ARC limit and tuning options | PVE | partial | 3 | Ceiling set via config keys arc_max_mb/arc_manage, not an API/UI setting; no other ZFS tunables |
| ZFS ZED email/notification events | PVE | partial | 3 | No ZED notification config in Horcrux |
| BTRFS administration: subvolumes, snapshots, RAID profiles, scrub/balance via UI/CLI | PVE | partial | 2 | No subvolume/snapshot/RAID/scrub/balance route or UI |
| List PVE-managed directory storages (mounted filesystems from disks) | PVE | missing | 2 | No list of disk-created directory storages |
| ZFS pool feature flags: view and zpool upgrade, boot-pool caveats | PVE | missing | 2 | No zpool upgrade/feature flag route |
| ZFS encryption and boot ZFS rescue | PVE | missing | 2 | No ZFS encryption, no ZFS-boot rescue tooling beyond boot environments |
| Import ZFS pool | PVE | missing | 2 | No import ZFS pool |
| Swap on ZFS (zvol swap) and swap sizing | PVE | partial | 1 | No swap-on-ZFS or swap sizing UI |

### firewall

| function | in | Horcrux | w | note |
|---|---|---|---|---|
| Enable datacenter firewall, default policies in/out | PVE | partial | 5 | Only policy_in/policy_out (host chains); no enable/disable switch for the datacenter firewall, no ebtables/ndp/log-level-in-out/nf_conntrack options |
| Datacenter firewall rules (macro, proto, ports, log, enable) | PVE | works | 5 |  |
| Per-guest firewall rules and options (macfilter, ipfilter, dhcp, radv) | PVE | partial | 5 | Rules work per VM and CT; per-guest firewall options (enable, policy, macfilter, ipfilter, dhcp, radv, log level) are missing |
| Node firewall rules and options (nftables, nf_conntrack, ndp, tcpflags, SMURFS, log levels) | PVE | partial | 5 | No separate per-node rule set/options (nftables, nf_conntrack, ndp, tcpflags, smurf, log_level) |
| IP aliases | PVE | works | 4 |  |
| IP sets (with nomatch, auto-generated dc/guest sets) | PVE | partial | 4 | No nomatch (negated) entries, no auto-generated management/blacklist/ipfilter-<net> sets, no guest-level sets |
| Firewall log levels and log viewing | PVE | works | 4 |  |
| Security groups | PVE | missing | 4 | Cannot create, edit or apply security groups through API/UI |
| pve-firewall status/compile/simulate/restart | PVE | missing | 3 | No status/compile/simulate/restart CLI; no rule simulation |
| Macro list (service shortcuts) | PVE | works | 3 |  |
| nftables backend (pve-firewall nftables proxmox-firewall) tech preview | PVE | works | 3 |  |
| Default rules for management (SSH, GUI, SPICE, corosync) in firewall | PVE | works | 3 |  |
| Reference of ports used by PVE services and standard IP alias/ipset (local_network, management, blacklist) | PVE | partial | 2 | No ports reference page and no standard alias/ipset set (management, local_network) |
| Suricata IPS integration with PVE firewall (nfqueue) | PVE | missing | 2 | No network IPS integrated with the firewall |
| Conntrack helpers and limits | PVE | missing | 2 | No conntrack helpers/limits settings |
| Bridge-level ebtables rules and macfilter | PVE | missing | 2 | No per-NIC MAC filter / bridge-level ebtables rules |
| IP filter per interface (ipfilter-net) | PVE | missing | 2 | No per-interface IP filter |
| Reference security group in guest, order and priority | PVE | missing | 2 | No reference-to-group rule type |
| VNet-level firewall options | PVE | missing | 2 | No VNet-level firewall options |

### guest-agent

| function | in | Horcrux | w | note |
|---|---|---|---|---|
| Enable QEMU guest agent (fstrim_cloned_disks, freeze-fs-on-backup, type) | PVE | partial | 5 | no fstrim_cloned_disks / freeze-fs-on-backup / agent type options; backup and snapshot never freeze the filesystem (fsfreeze only manual) |
| Guest agent IP address and OS info report in GUI | PVE | works | 5 |  |
| Filesystem freeze/thaw for consistent snapshot/backup | PVE | works | 4 | not wired into snapshot/backup (manual only) |
| Shutdown/reboot through guest agent | PVE | works | 4 |  |
| Execute command in guest (qm guest exec / exec-status) | PVE | works | 3 |  |
| Guest fstrim after disk move/clone via agent | PVE | partial | 3 | no automatic fstrim after disk move/clone (there is no disk move); needs a guest with the Horcrux agent to re-prove; not re-run |
| Guest agent ping (liveness check) and list of supported agent commands/version | PVE | works | 3 |  |
| Guest file read/write via agent API | PVE | missing | 2 | no file-read/file-write route (404); only guest-exec |
| Agent info: fsinfo, get-time, set-time, vcpus, memory blocks, network-get-interfaces | PVE | partial | 2 | no fsinfo, set-time, vcpus, memory-blocks, network-get-interfaces as separate calls (interfaces only in summary) |
| Set guest user password via agent | PVE | missing | 2 | agent actions allowed: ping, fsfreeze(+status), fsthaw, fstrim, shutdown, reboot, time (others -> 422 unknown agent action); no set-user-password |
| Guest agent live stats: CPU stats, disk stats, load average, logged-in users, hostname, timezone, disk list | PVE | missing | 2 | agent actions list has no cpustats/diskstats/load/users although agent reports guest-get-cpustats etc. in its command list; /api/monitoring/vms/:id nu... |
| Suspend guest via agent (suspend-ram, suspend-disk, suspend-hybrid) | PVE | missing | 2 | no suspend-ram/disk/hybrid action (422 unknown agent action) |
| Guest memory block info and set online/offline via agent (memory hotplug support) | PVE | missing | 1 | no memory block get/set route |

### gui

| function | in | Horcrux | w | note |
|---|---|---|---|---|
| GUI user settings: language, theme (dark/light), saved login realm, dashboard storage, xterm.js font size, cle | PVE | partial | 3 | no per-user language/theme/realm/dashboard settings |
| Tag permissions: restrict which tags users may set (user-tag-access, allow-list, registered tags) | PVE | missing | 3 | no tag permission setting (grep tag access/user-tag in horcrux-api finds nothing) |

### ha

| function | in | Horcrux | w | note |
|---|---|---|---|---|
| HA restart of a guest on a surviving node after its node is killed (needs shared/replicated storage) | PVE | works | 5 |  |
| Fencing via hardware watchdog, softdog fallback | PVE | works | 5 | fencing is by hardware/softdog watchdog self-reset plus peers' recovery; no fence of a node that is hung but still holds the disk (no power/IPMI fence... |
| Add/remove HA resources (ha-manager add/set/remove, GUI) | PVE | works | 5 |  |
| Request resource state started/stopped/disabled/ignored | PVE | partial | 5 | state follows VM power actions (started/stopped); no way to request disabled or ignored, no set-state API |
| Disarm HA stack (release all watchdogs cluster-wide) for cluster maintenance and re-arm it | PVE | partial | 4 | global disable/enable only; no watchdog release (disarm) semantics, watchdog stays armed (wdctl active) |
| Recover HA resource from error state (set disabled then re-enable), recover fenced services | PVE | partial | 4 | no operator action to recover a resource from error; relies on automatic restart attempts |
| Datacenter HA settings (shutdown policy, CRS scheduler mode, auto-rebalance) | PVE | partial | 4 | pieces exist (rebalance, maintenance return policy, node shutdown policy drain_on_shutdown) but no single datacenter HA settings (shutdown policy cond... |
| HA migrate/relocate commands | PVE | partial | 4 | migration works but is not an HA command; no ha migrate/relocate that keeps the HA resource state in step |
| Node maintenance mode enable/disable (GUI in 9.3, crm-command) | PVE | works | 4 |  |
| max_restart, max_relocate, failback policies | PVE | partial | 4 | max_restart only via the misnamed 'priority', max_relocate fixed, no failback policy per resource (group no_failback only) |
| Node affinity rules (positive/negative, strict, priorities) | PVE | partial | 4 | group is an unordered node list: no per-node priorities, no negative (avoid-node) affinity; pin is stored but a rebalance plan (GET /api/cluster/rebal... |
| Resource affinity rules (together/separate) | PVE | partial | 4 | together/separate groups stored; enforcement (rebalance/drain/failover) not demonstrated; needs 2 guests moved on a plan |
| HA status, master, LRM states, quorum | PVE | partial | 4 | no master/LRM state or quorum line in the HA status (only counts and per-resource rows) |
| Watchdog module selection in /etc/default/pve-ha-manager | PVE | works | 4 |  |
| HA rule conflict detection and display of disabled/ignored conflicting rules | PVE | missing | 3 | no conflict detection display |
| HA status panel Datacenter>HA | PVE | partial | 3 | API verified; UI page not rendered in a browser |
| Cluster Resource Scheduling mode (basic/static/dynamic) and rebalance-on-start | PVE | partial | 3 | only usage-threshold (memory) scheduling: no basic/static/dynamic CRS selection, no HA-time scheduler scoring options |
| CRS: basic, static, dynamic load scheduler for HA placement | PVE | partial | 3 | single usage-based mode, no basic/static/dynamic choice for HA placement |
| HA shutdown policy (conditional, freeze, failover, migrate) | PVE | partial | 3 | a node shutdown policy exists (save/shutdown + drain) but not the conditional/freeze/failover/migrate choice set |
| Automatic rebalance (auto-rebalance) of HA resources | PVE | partial | 2 | settings and manual run exist; automatic execution of a move not observed |
| HA groups (deprecated 9.0, migrated to rules) | PVE | works | 2 |  |
| HA simulator pve-ha-simulator | PVE | missing | 1 | no HA simulator |

### import

| function | in | Horcrux | w | note |
|---|---|---|---|---|
| ESXi import wizard (add ESXi storage, browse VMs, map storage/network, live import) | PVE | partial | 5 | works against a standalone-ESXi-style datastore browser (mock, not a real ESXi/vCenter); vCenter unsupported per code; preview capacity_bytes shown 0 ... |
| ESXi storage type with host credentials and cert skip | PVE | partial | 4 | credentials per request, not a stored ESXi storage; same mock test |
| Import OVA archive via import content on storage | PVE | partial | 4 | no generic storage "import" content type: OVA is read from the images dir/storage dir path or URL; imported disk grew to 1 GiB from a 64 MiB source |
| Import VM from OVF (qm importovf) | PVE | works | 4 |  |
| virtio-win driver ISO for Windows guests | PVE | partial | 4 | no stand-alone 'virtio-win' attach for ordinary Windows VMs; only inside the gaming wizard |
| Migrate-to-PVE tooling (Veeam restore, Clonezilla, qemu-img convert, virt-v2v) | pve-community-migrate | works | 3 |  |
| Storage "import" content type holding OVA/qcow2/vmdk images | PVE | partial | 3 | no dedicated 'import' content type on a storage; path-based |
| Live import (VM starts while disk copies from source) | PVE | missing | 3 | VM cannot start while the disk copies |
| Disk format conversion (raw/qcow2/vmdk) on import | PVE | partial | 3 | output always qcow2 (no raw/vmdk target choice at import) |
| Windows guest best practices: virtio drivers, qemu-ga installers | PVE | partial | 3 | no guided installer ISO for qemu-ga/virtio drivers outside the gaming wizard |

### install

| function | in | Horcrux | w | note |
|---|---|---|---|---|
| Interactive installer ISO with disk/RAID filesystem choice (ext4, xfs, ZFS RAID0/1/10/Z, BTRFS RAID), network  | PVE | works | 5 | no RAID10/RAIDZ choice (ZFS single or mirror only); no ext4 default; no btrfs |
| Install the hypervisor stack on an existing distribution via package repository | PVE | partial | 4 | Gentoo only (no apt/rpm repos); not executed here (too heavy) |
| Installed system reboots straight into the OS on UEFI hardware | PVE, PBS | partial | 4 | no disk boot entry after install in the tested UEFI VM; harness vs installer not isolated |
| Prepare installation media (USB, ISO checksum, nomodeset parameter) | PVE | partial | 2 | no nomodeset/safe-graphics boot entry found in menu list (not exercised); no in-product USB-writer (docs only) |
| ARM64 (aarch64) host support | PVE | partial | 1 | not tried on arm64 hardware; arm64 KVM never tested by CI (TCG) |

### monitoring

| function | in | Horcrux | w | note |
|---|---|---|---|---|
| Built-in RRD graphs for node/guest/storage (hour..year) | PVE | partial | 5 | No persistent RRD with hour/day/week/month/year ranges; max 24h; lost on restart; storage graphs absent (GET /api/monitoring/storage returned []) |
| Node summary (CPU, load, IO delay, RAM, KSM, versions, kernel, boot mode) | PVE | partial | 5 | No single node summary page with CPU model/sockets, IO delay, KSM sharing, swap, boot mode (UEFI/BIOS, secure boot), per-node RRD graphs; IO delay and... |
| Metric server InfluxDB (UDP/HTTP) | PVE | works | 4 |  |
| Resource tree views (Folder/Server/Pool/Tag) and search bar | PVE | partial | 4 | Tree is by node only in API; pool/tag grouped tree views and global search bar in the nav bar missing (search is a separate page) |
| pvestatd status daemon service | PVE | partial | 4 | Collector not separately restartable/visible |
| Cluster metrics export for external DB API | PVE | partial | 3 | no history-since export endpoint |
| Datacenter summary: cluster health, node/guest counts, resource usage | PVE | works | 3 | Only counts and CPU on the dashboard; no per-resource usage tables (mem/disk of each node) like PVE Datacenter>Summary |
| Metric server Graphite | PVE | works | 3 |  |
| Tree view by Server/Folder/Pool/Tag | PVE | partial | 3 | only Server view |
| Global search across resources | PVE | partial | 3 | search box is not global in header |
| Per-guest tap/veth network device interface counters on a node | PVE | works | 2 | no per-tap-device listing, per guest aggregate only |
| OpenTelemetry metric server (check; not listed in guide) | PVE | works | 1 |  |

### network

| function | in | Horcrux | w | note |
|---|---|---|---|---|
| Create bond (active-backup, 802.3ad LACP, balance-*)  | PVE | works | 5 | tested with dummy NICs (no real LACP partner) |
| Create Linux bridge (ports, VLAN aware, STP) | PVE | works | 5 | no STP/forward-delay option (ManagedBridge has no stp field); no per-bridge MTU |
| Apply pending network config live via ifupdown2 | PVE | works | 5 | no 'pending then apply' for bond/vlan; only bridges have revert timers |
| Create VLAN interface | PVE | works | 5 |  |
| Node DNS settings | PVE | works | 5 |  |
| Revert pending network config | PVE | works | 4 | only for bridges and management-link, not bonds/VLANs/interfaces |
| IPv6 static addresses, gateways | PVE | partial | 3 | no IPv6 on physical interfaces/gateways via the interface editor; management link is IPv4 CIDR |
| MTU per interface | PVE | partial | 3 | no MTU on bridge/bond/vlan creation |
| Diff view of /etc/network/interfaces.new | PVE | partial | 3 | no diff view |
| Routed and masquerading setups (NAT via iptables post-up) | PVE | works | 3 | masquerade is per SDN subnet; no free-form post-up rules |
| Edit /etc/hosts via GUI | PVE | missing | 3 | No editor for arbitrary /etc/hosts entries |
| Disable IPv6 on the node (sysctl) and disable MAC learning on a bridge | PVE | partial | 2 | no node-wide disable-IPv6, no bridge MAC learning switch |
| Interface name pinning / pve-network-interface-pinning | PVE | partial | 2 | no general interface name pinning |
| Open vSwitch bridge, port, bond, IntPort | PVE | partial | 2 | OVS bonds/IntPort/VLAN options unverified; needs net-misc/openvswitch installed |
| Host-level network config /etc/network/interfaces editing | PVE | partial | 2 | no host-level free-form network config editing (by design) |

### node-sys

| function | in | Horcrux | w | note |
|---|---|---|---|---|
| noVNC console for VM/CT | PVE | works | 5 |  |
| Power menu: reboot, shutdown, with HA-aware policies | PVE | missing | 5 | Cannot reboot or shut down the node from web UI/API/CLI (only SSH/console menu); HA-aware reboot = node maintenance mode + manual reboot |
| Node shell (xterm.js) | PVE | partial | 5 | Not a full terminal emulator: command-line box + text pane, no full-screen apps (vim, top, htop), no tab completion in pane |
| Time and timezone setting | PVE | works | 5 |  |
| List/search available TurnKey and system container templates (pveam available) | PVE | partial | 5 | no TurnKey (application appliance) templates; no server-side search parameter (client lists all 110 entries) |
| Download container template to storage (pveam download, GUI Templates) | PVE | works | 5 | downloads always to the node-local template dir (no choice of storage) |
| Edit host kernel command line (GRUB or systemd-boot, proxmox-boot-tool) and apply | PVE | missing | 4 | can't edit GRUB cmdline from UI/API/CLI (needs SSH + grub-mkconfig) |
| Host config files (/etc/pve/*.cfg, storage.cfg, user.cfg, datacenter.cfg, corosync.conf...)  | PVE | partial | 4 | no human-editable per-feature cfg files (storage.cfg, user.cfg); /etc/horcrux/config.toml absent although 'horcrux config merge' and docs refer to it |
| Resource mapping PCI devices (cluster-wide) | PVE | missing | 4 | no named cluster-wide PCI mappings (live migration/HA with passthrough is refused unless same device bound on target) |
| Bulk migrate all guests | PVE | works | 4 | no on-demand 'migrate all' button on a node that stays up besides the maintenance plan; drain happens only on shutdown (or maintenance plan) |
| Bulk start all guests on node | PVE | missing | 4 | No admin 'start all guests on node' action |
| Bulk stop/shutdown all | PVE | partial | 4 | no admin-callable 'stop all guests now' on a running node (shutdown-time only) |
| xterm.js console for CT and serial VM | PVE | partial | 4 | typed input into a VM serial console not observed (no serial-login guest in lab); no tmux-style multi-session |
| Host kernel module loading, vfio setup, PCI passthrough host config | PVE | partial | 4 | no modprobe/blacklist/modules-load editor; successful vfio bind not exercised (no IOMMU in lab) |
| Host PCI passthrough IOMMU preparation docs/helper | PVE | partial | 4 | no kernel command-line editor (admin must edit grub by hand); a real bind needs IOMMU hardware (nested lab has none) |
| Service view and start/stop/restart of PVE services | PVE | works | 4 |  |
| Boot order start/stop (startall, order, up/down) | PVE | works | 4 |  |
| Update appliance template index (pveam update) | PVE | partial | 4 | no explicit index update/offline cache; catalog needs internet at browse time |
| Host Secure Boot support (shim, MOK enrollment, signed kernel/modules, DKMS signing) | PVE | partial | 3 | needs real Secure Boot hardware/firmware with MOK enrollment to prove shim->grub->signed kernel/modules enforcement - stays partial; users must enroll... |
| Override kernel version for next boot only (proxmox-boot-tool kernel pin / grub-reboot) | PVE | missing | 3 | kernel-line only selects stable/newest for the next update; no boot-once/pin of installed kernel (ZFS boot environments 'boot next' needs ZFS root: GE... |
| Unattended package updates that never break running guests or a cluster | PVE | broken | 3 | autoupdate replaces libraries under running guests and breaks qemu tools during the run; no maintenance window or drain |
| datacenter.cfg | PVE | missing | 3 | no datacenter-wide options store (see dc-options items) |
| Datacenter bandwidth limits (migration, restore, clone, move) | PVE | partial | 3 | No global per-operation bandwidth limits (migration, restore, move disk) |
| Datacenter HTTP proxy setting | PVE | missing | 3 | No http proxy setting for outgoing requests (portage/ACME/updates use environment only) |
| Datacenter options: default keyboard layout, language, console viewer | PVE | missing | 3 | No default keyboard layout or default console viewer; UI language not selectable |
| Unattended install / answer file (proxmox-auto-install-assistant) | PVE | partial | 3 |  |
| Resource mapping USB devices | PVE | missing | 3 | USB passthrough per VM by vendor:product (/api/vms/:id/usb/:vendor/:product) and GET /api/nodes/usb lists devices; no cluster-wide named mapping |
| SPICE console proxy at node level (SPICE ticket, virt-viewer) | PVE | partial | 3 | no SPICE client (remote-viewer/virt-viewer) available in the lab to drive a real session; .vv points to 127.0.0.1 (no spiceproxy; only the ws relay /a... |
| Hardware list: PCI, USB devices on node | PVE | works | 3 | no disk/serial 'Hardware' tab; UI page only GPU |
| NTP configuration (chrony) | PVE | works | 3 |  |
| Node options (start/stop on boot delay, wake-on-LAN MAC, max workers, description) | PVE | partial | 3 | No node description, no WoL MAC option |
| pveproxy/pvedaemon/spiceproxy service configuration | PVE | partial | 3 | no worker count/other options; restart required |
| pvereport system report | PVE | works | 3 | report lacks config dumps (network, storage, pkg versions) vs pvereport |
| Guest tags with colors and quick filter | PVE | partial | 3 | no tag colors; quick filter only on Resources page |
| Wake-on-LAN node | PVE | works | 3 | no per-node 'wake' button tied to node record unless power-managed label+MAC are set; actual wake of a QEMU node impossible (no WoL emulation) so the ... |
| Remove downloaded template (pveam remove) | PVE | works | 3 |  |
| Determine which bootloader (GRUB, systemd-boot, UEFI vs BIOS) a node uses | PVE | missing | 2 | no API/UI field says GRUB vs systemd-boot or UEFI vs BIOS (node ships /boot/grub and efibootmgr entries but no endpoint) |
| Node option RAM usage target for ballooning (percentage) and first-guest boot delay | PVE | missing | 2 | no node RAM target percent for ballooning |
| pveperf host benchmark (CPU, regex, HD size, fsyncs/s, DNS, buffered reads) | PVE | missing | 2 | no benchmark tool/endpoint (grep pveperf: none; diagnostics tests are pass/fail checks) |
| Default console viewer (noVNC, xterm.js, SPICE) | PVE | partial | 2 | No datacenter-wide default viewer setting (VNC vs SPICE vs Horcrux Console is per-session chooser) |
| Datacenter MAC address prefix | PVE | missing | 2 | No configurable MAC prefix for generated guest NICs |
| Max workers for bulk actions | PVE | partial | 2 | see proof |
| Datacenter tag style, color overrides, allowed tags, case sensitivity | PVE | missing | 2 | No tag colors, tag registry, allowed-tag restriction |
| Resource mapping directories (virtiofs) | PVE | partial | 2 | no cluster mapping object |
| Bulk suspend | PVE | partial | 2 | no bulk action |
| Node CPU model and capabilities (qemu cpu/machine/capabilities) | PVE | partial | 2 | no CPU model/flags or machine-type listing |
| pveproxy listen/allow rules | PVE | partial | 2 | no allow/deny source rules |
| CPU governor and power management | PVE | missing | 2 | no CPU governor / power profile setting |
| KSM sharing | PVE | missing | 2 | no KSM controls anywhere (grep ksm: none); (zram swap is automatic, read-only in /api/nodes/memory) |
| Hugepages, KSM and swap tuning | PVE | partial | 2 | no general sysctl/hugepage/KSM tuning page |
| NVIDIA vGPU helper pve-nvidia-vgpu-helper | PVE | partial | 2 | no NVIDIA vGPU driver/ license setup helper |
| Appliance info listing | PVE | partial | 1 | see proof |
| Node notes field | PVE | missing | 1 | no notes/description field on node: /api/system/config has hostname,domain,timezone,locale only |

### notifications

| function | in | Horcrux | w | note |
|---|---|---|---|---|
| Sendmail target | PVE | missing | 5 | No sendmail (local MTA) target; must configure an SMTP server |
| SMTP target (auth, TLS, STARTTLS) | PVE | works | 5 |  |
| Default mail-to-root target and matcher | PVE | missing | 4 | no default mail-to-root target/matcher; installer-provided admin e-mail not wired |
| Matchers with field/severity/calendar rules, nesting, invert, expressions | PVE | partial | 4 | No 'invert' flag at matcher level (but not-op exists), no match on arbitrary metadata fields like PVE (hostname,type,job-id); fields limited to title/... |
| Send test notification | PVE | works | 4 |  |
| Notification event sources: package updates, fencing, replication, vzdump, system mail, with fields for matche | PVE | partial | 3 | no vzdump/backup-result, replication, fencing, package-update or system-mail events |
| Gotify target | PVE | missing | 3 | No native Gotify target (generic webhook with token header would be a workaround) |
| Forward root system mail (smartd) to notification events | PVE | missing | 3 | no forwarding of system mail/cron/smartd output into notifications |
| Webhook target with templates, headers, secrets | PVE | partial | 3 | No body template/Handlebars, no named secrets store; fixed JSON payload only. Slack/Teams/Discord/PagerDuty also exist (test to Slack URL delivered) |
| Notification permissions (Mapping.Use and /mapping/notifications ACL path) | PVE | missing | 2 | no per-notification-target permissions |
| Datacenter email-from address | PVE | missing | 2 | Sender address not configurable |
| Custom notification templates (Handlebars override) | PVE | missing | 2 | no template override in ChannelConfig/API; payloads fixed (e.g. webhook JSON seen at sink) |
| pve-notify-worker queue logs | PVE | missing | 1 | no notification queue/worker log: sends are synchronous, only success/failure counters on channel (success_count/failure_count/last_used) |

### passthrough

| function | in | Horcrux | w | note |
|---|---|---|---|---|
| PCI(e) passthrough hostpciN (all functions, pcie, rombar, romfile, x-vga, multifunction) | PVE | partial | 5 | real passthrough not testable (no IOMMU in nested guest); options: primary_gpu, managed, allow_display_loss only - no rombar/romfile/x-vga/pcie flags |
| PCI resource mappings (cluster-wide) assigned to VM | PVE | missing | 4 | no cluster-wide PCI mapping object; importer: mapping entries "block the import" |
| USB passthrough by vendor:product or bus-port, USB3 | PVE | broken | 4 | ISO QEMU lacks usb-host so every VM with a USB passthrough entry fails to start, and the API hides the reason (empty error); also vendor:product only,... |
| Mediated devices / vGPU (mdev type) on PCI device | PVE | partial | 3 | mdev create/assign needs NVIDIA/Intel vGPU hardware - stays partial |
| SR-IOV VF passthrough | PVE | partial | 3 | VF creation (sriov_numvfs) and VF passthrough need an SR-IOV capable NIC (hardware) - stays partial |
| USB device resource mapping (datacenter mappings) in VM | PVE | missing | 3 | no resource-mapping object for USB (no /api mapping routes; importer: "resource mappings are Proxmox cluster objects") |
| SPICE USB redirection device | PVE | works | 2 |  |

### pbs-admin

| function | in | Horcrux | w | note |
|---|---|---|---|---|
| Certificate info view (subject, SAN, expiry, fingerprint) and revert to self-signed | PBS | works | 3 |  |
| Node status (CPU, memory, root disk, load, kernel) view | PBS | works | 3 |  |
| Installed package versions report of key server packages (kernel, proxmox-backup, zfs) | PBS | works | 3 |  |
| View/filter the API access log and count requests/failures per client or user | PBS | works | 2 |  |
| Package changelog view for pending updates and installed packages | PBS | missing | 2 | no changelog route |
| APT transaction history with per-run terminal output and package changes | PBS | missing | 2 | no package transaction history route |
| Run behind reverse proxy preserving real client IP (PROXY_REAL_IP_HEADER/ALLOW_FROM) | PBS | partial | 2 | proxy allow-list not tried |
| Console shell access for non-PAM users with Sys.Console privilege and PAM re-auth | PBS | missing | 2 | no PAM re-auth concept for non-PAM users seen |
| Stable server identity ID (from machine-id) for inventory and subscription | PBS | works | 1 |  |
| APT access behind HTTP proxy and debug-symbol / client-only repositories | PBS | not-applicable | 1 | no apt; portage proxy is generic |

### pbs-api

| function | in | Horcrux | w | note |
|---|---|---|---|---|
| Show/copy server certificate fingerprint | PBS | works | 3 |  |
| Offsite redundancy via sync pull from second PBS (3-2-1) | PBS | missing | 3 | no sync jobs/remotes (/api/sync-jobs, /api/remotes 404); no way to copy backups to a second node/datastore from Horcrux |
| ISO installer with ZFS/ext4 root | PBS | works | 3 |  |
| Unattended PBS install via auto-installer answer file | PBS | works | 3 | first boot after install lands in the UEFI shell until a boot entry exists (efibootmgr entry added by me); unattended PXE/HTTP boot not proven |
| Full REST API on :8007 with API viewer, tokens, JSON output | PBS | works | 3 |  |
| Built-in API documentation viewer | PBS | works | 2 |  |
| Multi-language GUI, dark theme | PBS | partial | 2 | English-only GUI, no translations or language switch; no manual dark/light theme toggle |
| System report generation (proxmox-backup-manager report) | PBS | works | 2 |  |

### pbs-auth

| function | in | Horcrux | w | note |
|---|---|---|---|---|
| ACL management: path, user/token/group, role, propagate | PBS | works | 3 |  |
| API tokens per user with separate ACL and expiry | PBS | works | 3 | per-key ACL not tested |
| Effective permissions viewer | PBS | missing | 3 | no effective-permissions route found (/api/permissions, /api/access/permissions 404) |
| User groups (user-group assignment) | PBS | works | 3 |  |
| Change own/other user password | PBS | partial | 3 | password change through API/GUI impossible for the only realm (PAM) and for LDAP/OIDC; admin must use passwd on the host |
| Active Directory realm with sync | PBS | partial | 3 | AD login realm not seen |
| LDAP realm with sync of users/groups | PBS | works | 3 | observed, not driven by me; user/group sync not seen |
| OpenID Connect realm (SSO) | PBS | partial | 3 | no IdP available to complete a login |
| Linux PAM realm | PBS | works | 3 |  |
| Built-in Proxmox Backup authentication server realm (pbs) | PBS | partial | 3 | no separate built-in password realm: DB users need a PAM/LDAP backing |
| Manual or scheduled user/group sync of LDAP/AD realm with remove-vanished options and dry-run | PBS | partial | 3 | no realm sync job |
| Built-in roles (Admin, Audit, DatastoreAdmin/Backup/Reader/PowerUser, RemoteAdmin/Audit/SyncOperator, TapeAdmi | PBS | partial | 3 | role set differs from PBS Datastore* roles; no per-datastore Backup/Prune privileges |
| TFA recovery keys | PBS | works | 3 | none seen; login rate limit 5/min per source IP makes scripted flows 429 |
| TOTP two-factor | PBS | partial | 3 |  |
| WebAuthn / FIDO2 / YubiKey second factor | PBS | partial | 3 | hardware security key (YubiKey/FIDO2 USB/NFC) cannot be exercised here (hardware); stays partial |
| Create/edit/disable/remove users with expiry and comment | PBS | partial | 3 | new PAM-realm user could not log in (401) even with a Linux account in group hx-operators (cause not found); no account expiry field seen |
| OpenID login via redirect and ticket cookie (SSO flow for GUI) | PBS | partial | 2 | no IdP to complete flow |
| Edit description / delete individual TFA entries of any user (admin) | PBS | partial | 2 | not exercised |
| TFA/auth failure lockout limits and admin unlock | PBS | partial | 2 | no admin unlock of lockout seen |
| Login consent banner | PBS | missing | 1 | no banner route (404 /api/auth/banner) |

### pbs-cli

| function | in | Horcrux | w | note |
|---|---|---|---|---|
| Bare-metal host backup via client on Linux/BSD (systemd timer or cron); static client | PBS | partial | 5 | not provisioned by default (needs env+repo.pw), fixed 30-day retention, no API/UI, not PBS; no Windows/BSD client |
| proxmox-backup-client backup (pxar, img, multiple archives, exclude, include-dev, skip-lost-and-found) | PBS | partial | 5 | no multiple archives/excludes/include-dev for guest backups; host backup is restic not Horcrux |
| proxmox-backup-client restore archive to path, pattern filter | PBS | partial | 5 | cannot restore an archive to a path or filter by pattern |
| proxmox-backup-manager: datastore, disk, acme, cert, remote, sync/verify/prune jobs, user, acl, network, dns,  | PBS | partial | 4 | no datastore/remote/sync/verify/acme/cert subcommands |
| snapshot list/forget/protected, group list/forget, namespace list/create/delete commands | PBS | partial | 4 | no groups/namespaces commands |
| catalog dump and interactive catalog shell | PBS | missing | 3 | no catalog dump/shell |
| Change detection mode legacy/data/metadata (split pxar, fast file backup) | PBS | missing | 3 | no change detection modes |
| client key create/change-passphrase/show/paperkey/master key | PBS | missing | 3 | backup archives unencrypted |
| client login/logout ticket, fingerprint, env vars, credentials via systemd creds | PBS | partial | 3 | no login/logout ticket command tested; no systemd-creds |
| proxmox-backup-client mount/unmount | PBS | missing | 3 | no mount |
| client prune (dry-run) and garbage-collect | PBS | partial | 3 | no garbage-collect command |
| client benchmark (TLS, SHA256, compress, AES) | PBS | missing | 2 | no benchmark command |
| Exclude via .pxarexclude files | PBS | partial | 2 | not for VM/CT backups |
| Client rate limit and burst options | PBS | missing | 2 | no rate limit options |
| client status of datastore usage | PBS | partial | 2 | no CLI status command for datastore usage |
| client task list/log/stop | PBS | partial | 2 | no abort of a running backup |
| Windows backup client (unofficial community build; official support limited) | PBS | missing | 2 | no Windows client |
| Shell completion and man pages | PBS | partial | 1 | man pages not checked |
| proxmox-backup-debug (inspect chunks, index, api, recover, diff, namespace check) | PBS | missing | 1 | no chunk/index debugging tool |
| client backup of image data piped from FIFO/stdin | PBS | missing | 1 | no stdin/FIFO image backup |

### pbs-datastore

| function | in | Horcrux | w | note |
|---|---|---|---|---|
| Chunk-level deduplication across all backups in datastore (fixed and dynamic chunks, zstd compression) | PBS | works | 5 | fixed 4MiB chunks only, gzip not zstd, store per backup directory, no cross-storage dedup; guest is fully read each run |
| Browse datastore content tree (groups, snapshots, files, sizes, verification state, comments) | PBS | partial | 5 | flat list: no groups/snapshots tree, no per-file listing inside an archive |
| Create a directory-backed datastore (local path) | PBS | partial | 5 | no datastore object (no per-datastore settings/tuning); a directory is just a target |
| Forget (delete) snapshot or whole backup group from GUI/CLI | PBS | works | 5 |  |
| List, show, edit and remove a datastore (remove config only, data kept) | PBS | partial | 5 | no edit/remove of a datastore as such; read-only list |
| Remove datastore and optionally destroy all its data (destroy-data) | PBS | partial | 4 | deleting backups removes archive files; no datastore destroy-data option |
| Create ext4/XFS filesystem on a disk and auto-create datastore from it | PBS | partial | 4 | no ext4/xfs mkfs + auto datastore seen (mkfs only in ceph/lxc code) |
| Backup namespaces (up to 8 levels) to separate tenants/hosts in one datastore | PBS | missing | 4 | GET /api/backups/namespaces 404; Backup struct has no namespace field |
| Per-namespace ACL paths and permissions (Audit/Modify/Read/Backup) | PBS | missing | 4 | no namespace concept; RBAC has VM.Backup privilege on /vms paths only |
| Mark snapshots protected (exempt from prune/forget) | PBS | works | 4 |  |
| Ransomware hardening guidance: per-host tokens with Backup-only ACL, append-only style chunk store, offsite sy | PBS | partial | 4 | no append-only/backup-only datastore tokens; node can delete its own backups |
| Datastore usage/ dedup factor/ history graphs and estimated full date | PBS | partial | 4 | no dedup factor, history graphs or estimated-full date |
| Immutability/WORM for disk datastore (not provided natively; protected flag + tape WORM + S3 object lock via b | PBS | partial | 3 | no immutability beyond protected flag |
| Datastore maintenance mode (read-only / offline) | PBS | partial | 3 | only on/off: no 'read-only' maintenance mode (reads allowed, writes refused) and no 'offline' with reason/timestamp; restore-from-disabled-pool behavi... |
| Add/edit notes on backup snapshots and groups | PBS | works | 3 | no group-level notes |
| Show/change owner of a backup group | PBS | missing | 3 | no owner field on Backup; no route |
| Removable datastore: mount/unmount device, reuse on another host, gc-on-unmount | PBS | missing | 3 | no route on node (404 probe) and no code in crates/horcrux-backup |
| Re-attach existing datastore from disk to a rebuilt PBS (reuse-datastore) | PBS | missing | 3 | catalog is in horcrux DB; no route to scan/import archives found in a directory |
| S3-compatible object store as datastore backend (endpoint config, fingerprint pin, local cache, refresh, reuse | PBS | missing | 3 | partial: S3-compatible offsite target + copy + restore-from-target (USER_MANUAL Offsite copies); not a datastore backend |
| Verify new backups immediately after upload (per-datastore option) | PBS | missing | 3 | no verify-after-backup flag in job/config |
| Unified job status lists (last run state, next run) for sync, verify, prune and tape jobs | PBS | partial | 3 | only backup jobs exist; no sync/verify/prune/tape job lists |
| Run prune over a whole datastore/namespace tree once (not per group), with dry run | PBS | missing | 3 | prune is per guest only (PruneRequest.target_id required) |
| Run a configured prune job on demand | PBS | works | 3 |  |
| Datastore status with active reader/writer operations count (blocks unmount/maintenance) | PBS | missing | 2 | no reader/writer operation counts |
| Upload and view the client backup log (client.log) in a snapshot | PBS | missing | 2 | backup tasks keep status only; no client log upload |
| Download individual archive file (e.g. pxar/blob/index.json) of snapshot from GUI | PBS | missing | 2 | no download route for archives (/api/backups/:id/download 404) |
| Move backup group or whole namespace subtree (merge-groups, max-depth, delete-source) | PBS | missing | 2 | no route on node (404 probe) and no code in crates/horcrux-backup |
| Datastore tuning options (chunk-order, sync-level, gc-atime cutoff/safety-check, gc-cache-capacity, verificati | PBS | missing | 2 | no route on node (404 probe) and no code in crates/horcrux-backup |
| GC job overview listing per datastore with last run, next run and result | PBS | missing | 2 | no GC jobs |
| S3 endpoint connectivity check, list buckets, reset request/traffic counters (scheduled or manual) | PBS | missing | 2 | no S3 endpoint |
| Bandwidth rate limits for S3 endpoints (in/out) and HTTP proxy support for S3 | PBS | missing | 2 | no S3 |
| Refresh S3 datastore local cache from the object store | PBS | missing | 2 | no S3 datastore |
| Verify job parallelism (reader and verify thread counts) | PBS | missing | 2 | no thread options |
| S3 datastore request/traffic stats and threshold notifications | PBS | missing | 1 | no route on node (404 probe) and no code in crates/horcrux-backup |
| Maximum allowed timestamp skew for incoming backups | PBS | not-applicable | 1 | no client push protocol; backups are made by the node itself |

### pbs-disks

| function | in | Horcrux | w | note |
|---|---|---|---|---|
| ZFS pool status details (vdev tree, errors, scrub state) in GUI | PBS | partial | 3 | no ZFS vdev/error/scrub-state view or scrub trigger reachable on the installed build |

### pbs-encryption

| function | in | Horcrux | w | note |
|---|---|---|---|---|
| Client-side encryption key creation (AES-256-GCM, KDF scrypt/pbkdf2 or none) | PBS | missing | 5 | backup archives unencrypted |
| Per-PVE-storage encryption key (storage.cfg encryption-key + master pubkey) | PBS | missing | 4 | backup archives unencrypted |
| Show key info/fingerprint, per-snapshot key fingerprint shown in GUI | PBS | missing | 3 | backup archives unencrypted |
| Server-side stored encryption keys (create/import, archive, delete) used by sync encryption | PBS | missing | 3 | backup archives unencrypted |
| Master RSA key pair: create, import public key, auto-wrap encrypted key copy per backup | PBS | missing | 3 | backup archives unencrypted |
| Recover encryption key using master private key | PBS | missing | 3 | backup archives unencrypted |
| Change key passphrase | PBS | missing | 2 | backup archives unencrypted |
| Paper backup of key/master key (QR + text) | PBS | missing | 2 | backup archives unencrypted |
| Server-side encryption/decryption during sync jobs (encrypted push, pull decrypt) | PBS | missing | 2 | backup archives unencrypted |
| Tape media encryption key management (per media pool, key fingerprint, backup key on tape) | PBS | missing | 2 | backup archives unencrypted |

### pbs-gc-prune

| function | in | Horcrux | w | note |
|---|---|---|---|---|
| Start GC manually and view GC status/log (pending chunks, removed bytes, dedup factor) | PBS | missing | 5 | no manual GC, no GC status/log |
| Scheduled garbage collection per datastore (calendar event) | PBS | missing | 5 | dedup chunk GC only runs when a backup is deleted (1 h grace, HORCRUX_BACKUP_GC_GRACE_SECS); no schedule |
| Prune jobs with schedule, keep-last/hourly/daily/weekly/monthly/yearly, namespace scoping and max-depth | PBS | partial | 5 | no separate prune-job object/schedule, no namespace scope; prunes every backup of the guest on that storage |
| Manual prune with dry run on a group | PBS | works | 4 |  |
| systemd-style calendar event schedule editor for jobs | PBS | partial | 3 | no systemd calendar-event syntax or editor |
| Prune simulator (calendar/keep options preview) | PBS | partial | 2 | no graphical simulator |

### pbs-install

| function | in | Horcrux | w | note |
|---|---|---|---|---|
| Install PBS or client on plain Debian / on Proxmox VE host via apt | PBS | not-applicable | 2 | Gentoo-based product, installed from ISO or emerge, not apt |
| PXE/iPXE-compatible auto-install ISO preparation | PBS | partial | 2 | PXE preparation tool not tried |

### pbs-network

| function | in | Horcrux | w | note |
|---|---|---|---|---|
| Live current traffic per traffic-control rule | PBS | missing | 2 | no traffic control |
| Traffic control rules keyed on authenticated user in addition to source network | PBS | missing | 2 | no traffic control |

### pbs-notify

| function | in | Horcrux | w | note |
|---|---|---|---|---|
| Events: GC, prune, verify, sync, tape, ACME, updates, package updates | PBS | partial | 3 | no GC/prune/verify/sync/tape events (those jobs absent) |
| Notification matchers with match rules (severity, type, field regex, calendar) | PBS | works | 3 |  |
| Notification targets: sendmail, SMTP, Gotify, webhook | PBS | partial | 3 | no native Gotify or local-sendmail target type (Gotify only via generic webhook, untested against a real Gotify); SMTP STARTTLS/auth against a real se... |
| Test notification target | PBS | works | 3 | targets are webhook/SMTP/Slack/Teams/Discord/PagerDuty only; no Gotify/sendmail-binary target |
| System mail forwarding (root mail to target) | PBS | partial | 2 | root/system mail is not forwarded anywhere; installer-collected notification address unused; admin must configure nullmailer remotes by hand |
| Notification queue and legacy-sendmail notification mode | PBS | missing | 1 | no queue/legacy mode |
| Override notification templates | PBS | missing | 1 | no template override |

### pbs-restore

| function | in | Horcrux | w | note |
|---|---|---|---|---|
| VM dirty-bitmap fast incremental backup | PBS | partial | 5 | no QEMU dirty-bitmap incremental reads |
| File browser in PBS GUI: browse and download single files/folders as zip/pxar from a snapshot | PBS | missing | 5 | no file browser in UI for backups; route probes 404 |
| PVE VM (dirty bitmap incremental) and CT backups to PBS | PBS | works | 5 | no dirty-bitmap incremental; full read each run |
| PVE GUI per-guest File Restore button (via PBS storage) | PBS | missing | 5 | no per-guest File Restore (see pve-backup-file-restore) |
| PVE storage type pbs (fingerprint, namespace, encryption, content-dir) | PBS | missing | 5 | storage types are directory/nfs/cifs etc; no PBS storage type, fingerprint, namespace or encryption fields |
| Restore full disk image to block device / file | PBS | missing | 5 | restore always creates a guest (VM disks go to the VM storage dir or a directory pool); no restore of a disk image to a block device/file path |
| proxmox-file-restore list/extract of files from pxar and VM disk images (VM restore image) | PBS | missing | 4 | no list/extract of files in a backup via CLI (horcrux backup: list/show/create/restore/verify/delete/prune/schedule/jobs/run-job/delete-job) |
| PVE live-restore VM from PBS (start VM while restoring) | PBS | missing | 4 | restore must finish before the guest starts (no live-restore option in RestoreRequest) |
| PVE backup fleecing for slow PBS targets | PBS | missing | 3 | see pve-backup-fleecing |
| FUSE mount of pxar archive; loop map of img via client | PBS | missing | 3 | no mount of backups |
| proxmox-backup-restore-image (minimal kernel/initrd VM to read guest disk filesystems) | PBS | missing | 3 | no restore-image helper VM to read guest filesystems |
| pxar CLI: create/extract/list/mount archive | PBS | missing | 2 | no pxar format (archives are tar + manifest; dedup uses .hxidx JSON index) |
| Restore without running PBS (proxmox-backup-debug/chunk files) | PBS | works | 1 | only for non-dedup archives; deduplicated (chunk-store) backups need the product to reassemble (no standalone restore tool like proxmox-backup-debug) |

### pbs-sync

| function | in | Horcrux | w | note |
|---|---|---|---|---|
| Remote config (PBS remote host, auth-id, password/token, fingerprint) | PBS | missing | 5 | GET /api/remotes 404; no PBS remote config (migration peers are a different thing) |
| Pull sync jobs from remote datastore (schedule, remove-vanished, group-filter, transfer-last, max-depth) | PBS | missing | 5 | no sync jobs/remotes (/api/sync-jobs, /api/remotes 404); no way to copy backups to a second node/datastore from Horcrux |
| Push sync jobs to remote datastore | PBS | missing | 4 | no sync jobs/remotes (/api/sync-jobs, /api/remotes 404); no way to copy backups to a second node/datastore from Horcrux |
| Run sync job manually and view log | PBS | missing | 4 | no sync jobs/remotes (/api/sync-jobs, /api/remotes 404); no way to copy backups to a second node/datastore from Horcrux |
| Browse a remote PBS (list its datastores, namespaces, groups) when building sync jobs | PBS | missing | 3 | no sync jobs/remotes (/api/sync-jobs, /api/remotes 404); no way to copy backups to a second node/datastore from Horcrux |
| Local datastore-to-datastore sync (no remote) | PBS | missing | 3 | no sync jobs/remotes (/api/sync-jobs, /api/remotes 404); no way to copy backups to a second node/datastore from Horcrux |
| Namespace mapping in sync jobs (source ns -> target ns) | PBS | missing | 3 | no sync jobs/remotes (/api/sync-jobs, /api/remotes 404); no way to copy backups to a second node/datastore from Horcrux |
| Rate limit (bandwidth) for sync jobs | PBS | missing | 3 | no sync jobs/remotes (/api/sync-jobs, /api/remotes 404); no way to copy backups to a second node/datastore from Horcrux |
| Route remote and S3 connections through the node's HTTP proxy (per-remote option) | PBS | missing | 2 | no sync jobs/remotes (/api/sync-jobs, /api/remotes 404); no way to copy backups to a second node/datastore from Horcrux |
| Sync only verified snapshots / encrypted-only / unencrypted-only filters | PBS | missing | 2 | no sync jobs/remotes (/api/sync-jobs, /api/remotes 404); no way to copy backups to a second node/datastore from Horcrux |
| Parallel group sync worker-threads | PBS | missing | 1 | no sync jobs/remotes (/api/sync-jobs, /api/remotes 404); no way to copy backups to a second node/datastore from Horcrux |

### pbs-sys

| function | in | Horcrux | w | note |
|---|---|---|---|---|
| ACME / Let's Encrypt accounts, HTTP + DNS-API challenge plugins, auto-renewal | PBS | partial | 3 | HTTP/DNS-01 challenge flow cannot be exercised (outside system: no public DNS/ACME CA reachable for lab names); no DNS plugin list seen |
| Upload custom TLS certificate | PBS | works | 3 | no CSR generation flow seen; chain/intermediate handling not tried |
| Dashboard with status, usage, running tasks, subscription | PBS | works | 3 | no subscription / per-datastore usage panel |
| Directory storage on disk (ext4/xfs mount via GUI) | PBS | works | 3 |  |
| Initialize disk with GPT, wipe disk | PBS | missing | 3 | no init-GPT / wipe-disk / partition create from API or GUI (only Ceph OSD create wipes a whole disk) |
| Disk list with SMART status/attributes and wearout | PBS | partial | 3 | smartctl is not installed on the stock ISO so SMART status/attributes/wearout/self-tests never work until the admin emerges smartmontools; real wearou... |
| DNS settings | PBS | works | 3 | no per-interface DNS; resolv.conf rewritten directly |
| Node options (alias, ACME domains, default language, http-proxy, email-from, task-log-max-days) | PBS | partial | 3 | no node alias, ACME-domain list, http-proxy or email-from options; locale is the host locale, not a GUI language |
| External metric server (InfluxDB HTTP/UDP) | PBS | partial | 3 | InfluxDB push not tested |
| Network interface config (bridge/bond/VLAN, apply/revert) | PBS | works | 3 | bridge/bond/VLAN creation is immediate (no staged pending-changes list: GET /api/network/pending empty); rollback guard applies to the management link... |
| Node reboot/shutdown from GUI | PBS | partial | 3 | no GUI/API button to reboot or shut down a node (only via ssh/console or BMC power-down of idle power-managed nodes) |
| Package repository management (enterprise/no-sub/test, add/enable/disable) | PBS | missing | 3 | no repository management route (/api/system/repositories 404); Gentoo uses portage config/binhost, no GUI |
| Node CPU/memory/net/IO graphs | PBS | works | 3 | history only keeps about an hour by default (in-memory/short retention, no RRD day/week/month/year timeframes); UI graph rendering not screenshot-chec... |
| Start/stop/restart system services from GUI | PBS | works | 3 |  |
| Node console/shell from GUI (xterm.js) | PBS | works | 3 | banner advertises Web UI on :8006 while the UI listens on 443 (cosmetic) |
| Subscription key entry/status | PBS | not-applicable | 3 | open-source product, no subscription keys |
| Syslog/journal viewer in GUI | PBS | works | 3 |  |
| Task list, per-task log view, abort, filter by type/status/user | PBS | partial | 3 | no abort and no type/status filter seen |
| Time zone and NTP/time sync | PBS | works | 3 | no manual 'set time now'; NTP status (offset/stratum) not shown by these routes |
| Traffic control: network rate limits (in/out) per source network, time frames | PBS | missing | 3 | no traffic-control route (404) |
| APT updates: refresh, list, upgrade via GUI, changelog, repository status | PBS | partial | 3 | no changelog view, no repository status/mirror selection page; refresh task reports error when the dev-restore plan fails; no upgrade scheduling UI be... |
| Create ZFS pool (RAID0/1/10/Z1/Z2/Z3, ashift, compression) from GUI | PBS | missing | 3 |  |
| proxmox-boot-tool: ESP sync, kernel pin, Secure Boot, kernel cmdline | PBS | not-applicable | 2 | proxmox-boot-tool is Debian/ESP specific; Gentoo equivalents: horcrux-boot-sync, /api/system/kernel-line, boot environments (horcrux-be) |
| LVM and LVM-thin listing/management | PBS | partial | 2 | not exercised |
| No built-in HA/cluster for PBS (single node; sync for redundancy) | PBS | not-applicable | 1 | PBS has no HA; nothing to test |
| Override network device names (pinning) | PBS | missing | 1 | no interface name pinning feature |

### pbs-tape

| function | in | Horcrux | w | note |
|---|---|---|---|---|
| Media inventory management: list pool media, media sets, content, set status (full/damaged/retired), move to v | PBS | missing | 4 | no tape support (/api/tape* 404, no code) |
| Configure tape changer/autoloader (scan, status, transfer, inventory) | PBS | missing | 3 | no tape support (/api/tape* 404, no code) |
| Configure tape drive (LTO, scan, status, load/unload, rewind, eject, format) | PBS | missing | 3 | no tape support (/api/tape* 404, no code) |
| Load media by label or slot, unload, eject, rewind from GUI/API | PBS | missing | 3 | no tape support (/api/tape* 404, no code) |
| Tape backup jobs (schedule, datastore->pool, eject-media, export-media-set, latest-only, notify) | PBS | missing | 3 | no tape support (/api/tape* 404, no code) |
| Label tapes, barcode label support | PBS | missing | 3 | no tape support (/api/tape* 404, no code) |
| One-off tape backup of a datastore to a pool without a saved job, and run a tape job now | PBS | missing | 3 | no tape support (/api/tape* 404, no code) |
| Media pools (allocation policy, retention policy, encryption key, template naming) | PBS | missing | 3 | no tape support (/api/tape* 404, no code) |
| Restore from tape (full media set or single snapshot, namespace mapping) | PBS | missing | 3 | no tape support (/api/tape* 404, no code) |
| proxmox-tape, pmt and pmtx CLI tools | PBS | missing | 2 | no tape support (/api/tape* 404, no code) |
| Tape disaster-recovery restore onto fresh PBS | PBS | missing | 2 | no tape support (/api/tape* 404, no code) |
| Drive diagnostics: cartridge memory, volume statistics (SCSI log 17h), read label, format media | PBS | missing | 2 | no tape support (/api/tape* 404, no code) |
| Update inventory, restore catalog, scan media | PBS | missing | 2 | no tape support (/api/tape* 404, no code) |
| Tape encryption key mgmt (create, restore from tape, paperkey) | PBS | missing | 2 | no tape support (/api/tape* 404, no code) |
| Tape cleaning | PBS | missing | 1 | no tape support (/api/tape* 404, no code) |
| WORM tape support | PBS | missing | 1 | no tape support (/api/tape* 404, no code) |

### pbs-verify

| function | in | Horcrux | w | note |
|---|---|---|---|---|
| Scheduled verification jobs (datastore, namespace, ignore-verified, outdated-after days) | PBS | missing | 5 | no verify-job route/object; verification is manual only |
| Manual verify of snapshot, group, namespace or datastore | PBS | partial | 4 | single snapshot only; no group/namespace/datastore verify |
| Per-snapshot verification state shown, failed snapshots flagged and re-uploadable | PBS | partial | 4 | no re-upload/heal of failed snapshot |
| Verification of encrypted chunks without the key (integrity only) | PBS | missing | 2 | backups are not encrypted, so nothing to verify without a key |

### pdm-admin

| function | in | Horcrux | w | note |
|---|---|---|---|---|
| APT repository management on the PDM host (enable/disable enterprise/no-sub/test) | PDM | missing | 3 | no repo management route |
| Certificate info, ACME order/renew and revert to self-signed on the PDM host | PDM | works | 3 |  |
| View/filter/follow the PDM API access log and count failures per client or user | PDM | works | 2 |  |
| APT history, terminal log, pending/transaction changelogs on the PDM host | PDM | missing | 2 |  |
| Shell console on the PDM host itself | PDM | partial | 2 | browser node shell not exercised in a browser by me |
| Subscription key of the PDM host itself | PDM | not-applicable | 2 | no subscription key in Horcrux |
| System report generation on the PDM host | PDM | works | 1 |  |

### pdm-auth

| function | in | Horcrux | w | note |
|---|---|---|---|---|
| ACL with roles and paths on remotes/resources/views/folders | PDM | partial | 3 |  |
| PAM and PDM built-in realms | PDM | works | 3 |  |
| OpenID Connect realm | PDM | works | 3 | no group/role mapping from OIDC claims beyond default_group; users created on first login only |
| LDAP/AD realm user sync in PDM | PDM | missing | 3 | no LDAP/AD user/group sync job for Horcrux realms |
| LDAP and Active Directory realms | PDM | partial | 3 |  |
| Two-factor (TOTP, WebAuthn, recovery keys) | PDM | partial | 3 |  |
| Users, API tokens | PDM | partial | 3 |  |
| Separate privilege for guest power actions vs manage (ResourceOperator role) | PDM | partial | 2 | not verified that power actions have a separate privilege from config |

### pdm-ceph

| function | in | Horcrux | w | note |
|---|---|---|---|---|
| Set/clear cluster OSD flags and mark OSD in/out from PDM (needs System.Modify on all sharing remotes) | PDM | partial | 3 | Ceph cannot be installed through the product on the stock ISO today (boost USE python mismatch), so no live Ceph function could be exercised; stays pa... |

### pdm-dashboard

| function | in | Horcrux | w | note |
|---|---|---|---|---|
| Dashboard widgets: Nodes Needing Attention (offline, HA maintenance/fencing, pending kernel reboot, version dr | PDM | partial | 3 | offline/maintenance state is available through /api/cluster/maintenance and nodes status but not as a nodes-needing-attention widget; no remotes |
| Remote locations on map widget incl. running migrations shown on map | PDM | missing | 1 | absent |

### pdm-firewall

| function | in | Horcrux | w | note |
|---|---|---|---|---|
| View/edit guest (VM/CT) firewall options and view rules from PDM | PDM | missing | 3 | not via central manager |
| View/edit cluster and node firewall options and view rules on remotes, per-remote firewall status | PDM | partial | 3 | firewall is node-scoped (/api/firewall/:scope/apply); no cluster-wide firewall options/rules view of remotes |

### pdm-guests

| function | in | Horcrux | w | note |
|---|---|---|---|---|
| Bulk migrate selected guests within a remote to a target node (evacuate a node), with parallelism | PDM | partial | 4 | bulk run itself not executed on the shared lab |
| Bulk hibernate / bulk start / bulk shutdown guests across a remote, node or view | PDM | partial | 3 | no bulk start/shutdown/hibernate action across a remote's guests from one call |
| Edit common guest config (name, CPU, memory, startup, protection) with pending-change view and revert | PDM | missing | 3 | absent |

### pdm-migrate

| function | in | Horcrux | w | note |
|---|---|---|---|---|
| Cross-cluster (remote-to-remote) VM live migration, with storage and bridge mapping | PDM | missing | 4 | no remote-to-remote live migration |
| Live-migrate guest between nodes of one remote | PDM | works | 4 |  |
| Cross-cluster container migration (restart mode) | PDM | works | 3 | intra-cluster only (no cross-cluster/remote migration); the migration did not appear at the top of /api/cluster/moves in my check |
| Pre-migration checks / target selection | PDM | partial | 3 | intra-cluster only |
| Migration bandwidth limit option | PDM | partial | 2 | per job only; enforcement not measured |

### pdm-multicluster

| function | in | Horcrux | w | note |
|---|---|---|---|---|
| Add Proxmox Backup Server remote | PDM | missing | 4 | cannot add a PBS remote |
| Add Proxmox VE remote (cluster or single node) using API token, fingerprint | PDM | partial | 4 | read-only graph import of a PVE remote; no control of it (no actions, no migration), no cluster-vs-single-node distinction, no fingerprint pin |
| Global dashboard (resource usage, failed tasks, status of all remotes, subscription, top entities) | PDM | partial | 4 | no global dashboard of several clusters (resource usage, failed tasks, remote status) |
| Guest start/stop/shutdown/reboot/suspend and bulk actions across remotes | PDM | missing | 4 | no start/stop/bulk across nodes/remotes from one place |
| Open guest console / noVNC via PDM | PDM | partial | 4 | GET /api/cluster/console-endpoint {vip,holder} gives one floating console address for the cluster; no per-remote console |
| Guest list/tree view with filter, tags, notes | PDM | partial | 4 |  |
| Edit, disable, re-enable, remove remote; delete token on remote | PDM | partial | 4 | no edit/disable of a source (delete and re-add); no token cleanup on remote |
| Remote status (OK/Degraded/Failed) and detail diagnostics, last collection error | PDM | partial | 4 | no OK/Degraded/Failed status table or last-collection time per remote |
| Aggregated remote task list and log across remotes with retention setting | PDM | missing | 4 | no aggregated task list across nodes/remotes |
| Resource tree/list with filter and search across all remotes (nodes, guests, storage) | PDM | partial | 4 | tree/search local node only: not even all nodes of the own cluster |
| Update management summary: available updates/patches per node, rollout updates | PDM | missing | 4 | no update summary across nodes/remotes |
| Ceph cluster overview/detail (monitors, managers, OSDs, pools, CephFS, flags), maintenance actions | PDM | partial | 3 | Ceph cannot be installed through the product on the stock ISO today (boost USE python mismatch), so no live Ceph function could be exercised; stays pa... |
| View/edit guest config, tags, notes from PDM | PDM | missing | 3 | no central guest config/tags/notes |
| Guest snapshots create/rollback/delete from PDM | PDM | missing | 3 | not from one central place |
| Metric collection and RRD graphs for remotes, configurable interval | PDM | partial | 3 | cluster members report cpu/mem usage to each other (GET /api/cluster/nodes cpu_usage,memory_used for both nodes); no history/RRD, no external remotes |
| Reboot/shutdown PVE and PBS nodes from PDM | PDM | partial | 3 | no reboot/shutdown from the cluster UI (only wake, BMC on, idle power-down via BMC); no PBS/remote-cluster node power (single cluster) |
| PBS remote status: datastores usage, tasks | PDM | missing | 3 | no Datacenter-Manager-style multi-cluster layer for PBS remote status |
| Probe and pin remote certificate fingerprint | PDM | partial | 3 | no fingerprint probe/pin |
| EVPN zones and VNets configuration across multiple remotes | PDM | missing | 3 | no Datacenter-Manager-style multi-cluster layer for EVPN across remotes |
| SDN status overview across remotes | PDM | missing | 3 | no Datacenter-Manager-style multi-cluster layer for SDN status across remotes |
| Global search across inventory | PDM | partial | 3 | local node only; no remotes |
| Subscription registry: key pool, node status, assign/clear keys | PDM | not-applicable | 3 | Horcrux has no subscription/key model (open-source; no /api/subscription: 404) |
| Custom Views with resource filters and customizable dashboard widgets incl. map widget | PDM | missing | 3 | no custom views/widgets |
| Firewall overview across remotes | PDM | missing | 2 | no Datacenter-Manager-style multi-cluster layer for firewall overview across remotes |
| Remote folders to organise remotes, per-folder notes and ACL | PDM | missing | 2 | absent |
| Notes page in PDM | PDM | missing | 1 | absent |

### pdm-pbs

| function | in | Horcrux | w | note |
|---|---|---|---|---|
| Browse a PBS remote's datastore content: namespaces, snapshots, rrd, GC/mount status, verification state | PDM | missing | 3 | no PBS datastore browsing from a central manager |

### pdm-remotes

| function | in | Horcrux | w | note |
|---|---|---|---|---|
| Folder-scoped permissions (/folder/<path>), NoAccess role and Resource.PowerManagement privilege | PDM | partial | 3 | pool-scoped permissions maybe; no folder paths/NoAccess role verified |
| Disable a remote during maintenance to pause polling; duplicate-cluster detection when adding | PDM | missing | 3 | cannot disable a remote, no duplicate-cluster detection |
| Open node shell (termproxy) on a PVE or PBS remote node from PDM | PDM | partial | 3 | node shell ticket/ws exists for the node you are connected to (open each node separately); not tested here |
| Per-node storage status and usage history graphs for remote PVE storages | PDM | missing | 3 | absent |
| View network interfaces of remote PVE nodes | PDM | missing | 2 | absent |
| Edit PVE node notes and read node config from PDM | PDM | missing | 1 | absent |

### pdm-sdn

| function | in | Horcrux | w | note |
|---|---|---|---|---|
| View EVPN IP-VRF and MAC-VRF tables per node; list SDN controllers across remotes | PDM | missing | 2 | absent |

### pdm-subscriptions

| function | in | Horcrux | w | note |
|---|---|---|---|---|
| Subscription pending-change queue: apply, clear, revert, queue-clear, check, adopt existing live keys, auto-as | PDM | not-applicable | 3 | no subscription model in Horcrux |

### pdm-sys

| function | in | Horcrux | w | note |
|---|---|---|---|---|
| REST API and CLI (proxmox-datacenter-manager-client/admin) | PDM | partial | 3 | openapi yaml is sparse (only some paths listed) |
| Automated installations: prepared answers, target filters, ISO preparation, token mgmt | PDM | missing | 3 | no automated installation preparation in product |
| Certificate management: custom upload and ACME/Let's Encrypt | PDM | partial | 3 | Proof line is only 'routes exist/listed', no effect shown. Observed: GET /api/tls/status has acme_last_result ok (staging directory, valid_until 2027-... |
| PDM host network, DNS, time | PDM | partial | 3 |  |
| Notification targets/matchers (sendmail, SMTP, gotify, webhook) | PDM | partial | 3 |  |
| PDM host package updates, syslog, tasks, services | PDM | works | 3 |  |
| Node options (metric interval, task retention) | PDM | missing | 2 | no node options for metric interval/task retention |
| Folder-based layout for vCenter users | PDM | missing | 1 | absent |
| Host ZFS, boot tool, Secure Boot admin | PDM | partial | 1 | boot environments need ZFS root; not exercisable here |

### pdm-tasks

| function | in | Horcrux | w | note |
|---|---|---|---|---|
| Task statistics and running-migrations list across remotes, task cache refresh | PDM | partial | 2 | running migrations visible per node (jobs live on the source node) not across remotes |

### pdm-updates

| function | in | Horcrux | w | note |
|---|---|---|---|---|
| Package versions of all nodes of a remote and version drift within a cluster | PDM | missing | 3 | no version drift view across nodes (horcrux versions CLI is per node) |
| Per-remote-node APT: refresh package DB, list updates, changelogs, history, repositories (PVE and PBS remotes) | PDM | missing | 3 | absent |
| Refresh update summary of all remotes and cached per-remote update info | PDM | missing | 3 | absent |

### replication

| function | in | Horcrux | w | note |
|---|---|---|---|---|
| Create storage replication job (Datacenter/guest>Replication) schedule, rate, target | PVE | partial | 5 | ZFS-only (VM disks must sit on a storage pool that is a ZFS dataset: otherwise 'disks of VM not on a ZFS dataset'); schedule only hourly/daily/weekly/... |
| Calendar-event schedules (*/15, mon..fri 02:30) for replication and backup jobs | PVE, PBS | partial | 4 | only four fixed schedule words in replication; backup jobs accept cron |
| Handle failover with replication and reverse direction | PVE | missing | 4 |  |
| Schedule job now (pvesr schedule-now) | PVE | works | 4 |  |
| Replication status, last sync, duration, failures | PVE | partial | 4 | no sync duration, failure count or next-retry shown; transferred_bytes stayed 0 on a successful sync |
| Replication error handling: failed-sync retry backoff, orphaned snapshots clean-up | PVE | partial | 3 | no failed-sync retry/backoff policy or orphan snapshot cleanup seen |
| Read replication job log per job and node | PVE | partial | 3 | only last_error/status; no per-job log |
| Delete/force-delete replication job and clean up | PVE | partial | 3 | job removed but replica dataset and snapshots on both sides are left behind; no force-delete/cleanup |
| Node Replication page listing jobs | PVE | partial | 3 | per node list only, not cluster-wide; job list does not show the VM's other-node jobs |

### sdn

| function | in | Horcrux | w | note |
|---|---|---|---|---|
| Apply pending SDN changes cluster-wide, reload | PVE | partial | 5 |  |
| VNets (tag, alias, vlanaware, isolate-ports) | PVE | partial | 5 | no vnet edit (PUT /api/sdn/vnets/:id -> 405); isolate-ports (per-port isolation) absent, only host_isolated |
| VLAN zone | PVE | works | 5 |  |
| SDN fabric node membership (add node to fabric with interfaces/router id) | PVE | missing | 4 | no fabric nodes |
| Subnets (CIDR, gateway, SNAT, DHCP range) | PVE | partial | 4 | no DHCP range in the subnet (DHCP is separate /api/network/dhcp), no subnet edit |
| Simple SDN zone (NAT, dedicated VRF) | PVE | partial | 4 | isolated bridge + SNAT works; no VRF-based dedicated zone |
| VXLAN zone | PVE | partial | 4 |  |
| SDN dry-run: show diff of what apply would change before applying | PVE | missing | 3 | no dry-run/diff |
| EVPN runtime view: zone IP-VRF routes and VNet MAC-VRF table | PVE | missing | 3 | no EVPN VRF view |
| SDN fabric status per node: routes, neighbors, interfaces | PVE | missing | 3 | no fabric status |
| List PVE IPAM entries (allocated IPs per IPAM) | PVE | works | 3 |  |
| SDN global config lock and rollback of pending SDN changes | PVE | missing | 3 | no lock/rollback |
| Prefix list entries (seq, action, prefix, le/ge) and route map entries (order, match/set actions) | PVE | missing | 3 | no prefix entries |
| Route map entries (order, action, match, set) create/edit/delete | PVE | missing | 3 | no route map entries |
| Manual IP mappings in a VNet (create/update/delete IPAM entry with MAC/hostname) | PVE | partial | 3 | no update of an existing mapping (delete+create) |
| DHCP via dnsmasq per zone | PVE | partial | 3 | dnsmasq DHCP per bridge works but is not wired to the zone/subnet object; leases to a real client not tested |
| IPAM plugins (pve built-in, phpIPAM, NetBox) and IP mappings | PVE | partial | 3 | built-in static IPAM only; no phpIPAM/NetBox plugins, no automatic allocation from guest NICs |
| SDN status per node/zone, bridge listing, vnet MAC learning view | PVE | partial | 3 | local node, per vnet only; no per-zone/per-node view, no MAC-learning table |
| EVPN zone (VRF VXLAN, exit nodes, anycast) | PVE | missing | 3 | no EVPN zone/exit nodes/anycast |
| QinQ zone | PVE | works | 3 |  |
| Controllers EVPN/BGP/IS-IS | PVE | missing | 2 | no EVPN/BGP/IS-IS controllers |
| DNS plugin (PowerDNS) for hostname registration | PVE | partial | 2 | local dnsmasq DNS for the network only; no PowerDNS/hostname-registration plugin; resolver query not run |
| BGP fabric | PVE | missing | 2 | no BGP fabric |
| OpenFabric fabric | PVE | missing | 2 | no OpenFabric fabric |
| OSPF fabric | PVE | missing | 2 | no OSPF fabric |
| WireGuard fabric with status (9.3) | PVE | missing | 2 | no WireGuard fabric |
| nftables firewall with VNet IPSets and ipam sets | PVE | missing | 2 | no VNet IPSets / ipam sets integration |
| VXLAN IPsec encryption setup and multiple EVPN exit nodes notes | PVE | missing | 1 | no VXLAN IPsec |
| Prefix lists and route maps | PVE | missing | 1 | no prefix lists/route maps |

### storage

| function | in | Horcrux | w | note |
|---|---|---|---|---|
| Add/edit/remove storage definition (GUI Datacenter>Storage, pvesm add/set/remove) | PVE | works | 5 | Edit is limited to name and enabled (location fixed, re-add to move); no content/node/option editing |
| CIFS/SMB storage type with domain/subdir/credentials | PVE | partial | 5 | success path (real SMB share mount, credentials/domain/version) unprovable without an SMB server (outside system); credentials only in cifs:// URL, no... |
| Storage content browser: list volumes, filter, remove, show config | PVE | works | 5 | No "show config"/extractconfig for backups; no per-volume owner/VMID column |
| Set allowed content types per storage (images, rootdir, iso, vztmpl, backup, snippets, import) | PVE | partial | 5 | Content types are a fixed directory layout; cannot choose which content types a storage may hold; no import type; no per-storage content restriction |
| Directory storage type | PVE | works | 5 | Mount-point/is_mountpoint checks and shared flag for directory pools not exposed |
| Download ISO/template from URL with checksum and query-url-metadata | PVE | partial | 5 | Only iso/img (no vztmpl or snippet download by URL); no query-url-metadata; sha256 only; no verify-certificates toggle |
| LVM storage type incl. wipe-on-remove, shared LVM and snapshot as volume chain | PVE | works | 5 | Shared-LVM on a LUN needs open-iscsi/multipath tools that the ISO lacks (see SAN items) |
| LVM-thin storage type | PVE | missing | 5 | No LVM-thin storage type (pool create, thin LV volumes, thin snapshots) |
| NFS storage type with mount options/version | PVE | partial | 5 | No NFS version/mount-options field in the add request; adding an unreachable server blocks storage API calls ~2 min (mount has no timeout: add with re... |
| Proxmox Backup Server storage type (fingerprint, encryption key, namespace, master key) | PVE | missing | 5 | No Proxmox Backup Server storage type (fingerprint, encryption key, namespace, master key); Horcrux uses its own backup storages |
| Ceph RBD storage type (internal and external cluster, krbd, namespace) | PVE | partial | 5 |  |
| Upload ISO/template/import file via web UI | PVE | works | 5 |  |
| ZFS pool storage type (sparse, blocksize) | PVE | partial | 5 | No sparse or blocksize option; pool must pre-exist (no create); volume snapshot POST returns 400 yet leaves a zfs snapshot behind that then makes volu... |
| Multipath LUN lifecycle: add another LUN, grow a LUN, remove a LUN, check path failures | PVE | partial | 4 | grow LUN not proven (tgtd file LUN does not resize online; multipathd resize ok but size stayed 200M); no one-click 'remove LUN' (done by hand), faile... |
| Explicit multipath entry per LUN WWID: alias, node restriction, per-LUN settings; list/add/edit/remove | PVE | missing | 4 | No explicit multipath entry per LUN |
| CephFS storage type (internal and external cluster) | PVE | partial | 4 | Pool only wraps an existing mount; no monitor/secret/fs-name fields, no external-cluster setup or mount management; no ceph tools on fresh ISO |
| ESXi import storage and import wizard for VMware VMs | PVE | partial | 4 | list/copy/convert from a real ESXi/vCenter cannot be tested (outside system; no ESXi in lab); no ESXi storage type, one-shot wizard only - stays parti... |
| Storage content type import (OVA/OVF/disk images) and import dialog | PVE | partial | 4 | no 'import' content type on storage pools / no import dialog from a storage's content list: the source path must be under a pool dir or the image libr... |
| iSCSI target storage (kernel / libiscsi) and LUN use | PVE | works | 4 | iscsiadm/open-iscsi are not on the stock ISO (discover answers 424 san-iscsiadm-missing until installed); initiator is open-iscsi only (no libiscsi/QE... |
| Restrict storage to nodes, enable/disable, shared flag | PVE | partial | 4 | No per-storage node restriction; shared flag exists only for LVM pools (and NFS/CephFS imply shared) |
| Per-storage prune-backups retention and max-protected-backups | PVE | partial | 4 |  |
| Hardware-specific multipath.conf device override sections edited cluster-wide with digest | PVE | missing | 3 | No hardware overrides with digest |
| iSCSI targets with their sessions and devices on a node (login/session view) | PVE | partial | 3 | No per-target session/device view proven |
| NVMe over Fabrics: list connected controllers and state; disconnect a controller (refused if in use) | PVE | partial | 3 | No connected-controller list or disconnect action |
| SAN status per node: iSCSI initiator name, nvme host NQN, tool availability across the cluster | PVE | partial | 3 | No initiator IQN / NVMe host NQN shown |
| Edit storage volume attributes: notes and protection flag on a volume, and read volume attributes | PVE | missing | 3 | No volume notes or protection flag |
| Adding unreachable network storage does not block the API | PVE | broken | 3 | mount runs inside request handler without timeout |
| Cloud-init custom snippets (user/network/meta) | PVE | partial | 3 |  |
| SAN view / guided shared LVM + cluster-wide multipath setup (9.3) | PVE | partial | 3 | first apply fails on stock ISO until dm-multipath module is loaded by hand ('DM multipath kernel driver not loaded', multipathd 'did not create a vali... |
| Move/alloc/free volume, pvesm alloc/free/path/extractconfig | PVE | partial | 3 | No move/copy volume between storages, no path/extractconfig; volume sizes whole GB only |
| Storage ACL path /storage/<id> permissions Datastore.* | PVE | works | 3 |  |
| Snippets content (hookscripts, cloud-init files) management | PVE | works | 3 |  |
| Storage status, usage, scan (nfs/cifs/iscsi/lvm/zfs/pbs scan) | PVE | partial | 3 | No scan endpoints (/api/storage/scan 404); only iSCSI discover via SAN (424 w/o tools); GB integer granularity |
| ZFS over iSCSI storage (LIO/istgt/iet/comstar providers) | PVE | missing | 3 | No ZFS-over-iSCSI storage type |
| List available storage plugin types and their metadata/capabilities | PVE | missing | 2 | No storage-type list endpoint (types hardcoded; /api/storage/content-types only) |
| Volume ownership model (volumes tied to guest VMID, free vs owned) and thin provisioning behaviour | PVE | partial | 2 | No owner/VMID model or free-vs-owned view; no sparse zvol option |
| BTRFS storage type (tech preview, subvolume) | PVE | partial | 2 | Success path unproven (no btrfs-progs on ISO); subvolume/snapshot code exists but not exposed beyond pool add |
| pvesm export/import volume streaming | PVE | missing | 2 | No pvesm export/import equivalent |
| NVMe over Fabrics storage type (new in 9.3) | PVE | partial | 2 | Not a storage-pool type; NVMe-oF connect/discovery unusable on published ISO (nvme-cli absent unless USE=san) |
| Storage identity: stable unique ID of a storage instance for detecting shared storage across nodes | PVE | missing | 1 | No storage identity/uuid route (pool id is a random uuid generated per add) |
| Copy a volume within/between storages (experimental API copy) | PVE | missing | 1 | No volume copy route |
| Manage custom storage plugins in the web UI (9.3) | PVE | missing | 1 | No custom storage plugin management |
| GlusterFS storage type (removed in PVE 9; check) | PVE | not-applicable | 1 | Removed in PVE 9. Horcrux still accepts storage_type glusterfs (pool saved without validation, unreachable server accepted) but mount.glusterfs absent |
| S3-compatible object storage as backup target (PBS S3 datastore; PVE page does not list it) | PVE | partial | 1 | No endpoint/keys fields in add request; not usable as backup target proven |

### tasks

| function | in | Horcrux | w | note |
|---|---|---|---|---|
| Syslog viewer (journal), filtering by date, structured system log view (9.3) | PVE | works | 5 | priority is inferred from text (no journald/priority field on this OpenRC node); service filter by unit name returned [] for sshd (no sshd lines logge... |
| Node task history with filters, status, user, type | PVE | partial | 5 | no filter by user/date range/guest id in API (only limit,status,type); registry keeps a bounded number (KEEP) |
| Task viewer log, stop running task | PVE | works | 5 |  |
| Cluster log tab at bottom of GUI | PVE | missing | 4 | GET /api/cluster/log -> 404; Tasks page lists node-local tasks only (cluster-wide only via audit/access logs) |
| Calendar-event schedule format (systemd style) with preview of future run times when editing job schedules | PVE | partial | 3 | no calendar-event syntax, no future-run preview |
| Cluster-wide log | PVE | missing | 3 | same: /api/cluster/log 404; audit log /api/audit/events is per node |
| Scheduler daemon for backup, replication and realm-sync jobs (status, restart, logs) | PVE | missing | 2 | no status/restart/log for the job scheduler |
| API access log view (9.3) | PVE | works | 2 |  |
| Download task log (pvesh/UPID) | PVE | partial | 2 | see proof |

### templates

| function | in | Horcrux | w | note |
|---|---|---|---|---|
| Appliance template management (pveam update/available/download/list/remove) | PVE | partial | 5 | no explicit "update index" step (catalog fetched live), no choice of template storage |
| Full clone (target storage, format, node, pool) | PVE | works | 5 | no target storage/format/pool selector in the request seen |
| Convert VM to template | PVE | partial | 5 | copies one disk (first or chosen), does not convert/lock the source VM; multi-disk VMs lose extra disks |
| Linked clone from template | PVE | works | 4 |  |
| TurnKey Linux appliance templates | PVE | missing | 3 | no TurnKey Linux catalog: grep -ri turnkey over repo finds nothing; catalog distros list has none |

### updates

| function | in | Horcrux | w | note |
|---|---|---|---|---|
| Refresh package index (apt update) from GUI | PVE | partial | 5 | refresh reports error (exit 1) although the sync itself worked, so the GUI shows a failed refresh; no progress lines during rsync; pending-upgrades li... |
| APT repositories management UI (enable/disable, add enterprise/no-subscription/test, Ceph repos) | PVE | missing | 5 | no repository management (enable/disable overlay, binhost, add testing branch) |
| Upgrade packages (apt dist-upgrade) from GUI with changelog view | PVE | works | 5 |  |
| Set/check/remove subscription key (pvesubscription) | PVE | not-applicable | 4 | no subscription key concept in Horcrux (no route: /api/system/subscription 404) |
| Kernel management (opt-in kernels, pin, proxmox-boot-tool) | PVE | partial | 4 | two lines only (stable/newest); no pin to an exact version, no choose-at-boot, no proxmox-boot-tool equivalent (BE pin needs ZFS root) |
| Changelog preview of pending updates grouped by source package before upgrade | PVE | missing | 3 | GET /api/system/packages shows installed/available version only; pending list from 'emerge --pretend'; no changelog/news (grep changelog in packages.r... |
| Update available notifications | PVE | partial | 3 | no push notification, no event type 'update' |
| pve8to9 upgrade checklist tool | PVE | partial | 3 | no pre-upgrade checklist for horcrux/Gentoo world updates beyond BE snapshot (ZFS root only; 424 on this ext4 node) |
| View terminal output of a past APT transaction and changelogs of past package changes | PVE | partial | 2 | autoupdate run logs not in UI |
| Firmware tab: view/ update CPU microcode packages, fwupd | PVE | partial | 2 | no firmware/fwupd view; microcode only as an ordinary package |
| APT history view (9.3) | PVE | missing | 2 | no history of past package operations except task log entries of installs started from the UI |
| Reboot-required indicator | PVE | works | 2 | only shown on package/BE pages, no global indicator |
| Support tab with subscription, ticket info | PVE | not-applicable | 2 |  |

### vm-disk

| function | in | Horcrux | w | note |
|---|---|---|---|---|
| Disk bus types IDE/SATA/SCSI/VirtIO block add/remove | PVE | works | 5 | add/remove only while VM stopped (409 "Stop the VM before adding a disk"); no hot-plug |
| Import external disk image (qm disk import / importdisk) with target format | PVE | partial | 5 | only replaces the first disk (no new disk, no target storage/format choice); formats converted to qcow2 only |
| Move disk to another storage (online, delete source, bandwidth limit) | PVE | missing | 5 | no move disk between storages (online or offline), no delete-source/bwlimit |
| Resize (grow) disk online or offline | PVE | works | 5 | grow only; guest filesystem not grown (agent not used) |
| Per-disk backup (include/exclude) flag | PVE | missing | 4 | cannot exclude a disk from backup |
| Disk cache mode (none, writethrough, writeback, directsync, unsafe) | PVE | works | 4 |  |
| Detach disk to unused and delete unused disk | PVE | partial | 4 | no unused-disk list/re-attach; stopped VM only; BUG: snapshot rollback/delete then 500 (see summary) |
| Discard/TRIM passthrough on disks | PVE | works | 4 |  |
| IO thread per disk | PVE | works | 4 |  |
| SCSI controller types (virtio-scsi-pci, virtio-scsi-single, lsi, megasas, pvscsi) | PVE | partial | 4 | only virtio-scsi (single per disk); no lsi/megasas/pvscsi/virtio-scsi-pci shared choice |
| Async IO mode (io_uring, native, threads) | PVE | missing | 3 | no io_uring/native/threads selector |
| Create disk via import-from on VM create/edit (import wizard source volumes) | PVE | partial | 3 | source is a file in the images dir or URL, not an arbitrary storage volume; not for added disks |
| Reassign disk to another VM | PVE | missing | 3 | cannot move a disk to another VM |
| SSD emulation flag | PVE | works | 3 | refused on virtio bus (by design) |
| Disk IO throttling bandwidth and IOPS limits (rd/wr, bursts) | PVE | partial | 3 | read/write bps+iops only: no total (mbps/iops), no burst (_max) values or burst length |
| Per-disk skip replication flag | PVE | missing | 2 | cannot skip a disk in replication |
| Rescan storages for orphan disks (qm disk rescan) | PVE | missing | 2 | no rescan route; /api/volumes lists volumes but no VM-config repair of orphans |
| Disk async bandwidth burst duration settings | PVE | missing | 1 | DiskThrottle has only bps_rd/bps_wr/iops_rd/iops_wr |
| Disk read-only, serial, wwn, rotation rate, product/vendor options | PVE | missing | 1 | VmDisk has no readonly/serial/wwn/rotation-rate/vendor/product fields (ssd only sets rotation_rate=1) |

### vm-hw

| function | in | Horcrux | w | note |
|---|---|---|---|---|
| BIOS OVMF (UEFI) with EFI disk (efidisk0) | PVE | works | 5 |  |
| BIOS SeaBIOS | PVE | works | 5 |  |
| CD/DVD drive add/eject/change ISO or physical drive | PVE | works | 5 | physical host drive passthrough not offered; only files in ISO library |
| CPU sockets, cores, total vCPUs | PVE | works | 5 | cores per socket derived (no explicit threads) |
| CPU type selection (host, x86-64-v2-AES, named models, custom models via cpu-models.conf) | PVE | partial | 5 | custom CPU models (cpu-models.conf) not available; no UI for named custom definitions |
| Create VM booting from ISO image on storage | PVE | works | 5 |  |
| VM create wizard (General/OS/System/Disks/CPU/Memory/Network/Confirm tabs) | PVE | works | 5 |  |
| Fixed memory size | PVE | works | 5 | memory change needs VM stopped |
| CPU limit (cpulimit) and CPU units (shares weight) | PVE | missing | 4 | no CPU limit (cgroup quota) and no CPU weight/units for VMs |
| Display adapter types (std, qxl, virtio, virtio-gl, vmware, serialN, none) and memory | PVE | partial | 4 | no vmware, virtio-gl (3D), multi-head qxl2-4, serialN-as-display |
| Machine type i440fx or q35 with versioned machine (e.g. pc-q35-9.2) | PVE | partial | 4 | no versioned machine (pc-q35-9.2); importer: "pinned machine version is not kept" |
| Memory ballooning min/max and balloon device and shares | PVE | partial | 4 | no min/max memory pair with automatic ballooning, no shares weight, no auto-balance |
| vTPM state disk (tpmstate0, v1.2/v2.0) | PVE | partial | 4 | TPM 1.2 not supported (importer: cannot be carried); state is a swtpm dir next to the VM, not a selectable storage volume |
| Windows 2022/11 best practices (virtio, TPM, UEFI) | PVE | partial | 3 | no general Windows 2022/11 best-practice page in the docs or UI hints in the create form |
| CPU affinity that is applied to the guest threads | PVE | broken | 3 | vCPU threads not pinned separately from emulator |
| CPU affinity pinning (affinity list) | PVE | broken | 3 | vCPU thread affinity ineffective (emulator pass appears to overwrite it); also Proxmox-style affinity of whole process only via emulator list |
| CPU flags toggles (aes, pcid, spec-ctrl, md-clear, etc.) | PVE | works | 3 | UI has no flag toggles (API only) |
| EFI disk pre-enrolled secure boot keys and enroll-efi-keys | PVE | partial | 3 | no per-VM choice of pre-enroll-keys vs empty vars (always the pre-enrolled template) and no custom key enrollment/MOK UI; booting a signed OS under it... |
| NUMA enable and numaN topology/host-node binding | PVE | partial | 3 | no numaN custom topology, no host-node binding / memory policy per node |
| Guest OS type selection (Linux/Windows/Solaris/other) which sets defaults | PVE | missing | 3 | no Linux/Windows/Solaris/other selector that sets defaults (machine, tablet, clock, virtio hints) |
| Serial port (socket/device passthrough) serialN | PVE | works | 3 | max 4; host device path supported |
| CPU hotplug with vcpus and maxcpus | PVE | works | 3 | add only (no vCPU unplug); needs max_cpus set before start |
| virtiofs directory share (virtiofsN) with directory mapping | PVE | broken | 3 | feature unusable on the stock ISO; no directory mapping object |
| AMD SEV/SEV-ES/SNP confidential computing | PVE | missing | 2 | no sev/snp option; importer lists amd-sev as no equivalent |
| Audio device (ich9-intel-hda, intel-hda, AC97) with spice/none backend | PVE | works | 2 | backend fixed to spice |
| Custom CPU models (cpu-models.conf) with flags/hv-vendor-id/phys-bits | PVE | missing | 2 | no user-defined CPU model with own flag list / hv-vendor-id / phys-bits per model |
| Hugepages (2/1024/any) and keephugepages | PVE | works | 2 | no keephugepages; no "any" size |
| KSM per-VM allow-ksm toggle | PVE | missing | 2 | no allow-ksm option (mem-merge) |
| Memory hotplug (numa + hotplug=memory) | PVE | works | 2 | steps of 128 MB only (64 refused); add only |
| VirtIO RNG device (source, max_bytes, period) | PVE | missing | 2 | argv of every probe has no virtio-rng device; no rng field in VmHardware/VmAdvanced |
| vIOMMU for q35 (intel/virtio) | PVE | missing | 2 | no intel/virtio vIOMMU option |
| VM Generation ID | PVE | works | 2 |  |
| Watchdog device (i6300esb, ib700) and action | PVE | missing | 2 | no watchdog device option (only host watchdog/HA-fence code); importer lists "watchdog" as no equivalent |
| Intel TDX confidential computing option | PVE | missing | 1 | no tdx option anywhere |
| Inter-VM shared memory device (ivshmem) | PVE | works | 1 |  |
| Parallel port passthrough | PVE | missing | 1 | no parallel port option anywhere in VmAdvanced |

### vm-lifecycle

| function | in | Horcrux | w | note |
|---|---|---|---|---|
| HA resource request state (started/stopped/ignored/disabled) and rules | PVE | partial | 5 | only state Started proven; no stopped/ignored/disabled request states or HA rules proven |
| VM-level Backup tab (backup now, list backups, restore, notes, protect) | PVE | works | 5 |  |
| Destroy VM (purge from jobs/HA, destroy unreferenced disks) | PVE | partial | 5 | no 'purge from jobs/HA' on destroy: stale HA resource would try to start a nonexistent VM and the backup job keeps a dead target; disk-file removal it... |
| Add VM to HA (state, max_restart, max_relocate, group/rule) | PVE | partial | 5 | no max_restart/max_relocate fields (body needs vm_id, group, priority, state); single-node loop effect not seen |
| Reboot applying pending changes | PVE | works | 5 | implemented as stop+start (not an in-guest reboot, pending config applies since restart) |
| Restore VM from vzdump/PBS backup (in-place, live restore, unique, bandwidth) | PVE | partial | 5 |  |
| Clean shutdown via ACPI/agent with timeout and forceStop | PVE | works | 5 |  |
| Start VM (incl. timeout, forcecpu, machine override) | PVE | partial | 5 | no start timeout/forcecpu/machine override parameters; blank error text when the image is locked |
| Hard stop (overrule shutdown) | PVE | works | 5 |  |
| Bulk start/stop/shutdown/suspend/migrate at node level | PVE | partial | 4 | no user-selected bulk start/stop/shutdown/suspend over arbitrary guests |
| Hard reset | PVE | works | 4 |  |
| VM summary status and RRD charts (cpu, mem, net, disk, pressure) | PVE | partial | 4 | fixed last hour, no timeframe select (day/week/month/year), no pressure (PSI) graphs, no RRD download |
| Cluster-wide bulk guest actions: start/resume, shutdown, suspend, migrate across all nodes (not only per-node) | PVE | partial | 3 | no cluster-wide multi-guest start/shutdown/suspend with filters |
| qm list/config/set/pending CLI parity | PVE | partial | 3 | no qm-style config dump (GET config), no pending; CLI binary not in PATH on the node (command not found for horcrux-cli over ssh) |
| Hibernate (suspend to disk) with state storage | PVE | partial | 3 | guest S4 hibernate needs Horcrux guest tools in the guest; save-state is host-side memory save |
| Pause and resume VM | PVE | works | 3 |  |
| Send key combination (Ctrl-Alt-Del) to VM | PVE | partial | 3 | only Ctrl-Alt-Del via the console toolbar; no API key sender |
| VM task history and syslog per guest | PVE | partial | 3 | no per-guest task view/filter and no guest syslog |
| Check whether a guest supports snapshot/clone/copy given its storage (feature check) | PVE | missing | 2 | no /feature route; clone/snapshot refusals come as errors only (e.g. 409 base image of linked clone) |
| Show generated QEMU command line (qm showcmd) | PVE | missing | 2 | no route (404); the argv is only visible on the host |
| qm cleanup of tap devices and vGPUs after crash | PVE | missing | 1 | no qm cleanup route; stale tap/vgpu cleanup is automatic on start/stop (not exposed) |

### vm-migration

| function | in | Horcrux | w | note |
|---|---|---|---|---|
| Offline migration | PVE | works | 5 |  |
| Live (online) migration between cluster nodes | PVE | works | 5 |  |
| Live migration with local disks (with-local-disks) | PVE | works | 4 |  |
| Target storage mapping per disk on migration | PVE | partial | 4 | no target storage mapping per disk (disks land in the target's default VM dir) |
| Per-guest storage replication jobs (schedule, rate) | PVE | partial | 4 | ZFS-only (VM disks must sit on a storage pool that is a ZFS dataset: otherwise 'disks of VM not on a ZFS dataset'); schedule only hourly/daily/weekly/... |
| Migration bandwidth limit | PVE | partial | 3 | accepted; enforcement of the rate not measured |
| Dedicated migration network / secure vs insecure type | PVE | partial | 3 | no dedicated migration network/CIDR and no secure(ssh tunnel)/insecure choice |
| Migration precondition check (allowed nodes, local resources) | PVE | partial | 3 | CPU-group check only on the targets list; other checks (bridges, ISO, local resources) happen as failures at job time rather than a precondition repor... |
| Remote cluster migration (qm remote-migrate with API token, fingerprint, bridge/storage mapping) | PVE | missing | 3 | no cross-cluster migration, no remote with API token/fingerprint |
| Node-specific QEMU migration capabilities (e.g. supported features for live migration, CPU compat) | PVE | partial | 2 | only cpu-vendor/level group compatibility, no qemu capability list |

### vm-net

| function | in | Horcrux | w | note |
|---|---|---|---|---|
| VM-level firewall rules, aliases, IPsets, options, log, macros | PVE | partial | 5 | no per-VM aliases/IPsets/options (policy, ndp, dhcp, macfilter)/log view/macros (probe routes 404) |
| Attach NIC to bridge or SDN vnet | PVE | works | 5 |  |
| Network device add/edit/remove (multiple netN) | PVE | works | 5 | no hot-plug/unplug of NICs |
| NIC model (virtio, e1000, e1000e, rtl8139, vmxnet3, etc.) | PVE | works | 5 |  |
| NIC VLAN tag and trunks | PVE | partial | 5 | access-port tag only: no trunks list |
| Per-NIC firewall enable | PVE | partial | 4 | no per-NIC firewall enable flag (all taps of the VM are covered) |
| NIC MAC address set/regenerate | PVE | works | 4 |  |
| NIC disconnect (link_down) | PVE | missing | 3 | no link_down field in VmNic (importer drops it) |
| NIC MTU (virtio) | PVE | partial | 3 | explicit MTU 68-1500 on bridged virtio NICs only (QEMU host_mtu, applied at cold start, never above the bridge MTU, host links never changed): no jumbo frames, no macvtap or other models, not carried by the Proxmox importer, no UI/CLI field |
| NIC multiqueue | PVE | partial | 3 | queues 2-16 on bridged virtio NICs of stopped VMs only, at most the vCPU count (multi_queue tap, QEMU queues=N,mq=on,vectors=2N+2, cold start); the guest driver picks how many to use (ethtool -L); no macvtap or other models, not carried by the Proxmox importer, no UI/CLI field |
| NIC rate limit (MB/s) | PVE | works | 3 | unit Mbit/s |

### vm-options

| function | in | Horcrux | w | note |
|---|---|---|---|---|
| Boot device order and enabled devices | PVE | works | 5 | three presets only (no per-device ordering / enabled list) |
| VM name and description (notes) | PVE | partial | 5 | no VM description/notes |
| Start at boot | PVE | works | 5 | boot pass triggered by endpoint, not by a real node reboot |
| Protection flag (prevent removal and disk destruction) | PVE | works | 4 |  |
| Start/shutdown order, startup delay, shutdown timeout | PVE | partial | 4 | no per-guest shutdown order/timeout (node-wide stop budget; shutdown_timeout_secs is node level); no "up" wait-for-agent semantics (depends_on/health_... |
| Tags with colors and tag-based view | PVE | partial | 4 | no tag colours, no tag-based view/filter in the VM list/tree |
| Hookscript (pre-start/post-start/pre-stop/post-stop) | PVE | works | 3 | script must live in a pool dir |
| Hotplug (disk, network, usb, memory, cpu) enable list | PVE | missing | 3 | no hotplug option list: importer says "Horcrux decides hot-plug per device"; hot-add works only for cpu/memory/usb/cdrom/disk-grow, not disks or NICs |
| Show and clear VM locks (qm unlock) | PVE | works | 3 | manual lock only; no automatic task locks (backup/snapshot) shown, no qm-unlock of those |
| Pending configuration changes view and revert | PVE | missing | 3 | config edits apply immediately (stopped) or are refused (running): no pending-changes view/revert, no /api/vms/:id/pending (404) |
| Raw QEMU args option and arch (aarch64) selection | PVE | partial | 2 | no raw args option; aarch64 guest start 500 "No such file or directory" on x86 node with qemu-system-aarch64 + edk2 ArmVirtQemu present |
| VNC keyboard layout | PVE | works | 2 |  |
| KVM hardware virtualization toggle | PVE | missing | 2 | cannot force TCG/disable KVM per VM |
| Per-VM migrate_speed and migrate_downtime | PVE | missing | 2 | no per-VM migrate_speed/downtime (importer lists as no equivalent); migration API takes type live/offline only |
| Use local time for RTC, start date, tdf (time drift fix) | PVE | missing | 2 | no localtime/start-date/tdf option; importer: "Horcrux keeps the guest clock in UTC"; hyperv option sets hv-* flags and lost_tick_policy=discard only |
| SMBIOS type1 settings (uuid, manufacturer, product, serial, family, base64) | PVE | works | 2 | no sku/base64 flag; only type 1 |
| SPICE enhancements (foldersharing, videostreaming) | PVE | missing | 2 | no foldersharing/videostreaming option; .vv has fixed keys |
| Tablet pointer device toggle | PVE | works | 2 |  |
| VM state storage for snapshots | PVE | missing | 2 | RAM snapshot state lives inside the qcow2 (vm_state_bytes in snapshot JSON); save-state dir selectable per guest only for hibernate/save-state, not fo... |
| dbus-vmstate helper to save/restore host service state (e.g. conntrackd) across live migration | PVE | missing | 1 | no dbus-vmstate helper (QEMU run with -display dbus for console only) |
| ACPI support toggle | PVE | missing | 1 | no acpi toggle (importer: no equivalent) |
| Freeze CPU at startup | PVE | missing | 1 | no freeze/-S start option |

### vm-snapshot

| function | in | Horcrux | w | note |
|---|---|---|---|---|
| Create snapshot with name/description | PVE | works | 5 |  |
| Rollback to snapshot | PVE | partial | 5 | rollback/delete fail 500 when VM disk list changed after snapshot; no disk-list reconcile |
| Delete snapshot (force) | PVE | partial | 4 | no force-delete of a half-broken snapshot |
| Snapshot including RAM state (vmstate) | PVE | works | 3 |  |
| Snapshot tree view / list / edit description | PVE | partial | 3 | no edit-description route (PUT 405) and no "current" (NOW) node in tree |
