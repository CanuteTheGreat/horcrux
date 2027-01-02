//! Database layer using SQLite
//!
//! Provides persistent storage for VMs, users, sessions, audit logs, etc.
pub mod config_store;
pub mod migrations;

use horcrux_common::Result;
use sqlx::sqlite::{
    SqliteConnectOptions, SqliteJournalMode, SqlitePool, SqlitePoolOptions, SqliteSynchronous,
};
use std::path::Path;
use std::str::FromStr;
use std::time::Duration;

/// Default SQLite busy timeout in ms; override with HORCRUX_DB_BUSY_TIMEOUT_MS.
const DEFAULT_BUSY_TIMEOUT_MS: u64 = 30_000;

fn busy_timeout_ms() -> u64 {
    std::env::var("HORCRUX_DB_BUSY_TIMEOUT_MS")
        .ok()
        .and_then(|v| v.trim().parse().ok())
        .unwrap_or(DEFAULT_BUSY_TIMEOUT_MS)
}

/// Database connection pool
pub struct Database {
    pool: SqlitePool,
}

impl Database {
    /// Create a new database connection
    pub async fn new(database_url: &str) -> Result<Self> {
        // Create parent directory if needed
        if let Some(path) = database_url.strip_prefix("sqlite://") {
            if let Some(parent) = Path::new(path).parent() {
                tokio::fs::create_dir_all(parent).await.map_err(|e| {
                    horcrux_common::Error::System(format!("Failed to create DB directory: {}", e))
                })?;
            }
        }

        // Options are applied to EVERY pooled connection (a one-off PRAGMA only
        // reaches the connection it happens to run on): WAL journaling so
        // readers and writers do not block each other; synchronous=FULL (the WAL
        // log is fsynced at every commit: what the API answered "ok" to is on
        // the disk, also after a power cut; NORMAL only syncs at a checkpoint and
        // lost every save of the last seconds to minutes, measured in
        // tools/vmtest/scenarios/db_power_cut.py); and a generous busy_timeout so contention
        // between the pooled connections waits instead of failing with
        // "database is locked" (code 5). Configurable: HORCRUX_DB_BUSY_TIMEOUT_MS.
        let busy_ms = busy_timeout_ms();
        let options = SqliteConnectOptions::from_str(database_url)
            .map_err(|e| horcrux_common::Error::System(format!("Invalid database URL: {}", e)))?
            .create_if_missing(true)
            .journal_mode(SqliteJournalMode::Wal)
            .synchronous(SqliteSynchronous::Full)
            // A deleted row (a disposable domain's VM record, its config, its tasks) is overwritten with zeros in its
            // page instead of staying readable in a free page of the file.
            .pragma("secure_delete", "ON")
            .busy_timeout(Duration::from_millis(busy_ms));

        let pool = SqlitePoolOptions::new()
            .max_connections(32)
            .connect_with(options)
            .await
            .map_err(|e| {
                horcrux_common::Error::System(format!("Database connection failed: {}", e))
            })?;

        tracing::info!(
            "Database connection established (WAL journal mode, synchronous=FULL, {}ms busy_timeout)",
            busy_ms
        );

        Ok(Self { pool })
    }

    /// Run database migrations
    pub async fn migrate(&self) -> Result<()> {
        migrations::run_migrations(&self.pool).await?;
        tracing::info!("Database migrations completed");
        Ok(())
    }

    /// Get the connection pool
    pub fn pool(&self) -> &SqlitePool {
        &self.pool
    }

    // VM operations
    pub async fn list_vms(&self) -> Result<Vec<horcrux_common::VmConfig>> {
        vms::list_vms(&self.pool).await
    }

    pub async fn get_vm(&self, id: &str) -> Result<horcrux_common::VmConfig> {
        vms::get_vm(&self.pool, id).await
    }

    pub async fn create_vm(&self, vm: &horcrux_common::VmConfig) -> Result<()> {
        vms::create_vm(&self.pool, vm).await
    }

    #[allow(dead_code)]
    pub async fn update_vm(&self, vm: &horcrux_common::VmConfig) -> Result<()> {
        vms::update_vm(&self.pool, vm).await
    }

    pub async fn delete_vm(&self, id: &str) -> Result<()> {
        vms::delete_vm(&self.pool, id).await
    }

