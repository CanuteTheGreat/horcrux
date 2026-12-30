//! Database migrations
use horcrux_common::Result;
use sqlx::SqlitePool;

pub async fn run_migrations(pool: &SqlitePool) -> Result<()> {
    run_migrations_until(pool, None).await
}

/// The migration runner's state: the pool, and (tests only) the name of the
/// first migration NOT to run, which builds the database of an older release.
struct Runner<'a> {
    pool: &'a SqlitePool,
    stop_before: Option<&'a str>,
}

/// Run the migrations; with `stop_before` only those before the named one
/// (the database as an older release left it).
pub async fn run_migrations_until(pool: &SqlitePool, stop_before: Option<&str>) -> Result<()> {
    let runner = Runner { pool, stop_before };
    let pool = &runner;
    // Create migrations table
    sqlx::query(
        "CREATE TABLE IF NOT EXISTS migrations (
            id INTEGER PRIMARY KEY,
            name TEXT NOT NULL UNIQUE,
            executed_at TIMESTAMP DEFAULT CURRENT_TIMESTAMP
        )",
    )
    .execute(pool.pool)
    .await
    .map_err(|e| {
        horcrux_common::Error::System(format!("Failed to create migrations table: {}", e))
    })?;

    // Run migrations in order
    run_migration(pool, "001_create_vms_table", MIGRATION_001_CREATE_VMS).await?;
    run_migration(pool, "002_create_users_table", MIGRATION_002_CREATE_USERS).await?;
    run_migration(
        pool,
        "003_create_sessions_table",
        MIGRATION_003_CREATE_SESSIONS,
    )
    .await?;
    run_migration(
        pool,
        "004_create_audit_logs_table",
        MIGRATION_004_CREATE_AUDIT_LOGS,
    )
    .await?;
    run_migration(
        pool,
        "005_create_storage_pools_table",
        MIGRATION_005_CREATE_STORAGE_POOLS,
    )
    .await?;
    run_migration(
        pool,
        "006_create_backups_table",
        MIGRATION_006_CREATE_BACKUPS,
    )
    .await?;
    run_migration(
        pool,
        "007_create_cluster_nodes_table",
        MIGRATION_007_CREATE_CLUSTER_NODES,
    )
    .await?;
    run_migration(
        pool,
        "008_create_api_keys_table",
        MIGRATION_008_CREATE_API_KEYS,
    )
    .await?;
    run_migration(
        pool,
        "009_create_k8s_clusters_table",
        MIGRATION_009_CREATE_K8S_CLUSTERS,
    )
    .await?;
    run_migration(
        pool,
        "010_create_k8s_helm_repos_table",
        MIGRATION_010_CREATE_K8S_HELM_REPOS,
    )
    .await?;

    // NAS migrations (011-019)
    #[cfg(feature = "nas")]
    {
        run_migration(
            pool,
            "011_create_nas_shares_table",
            MIGRATION_011_CREATE_NAS_SHARES,
        )
        .await?;
        run_migration(
            pool,
            "012_create_nas_users_table",
            MIGRATION_012_CREATE_NAS_USERS,
        )
        .await?;
        run_migration(
            pool,
            "013_create_nas_groups_table",
            MIGRATION_013_CREATE_NAS_GROUPS,
        )
        .await?;
        run_migration(
            pool,
            "014_create_nas_pools_table",
            MIGRATION_014_CREATE_NAS_POOLS,
        )
        .await?;
        run_migration(
            pool,
            "015_create_nas_snapshots_table",
            MIGRATION_015_CREATE_NAS_SNAPSHOTS,
        )
        .await?;
        run_migration(
            pool,
            "016_create_nas_replication_table",
            MIGRATION_016_CREATE_NAS_REPLICATION,
        )
        .await?;
        run_migration(
            pool,
            "017_create_nas_iscsi_table",
            MIGRATION_017_CREATE_NAS_ISCSI,
        )
        .await?;
        run_migration(pool, "018_create_nas_s3_table", MIGRATION_018_CREATE_NAS_S3).await?;
        run_migration(
            pool,
            "019_create_nas_scheduler_table",
            MIGRATION_019_CREATE_NAS_SCHEDULER,
        )
        .await?;
    }

    run_migration(
        pool,
        "020_create_container_stacks_table",
        MIGRATION_020_CREATE_CONTAINER_STACKS,
    )
    .await?;

    // VM disk list (JSON array of VmDisk). It used to be dropped on write and
    // returned as [] on read, so every DB-backed lookup lost the VM's disk
    // (templates, backups and clones all failed with "VM has no disk").
    run_migration(pool, "021_add_vm_disks_column", MIGRATION_021_ADD_VM_DISKS).await?;
    // Durable copy of manager-owned configuration (storage pools, firewall,
    // HA, templates, alerts, replication, snapshot schedules, cluster nodes,
    // backup jobs + catalog) - see db/config_store.rs. Before this, all of it
    // lived only in memory and was lost on every restart.
    run_migration(
        pool,
        "022_create_config_objects_table",
        MIGRATION_022_CREATE_CONFIG_OBJECTS,
    )
    .await?;

    // Monitoring > Notifications channels (email/Slack/Teams/Discord/
    // PagerDuty/webhook), see notification_channels.rs.
    run_migration(
        pool,
        "023_create_notification_channels_table",
        MIGRATION_023_CREATE_NOTIFICATION_CHANNELS,
    )
    .await?;

    // Per-VM display settings (JSON VmDisplay: protocol / video / sound).
    run_migration(
        pool,
        "024_add_vm_display_column",
        MIGRATION_024_ADD_VM_DISPLAY,
    )
    .await?;

    // Access control (lane C): persisted roles, groups, ACLs, realms, second
    // factors and login challenges. Before this, roles lived only in an
    // in-memory map and nothing enforced them.
    run_migration(
        pool,
        "025_auth_access_control",
        MIGRATION_025_AUTH_ACCESS_CONTROL,
    )
    .await?;

    // Per-VM hardware (JSON VmHardware: network cards, CD-ROM ISO, boot
    // order). QEMU VMs had no NIC and no way to boot an installer before.
    run_migration(
        pool,
        "026_add_vm_hardware_column",
        MIGRATION_026_ADD_VM_HARDWARE,
    )
    .await?;

    // Disk buses became configurable: every disk recorded so far was
    // started with a plain `-drive file=...` (QEMU's default interface,
    // IDE on x86) whatever its stored disk_type said ("virtio"), so mark
    // them "default" - their guests keep finding their disks where the
    // installer put them. Cache modes were never applied either.
    run_migration(
        pool,
        "027_vm_disks_legacy_bus",
        MIGRATION_027_VM_DISKS_LEGACY_BUS,
    )
    .await?;
    // nas_shares (011) never had the owner_user column the share handlers read
    // and write, so creating a share failed with "table nas_shares has no
    // column named owner_user" and listing one returned nothing.
    #[cfg(feature = "nas")]
    run_migration(
        pool,
        "028_nas_shares_owner_user",
        MIGRATION_028_NAS_SHARES_OWNER_USER,
    )
    .await?;

    // Notification matchers (routing trees from alerts/events to channels),
    // see notification_matchers.rs.
    run_migration(
        pool,
        "029_create_notification_matchers_table",
        MIGRATION_029_CREATE_NOTIFICATION_MATCHERS,
    )
    .await?;

    // Per-user UI preferences (GET/PUT /api/auth/me/prefs).
    run_migration(
        pool,
        "030_create_user_prefs_table",
        MIGRATION_030_CREATE_USER_PREFS,
    )
    .await?;

    // Run-time settings store (crate::settings).
    run_migration(
        pool,
        "031_create_settings_tables",
        MIGRATION_031_CREATE_SETTINGS,
    )
    .await?;

    // NAS snapshot policies and replication tasks: the handlers selected
    // columns that 015/016 never created (dataset, target_host, ...), so
    // nothing could be created or listed. These add what the finished feature
    // needs and its last result; additive, so existing databases keep their
    // rows and a release before this one still runs on a database after it.
    #[cfg(feature = "nas")]
    run_migration(
        pool,
        "032_nas_snapshot_policy_run_state",
        MIGRATION_032_NAS_SNAPSHOT_POLICY_RUN_STATE,
    )
    .await?;
    #[cfg(feature = "nas")]
    run_migration(
        pool,
        "033_nas_replication_run_state",
        MIGRATION_033_NAS_REPLICATION_RUN_STATE,
    )
    .await?;
    // The old NAS job scheduler (019) stored jobs and never ran one; the snapshot
    // policies and replication tasks above are the feature that does. Its snapshot
    // and replication jobs move there (switched off: the old rows never held a
    // dataset), then its tables go.
    #[cfg(feature = "nas")]
    run_migration(
        pool,
        "034_retire_nas_scheduler",
        MIGRATION_034_RETIRE_NAS_SCHEDULER,
    )
    .await?;

    Ok(())
}

