-- Schema of the database that main 81a9aff9 (run_migrations, nas on) builds.
-- Frozen on purpose: old_databases_upgrade_in_place loads it and runs the
-- CURRENT migrations on top, as an existing installation would. Do not regenerate.
-- Statements are separated by a line holding only the marker below.
--@@
CREATE TABLE migrations (id INTEGER PRIMARY KEY, name TEXT NOT NULL UNIQUE, executed_at TIMESTAMP DEFAULT CURRENT_TIMESTAMP)
--@@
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
, disks TEXT NOT NULL DEFAULT '[]', display TEXT NOT NULL DEFAULT '{}', hardware TEXT NOT NULL DEFAULT '{}')
--@@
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
, comment TEXT, last_login INTEGER, tfa_required INTEGER NOT NULL DEFAULT 0)
--@@
CREATE TABLE sessions (
    id TEXT PRIMARY KEY,
    user_id TEXT NOT NULL,
    expires_at INTEGER NOT NULL,
    created_at TIMESTAMP DEFAULT CURRENT_TIMESTAMP, scope TEXT, ip_address TEXT, user_agent TEXT,
    FOREIGN KEY (user_id) REFERENCES users(id) ON DELETE CASCADE
)
--@@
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
)
--@@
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
)
--@@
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
)
--@@
CREATE TABLE cluster_nodes (
    name TEXT PRIMARY KEY,
    address TEXT NOT NULL,
    architecture TEXT NOT NULL,
    total_memory INTEGER NOT NULL,
    total_cpus INTEGER NOT NULL,
    online INTEGER NOT NULL DEFAULT 1,
    created_at TIMESTAMP DEFAULT CURRENT_TIMESTAMP,
    updated_at TIMESTAMP DEFAULT CURRENT_TIMESTAMP
)
--@@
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
)
--@@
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
)
--@@
CREATE TABLE k8s_helm_repos (
    id TEXT PRIMARY KEY,
    cluster_id TEXT NOT NULL,
    name TEXT NOT NULL,
    url TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    FOREIGN KEY (cluster_id) REFERENCES k8s_clusters(id) ON DELETE CASCADE
)
--@@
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
, owner_user TEXT NOT NULL DEFAULT 'root')
--@@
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
)
--@@
CREATE TABLE nas_user_groups (
    user_id TEXT NOT NULL,
    group_id TEXT NOT NULL,
    PRIMARY KEY (user_id, group_id),
    FOREIGN KEY (user_id) REFERENCES nas_users(id) ON DELETE CASCADE,
    FOREIGN KEY (group_id) REFERENCES nas_groups(id) ON DELETE CASCADE
)
--@@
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
)
--@@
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
)
--@@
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
)
--@@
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
)
--@@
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
)
--@@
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
)
--@@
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
)
--@@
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
)
--@@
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
)
--@@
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
)
--@@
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
)
--@@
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
)
--@@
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
)
--@@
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
)
--@@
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
)
--@@
CREATE TABLE nas_job_dependencies (
    id TEXT PRIMARY KEY,
    job_id TEXT NOT NULL,
    depends_on_job_id TEXT NOT NULL,

    -- Dependency type: success (only if predecessor succeeded), always (run regardless)
    dependency_type TEXT NOT NULL DEFAULT 'success',

    FOREIGN KEY (job_id) REFERENCES nas_scheduled_jobs(id) ON DELETE CASCADE,
    FOREIGN KEY (depends_on_job_id) REFERENCES nas_scheduled_jobs(id) ON DELETE CASCADE,
    UNIQUE (job_id, depends_on_job_id)
)
--@@
CREATE TABLE container_stacks (
    id TEXT PRIMARY KEY,
    name TEXT UNIQUE NOT NULL,
    runtime TEXT NOT NULL,
    compose_yaml TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
)
--@@
CREATE TABLE container_stack_services (
    id TEXT PRIMARY KEY,
    stack_id TEXT NOT NULL,
    service_name TEXT NOT NULL,
    container_id TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    FOREIGN KEY (stack_id) REFERENCES container_stacks(id) ON DELETE CASCADE
)
--@@
CREATE TABLE config_objects (
    kind TEXT NOT NULL,
    id TEXT NOT NULL,
    data TEXT NOT NULL,
    created_at TIMESTAMP DEFAULT CURRENT_TIMESTAMP,
    updated_at TIMESTAMP DEFAULT CURRENT_TIMESTAMP,
    PRIMARY KEY (kind, id)
)
--@@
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
)
--@@
CREATE TABLE auth_roles (
    name TEXT PRIMARY KEY,
    description TEXT NOT NULL DEFAULT '',
    privileges TEXT NOT NULL DEFAULT '[]',
    builtin INTEGER NOT NULL DEFAULT 0
)
--@@
CREATE TABLE auth_groups (
    name TEXT PRIMARY KEY,
    comment TEXT
)
--@@
CREATE TABLE auth_group_members (
    group_name TEXT NOT NULL,
    user_id TEXT NOT NULL,
    PRIMARY KEY (group_name, user_id),
    FOREIGN KEY (group_name) REFERENCES auth_groups(name) ON DELETE CASCADE,
    FOREIGN KEY (user_id) REFERENCES users(id) ON DELETE CASCADE
)
--@@
CREATE TABLE auth_acl (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    path TEXT NOT NULL,
    subject_type TEXT NOT NULL CHECK (subject_type IN ('user', 'group')),
    subject TEXT NOT NULL,
    role TEXT NOT NULL,
    propagate INTEGER NOT NULL DEFAULT 1,
    UNIQUE (path, subject_type, subject, role),
    FOREIGN KEY (role) REFERENCES auth_roles(name) ON DELETE CASCADE
)
--@@
CREATE TABLE auth_realms (
    name TEXT PRIMARY KEY,
    realm_type TEXT NOT NULL,
    enabled INTEGER NOT NULL DEFAULT 1,
    comment TEXT,
    config TEXT NOT NULL DEFAULT '{}',
    default_group TEXT,
    tfa_required INTEGER NOT NULL DEFAULT 0,
    created_at INTEGER NOT NULL DEFAULT (strftime('%s','now'))
)
--@@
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
)
--@@
CREATE TABLE auth_recovery_codes (
    user_id TEXT NOT NULL,
    code_hash TEXT NOT NULL,
    used_at INTEGER,
    PRIMARY KEY (user_id, code_hash),
    FOREIGN KEY (user_id) REFERENCES users(id) ON DELETE CASCADE
)
--@@
CREATE TABLE auth_challenges (
    id TEXT PRIMARY KEY,
    kind TEXT NOT NULL,
    user_id TEXT,
    data TEXT NOT NULL DEFAULT '{}',
    expires_at INTEGER NOT NULL
)
--@@
CREATE TABLE auth_settings (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL
)
--@@
CREATE TABLE notification_matchers (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    enabled INTEGER NOT NULL DEFAULT 1,
    rule TEXT NOT NULL,
    targets TEXT NOT NULL,
    created_at TEXT NOT NULL
)
--@@
CREATE TABLE user_prefs (
    user_id TEXT PRIMARY KEY,
    prefs TEXT NOT NULL,
    updated_at INTEGER NOT NULL,
    FOREIGN KEY (user_id) REFERENCES users(id) ON DELETE CASCADE
)
--@@
CREATE TABLE settings (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL,
    updated_by TEXT NOT NULL,
    updated_at INTEGER NOT NULL
)
--@@
CREATE TABLE settings_history (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    key TEXT NOT NULL,
    old_value TEXT,
    new_value TEXT,
    changed_by TEXT NOT NULL,
    changed_at INTEGER NOT NULL,
    action TEXT NOT NULL
)
--@@
CREATE INDEX idx_vms_name ON vms(name)
--@@
CREATE INDEX idx_vms_status ON vms(status)
--@@
CREATE INDEX idx_users_username ON users(username)
--@@
CREATE INDEX idx_users_role ON users(role)
--@@
CREATE INDEX idx_sessions_user ON sessions(user_id)
--@@
CREATE INDEX idx_sessions_expires ON sessions(expires_at)
--@@
CREATE INDEX idx_audit_timestamp ON audit_logs(timestamp)
--@@
CREATE INDEX idx_audit_event_type ON audit_logs(event_type)
--@@
CREATE INDEX idx_audit_user ON audit_logs(user)
--@@
CREATE INDEX idx_audit_severity ON audit_logs(severity)
--@@
CREATE INDEX idx_storage_name ON storage_pools(name)
--@@
CREATE INDEX idx_storage_type ON storage_pools(storage_type)
--@@
CREATE INDEX idx_backups_vm ON backups(vm_id)
--@@
CREATE INDEX idx_backups_created ON backups(created_at)
--@@
CREATE INDEX idx_nodes_online ON cluster_nodes(online)
--@@
CREATE INDEX idx_nodes_arch ON cluster_nodes(architecture)
--@@
CREATE INDEX idx_api_keys_user ON api_keys(user_id)
--@@
CREATE INDEX idx_api_keys_hash ON api_keys(key_hash)
--@@
CREATE INDEX idx_api_keys_enabled ON api_keys(enabled)
--@@
CREATE INDEX idx_k8s_clusters_name ON k8s_clusters(name)
--@@
CREATE INDEX idx_k8s_clusters_status ON k8s_clusters(status)
--@@
CREATE INDEX idx_k8s_clusters_provider ON k8s_clusters(provider)
--@@
CREATE INDEX idx_k8s_helm_repos_cluster ON k8s_helm_repos(cluster_id)
--@@
CREATE UNIQUE INDEX idx_k8s_helm_repos_name ON k8s_helm_repos(cluster_id, name)
--@@
CREATE INDEX idx_nas_shares_name ON nas_shares(name)
--@@
CREATE INDEX idx_nas_shares_enabled ON nas_shares(enabled)
--@@
CREATE INDEX idx_nas_shares_pool ON nas_shares(pool_id)
--@@
CREATE INDEX idx_nas_users_username ON nas_users(username)
--@@
CREATE INDEX idx_nas_users_uid ON nas_users(uid)
--@@
CREATE INDEX idx_nas_users_enabled ON nas_users(enabled)
--@@
CREATE INDEX idx_nas_groups_name ON nas_groups(name)
--@@
CREATE INDEX idx_nas_groups_gid ON nas_groups(gid)
--@@
CREATE INDEX idx_nas_pools_name ON nas_pools(name)
--@@
CREATE INDEX idx_nas_pools_type ON nas_pools(pool_type)
--@@
CREATE INDEX idx_nas_pools_health ON nas_pools(health)
--@@
CREATE INDEX idx_nas_datasets_pool ON nas_datasets(pool_id)
--@@
CREATE INDEX idx_nas_datasets_path ON nas_datasets(full_path)
--@@
CREATE INDEX idx_nas_snapshots_dataset ON nas_snapshots(dataset_id)
--@@
CREATE INDEX idx_nas_snapshots_pool ON nas_snapshots(pool_id)
--@@
CREATE INDEX idx_nas_snapshots_created ON nas_snapshots(created_at)
--@@
CREATE INDEX idx_nas_snapshots_policy ON nas_snapshots(policy)
--@@
CREATE INDEX idx_nas_snapshot_policies_enabled ON nas_snapshot_policies(enabled)
--@@
CREATE INDEX idx_nas_replication_enabled ON nas_replication_tasks(enabled)
--@@
CREATE INDEX idx_nas_replication_source ON nas_replication_tasks(source_dataset)
--@@
CREATE INDEX idx_nas_replication_dest ON nas_replication_tasks(dest_dataset)
--@@
CREATE INDEX idx_nas_replication_history_task ON nas_replication_history(task_id)
--@@
CREATE INDEX idx_nas_replication_history_started ON nas_replication_history(started_at)
--@@
CREATE INDEX idx_nas_iscsi_targets_name ON nas_iscsi_targets(name)
--@@
CREATE INDEX idx_nas_iscsi_targets_iqn ON nas_iscsi_targets(iqn)
--@@
CREATE INDEX idx_nas_iscsi_targets_enabled ON nas_iscsi_targets(enabled)
--@@
CREATE INDEX idx_nas_iscsi_luns_target ON nas_iscsi_luns(target_id)
--@@
CREATE INDEX idx_nas_iscsi_acls_target ON nas_iscsi_acls(target_id)
--@@
CREATE INDEX idx_nas_s3_buckets_name ON nas_s3_buckets(name)
--@@
CREATE INDEX idx_nas_s3_buckets_owner ON nas_s3_buckets(owner_key_id)
--@@
CREATE INDEX idx_nas_s3_keys_access_key ON nas_s3_access_keys(access_key)
--@@
CREATE INDEX idx_nas_s3_keys_user ON nas_s3_access_keys(user_id)
--@@
CREATE INDEX idx_nas_s3_keys_enabled ON nas_s3_access_keys(enabled)
--@@
CREATE INDEX idx_nas_scheduled_jobs_name ON nas_scheduled_jobs(name)
--@@
CREATE INDEX idx_nas_scheduled_jobs_enabled ON nas_scheduled_jobs(enabled)
--@@
CREATE INDEX idx_nas_scheduled_jobs_next_run ON nas_scheduled_jobs(next_run)
--@@
CREATE INDEX idx_nas_scheduled_jobs_priority ON nas_scheduled_jobs(priority)
--@@
CREATE INDEX idx_nas_job_history_job ON nas_job_history(job_id)
--@@
CREATE INDEX idx_nas_job_history_started ON nas_job_history(started_at)
--@@
CREATE INDEX idx_nas_job_history_status ON nas_job_history(status)
--@@
CREATE INDEX idx_nas_job_deps_job ON nas_job_dependencies(job_id)
--@@
CREATE INDEX idx_nas_job_deps_depends ON nas_job_dependencies(depends_on_job_id)
--@@
CREATE INDEX idx_container_stacks_name ON container_stacks(name)
--@@
CREATE INDEX idx_container_stack_services_stack ON container_stack_services(stack_id)
--@@
CREATE INDEX idx_auth_acl_subject ON auth_acl(subject_type, subject)
--@@
CREATE INDEX idx_auth_tfa_user ON auth_tfa(user_id)
--@@
CREATE INDEX idx_auth_challenges_expires ON auth_challenges(expires_at)
--@@
CREATE INDEX idx_settings_history_key ON settings_history(key, id)
--@@
CREATE TRIGGER trg_users_delete_acl AFTER DELETE ON users BEGIN
    DELETE FROM auth_acl WHERE subject_type = 'user' AND subject = OLD.id;
