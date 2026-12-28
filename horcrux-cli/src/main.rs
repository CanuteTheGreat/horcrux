//! Horcrux CLI
//!
//! Command-line interface for Horcrux virtualization platform
mod api;
mod commands;
mod config;
mod output;

use anyhow::Result;
use clap::{Parser, Subcommand};

#[derive(Parser)]
#[command(author, about, long_about = None)]
#[command(version = commands::platform::version_line(), long_version = commands::platform::version_report())]
#[command(propagate_version = true)]
struct Cli {
    /// API server address (HTTPS; plain http:// is redirected)
    #[arg(
        short,
        long,
        env = "HORCRUX_SERVER",
        default_value = "https://localhost"
    )]
    server: String,

    /// CA certificate (PEM) to verify the server with. Defaults to the
    /// local node's CA (/etc/horcrux/ssl/ca.pem) when that file is readable.
    #[arg(long, env = "HORCRUX_CA_CERT")]
    ca_cert: Option<std::path::PathBuf>,

    /// Don't verify the server's TLS certificate. HORCRUX_INSECURE accepts
    /// 1/0, true/false, yes/no, on/off.
    #[arg(
        long,
        env = "HORCRUX_INSECURE",
        action = clap::ArgAction::SetTrue,
        value_parser = clap::builder::BoolishValueParser::new()
    )]
    insecure: bool,

    /// API key (`hx_...`) of a service account: sent with every request, so
    /// scripts and host jobs need no login. Create one with
    /// `POST /api/users/<name>/api-keys`; see docs/SERVICE-ACCOUNTS.md.
    #[arg(long, env = "HORCRUX_API_KEY", hide_env_values = true)]
    api_key: Option<String>,

    /// Read the API key from this file (first line), so it stays out of the
    /// process list and the environment.
    #[arg(long, env = "HORCRUX_API_KEY_FILE")]
    api_key_file: Option<std::path::PathBuf>,

    /// Output format (table, json, yaml)
    #[arg(short, long, default_value = "table")]
    output: String,

    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum UpdatesCommands {
    /// Track, policy, newest version of each track, installed build, last check and next run (the default)
    Status {
        #[arg(long)]
        json: bool,
    },
    /// Choose the track and/or what may be installed
    Set {
        /// stable (releases), testing (release candidates) or daily (main)
        #[arg(long)]
        track: Option<String>,
        /// none (nothing is installed or checked automatically), in-series (only inside the installed series) or all
        #[arg(long)]
        updates: Option<String>,
    },
    /// Check now: sync the Horcrux overlay and show what an update would install (works under None)
    Check,
}

#[derive(Subcommand)]
enum Commands {
    /// Manage named backup directories on this host
    Datastore {
        #[command(subcommand)]
        command: commands::datastore::Action,
    },
    /// Explore the server schema and call JSON API endpoints
    Api {
        #[command(subcommand)]
        command: commands::shell::Shell,
    },
    /// Install Ceph, choose and upgrade its release
    Ceph {
        #[command(subcommand)]
        command: commands::platform::CephCommands,
    },
    /// The kernel line (default stable kernel or the newest, opt-in)
    Kernel {
        #[command(subcommand)]
        command: commands::platform::KernelCommands,
    },
    /// Kernel, QEMU, Incus/LXC, OpenZFS and Ceph versions on this node
    Versions,
    /// This CLI's build: version, channel (release or daily), commit, build time (Pacific and UTC); -o json for tools
    Version,
    /// Check this node's management network and web UI (PASS/FAIL with the exact fix); --repair fixes it, --bundle writes a support bundle
    Doctor {
        /// Flags for the check: --repair, --bundle [DIR], --json
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Host security role: show it, check this machine for the Occlumency role, apply it to a fresh install
    Role {
        #[command(subcommand)]
        command: commands::role::RoleCommands,
    },
    /// Inter-domain policy of an Occlumency host: check, preview, apply, undo, explain, audit
    Policy {
        #[command(subcommand)]
        command: commands::policy::PolicyCommands,
    },
    /// The Occlumency net service VM on this host: status, restart, update proxy (opt-in; docs/NETVM.md)
    Netvm {
        #[command(subcommand)]
        command: commands::netvm::NetvmCommands,
    },
    /// Occlumency measured boot: TPM-sealed unlock of an encrypted vault dataset, attestation of the boot (opt-in; docs/OCCLUMENCY-MEASURED.md)
    #[command(disable_help_flag = true)]
    Measured {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true, num_args = 0..)]
        args: Vec<String>,
    },
    /// The Occlumency USB and audio service VMs on this host: pending prompts, allow/deny, audio rules (opt-in; docs/OCCLUMENCY-USB-AUDIO.md)
    Svcvm {
        #[command(subcommand)]
        command: commands::svcvm::SvcvmCommands,
    },
    /// Save state on host shutdown / resume on boot (Hyper-V style)
    Power {
        #[command(subcommand)]
        command: PowerCommands,
    },
    /// Occlumency domains: VMs from read-only templates with a signed trust label
    Domain {
        #[command(subcommand)]
        command: commands::domain::DomainCommands,
    },
    /// Launch and manage disposable desktops
    Sandbox {
        #[command(subcommand)]
        command: commands::sandbox::SandboxCommands,
    },
    /// Manage virtual machines
    Vm {
        #[command(subcommand)]
        command: VmCommands,
    },
    /// Manage storage pools
    Storage {
        #[command(subcommand)]
        command: StorageCommands,
    },
    /// Manage backups
    Backup {
        #[command(subcommand)]
        command: BackupCommands,
    },
    /// One cluster member (maintenance mode)
    Node {
        #[command(subcommand)]
        command: NodeCommands,
    },
    /// Manage cluster nodes
    Cluster {
        #[command(subcommand)]
        command: ClusterCommands,
    },
    /// Manage users and authentication
    User {
        #[command(subcommand)]
        command: UserCommands,
    },
    /// Manage high availability
    Ha {
        #[command(subcommand)]
        command: HaCommands,
    },
    /// Live VM migration
    Migrate {
        /// VM ID to migrate
        vm_id: String,
        /// Target node name
        target_node: String,
        /// Migration type (live, offline, online)
        #[arg(short, long, default_value = "live")]
        migration_type: String,
    },
    /// Open a console session for a VM (VNC by default, or serial)
    Console {
        /// VM ID to connect to
        vm_id: String,
        /// Use the serial console instead of VNC
        #[arg(long)]
        serial: bool,
    },
    /// Monitor system resources
    Monitor {
        #[command(subcommand)]
        command: MonitorCommands,
    },
    /// Audit log operations
    Audit {
        #[command(subcommand)]
        command: AuditCommands,
    },
    /// Authentication commands
    Auth {
        #[command(subcommand)]
        command: AuthCommands,
    },
    /// Import guests from another hypervisor (Proxmox VE)
    Import {
        #[command(subcommand)]
        command: commands::import::ImportCommands,
    },
    /// Manage containers
    Container {
        #[command(subcommand)]
        command: ContainerCommands,
    },
    /// Manage VM snapshots
    Snapshot {
        #[command(subcommand)]
        command: SnapshotCommands,
    },
    /// VM cloning operations
    Clone {
        #[command(subcommand)]
        command: CloneCommands,
    },
    /// Manage replication jobs
    Replication {
        #[command(subcommand)]
        command: ReplicationCommands,
    },
    /// NAS (Network Attached Storage) management
    Nas {
        #[command(subcommand)]
        command: NasCommands,
    },
    /// Show what applying a declarative spec file would change (exit 2 = changes pending)
    Plan {
        /// Spec file (YAML/JSON), or - for stdin
        #[arg(short, long)]
        file: String,
        /// Also plan the deletion of resources the spec doesn't list
        #[arg(long)]
        prune: bool,
    },
    /// Make the node match a declarative spec file
    Apply {
        /// Spec file (YAML/JSON), or - for stdin
        #[arg(short, long)]
        file: String,
        /// Delete resources of managed sections that the spec doesn't list
        #[arg(long)]
        prune: bool,
        /// Only print the plan
        #[arg(long)]
        dry_run: bool,
    },
    /// Dump the node's live state as a declarative spec
    Export {
        /// Write to this file instead of stdout
        #[arg(short, long)]
        file: Option<String>,
    },
    /// Configuration files of this host (merge the shipped defaults after an update)
    Config {
        #[command(subcommand)]
        command: ConfigCommands,
    },
    /// Update this host (the nightly update job, then the config merge)
    Update {
        /// Do not run the configuration merge afterwards
        #[arg(long)]
        no_config_merge: bool,
    },
    /// Update track and policy of this host: which builds it follows and what may be installed (works without the web service)
    Updates {
        #[command(subcommand)]
        command: Option<UpdatesCommands>,
    },
    /// Generate shell completions
    Completions {
        /// Shell type
        #[arg(value_enum)]
        shell: clap_complete::Shell,
    },
}