async fn run_migration(runner: &Runner<'_>, name: &str, sql: &'static str) -> Result<()> {
    use sqlx::Row;

    if runner.stop_before == Some(name) || runner.stop_before.is_some_and(|stop| stop < name) {
        return Ok(());
    }
    let pool = runner.pool;

    // Check if migration already ran
    let row = sqlx::query("SELECT COUNT(*) as count FROM migrations WHERE name = ?")
        .bind(name)
        .fetch_one(pool)
        .await
        .map_err(|e| horcrux_common::Error::System(format!("Migration check failed: {}", e)))?;

    let count: i64 = row.get("count");
    if count > 0 {
        tracing::debug!("Migration {} already applied", name);
        return Ok(());
    }

    tracing::info!("Running migration: {}", name);

    // One transaction: a crash between the statements of a migration (or
    // before it is recorded) must not leave half of it behind, because the
    // next start would run it again and fail on "duplicate column".
    //
    // BEGIN IMMEDIATE takes the write lock first (waiting for the busy timeout), and the check is
    // made again under it: two processes that open a fresh database together (the API and the
    // update-policy command) both saw "not applied" above, and the second one used to run the
    // migration a second time after the first had committed ("table vms already exists").
    let mut tx = pool
        .begin_with("BEGIN IMMEDIATE")
        .await
        .map_err(|e| horcrux_common::Error::System(format!("Migration {} failed: {}", name, e)))?;
    let again = sqlx::query("SELECT COUNT(*) as count FROM migrations WHERE name = ?")
        .bind(name)
        .fetch_one(&mut *tx)
        .await
        .map_err(|e| horcrux_common::Error::System(format!("Migration check failed: {}", e)))?;
    if again.get::<i64, _>("count") > 0 {
        tracing::debug!("Migration {} applied by another process meanwhile", name);
        return Ok(());
    }
    sqlx::query(sql)
        .execute(&mut *tx)
        .await
        .map_err(|e| horcrux_common::Error::System(format!("Migration {} failed: {}", name, e)))?;

    // Record migration
    sqlx::query("INSERT INTO migrations (name) VALUES (?)")
        .bind(name)
        .execute(&mut *tx)
        .await
        .map_err(|e| horcrux_common::Error::System(format!("Failed to record migration: {}", e)))?;
    tx.commit()
        .await
        .map_err(|e| horcrux_common::Error::System(format!("Migration {} failed: {}", name, e)))?;

    tracing::info!("Migration {} completed", name);

    Ok(())
}

const MIGRATION_001_CREATE_VMS: &str = "
CREATE TABLE vms (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    hypervisor TEXT NOT NULL,
    memory INTEGER NOT NULL,
    cpus INTEGER NOT NULL,
    disk_size INTEGER NOT NULL,
    status TEXT NOT NULL,
    architecture TEXT NOT NULL,
    created_at TIMESTAMP DEFAULT CURRENT_TIMESTAMP,
    updated_at TIMESTAMP DEFAULT CURRENT_TIMESTAMP
);

CREATE INDEX idx_vms_name ON vms(name);
CREATE INDEX idx_vms_status ON vms(status);
";

const MIGRATION_002_CREATE_USERS: &str = "
CREATE TABLE users (
    id TEXT PRIMARY KEY,
    username TEXT NOT NULL UNIQUE,
    password_hash TEXT NOT NULL,
    email TEXT,
    role TEXT NOT NULL,
    realm TEXT NOT NULL,
    enabled INTEGER NOT NULL DEFAULT 1,
    created_at TIMESTAMP DEFAULT CURRENT_TIMESTAMP,
    updated_at TIMESTAMP DEFAULT CURRENT_TIMESTAMP
);

CREATE INDEX idx_users_username ON users(username);
CREATE INDEX idx_users_role ON users(role);
";

const MIGRATION_003_CREATE_SESSIONS: &str = "
CREATE TABLE sessions (
    id TEXT PRIMARY KEY,
    user_id TEXT NOT NULL,
    expires_at INTEGER NOT NULL,
    created_at TIMESTAMP DEFAULT CURRENT_TIMESTAMP,
    FOREIGN KEY (user_id) REFERENCES users(id) ON DELETE CASCADE
);

CREATE INDEX idx_sessions_user ON sessions(user_id);
CREATE INDEX idx_sessions_expires ON sessions(expires_at);
";

const MIGRATION_004_CREATE_AUDIT_LOGS: &str = "
CREATE TABLE audit_logs (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    timestamp INTEGER NOT NULL,
    event_type TEXT NOT NULL,
    severity TEXT NOT NULL,
    user TEXT,
    source_ip TEXT,
    resource TEXT,
    action TEXT NOT NULL,
    result TEXT NOT NULL,
    details TEXT,
    session_id TEXT
);

CREATE INDEX idx_audit_timestamp ON audit_logs(timestamp);
CREATE INDEX idx_audit_event_type ON audit_logs(event_type);
CREATE INDEX idx_audit_user ON audit_logs(user);
CREATE INDEX idx_audit_severity ON audit_logs(severity);
";

const MIGRATION_005_CREATE_STORAGE_POOLS: &str = "
CREATE TABLE storage_pools (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL UNIQUE,
    storage_type TEXT NOT NULL,
    path TEXT NOT NULL,
    available INTEGER NOT NULL,
    total INTEGER NOT NULL,
    enabled INTEGER NOT NULL DEFAULT 1,
    created_at TIMESTAMP DEFAULT CURRENT_TIMESTAMP,
    updated_at TIMESTAMP DEFAULT CURRENT_TIMESTAMP
);

