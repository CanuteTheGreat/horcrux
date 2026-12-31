# Horcrux CLI Documentation

## Overview

The `horcrux` command-line interface provides comprehensive management capabilities for the Horcrux virtualization platform. It supports VMs, containers, storage, backups, clustering, and more.

## Installation

Build and install the CLI:

```bash
cd horcrux
cargo build -p horcrux-cli --release
sudo cp target/release/horcrux /usr/local/bin/
```

## Basic Usage

```bash
horcrux [OPTIONS] <COMMAND>
```

### Global Options

- `-s, --server <SERVER>`: API server address (default: `https://localhost`)
- `-o, --output <OUTPUT>`: Output format: `table`, `json`, or `yaml` (default: `table`)
- `-h, --help`: Print help
- `-V, --version`: Print version

### Examples

```bash
# List VMs in table format
horcrux vm list

# List VMs in JSON format
horcrux -o json vm list

# Connect to remote server
horcrux -s https://192.168.1.100 vm list
```

## Command layout

`horcrux --help` groups the commands by what you want to do, most used first:

| Group | Commands |
|---|---|
| Virtual machines and containers | `vm`, `container`, `sandbox`, `import`, `guest-power` |
| Storage and backup | `storage`, `backup`, `datastore`, `nas` |
| Cluster and monitoring | `cluster`, `ha`, `monitor` |
| Users and security | `login`, `logout`, `whoami`, `user`, `audit`, `secure` |
| This machine | `host`, `inspect`, `doctor`, `version` |
| Automation | `api`, `spec`, `completions` |

`horcrux -h` is the short form; `horcrux --help` and `horcrux <command> --help` add the
long explanations and an example for every command. A command typed without its
arguments shows its help and exits 2. A mistyped command gets a "Did you mean" with the
new path. The options for the server, the certificate and the key (`-s`, `--ca-cert`,
`--insecure`, `--api-key`, `--api-key-file`) go **before** the command; they have their
own block in `--help`. `NO_COLOR` is respected and nothing depends on colour.

### Help standard for new commands

CI (lane `cli-help-standard`) refuses a command that breaks the standard, and says which line to
add. For a new command or option:

1. **Text**: the doc comment of the command is its first line in `--help`. One plain line, starts with
   a verb, no internal names, never "Manage X". Longer text goes in a second paragraph (shown by `--help` only).
   To override a text without touching the code, add `about PATH = ...` to `horcrux-cli/src/help-texts.txt`
   (PATH is the NEW path, e.g. `vm snapshot create`).
2. **Example**: every command that does something has one: `ex PATH = horcrux PATH ...` in
   `help-texts.txt` (or `after_help = "Example:\n  horcrux ..."` on the command). It must parse.
3. **Group**: a new top-level command goes into a group in `GROUPS` (`horcrux-cli/src/layout.rs`),
   or under an existing command (`MOVES`). Prefer the second.
4. **Never rename or remove a command**: move it with `MOVES` (the old name stays as a hidden alias).
   A command whose server routes are retired on purpose goes into `horcrux-cli/tests/retired-commands.txt`
   with the reason.
5. Lines are at most 80 columns (the width is set for you).

### Names that moved

Commands that only concern one area moved into it, and the ones that were easy to
mix up got clearer names. **Every old name keeps working, with the same options, output
and exit code** (hidden from `--help`), so scripts, units and packages need no change.

| Old (still works) | New (shown in help) |
|---|---|
| `horcrux snapshot` | `horcrux vm snapshot` |
| `horcrux console` | `horcrux vm console` |
| `horcrux migrate` | `horcrux vm migrate` |
| `horcrux replication` | `horcrux vm replication` |
| `horcrux clone` | `horcrux vm copy` |
| `horcrux auth login` | `horcrux login` |
| `horcrux auth logout` | `horcrux logout` |
| `horcrux auth status` | `horcrux whoami` |
| `horcrux auth register` | `horcrux user register` |
| `horcrux auth change-password` | `horcrux user change-password` |
| `horcrux role` | `horcrux secure role` |
| `horcrux policy` | `horcrux secure policy` |
| `horcrux netvm` | `horcrux secure netvm` |
| `horcrux svcvm` | `horcrux secure svcvm` |
| `horcrux measured` | `horcrux secure measured` |
| `horcrux domain` | `horcrux secure domain` |
| `horcrux power` | `horcrux guest-power` |
| `horcrux update` | `horcrux host update` |
| `horcrux updates` | `horcrux host update-policy` |
| `horcrux kernel` | `horcrux host kernel` |
| `horcrux versions` | `horcrux host versions` |
| `horcrux config` | `horcrux host config` |
| `horcrux ceph` | `horcrux storage ceph` |
| `horcrux plan` | `horcrux spec plan` |
| `horcrux apply` | `horcrux spec apply` |
| `horcrux export` | `horcrux spec export` |
| `horcrux node` | `horcrux cluster node` |

