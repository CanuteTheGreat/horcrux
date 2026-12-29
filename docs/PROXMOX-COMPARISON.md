# Horcrux compared with Proxmox VE

Horcrux aims to be a Proxmox VE alternative; today it covers part of what Proxmox does. This page gives the measured picture. The numbers are filled in at build time from the audit file [proxmox-audit-2026-12-22.json](design/proxmox-audit-2026-12-22.json), so the page and the audit cannot drift apart.

## How it was measured

{audit_source} Each function was tried on the newest published Horcrux package ({audit_build}), installed in VMs, including a three-node cluster. A second tester re-checked 75 random rows: 70 held up and the 5 wrong rows were corrected. Audit date: {audit_date}.

The audit counted {total} functions: **{works} work, {partial} work in part, {broken} are broken, {missing} are missing**, {na} do not apply to Horcrux. Of the {w5} functions an administrator cannot do without (weight 5), {w5w} work. Of the {w4} that most administrators need (weight 4), {w4w} work.

"Works" means it was run on the installed system and did what the Proxmox function does. "Partial" means some of it works; the reason is in the audit notes. Real PCI/USB passthrough hardware, a SPICE client, real ESXi and a real Active Directory domain were not available, so those rows stay "partial" and untested.

<!-- AUDIT-TABLE -->

## What this means today

The December 22 counts are a snapshot. In a follow-up test against an installed server, the new `horcrux api` shell listed documented paths, showed usage and created, read, updated and deleted a test group. Discovery covers the paths in the server’s OpenAPI document. The shell uses Horcrux paths and credentials.

- A single Horcrux host does a good part of what a Proxmox host does for VMs and containers.
- **Backups** are whole-guest, deduplicated archives. Since December 2026 the CLI can also restore selected container files by glob, recover a VM disk offline to a new qcow2 file, and register, list, edit and unregister named backup directories (`horcrux datastore`). There is still no encryption, no scheduled verification or cleanup, no copy to a second site, and no separate backup server. A generic API shell exists as `horcrux api`.
- **Clustering**: joining nodes and live migration work. HA restart of a guest worked (38 s after a hard node kill) only when its disk sat at the same path on every node (shared storage); with the default per-node storage ids it failed in 3 of 3 tries. ZFS replication copies the dataset only, not the guest configuration.
- **Ceph** installs from the web page (Storage > Ceph) on a node of the published ISO, only on OpenRC nodes so far (the systemd image was not tested), from the published binary packages (Ceph 21.2.0, QEMU with RBD). Tested on three VM nodes on December 28, 2026: install, three monitors, one OSD per node, a pool, a VM whose disk is on that pool, live migration of that VM between nodes, one node powered off and back, and one OSD removed, its disk wiped and added again, ending in HEALTH_OK. Limits: no binary package exists for OpenBLAS and Boost with Python, so each node compiles them during the install (about an hour on a small VM); a node needs the storage role and a 10 Gbit link before it may hold OSDs; CephFS, object storage, erasure-coded pools and Ceph upgrades were not tested; the test ran on OpenRC nodes, the systemd image was not tested.
- **Automation**: the Terraform provider does not load yet and there are no Ansible modules; the API layout differs from Proxmox, so existing Proxmox tooling cannot talk to Horcrux.
- **Access control**: TOTP, passkeys and OpenID Connect work; LDAP has no sync, Active Directory is untested against a real domain, API keys carry the full rights of their owner, and there is no SAML.
- **Not built**: a multi-cluster manager, tape backup, and many host-administration functions (reboot or shutdown from the UI, repository management, disk wipe and initialisation).

## Where Horcrux does things Proxmox does not

Each of these was shown on the running install: built-in deduplicated backup with no separate server; saving guest memory to disk and resuming at host shutdown; export, plan and apply of the whole node as a declarative file; network changes that roll back by themselves; a management-network self-check; live migration of guests with local disks without extra flags; one-call import from Proxmox, OVA and ESXi; mandatory 2FA per realm; session list and revoke; a built-in vulnerability scanner.

## Other platforms

Horcrux has not been audited against VMware vSphere or XCP-ng, so this site makes no comparison with them. For the isolation-focused comparison see [Horcrux and Qubes OS](QUBES-COMPARISON.md).