#[derive(Subcommand)]
pub enum ConfigCommands {
    /// Merge the shipped default /etc/horcrux/config.toml into the live file (keeps your values, backs up first)
    Merge {
        /// Show what would change (diff + report), write nothing
        #[arg(long)]
        dry_run: bool,
        /// Restore the backup the last merge took
        #[arg(long)]
        revert: bool,
        /// Show the report of the last merge
        #[arg(long)]
        status: bool,
        /// Machine-readable report
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand)]
pub enum PowerCommands {
    /// Node defaults, CRIU availability and every guest's saved state
    Status,
    /// The encrypted place saved memory goes to: `status` shows it and what is
    /// wrong, `create` makes it (or unlocks it) and re-checks every guest
    SaveLocation {
        /// status | create
        #[arg(default_value = "status")]
        action: String,
    },
    /// Save a running guest's state to disk and stop it
    Save {
        /// vm or container
        kind: String,
        id: String,
    },
    /// Resume a guest from its saved state
    Resume { kind: String, id: String },
    /// Ask a VM's guest to hibernate itself now (start the VM to resume)
    Hibernate { id: String },
    /// Delete a guest's saved state (it then starts normally)
    Discard { kind: String, id: String },
    /// Set a guest's automatic stop/start action (overrides the node default)
    Policy {
        kind: String,
        id: String,
        /// save | shutdown | poweroff
        #[arg(long)]
        stop: Option<String>,
        /// resume_if_running | always | nothing
        #[arg(long)]
        start: Option<String>,
        /// Start delay in seconds
        #[arg(long)]
        delay: Option<u32>,
        /// Start order (lower first)
        #[arg(long)]
        order: Option<i32>,
        /// Passthrough VMs hibernate themselves at host shutdown: true | false
        #[arg(long)]
        guest_hibernate: Option<bool>,
        /// Infrastructure guest (router, DNS): never RAM-saved; clean shutdown at host
        /// stop, cold start first at boot, watched by the boot health gate: true | false
        #[arg(long)]
        critical: Option<bool>,
        /// Guests (ids) that must be up first, comma separated (critical guests only)
        #[arg(long, value_delimiter = ',')]
        depends_on: Option<Vec<String>>,
        /// Boot health check: qga | running | tcp:<host>:<port>
        #[arg(long)]
        health_check: Option<String>,
        /// Remove all overrides (follow the node default)
        #[arg(long)]
        clear: bool,
    },
    /// Set the node default actions
    NodeDefault {
        #[arg(long)]
        stop: Option<String>,
        #[arg(long)]
        start: Option<String>,
        #[arg(long)]
        delay: Option<u32>,
        /// Directory for saved states ("" = default)
        #[arg(long)]
        dir: Option<String>,
        /// When state cannot be saved: shutdown | poweroff
        #[arg(long)]
        fallback: Option<String>,
        /// Where saved memory may go: require (encrypted storage only) | allow_unencrypted
        #[arg(long)]
        encryption: Option<String>,
        /// Passthrough VMs hibernate themselves at host shutdown: true | false
        #[arg(long)]
        guest_hibernate: Option<bool>,
        /// Seconds a guest may take to hibernate before the fallback applies
        #[arg(long)]
        hibernate_timeout: Option<u64>,
    },
}