Not in the command line yet (use the web page, or `horcrux api`): changing networks and
firewall rules, uploading ISOs and disk images, templates.

## Authentication

Before using most commands, you need to authenticate:

```bash
# Register a new user (only when the administrator has enabled self-registration; off by default)
horcrux user register

# Login
horcrux login

# Check auth status
horcrux whoami

# Logout
horcrux logout
```

Authentication tokens are stored in `~/.config/horcrux/config.toml` and used automatically for subsequent commands.

Scripts and host jobs use an API key of a service account instead of a login (no password, no second factor):

```bash
export HORCRUX_API_KEY_FILE=/etc/horcrux/svc.key   # first line: hx_...
horcrux vm list
# or: horcrux --api-key hx_... vm list   (HORCRUX_API_KEY)
```

See [SERVICE-ACCOUNTS.md](SERVICE-ACCOUNTS.md). A key given this way wins over a stored login token.

## Command Reference
### API shell

Use the same server, CA and login or service key as other CLI commands.
Discovery reads the selected server's OpenAPI YAML. It lists documented
paths only. You can still call other JSON endpoints by their full API path.

```bash
horcrux api ls /api/vms
horcrux api usage /api/vms/101
horcrux api get '/api/vms'
horcrux api create /api/groups --data '{"name":"example","comment":"Initial"}'
printf '%s' '{"comment":"Updated"}' | horcrux api set /api/groups/example --data -
horcrux api delete /api/groups/example
```

Create sends POST and set sends PUT. Both default to an empty JSON object.
Use `--data -` for sensitive input so the payload stays out of the command
line. A successful empty response prints nothing. HTTP errors exit nonzero.


### Virtual Machines (`vm`)

Manage virtual machines:

```bash
# List all VMs
horcrux vm list

# Show VM details
horcrux vm show <vm-id>

# Create a new VM
horcrux vm create --name myvm --memory 2048 --cpus 2 --disk 20

# Start a VM
horcrux vm start <vm-id>

# Stop a VM
horcrux vm stop <vm-id>

# Restart a VM
horcrux vm restart <vm-id>

# Delete a VM (with confirmation)
horcrux vm delete <vm-id>

# Hard reset a running VM (the virtual reset button)
horcrux vm reset <vm-id>

# Run a command inside a VM through its QEMU guest agent; the output is the
# command's, and so is the exit status (124 = timed out, 128+N = signal N)
horcrux vm exec <vm-id> -t 30 -e LANG=C -- /bin/sh -c 'uptime'
echo data | horcrux vm exec <vm-id> --stdin - -- /usr/bin/wc -c

# Clone from template
horcrux vm clone <template-id> --name new-vm
```

### Containers (`container`)

Manage containers (Docker, Podman, LXC, Incus, LXD; Incus is preferred over LXD):

```bash
# List all containers
horcrux container list

# Show container details
horcrux container show <container-id>

# Create a container
horcrux container create \
  --name mycontainer \
  --runtime docker \
  --image ubuntu:22.04 \
  --memory 1024 \
  --cpus 2

# Start a container
horcrux container start <container-id>

# Stop a container
horcrux container stop <container-id>

# Delete a container
horcrux container delete <container-id>

# Execute command in container
horcrux container exec <container-id> ls -la
horcrux container exec <container-id> bash
```

### Snapshots (`snapshot`)

Manage VM snapshots:

```bash
# List snapshots for a VM
horcrux vm snapshot list <vm-id>

# Show snapshot details
horcrux vm snapshot show <vm-id> <snapshot-id>

# Create a snapshot
horcrux vm snapshot create <vm-id> \
  --name "before-upgrade" \
  --description "Snapshot before system upgrade"

# Create snapshot with memory (for running VMs)
horcrux vm snapshot create <vm-id> \
  --name "running-state" \
  --include-memory

# Restore a snapshot
horcrux vm snapshot restore <vm-id> <snapshot-id>

# Delete a snapshot
horcrux vm snapshot delete <vm-id> <snapshot-id>

# Show snapshot tree
horcrux vm snapshot tree <vm-id>
```