END
--@@
CREATE TRIGGER trg_groups_delete_acl AFTER DELETE ON auth_groups BEGIN
    DELETE FROM auth_acl WHERE subject_type = 'group' AND subject = OLD.name;
END
--@@
INSERT INTO migrations (name) VALUES ('001_create_vms_table')
--@@
INSERT INTO migrations (name) VALUES ('002_create_users_table')
--@@
INSERT INTO migrations (name) VALUES ('003_create_sessions_table')
--@@
INSERT INTO migrations (name) VALUES ('004_create_audit_logs_table')
--@@
INSERT INTO migrations (name) VALUES ('005_create_storage_pools_table')
--@@
INSERT INTO migrations (name) VALUES ('006_create_backups_table')
--@@
INSERT INTO migrations (name) VALUES ('007_create_cluster_nodes_table')
--@@
INSERT INTO migrations (name) VALUES ('008_create_api_keys_table')
--@@
INSERT INTO migrations (name) VALUES ('009_create_k8s_clusters_table')
--@@
INSERT INTO migrations (name) VALUES ('010_create_k8s_helm_repos_table')
--@@
INSERT INTO migrations (name) VALUES ('011_create_nas_shares_table')
--@@
INSERT INTO migrations (name) VALUES ('012_create_nas_users_table')
--@@
INSERT INTO migrations (name) VALUES ('013_create_nas_groups_table')
--@@
INSERT INTO migrations (name) VALUES ('014_create_nas_pools_table')
--@@
INSERT INTO migrations (name) VALUES ('015_create_nas_snapshots_table')
--@@
INSERT INTO migrations (name) VALUES ('016_create_nas_replication_table')
--@@
INSERT INTO migrations (name) VALUES ('017_create_nas_iscsi_table')
--@@
INSERT INTO migrations (name) VALUES ('018_create_nas_s3_table')
--@@
INSERT INTO migrations (name) VALUES ('019_create_nas_scheduler_table')
--@@
INSERT INTO migrations (name) VALUES ('020_create_container_stacks_table')
--@@
INSERT INTO migrations (name) VALUES ('021_add_vm_disks_column')
--@@
INSERT INTO migrations (name) VALUES ('022_create_config_objects_table')
--@@
INSERT INTO migrations (name) VALUES ('023_create_notification_channels_table')
--@@
INSERT INTO migrations (name) VALUES ('024_add_vm_display_column')
--@@
INSERT INTO migrations (name) VALUES ('025_auth_access_control')
--@@
INSERT INTO migrations (name) VALUES ('026_add_vm_hardware_column')
--@@
INSERT INTO migrations (name) VALUES ('027_vm_disks_legacy_bus')
--@@
INSERT INTO migrations (name) VALUES ('028_nas_shares_owner_user')
--@@
INSERT INTO migrations (name) VALUES ('029_create_notification_matchers_table')
--@@
INSERT INTO migrations (name) VALUES ('030_create_user_prefs_table')
--@@
INSERT INTO migrations (name) VALUES ('031_create_settings_tables')
--@@