CREATE INDEX idx_storage_name ON storage_pools(name);
CREATE INDEX idx_storage_type ON storage_pools(storage_type);
";

const MIGRATION_006_CREATE_BACKUPS: &str = "
CREATE TABLE backups (
    id TEXT PRIMARY KEY,
    vm_id TEXT NOT NULL,
    vm_name TEXT NOT NULL,
    path TEXT NOT NULL,
    size INTEGER NOT NULL,
    mode TEXT NOT NULL,
    compression TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    FOREIGN KEY (vm_id) REFERENCES vms(id) ON DELETE CASCADE
);

CREATE INDEX idx_backups_vm ON backups(vm_id);
CREATE INDEX idx_backups_created ON backups(created_at);
";

const MIGRATION_007_CREATE_CLUSTER_NODES: &str = "
CREATE TABLE cluster_nodes (
    name TEXT PRIMARY KEY,
    address TEXT NOT NULL,
    architecture TEXT NOT NULL,
    total_memory INTEGER NOT NULL,
    total_cpus INTEGER NOT NULL,
    online INTEGER NOT NULL DEFAULT 1,
    created_at TIMESTAMP DEFAULT CURRENT_TIMESTAMP,
    updated_at TIMESTAMP DEFAULT CURRENT_TIMESTAMP
);

CREATE INDEX idx_nodes_online ON cluster_nodes(online);
CREATE INDEX idx_nodes_arch ON cluster_nodes(architecture);
";

const MIGRATION_008_CREATE_API_KEYS: &str = "
CREATE TABLE api_keys (
    id TEXT PRIMARY KEY,
    user_id TEXT NOT NULL,
    key_hash TEXT NOT NULL UNIQUE,
    name TEXT NOT NULL,
    expires_at INTEGER,
    enabled INTEGER NOT NULL DEFAULT 1,
    created_at TIMESTAMP DEFAULT CURRENT_TIMESTAMP,
    last_used_at TIMESTAMP,
    FOREIGN KEY (user_id) REFERENCES users(id) ON DELETE CASCADE
);

CREATE INDEX idx_api_keys_user ON api_keys(user_id);
CREATE INDEX idx_api_keys_hash ON api_keys(key_hash);
CREATE INDEX idx_api_keys_enabled ON api_keys(enabled);
";

const MIGRATION_009_CREATE_K8S_CLUSTERS: &str = "
CREATE TABLE k8s_clusters (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL UNIQUE,
    context TEXT NOT NULL,
    api_server TEXT NOT NULL,
    version TEXT,
    status TEXT NOT NULL DEFAULT 'disconnected',
    node_count INTEGER DEFAULT 0,
    provider TEXT NOT NULL DEFAULT 'external',
    kubeconfig_encrypted TEXT,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);

CREATE INDEX idx_k8s_clusters_name ON k8s_clusters(name);
CREATE INDEX idx_k8s_clusters_status ON k8s_clusters(status);
CREATE INDEX idx_k8s_clusters_provider ON k8s_clusters(provider);
";

const MIGRATION_010_CREATE_K8S_HELM_REPOS: &str = "
CREATE TABLE k8s_helm_repos (
    id TEXT PRIMARY KEY,
    cluster_id TEXT NOT NULL,
    name TEXT NOT NULL,
    url TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    FOREIGN KEY (cluster_id) REFERENCES k8s_clusters(id) ON DELETE CASCADE
);

CREATE INDEX idx_k8s_helm_repos_cluster ON k8s_helm_repos(cluster_id);
CREATE UNIQUE INDEX idx_k8s_helm_repos_name ON k8s_helm_repos(cluster_id, name);
";

// ============================================================================
// NAS Migrations
// ============================================================================

#[cfg(feature = "nas")]
const MIGRATION_011_CREATE_NAS_SHARES: &str = "
-- NAS Shares table
CREATE TABLE nas_shares (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL UNIQUE,
    path TEXT NOT NULL,
    description TEXT,
    enabled INTEGER NOT NULL DEFAULT 1,

    -- Protocol flags (which protocols export this share)
    smb_enabled INTEGER NOT NULL DEFAULT 0,
    nfs_enabled INTEGER NOT NULL DEFAULT 0,
    afp_enabled INTEGER NOT NULL DEFAULT 0,
    webdav_enabled INTEGER NOT NULL DEFAULT 0,
    ftp_enabled INTEGER NOT NULL DEFAULT 0,

    -- SMB configuration (JSON)
    smb_config TEXT,
    -- NFS configuration (JSON)
    nfs_config TEXT,
    -- AFP configuration (JSON)
    afp_config TEXT,
    -- WebDAV configuration (JSON)
    webdav_config TEXT,
    -- FTP configuration (JSON)
    ftp_config TEXT,

    -- Access control
    guest_access INTEGER NOT NULL DEFAULT 0,
    browseable INTEGER NOT NULL DEFAULT 1,
    read_only INTEGER NOT NULL DEFAULT 0,

    -- Quota
    quota_bytes INTEGER,

    -- ACLs (JSON array)
    acl TEXT,

    -- Pool/Dataset reference
    pool_id TEXT,
    dataset_path TEXT,

    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);

CREATE INDEX idx_nas_shares_name ON nas_shares(name);
CREATE INDEX idx_nas_shares_enabled ON nas_shares(enabled);
CREATE INDEX idx_nas_shares_pool ON nas_shares(pool_id);
";

#[cfg(feature = "nas")]
const MIGRATION_012_CREATE_NAS_USERS: &str = "
-- NAS Users table (separate from platform users)
CREATE TABLE nas_users (
    id TEXT PRIMARY KEY,
    username TEXT NOT NULL UNIQUE,

    -- Password hashes
    password_hash TEXT,           -- For PAM/local auth
    smb_password_hash TEXT,       -- NT hash for SMB

    -- User info
    full_name TEXT,
    email TEXT,
    shell TEXT DEFAULT '/sbin/nologin',
    home_directory TEXT,

    -- System user mapping
    uid INTEGER NOT NULL UNIQUE,
    primary_gid INTEGER NOT NULL,

    -- Status
    enabled INTEGER NOT NULL DEFAULT 1,
    locked INTEGER NOT NULL DEFAULT 0,

    -- Quota
    quota_bytes INTEGER,

    -- SSH authorized keys (JSON array)
    ssh_keys TEXT,

    -- External directory reference (LDAP DN, AD SID)
    external_id TEXT,
    external_source TEXT,         -- 'ldap', 'ad', 'local'

    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);

CREATE INDEX idx_nas_users_username ON nas_users(username);
CREATE INDEX idx_nas_users_uid ON nas_users(uid);
CREATE INDEX idx_nas_users_enabled ON nas_users(enabled);

-- NAS user group membership (many-to-many)
CREATE TABLE nas_user_groups (
    user_id TEXT NOT NULL,
    group_id TEXT NOT NULL,
    PRIMARY KEY (user_id, group_id),
    FOREIGN KEY (user_id) REFERENCES nas_users(id) ON DELETE CASCADE,
    FOREIGN KEY (group_id) REFERENCES nas_groups(id) ON DELETE CASCADE
);
";