### Cloning (`clone`)

VM cloning operations:

```bash
# Clone a VM
horcrux vm copy create <source-vm-id> \
  --name cloned-vm \
  --full \
  --start

# List clone jobs
horcrux vm copy list

# Check clone job status
horcrux vm copy status <job-id>

# Cancel a clone job
horcrux vm copy cancel <job-id>
```

**Clone Types:**
- **Linked clone** (default): Fast, shares disk with source VM
- **Full clone** (`--full`): Slower, independent copy with its own disk

### Replication (`replication`)

ZFS replication for disaster recovery:

```bash
# List replication jobs
horcrux vm replication list

# Show replication job details
horcrux vm replication show <job-id>

# Create replication job
horcrux vm replication create <vm-id> \
  --target-node node2 \
  --schedule daily

# Execute replication now
horcrux vm replication execute <job-id>

# Show replication status
horcrux vm replication status <job-id>

# Delete replication job
horcrux vm replication delete <job-id>
```

**Schedules:**
- `hourly`: Replicate every hour
- `daily`: Replicate once per day
- `weekly`: Replicate once per week
- `manual`: Only replicate when manually triggered

### Storage (`storage`)

Manage storage pools:

```bash
# List storage pools
horcrux storage list

# Show storage details
horcrux storage show <pool-id>

# Add a storage pool
horcrux storage add \
  --name mypool \
  --type zfs \
  --path /dev/sdb

# Remove a storage pool
horcrux storage remove <pool-id>

# Create a volume
horcrux storage create-volume <pool-id> <name> <size-gb>
```

**Storage Types:** `zfs`, `ceph`, `lvm`, `directory`, `nfs`, `cifs`, `glusterfs`, `btrfs`, `s3`

### Backups (`backup`)

Backup and restore operations:

```bash
# List backups
horcrux backup list

# Show backup details
horcrux backup show <backup-id>

# Create a backup
horcrux backup create <vm-id> \
  --mode snapshot \
  --compression zstd

# Restore a backup
horcrux backup restore <backup-id>

# Restore to different VM
horcrux backup restore <backup-id> --target <vm-id>

# Delete a backup
horcrux backup delete <backup-id>

# Schedule a backup job
horcrux backup schedule \
  --name "nightly-backup" \
  --schedule "0 2 * * *" \
  --vms "vm-100,vm-101,vm-102"
```

**Backup Modes:**
- `snapshot`: Online backup using snapshots (default)
- `suspend`: Suspend VM during backup
- `stop`: Stop VM during backup

**Compression:** `none`, `lzo`, `gzip`, `zstd` (recommended)

### Clustering (`cluster`)

Multi-node cluster management:

```bash
# List cluster nodes
horcrux cluster list

# Show cluster status
horcrux cluster status

# Show cluster architecture
horcrux cluster architecture

# Add a node
horcrux cluster add <node-name> <node-address>

# Remove a node
horcrux cluster remove <node-name>
```

### Node maintenance (`node maintenance`)

Any cluster member, asked through whichever node the CLI talks to
(details: [NODE-MAINTENANCE.md](NODE-MAINTENANCE.md)).

```bash
horcrux cluster node maintenance node-b status
horcrux cluster node maintenance node-b plan                    # what entering would move
horcrux cluster node maintenance node-b plan --return origin    # what leaving would bring back
horcrux cluster node maintenance node-b on                      # drain: refuses while a guest cannot move
horcrux cluster node maintenance node-b on --force              # ...or keep those guests on node-b
horcrux cluster node maintenance node-b off --return origin     # origin | rebalance | none
```

### High Availability (`ha`)

HA resource management:

```bash
# List HA resources
horcrux ha list

# Show HA status
horcrux ha status

# Add VM to HA
horcrux ha add <vm-id> --group default --priority 100

# Remove VM from HA
horcrux ha remove <vm-id>

# Create HA group
horcrux ha create-group <name> --nodes "node1,node2,node3"
```

### Migration (`migrate`)

Live VM migration:

```bash
# Migrate VM to another node
horcrux vm migrate <vm-id> <target-node>

# Specify migration type
horcrux vm migrate <vm-id> <target-node> --migration-type online
```

