//! Audit logging system
//!
//! Provides comprehensive security audit logs for compliance and security monitoring
pub mod database;
pub mod db_log;
pub mod middleware;
pub mod rotation;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::Arc;
use tokio::io::AsyncWriteExt;
use tokio::sync::RwLock;

/// Audit event type
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub enum AuditEventType {
    // Authentication
    Login,
    Logout,
    LoginFailed,
    PasswordChanged,
    TwoFactorEnabled,
    TwoFactorDisabled,

    // Authorization
    PermissionGranted,
    PermissionDenied,
    RoleAssigned,
    RoleRevoked,

    // VM Operations
    VmCreated,
    VmDeleted,
    VmStarted,
    VmStopped,
    VmRestarted,
    VmMigrated,
    VmConfigChanged,
    // Horcrux Console sessions (start/stop, path, denied input)
    ConsoleSessionStarted,
    ConsoleSessionEnded,
    ConsoleAccessDenied,
    /// A file moved through a Horcrux Console session (upload, download or
    /// guest print job; name and size, never the content).
    ConsoleFileTransfer,
    /// A client USB device attached to / detached from a guest through a
    /// Horcrux Console session.
    ConsoleUsb,
    /// Horcrux guest tools installed into a guest through its guest agent
    /// (requested or automatic).
    GuestToolsInstall,
    /// A command run inside a VM through the guest agent
    /// (`POST /api/vms/:id/guest-exec`).
    GuestExec,

    // Storage Operations
    StoragePoolCreated,
    StoragePoolDeleted,
    VolumeCreated,
    VolumeDeleted,
    SnapshotCreated,
    SnapshotDeleted,

    // Backup Operations
    BackupCreated,
    BackupRestored,
    BackupDeleted,

    // Cluster Operations
    NodeAdded,
    NodeRemoved,
    ClusterJoined,
    ClusterLeft,

    // Configuration Changes
    ConfigChanged,
    SecretAccessed,
    CertificateIssued,
    CertificateRevoked,

    // Security Events
    SecurityPolicyChanged,
    FirewallRuleAdded,
    FirewallRuleDeleted,
    SuspiciousActivity,
    /// Text pasted into a VM from the web console (count only, never the text)
    ConsolePaste,
    BruteForceDetected,
}

/// Audit severity level
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
pub enum AuditSeverity {
    Info,
    Warning,
    Error,
    Critical,
}

/// Audit event
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuditEvent {
    pub timestamp: DateTime<Utc>,
    pub event_type: AuditEventType,
    pub severity: AuditSeverity,
    pub user: Option<String>,
    pub source_ip: Option<String>,
    pub resource: Option<String>, // VM ID, storage pool, etc.
    pub action: String,
    pub result: AuditResult,
    pub details: Option<String>,
    pub session_id: Option<String>,
}

/// Audit result
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub enum AuditResult {
    Success,
    Failure,
    Partial,
}

/// Audit logger
pub struct AuditLogger {
    events: Arc<RwLock<Vec<AuditEvent>>>,
    log_file: Option<PathBuf>,
    max_events_memory: usize,
    enabled: Arc<RwLock<bool>>,
    /// Hand-off to the writer task of [`AuditLogger::enqueue`] (started on first use).
    queue: std::sync::OnceLock<tokio::sync::mpsc::Sender<AuditEvent>>,
}

/// Events [`AuditLogger::enqueue`] holds before it falls back to a task per event.
const QUEUE_CAPACITY: usize = 1024;
/// Tries for the audit file before an event is only kept in memory (and logged as an error).
const FILE_TRIES: u32 = 5;

impl AuditLogger {
    pub fn new(log_file: Option<PathBuf>) -> Self {
        const MAX: usize = 10000; // Keep last 10000 events in memory
                                  // The log file is the durable record: reload its tail so the audit
                                  // viewer is not empty after every restart.
        let events = log_file
            .as_deref()
            .map(|p| Self::load_tail(p, MAX))
            .unwrap_or_default();
        Self {
            events: Arc::new(RwLock::new(events)),
            log_file,
            max_events_memory: MAX,
            enabled: Arc::new(RwLock::new(true)),
            queue: std::sync::OnceLock::new(),
        }
    }