    /// After something that must leave no trace was deleted (a disposable domain): fold the write-ahead log into the
    /// file and truncate it, so the log no longer holds the old pages. With `secure_delete` on (every connection) the
    /// deleted rows were zeroed in their pages. `full` also runs ONE `VACUUM` per database file (remembered in
    /// the `settings` row `internal.db_scrub_vacuum_done`) to clear the free pages of a database that was used before `secure_delete` was switched on.
    pub async fn scrub(&self, full: bool) -> Result<()> {
        let err = |e: sqlx::Error| horcrux_common::Error::System(format!("database scrub: {e}"));
        if full {
            // the mark lives in the `settings` table (a row nobody edits), so no table is created here
            let done: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM settings WHERE key = 'internal.db_scrub_vacuum_done'",
            )
            .fetch_one(&self.pool)
            .await
            .map_err(err)?;
            if done == 0 {
                sqlx::query("VACUUM")
                    .execute(&self.pool)
                    .await
                    .map_err(err)?;
                sqlx::query(
                    "INSERT OR REPLACE INTO settings (key, value, updated_by, updated_at) \
                     VALUES ('internal.db_scrub_vacuum_done', '1', 'system', strftime('%s','now'))",
                )
                .execute(&self.pool)
                .await
                .map_err(err)?;
            }
        }
        // a reader that is open at that moment makes the checkpoint report `busy` (a row, not an error): try again a few times
        // so that the log really is empty afterwards
        let mut busy = 1_i64;
        for _ in 0..20 {
            let (b, _log, _done): (i64, i64, i64) =
                sqlx::query_as("PRAGMA wal_checkpoint(TRUNCATE)")
                    .fetch_one(&self.pool)
                    .await
                    .map_err(err)?;
            busy = b;
            if busy == 0 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        if busy != 0 {
            tracing::warn!("database scrub: the write-ahead log could not be truncated (a reader kept it busy)");
        }
        Ok(())
    }

    /// Close the database connection
    pub async fn close(&self) {
        self.pool.close().await;
        tracing::info!("Database connection closed");
    }

    /// Health check - verify database connectivity
    pub async fn health_check(&self) -> Result<()> {
        sqlx::query("SELECT 1")
            .fetch_one(&self.pool)
            .await
            .map_err(|e| {
                horcrux_common::Error::System(format!("Database health check failed: {}", e))
            })?;
        Ok(())
    }
}

/// VM database operations
pub mod vms {
    use super::*;
    use horcrux_common::{VmArchitecture, VmConfig, VmHypervisor, VmStatus};