#[cfg(feature = "nas")]
const MIGRATION_013_CREATE_NAS_GROUPS: &str = "
-- NAS Groups table
CREATE TABLE nas_groups (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL UNIQUE,
    description TEXT,

    -- System group mapping
    gid INTEGER NOT NULL UNIQUE,

    -- External directory reference
    external_id TEXT,
    external_source TEXT,

    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);

CREATE INDEX idx_nas_groups_name ON nas_groups(name);
CREATE INDEX idx_nas_groups_gid ON nas_groups(gid);
";

#[cfg(feature = "nas")]
const MIGRATION_014_CREATE_NAS_POOLS: &str = "
-- NAS Storage Pools table
CREATE TABLE nas_pools (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL UNIQUE,

    -- Pool type: zfs, btrfs, mdraid, lvm, directory
    pool_type TEXT NOT NULL,

    -- Health status
    health TEXT NOT NULL DEFAULT 'unknown',
    status TEXT NOT NULL DEFAULT 'unknown',

    -- Capacity (in bytes)
    total_bytes INTEGER NOT NULL DEFAULT 0,
    used_bytes INTEGER NOT NULL DEFAULT 0,
    available_bytes INTEGER NOT NULL DEFAULT 0,

    -- RAID configuration
    raid_level TEXT,

    -- Devices (JSON array)
    devices TEXT,

    -- Properties (JSON - compression, dedup, etc.)
    properties TEXT,

    -- Mount point
    mount_path TEXT,

    -- Scrub/check info
    last_scrub INTEGER,
    scrub_errors INTEGER DEFAULT 0,

    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);

CREATE INDEX idx_nas_pools_name ON nas_pools(name);
CREATE INDEX idx_nas_pools_type ON nas_pools(pool_type);
CREATE INDEX idx_nas_pools_health ON nas_pools(health);

-- NAS Datasets table
CREATE TABLE nas_datasets (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    full_path TEXT NOT NULL UNIQUE,
    pool_id TEXT NOT NULL,

    -- Dataset type: filesystem, volume
    dataset_type TEXT NOT NULL DEFAULT 'filesystem',

    -- Mount point
    mount_path TEXT,

    -- Capacity
    used_bytes INTEGER NOT NULL DEFAULT 0,
    referenced_bytes INTEGER NOT NULL DEFAULT 0,
    available_bytes INTEGER NOT NULL DEFAULT 0,

    -- Quotas
    quota_bytes INTEGER,
    refquota_bytes INTEGER,

    -- Properties
    compression TEXT,
    recordsize INTEGER,
    atime INTEGER DEFAULT 1,
    sync_mode TEXT DEFAULT 'standard',

    -- Extended properties (JSON)
    properties TEXT,

    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,

    FOREIGN KEY (pool_id) REFERENCES nas_pools(id) ON DELETE CASCADE
);

CREATE INDEX idx_nas_datasets_pool ON nas_datasets(pool_id);
CREATE INDEX idx_nas_datasets_path ON nas_datasets(full_path);
";

#[cfg(feature = "nas")]
const MIGRATION_015_CREATE_NAS_SNAPSHOTS: &str = "
-- NAS Snapshots table
CREATE TABLE nas_snapshots (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    full_name TEXT NOT NULL UNIQUE,

    -- Parent dataset/pool
    dataset_id TEXT,
    pool_id TEXT,

    -- Snapshot info
    used_bytes INTEGER NOT NULL DEFAULT 0,
    referenced_bytes INTEGER NOT NULL DEFAULT 0,

    -- Retention
    hold INTEGER NOT NULL DEFAULT 0,
    hold_tag TEXT,

    -- Auto-snapshot policy that created this
    policy TEXT,

    created_at INTEGER NOT NULL,

    FOREIGN KEY (dataset_id) REFERENCES nas_datasets(id) ON DELETE CASCADE,
    FOREIGN KEY (pool_id) REFERENCES nas_pools(id) ON DELETE CASCADE
);

CREATE INDEX idx_nas_snapshots_dataset ON nas_snapshots(dataset_id);
CREATE INDEX idx_nas_snapshots_pool ON nas_snapshots(pool_id);
CREATE INDEX idx_nas_snapshots_created ON nas_snapshots(created_at);
CREATE INDEX idx_nas_snapshots_policy ON nas_snapshots(policy);

-- Snapshot policies/schedules
CREATE TABLE nas_snapshot_policies (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL UNIQUE,

    -- What to snapshot (dataset path pattern)
    target_pattern TEXT NOT NULL,
    recursive INTEGER NOT NULL DEFAULT 1,

    -- Schedule (cron expression)
    schedule TEXT NOT NULL,

    -- Retention
    keep_count INTEGER NOT NULL DEFAULT 10,
    keep_days INTEGER,
    keep_weeks INTEGER,
    keep_months INTEGER,

    enabled INTEGER NOT NULL DEFAULT 1,

    -- Last run info
    last_run INTEGER,
    last_status TEXT,

    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);

CREATE INDEX idx_nas_snapshot_policies_enabled ON nas_snapshot_policies(enabled);
";

#[cfg(feature = "nas")]
const MIGRATION_016_CREATE_NAS_REPLICATION: &str = "
-- NAS Replication Tasks table
CREATE TABLE nas_replication_tasks (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL UNIQUE,

    -- Source
    source_dataset TEXT NOT NULL,
    source_host TEXT,             -- NULL = local

    -- Destination
    dest_dataset TEXT NOT NULL,
    dest_host TEXT,               -- NULL = local

    -- Transport: ssh, local, netcat
    transport TEXT NOT NULL DEFAULT 'ssh',
    ssh_key_id TEXT,
    ssh_port INTEGER DEFAULT 22,

    -- Replication type: full, incremental
    replication_type TEXT NOT NULL DEFAULT 'incremental',
    recursive INTEGER NOT NULL DEFAULT 1,

    -- Options
    compressed INTEGER NOT NULL DEFAULT 1,
    rate_limit_kbps INTEGER,

    -- Schedule (cron expression)
    schedule TEXT,

    -- Retention policy for dest (JSON)
    retention_policy TEXT,

    enabled INTEGER NOT NULL DEFAULT 1,

    -- Last run info
    last_run INTEGER,
    last_status TEXT,
    last_snapshot TEXT,
    last_bytes_transferred INTEGER,
    last_duration_secs INTEGER,

    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);

CREATE INDEX idx_nas_replication_enabled ON nas_replication_tasks(enabled);
CREATE INDEX idx_nas_replication_source ON nas_replication_tasks(source_dataset);
CREATE INDEX idx_nas_replication_dest ON nas_replication_tasks(dest_dataset);

-- Replication run history
CREATE TABLE nas_replication_history (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    task_id TEXT NOT NULL,

    started_at INTEGER NOT NULL,
    completed_at INTEGER,

    status TEXT NOT NULL,         -- running, success, failed
    snapshot_name TEXT,
    bytes_transferred INTEGER,
    duration_secs INTEGER,
    error_message TEXT,

    FOREIGN KEY (task_id) REFERENCES nas_replication_tasks(id) ON DELETE CASCADE
);

CREATE INDEX idx_nas_replication_history_task ON nas_replication_history(task_id);
CREATE INDEX idx_nas_replication_history_started ON nas_replication_history(started_at);
";

