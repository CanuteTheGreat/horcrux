# Horcrux API Documentation

Version: 0.1.0
Base URL: `https://localhost/api`
Authentication: Bearer tokens

## Table of Contents

1. [Authentication](#authentication)
2. [Virtual Machines](#virtual-machines)
3. [Cluster Management](#cluster-management)
4. [Storage](#storage)
5. [Backup & Restore](#backup--restore)
6. [Monitoring](#monitoring)
7. [OpenTelemetry](#opentelemetry)
8. [SDN (Networking)](#sdn-networking)
9. [Firewall](#firewall)
10. [Templates](#templates)
11. [Console Access](#console-access)
12. [Alerts](#alerts)

---

## Authentication

### Login
```http
POST /auth/login
Content-Type: application/json

{
  "username": "admin",
  "password": "password"
}

Response 200:
{
  "token": "eyJ0eXAiOiJKV1QiLCJ...",
  "username": "admin",
  "expires": 1234567890
}
```

### Logout
```http
POST /auth/logout
Authorization: Bearer <token>

Response 200: OK
```

### Own preferences
Per-user key/value store for UI settings (any logged-in user, own data only).
PUT merges the top-level keys of the body into the stored object; a `null`
value deletes the key. Keys: 1-64 chars of `[a-z0-9_.-]`, values at most 4
levels deep, stored object at most 16 KiB (otherwise 422).
```http
GET /auth/me/prefs
PUT /auth/me/prefs
Authorization: Bearer <token>

{"ui_v2": true, "theme": "dark"}

Response 200:
{"prefs": {"ui_v2": true, "theme": "dark"}, "updated_at": 1234567890}
```

---

## Virtual Machines

### List VMs
```http
GET /vms
Authorization: Bearer <token>

Response 200:
[
  {
    "id": "vm-100",
    "name": "web-server",
    "status": "running",
    "cpu_cores": 4,
    "memory_mb": 8192,
    "architecture": "x86_64"
  }
]
```

### Create VM
```http
POST /vms
Authorization: Bearer <token>
Content-Type: application/json

{
  "id": "vm-101",
  "name": "database",
  "cpu_cores": 8,
  "memory_mb": 16384,
  "disks": [
    {
      "size_gb": 100,
      "storage_pool": "zfs-pool"
    }
  ],
  "architecture": "x86_64"
}

Response 201: Created
```

### Start VM
```http
POST /vms/{id}/start
Authorization: Bearer <token>

Response 200: OK
```

### Stop VM
```http
POST /vms/{id}/stop
Authorization: Bearer <token>

Response 200: OK
```

### Delete VM
```http
DELETE /vms/{id}
Authorization: Bearer <token>

Response 204: No Content
```

---

## Cluster Management

### List Nodes
```http
GET /cluster/nodes
Authorization: Bearer <token>

Response 200:
[
  {
    "id": "node1",
    "name": "pve-node1",
    "online": true,
    "architecture": "x86_64"
  }
]
```

### Add Node
```http
POST /cluster/nodes/{name}
Authorization: Bearer <token>
Content-Type: application/json

{
  "address": "192.168.1.101",
  "port": 443
}

Response 201: Created
```

### Get Cluster Architecture
```http
GET /cluster/architecture
Authorization: Bearer <token>

Response 200:
{
  "nodes_by_arch": {
    "x86_64": 3,
    "aarch64": 2,
    "riscv64": 1
  },
  "total_nodes": 6
}
```

---

## Storage

### List Storage Pools
```http
GET /storage
Authorization: Bearer <token>

Response 200:
[
  {
    "id": "zfs-pool",
    "name": "ZFS Pool",
    "storage_type": "zfs",
    "available": 500,
    "total": 1000
  }
]
```

### Create Volume
```http
POST /storage/{pool_id}/volumes
Authorization: Bearer <token>
Content-Type: application/json

{
  "name": "vm-100-disk0",
  "size_gb": 50
}

Response 201: Created
```

---

## Backup & Restore

### Create Backup
```http
POST /backups
Authorization: Bearer <token>
Content-Type: application/json

{
  "vm_id": "vm-100",
  "mode": "snapshot",
  "compression": "zstd",
  "notes": "Weekly backup"
}

Response 201:
{
  "backup_id": "backup-2025-01-01-vm-100"
}
```

### List Backups
```http
GET /backups
Authorization: Bearer <token>

Response 200:
[
  {
    "id": "backup-2025-01-01-vm-100",
    "vm_id": "vm-100",
    "size_mb": 5120,
    "created_at": 1234567890
  }
]
```

### Restore Backup
```http
POST /backups/{id}/restore
Authorization: Bearer <token>
Content-Type: application/json

{
  "target_vm_id": "vm-101"
}

Response 200: OK
```

### Checking backups by themselves

Horcrux verifies its backups every night (on by default, also after an update) and tells somebody when one cannot be restored.

```http
GET /api/backups/verify-status
Authorization: Bearer <token>

Response 200:
{ "enabled": true, "in_window_now": false, "window": "02:00-05:00",
  "last_run": {"started_at": 1798945200, "finished_at": 1798948800, "checked": 12, "failed": 0, "bytes": 90000000000},
  "backups": 40, "verified_ok": 38, "failed": 1, "never_verified": 1,
  "oldest_verified_at": 1798300000, "oldest_verified_age_seconds": 645000,
  "open_alarms": [], "storages": [ ... ] }

GET /api/backups/verify-schedule
PUT /api/backups/verify-schedule     (only the fields sent change; a storage set to null is removed)
{ "enabled": true, "window_start": "02:00", "window_end": "05:00", "byte_budget_gb": 200,
  "after_job_check": true, "repeat_alarm_days": 0,
  "storages": {"nas": {"enabled": true, "byte_budget_gb": 500}} }

### Offsite Backup Targets
S3-compatible buckets backups are copied to. The secret key is write-only: it is stored
encrypted and never returned. Privileges: `Sys.Audit` / `Sys.Modify` on `/`; restore needs
`VM.Allocate` on `/vms`.
```http
GET    /api/backup-targets                    -> [Target]
POST   /api/backup-targets                    {id?, name, endpoint?, region?, bucket, prefix?, path_style?,
                                               access_key, secret_key, bandwidth_kib_s?} -> 201 Target
PUT|DELETE /api/backup-targets/:id            (PUT: empty secret_key keeps the stored one; encryption never changes)
                                               POST with encrypt:true -> 201 Target + recovery_key (ONCE; never returned again)
                                               POST with recovery_key:"HXRK-.." adds an encrypted target on a node without the key
POST   /api/backup-targets/:id/test           -> 200 {ok, steps:[{name, ok, ms, detail}]}  (stores Target.protection:
                                               object-lock | delete-refused | none; Target.protects_against_hacked_node, protection_text)
GET|POST /api/backup-pulls                    {id?, name, address, every_minutes?, keep_last?} -> 201 PullSource   (this node pulls from `address`)
DELETE /api/backup-pulls/:id                   (backups already pulled stay)
POST   /api/backup-pulls/:id/run               -> 200 {new_backups, skipped, failed, bytes, removed}
GET    /api/backup-peer/backups                -> this node's backups  (node-to-node only: the read-only `cluster-backup-pull`
GET    /api/backup-peer/backups/:id/file       Range: bytes=a-b        service token; 403 for every user role)
GET    /api/backup-peer/backups/:id/chunks/:hash
POST   /api/backup-targets/:id/verify         -> 200 {last_ok, last_error, backups_checked, problems:[{backup_id, reason}],
                                               sampled_objects, sampled_bytes}  (also shown as Target.verify; Target.verify_sample_mb)
POST   /api/backup-targets/:id/prune          -> 200 {removed_backups, kept_backups, removed_chunks, refused, note}
                                               (Target fields keep_last, keep_days, lock_days set the retention)
GET    /api/backup-targets/:id/backups        -> complete backups stored at the target
POST   /api/backup-targets/:id/restore        {backup_id, target_id?, name?, force?, start?} -> RestoreResult
POST   /api/backups/:id/copy                  {target_id} -> 202 CopyTask (runs in the background)
GET    /api/backup-copies[?backup_id=]        -> [CopyTask] (pending|running|done|failed)
```
A backup job takes `"copy_to": [target ids]`.

The same on the command line: `horcrux backup verify-schedule` and `horcrux backup verify-status`. Prometheus: `horcrux_backup_oldest_verified_age_seconds`,
`horcrux_backup_verify_failed`, `horcrux_backup_never_verified`, `horcrux_backup_verify_last_run_timestamp_seconds`.

Offsite copies to S3-compatible storage are in the next section (Offsite Backup Targets); the nightly check does not cover those copies yet. See `docs/BACKUP-VERIFY.md`.

---

## Monitoring

### Get Node Stats
```http
GET /monitoring/node
Authorization: Bearer <token>

Response 200:
{
  "cpu_usage": 45.2,
  "memory_total": 16000000000,
  "memory_used": 8000000000,
  "uptime": 864000
}
```

### Get VM Stats
```http
GET /monitoring/vms/{id}
Authorization: Bearer <token>

Response 200:
{
  "vm_id": "vm-100",
  "cpu_usage": 25.5,
  "memory_used": 4096000000,
  "disk_read_bytes": 1000000,
  "disk_write_bytes": 500000
}
```

---

## OpenTelemetry

### Get Configuration
```http
GET /observability/config
Authorization: Bearer <token>

Response 200:
{
  "enabled": true,
  "endpoint": "http://localhost:4318",
  "protocol": "http",
  "service_name": "horcrux"
}
```

### Update Configuration
```http
POST /observability/config
Authorization: Bearer <token>
Content-Type: application/json

{
  "enabled": true,
  "endpoint": "https://otlp.example.com:4318",
  "protocol": "http",
  "export_interval_secs": 60
}

Response 200: OK
```

### Export Metrics Now
```http
POST /observability/export/metrics
Authorization: Bearer <token>

Response 200: OK
```

---

## SDN (Networking)

### Create Zone
```http
POST /sdn/zones
Authorization: Bearer <token>
Content-Type: application/json

{
  "id": "zone1",
  "name": "Production Zone",
  "zone_type": "vxlan",
  "nodes": ["node1", "node2"]
}

Response 201: Created
```

### Create VNet
```http
POST /sdn/vnets
Authorization: Bearer <token>
Content-Type: application/json

{
  "id": "vnet100",
  "zone_id": "zone1",
  "name": "Web Network",
  "tag": 100,
  "vnet_type": "vlan"
}

Response 201: Created
```

### Allocate IP
```http
POST /sdn/subnets/{subnet_id}/allocate
Authorization: Bearer <token>
Content-Type: application/json

{
  "assigned_to": "vm-100"
}

Response 200:
{
  "ip": "10.0.1.10",
  "subnet_id": "subnet1"
}
```

---

## Firewall

### Create Rule
```http
POST /firewall/rules
Authorization: Bearer <token>
Content-Type: application/json

{
  "action": "accept",
  "protocol": "tcp",
  "dest_port": 80,
  "direction": "in",
  "comment": "Allow HTTP"
}

Response 201: Created
```

### Apply Firewall Rules
```http
POST /firewall/{scope}/apply
Authorization: Bearer <token>

Response 200: OK
```

---

## Templates

### Create Template
```http
POST /templates
Authorization: Bearer <token>
Content-Type: application/json

{
  "vm_id": "vm-100",
  "name": "Ubuntu 22.04 Template"
}

Response 201:
{
  "id": "tmpl-100"
}
```

### Clone Template
```http
POST /templates/{id}/clone
Authorization: Bearer <token>
Content-Type: application/json

{
  "new_vm_id": "vm-102",
  "clone_type": "linked"
}

Response 201: Created
```

---

## Console Access

### Create VNC Console
```http
POST /console/{vm_id}/vnc
Authorization: Bearer <token>

Response 200:
{
  "ticket": "ABC123...",
  "port": 5900,
  "expires_at": 1234567890
}
```

### Get WebSocket URL
```http
GET /console/{vm_id}/websocket
Authorization: Bearer <token>

Response 200:
{
  "url": "ws://localhost:5901",
  "ticket": "ABC123..."
}
```

---

## Alerts

### Create Alert Rule
```http
POST /alerts/rules
Authorization: Bearer <token>
Content-Type: application/json

{
  "name": "High CPU Alert",
  "metric": "cpu_usage",
  "comparison": "greater_than",
  "threshold": 80.0,
  "target": "vm-*",
  "severity": "warning"
}

Response 201: Created
```

### List Active Alerts
```http
GET /alerts/active
Authorization: Bearer <token>

Response 200:
[
  {
    "rule_id": "rule-1",
    "target": "vm-100",
    "status": "firing",
    "started_at": 1234567890
  }
]
```

---

## Error Responses

All endpoints may return the following error responses:

```http
400 Bad Request
{
  "error": "Invalid configuration: ..."
}

401 Unauthorized
{
  "error": "Authentication required"
}

404 Not Found
{
  "error": "Resource not found"
}

500 Internal Server Error
{
  "error": "Internal server error"
}
```

---

## Rate Limiting

- 1000 requests per hour per API token
- 100 requests per minute for backup operations

## Websockets

Console WebSocket connections use the standard WebSocket protocol:

```javascript
const ws = new WebSocket('ws://localhost:5901?ticket=ABC123');
ws.onmessage = (event) => {
  // Handle VNC data
};
```

---

## SDK & Examples

See `/docs/examples/` for language-specific SDK examples:
- Python
- JavaScript/TypeScript
- Rust
- Go

---

For detailed type definitions and schemas, see `/docs/schemas/openapi.yaml`