**Migration Types:**
- `live`: Live migration with minimal downtime
- `online`: Online migration
- `offline`: Offline migration (VM must be stopped)

### Monitoring (`monitor`)

System resource monitoring:

```bash
# Show node metrics
horcrux monitor node

# Show VM metrics
horcrux monitor vm
horcrux monitor vm <vm-id>

# Show storage metrics
horcrux monitor storage
horcrux monitor storage <pool-name>

# Show cluster metrics
horcrux monitor cluster

# Watch metrics in real-time
horcrux monitor watch --interval 2
```

### Users (`user`)

User and permission management:

```bash
# List users
horcrux user list

# Create a user
horcrux user create <username> \
  --password <password> \
  --role operator

# Delete a user
horcrux user delete <username>

# Change password
horcrux user passwd <username>

# List roles
horcrux user roles

# Grant permission
horcrux user grant <username> "VM.Allocate"
```

**Roles:** `admin`, `operator`, `user`

### Audit Logs (`audit`)

Security and audit logging:

```bash
# Query audit logs
horcrux audit query \
  --event-type "vm.create" \
  --user admin \
  --severity info \
  --limit 50

# Show failed login attempts
horcrux audit failed-logins --limit 20

# Show security events
horcrux audit security --limit 20

# Export audit logs
horcrux audit export audit-logs.json
```

**Severity Levels:** `info`, `warning`, `error`, `critical`

## Shell Completion

The CLI supports shell completion for bash, zsh, fish, PowerShell, and Elvish.

### Bash

Add to `~/.bashrc`:

```bash
eval "$(horcrux completions bash)"
```

Or install completion file:

```bash
horcrux completions bash > /etc/bash_completion.d/horcrux
```

### Zsh

Add to `~/.zshrc`:

```zsh
eval "$(horcrux completions zsh)"
```

Or install completion file:

```zsh
horcrux completions zsh > ~/.zsh/completion/_horcrux
```

### Fish

Install completion file:

```fish
horcrux completions fish > ~/.config/fish/completions/horcrux.fish
```

### PowerShell

Add to PowerShell profile:

```powershell
horcrux completions powershell | Out-String | Invoke-Expression
```

## Output Formats

### Table (Default)

Human-readable tabular output:

```bash
horcrux vm list
```

```
┌──────────┬───────────┬─────────┬──────┬───────────┬──────────────┐
│ id       │ name      │ status  │ cpus │ memory_mb │ architecture │
├──────────┼───────────┼─────────┼──────┼───────────┼──────────────┤
│ vm-100   │ webserver │ Running │ 4    │ 8192      │ X86_64       │
│ vm-101   │ database  │ Running │ 8    │ 16384     │ X86_64       │
└──────────┴───────────┴─────────┴──────┴───────────┴──────────────┘
```

### JSON

Machine-readable JSON output:

```bash
horcrux -o json vm list
```

```json
[
  {
    "id": "vm-100",
    "name": "webserver",
    "status": "Running",
    "cpus": 4,
    "memory": 8589934592,
    "architecture": "X86_64",
    "hypervisor": "Qemu"
  }
]
```

### YAML

YAML output for configuration management:

```bash
horcrux -o yaml vm show vm-100
```

```yaml
id: vm-100
name: webserver
status: Running
cpus: 4
memory: 8589934592
architecture: X86_64
hypervisor: Qemu
disk_size: 100
```

## Interactive Features

### Confirmation Prompts

Destructive operations require confirmation:

```bash
horcrux vm delete vm-100
# Prompts: "Are you sure you want to delete VM vm-100?"
```

### Progress Indicators

Long-running operations show progress:

```bash
horcrux vm snapshot create vm-100 --name backup
# Shows: ⠋ Creating snapshot 'backup'...
```

### Rich Output

- **Success messages**: Green ✓
- **Info messages**: Blue ℹ
- **Error messages**: Red ✗
- **Tables**: Formatted with borders
- **Spinners**: Animated progress for async operations
- **Progress bars**: For tasks with measurable progress

## Configuration

Configuration is stored in `~/.config/horcrux/config.toml`:

```toml
# Authentication token (set automatically on login)
token = "eyJ0eXAiOiJKV1QiLCJhbGc..."

# Default API server
server = "https://localhost"

# Default output format
output = "table"
```

## Examples