    /// The last `max` events of a JSON-lines audit log (unreadable lines are skipped).
    pub fn load_tail(path: &std::path::Path, max: usize) -> Vec<AuditEvent> {
        use std::io::{Read, Seek, SeekFrom};
        let Ok(mut f) = std::fs::File::open(path) else {
            return Vec::new();
        };
        let len = f.metadata().map(|m| m.len()).unwrap_or(0);
        let cap = 16 * 1024 * 1024u64;
        let start = len.saturating_sub(cap);
        if f.seek(SeekFrom::Start(start)).is_err() {
            return Vec::new();
        }
        let mut buf = String::new();
        let mut bytes = Vec::new();
        let _ = f.read_to_end(&mut bytes);
        buf.push_str(&String::from_utf8_lossy(&bytes));
        let mut lines = buf.lines();
        if start > 0 {
            lines.next(); // cut-off first line
        }
        let mut v: Vec<AuditEvent> = lines
            .filter_map(|l| serde_json::from_str::<AuditEvent>(l).ok())
            .collect();
        if v.len() > max {
            v.drain(0..v.len() - max);
        }
        v
    }

    /// Every event in memory, oldest first.
    pub async fn all(&self) -> Vec<AuditEvent> {
        self.events.read().await.clone()
    }

    /// Enable audit logging
    pub async fn enable(&self) {
        let mut enabled = self.enabled.write().await;
        *enabled = true;
        tracing::info!("Audit logging enabled");
    }

    /// Disable audit logging
    pub async fn disable(&self) {
        let mut enabled = self.enabled.write().await;
        *enabled = false;
        tracing::warn!("Audit logging disabled");
    }

    /// Record an event without making the caller wait for the disk: it goes to a bounded
    /// queue drained by one writer task, which retries a failing audit file (1, 2, 4, 8 s).
    /// Nothing is dropped: if the queue is full that is logged as an error and the event
    /// gets a task of its own. Needs a Tokio runtime.
    pub fn enqueue(self: &Arc<Self>, event: AuditEvent) {
        let tx = self.queue.get_or_init(|| {
            let (tx, mut rx) = tokio::sync::mpsc::channel::<AuditEvent>(QUEUE_CAPACITY);
            let me = self.clone();
            tokio::spawn(async move {
                while let Some(e) = rx.recv().await {
                    me.log_retrying(e).await;
                }
            });
            tx
        });
        if let Err(e) = tx.try_send(event) {
            let event = match e {
                tokio::sync::mpsc::error::TrySendError::Full(ev)
                | tokio::sync::mpsc::error::TrySendError::Closed(ev) => ev,
            };
            tracing::error!(
                "audit queue is full ({QUEUE_CAPACITY} events waiting: the disk is slow); writing this record from its own task"
            );
            let me = self.clone();
            tokio::spawn(async move { me.log_retrying(event).await });
        }
    }

    async fn log_retrying(&self, event: AuditEvent) {
        if !*self.enabled.read().await {
            return;
        }
        self.emit_tracing(&event);
        if let Some(ref log_file) = self.log_file {
            let mut pause = std::time::Duration::from_secs(1);
            for attempt in 1..=FILE_TRIES {
                match self.write_to_file(log_file, &event).await {
                    Ok(()) => break,
                    Err(e) if attempt < FILE_TRIES => {
                        tracing::warn!("audit file write failed (try {attempt}): {e}; retrying");
                        tokio::time::sleep(pause).await;
                        pause *= 2;
                    }
                    Err(e) => tracing::error!(
                        "AUDIT RECORD NOT WRITTEN TO THE FILE after {FILE_TRIES} tries ({e}); kept in memory only: {:?} {:?} {}",
                        event.event_type,
                        event.user,
                        event.action
                    ),
                }
            }
        }
        self.push_memory(event).await;
    }

    async fn push_memory(&self, event: AuditEvent) {
        let mut events = self.events.write().await;
        events.push(event);
        if events.len() > self.max_events_memory {
            let drain_count = events.len() - self.max_events_memory;
            events.drain(0..drain_count);
        }
    }