#[derive(Subcommand)]
enum VmCommands {
    /// List all VMs
    List,
    /// Show VM details
    Show { id: String },
    /// Create a new VM
    Create {
        /// VM name
        #[arg(short, long)]
        name: String,
        /// Memory in MB
        #[arg(short, long)]
        memory: u64,
        /// Number of CPUs
        #[arg(short, long)]
        cpus: u32,
        /// Disk size in GB
        #[arg(short, long)]
        disk: u64,
        /// Storage pool (id) for the first disk: a directory, NFS, CIFS,
        /// GlusterFS or Ceph RBD pool (default: the node's VM storage)
        #[arg(short, long)]
        storage: Option<String>,
    },
    /// Add a new empty disk to a stopped VM
    AddDisk {
        id: String,
        /// Disk size in GB
        #[arg(long)]
        size_gb: u64,
        /// Storage pool (id); an RBD pool creates an RBD image
        #[arg(short, long)]
        storage: Option<String>,
    },
    /// Grow a VM disk (shrinking is refused)
    ResizeDisk {
        id: String,
        /// Disk index (0 = first disk)
        index: usize,
        /// New size in GB
        #[arg(long)]
        size_gb: u64,
    },
    /// Show or change a VM disk's I/O limits (applied live to a running VM)
    SetDiskLimits {
        id: String,
        /// Disk index (0 = first disk)
        index: usize,
        /// Read limit in MiB/s (0 = unlimited)
        #[arg(long)]
        read_mib: Option<u64>,
        /// Write limit in MiB/s (0 = unlimited)
        #[arg(long)]
        write_mib: Option<u64>,
        /// Read limit in operations/s (0 = unlimited)
        #[arg(long)]
        read_iops: Option<u64>,
        /// Write limit in operations/s (0 = unlimited)
        #[arg(long)]
        write_iops: Option<u64>,
        /// Remove every limit of the disk
        #[arg(long, conflicts_with_all = ["read_mib", "write_mib", "read_iops", "write_iops"])]
        clear: bool,
    },
    /// Start a VM
    Start {
        id: String,
        /// The VM has a saved state that no longer resumes (its disks changed
        /// since): set that state aside (kept, not deleted) and start the VM
        /// normally ("discard and start")
        #[arg(long)]
        discard_state: bool,
    },
    /// Stop a VM (cold: for a resumable alternative use `power save`)
    Stop { id: String },
    /// Clean shutdown: press the VM's power button and wait until it has
    /// really powered off (fails after the timeout, VM still running)
    Shutdown {
        id: String,
        /// Seconds to wait for the guest to power off
        #[arg(long, default_value_t = 60)]
        timeout: u64,
        /// Force it off if the guest ignores the power button
        #[arg(long)]
        force: bool,
    },
    /// Reboot a VM: clean shutdown, then start (a guest that ignores the
    /// power button is left running and the command fails; --force kills it)
    #[command(alias = "reboot")]
    Restart {
        id: String,
        /// Seconds to wait for the guest to power off
        #[arg(long, default_value_t = 60)]
        timeout: u64,
        /// Force it off if the guest ignores the power button
        #[arg(long)]
        force: bool,
    },
    /// Hard reset a running VM (the virtual reset button: no guest
    /// shutdown, memory and devices are reinitialised)
    Reset { id: String },
    /// Run a command inside a VM through the QEMU guest agent. Prints the
    /// command's stdout and stderr and exits with its exit status (124 when
    /// it did not finish in time, 128+N when killed by signal N).
    Exec {
        /// VM id
        id: String,
        /// Seconds to wait for the command (the node's default and maximum
        /// apply)
        #[arg(short, long)]
        timeout: Option<u64>,
        /// Add NAME=value to the command's environment (repeatable)
        #[arg(short, long = "env")]
        env: Vec<String>,
        /// Feed this file to the command's standard input (`-` = this
        /// process's standard input)
        #[arg(long)]
        stdin: Option<String>,
        /// Program and arguments, after `--`
        #[arg(last = true, required = true, num_args = 1..)]
        command: Vec<String>,
    },
    /// Delete a VM
    Delete { id: String },
    /// Change a stopped VM's settings, or drop its passed-through PCI
    /// devices (`--remove-hostpci`) to recover a VM that a bad passthrough
    /// device keeps from booting.
    Set {
        id: String,
        /// New name
        #[arg(long)]
        name: Option<String>,
        /// Number of CPUs
        #[arg(long)]
        cpus: Option<u32>,
        /// Memory in MB
        #[arg(long)]
        memory: Option<u64>,
        /// Remove ALL passed-through PCI / mediated devices from the VM
        #[arg(long)]
        remove_hostpci: bool,
    },
    /// Clone a VM from template
    Clone {
        /// Template ID
        template_id: String,
        /// New VM name
        #[arg(short, long)]
        name: String,
    },
}

#[derive(Subcommand)]
enum StorageCommands {
    /// List storage pools
    List,
    /// Show storage pool details
    Show { id: String },
    /// Create a storage pool
    Create {
        /// Pool name
        #[arg(short, long)]
        name: String,
        /// Storage type (zfs, ceph, lvm, directory, etc.)
        #[arg(short = 't', long)]
        storage_type: String,
        /// Storage path
        #[arg(short, long)]
        path: String,
    },
    /// Delete a storage pool
    Delete { id: String },
    /// Create a volume in a pool
    CreateVolume {
        /// Pool ID
        pool_id: String,
        /// Volume name
        name: String,
        /// Size in GB
        size: u64,
    },
}

/// Retention options shared by `backup prune` and `backup schedule`.
#[derive(clap::Args, Debug, Clone, Default)]
pub struct KeepArgs {
    /// Keep the N newest backups
    #[arg(long)]
    keep_last: Option<u32>,
    /// Keep the newest backup of the last N hours
    #[arg(long)]
    keep_hourly: Option<u32>,
    /// Keep the newest backup of the last N days
    #[arg(long)]
    keep_daily: Option<u32>,
    /// Keep the newest backup of the last N weeks
    #[arg(long)]
    keep_weekly: Option<u32>,
    /// Keep the newest backup of the last N months
    #[arg(long)]
    keep_monthly: Option<u32>,
    /// Keep the newest backup of the last N years
    #[arg(long)]
    keep_yearly: Option<u32>,
}

#[derive(Subcommand)]
enum BackupCommands {
    /// List backups
    List {
        /// Only backups of this VM/container
        #[arg(short, long)]
        target: Option<String>,
    },
    /// Show backup details
    Show { id: String },
    /// Back up a VM or container now
    Create {
        /// VM or container ID
        target_id: String,
        /// Backup mode (snapshot, suspend, stop)
        #[arg(short, long, default_value = "snapshot")]
        mode: String,
        /// Compression type (none, lzo, gzip, zstd)
        #[arg(short, long, default_value = "zstd")]
        compression: String,
        /// Storage: "local", a storage pool id, or an absolute directory
        #[arg(short, long, default_value = "local")]
        storage: String,
        /// Notes
        #[arg(short, long)]
        notes: Option<String>,
        /// Protect the backup from pruning/deletion
        #[arg(long)]
        protected: bool,
    },
    /// Restore a backup (to the original guest, or a new id)
    Restore {
        /// Backup ID
        id: String,
        /// Target VM/container ID (default: the original)
        #[arg(short, long)]
        target: Option<String>,
        /// Name of the restored guest
        #[arg(short, long)]
        name: Option<String>,
        /// Overwrite a different existing guest
        #[arg(long)]
        force: bool,
        /// Start the guest after restoring
        #[arg(long)]
        start: bool,
    },
    /// Verify a backup archive (checksums, unpack, qemu-img check)
    Verify { id: String },
    /// Delete a backup
    Delete { id: String },
    /// Apply a retention policy to one guest's backups
    Prune {
        /// VM or container ID
        target_id: String,
        #[command(flatten)]
        keep: KeepArgs,
        /// Only this storage
        #[arg(long)]
        storage: Option<String>,
        /// Only show what would be removed
        #[arg(long)]
        dry_run: bool,
    },
    /// Create a scheduled backup job
    Schedule {
        /// Job ID
        #[arg(short, long)]
        name: String,
        /// Cron schedule ("0 2 * * *") or daily/weekly/monthly
        #[arg(short, long)]
        schedule: String,
        /// VMs/containers to back up (comma-separated)
        #[arg(short, long)]
        vms: String,
        /// Storage: "local", a storage pool id, or an absolute directory
        #[arg(long, default_value = "local")]
        storage: String,
        /// Backup mode (snapshot, suspend, stop)
        #[arg(short, long, default_value = "snapshot")]
        mode: String,
        /// Compression type (none, lzo, gzip, zstd)
        #[arg(short, long, default_value = "zstd")]
        compression: String,
        #[command(flatten)]
        keep: KeepArgs,
    },
    /// List scheduled backup jobs
    Jobs,
    /// Run a backup job now
    RunJob { id: String },
    /// Delete a backup job (its backups are kept)
    DeleteJob { id: String },
}

