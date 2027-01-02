# Horcrux User Manual

Complete guide for using Horcrux virtualization platform.

## Quick Start

### Accessing Horcrux

1. Web UI: `https://your-server`
2. Mobile UI: `https://your-server/mobile`
3. CLI: `horcrux-cli`
4. API: `https://your-server/api`

### First Login

Default credentials (change immediately!):
- Username: `admin`
- Password: `horcrux`

---

## Creating Your First VM

### Via Web UI

1. Navigate to **Virtual Machines** → **Create**
2. Fill in details:
   - Name: `my-first-vm`
   - CPU: `4 cores`
   - Memory: `8192 MB`
   - Disk: `50 GB`
   - Architecture: `x86_64`
3. Click **Create**
4. Click **Start** to boot the VM

### Via CLI

```bash
horcrux-cli vm create my-first-vm \
  --cpu 4 \
  --memory 8192 \
  --disk 50 \
  --architecture x86_64

horcrux-cli vm start my-first-vm
```

### Via API

```bash
curl -X POST https://localhost/api/vms \
  -H "Authorization: Bearer <token>" \
  -H "Content-Type: application/json" \
  -d '{
    "id": "vm-100",
    "name": "my-first-vm",
    "cpu_cores": 4,
    "memory_mb": 8192,
    "disks": [{"size_gb": 50}],
    "architecture": "x86_64"
  }'
```

---

## VM Management

### Starting and Stopping VMs

```bash
# Start VM
horcrux-cli vm start vm-100

# Stop VM (graceful shutdown)
horcrux-cli vm stop vm-100

# Force stop
horcrux-cli vm stop vm-100 --force

# Restart VM
horcrux-cli vm restart vm-100
```

### Viewing VM Status

```bash
# List all VMs
horcrux-cli vm list

# Get VM details
horcrux-cli vm show vm-100

# Watch VM stats
horcrux-cli vm stats vm-100 --watch
```

### Console Access

```bash
# VNC console
horcrux-cli console vm-100

# Serial console
horcrux-cli console vm-100 --serial
```

### VM Migration

```bash
# Migrate to another node
horcrux-cli vm migrate vm-100 \
  --target-node node2

# Live migration
horcrux-cli vm migrate vm-100 \
  --target-node node2 \
  --live
```

---

## Storage Management

### Creating Storage Pools

#### ZFS
```bash
horcrux-cli storage create zfs-pool \
  --type zfs \
  --pool tank/vms
```

#### Ceph
```bash
horcrux-cli storage create ceph-pool \
  --type ceph \
  --monitors 192.168.1.10:6789 \
  --pool rbd
```

#### LVM
```bash
horcrux-cli storage create lvm-pool \
  --type lvm \
  --vg vg_vms
```

#### iSCSI
```bash
horcrux-cli storage create iscsi-pool \
  --type iscsi \
  --portal 192.168.1.100:3260 \
  --iqn iqn.2025-01.com.example:storage
```

### Managing Volumes

```bash
# Create volume
horcrux-cli storage volume create zfs-pool/vm-100-disk0 \
  --size 100

# Resize volume
horcrux-cli storage volume resize zfs-pool/vm-100-disk0 \
  --size 200

# Snapshot volume
horcrux-cli storage snapshot create zfs-pool/vm-100-disk0 \
  --name backup-2025-01

# Restore snapshot
horcrux-cli storage snapshot restore zfs-pool/vm-100-disk0@backup-2025-01
```

---

## Networking

### Creating Network Zones

```bash
# Simple VLAN zone
horcrux-cli sdn zone create zone1 \
  --type simple \
  --nodes node1,node2

# VXLAN zone
horcrux-cli sdn zone create zone2 \
  --type vxlan \
  --nodes node1,node2,node3
```

### Creating Virtual Networks

```bash
# Create VNet with VLAN
horcrux-cli sdn vnet create vnet100 \
  --zone zone1 \
  --tag 100 \
  --cidr 10.0.1.0/24 \
  --gateway 10.0.1.1

# Create VNet with VXLAN
horcrux-cli sdn vnet create vnet200 \
  --zone zone2 \
  --tag 10000 \
  --type vxlan \
  --cidr 10.0.2.0/24
```