    fn emit_tracing(&self, event: &AuditEvent) {
        match event.severity {
            AuditSeverity::Info => tracing::info!(
                event_type = ?event.event_type,
                user = ?event.user,
                action = %event.action,
                "Audit event"
            ),
            AuditSeverity::Warning => tracing::warn!(
                event_type = ?event.event_type,
                user = ?event.user,
                action = %event.action,
                "Audit event"
            ),
            AuditSeverity::Error => tracing::error!(
                event_type = ?event.event_type,
                user = ?event.user,
                action = %event.action,
                "Audit event"
            ),
            AuditSeverity::Critical => tracing::error!(
                event_type = ?event.event_type,
                user = ?event.user,
                action = %event.action,
                "CRITICAL audit event"
            ),
        }
    }

    /// Log an audit event
    pub async fn log(&self, event: AuditEvent) {
        if !*self.enabled.read().await {
            return;
        }
        // the id and name of a disposable domain are never kept, in memory or in the file
        let mut event = event;
        if let Some(r) = &event.resource {
            event.resource = Some(horcrux_common::redact::apply_str(r).into_owned());
        }
        event.action = horcrux_common::redact::apply_str(&event.action).into_owned();
        if let Some(d) = &event.details {
            event.details = Some(horcrux_common::redact::apply_str(d).into_owned());
        }

        // Log to tracing
        match event.severity {
            AuditSeverity::Info => tracing::info!(
                event_type = ?event.event_type,
                user = ?event.user,
                action = %event.action,
                "Audit event"
            ),
            AuditSeverity::Warning => tracing::warn!(
                event_type = ?event.event_type,
                user = ?event.user,
                action = %event.action,
                "Audit event"
            ),
            AuditSeverity::Error => tracing::error!(
                event_type = ?event.event_type,
                user = ?event.user,
                action = %event.action,
                "Audit event"
            ),
            AuditSeverity::Critical => tracing::error!(
                event_type = ?event.event_type,
                user = ?event.user,
                action = %event.action,
                "CRITICAL audit event"
            ),
        }

        // Write to file if configured
        if let Some(ref log_file) = self.log_file {
            if let Err(e) = self.write_to_file(log_file, &event).await {
                tracing::error!("Failed to write audit log to file: {}", e);
            }
        }

        // Store in memory
        let mut events = self.events.write().await;
        events.push(event);

        // Trim if exceeds max
        if events.len() > self.max_events_memory {
            let drain_count = events.len() - self.max_events_memory;
            events.drain(0..drain_count);
        }
    }

    /// Write event to log file
    async fn write_to_file(
        &self,
        path: &PathBuf,
        event: &AuditEvent,
    ) -> Result<(), std::io::Error> {
        // Create parent directories if needed
        if let Some(parent) = path.parent() {
            tokio::fs::create_dir_all(parent).await?;
        }

        let mut file = tokio::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .await?;

        let json = serde_json::to_string(event).unwrap_or_default();
        // the id of a disposable domain is not written (docs/DOMAINS.md, "Logs and names")
        let json = horcrux_common::redact::apply_str(&json);
        file.write_all(format!("{}\n", json).as_bytes()).await?;
        // tokio's File hands the write to a blocking thread: without a flush a
        // dropped handle can lose the last line (events missing after a restart).
        file.flush().await?;

        Ok(())
    }

    /// Query audit logs
    pub async fn query(
        &self,
        event_type: Option<AuditEventType>,
        user: Option<String>,
        severity: Option<AuditSeverity>,
        start_time: Option<DateTime<Utc>>,
        end_time: Option<DateTime<Utc>>,
        limit: Option<usize>,
    ) -> Vec<AuditEvent> {
        let events = self.events.read().await;

        let filtered: Vec<AuditEvent> = events
            .iter()
            .filter(|e| {
                if let Some(ref et) = event_type {
                    if &e.event_type != et {
                        return false;
                    }
                }

                if let Some(ref u) = user {
                    if e.user.as_ref() != Some(u) {
                        return false;
                    }
                }

                if let Some(ref s) = severity {
                    if &e.severity != s {
                        return false;
                    }
                }

                if let Some(start) = start_time {
                    if e.timestamp < start {
                        return false;
                    }
                }

                if let Some(end) = end_time {
                    if e.timestamp > end {
                        return false;
                    }
                }

                true
            })
            .cloned()
            .collect();

        // Apply limit
        let limit = limit.unwrap_or(100);
        filtered.iter().rev().take(limit).cloned().collect()
    }