    pub async fn create_vm(pool: &SqlitePool, vm: &VmConfig) -> Result<()> {
        let status_str = format!("{:?}", vm.status).to_lowercase();
        let arch_str = format!("{:?}", vm.architecture).to_lowercase();
        let hypervisor_str = format!("{:?}", vm.hypervisor).to_lowercase();

        sqlx::query(
            "INSERT INTO vms (id, name, hypervisor, memory, cpus, disk_size, status, architecture, disks, display, hardware)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(&vm.id)
        .bind(&vm.name)
        .bind(&hypervisor_str)
        .bind(vm.memory as i64)
        .bind(vm.cpus as i64)
        .bind(vm.disk_size as i64)
        .bind(&status_str)
        .bind(&arch_str)
        .bind(disks_json(vm)?)
        .bind(display_json(vm)?)
        .bind(hardware_json(vm)?)
        .execute(pool)
        .await
        .map_err(|e| horcrux_common::Error::System(format!("Failed to create VM: {}", e)))?;

        Ok(())
    }

    fn disks_json(vm: &VmConfig) -> Result<String> {
        serde_json::to_string(&vm.disks)
            .map_err(|e| horcrux_common::Error::System(format!("Failed to encode VM disks: {}", e)))
    }

    fn display_json(vm: &VmConfig) -> Result<String> {
        serde_json::to_string(&vm.display).map_err(|e| {
            horcrux_common::Error::System(format!("Failed to encode VM display: {}", e))
        })
    }

    fn hardware_json(vm: &VmConfig) -> Result<String> {
        serde_json::to_string(&vm.hardware).map_err(|e| {
            horcrux_common::Error::System(format!("Failed to encode VM hardware: {}", e))
        })
    }

    pub async fn get_vm(pool: &SqlitePool, id: &str) -> Result<VmConfig> {
        let row = sqlx::query("SELECT * FROM vms WHERE id = ?")
            .bind(id)
            .fetch_one(pool)
            .await
            .map_err(|_e| horcrux_common::Error::VmNotFound(id.to_string()))?;

        row_to_vm(&row)
    }

    pub async fn list_vms(pool: &SqlitePool) -> Result<Vec<VmConfig>> {
        let rows = sqlx::query("SELECT * FROM vms ORDER BY name")
            .fetch_all(pool)
            .await
            .map_err(|e| horcrux_common::Error::System(format!("Failed to list VMs: {}", e)))?;

        // Pre-allocate vector with exact capacity for better performance
        let mut vms = Vec::with_capacity(rows.len());
        for row in rows {
            vms.push(row_to_vm(&row)?);
        }

        Ok(vms)
    }

    #[allow(dead_code)]
    pub async fn update_vm(pool: &SqlitePool, vm: &VmConfig) -> Result<()> {
        let status_str = format!("{:?}", vm.status).to_lowercase();
        let arch_str = format!("{:?}", vm.architecture).to_lowercase();
        let hypervisor_str = format!("{:?}", vm.hypervisor).to_lowercase();

        sqlx::query(
            "UPDATE vms SET name = ?, hypervisor = ?, memory = ?, cpus = ?, disk_size = ?,
             status = ?, architecture = ?, disks = ?, display = ?, hardware = ?, updated_at = CURRENT_TIMESTAMP
             WHERE id = ?",
        )
        .bind(&vm.name)
        .bind(&hypervisor_str)
        .bind(vm.memory as i64)
        .bind(vm.cpus as i64)
        .bind(vm.disk_size as i64)
        .bind(&status_str)
        .bind(&arch_str)
        .bind(disks_json(vm)?)
        .bind(display_json(vm)?)
        .bind(hardware_json(vm)?)
        .bind(&vm.id)
        .execute(pool)
        .await
        .map_err(|e| horcrux_common::Error::System(format!("Failed to update VM: {}", e)))?;

        Ok(())
    }

    pub async fn delete_vm(pool: &SqlitePool, id: &str) -> Result<()> {
        let result = sqlx::query("DELETE FROM vms WHERE id = ?")
            .bind(id)
            .execute(pool)
            .await
            .map_err(|e| horcrux_common::Error::System(format!("Failed to delete VM: {}", e)))?;

        if result.rows_affected() == 0 {
            return Err(horcrux_common::Error::VmNotFound(id.to_string()));
        }

        Ok(())
    }

    fn row_to_vm(row: &sqlx::sqlite::SqliteRow) -> Result<VmConfig> {
        use sqlx::Row;
        let status_str: String = row.get("status");
        let arch_str: String = row.get("architecture");
        let hypervisor_str: String = row.get("hypervisor");

        let status = match status_str.as_str() {
            "running" => VmStatus::Running,
            "stopped" => VmStatus::Stopped,
            "paused" => VmStatus::Paused,
            _ => VmStatus::Unknown,
        };

        let architecture = match arch_str.as_str() {
            "x86_64" => VmArchitecture::X86_64,
            "aarch64" => VmArchitecture::Aarch64,
            "riscv64" => VmArchitecture::Riscv64,
            "ppc64le" => VmArchitecture::Ppc64le,
            _ => VmArchitecture::X86_64,
        };

        let hypervisor = match hypervisor_str.as_str() {
            "qemu" => VmHypervisor::Qemu,
            "lxd" => VmHypervisor::Lxd,
            "incus" => VmHypervisor::Incus,
            _ => VmHypervisor::Qemu,
        };

        Ok(VmConfig {
            id: row.get("id"),
            name: row.get("name"),
            hypervisor,
            memory: row.get::<i64, _>("memory") as u64,
            cpus: row.get::<i64, _>("cpus") as u32,
            disk_size: row.get::<i64, _>("disk_size") as u64,
            status,
            architecture,
            disks: serde_json::from_str(&row.get::<String, _>("disks")).unwrap_or_default(),
            display: row
                .try_get::<String, _>("display")
                .ok()
                .and_then(|s| serde_json::from_str(&s).ok())
                .unwrap_or_default(),
            hardware: row
                .try_get::<String, _>("hardware")
                .ok()
                .and_then(|s| serde_json::from_str(&s).ok())
                .unwrap_or_default(),
        })
    }
}

/// User and session database operations
pub mod users {
    use super::*;
    use horcrux_common::auth::{Session, User};
    use sqlx::Row;