#[cfg(feature = "nas")]
const MIGRATION_017_CREATE_NAS_ISCSI: &str = "
-- iSCSI Targets table
CREATE TABLE nas_iscsi_targets (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL UNIQUE,
    iqn TEXT NOT NULL UNIQUE,      -- iSCSI Qualified Name

    -- Target settings
    alias TEXT,
    max_sessions INTEGER DEFAULT 0, -- 0 = unlimited

    -- CHAP authentication (optional)
    chap_user TEXT,
    chap_password_encrypted TEXT,
    mutual_chap_user TEXT,
    mutual_chap_password_encrypted TEXT,

    enabled INTEGER NOT NULL DEFAULT 1,

    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);

CREATE INDEX idx_nas_iscsi_targets_name ON nas_iscsi_targets(name);
CREATE INDEX idx_nas_iscsi_targets_iqn ON nas_iscsi_targets(iqn);
CREATE INDEX idx_nas_iscsi_targets_enabled ON nas_iscsi_targets(enabled);

-- iSCSI LUNs table
CREATE TABLE nas_iscsi_luns (
    id TEXT PRIMARY KEY,
    target_id TEXT NOT NULL,
    lun_number INTEGER NOT NULL,

    -- Backing store: zvol path or file path
    backing_store TEXT NOT NULL,
    backing_type TEXT NOT NULL,    -- zvol, file

    -- Size
    size_bytes INTEGER NOT NULL,

    -- LUN settings
    read_only INTEGER NOT NULL DEFAULT 0,
    write_cache INTEGER NOT NULL DEFAULT 1,

    created_at INTEGER NOT NULL,

    FOREIGN KEY (target_id) REFERENCES nas_iscsi_targets(id) ON DELETE CASCADE,
    UNIQUE (target_id, lun_number)
);

CREATE INDEX idx_nas_iscsi_luns_target ON nas_iscsi_luns(target_id);

-- iSCSI Initiator ACLs (which hosts can connect)
CREATE TABLE nas_iscsi_acls (
    id TEXT PRIMARY KEY,
    target_id TEXT NOT NULL,

    -- Initiator filter (IQN pattern or IP/CIDR)
    initiator_iqn TEXT,
    initiator_ip TEXT,

    -- Per-initiator CHAP (optional, overrides target CHAP)
    chap_user TEXT,
    chap_password_encrypted TEXT,

    comment TEXT,

    FOREIGN KEY (target_id) REFERENCES nas_iscsi_targets(id) ON DELETE CASCADE
);

CREATE INDEX idx_nas_iscsi_acls_target ON nas_iscsi_acls(target_id);
";

#[cfg(feature = "nas")]
const MIGRATION_018_CREATE_NAS_S3: &str = "
-- S3 Buckets table
CREATE TABLE nas_s3_buckets (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL UNIQUE,

    -- Storage location (maps to filesystem path)
    path TEXT NOT NULL,

    -- Bucket settings
    versioning INTEGER NOT NULL DEFAULT 0,
    object_locking INTEGER NOT NULL DEFAULT 0,

    -- Quotas
    quota_bytes INTEGER,
    max_objects INTEGER,

    -- Owner
    owner_key_id TEXT,

    -- Lifecycle rules (JSON)
    lifecycle_rules TEXT,

    -- CORS configuration (JSON)
    cors_config TEXT,

    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);

CREATE INDEX idx_nas_s3_buckets_name ON nas_s3_buckets(name);
CREATE INDEX idx_nas_s3_buckets_owner ON nas_s3_buckets(owner_key_id);

-- S3 Access Keys table
CREATE TABLE nas_s3_access_keys (
    id TEXT PRIMARY KEY,
    access_key TEXT NOT NULL UNIQUE,
    secret_key_encrypted TEXT NOT NULL,

    -- Owner (references nas_users)
    user_id TEXT,

    -- Key settings
    name TEXT,
    enabled INTEGER NOT NULL DEFAULT 1,

    -- Permissions (JSON array of bucket:permission)
    permissions TEXT,

    -- Expiry
    expires_at INTEGER,

    -- Usage tracking
    last_used_at INTEGER,

    created_at INTEGER NOT NULL,

    FOREIGN KEY (user_id) REFERENCES nas_users(id) ON DELETE CASCADE
);

CREATE INDEX idx_nas_s3_keys_access_key ON nas_s3_access_keys(access_key);
CREATE INDEX idx_nas_s3_keys_user ON nas_s3_access_keys(user_id);
CREATE INDEX idx_nas_s3_keys_enabled ON nas_s3_access_keys(enabled);

-- NAS Directory/Auth Configuration table
CREATE TABLE nas_directory_config (
    id TEXT PRIMARY KEY,

    -- LDAP settings
    ldap_enabled INTEGER NOT NULL DEFAULT 0,
    ldap_uri TEXT,
    ldap_base_dn TEXT,
    ldap_bind_dn TEXT,
    ldap_bind_password_encrypted TEXT,
    ldap_user_filter TEXT,
    ldap_group_filter TEXT,
    ldap_tls INTEGER NOT NULL DEFAULT 1,
    ldap_tls_cert TEXT,

    -- Kerberos settings
    kerberos_enabled INTEGER NOT NULL DEFAULT 0,
    kerberos_realm TEXT,
    kerberos_kdc TEXT,
    kerberos_admin_server TEXT,

    -- Active Directory settings
    ad_enabled INTEGER NOT NULL DEFAULT 0,
    ad_domain TEXT,
    ad_workgroup TEXT,
    ad_realm TEXT,
    ad_dc_hostname TEXT,
    ad_join_user TEXT,
    ad_computer_account TEXT,
    ad_idmap_backend TEXT DEFAULT 'rid',
    ad_idmap_range TEXT DEFAULT '10000-999999',

    updated_at INTEGER NOT NULL
);
";

#[cfg(feature = "nas")]
const MIGRATION_019_CREATE_NAS_SCHEDULER: &str = "
-- NAS Scheduled Jobs table
CREATE TABLE nas_scheduled_jobs (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL UNIQUE,

    -- Job type (JSON containing job details: snapshot, retention, replication, scrub, etc.)
    job_type TEXT NOT NULL,

    -- Cron schedule expression (e.g., '0 0 * * *' for daily at midnight)
    schedule TEXT NOT NULL,

    -- Job state
    enabled INTEGER NOT NULL DEFAULT 1,
    paused INTEGER NOT NULL DEFAULT 0,

    -- Run at system startup
    run_on_startup INTEGER NOT NULL DEFAULT 0,

    -- Timing
    last_run INTEGER,
    next_run INTEGER,
    last_duration_secs INTEGER,

    -- Status of last run
    last_status TEXT,
    last_error TEXT,

    -- Retry configuration
    max_retries INTEGER DEFAULT 0,
    retry_delay_secs INTEGER DEFAULT 60,
    retry_count INTEGER DEFAULT 0,

    -- Job priority (lower = higher priority)
    priority INTEGER DEFAULT 50,

    -- Concurrent execution policy
    allow_concurrent INTEGER NOT NULL DEFAULT 0,

    -- Failure notification
    notify_on_failure INTEGER NOT NULL DEFAULT 1,
    notification_email TEXT,

    -- Description
    description TEXT,

    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);