#[derive(Subcommand)]
pub enum NodeCommands {
    /// Put any cluster member into maintenance or take it out: entering
    /// moves every HA guest and every running guest to other members;
    /// leaving applies the return policy (default: the cluster's
    /// `cluster.maintenance.return_policy`, origin = bring them back).
    Maintenance {
        /// Node name (any member; the request is forwarded to it)
        node: String,
        /// on | off | status | plan
        #[arg(value_parser = ["on", "off", "status", "plan"])]
        action: String,
        /// on: the policy for this maintenance's exit; off: the policy to
        /// apply now; plan: preview the exit with this policy
        #[arg(long = "return", value_parser = ["origin", "rebalance", "none"])]
        return_policy: Option<String>,
        /// on: enter even if some guests cannot move (they stay)
        #[arg(long)]
        force: bool,
        /// on: do not move any guest (only stop new placements)
        #[arg(long)]
        no_drain: bool,
    },
}

#[derive(Subcommand)]
enum ClusterCommands {
    /// List cluster nodes
    List,
    /// Show cluster status
    Status,
    /// Add a node to cluster
    Add {
        /// Node name
        name: String,
        /// Node address
        address: String,
    },
    /// Remove a node from cluster
    Remove { name: String },
    /// Set a node's placement/HA weight (0-1000, default 100). Higher is
    /// preferred for new VM placement and tried first for HA failover;
    /// give older/slower nodes in a mixed-age cluster a lower weight.
    SetPriority {
        /// Node name
        name: String,
        /// New placement weight (0-1000)
        priority: u32,
    },
    /// Show cluster architecture summary
    Architecture,
}

#[derive(Subcommand)]
enum UserCommands {
    /// List users
    List,
    /// Create a user
    Create {
        /// Username
        username: String,
        /// Password
        #[arg(short, long)]
        password: String,
        /// Role granted on / (e.g. Administrator, Auditor, VMAdmin);
        /// "user" grants nothing (use `grant` for narrower paths)
        #[arg(short, long, default_value = "user")]
        role: String,
    },
    /// Delete a user
    Delete { username: String },
    /// Change password
    Passwd {
        /// Username
        username: String,
    },
    /// List roles
    Roles,
    /// Grant a role on a path (Proxmox-style ACL)
    Grant {
        /// Username
        username: String,
        /// Role, optionally with the path it applies to: "VMUser@/vms/100"
        /// (default path "/"). See `horcrux user roles`.
        permission: String,
    },
}

#[derive(Subcommand)]
enum HaCommands {
    /// List HA resources
    List,
    /// Add VM to HA
    Add {
        /// VM ID
        vm_id: u32,
        /// HA group
        #[arg(short, long, default_value = "default")]
        group: String,
        /// Priority (0-1000)
        #[arg(short, long, default_value = "100")]
        priority: u32,
    },
    /// Remove VM from HA
    Remove { vm_id: u32 },
    /// Show HA status
    Status,
    /// Create HA group
    CreateGroup {
        /// Group name
        name: String,
        /// Allowed nodes (comma-separated)
        #[arg(short, long)]
        nodes: String,
    },
}

#[derive(Subcommand)]
enum MonitorCommands {
    /// Show node metrics
    Node,
    /// Show VM metrics
    Vm {
        /// VM ID (optional, shows all if not specified)
        id: Option<String>,
    },
    /// Show storage metrics
    Storage {
        /// Storage pool name (optional, shows all if not specified)
        name: Option<String>,
    },
    /// Show cluster metrics
    Cluster,
    /// Watch metrics in real-time
    Watch {
        /// Refresh interval in seconds
        #[arg(short, long, default_value = "2")]
        interval: u64,
    },
}

#[derive(Subcommand)]
enum AuditCommands {
    /// Query audit logs
    Query {
        /// Event type filter
        #[arg(short = 't', long)]
        event_type: Option<String>,
        /// User filter
        #[arg(short, long)]
        user: Option<String>,
        /// Severity filter (info, warning, error, critical)
        #[arg(short, long)]
        severity: Option<String>,
        /// Limit results
        #[arg(short, long, default_value = "50")]
        limit: usize,
    },
    /// Show failed login attempts
    FailedLogins {
        /// User filter
        #[arg(short, long)]
        user: Option<String>,
        /// Limit results
        #[arg(short, long, default_value = "20")]
        limit: usize,
    },
    /// Show security events
    Security {
        /// Limit results
        #[arg(short, long, default_value = "20")]
        limit: usize,
    },
    /// Export audit logs
    Export {
        /// Output file path
        output: String,
    },
}