    pub async fn create_user(pool: &SqlitePool, user: &User) -> Result<()> {
        sqlx::query(
            "INSERT INTO users (id, username, password_hash, email, role, realm, enabled)
             VALUES (?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(&user.id)
        .bind(&user.username)
        .bind(&user.password_hash)
        .bind(&user.email)
        .bind(&user.role)
        .bind(&user.realm)
        .bind(user.enabled)
        .execute(pool)
        .await
        .map_err(|e| horcrux_common::Error::System(format!("Failed to create user: {}", e)))?;

        Ok(())
    }

    pub async fn get_user_by_username(pool: &SqlitePool, username: &str) -> Result<User> {
        let row = sqlx::query("SELECT * FROM users WHERE username = ? AND enabled = 1")
            .bind(username)
            .fetch_one(pool)
            .await
            .map_err(|_| horcrux_common::Error::AuthenticationFailed)?;

        Ok(row_to_user(&row))
    }

    /// Look up a user by their internal ID (e.g. from a foreign key like
    /// api_keys.user_id), as opposed to their username. These are distinct
    /// values -- the id is a UUID, the username is user-chosen -- and must
    /// not be conflated when resolving a user from a non-username source.
    pub async fn get_user_by_id(pool: &SqlitePool, id: &str) -> Result<User> {
        let row = sqlx::query("SELECT * FROM users WHERE id = ? AND enabled = 1")
            .bind(id)
            .fetch_one(pool)
            .await
            .map_err(|_| horcrux_common::Error::AuthenticationFailed)?;

        Ok(row_to_user(&row))
    }

    pub async fn list_users(pool: &SqlitePool) -> Result<Vec<User>> {
        let rows = sqlx::query("SELECT * FROM users ORDER BY username")
            .fetch_all(pool)
            .await
            .map_err(|e| horcrux_common::Error::System(format!("Failed to list users: {}", e)))?;

        Ok(rows.iter().map(row_to_user).collect())
    }

    #[allow(dead_code)]
    pub async fn delete_user(pool: &SqlitePool, id: &str) -> Result<()> {
        sqlx::query("DELETE FROM users WHERE id = ?")
            .bind(id)
            .execute(pool)
            .await
            .map_err(|e| horcrux_common::Error::System(format!("Failed to delete user: {}", e)))?;

        Ok(())
    }

    pub async fn create_session(pool: &SqlitePool, session: &Session) -> Result<()> {
        let expires_at = session.expires_at.timestamp();

        sqlx::query(
            "INSERT INTO sessions (id, user_id, expires_at)
             VALUES (?, ?, ?)",
        )
        .bind(&session.id)
        .bind(&session.user_id)
        .bind(expires_at)
        .execute(pool)
        .await
        .map_err(|e| horcrux_common::Error::System(format!("Failed to create session: {}", e)))?;

        Ok(())
    }

    pub async fn get_session(pool: &SqlitePool, session_id: &str) -> Result<Session> {
        let row = sqlx::query(
            "SELECT sessions.id AS id, sessions.user_id AS user_id, sessions.expires_at AS expires_at, \
                    users.username AS username, users.realm AS realm \
             FROM sessions JOIN users ON users.id = sessions.user_id \
             WHERE sessions.id = ?",
        )
        .bind(session_id)
        .fetch_one(pool)
        .await
        .map_err(|_| horcrux_common::Error::InvalidSession)?;

        let expires_at_timestamp: i64 = row.get("expires_at");
        let expires_at = chrono::DateTime::from_timestamp(expires_at_timestamp, 0)
            .ok_or_else(|| horcrux_common::Error::System("Invalid timestamp".to_string()))?
            .with_timezone(&chrono::Utc);

        // Check if session is expired
        if expires_at < chrono::Utc::now() {
            return Err(horcrux_common::Error::InvalidSession);
        }

        let id: String = row.get("id");
        Ok(Session {
            id: id.clone(),
            user_id: row.get("user_id"),
            expires_at,
            session_id: id,
            username: row.get("username"),
            realm: row.get("realm"),
            created: 0,
            expires: expires_at_timestamp,
        })
    }

    /// Live (unexpired) sessions with their user, newest first. `user_id`
    /// limits the list to one user.
    pub async fn list_sessions(pool: &SqlitePool, user_id: Option<&str>) -> Result<Vec<Session>> {
        let now = chrono::Utc::now().timestamp();
        let rows = sqlx::query(
            "SELECT sessions.id AS id, sessions.user_id AS user_id, sessions.expires_at AS expires_at, \
                    CAST(strftime('%s', sessions.created_at) AS INTEGER) AS created, \
                    users.username AS username, users.realm AS realm \
             FROM sessions JOIN users ON users.id = sessions.user_id \
             WHERE sessions.expires_at >= ? AND (? IS NULL OR sessions.user_id = ?) \
             ORDER BY sessions.created_at DESC",
        )
        .bind(now)
        .bind(user_id)
        .bind(user_id)
        .fetch_all(pool)
        .await
        .map_err(|e| horcrux_common::Error::System(format!("Failed to list sessions: {}", e)))?;

        let mut out = Vec::with_capacity(rows.len());
        for row in rows {
            let id: String = row.get("id");
            let expires: i64 = row.get("expires_at");
            out.push(Session {
                id: id.clone(),
                user_id: row.get("user_id"),
                expires_at: chrono::DateTime::from_timestamp(expires, 0)
                    .unwrap_or_default()
                    .with_timezone(&chrono::Utc),
                session_id: id,
                username: row.get("username"),
                realm: row.get("realm"),
                created: row.try_get::<i64, _>("created").unwrap_or(0),
                expires,
            });
        }
        Ok(out)
    }

    pub async fn delete_session(pool: &SqlitePool, session_id: &str) -> Result<()> {
        sqlx::query("DELETE FROM sessions WHERE id = ?")
            .bind(session_id)
            .execute(pool)
            .await
            .map_err(|e| {
                horcrux_common::Error::System(format!("Failed to delete session: {}", e))
            })?;

        Ok(())
    }

    pub async fn cleanup_expired_sessions(pool: &SqlitePool) -> Result<()> {
        let now = chrono::Utc::now().timestamp();

        sqlx::query("DELETE FROM sessions WHERE expires_at < ?")
            .bind(now)
            .execute(pool)
            .await
            .map_err(|e| {
                horcrux_common::Error::System(format!("Failed to cleanup sessions: {}", e))
            })?;

        Ok(())
    }

    fn row_to_user(row: &sqlx::sqlite::SqliteRow) -> User {
        User {
            id: row.get("id"),
            username: row.get("username"),
            password_hash: row.get("password_hash"),
            email: row.get("email"),
            role: row.get("role"),
            realm: row.get("realm"),
            enabled: row.get("enabled"),
            roles: Vec::new(),
            comment: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use horcrux_common::{VmArchitecture, VmConfig, VmHypervisor, VmStatus};

    async fn create_test_db() -> Database {
        // Use in-memory database for tests
        let db_url = "sqlite::memory:";

        let db = Database::new(db_url)
            .await
            .expect("Failed to create database");
        db.migrate().await.expect("Failed to run migrations");
        db
    }

    fn create_test_vm_config(id: &str, name: &str) -> VmConfig {
        VmConfig {
            id: id.to_string(),
            name: name.to_string(),
            hypervisor: VmHypervisor::Qemu,
            memory: 2048,
            cpus: 2,
            disk_size: 20 * 1024 * 1024 * 1024,
            status: VmStatus::Stopped,
            architecture: VmArchitecture::X86_64,
            disks: Vec::new(),
            display: Default::default(),
            hardware: Default::default(),
        }
    }

    #[tokio::test]
    async fn migration_027_marks_recorded_disks_as_legacy_bus() {
        // Disks recorded before buses were configurable were all started
        // on QEMU's default bus whatever disk_type said.
        let db = Database::new("sqlite::memory:").await.unwrap();
        db.migrate().await.unwrap();
        sqlx::query(
            "INSERT INTO vms (id, name, hypervisor, memory, cpus, disk_size, status, architecture, disks) \
             VALUES ('old', 'old', 'qemu', 512, 1, 1, 'stopped', 'x86_64', ?)",
        )
        .bind(r#"[{"path":"/v/old.qcow2","size_gb":1,"disk_type":"virtio","cache":"writethrough"},{"path":"/v/b.qcow2","size_gb":2,"disk_type":"virtio","cache":"none"}]"#)
        .execute(db.pool())
        .await
        .unwrap();
        sqlx::query(super::migrations::MIGRATION_027_VM_DISKS_LEGACY_BUS)
            .execute(db.pool())
            .await
            .unwrap();
        let vm = db.get_vm("old").await.unwrap();
        assert_eq!(vm.disks.len(), 2);
        for d in &vm.disks {
            assert_eq!(d.disk_type, "default");
            assert_eq!(d.cache, "");
        }
        assert_eq!(vm.disks[1].path, "/v/b.qcow2");
        assert_eq!(vm.disks[1].size_gb, 2);
    }

    #[tokio::test]
    async fn vm_disks_round_trip_through_the_database() {
        let db = create_test_db().await;
        let mut vm = create_test_vm_config("disk-vm", "Disk VM");
        vm.disks = vec![horcrux_common::VmDisk {
            path: "/var/lib/horcrux/vms/disk-vm.qcow2".to_string(),
            size_gb: 1,
            disk_type: "virtio".to_string(),
            cache: "writethrough".to_string(),
            ..Default::default()
        }];
        vm.display = horcrux_common::VmDisplay {
            protocol: horcrux_common::DisplayProtocol::Spice,
            video: horcrux_common::VideoDevice::Qxl,
            sound: horcrux_common::SoundDevice::IntelHda,
            relative_mouse: false,
            keyboard_layout: None,
            clipboard_agent: false,
            record_console: false,
        };
        db.create_vm(&vm).await.unwrap();
        let got = db.get_vm("disk-vm").await.unwrap();
        assert_eq!(got.display, vm.display);
        assert_eq!(got.disks.len(), 1);
        assert_eq!(got.disks[0].path, "/var/lib/horcrux/vms/disk-vm.qcow2");
        assert_eq!(db.list_vms().await.unwrap()[0].disks.len(), 1);
    }

    #[tokio::test]
    async fn vm_hardware_round_trips_through_create_and_update() {
        use horcrux_common::{BootDevice, NicModel, VmHardware, VmNic};
        let db = create_test_db().await;
        let mut vm = create_test_vm_config("hw-vm", "HW VM");
        db.create_vm(&vm).await.unwrap();
        assert_eq!(
            db.get_vm("hw-vm").await.unwrap().hardware,
            VmHardware::default()
        );
        vm.hardware = VmHardware {
            nets: vec![VmNic {
                model: NicModel::E1000,
                bridge: "vmbr0".into(),
                attach: Default::default(),
                mac: Some("02:00:00:aa:bb:cc".into()),
                vlan: Some(20),
                rate_mbps: None,
                mtu: None,
                queues: None,
                macvtap_multicast: Default::default(),
                pci_slot: None,
                pci_bus: None,
            }],
            cdrom: Some("/var/lib/horcrux/images/install.iso".into()),
            boot: vec![BootDevice::Cdrom, BootDevice::Disk],
            cpu_type: Some("host".into()),
            sockets: Some(2),
            machine: horcrux_common::MachineType::Q35,
            firmware: horcrux_common::Firmware::Ovmf,
            tpm: true,
            ..Default::default()
        };
        db.update_vm(&vm).await.unwrap();
        assert_eq!(db.get_vm("hw-vm").await.unwrap().hardware, vm.hardware);
        assert_eq!(db.list_vms().await.unwrap()[0].hardware, vm.hardware);
    }

    #[tokio::test]
    async fn test_database_connection() {
        let _db = create_test_db().await;
        // If we get here, connection was successful
    }

    #[tokio::test]
    async fn test_vm_crud_operations() {
        let db = create_test_db().await;

        // Create VM
        let vm_config = create_test_vm_config("test-vm-1", "Test VM 1");
        db.create_vm(&vm_config).await.expect("Failed to create VM");

        // Get VM
        let retrieved = db.get_vm("test-vm-1").await.expect("Failed to get VM");
        assert_eq!(retrieved.id, "test-vm-1");
        assert_eq!(retrieved.name, "Test VM 1");
        assert_eq!(retrieved.memory, 2048);
        assert_eq!(retrieved.cpus, 2);

        // List VMs
        let vms = db.list_vms().await.expect("Failed to list VMs");
        assert_eq!(vms.len(), 1);
        assert_eq!(vms[0].id, "test-vm-1");

        // Update VM
        let mut updated_config = retrieved.clone();
        updated_config.name = "Updated Test VM 1".to_string();
        updated_config.memory = 4096;
        db.update_vm(&updated_config)
            .await
            .expect("Failed to update VM");

        let updated = db
            .get_vm("test-vm-1")
            .await
            .expect("Failed to get updated VM");
        assert_eq!(updated.name, "Updated Test VM 1");
        assert_eq!(updated.memory, 4096);

        // Delete VM
        db.delete_vm("test-vm-1")
            .await
            .expect("Failed to delete VM");

        let result = db.get_vm("test-vm-1").await;
        assert!(result.is_err(), "VM should not exist after deletion");
    }

    #[tokio::test]
    async fn test_list_multiple_vms() {
        let db = create_test_db().await;

        // Create multiple VMs
        for i in 1..=5 {
            let vm_config =
                create_test_vm_config(&format!("test-vm-{}", i), &format!("Test VM {}", i));
            db.create_vm(&vm_config).await.expect("Failed to create VM");
        }

        // List all VMs
        let vms = db.list_vms().await.expect("Failed to list VMs");
        assert_eq!(vms.len(), 5);

        // VMs should be sorted by name
        for (i, vm) in vms.iter().enumerate() {
            assert_eq!(vm.name, format!("Test VM {}", i + 1));
        }
    }

    #[tokio::test]
    async fn test_get_nonexistent_vm() {
        let db = create_test_db().await;

        let result = db.get_vm("nonexistent").await;
        assert!(result.is_err());
        match result {
            Err(horcrux_common::Error::VmNotFound(id)) => {
                assert_eq!(id, "nonexistent");
            }
            _ => panic!("Expected VmNotFound error"),
        }
    }

    #[tokio::test]
    async fn test_delete_nonexistent_vm() {
        let db = create_test_db().await;

        let result = db.delete_vm("nonexistent").await;
        assert!(result.is_err());
        match result {
            Err(horcrux_common::Error::VmNotFound(id)) => {
                assert_eq!(id, "nonexistent");
            }
            _ => panic!("Expected VmNotFound error"),
        }
    }

    #[tokio::test]
    async fn test_vm_status_persistence() {
        let db = create_test_db().await;

        // Test all VM statuses
        let statuses = [
            VmStatus::Running,
            VmStatus::Stopped,
            VmStatus::Paused,
            VmStatus::Unknown,
        ];

        for (i, status) in statuses.iter().enumerate() {
            let mut vm_config = create_test_vm_config(
                &format!("test-vm-status-{}", i),
                &format!("Status Test {}", i),
            );
            vm_config.status = status.clone();
            db.create_vm(&vm_config).await.expect("Failed to create VM");

            let retrieved = db
                .get_vm(&format!("test-vm-status-{}", i))
                .await
                .expect("Failed to get VM");
            assert_eq!(retrieved.status, *status);
        }
    }

    #[tokio::test]
    async fn test_vm_architecture_persistence() {
        let db = create_test_db().await;

        let architectures = [
            VmArchitecture::X86_64,
            VmArchitecture::Aarch64,
            VmArchitecture::Riscv64,
            VmArchitecture::Ppc64le,
        ];

        for (i, arch) in architectures.iter().enumerate() {
            let mut vm_config =
                create_test_vm_config(&format!("test-vm-arch-{}", i), &format!("Arch Test {}", i));
            vm_config.architecture = arch.clone();
            db.create_vm(&vm_config).await.expect("Failed to create VM");

            let retrieved = db
                .get_vm(&format!("test-vm-arch-{}", i))
                .await
                .expect("Failed to get VM");
            assert_eq!(retrieved.architecture, *arch);
        }
    }

    #[tokio::test]
    async fn test_vm_hypervisor_persistence() {
        let db = create_test_db().await;

        let hypervisors = [VmHypervisor::Qemu, VmHypervisor::Lxd, VmHypervisor::Incus];

        for (i, hypervisor) in hypervisors.iter().enumerate() {
            let mut vm_config = create_test_vm_config(
                &format!("test-vm-hyp-{}", i),
                &format!("Hypervisor Test {}", i),
            );
            vm_config.hypervisor = hypervisor.clone();
            db.create_vm(&vm_config).await.expect("Failed to create VM");

            let retrieved = db
                .get_vm(&format!("test-vm-hyp-{}", i))
                .await
                .expect("Failed to get VM");
            assert_eq!(retrieved.hypervisor, *hypervisor);
        }
    }
}

/// Persistence for Docker/Podman Compose-style "stacks" - see migration
/// 020 and `container::stack` for the deploy-time logic that calls these.
pub mod stacks {
    use super::*;
    use sqlx::Row;

    #[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
    pub struct StackRecord {
        pub id: String,
        pub name: String,
        pub runtime: String,
        pub compose_yaml: String,
        pub created_at: i64,
        pub updated_at: i64,
    }

    #[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
    pub struct StackServiceRecord {
        pub id: String,
        pub stack_id: String,
        pub service_name: String,
        pub container_id: String,
    }

    pub async fn create_stack(pool: &SqlitePool, stack: &StackRecord) -> Result<()> {
        sqlx::query(
            "INSERT INTO container_stacks (id, name, runtime, compose_yaml, created_at, updated_at)
             VALUES (?, ?, ?, ?, ?, ?)",
        )
        .bind(&stack.id)
        .bind(&stack.name)
        .bind(&stack.runtime)
        .bind(&stack.compose_yaml)
        .bind(stack.created_at)
        .bind(stack.updated_at)
        .execute(pool)
        .await
        .map_err(|e| horcrux_common::Error::System(format!("Failed to create stack: {}", e)))?;
        Ok(())
    }

    pub async fn add_stack_service(
        pool: &SqlitePool,
        svc: &StackServiceRecord,
        created_at: i64,
    ) -> Result<()> {
        sqlx::query(
            "INSERT INTO container_stack_services (id, stack_id, service_name, container_id, created_at)
             VALUES (?, ?, ?, ?, ?)",
        )
        .bind(&svc.id)
        .bind(&svc.stack_id)
        .bind(&svc.service_name)
        .bind(&svc.container_id)
        .bind(created_at)
        .execute(pool)
        .await
        .map_err(|e| horcrux_common::Error::System(format!("Failed to add stack service: {}", e)))?;
        Ok(())
    }

    pub async fn list_stacks(pool: &SqlitePool) -> Result<Vec<StackRecord>> {
        let rows = sqlx::query("SELECT * FROM container_stacks ORDER BY created_at DESC")
            .fetch_all(pool)
            .await
            .map_err(|e| horcrux_common::Error::System(format!("Failed to list stacks: {}", e)))?;
        Ok(rows
            .into_iter()
            .map(|row| StackRecord {
                id: row.get("id"),
                name: row.get("name"),
                runtime: row.get("runtime"),
                compose_yaml: row.get("compose_yaml"),
                created_at: row.get("created_at"),
                updated_at: row.get("updated_at"),
            })
            .collect())
    }

    pub async fn get_stack(pool: &SqlitePool, id: &str) -> Result<Option<StackRecord>> {
        let row = sqlx::query("SELECT * FROM container_stacks WHERE id = ? OR name = ?")
            .bind(id)
            .bind(id)
            .fetch_optional(pool)
            .await
            .map_err(|e| horcrux_common::Error::System(format!("Failed to get stack: {}", e)))?;
        Ok(row.map(|row| StackRecord {
            id: row.get("id"),
            name: row.get("name"),
            runtime: row.get("runtime"),
            compose_yaml: row.get("compose_yaml"),
            created_at: row.get("created_at"),
            updated_at: row.get("updated_at"),
        }))
    }

    pub async fn list_stack_services(
        pool: &SqlitePool,
        stack_id: &str,
    ) -> Result<Vec<StackServiceRecord>> {
        let rows = sqlx::query("SELECT * FROM container_stack_services WHERE stack_id = ?")
            .bind(stack_id)
            .fetch_all(pool)
            .await
            .map_err(|e| {
                horcrux_common::Error::System(format!("Failed to list stack services: {}", e))
            })?;
        Ok(rows
            .into_iter()
            .map(|row| StackServiceRecord {
                id: row.get("id"),
                stack_id: row.get("stack_id"),
                service_name: row.get("service_name"),
                container_id: row.get("container_id"),
            })
            .collect())
    }

    /// Store the compose file a stack is now running (after an update).
    pub async fn update_stack_compose(
        pool: &SqlitePool,
        id: &str,
        compose_yaml: &str,
        updated_at: i64,
    ) -> Result<()> {
        sqlx::query("UPDATE container_stacks SET compose_yaml = ?, updated_at = ? WHERE id = ?")
            .bind(compose_yaml)
            .bind(updated_at)
            .bind(id)
            .execute(pool)
            .await
            .map_err(|e| horcrux_common::Error::System(format!("Failed to update stack: {}", e)))?;
        Ok(())
    }

    pub async fn delete_stack_service(
        pool: &SqlitePool,
        stack_id: &str,
        service_name: &str,
    ) -> Result<()> {
        sqlx::query("DELETE FROM container_stack_services WHERE stack_id = ? AND service_name = ?")
            .bind(stack_id)
            .bind(service_name)
            .execute(pool)
            .await
            .map_err(|e| {
                horcrux_common::Error::System(format!("Failed to remove stack service: {}", e))
            })?;
        Ok(())
    }

    pub async fn delete_stack(pool: &SqlitePool, id: &str) -> Result<()> {
        sqlx::query("DELETE FROM container_stacks WHERE id = ? OR name = ?")
            .bind(id)
            .bind(id)
            .execute(pool)
            .await
            .map_err(|e| horcrux_common::Error::System(format!("Failed to delete stack: {}", e)))?;
        Ok(())
    }

    /// Two processes opening one fresh database together (the API and the update-policy command at
    /// a first start): both must finish, and every migration is recorded exactly once.
    #[tokio::test]
    async fn two_openers_of_a_fresh_database_both_succeed() {
        let dir = tempfile::tempdir().unwrap();
        for round in 0..5 {
            let url = format!(
                "sqlite:{}?mode=rwc",
                dir.path().join(format!("h{round}.db")).display()
            );
            let a = Database::new(&url).await.unwrap();
            let b = Database::new(&url).await.unwrap();
            let (ra, rb) = tokio::join!(a.migrate(), b.migrate());
            ra.unwrap_or_else(|e| panic!("first opener: {e}"));
            rb.unwrap_or_else(|e| panic!("second opener: {e}"));
            let n: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM migrations")
                .fetch_one(a.pool())
                .await
                .unwrap();
            let distinct: i64 = sqlx::query_scalar("SELECT COUNT(DISTINCT name) FROM migrations")
                .fetch_one(a.pool())
                .await
                .unwrap();
            assert_eq!(n, distinct);
        }
    }

    /// A save the API answered "ok" to must survive a power cut: every pooled connection of the node
    /// database runs with synchronous=FULL (2). NORMAL (1) loses the last commits of a WAL.
    /// (tools/vmtest/scenarios/db_power_cut.py proves the loss and the fix in a VM with a real power cut.)
    #[tokio::test]
    async fn every_pooled_connection_is_synchronous_full() {
        let dir = tempfile::tempdir().unwrap();
        let url = format!("sqlite:{}?mode=rwc", dir.path().join("node.db").display());
        let db = Database::new(&url).await.unwrap();
        // hold several connections at once so that the pool really opens more than one
        let mut held = Vec::new();
        for _ in 0..6 {
            held.push(db.pool().acquire().await.unwrap());
        }
        for c in held.iter_mut() {
            let sync: i64 = sqlx::query_scalar("PRAGMA synchronous")
                .fetch_one(&mut **c)
                .await
                .unwrap();
            assert_eq!(
                sync, 2,
                "synchronous=FULL: a confirmed save survives a power cut"
            );
            let mode: String = sqlx::query_scalar("PRAGMA journal_mode")
                .fetch_one(&mut **c)
                .await
                .unwrap();
            assert_eq!(mode, "wal");
        }
    }
}