CREATE INDEX idx_nas_scheduled_jobs_name ON nas_scheduled_jobs(name);
CREATE INDEX idx_nas_scheduled_jobs_enabled ON nas_scheduled_jobs(enabled);
CREATE INDEX idx_nas_scheduled_jobs_next_run ON nas_scheduled_jobs(next_run);
CREATE INDEX idx_nas_scheduled_jobs_priority ON nas_scheduled_jobs(priority);

-- Job execution history
CREATE TABLE nas_job_history (
    id TEXT PRIMARY KEY,
    job_id TEXT NOT NULL,

    -- Execution timing
    started_at INTEGER NOT NULL,
    completed_at INTEGER,
    duration_secs INTEGER,

    -- Status: pending, running, success, failed, cancelled
    status TEXT NOT NULL,

    -- Result details
    error_message TEXT,
    output TEXT,

    -- Metrics
    bytes_processed INTEGER,
    items_processed INTEGER,

    -- Retry info
    retry_attempt INTEGER DEFAULT 0,

    FOREIGN KEY (job_id) REFERENCES nas_scheduled_jobs(id) ON DELETE CASCADE
);

CREATE INDEX idx_nas_job_history_job ON nas_job_history(job_id);
CREATE INDEX idx_nas_job_history_started ON nas_job_history(started_at);
CREATE INDEX idx_nas_job_history_status ON nas_job_history(status);

-- Job dependencies (run job B after job A completes)
CREATE TABLE nas_job_dependencies (
    id TEXT PRIMARY KEY,
    job_id TEXT NOT NULL,
    depends_on_job_id TEXT NOT NULL,

    -- Dependency type: success (only if predecessor succeeded), always (run regardless)
    dependency_type TEXT NOT NULL DEFAULT 'success',

    FOREIGN KEY (job_id) REFERENCES nas_scheduled_jobs(id) ON DELETE CASCADE,
    FOREIGN KEY (depends_on_job_id) REFERENCES nas_scheduled_jobs(id) ON DELETE CASCADE,
    UNIQUE (job_id, depends_on_job_id)
);

CREATE INDEX idx_nas_job_deps_job ON nas_job_dependencies(job_id);
CREATE INDEX idx_nas_job_deps_depends ON nas_job_dependencies(depends_on_job_id);
";

const MIGRATION_020_CREATE_CONTAINER_STACKS: &str = "
-- Docker/Podman Compose-style 'stack' groupings. A stack is a lightweight
-- named grouping of containers deployed together from a compose file - not
-- a Swarm service (Horcrux is single-host, see PORTAINER_COMPARISON.md).
CREATE TABLE container_stacks (
    id TEXT PRIMARY KEY,
    name TEXT UNIQUE NOT NULL,
    runtime TEXT NOT NULL,
    compose_yaml TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);

CREATE INDEX idx_container_stacks_name ON container_stacks(name);

-- Maps each compose service to the Horcrux container it was deployed as.
CREATE TABLE container_stack_services (
    id TEXT PRIMARY KEY,
    stack_id TEXT NOT NULL,
    service_name TEXT NOT NULL,
    container_id TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    FOREIGN KEY (stack_id) REFERENCES container_stacks(id) ON DELETE CASCADE
);

CREATE INDEX idx_container_stack_services_stack ON container_stack_services(stack_id);
";

const MIGRATION_021_ADD_VM_DISKS: &str = r#"
ALTER TABLE vms ADD COLUMN disks TEXT NOT NULL DEFAULT '[]';
"#;

const MIGRATION_022_CREATE_CONFIG_OBJECTS: &str = "
CREATE TABLE config_objects (
    kind TEXT NOT NULL,
    id TEXT NOT NULL,
    data TEXT NOT NULL,
    created_at TIMESTAMP DEFAULT CURRENT_TIMESTAMP,
    updated_at TIMESTAMP DEFAULT CURRENT_TIMESTAMP,
    PRIMARY KEY (kind, id)
);
";

const MIGRATION_023_CREATE_NOTIFICATION_CHANNELS: &str = r#"
CREATE TABLE notification_channels (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    description TEXT,
    channel_type TEXT NOT NULL,
    enabled INTEGER NOT NULL DEFAULT 1,
    config TEXT NOT NULL,
    created_at TEXT NOT NULL,
    last_used TEXT,
    success_count INTEGER NOT NULL DEFAULT 0,
    failure_count INTEGER NOT NULL DEFAULT 0
);
"#;

const MIGRATION_024_ADD_VM_DISPLAY: &str = r#"
ALTER TABLE vms ADD COLUMN display TEXT NOT NULL DEFAULT '{}';
"#;

const MIGRATION_026_ADD_VM_HARDWARE: &str = r#"
ALTER TABLE vms ADD COLUMN hardware TEXT NOT NULL DEFAULT '{}';
"#;

#[cfg(feature = "nas")]
const MIGRATION_028_NAS_SHARES_OWNER_USER: &str =
    "ALTER TABLE nas_shares ADD COLUMN owner_user TEXT NOT NULL DEFAULT 'root';";

pub(crate) const MIGRATION_027_VM_DISKS_LEGACY_BUS: &str = r#"
UPDATE vms SET disks = (
    SELECT json_group_array(json_set(value, '$.disk_type', 'default', '$.cache', ''))
    FROM json_each(vms.disks)
)
WHERE hypervisor = 'qemu' AND json_valid(disks) AND json_array_length(disks) > 0;
"#;

const MIGRATION_025_AUTH_ACCESS_CONTROL: &str = r#"
ALTER TABLE users ADD COLUMN comment TEXT;
ALTER TABLE users ADD COLUMN last_login INTEGER;
ALTER TABLE users ADD COLUMN tfa_required INTEGER NOT NULL DEFAULT 0;

-- 'tfa_setup' marks the restricted login of a user who must enroll a second
-- factor before doing anything else. Client details for the sessions page.
ALTER TABLE sessions ADD COLUMN scope TEXT;
ALTER TABLE sessions ADD COLUMN ip_address TEXT;
ALTER TABLE sessions ADD COLUMN user_agent TEXT;

-- Roles: a named set of privileges (JSON array of PVE-style names).
CREATE TABLE auth_roles (
    name TEXT PRIMARY KEY,
    description TEXT NOT NULL DEFAULT '',
    privileges TEXT NOT NULL DEFAULT '[]',
    builtin INTEGER NOT NULL DEFAULT 0
);

CREATE TABLE auth_groups (
    name TEXT PRIMARY KEY,
    comment TEXT
);

CREATE TABLE auth_group_members (
    group_name TEXT NOT NULL,
    user_id TEXT NOT NULL,
    PRIMARY KEY (group_name, user_id),
    FOREIGN KEY (group_name) REFERENCES auth_groups(name) ON DELETE CASCADE,
    FOREIGN KEY (user_id) REFERENCES users(id) ON DELETE CASCADE
);