    /// Get event count by type
    pub async fn get_event_counts(&self) -> std::collections::HashMap<String, usize> {
        let events = self.events.read().await;
        let mut counts = std::collections::HashMap::new();

        for event in events.iter() {
            let type_str = format!("{:?}", event.event_type);
            *counts.entry(type_str).or_insert(0) += 1;
        }

        counts
    }

    /// Get failed login attempts
    pub async fn get_failed_logins(&self, user: Option<String>, limit: usize) -> Vec<AuditEvent> {
        self.query(
            Some(AuditEventType::LoginFailed),
            user,
            None,
            None,
            None,
            Some(limit),
        )
        .await
    }

    /// Detect brute force attacks
    pub async fn detect_brute_force(&self, threshold: usize, window_minutes: i64) -> Vec<String> {
        let events = self.events.read().await;
        let cutoff_time = Utc::now() - chrono::Duration::minutes(window_minutes);

        let mut failed_attempts: std::collections::HashMap<String, usize> =
            std::collections::HashMap::new();

        for event in events.iter() {
            if event.event_type == AuditEventType::LoginFailed && event.timestamp > cutoff_time {
                if let Some(ref user) = event.user {
                    *failed_attempts.entry(user.clone()).or_insert(0) += 1;
                }
            }
        }

        failed_attempts
            .iter()
            .filter(|(_, &count)| count >= threshold)
            .map(|(user, _)| user.clone())
            .collect()
    }

    /// Get security events
    pub async fn get_security_events(&self, limit: usize) -> Vec<AuditEvent> {
        let events = self.events.read().await;

        events
            .iter()
            .filter(|e| {
                matches!(
                    e.event_type,
                    AuditEventType::SuspiciousActivity
                        | AuditEventType::BruteForceDetected
                        | AuditEventType::PermissionDenied
                )
            })
            .rev()
            .take(limit)
            .cloned()
            .collect()
    }

    /// Export audit logs to file
    pub async fn export(&self, path: &str) -> Result<(), std::io::Error> {
        let events = self.events.read().await;

        let json = serde_json::to_string_pretty(&*events)?;
        tokio::fs::write(path, json).await?;

        Ok(())
    }
}

