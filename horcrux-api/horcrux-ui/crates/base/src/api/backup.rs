//! Backup & restore API client (mirrors horcrux-api `backup` types; checked
//! against the live API by tests/api_contract.rs).
use super::{delete_json, fetch_json, post_json, put_json, ApiError};
use serde::{Deserialize, Serialize};

/// A backup in the catalog (`GET /api/backups`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Backup {
    pub id: String,
    /// "vm" or "container".
    pub target_type: String,
    pub target_id: String,
    pub target_name: String,
    /// Unix time the backup was taken.
    pub timestamp: i64,
    /// Archive size in bytes.
    pub size: u64,
    pub mode: String,
    pub compression: String,
    pub path: String,
    #[serde(default)]
    pub storage: String,
    #[serde(default)]
    pub config_included: bool,
    #[serde(default)]
    pub notes: Option<String>,
    #[serde(default)]
    pub protected: bool,
    #[serde(default)]
    pub sha256: String,
    #[serde(default)]
    pub job_id: Option<String>,
    #[serde(default)]
    pub verify_state: Option<String>,
    #[serde(default)]
    pub verified_at: Option<i64>,
    #[serde(default)]
    pub verify_error: Option<String>,
}

/// `POST /api/backups`
#[derive(Debug, Clone, Default, Serialize)]
pub struct CreateBackupRequest {
    pub target_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_type: Option<String>,
    pub storage: String,
    pub mode: String,
    pub compression: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
    pub protected: bool,
}

/// `PUT /api/backups/:id`
#[derive(Debug, Clone, Default, Serialize)]
pub struct UpdateBackupRequest {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub protected: Option<bool>,
}