-- ACL: grant `role` to a user or group on `path` (and, with propagate, on
-- everything below it). Same model as Proxmox VE's user.cfg acl lines.
CREATE TABLE auth_acl (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    path TEXT NOT NULL,
    subject_type TEXT NOT NULL CHECK (subject_type IN ('user', 'group')),
    subject TEXT NOT NULL,
    role TEXT NOT NULL,
    propagate INTEGER NOT NULL DEFAULT 1,
    UNIQUE (path, subject_type, subject, role),
    FOREIGN KEY (role) REFERENCES auth_roles(name) ON DELETE CASCADE
);
CREATE INDEX idx_auth_acl_subject ON auth_acl(subject_type, subject);
-- `subject` is a user id or group name; drop a principal's grants with it.
CREATE TRIGGER trg_users_delete_acl AFTER DELETE ON users BEGIN
    DELETE FROM auth_acl WHERE subject_type = 'user' AND subject = OLD.id;
END;
CREATE TRIGGER trg_groups_delete_acl AFTER DELETE ON auth_groups BEGIN
    DELETE FROM auth_acl WHERE subject_type = 'group' AND subject = OLD.name;
END;

-- Authentication realms besides the built-in local one (pam, ldap, ad, openid).
CREATE TABLE auth_realms (
    name TEXT PRIMARY KEY,
    realm_type TEXT NOT NULL,
    enabled INTEGER NOT NULL DEFAULT 1,
    comment TEXT,
    config TEXT NOT NULL DEFAULT '{}',
    default_group TEXT,
    tfa_required INTEGER NOT NULL DEFAULT 0,
    created_at INTEGER NOT NULL DEFAULT (strftime('%s','now'))
);

-- Second factors: kind = totp | webauthn. `data` holds the TOTP secret or
-- the WebAuthn credential (id, COSE public key) as JSON.
CREATE TABLE auth_tfa (
    id TEXT PRIMARY KEY,
    user_id TEXT NOT NULL,
    kind TEXT NOT NULL CHECK (kind IN ('totp', 'webauthn')),
    name TEXT NOT NULL,
    data TEXT NOT NULL,
    enabled INTEGER NOT NULL DEFAULT 1,
    sign_count INTEGER NOT NULL DEFAULT 0,
    created_at INTEGER NOT NULL,
    last_used INTEGER,
    FOREIGN KEY (user_id) REFERENCES users(id) ON DELETE CASCADE
);
CREATE INDEX idx_auth_tfa_user ON auth_tfa(user_id);

-- One-time recovery codes, stored as SHA-256 hashes.
CREATE TABLE auth_recovery_codes (
    user_id TEXT NOT NULL,
    code_hash TEXT NOT NULL,
    used_at INTEGER,
    PRIMARY KEY (user_id, code_hash),
    FOREIGN KEY (user_id) REFERENCES users(id) ON DELETE CASCADE
);

-- Short-lived login state: pending second-factor tickets, WebAuthn
-- challenges, OIDC state/nonce. Kept in the DB so it survives a restart.
CREATE TABLE auth_challenges (
    id TEXT PRIMARY KEY,
    kind TEXT NOT NULL,
    user_id TEXT,
    data TEXT NOT NULL DEFAULT '{}',
    expires_at INTEGER NOT NULL
);
CREATE INDEX idx_auth_challenges_expires ON auth_challenges(expires_at);

-- Key/value settings for the access-control subsystem (TFA policy, ...).
CREATE TABLE auth_settings (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL
);
"#;

const MIGRATION_029_CREATE_NOTIFICATION_MATCHERS: &str = r#"
CREATE TABLE notification_matchers (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    enabled INTEGER NOT NULL DEFAULT 1,
    rule TEXT NOT NULL,
    targets TEXT NOT NULL,
    created_at TEXT NOT NULL
);
"#;

const MIGRATION_030_CREATE_USER_PREFS: &str = r#"
CREATE TABLE user_prefs (
    user_id TEXT PRIMARY KEY,
    prefs TEXT NOT NULL,
    updated_at INTEGER NOT NULL,
    FOREIGN KEY (user_id) REFERENCES users(id) ON DELETE CASCADE
);
"#;

const MIGRATION_031_CREATE_SETTINGS: &str = r#"
CREATE TABLE settings (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL,
    updated_by TEXT NOT NULL,
    updated_at INTEGER NOT NULL
);
CREATE TABLE settings_history (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    key TEXT NOT NULL,
    old_value TEXT,
    new_value TEXT,
    changed_by TEXT NOT NULL,
    changed_at INTEGER NOT NULL,
    action TEXT NOT NULL
);
CREATE INDEX idx_settings_history_key ON settings_history(key, id);
"#;

// 015 made the table; the retention steps other than "keep_count" (an upper
// bound, 0 = off) are keep_hourly (new), keep_days (= daily), keep_weeks and
// keep_months. `prefix` names the snapshots the policy makes (<prefix>-<date>-<time>)
// and is the only thing its retention touches. last_* is what the page shows.
#[cfg(feature = "nas")]
const MIGRATION_032_NAS_SNAPSHOT_POLICY_RUN_STATE: &str = "
ALTER TABLE nas_snapshot_policies ADD COLUMN keep_hourly INTEGER;
ALTER TABLE nas_snapshot_policies ADD COLUMN prefix TEXT NOT NULL DEFAULT 'hxauto';
ALTER TABLE nas_snapshot_policies ADD COLUMN last_message TEXT;
ALTER TABLE nas_snapshot_policies ADD COLUMN last_created INTEGER;
ALTER TABLE nas_snapshot_policies ADD COLUMN last_pruned INTEGER;
ALTER TABLE nas_snapshot_policies ADD COLUMN last_duration_ms INTEGER;
";

// dest_host NULL = this node (a second pool); the ssh user and the last
// message are new. A history row now records how the run was started.
#[cfg(feature = "nas")]
const MIGRATION_033_NAS_REPLICATION_RUN_STATE: &str = "
ALTER TABLE nas_replication_tasks ADD COLUMN ssh_user TEXT NOT NULL DEFAULT 'root';
ALTER TABLE nas_replication_tasks ADD COLUMN last_message TEXT;
ALTER TABLE nas_replication_history ADD COLUMN trigger_kind TEXT NOT NULL DEFAULT 'manual';
";

// Old job rows keep only name, type and cron schedule (create dropped the dataset and
// every other parameter), so a moved job arrives disabled with an empty dataset: the
// user sets the dataset on the Snapshots & Replication page and switches it on. Job
// types with no counterpart (scrub, health check, quota/SMART check, custom script,
// resilver, S3 cleanup, retention cleanup) never ran and are dropped with the tables.
#[cfg(feature = "nas")]
const MIGRATION_034_RETIRE_NAS_SCHEDULER: &str = "
INSERT OR IGNORE INTO nas_snapshot_policies
    (id, name, target_pattern, schedule, recursive, keep_count, enabled, created_at, updated_at)
SELECT 'old-' || id, name || ' (from old scheduler)', '', schedule, 1, 10, 0,
       created_at, strftime('%s', 'now')
FROM nas_scheduled_jobs
WHERE job_type LIKE '%snapshot%';

INSERT OR IGNORE INTO nas_replication_tasks
    (id, name, source_dataset, dest_dataset, schedule, enabled, created_at, updated_at)
SELECT 'old-' || id, name || ' (from old scheduler)', '', '', schedule, 0,
       created_at, strftime('%s', 'now')