### Complete VM Lifecycle

```bash
# Create a VM
horcrux vm create --name testvm --memory 2048 --cpus 2 --disk 20

# Start the VM
horcrux vm start testvm

# Create a snapshot
horcrux vm snapshot create testvm --name "initial-state"

# Monitor the VM
horcrux monitor vm testvm

# Stop the VM
horcrux vm stop testvm

# Clone the VM
horcrux vm copy create testvm --name testvm-clone

# Delete the VM
horcrux vm delete testvm
```

### Container Workflow

```bash
# Create and start a container
horcrux container create \
  --name web \
  --runtime docker \
  --image nginx:latest \
  --memory 512 \
  --cpus 1

horcrux container start web

# Execute commands
horcrux container exec web nginx -v
horcrux container exec web cat /etc/nginx/nginx.conf

# Stop and clean up
horcrux container stop web
horcrux container delete web
```

### Backup and Restore

```bash
# Create a backup
horcrux backup create vm-100 --mode snapshot --compression zstd

# List backups to find the backup ID
horcrux backup list

# Restore the backup
horcrux backup restore backup-12345

# Or restore to a different VM
horcrux backup restore backup-12345 --target vm-200
```

### Disaster Recovery with Replication

```bash
# Set up replication to secondary node
horcrux vm replication create vm-100 \
  --target-node node2 \
  --schedule daily

# Check replication status
horcrux vm replication status <job-id>

# Force immediate replication
horcrux vm replication execute <job-id>

# In case of disaster, VMs can be started on node2
```

## Troubleshooting

### Connection Errors

If you get connection errors, verify:

1. API server is running: `systemctl status horcrux-api`
2. Server address is correct: `horcrux -s https://your-server vm list`
3. Firewall allows the API port (443 by default; Settings > Web listeners)

### Authentication Errors

If authentication fails:

```bash
# Check current auth status
horcrux whoami

# Re-login
horcrux login

# Verify token in config
cat ~/.config/horcrux/config.toml
```

### Debug Mode

For detailed error information, use JSON output:

```bash
horcrux -o json vm list 2>&1 | jq
```

## See Also

- **API Documentation**: [docs/API_DOCS.md](API_DOCS.md)
- **Interactive API Docs**: https://localhost/api/docs
- **OpenAPI Spec**: https://localhost/api/openapi.yaml
- **GitHub**: https://github.com/CanuteTheGreat/horcrux

## Support

- **GitHub Issues**: https://github.com/CanuteTheGreat/horcrux/issues
- **Discussions**: https://github.com/CanuteTheGreat/horcrux/discussions

---

**Made with ❤️ for the Gentoo community**


## Root on the host: the local admin socket

As root on the node that runs `horcrux-api`, the CLI talks to
`/run/horcrux-incus-admin.sock` instead of HTTPS: no login, no token that can
expire, so recovery never depends on a cached login. Every command works this
way except `horcrux auth ...` (it is about the login itself).

- The socket serves the same route table as the HTTPS API (it is built from the
  same router in `horcrux-api/src/app/mod.rs`), so a command never works on one
  door and 404s on the other.
- Access: mode 0600, and the server only accepts a peer with uid 0. The caller
  is recorded as `root@local-socket` in the audit log, the access log and the
  task log, and holds the Administrator role. A non-root user, or any command
  with `--server`, `--api-key` or `HORCRUX_SERVER`, uses HTTPS and a login as
  before; `HORCRUX_NO_LOCAL_SOCKET=1` turns the socket off.