/// `POST /api/backups/:id/restore`
#[derive(Debug, Clone, Default, Serialize)]
pub struct RestoreRequest {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub force: bool,
    pub start: bool,
    /// VMs: storage pool the restored disks go to (None = VM storage dir).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub storage: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RestoreResult {
    pub backup_id: String,
    pub target_type: String,
    pub target_id: String,
    pub name: String,
    pub replaced: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VerifyResult {
    pub backup_id: String,
    pub ok: bool,
    pub checked_at: i64,
    pub files_checked: usize,
    pub error: Option<String>,
}

/// `GET/PUT /api/backups/verify-schedule`: the nightly check of the backups (on by default).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VerifySchedule {
    pub enabled: bool,
    pub window_start: String,
    pub window_end: String,
    pub byte_budget_gb: u64,
    pub after_job_check: bool,
    pub repeat_alarm_days: u32,
    #[serde(default)]
    pub storages: std::collections::BTreeMap<String, StorageVerify>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StorageVerify {
    pub enabled: bool,
    #[serde(default)]
    pub byte_budget_gb: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VerifyLastRun {
    pub started_at: i64,
    pub finished_at: i64,
    pub checked: usize,
    pub failed: usize,
    pub bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VerifyAlarm {
    pub backup_id: String,
    pub target_id: String,
    pub target_name: String,
    pub storage: String,
    pub backup_timestamp: i64,
    pub reason: String,
    pub raised_at: i64,
}

/// `GET /api/backups/verify-status`
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VerifyStatus {
    pub enabled: bool,
    pub in_window_now: bool,
    pub window: String,
    #[serde(default)]
    pub last_run: Option<VerifyLastRun>,
    pub backups: usize,
    pub verified_ok: usize,
    pub failed: usize,
    pub never_verified: usize,
    #[serde(default)]
    pub oldest_verified_at: Option<i64>,
    pub oldest_verified_age_seconds: i64,
    #[serde(default)]
    pub open_alarms: Vec<VerifyAlarm>,
}

/// keep-* retention options (Proxmox prune semantics).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Retention {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keep_last: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keep_hourly: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keep_daily: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keep_weekly: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keep_monthly: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keep_yearly: Option<u32>,
}

impl Retention {
    /// "last 3, daily 7" style summary ("keep all" when empty).
    pub fn summary(&self) -> String {
        let parts: Vec<String> = [
            ("last", self.keep_last),
            ("hourly", self.keep_hourly),
            ("daily", self.keep_daily),
            ("weekly", self.keep_weekly),
            ("monthly", self.keep_monthly),
            ("yearly", self.keep_yearly),
        ]
        .iter()
        .filter_map(|(n, v)| v.filter(|v| *v > 0).map(|v| format!("{n} {v}")))
        .collect();
        if parts.is_empty() {
            "keep all".to_string()
        } else {
            parts.join(", ")
        }
    }

    /// Parse the six keep-* form fields (blank = unset).
    pub fn from_fields(fields: [&str; 6]) -> Result<Self, String> {
        let p = |s: &str, name: &str| -> Result<Option<u32>, String> {
            let s = s.trim();
            if s.is_empty() {
                return Ok(None);
            }
            s.parse::<u32>()
                .map(Some)
                .map_err(|_| format!("{name} must be a whole number"))
        };
        Ok(Self {
            keep_last: p(fields[0], "Keep last")?,
            keep_hourly: p(fields[1], "Keep hourly")?,
            keep_daily: p(fields[2], "Keep daily")?,
            keep_weekly: p(fields[3], "Keep weekly")?,
            keep_monthly: p(fields[4], "Keep monthly")?,
            keep_yearly: p(fields[5], "Keep yearly")?,
        })
    }
}

/// `POST /api/backups/prune`
#[derive(Debug, Clone, Serialize)]
pub struct PruneRequest {
    pub target_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub storage: Option<String>,
    #[serde(flatten)]
    pub policy: Retention,
    pub dry_run: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PruneDecision {
    pub backup_id: String,
    pub timestamp: i64,
    /// "keep", "remove" or "protected".
    pub mark: String,
}

/// `GET /api/backup-storages`
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BackupStorage {
    pub id: String,
    /// Human name (pool name); older servers omit it.
    #[serde(default)]
    pub name: String,
    pub path: String,
    pub kind: String,
    pub available_gb: Option<u64>,
    pub total_gb: Option<u64>,
}

/// Scheduled backup job (`/api/backup-jobs`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct BackupJob {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub comment: Option<String>,
    #[serde(default)]
    pub enabled: bool,
    pub schedule: String,
    #[serde(default)]
    pub targets: Vec<String>,
    /// Every VM and container at run time (new guests included), minus
    /// `exclude`.
    #[serde(default)]
    pub all_guests: bool,
    #[serde(default)]
    pub exclude: Vec<String>,
    #[serde(default)]
    pub storage: String,
    #[serde(default)]
    pub mode: String,
    #[serde(default)]
    pub compression: String,
    #[serde(default)]
    pub retention: Retention,
    #[serde(default)]
    pub notify: Option<String>,
    /// Offsite targets each backup of the job is copied to.
    #[serde(default)]
    pub copy_to: Vec<String>,
    #[serde(default, skip_serializing)]
    pub last_run: Option<i64>,
    #[serde(default, skip_serializing)]
    pub last_status: Option<String>,
    #[serde(default, skip_serializing)]
    pub last_error: Option<String>,
    #[serde(default, skip_serializing)]
    pub next_run: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunStarted {
    pub job_id: String,
    pub started: bool,
}

pub async fn list_backups() -> Result<Vec<Backup>, ApiError> {
    fetch_json("/backups").await
}

pub async fn create_backup(req: &CreateBackupRequest) -> Result<Backup, ApiError> {
    post_json("/backups", req).await
}

pub async fn update_backup(id: &str, req: &UpdateBackupRequest) -> Result<Backup, ApiError> {
    put_json(&format!("/backups/{}", id), req).await
}

pub async fn delete_backup(id: &str) -> Result<(), ApiError> {
    delete_json(&format!("/backups/{}", id)).await
}

pub async fn restore_backup(id: &str, req: &RestoreRequest) -> Result<RestoreResult, ApiError> {
    post_json(&format!("/backups/{}/restore", id), req).await
}

pub async fn verify_backup(id: &str) -> Result<VerifyResult, ApiError> {
    post_json(&format!("/backups/{}/verify", id), &serde_json::json!({})).await
}

pub async fn verify_status() -> Result<VerifyStatus, ApiError> {
    fetch_json("/backups/verify-status").await
}

pub async fn verify_schedule() -> Result<VerifySchedule, ApiError> {
    fetch_json("/backups/verify-schedule").await
}

pub async fn save_verify_schedule(s: &VerifySchedule) -> Result<VerifySchedule, ApiError> {
    put_json("/backups/verify-schedule", s).await
}

pub async fn prune_backups(req: &PruneRequest) -> Result<Vec<PruneDecision>, ApiError> {
    post_json("/backups/prune", req).await
}

pub async fn list_backup_storages() -> Result<Vec<BackupStorage>, ApiError> {
    fetch_json("/backup-storages").await
}

pub async fn list_backup_jobs() -> Result<Vec<BackupJob>, ApiError> {
    fetch_json("/backup-jobs").await
}

pub async fn create_backup_job(job: &BackupJob) -> Result<BackupJob, ApiError> {
    post_json("/backup-jobs", job).await
}

pub async fn update_backup_job(id: &str, job: &BackupJob) -> Result<BackupJob, ApiError> {
    put_json(&format!("/backup-jobs/{}", id), job).await
}

pub async fn delete_backup_job(id: &str) -> Result<(), ApiError> {
    delete_json(&format!("/backup-jobs/{}", id)).await
}

pub async fn run_backup_job(id: &str) -> Result<RunStarted, ApiError> {
    post_json(&format!("/backup-jobs/{}/run", id), &serde_json::json!({})).await
}

/// An offsite target (`/api/backup-targets`); the secret key never comes back.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Target {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub endpoint: String,
    #[serde(default)]
    pub region: String,
    pub bucket: String,
    #[serde(default)]
    pub prefix: String,
    #[serde(default)]
    pub access_key: String,
    #[serde(default = "yes")]
    pub path_style: bool,
    #[serde(default)]
    pub bandwidth_kib_s: u64,
    #[serde(default)]
    pub last_test_at: Option<i64>,
    #[serde(default)]
    pub last_test_ok: Option<bool>,
    #[serde(default)]
    pub last_test_error: Option<String>,
    /// Copies are encrypted on the node before upload.
    #[serde(default)]
    pub encrypted: bool,
    /// Only in the answer to create: shown once, never returned again.
    #[serde(default)]
    pub recovery_key: Option<String>,
    #[serde(default)]
    pub keep_last: u32,
    #[serde(default)]
    pub keep_days: u32,
    #[serde(default)]
    pub lock_days: u32,
    /// "" | "none" | "delete-refused" | "object-lock" (from the last test)
    #[serde(default)]
    pub protection: String,
    /// Would the copies survive a hacked node? None = not tested yet.
    #[serde(default)]
    pub protects_against_hacked_node: Option<bool>,
    #[serde(default)]
    pub protection_text: String,
    #[serde(default = "default_sample_mb")]
    pub verify_sample_mb: u32,
    /// The last verify of the copies at this target (None = never).
    #[serde(default)]
    pub verify: Option<RemoteVerify>,
}

fn default_sample_mb() -> u32 {
    256
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RemoteProblem {
    #[serde(default)]
    pub backup_id: String,
    pub reason: String,
}

/// Result of verifying the copies at a target (cheap check + sampled download with hash).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RemoteVerify {
    #[serde(default)]
    pub last_at: Option<i64>,
    #[serde(default)]
    pub last_ok: Option<bool>,
    #[serde(default)]
    pub last_error: Option<String>,
    #[serde(default)]
    pub backups_checked: u32,
    #[serde(default)]
    pub problems: Vec<RemoteProblem>,
    #[serde(default)]
    pub sampled_objects: u32,
    #[serde(default)]
    pub sampled_bytes: u64,
}

/// What a retention run at a target did.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct RetentionReport {
    #[serde(default)]
    pub removed_backups: Vec<String>,
    #[serde(default)]
    pub kept_backups: u32,
    #[serde(default)]
    pub removed_chunks: u32,
    #[serde(default)]
    pub refused: u32,
    #[serde(default)]
    pub note: String,
}

fn yes() -> bool {
    true
}

/// `POST /api/backup-targets`
#[derive(Debug, Clone, Default, Serialize)]
pub struct TargetInput {
    pub id: String,
    pub name: String,
    pub endpoint: String,
    pub region: String,
    pub bucket: String,
    pub prefix: String,
    pub path_style: bool,
    pub access_key: String,
    pub secret_key: String,
    pub bandwidth_kib_s: u64,
    pub keep_last: u32,
    pub keep_days: u32,
    pub lock_days: u32,
    pub verify_sample_mb: u32,
    pub encrypt: bool,
    /// Recovery key of an encrypted target, for a node that lacks the key.
    pub recovery_key: Option<String>,
}

impl TargetInput {
    /// The same settings without the secret (an update keeps the stored one).
    pub fn clone_for_update(&self) -> Self {
        Self {
            secret_key: String::new(),
            ..self.clone()
        }
    }
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct TestStep {
    pub name: String,
    pub ok: bool,
    pub ms: u64,
    pub detail: String,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct TargetTest {
    pub ok: bool,
    pub steps: Vec<TestStep>,
}

/// A backup found at a target.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct RemoteBackup {
    pub id: String,
    pub target_type: String,
    pub target_id: String,
    pub target_name: String,
    pub timestamp: i64,
    pub size: u64,
    #[serde(default)]
    pub source_node: String,
}

/// State of one copy of a backup to a target.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct CopyTask {
    pub backup_id: String,
    pub target_id: String,
    /// "pending" | "running" | "done" | "failed"
    pub state: String,
    #[serde(default)]
    pub size: u64,
    #[serde(default)]
    pub bytes_done: u64,
    #[serde(default)]
    pub error: Option<String>,
}

pub async fn list_backup_targets() -> Result<Vec<Target>, ApiError> {
    fetch_json("/backup-targets").await
}

pub async fn add_backup_target(t: &TargetInput) -> Result<Target, ApiError> {
    post_json("/backup-targets", t).await
}

pub async fn update_backup_target(id: &str, t: &TargetInput) -> Result<Target, ApiError> {
    put_json(&format!("/backup-targets/{}", id), t).await
}

pub async fn delete_backup_target(id: &str) -> Result<(), ApiError> {
    delete_json(&format!("/backup-targets/{}", id)).await
}

/// Another Horcrux node this node pulls backups from (`/api/backup-pulls`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PullSource {
    pub id: String,
    pub name: String,
    pub address: String,
    #[serde(default)]
    pub every_minutes: u32,
    #[serde(default)]
    pub keep_last: u32,
    #[serde(default)]
    pub last_run_at: Option<i64>,
    #[serde(default)]
    pub last_ok: Option<bool>,
    #[serde(default)]
    pub last_error: Option<String>,
    #[serde(default)]
    pub last_new: u32,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct PullInput {
    pub id: String,
    pub name: String,
    pub address: String,
    pub every_minutes: u32,
    pub keep_last: u32,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct PullReport {
    #[serde(default)]
    pub new_backups: Vec<String>,
    #[serde(default)]
    pub skipped: u32,
    #[serde(default)]
    pub failed: Vec<String>,
    #[serde(default)]
    pub bytes: u64,
    #[serde(default)]
    pub removed: Vec<String>,
}

pub async fn list_backup_pulls() -> Result<Vec<PullSource>, ApiError> {
    fetch_json("/backup-pulls").await
}

pub async fn add_backup_pull(p: &PullInput) -> Result<PullSource, ApiError> {
    post_json("/backup-pulls", p).await
}

pub async fn delete_backup_pull(id: &str) -> Result<(), ApiError> {
    delete_json(&format!("/backup-pulls/{}", id)).await
}

pub async fn run_backup_pull(id: &str) -> Result<PullReport, ApiError> {
    post_json(
        &format!("/backup-pulls/{}/run", id),
        &serde_json::json!({}),
    )
    .await
}

pub async fn prune_backup_target(id: &str) -> Result<RetentionReport, ApiError> {
    post_json(
        &format!("/backup-targets/{}/prune", id),
        &serde_json::json!({}),
    )
    .await
}

pub async fn verify_backup_target(id: &str) -> Result<RemoteVerify, ApiError> {
    post_json(
        &format!("/backup-targets/{}/verify", id),
        &serde_json::json!({}),
    )
    .await
}

pub async fn test_backup_target(id: &str) -> Result<TargetTest, ApiError> {
    post_json(
        &format!("/backup-targets/{id}/test"),
        &serde_json::json!({}),
    )
    .await
}

pub async fn list_target_backups(id: &str) -> Result<Vec<RemoteBackup>, ApiError> {
    fetch_json(&format!("/backup-targets/{}/backups", id)).await
}

pub async fn restore_from_target(
    target: &str,
    backup_id: &str,
    req: &RestoreRequest,
) -> Result<RestoreResult, ApiError> {
    let mut body = serde_json::to_value(req).unwrap_or_default();
    body["backup_id"] = serde_json::json!(backup_id);
    post_json(&format!("/backup-targets/{}/restore", target), &body).await
}

pub async fn list_copies() -> Result<Vec<CopyTask>, ApiError> {
    fetch_json("/backup-copies").await
}

pub async fn copy_backup(id: &str, target: &str) -> Result<CopyTask, ApiError> {
    post_json(
        &format!("/backups/{id}/copy"),
        &serde_json::json!({"target_id": target}),
    )
    .await
}

/// Human-readable byte count.
pub fn format_bytes(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut v = bytes as f64;
    let mut u = 0;
    while v >= 1024.0 && u < UNITS.len() - 1 {
        v /= 1024.0;
        u += 1;
    }
    if u == 0 {
        format!("{} B", bytes)
    } else {
        format!("{:.1} {}", v, UNITS[u])
    }
}

/// Date/time of a unix timestamp in the browser's zone (the shared formatter).
pub fn format_time(ts: i64) -> String {
    crate::utils::format_local(ts)
}

/// "3 h", "2 d": how long ago, for the verify status line.
pub fn format_age(secs: i64) -> String {
    match secs {
        s if s < 120 => format!("{s} s"),
        s if s < 7200 => format!("{} min", s / 60),
        s if s < 172_800 => format!("{} h", s / 3600),
        s => format!("{} d", s / 86_400),
    }
}

/// What the UI shows for a backup storage id: the pool name when the server
/// sent one, else the id (pool ids are UUIDs, which users never chose).
pub fn storage_label(id: &str, storages: &[BackupStorage]) -> String {
    storages
        .iter()
        .find(|s| s.id == id)
        .map(|s| {
            if s.name.is_empty() {
                s.id.clone()
            } else {
                s.name.clone()
            }
        })
        .unwrap_or_else(|| id.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retention_fields_and_summary() {
        let r = Retention::from_fields(["3", "", "7", " ", "", ""]).unwrap();
        assert_eq!(r.keep_last, Some(3));
        assert_eq!(r.keep_daily, Some(7));
        assert_eq!(r.summary(), "last 3, daily 7");
        assert_eq!(Retention::default().summary(), "keep all");
        assert!(Retention::from_fields(["x", "", "", "", "", ""]).is_err());
    }

    #[test]
    fn prune_request_flattens_policy() {
        let v = serde_json::to_value(PruneRequest {
            target_id: "vm1".into(),
            storage: None,
            policy: Retention {
                keep_last: Some(2),
                ..Default::default()
            },
            dry_run: true,
        })
        .unwrap();
        assert_eq!(
            v,
            serde_json::json!({"target_id": "vm1", "keep_last": 2, "dry_run": true})
        );
    }

    #[test]
    fn bytes() {
        assert_eq!(format_bytes(512), "512 B");
        assert_eq!(format_bytes(1536), "1.5 KiB");
        assert_eq!(format_bytes(3 * 1024 * 1024 * 1024), "3.0 GiB");
    }
}