#[derive(Subcommand)]
enum ContainerCommands {
    /// List all containers
    List,
    /// Show container details
    Show { id: String },
    /// Create a new container (`pct create` for --runtime lxc)
    Create {
        /// Container name
        #[arg(short, long)]
        name: String,
        /// Container runtime (podman [default], docker, lxc, incus, lxd; incus is the preferred system-container runtime)
        #[arg(short, long, default_value = "podman")]
        runtime: String,
        /// Image (podman/docker) or LXC template: distro/release[/variant]
        /// (e.g. alpine/3.22, debian/bookworm) or the path of a rootfs tarball in
        /// the server's image directory (HORCRUX_IMAGE_DIR)
        #[arg(short, long)]
        image: String,
        /// Memory in MB
        #[arg(short, long, default_value_t = 512)]
        memory: u64,
        /// Number of CPUs
        #[arg(short, long, default_value_t = 1)]
        cpus: u32,
        #[command(flatten)]
        lxc: LxcCreateArgs,
    },
    /// Start a container
    Start { id: String },
    /// Stop a container (LXC: immediate, like `pct stop`; for a resumable alternative use `power save`)
    Stop { id: String },
    /// Clean shutdown of an LXC container (`pct shutdown`)
    Shutdown {
        id: String,
        /// Seconds to wait for a clean power-off
        #[arg(long, default_value_t = 60)]
        timeout: u32,
        /// Kill the container if it is still running after the timeout
        #[arg(long)]
        force: bool,
    },
    /// Reboot an LXC container, applying pending settings (`pct reboot`)
    Reboot {
        id: String,
        /// Seconds to wait for a clean power-off
        #[arg(long, default_value_t = 60)]
        timeout: u32,
        /// Kill the container if it is still running after the timeout
        #[arg(long)]
        force: bool,
    },
    /// Delete a container
    Delete { id: String },
    /// Execute command in container
    Exec {
        /// Container ID
        id: String,
        /// Command to execute
        command: Vec<String>,
    },
    /// Show an LXC container's settings and generated config (`pct config`)
    Config { id: String },
    /// Change an LXC container's settings (`pct set`)
    Set {
        id: String,
        #[arg(long)]
        memory: Option<u64>,
        #[arg(long)]
        cpus: Option<u32>,
        #[arg(long)]
        swap: Option<u64>,
        /// CPU cap in cores (e.g. 0.5)
        #[arg(long)]
        cpu_limit: Option<f64>,
        #[arg(long)]
        hostname: Option<String>,
        /// Replace the NICs: repeat --net name=eth0,bridge=vmbr0,tag=20,ip=dhcp
        #[arg(long = "net")]
        nets: Vec<String>,
        /// Replace the mount points: repeat --mp mp=/srv,source=/host/dir[,ro=1]
        #[arg(long = "mp")]
        mounts: Vec<String>,
        /// nesting=1,keyctl=1,fuse=1
        #[arg(long)]
        features: Option<String>,
        #[arg(long)]
        onboot: Option<bool>,
    },
    /// Grow an LXC container's root disk (`pct resize`)
    Resize {
        id: String,
        /// New size in GB
        disk_gb: u64,
    },
    /// Take a snapshot of an LXC container (`pct snapshot`)
    Snapshot {
        id: String,
        name: String,
        #[arg(long)]
        comment: Option<String>,
    },
    /// List an LXC container's snapshots (`pct listsnapshot`)
    Snapshots { id: String },
    /// Roll back to a snapshot (`pct rollback`)
    Rollback { id: String, name: String },
    /// Delete a snapshot (`pct delsnapshot`)
    DelSnapshot { id: String, name: String },
    /// Full clone of a container (`pct clone --full`)
    Clone { id: String, target: String },
    /// LXC templates (`pveam`)
    Template {
        #[command(subcommand)]
        command: TemplateCommands,
    },
}

/// LXC options for `container create --runtime lxc`.
#[derive(clap::Args, Debug, Default)]
pub struct LxcCreateArgs {
    /// Run privileged (no user namespace); default is unprivileged
    #[arg(long)]
    pub privileged: bool,
    /// Root disk size in GB (ext4 image; default: directory, no limit)
    #[arg(long)]
    pub disk: Option<u64>,
    /// Swap in MB
    #[arg(long, default_value_t = 0)]
    pub swap: u64,
    /// CPU cap in cores (e.g. 0.5)
    #[arg(long)]
    pub cpu_limit: Option<f64>,
    #[arg(long)]
    pub hostname: Option<String>,
    /// NIC, repeatable: name=eth0,bridge=vmbr0,tag=20,ip=dhcp|10.0.0.5/24,gw=10.0.0.1
    #[arg(long = "net")]
    pub nets: Vec<String>,
    /// Mount point, repeatable: mp=/srv,source=/host/dir[,ro=1] or mp=/data
    #[arg(long = "mp")]
    pub mounts: Vec<String>,
    /// nesting=1,keyctl=1,fuse=1
    #[arg(long)]
    pub features: Option<String>,
    /// Start when the host boots
    #[arg(long)]
    pub onboot: bool,
    /// DNS server(s)
    #[arg(long)]
    pub nameserver: Option<String>,
    /// Root SSH public key, repeatable
    #[arg(long = "ssh-key")]
    pub ssh_keys: Vec<String>,
}

#[derive(Subcommand)]
enum TemplateCommands {
    /// Downloaded templates (`pveam list`)
    List,
    /// Templates on images.linuxcontainers.org (`pveam available`)
    Available {
        #[arg(long)]
        distro: Option<String>,
        /// amd64, arm64, ... or "all" (default: this host's)
        #[arg(long)]
        arch: Option<String>,
    },
    /// Download a template: distro/release[/variant] (`pveam download`)
    Download { template: String },
    /// Delete a downloaded template (distro/release/arch/variant)
    Delete { id: String },
}

#[derive(Subcommand)]
enum SnapshotCommands {
    /// List snapshots for a VM
    List {
        /// VM ID
        vm_id: String,
    },
    /// Show snapshot details
    Show {
        /// VM ID
        vm_id: String,
        /// Snapshot ID
        snapshot_id: String,
    },
    /// Create a snapshot
    Create {
        /// VM ID
        vm_id: String,
        /// Snapshot name
        #[arg(short, long)]
        name: String,
        /// Description
        #[arg(short, long)]
        description: Option<String>,
        /// Include memory (for running VMs)
        #[arg(short = 'm', long)]
        include_memory: bool,
    },
    /// Restore a snapshot
    Restore {
        /// VM ID
        vm_id: String,
        /// Snapshot ID
        snapshot_id: String,
    },
    /// Delete a snapshot
    Delete {
        /// VM ID
        vm_id: String,
        /// Snapshot ID
        snapshot_id: String,
    },
    /// Show snapshot tree
    Tree {
        /// VM ID
        vm_id: String,
    },
}

#[derive(Subcommand)]
enum CloneCommands {
    /// Clone a VM
    Create {
        /// Source VM ID
        vm_id: String,
        /// New VM name
        #[arg(short, long)]
        name: String,
        /// Full clone: an independent copy of the disk (the default)
        #[arg(short, long, conflicts_with = "linked")]
        full: bool,
        /// Linked clone: a qcow2 overlay on the source VM's disk (the
        /// source can't be deleted while the clone exists)
        #[arg(long)]
        linked: bool,
        /// Start after clone
        #[arg(short, long)]
        start: bool,
    },
    /// List clone jobs
    List,
    /// Show clone job status
    Status {
        /// Job ID
        job_id: String,
    },
    /// Cancel a clone job
    Cancel {
        /// Job ID
        job_id: String,
    },
}