### IP Address Management

```bash
# Allocate IP for VM
horcrux-cli sdn ip allocate vnet100 \
  --vm vm-100

# Release IP
horcrux-cli sdn ip release 10.0.1.10

# List allocations
horcrux-cli sdn ip list vnet100
```

---

## Backup and Restore

### Creating Backups

```bash
# Manual backup
horcrux-cli backup create vm-100 \
  --mode snapshot \
  --compression zstd \
  --notes "Before upgrade"
```

To keep a copy outside this machine, add an offsite target and copy to it
(see [Offsite copies](#offsite-copies-s3-compatible-storage)).

### Scheduled Backups

```bash
# Create backup job (add --copy-to <target> for an offsite copy)
horcrux backup schedule --name daily-backup \
  --schedule "0 2 * * *" \
  --vms vm-100,vm-101 \
  --mode snapshot \
  --keep-daily 7 --keep-weekly 4 --keep-monthly 3
```

### Restoring Backups

```bash
# List backups
horcrux-cli backup list

# Restore to original VM
horcrux-cli backup restore backup-2025-01-01-vm-100

# Restore to new VM
horcrux-cli backup restore backup-2025-01-01-vm-100 \
  --target vm-101
```

### Offsite copies (S3-compatible storage)

A backup job can copy every backup to an S3-compatible bucket (AWS S3, Backblaze B2,
MinIO, Wasabi ...) after the local backup is done. Web: **Backups > Offsite**.

```bash
# 1. Add the target. The secret key is read from the environment (it stays out of the
#    process list) and is stored encrypted; it is never shown again.
export HORCRUX_TARGET_SECRET=...
horcrux backup target add b2-eu --bucket my-backups --prefix node1 \
  --endpoint https://s3.eu-central-003.backblazeb2.com --access-key <key id> \
  --bandwidth-kib-s 20000

# 2. Test it: connect, write, read back, delete a probe object
horcrux backup target test b2-eu

# 3. Copy after every backup of a job, or copy one backup now
horcrux backup schedule --name nightly --schedule daily --vms vm-100 --copy-to b2-eu
horcrux backup copy bk-20270101-1234 --to b2-eu
horcrux backup target copies            # queued / running / done / failed
```

How it behaves:

- The copy runs in the background after the local backup is finished and recorded. It never
  delays the local backup, and a failed copy never fails it or touches the local archive.
  Failed copies are retried with a growing pause (5 tries); see `backup target copies`.
- Large archives go up in 16 MiB parts. After a break (network, restart of Horcrux) the copy
  continues with the parts the target already holds.
- `--bandwidth-kib-s` limits the upload speed (0 = unlimited).
- The archive is uploaded first and `meta.json` last. An archive without it is a half copy and
  is never listed as a backup.
- Archives (none, lzo, gzip, zstd) go up as one file. Space-saving (dedup) backups copy only the chunks the
  target does not hold yet (the first copy sends everything, the next one only what changed), then the small
  index, then `meta.json`: a crash in between leaves reusable chunks but nothing that looks like a backup.
  `backup target copies` shows how many chunks a copy had to send.
- A second Horcrux node as an offsite copy: see *A second Horcrux node (pull mode)* below.
  (Pushing to another node is not built: pull mode is the safer one, see below.)

**Verify of the copies.** The nightly verify (see *Scheduled verify*) covers every offsite target once per night,
in the same window, and it can be run by hand: `horcrux backup target verify b2-eu` (web: *Verify copies*;
`POST /api/backup-targets/:id/verify`).

- *Cheap check* of every backup at the target: `meta.json` opens (with the wrong key it does not), the archive
  object is there with exactly the size it must have, and for a space-saving backup the index opens and every chunk
  it names is at the target.
- *Sampled download with hash*: about `--verify-sample-mb` MiB (default 256; 0 = cheap check only) are read back,
  decrypted when the target is encrypted, and hashed. Space-saving backups: random chunks are checked against their
  hash. An archive that fits in the sample is downloaded completely and compared with its stored sha256; a bigger
  one gets random parts read back (encrypted target: every part is authenticated; plain target: there is no hash per
  part, so the read only proves the bytes are there). The backups sampled longest ago come first, so over time every
  backup is covered.
- A problem raises **one alarm per copy** through the same alert path as a bad local backup ("The copy of backup X
  at offsite target T is damaged or incomplete: …"); it is not repeated. A damaged chunk is removed at the target and
  the copy is queued again (as long as the local backup still exists), so the next copy sends it; the next check finds
  the copy good and closes the alarm with a message. A target that cannot be read at all (connection, credentials,
  wrong key) shows as a problem on the page and in `backup target list`, without an alarm.
- The Offsite page and `backup target list` show the result of the last verify per target.

**Retention per target.** `--keep-last N` keeps the newest N backups at the target,
`--keep-days D` keeps those younger than D days (a backup is kept if either rule keeps it; both
0 = keep everything, the default; the newest backup is always kept). Retention runs after every
successful copy, or on demand: `horcrux backup target prune b2-eu` (web: *Apply retention*;
`POST /api/backup-targets/:id/prune`). It removes `meta.json` first, then the rest of the
backup, then the dedup chunks no remaining backup uses (only chunks older than a day, and only
when every backup at the target could be read). It does not depend on this node's local
retention, and a failed retention run never fails a copy.

**Does this target protect the copies from a hacked node?** Press *Test* (or run
`horcrux backup target test`): the probe object is deleted and the bucket's object lock is read,
and the page and CLI say in plain words which case applies:

| Result | Meaning |
| --- | --- |
| **protected** (`object-lock`) | The bucket has object lock with a retention (default retention, or `--lock-days N` makes every object Horcrux writes retained N days in governance mode) and deleting is refused. Even this node's key cannot remove or change a copy until the retention ends. |
| **partly** (`delete-refused`) | This node's key cannot delete, but it can overwrite: a hacked node could replace a copy with garbage. Turn on object lock (or bucket versioning) for full protection. |
| **NOT protected** (`none`) | This node's key can delete and overwrite the copies. Whoever controls this node can destroy them. |

Until the first test the page says "not tested". With object lock the retention rules above
cannot shorten the lock: a delete the target refuses is counted as *refused* (the protection
working), not as a failure. `--lock-days` needs a bucket created with object lock; without it the
target refuses the upload and the test says so.

**Encryption before upload (client-side).** Add the target with `--encrypt` (web: *Encrypt
everything on this node before it is uploaded*). Horcrux makes a 256-bit key and shows the
**recovery key** (`HXRK-…`) once: on the web page, in the CLI output and in the answer to
`POST /api/backup-targets`. It is never shown again. Write it down and keep it away from this node.

- Everything that goes up is sealed on this node with AES-256-GCM first: the archive (part by
  part), the dedup chunks and index, and `meta.json`. The storage provider, or anyone with the
  access key, sees random bytes and object sizes, not the guest, the file names or the content.
  An object moved or changed at the target no longer opens.
- Space-saving backups still send only missing chunks: a chunk is named by a keyed hash of its
  content, so equal chunks still match, but the name says nothing that can be checked against a
  known file.
- **Without the key nobody can read the copies: not you, not the provider, not Horcrux support.**
  Losing both this node and the recovery key means losing the offsite copies.
- This node keeps a copy of the key, encrypted like the target's secret key, because scheduled
  copies must run without you. So a hacked node can read the key; see the next paragraphs. The
  recovery key you wrote down is the copy that survives the node.
- A target's encryption is decided when it is created and never changes (plain and encrypted
  copies are not mixed). To encrypt, add a new target.

```bash
export HORCRUX_TARGET_SECRET=...
horcrux backup target add b2-eu --bucket my-backups --access-key <key id> --encrypt
#   ... prints RECOVERY KEY: HXRK-xxxxxxxx-xxxxxxxx-...-cccc   (once)
# On a new node, knowing only the target and the key:
export HORCRUX_RECOVERY_KEY=HXRK-...
horcrux backup target add b2-eu --bucket my-backups --access-key <key id>
horcrux backup target backups b2-eu
horcrux backup target restore b2-eu bk-20270101-1234 --target vm-100
```

A wrong recovery key is refused at once (a mistyped digit is caught by its checksum; a
well-formed key that is not the right one is reported when the target is read).

**A second Horcrux node as an offsite copy (pull mode).** Node B (the node that keeps the copies) connects
to node A (the node that is backed up) over the node-to-node channel and reads A's backups; A holds **no credential
for B** and cannot push, change or delete anything on B, so a hacked A cannot reach B's copies. That is why pull is
the mode to use. The token B sends is a short-lived `cluster-backup-pull` service token valid only for
`GET /api/backup-peer/…` on A (it cannot read a VM, a setting or anything else, and it cannot write). The two
nodes must share the cluster secret (same cluster, or the same `JWT_SECRET`), like any node-to-node call.

```bash
# on node B (the one that keeps the copies)
horcrux backup pull add node-a --address https://10.0.0.5:8006 --every-minutes 60 --keep-last 14
horcrux backup pull run node-a        # now, instead of waiting for the schedule
horcrux backup pull list              # last pull, result
```

Web: **Backups > Offsite > A second Horcrux node as offsite copy (pull mode)** on node B.

- B lists A's backups, downloads the ones it does not have (archives in windows, continued after a break and
  checked against A's sha256; space-saving backups: the index, then only the chunks B lacks) and records them in its
  own catalog as `pull-<source>-<id>` on storage `pull:<source>`. A failed or damaged download leaves nothing in the
  catalog and changes nothing on A; the next round retries.
- The pulled backups are **ordinary backups on B**: the nightly verify covers them, and B restores them with the
  normal restore (`horcrux backup restore pull-node-a-<id> --target …`, web *Backups*) even when A is gone.
  B does not pass pulled backups on to a third node.
- `--keep-last N` keeps the newest N pulled backups of that source on B (0 = all); removing a source leaves what
  it pulled.
- The copies are as A wrote them (not encrypted by Horcrux: use a node B you trust, and the transport is the
  node-to-node TLS channel). For encrypted copies at a storage provider use an S3 target with `--encrypt`.

**Restore from a target, also on a new node.** A node that has never seen the backup needs only
the target settings:

```bash
horcrux backup target add b2-eu --bucket my-backups --prefix node1 --endpoint ... --access-key ...
horcrux backup target backups b2-eu                 # complete backups stored there
horcrux backup target restore b2-eu bk-20270101-1234 --target vm-100
```

The archive is downloaded (a broken download continues where it stopped), checked against the
checksum stored with it, restored, and the download removed. A copy that fails the checksum is
refused.

**Does the target protect the copies from a hacked node? Not by itself.** This node holds the
target's access key, and whoever controls the node can use it. Horcrux deletes at a target only
through the retention rule you set. Give the key the right to write and read but not to delete,
or turn on object lock in the bucket, then press Test: the Offsite page shows the result.

---

## Templates

### Creating Templates

```bash
# Convert VM to template
horcrux-cli template create vm-100 \
  --name "Ubuntu 22.04 Server"

# Create template from ISO
horcrux-cli template create-from-iso \
  --iso /var/lib/iso/ubuntu-22.04.iso \
  --name "Ubuntu 22.04"
```

### Using Templates

```bash
# Full clone
horcrux-cli template clone tmpl-100 \
  --name new-vm \
  --type full

# Linked clone (faster, uses less space)
horcrux-cli template clone tmpl-100 \
  --name new-vm \
  --type linked
```

### Cloud-Init Integration

```bash
# Create VM from template with cloud-init
horcrux-cli template clone tmpl-100 \
  --name web-server \
  --cloud-init \
  --user admin \
  --ssh-key ~/.ssh/id_rsa.pub \
  --ip 10.0.1.100/24 \
  --gateway 10.0.1.1
```

---

## Clustering

### Viewing Cluster Status

```bash
# Cluster overview
horcrux-cli cluster status

# Node list
horcrux-cli cluster nodes

# Quorum status
horcrux-cli cluster quorum
```

### High Availability

```bash
# Enable HA for VM
horcrux-cli ha enable vm-100 \
  --priority 100

# Set affinity rules
horcrux-cli ha affinity vm-100 \
  --nodes node1,node2 \
  --policy required

# Anti-affinity (keep VMs apart)
horcrux-cli ha anti-affinity vm-100,vm-101
```

**Node labels:** give a node labels (`PUT /api/cluster/nodes/<name>/caps`, e.g. `["nvme","lab"]`) and
require them per guest under Cluster > Maintenance > Placement rules ("Required node labels", or
`required_labels` in `PUT /api/vms/<id>/placement`). Drain and rebalance only move the guest to nodes
carrying every label; a node with no labels configured never matches, and the plan shows
"node lacks required label 'x'" for each refused node.
HA recovery and the load balancer honour the same labels: a failed guest is only restarted on a node
carrying every label (and is left in the error state, with the event logged, when none does).

### Mixed-Architecture Clustering

```bash
# View architecture distribution
horcrux-cli cluster architecture

# Find best node for VM
horcrux-cli cluster find-node \
  --vm-arch riscv64 \
  --prefer-native

# Create RISC-V VM
horcrux-cli vm create riscv-vm \
  --architecture riscv64 \
  --cpu 4 \
  --memory 8192
```

---

## Monitoring

### Real-Time Monitoring

```bash
# Node stats
horcrux-cli monitoring node

# VM stats
horcrux-cli monitoring vm vm-100

# Storage stats
horcrux-cli monitoring storage zfs-pool

# Watch metrics (auto-refresh)
horcrux-cli monitoring watch
```

### Alert Rules

```bash
# Create alert
horcrux-cli alerts create high-cpu \
  --metric cpu_usage \
  --threshold 80 \
  --severity warning \
  --target "vm-*"

# List active alerts
horcrux-cli alerts list --active

# Acknowledge alert
horcrux-cli alerts ack high-cpu vm-100
```

### OpenTelemetry Export

```bash
# Configure OTLP export
horcrux-cli observability enable \
  --endpoint http://otlp-collector:4318 \
  --interval 60

# Export metrics now
horcrux-cli observability export
```

---

## Security

### Two-Factor Authentication

```bash
# Enable 2FA
horcrux-cli auth 2fa enable <username>

# Disable 2FA
horcrux-cli auth 2fa disable <username>

# Regenerate backup codes
horcrux-cli auth 2fa regen-codes <username>
```

### Firewall Management

```bash
# Create firewall rule
horcrux-cli firewall rule create \
  --action accept \
  --protocol tcp \
  --port 80 \
  --direction in

# Create security group
horcrux-cli firewall group create web-server \
  --rules "tcp/80/in,tcp/443/in"

# Apply security group to VM
horcrux-cli firewall apply vm-100 \
  --group web-server
```

### User Management

```bash
# Create user
horcrux-cli user create bob \
  --realm pam \
  --role PVEVMUser

# Assign permissions
horcrux-cli user grant bob \
  --path /vms/vm-100 \
  --role PVEVMUser

# List users
horcrux-cli user list
```

---

## Mobile UI

The mobile UI provides touch-optimized access for phones and tablets:

### Features
- Dashboard with cluster stats
- VM management (start/stop/console)
- Cluster node monitoring
- Quick actions
- Offline support (planned)

### Accessing
1. Open `https://your-server/mobile` in mobile browser
2. Login with your credentials
3. Add to home screen for app-like experience

---

## Troubleshooting

### VM Won't Start

```bash
# Check VM configuration
horcrux-cli vm show vm-100

# View VM logs
horcrux-cli vm logs vm-100

# Check storage
horcrux-cli storage status

# Verify node resources
horcrux-cli monitoring node
```

### Network Issues

```bash
# Test network connectivity
horcrux-cli network test vnet100

# Check SDN status
horcrux-cli sdn status

# View IP allocations
horcrux-cli sdn ip list vnet100
```

### Cluster Problems

```bash
# Check cluster status
horcrux-cli cluster status

# Verify quorum
horcrux-cli cluster quorum

# Test node connectivity
horcrux-cli cluster ping node2

# View corosync status
corosync-cfgtool -s
```

---

## Best Practices

### VM Management
- Use templates for consistent deployments
- Enable HA for critical VMs
- Regular backups with retention policies
- Monitor resource usage
- Use cloud-init for automation

### Storage
- Use ZFS/Ceph for production
- Enable compression and deduplication
- Regular snapshots
- Monitor disk I/O
- Plan for growth

### Networking
- Use VLANs for segmentation
- VXLAN for overlay networks
- SDN fabrics for spine-leaf
- Document IP allocations
- Implement firewall rules

### Security
- Enable 2FA for all users
- Use TLS for API access
- Regular security updates
- Implement least privilege
- Monitor audit logs

### Clustering
- Use redundant network connections
- Enable HA for critical services
- Mix architectures strategically
- Set affinity rules appropriately
- Monitor cluster health

---

## Advanced Topics

### Custom Scripts

```bash
# VM lifecycle hooks
/etc/horcrux/hooks/vm-start.sh
/etc/horcrux/hooks/vm-stop.sh

# Backup hooks
/etc/horcrux/hooks/backup-pre.sh
/etc/horcrux/hooks/backup-post.sh
```

### API Integration

See [API_DOCUMENTATION.md](API_DOCUMENTATION.md) for detailed API reference.

### Offsite targets

See [Offsite copies](#offsite-copies-s3-compatible-storage). (The old `backup provider add` commands never existed; the routes are `/api/backup-targets`.)

### Backups are checked by themselves

Every night between 02:00 and 05:00 (local time) Horcrux verifies the backups whose last check is oldest, at idle disk priority, never beside a
running backup or restore of the same storage. When a backup cannot be restored you get one alert ("make a new backup of X now: ...") and a closing
message when a newer backup of the guest is good. After a backup job a quick check runs; a backup that fails it turns the job red.
Retention never deletes the newest good backup of a guest.

```bash
horcrux backup verify-status                       # last run, oldest check, failed backups
horcrux backup verify-schedule                     # show the settings
horcrux backup verify-schedule --window 01:00-06:00 --budget-gb 500
horcrux backup verify-schedule --storage nas --storage-disable
horcrux backup verify-schedule --disable           # switch it off
```

The same settings are on the web page Backups > Verify.

---

## Keyboard Shortcuts (Web UI)

- `Ctrl+K`: Quick command
- `Ctrl+N`: New VM
- `Ctrl+B`: Backup
- `Ctrl+M`: Monitoring
- `/`: Search
- `?`: Help

---

## Getting Help

- Web UI: Click **Help** → **Documentation**
- CLI: `horcrux-cli help <command>`
- Community: https://community.horcrux.io
- Documentation: https://docs.horcrux.io
- GitHub Issues: https://github.com/CanuteTheGreat/horcrux/issues

---

## Appendix

### CLI Command Reference

```bash
horcrux-cli
├── vm (create, start, stop, delete, migrate)
├── storage (create, list, volumes, snapshots)
├── backup (create, restore, jobs, verify-schedule, verify-status)
├── cluster (status, nodes, join, quorum)
├── sdn (zones, vnets, subnets, ip)
├── firewall (rules, groups, apply)
├── template (create, clone, delete)
├── monitoring (node, vms, storage)
├── alerts (create, list, ack)
├── auth (login, 2fa, users)
└── observability (config, export)
```

### Architecture Support Matrix

| Architecture | QEMU | LXC | Status |
|--------------|------|-----|--------|
| x86_64 | ✅ | ✅ | Full Support |
| aarch64 | ✅ | ✅ | Full Support |
| riscv64 | ✅ | ⚠️ | Experimental |
| ppc64le | ✅ | ⚠️ | Experimental |
| s390x | ✅ | ❌ | Limited |
| mips64 | ✅ | ❌ | Limited |

---

Happy virtualizing! 🎉