- A route this version does not have answers `404 ROUTE_NOT_FOUND` ("this
  Horcrux version does not offer POST /api/..."); an unknown VM answers 404
  naming the VM. If the running `horcrux-api` is older than the CLI (a package
  upgrade does not restart it) the CLI compares its own build with the service's
  (`GET /api/version`: `running`, `started`, `restart_needed`; asked once, only
  after such an answer, a 405 counts too) and says in words: the service is
  older, its version and since when it runs, the command that restarts it
  (`rc-service horcrux-api restart` or `systemctl restart horcrux-api`; running
  guests keep running) and, where the old service has one, an older command that
  works until then (`vm shutdown` -> `vm stop`). A service that is the same build
  says so (the feature is not built in; a restart would not help). `horcrux versions` and
  `horcrux doctor` show the same comparison against the installed package.
- `horcrux vm set ID --memory N` (also `--cpus`, `--name`) on a RUNNING VM saves
  what the hypervisor cannot take while it runs as a pending change and says so:
  "saved as pending: it applies at the next start of the VM" (stop and start the
  VM; a reboot from inside the guest does not count). `horcrux vm pending ID`
  lists the waiting changes, `--revert FIELD` / `--revert-all` takes them back
  (API: docs/VM-API-PENDING.md; the web page shows the same under "Waiting for
  the next start").
- `horcrux vm shutdown`, `restart` and `stop` never need the guest agent:
  shutdown sends the ACPI power button. `horcrux vm exec` needs the agent and
  says so when it does not answer (`guest-agent-not-answering`).
- Tests: `horcrux-api/tests/it/local_socket_parity_tests.rs` derives every
  request from the CLI source and probes it over the socket of a real server;
  `horcrux-api/tests/local_socket_e2e.sh` runs the CLI as root against a real
  API and a real VM.

## Import guests and disks

Open **Virtual Machines → Import**, or use `horcrux import SOURCE ACTION`.
Use `--output json` before `import` for one JSON response. Exit codes are 0 for
success (including a running job), 1 for a failed operation and 2 for invalid syntax.
`list` discovers candidates or inspects one supplied file. `plan` previews without
creating a guest, replacing a disk or deleting a source. Inspect warnings and
blockers before `run`.

| Source | Example preview | Status argument |
| --- | --- | --- |
| Proxmox VE | `horcrux import proxmox plan --dir /mnt/pve --guest 101` | Job ID |
| OVA or OVF | `horcrux import ova plan --source /var/lib/horcrux/images/web.ova` | VM ID |
| VMware ESXi | `horcrux import esxi plan --host esxi.lan --datastore data --folder web` | VM ID |
| libvirt/KVM | `horcrux import libvirt plan --domain web` | Job ID |
| Hyper-V | `horcrux import hyperv plan --source /var/lib/horcrux/images/Export` | VM ID |
| Disk image | `horcrux import image plan --source /var/lib/horcrux/images/os.raw` | VM ID |

For ESXi, use `list --host esxi.lan` to find datastores and folders. The CLI prompts
for a password or reads `--password-file PATH`. Keep the file readable only by its
owner. Verify the ESXi certificate. See [ESXi and OVA](OVF_IMPORT.md) for details.

Proxmox and libvirt wait for completion unless given `--no-wait`. Check a job with
`horcrux import libvirt status JOB`. Other imports finish in the request and
`status VM` reads the resulting VM. For Proxmox, OVA and libvirt, `cleanup` lists
the node's pending offers across sources, `cleanup VM` previews the old files, and
`cleanup VM --confirm` removes eligible items. Read any stale-copy warning before
accepting it with `--confirm-stale`. ESXi source files remain on the host.

### Disk replacement and Hyper-V

The existing create-VM form and `POST /api/vms/{id}/import-disk` accept a local file
or HTTP(S) URL. The new local preview endpoint is `POST /api/vms/import/image/preview`.
Send `{"source":"/var/lib/horcrux/images/Export","hyperv":true}` to preview an export,
then to the target VM's import-disk endpoint to replace disk zero. Use a storage
pool or the node's image directory. Back up disk zero and stop the QEMU VM first.

```sh
horcrux import image run --source /var/lib/horcrux/images/os.raw --id web --replace-disk
horcrux import hyperv run --source /var/lib/horcrux/images/Export --id win --replace-disk
```

Standalone qcow2, raw, single-file VMDK, VHD (QEMU vpc) and VHDX are converted
by qemu-img. Merge checkpoints first. A [Hyper-V export](https://learn.microsoft.com/en-us/windows-server/virtualization/hyper-v/deploy/export-and-import-virtual-machines)
must contain one .vmcx or legacy .xml under `Virtual Machines` and one VHD/VHDX
under `Virtual Hard Disks`. Conversion reads the disk only. Match firmware,
CPU, memory and networking on the destination. Saved state, virtual TPM and
checkpoints do not transfer. Keep recovery keys available.

### Inspect the node

`horcrux inspect` provides read-only views. Use `interfaces`, `dns`, `ntp`,
`health`, `services`, `isos`, `ipsets`, `aliases`, `firewall` or `firewall-log`.
Regenerate shell completions with `horcrux completions bash` (or zsh, fish,
powershell or elvish). The running binary generates them from the command tree.