#[derive(Subcommand)]
enum ReplicationCommands {
    /// List replication jobs
    List,
    /// Show replication job details
    Show { id: String },
    /// Create replication job
    Create {
        /// Source VM ID
        vm_id: String,
        /// Target node
        #[arg(short, long)]
        target_node: String,
        /// Schedule (hourly, daily, weekly, manual)
        #[arg(short, long, default_value = "daily")]
        schedule: String,
    },
    /// Execute replication job now
    Execute { id: String },
    /// Delete replication job
    Delete { id: String },
    /// Show replication status
    Status { id: String },
}

#[derive(Subcommand)]
pub enum NasCommands {
    // Health
    /// Show NAS health status
    Health,

    // Shares
    /// List NAS shares
    ShareList,
    /// Create a NAS share
    ShareCreate {
        /// Share name
        #[arg(short, long)]
        name: String,
        /// Filesystem path
        #[arg(short, long)]
        path: String,
        /// Enable SMB protocol
        #[arg(long)]
        smb: bool,
        /// Enable NFS protocol
        #[arg(long)]
        nfs: bool,
    },
    /// Delete a NAS share
    ShareDelete {
        /// Share ID
        id: String,
    },
    /// Enable a NAS share
    ShareEnable {
        /// Share ID
        id: String,
    },
    /// Disable a NAS share
    ShareDisable {
        /// Share ID
        id: String,
    },

    // Users
    /// List NAS users
    UserList,
    /// Create a NAS user
    UserCreate {
        /// Username
        #[arg(short, long)]
        username: String,
        /// Password
        #[arg(short, long)]
        password: String,
        /// Full name
        #[arg(short, long)]
        full_name: Option<String>,
    },
    /// Delete a NAS user
    UserDelete {
        /// User ID
        id: String,
    },
    /// Set NAS user password
    UserPassword {
        /// User ID
        id: String,
        /// New password
        #[arg(short, long)]
        password: String,
    },

    // Groups
    /// List NAS groups
    GroupList,
    /// Create a NAS group
    GroupCreate {
        /// Group name
        #[arg(short, long)]
        name: String,
        /// Description
        #[arg(short, long)]
        description: Option<String>,
    },
    /// Delete a NAS group
    GroupDelete {
        /// Group ID
        id: String,
    },

    // Storage Pools
    /// List NAS storage pools
    PoolList,
    /// Show NAS pool details
    PoolShow {
        /// Pool ID
        id: String,
    },
    /// Start pool scrub
    PoolScrub {
        /// Pool ID
        id: String,
    },

    // Snapshots
    /// List dataset snapshots
    SnapshotList {
        /// Dataset ID
        dataset_id: String,
    },
    /// Create a snapshot
    SnapshotCreate {
        /// Dataset ID
        dataset_id: String,
        /// Snapshot name
        #[arg(short, long)]
        name: String,
    },
    /// Delete a snapshot
    SnapshotDelete {
        /// Snapshot ID
        id: String,
    },
    /// Rollback to a snapshot
    SnapshotRollback {
        /// Snapshot ID
        id: String,
    },

    // Services
    /// List NAS services
    ServiceList,
    /// Start a NAS service
    ServiceStart {
        /// Service name (smbd, nfsd, netatalk, etc.)
        name: String,
    },
    /// Stop a NAS service
    ServiceStop {
        /// Service name
        name: String,
    },
    /// Restart a NAS service
    ServiceRestart {
        /// Service name
        name: String,
    },

    // SMB
    /// Show SMB connections
    SmbStatus,

    // NFS
    /// List NFS clients
    NfsClients,

    // iSCSI
    /// List iSCSI targets
    IscsiList,

    // S3
    /// Show S3 gateway status
    S3Status,
    /// List S3 buckets
    S3Buckets,

    // Directory Services - LDAP
    /// Show LDAP directory status
    LdapStatus,
    /// Configure LDAP directory server
    LdapConfigure {
        /// LDAP server URI (e.g., ldap://ldap.example.com)
        #[arg(short, long)]
        uri: String,
        /// Base DN (e.g., dc=example,dc=com)
        #[arg(short, long)]
        base_dn: String,
        /// Bind DN for authentication
        #[arg(long)]
        bind_dn: Option<String>,
        /// Bind password
        #[arg(long)]
        bind_password: Option<String>,
    },
    /// Sync users from LDAP
    LdapSync,
    /// Search LDAP users
    LdapSearchUsers {
        /// Search filter
        #[arg(short, long)]
        filter: String,
    },
    /// Search LDAP groups
    LdapSearchGroups {
        /// Search filter
        #[arg(short, long)]
        filter: String,
    },
    /// Test the connection to an LDAP server (host name, `ldap://host:port` or an address)
    LdapTest {
        /// LDAP server to test
        host: String,
        /// Port (default 389)
        #[arg(long)]
        port: Option<u16>,
    },

    // Directory Services - Kerberos
    /// Show Kerberos status
    KerberosStatus,
    /// Configure Kerberos
    KerberosConfigure {
        /// Default realm
        #[arg(short, long)]
        realm: String,
        /// KDC server
        #[arg(short, long)]
        kdc: String,
        /// Admin server
        #[arg(long)]
        admin_server: Option<String>,
    },
    /// Obtain Kerberos ticket
    KerberosKinit {
        /// Principal name
        #[arg(short, long)]
        principal: String,
        /// Use keytab instead of password
        #[arg(long)]
        keytab: Option<String>,
    },
    /// List Kerberos tickets
    KerberosKlist,
    /// Destroy Kerberos tickets
    KerberosKdestroy,
    /// List keytab entries
    KerberosKeytabList {
        /// Keytab file path
        #[arg(short, long)]
        keytab: Option<String>,
    },
    /// Create keytab entry
    KerberosKeytabCreate {
        /// Principal name
        #[arg(short, long)]
        principal: String,
        /// Keytab file path
        #[arg(short, long)]
        keytab: Option<String>,
    },

    // Directory Services - Active Directory
    /// Show AD join status
    AdStatus,
    /// Join Active Directory domain
    AdJoin {
        /// AD domain (e.g., CORP.EXAMPLE.COM)
        #[arg(short, long)]
        domain: String,
        /// Admin username
        #[arg(short, long)]
        username: String,
        /// Computer OU path (optional)
        #[arg(long)]
        ou: Option<String>,
        /// Register DNS record
        #[arg(long)]
        register_dns: bool,
    },
    /// Leave Active Directory domain
    AdLeave {
        /// Admin username
        #[arg(short, long)]
        username: String,
    },
    /// List AD users
    AdUsers,
    /// List AD groups
    AdGroups,
    /// Show user's AD groups
    AdUserGroups {
        /// Username
        username: String,
    },
    /// Test AD trust relationship
    AdTestTrust,
    /// Ping domain controller
    AdPingDc,
    /// Verify AD join prerequisites
    AdVerifyPrereqs {
        /// AD domain
        #[arg(short, long)]
        domain: String,
    },