FROM nas_scheduled_jobs
WHERE job_type LIKE '%replication%';

DROP TABLE IF EXISTS nas_job_dependencies;
DROP TABLE IF EXISTS nas_job_history;
DROP TABLE IF EXISTS nas_scheduled_jobs;
";

#[cfg(all(test, feature = "nas"))]
mod tests {
    use super::*;
    use sqlx::sqlite::SqlitePoolOptions;

    async fn mem() -> SqlitePool {
        SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap()
    }

    const FIRST_NEW: &str = "032_nas_snapshot_policy_run_state";

    /// Update path, old database -> new release: rows written by the old schema survive,
    /// the new columns have their defaults, and the statements of the finished feature work.
    #[tokio::test]
    async fn old_database_is_updated_in_place() {
        let pool = mem().await;
        run_migrations_until(&pool, Some(FIRST_NEW)).await.unwrap();
        sqlx::query("INSERT INTO nas_snapshot_policies (id, name, target_pattern, schedule, created_at, updated_at) VALUES ('p', 'old', 'tank/a', '0 * * * *', 1, 1)")
            .execute(&pool).await.unwrap();
        sqlx::query("INSERT INTO nas_replication_tasks (id, name, source_dataset, dest_dataset, created_at, updated_at) VALUES ('t', 'old', 'tank/a', 'b/a', 1, 1)")
            .execute(&pool).await.unwrap();
        sqlx::query("INSERT INTO nas_replication_history (task_id, started_at, status) VALUES ('t', 1, 'success')")
            .execute(&pool).await.unwrap();
        run_migrations(&pool).await.unwrap();
        let (prefix, keep_count): (String, i64) =
            sqlx::query_as("SELECT prefix, keep_count FROM nas_snapshot_policies WHERE id = 'p'")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!((prefix.as_str(), keep_count), ("hxauto", 10));
        let (user, trig): (String, String) = sqlx::query_as(
            "SELECT t.ssh_user, h.trigger_kind FROM nas_replication_tasks t JOIN nas_replication_history h ON h.task_id = t.id",
        )
        .fetch_one(&pool).await.unwrap();
        assert_eq!((user.as_str(), trig.as_str()), ("root", "manual"));
        // and running it again changes nothing
        run_migrations(&pool).await.unwrap();
    }

    /// Update path, new database -> the release before (a rollback): that release runs migrations up to
    /// 031 and ignores the names it does not know, and the rows it can write are still accepted.
    #[tokio::test]
    async fn new_database_still_serves_the_release_before() {
        let pool = mem().await;
        run_migrations(&pool).await.unwrap();
        // the old release's runner: everything before 032 is recorded, so it applies nothing, and an
        // unknown recorded name is simply never looked at
        run_migrations_until(&pool, Some(FIRST_NEW)).await.unwrap();
        // an insert with only the columns the old schema had (NOT NULL ones given, the rest defaulted)
        sqlx::query("INSERT INTO nas_snapshot_policies (id, name, target_pattern, schedule, created_at, updated_at) VALUES ('p', 'x', 'tank/a', '0 * * * *', 1, 1)")
            .execute(&pool).await.unwrap();
        sqlx::query("INSERT INTO nas_replication_tasks (id, name, source_dataset, dest_dataset, created_at, updated_at) VALUES ('t', 'x', 'tank/a', 'b/a', 1, 1)")
            .execute(&pool).await.unwrap();
    }

    /// Fills a table that migration 034 retires: it no longer exists in the final schema, so
    /// the SQL schema check lists this function instead of scanning the statements.
    async fn seed_retired_table(pool: &SqlitePool, sql: &'static str, binds: &[&str]) {
        let mut q = sqlx::query(sql);
        for b in binds {
            q = q.bind(*b);
        }
        q.execute(pool).await.unwrap();
    }

    /// The old job scheduler's snapshot and replication jobs move to the feature that runs
    /// (switched off, schedule kept), the other types and the old tables are gone.
    #[tokio::test]
    async fn old_scheduler_jobs_move_to_snapshot_policies_and_replication() {
        let pool = mem().await;
        run_migrations_until(&pool, Some("034_retire_nas_scheduler"))
            .await
            .unwrap();
        for (id, name, ty, sched) in [
            ("j1", "nightly", "\"snapshot\"", "0 2 * * *"),
            ("j2", "offsite", "\"replication\"", "30 3 * * *"),
            ("j3", "monthly scrub", "\"scrub\"", "0 0 1 * *"),
        ] {
            seed_retired_table(
                &pool,
                "INSERT INTO nas_scheduled_jobs (id, name, job_type, schedule, created_at, updated_at) VALUES (?, ?, ?, ?, 5, 5)",
                &[id, name, ty, sched],
            )
            .await;
        }
        seed_retired_table(
            &pool,
            "INSERT INTO nas_job_history (id, job_id, started_at, status) VALUES (?, ?, 6, 'running')",
            &["h", "j1"],
        )
        .await;
        run_migrations(&pool).await.unwrap();

        let (name, sched, enabled, target): (String, String, i64, String) = sqlx::query_as(
            "SELECT name, schedule, enabled, target_pattern FROM nas_snapshot_policies WHERE id = 'old-j1'",
        ).fetch_one(&pool).await.unwrap();
        assert_eq!(
            (name.as_str(), sched.as_str(), enabled, target.as_str()),
            ("nightly (from old scheduler)", "0 2 * * *", 0, "")
        );
        let (name, sched, enabled): (String, String, i64) = sqlx::query_as(
            "SELECT name, schedule, enabled FROM nas_replication_tasks WHERE id = 'old-j2'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(
            (name.as_str(), sched.as_str(), enabled),
            ("offsite (from old scheduler)", "30 3 * * *", 0)
        );
        let moved: i64 = sqlx::query_scalar(
            "SELECT (SELECT COUNT(*) FROM nas_snapshot_policies) + (SELECT COUNT(*) FROM nas_replication_tasks)",
        ).fetch_one(&pool).await.unwrap();
        assert_eq!(moved, 2, "the scrub job has no counterpart");
        let left: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM sqlite_master WHERE name IN ('nas_scheduled_jobs', 'nas_job_history', 'nas_job_dependencies')",
        ).fetch_one(&pool).await.unwrap();
        assert_eq!(left, 0);
        // running again changes nothing
        run_migrations(&pool).await.unwrap();
    }

    /// A migration is one transaction: one that fails leaves nothing behind and is not recorded.
    #[tokio::test]
    async fn failed_migration_leaves_nothing_behind() {
        let pool = mem().await;
        run_migrations_until(&pool, Some(FIRST_NEW)).await.unwrap();
        let runner = Runner {
            pool: &pool,
            stop_before: None,
        };
        let r = run_migration(
            &runner,
            "999_test_half_applied",
            "ALTER TABLE nas_snapshot_policies ADD COLUMN half_done INTEGER; SELECT * FROM table_that_is_not_there;",
        )
        .await;
        assert!(r.is_err());
        let n: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM pragma_table_info('nas_snapshot_policies') WHERE name = 'half_done'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(n, 0, "the column of the failed migration must be gone");
        let n: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM migrations WHERE name = '999_test_half_applied'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(n, 0);
    }
}