/// Helper function to create audit event
pub fn create_event(
    event_type: AuditEventType,
    severity: AuditSeverity,
    user: Option<String>,
    source_ip: Option<String>,
    action: String,
    result: AuditResult,
) -> AuditEvent {
    AuditEvent {
        timestamp: Utc::now(),
        event_type,
        severity,
        user,
        source_ip,
        resource: None,
        action,
        result,
        details: None,
        session_id: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ev(n: usize) -> AuditEvent {
        create_event(
            AuditEventType::GuestExec,
            AuditSeverity::Info,
            Some("admin".to_string()),
            None,
            format!("command {n}"),
            AuditResult::Success,
        )
    }

    /// The caller does not wait for the disk, and no record is lost even when far more
    /// events than the queue holds arrive at once: every one lands in memory and in the file.
    #[tokio::test]
    async fn enqueue_returns_at_once_and_loses_nothing() {
        let dir = std::env::temp_dir().join(format!("hx-audit-q-{}", std::process::id()));
        let file = dir.join("audit.log");
        let logger = Arc::new(AuditLogger::new(Some(file.clone())));
        let n = QUEUE_CAPACITY * 2 + 50;
        let t0 = std::time::Instant::now();
        for i in 0..n {
            logger.enqueue(ev(i));
        }
        assert!(
            t0.elapsed() < std::time::Duration::from_secs(1),
            "enqueue must not block on the writer"
        );
        let mut waited = 0;
        while logger.all().await.len() < n && waited < 200 {
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            waited += 1;
        }
        assert_eq!(logger.all().await.len(), n, "records lost in memory");
        let lines = std::fs::read_to_string(&file).unwrap().lines().count();
        assert_eq!(lines, n, "records lost in the audit file");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn test_audit_logging() {
        let logger = AuditLogger::new(None);

        let event = create_event(
            AuditEventType::Login,
            AuditSeverity::Info,
            Some("admin".to_string()),
            Some("192.168.1.100".to_string()),
            "User logged in".to_string(),
            AuditResult::Success,
        );

        logger.log(event).await;

        let events = logger.query(None, None, None, None, None, None).await;
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].user, Some("admin".to_string()));
    }

    #[tokio::test]
    async fn test_query_by_type() {
        let logger = AuditLogger::new(None);

        logger
            .log(create_event(
                AuditEventType::Login,
                AuditSeverity::Info,
                Some("user1".to_string()),
                None,
                "Login".to_string(),
                AuditResult::Success,
            ))
            .await;

        logger
            .log(create_event(
                AuditEventType::VmCreated,
                AuditSeverity::Info,
                Some("user1".to_string()),
                None,
                "VM created".to_string(),
                AuditResult::Success,
            ))
            .await;

        let logins = logger
            .query(Some(AuditEventType::Login), None, None, None, None, None)
            .await;

        assert_eq!(logins.len(), 1);
        assert_eq!(logins[0].event_type, AuditEventType::Login);
    }

    #[tokio::test]
    async fn test_brute_force_detection() {
        let logger = AuditLogger::new(None);

        // Simulate 5 failed login attempts
        for _ in 0..5 {
            logger
                .log(create_event(
                    AuditEventType::LoginFailed,
                    AuditSeverity::Warning,
                    Some("attacker".to_string()),
                    Some("10.0.0.1".to_string()),
                    "Failed login".to_string(),
                    AuditResult::Failure,
                ))
                .await;
        }

        let suspects = logger.detect_brute_force(3, 10).await;
        assert_eq!(suspects.len(), 1);
        assert_eq!(suspects[0], "attacker");
    }

    #[tokio::test]
    async fn test_event_counts() {
        let logger = AuditLogger::new(None);

        logger
            .log(create_event(
                AuditEventType::Login,
                AuditSeverity::Info,
                None,
                None,
                "Login".to_string(),
                AuditResult::Success,
            ))
            .await;

        logger
            .log(create_event(
                AuditEventType::Login,
                AuditSeverity::Info,
                None,
                None,
                "Login".to_string(),
                AuditResult::Success,
            ))
            .await;

        logger
            .log(create_event(
                AuditEventType::VmCreated,
                AuditSeverity::Info,
                None,
                None,
                "VM created".to_string(),
                AuditResult::Success,
            ))
            .await;

        let counts = logger.get_event_counts().await;
        assert_eq!(counts.get("Login"), Some(&2));
        assert_eq!(counts.get("VmCreated"), Some(&1));
    }

    #[tokio::test]
    async fn events_written_to_the_log_file_come_back_after_a_restart() {
        use std::io::Write;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("audit.log");
        let first = AuditLogger::new(Some(path.clone()));
        for i in 0..3 {
            first
                .log(create_event(
                    AuditEventType::Login,
                    AuditSeverity::Info,
                    Some(format!("user{i}")),
                    None,
                    "login".to_string(),
                    AuditResult::Success,
                ))
                .await;
        }
        // a torn/garbage line must not hide the rest
        std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap()
            .write_all(b"{not json\n")
            .unwrap();
        let second = AuditLogger::new(Some(path.clone()));
        let all = second.all().await;
        assert_eq!(all.len(), 3);
        assert_eq!(all[2].user.as_deref(), Some("user2"));
        assert_eq!(
            AuditLogger::load_tail(&path, 2).len(),
            2,
            "limited to the newest"
        );
        assert!(AuditLogger::load_tail(&dir.path().join("none"), 5).is_empty());
    }
}