    // Scheduler Commands
    /// Show scheduler status
    SchedulerStatus,
    /// List scheduled jobs
    JobList,
    /// Show scheduled job details
    JobShow {
        /// Job ID
        id: String,
    },
    /// Create a scheduled job
    JobCreate {
        /// Job name
        #[arg(short, long)]
        name: String,
        /// Job type (snapshot, retention, replication, scrub, health_check, quota_check, smart_check)
        #[arg(short = 't', long)]
        job_type: String,
        /// Cron schedule expression
        #[arg(short, long)]
        schedule: String,
        /// Dataset path (for snapshot/retention jobs)
        #[arg(long)]
        dataset: Option<String>,
        /// Pool name (for scrub jobs)
        #[arg(long)]
        pool: Option<String>,
        /// Task ID (for replication jobs)
        #[arg(long)]
        task_id: Option<String>,
        /// Number of snapshots to keep (for retention jobs)
        #[arg(long)]
        keep_count: Option<usize>,
    },
    /// Delete a scheduled job
    JobDelete {
        /// Job ID
        id: String,
    },
    /// Run a scheduled job immediately
    JobRun {
        /// Job ID
        id: String,
    },
    /// Pause a scheduled job
    JobPause {
        /// Job ID
        id: String,
    },
    /// Resume a paused scheduled job
    JobResume {
        /// Job ID
        id: String,
    },
    /// Show job execution history
    JobHistory {
        /// Job ID
        id: String,
    },
}

use commands::auth::AuthCommands;

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();

    // `horcrux version` is local: no login, no manager needed
    if let Commands::Version = &cli.command {
        return commands::platform::print_version(&cli.output);
    }

    // `horcrux doctor` runs on the node itself and must work with the API down: no login, no client
    if let Commands::Doctor { args } = &cli.command {
        std::process::exit(commands::doctor::run(args));
    }

    // `role` works on this machine only (no manager, no login): it must also work on a host whose manager is not running.
    if let Commands::Role { command } = &cli.command {
        return commands::role::run(command);
    }

    if let Commands::Policy { command } = &cli.command {
        return commands::policy::run(command);
    }
    // `measured` works on this machine only (TPM and ZFS are local), like `role`
    if let Commands::Measured { args } = &cli.command {
        std::process::exit(horcrux_measured::cli::main_with(args.clone()));
    }
    // `netvm` works on this machine only, like `role`
    if let Commands::Netvm { command } = &cli.command {
        return commands::netvm::run(command);
    }

    if let Commands::Svcvm { command } = &cli.command {
        return commands::svcvm::run(command);
    }

    // Host-local commands: root on the node, no API and no login.
    match &cli.command {
        Commands::Config {
            command:
                ConfigCommands::Merge {
                    dry_run,
                    revert,
                    status,
                    json,
                },
        } => return commands::update::config_merge(*dry_run, *revert, *status, *json),
        Commands::Update { no_config_merge } => return commands::update::update(*no_config_merge),
        Commands::Updates { command } => {
            return match command {
                None => commands::update::updates_status(false),
                Some(UpdatesCommands::Status { json }) => commands::update::updates_status(*json),
                Some(UpdatesCommands::Set { track, updates }) => {
                    commands::update::updates_set(track.as_deref(), updates.as_deref())
                }
                Some(UpdatesCommands::Check) => commands::update::updates_check(),
            }
        }
        _ => {}
    }

    // Load config
    let mut config = config::Config::load().unwrap_or_default();

    // Initialize API client
    let ca_cert = cli.ca_cert.clone().or_else(|| {
        let local = std::path::PathBuf::from("/etc/horcrux/ssl/ca.pem");
        std::fs::File::open(&local).is_ok().then_some(local)
    });
    let api_key = resolve_api_key(cli.api_key.as_deref(), cli.api_key_file.as_deref())?;
    // Root on the manager's host: the local admin socket, no login (so recovery
    // never depends on a cached token that has expired). The socket serves the
    // whole API (one route table with HTTPS); only `auth` is about the login
    // itself and so stays on HTTPS.
    let served = !matches!(cli.command, Commands::Auth { .. });
    let sock = std::path::Path::new(api::LOCAL_ADMIN_SOCKET);
    let use_socket = api::prefer_local_socket(
        std::env::var_os("HORCRUX_SERVER").is_some() || cli.server != "https://localhost",
        api_key.is_some(),
        api::running_as_root(),
        tokio::net::UnixStream::connect(sock).await.is_ok(),
        served,
        std::env::var_os("HORCRUX_NO_LOCAL_SOCKET").is_some(),
    );
    let api_client = if use_socket {
        api::ApiClient::with_unix_socket(sock)?
    } else {
        api::ApiClient::with_tls(&cli.server, ca_cert.as_deref(), cli.insecure)?
    };

    // Load token from config if available (not needed on the local socket)
    if let (false, Some(token)) = (use_socket, &config.token) {
        api_client.set_token(token.clone()).await;
    }
    // A service account's API key beats a stored login token.
    if let Some(key) = api_key {
        api_client.set_token(key).await;
    }

    // Execute command
    match cli.command {
        Commands::Datastore { command } => {
            commands::datastore::run(command, &api_client, &cli.output).await?
        }
        Commands::Api { command } => {
            commands::shell::run(command, &api_client, &cli.output).await?
        }
        Commands::Ceph { command } => {
            commands::platform::handle_ceph(command, &api_client, &cli.output).await?
        }
        Commands::Kernel { command } => {
            commands::platform::handle_kernel(command, &api_client, &cli.output).await?
        }
        Commands::Doctor { .. } => unreachable!("handled before the API client is built"),
        Commands::Version => unreachable!("handled before the API client is built"),
        Commands::Versions => commands::platform::handle_versions(&api_client, &cli.output).await?,
        Commands::Role { .. } => unreachable!("handled before the API client is built"),
        Commands::Policy { .. } => unreachable!("handled before the API client is built"),
        Commands::Netvm { .. } => unreachable!("handled before the API client is built"),
        Commands::Measured { .. } => unreachable!("handled before the API client is built"),
        Commands::Svcvm { .. } => unreachable!("handled before the API client is built"),
        Commands::Power { command } => {
            commands::power::handle_power_command(command, &api_client, &cli.output).await?
        }
        Commands::Import { command } => {
            commands::import::handle_import_command(command, &api_client, &cli.output).await?
        }
        Commands::Domain { command } => {
            commands::domain::run(command, &api_client, &cli.output).await?
        }
        Commands::Sandbox { command } => {
            commands::sandbox::run(command, &api_client, &cli.output).await?
        }
        Commands::Vm { command } => {
            commands::vm::handle_vm_command(command, &api_client, &cli.output).await?
        }
        Commands::Storage { command } => {
            commands::storage::handle_storage_command(command, &api_client, &cli.output).await?
        }
        Commands::Backup { command } => {
            commands::backup::handle_backup_command(command, &api_client, &cli.output).await?
        }
        Commands::Node { command } => {
            commands::node::handle_node_command(command, &api_client, &cli.output).await?
        }
        Commands::Cluster { command } => {
            commands::cluster::handle_cluster_command(command, &api_client, &cli.output).await?
        }
        Commands::User { command } => {
            commands::user::handle_user_command(command, &api_client, &cli.output).await?
        }
        Commands::Ha { command } => {
            commands::ha::handle_ha_command(command, &api_client, &cli.output).await?
        }
        Commands::Migrate {
            vm_id,
            target_node,
            migration_type,
        } => {
            commands::migrate::handle_migrate_command(
                &vm_id,
                &target_node,
                &migration_type,
                &api_client,
            )
            .await?
        }
        Commands::Console { vm_id, serial } => {
            commands::console::handle_console_command(&vm_id, serial, &api_client).await?
        }
        Commands::Monitor { command } => {
            commands::monitor::handle_monitor_command(command, &api_client, &cli.output).await?
        }
        Commands::Audit { command } => {
            commands::audit::handle_audit_command(command, &api_client, &cli.output).await?
        }
        Commands::Auth { command } => {
            commands::auth::handle_auth_command(command, &api_client, &mut config).await?
        }
        Commands::Container { command } => {
            commands::container::handle_container_command(command, &api_client, &cli.output).await?
        }
        Commands::Snapshot { command } => {
            commands::snapshot::handle_snapshot_command(command, &api_client, &cli.output).await?
        }
        Commands::Clone { command } => {
            commands::clone::handle_clone_command(command, &api_client, &cli.output).await?
        }
        Commands::Replication { command } => {
            commands::replication::handle_replication_command(command, &api_client, &cli.output)
                .await?
        }
        Commands::Nas { command } => {
            commands::nas::handle_nas_command(command, &api_client, &cli.output).await?
        }
        Commands::Plan { file, prune } => {
            commands::declarative::plan(&api_client, &file, prune).await?
        }
        Commands::Apply {
            file,
            prune,
            dry_run,
        } => commands::declarative::apply(&api_client, &file, prune, dry_run).await?,
        Commands::Export { file } => {
            commands::declarative::export(&api_client, file.as_deref()).await?
        }
        Commands::Config { .. } | Commands::Update { .. } | Commands::Updates { .. } => {
            unreachable!("handled above")
        }
        Commands::Completions { shell } => {
            generate_completions(shell);
        }
    }

    Ok(())
}

/// Generate shell completions
fn generate_completions(shell: clap_complete::Shell) {
    use clap::CommandFactory;
    use clap_complete::generate;
    use std::io;

    let mut cmd = Cli::command();
    let name = cmd.get_name().to_string();

    generate(shell, &mut cmd, name, &mut io::stdout());
}

/// The API key from `--api-key` or the first line of `--api-key-file`.
fn resolve_api_key(
    key: Option<&str>,
    file: Option<&std::path::Path>,
) -> anyhow::Result<Option<String>> {
    if let Some(k) = key.map(str::trim).filter(|k| !k.is_empty()) {
        return Ok(Some(k.to_string()));
    }
    let Some(path) = file else {
        return Ok(None);
    };
    let text = std::fs::read_to_string(path)
        .map_err(|e| anyhow::anyhow!("reading API key file {}: {}", path.display(), e))?;
    let k = text.lines().next().unwrap_or("").trim();
    if k.is_empty() {
        anyhow::bail!("API key file {} is empty", path.display());
    }
    Ok(Some(k.to_string()))
}

#[cfg(test)]
mod cli_tests {
    use super::*;

    #[test]
    fn api_key_comes_from_the_flag_or_the_first_line_of_a_file() {
        assert_eq!(resolve_api_key(None, None).unwrap(), None);
        assert_eq!(
            resolve_api_key(Some(" hx_abc "), None).unwrap().as_deref(),
            Some("hx_abc")
        );
        let dir = std::env::temp_dir().join(format!("hx-cli-key-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("key");
        std::fs::write(&f, "hx_fromfile\nignored\n").unwrap();
        // the flag wins over the file
        assert_eq!(
            resolve_api_key(Some("hx_flag"), Some(&f))
                .unwrap()
                .as_deref(),
            Some("hx_flag")
        );
        assert_eq!(
            resolve_api_key(None, Some(&f)).unwrap().as_deref(),
            Some("hx_fromfile")
        );
        std::fs::write(&f, "\n").unwrap();
        assert!(resolve_api_key(None, Some(&f)).is_err());
        assert!(resolve_api_key(None, Some(&dir.join("missing"))).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn vm_exec_and_reset_parse() {
        let c = Cli::try_parse_from([
            "horcrux", "vm", "exec", "101", "-t", "9", "-e", "A=1", "--stdin", "-", "--",
            "/bin/sh", "-c", "echo hi",
        ])
        .unwrap();
        match c.command {
            Commands::Vm {
                command:
                    VmCommands::Exec {
                        id,
                        timeout,
                        env,
                        stdin,
                        command,
                    },
            } => {
                assert_eq!((id.as_str(), timeout), ("101", Some(9)));
                assert_eq!(env, vec!["A=1".to_string()]);
                assert_eq!(stdin.as_deref(), Some("-"));
                assert_eq!(command, vec!["/bin/sh", "-c", "echo hi"]);
            }
            _ => panic!("not vm exec"),
        }
        // a command is required
        assert!(Cli::try_parse_from(["horcrux", "vm", "exec", "101"]).is_err());
        assert!(Cli::try_parse_from(["horcrux", "vm", "reset", "101"]).is_ok());
    }

    /// `HORCRUX_INSECURE=1` used to be refused ("invalid value '1' for
    /// '--insecure' [possible values: true, false]"). Env access is
    /// process-wide, so every case runs in this one test.
    #[test]
    fn insecure_flag_and_env_accept_boolish_values() {
        let parse = || Cli::try_parse_from(["horcrux", "vm", "list"]).map(|c| c.insecure);
        std::env::remove_var("HORCRUX_INSECURE");
        assert!(!parse().unwrap());
        for (v, want) in [
            ("1", true),
            ("yes", true),
            ("true", true),
            ("on", true),
            ("0", false),
            ("no", false),
            ("false", false),
            ("off", false),
        ] {
            std::env::set_var("HORCRUX_INSECURE", v);
            assert_eq!(parse().unwrap(), want, "HORCRUX_INSECURE={v}");
        }
        std::env::remove_var("HORCRUX_INSECURE");
        assert!(
            Cli::try_parse_from(["horcrux", "--insecure", "vm", "list"])
                .unwrap()
                .insecure
        );
    }
}
