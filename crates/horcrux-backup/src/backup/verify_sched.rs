//! Backups are checked by themselves, and somebody hears of a bad one.
//!
//! * A rolling, low-priority verify: each night, inside a window (default 02:00-05:00), the backups with the
//!   OLDEST `verified_at` (never verified first) are verified with the existing [`BackupManager::verify_backup`]
//!   logic until a byte budget per storage (default 200 GB) is used. The window only decides when a NEW verify
//!   may start; a verify that has started runs to its end. The verify runs on its own thread in the idle IO
//!   class (`ioprio_set`, nice 19, inherited by the blocking threads and child processes it starts); it never
//!   starts while a backup or restore of the same storage runs. After a restart of the service the pass goes on
//!   by itself: the choice is "oldest verified_at", and tonight's byte budget is in the database.
//! * A cheap check right after a backup job (`quick_check`): a job whose new backup fails it is red.
//! * One alarm per bad backup (`VerifyAlarm`), a closing message when a newer backup of the guest is good, and
//!   optionally a repeat every N days (default: none).
//! * Settings, state and alarms live in the database (`config_objects`), never in a config file.
use super::{Backup, BackupManager, Compression, VerifyResult};
use futures::future::BoxFuture;
use horcrux_common::{Error, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::Arc;

const GB: u64 = 1_000_000_000;
/// A backup verified less than this long ago is not picked again (so a few backups are not re-read all night).
const MIN_GAP_SECS: i64 = 20 * 3600;

fn yes() -> bool {
    true
}

/// Per-storage override (key = storage label as in `Backup::storage`: "local", a pool id or a directory).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StorageVerify {
    #[serde(default = "yes")]
    pub enabled: bool,
    /// Budget of this storage per night in GB; default: the global budget.
    #[serde(default)]
    pub byte_budget_gb: Option<u64>,
}

/// `GET/PUT /api/backups/verify-schedule`. Default: on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct VerifySettings {
    pub enabled: bool,
    /// "HH:MM" local time; the end may be before the start (window over midnight).
    pub window_start: String,
    pub window_end: String,
    /// GB read per night and storage (raw payload bytes of the verified backups).
    pub byte_budget_gb: u64,
    /// Cheap check after every backup job; a failure makes the job red.
    pub after_job_check: bool,
    /// 0 = the alarm is sent once. N = repeat every N days while the backup is bad and nothing newer is good.
    pub repeat_alarm_days: u32,
    pub storages: BTreeMap<String, StorageVerify>,
}

impl Default for VerifySettings {
    fn default() -> Self {
        Self {
            enabled: true,
            window_start: "02:00".into(),
            window_end: "05:00".into(),
            byte_budget_gb: 200,
            after_job_check: true,
            repeat_alarm_days: 0,
            storages: BTreeMap::new(),
        }
    }
}

/// `PUT /api/backups/verify-schedule`: only the fields that are sent change. A storage entry of `null` removes it.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct VerifySettingsUpdate {
    pub enabled: Option<bool>,
    pub window_start: Option<String>,
    pub window_end: Option<String>,
    pub byte_budget_gb: Option<u64>,
    pub after_job_check: Option<bool>,
    pub repeat_alarm_days: Option<u32>,
    pub storages: Option<BTreeMap<String, Option<StorageVerify>>>,
}

fn parse_hhmm(s: &str) -> Option<u32> {
    let (h, m) = s.trim().split_once(':')?;
    let (h, m): (u32, u32) = (h.parse().ok()?, m.parse().ok()?);
    (h < 24 && m < 60 && s.trim().len() == 5).then_some(h * 60 + m)
}

impl VerifySettings {
    pub fn validate(&self) -> Result<()> {
        let (s, e) = (parse_hhmm(&self.window_start), parse_hhmm(&self.window_end));
        match (s, e) {
            (Some(s), Some(e)) if s != e => {}
            (Some(_), Some(_)) => {
                return Err(Error::Validation(
                    "the verify window must not start and end at the same time".into(),
                ))
            }
            _ => {
                return Err(Error::Validation(
                    "window_start and window_end must be HH:MM (00:00 - 23:59)".into(),
                ))
            }
        }
        if self.byte_budget_gb == 0 || self.byte_budget_gb > 1_000_000 {
            return Err(Error::Validation(
                "byte_budget_gb must be between 1 and 1000000".into(),
            ));
        }
        if self.repeat_alarm_days > 365 {
            return Err(Error::Validation(
                "repeat_alarm_days must be 0 (never) to 365".into(),
            ));
        }
        for (k, v) in &self.storages {
            if k.trim().is_empty() {
                return Err(Error::Validation("a storage name is empty".into()));
            }
            if v.byte_budget_gb == Some(0) {
                return Err(Error::Validation(format!(
                    "the byte budget of storage '{k}' must be at least 1 GB"
                )));
            }
        }
        Ok(())
    }

    fn apply(&mut self, u: VerifySettingsUpdate) {
        if let Some(v) = u.enabled {
            self.enabled = v;
        }
        if let Some(v) = u.window_start {
            self.window_start = v.trim().to_string();
        }
        if let Some(v) = u.window_end {
            self.window_end = v.trim().to_string();
        }
        if let Some(v) = u.byte_budget_gb {
            self.byte_budget_gb = v;
        }
        if let Some(v) = u.after_job_check {
            self.after_job_check = v;
        }
        if let Some(v) = u.repeat_alarm_days {
            self.repeat_alarm_days = v;
        }
        for (k, v) in u.storages.unwrap_or_default() {
            match v {
                Some(v) => {
                    self.storages.insert(k, v);
                }
                None => {
                    self.storages.remove(&k);
                }
            }
        }
    }

    /// Is `at` (local time) inside the window?
    pub fn in_window(&self, at: chrono::DateTime<chrono::Local>) -> bool {
        use chrono::Timelike;
        let (Some(s), Some(e)) = (parse_hhmm(&self.window_start), parse_hhmm(&self.window_end))
        else {
            return false;
        };
        let t = at.hour() * 60 + at.minute();
        if s < e {
            t >= s && t < e
        } else {
            t >= s || t < e
        }
    }

    /// The date the current window started on ("night key"): the budget belongs to it.
    fn night_key(&self, at: chrono::DateTime<chrono::Local>) -> String {
        use chrono::Timelike;
        let (s, e) = (
            parse_hhmm(&self.window_start).unwrap_or(0),
            parse_hhmm(&self.window_end).unwrap_or(0),
        );
        let t = at.hour() * 60 + at.minute();
        let d = if s > e && t < e {
            at.date_naive() - chrono::Duration::days(1)
        } else {
            at.date_naive()
        };
        d.to_string()
    }

    fn storage_enabled(&self, s: &str) -> bool {
        self.storages.get(s).is_none_or(|v| v.enabled)
    }

    fn budget_bytes(&self, s: &str) -> u64 {
        self.storages
            .get(s)
            .and_then(|v| v.byte_budget_gb)
            .unwrap_or(self.byte_budget_gb)
            .saturating_mul(GB)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LastRun {
    pub started_at: i64,
    pub finished_at: i64,
    pub checked: usize,
    pub failed: usize,
    pub bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunningVerify {
    pub backup_id: String,
    pub started_at: i64,
}

/// What survives a restart of the service.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct VerifyState {
    /// Night key (date the window started) the byte counts belong to.
    pub night: String,
    /// Raw bytes verified tonight per storage.
    pub night_bytes: BTreeMap<String, u64>,
    pub last_run: Option<LastRun>,
    pub running: Option<RunningVerify>,
}

/// One alarm per bad backup.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerifyAlarm {
    pub backup_id: String,
    pub target_id: String,
    pub target_name: String,
    pub storage: String,
    /// Time the bad backup was taken.
    pub backup_timestamp: i64,
    pub reason: String,
    pub raised_at: i64,
    /// Last time the alarm text was sent (raised or repeated).
    pub last_sent: i64,
    pub open: bool,
    #[serde(default)]
    pub closed_at: Option<i64>,
    #[serde(default)]
    pub closed_by: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum VerifyEventKind {
    /// A backup cannot be restored (alarm raised or repeated).
    Bad,
    /// The problem is over (closing message).
    Good,
}

/// Handed to the alert path of horcrux-api.
#[derive(Debug, Clone, Serialize)]
pub struct VerifyEvent {
    pub kind: VerifyEventKind,
    pub backup_id: String,
    pub target_id: String,
    pub message: String,
}

pub type VerifyHook = Arc<dyn Fn(VerifyEvent) -> BoxFuture<'static, ()> + Send + Sync>;

/// Counts a running backup or restore on a storage; removed on drop.
pub(super) struct StorageActivity<'a> {
    mgr: &'a BackupManager,
    label: String,
}

impl Drop for StorageActivity<'_> {
    fn drop(&mut self) {
        let mut g = self.mgr.active.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(n) = g.get_mut(&self.label) {
            *n -= 1;
            if *n == 0 {
                g.remove(&self.label);
            }
        }
    }
}

/// `GET /api/backups/verify-status`
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VerifyStatus {
    pub enabled: bool,
    pub in_window_now: bool,
    pub window: String,
    pub last_run: Option<LastRun>,
    pub running: Option<RunningVerify>,
    pub backups: usize,
    pub verified_ok: usize,
    /// Backups whose last verify failed.
    pub failed: usize,
    pub never_verified: usize,
    /// Oldest `verified_at` (a never-verified backup counts from the time it was taken), unix time.
    pub oldest_verified_at: Option<i64>,
    pub oldest_verified_age_seconds: i64,
    pub open_alarms: Vec<VerifyAlarm>,
    pub storages: Vec<StorageVerifyStatus>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StorageVerifyStatus {
    pub storage: String,
    pub enabled: bool,
    pub backups: usize,
    pub failed: usize,
    pub never_verified: usize,
    pub oldest_verified_at: Option<i64>,
    pub bytes_tonight: u64,
    pub budget_bytes: u64,
}

/// What one pass did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PassOutcome {
    pub checked: usize,
    pub failed: usize,
    pub bytes: u64,
}

fn now() -> i64 {
    chrono::Utc::now().timestamp()
}

/// Idle IO class + nice 19 for the calling thread (inherited by threads and processes it creates).
fn set_idle_priority() {
    // IOPRIO_WHO_PROCESS = 1, who 0 = this thread, class IDLE = 3 (shift 13)
    unsafe {
        nix::libc::syscall(nix::libc::SYS_ioprio_set, 1, 0, 3 << 13);
        nix::libc::setpriority(nix::libc::PRIO_PROCESS, 0, 19);
    }
}

/// The IO class of the calling thread (3 = idle).
pub fn current_io_class() -> i32 {
    let v = unsafe { nix::libc::syscall(nix::libc::SYS_ioprio_get, 1, 0) };
    if v < 0 {
        -1
    } else {
        (v >> 13) as i32
    }
}

/// Run `f` on a thread of its own with a private runtime, in the idle IO class. The blocking threads and
/// child processes (`qemu-img check`) of that runtime inherit the class. No time limit.
pub(super) async fn run_idle<F, Fut, T>(f: F) -> Result<T>
where
    F: FnOnce() -> Fut + Send + 'static,
    Fut: std::future::Future<Output = T>,
    T: Send + 'static,
{
    let (tx, rx) = tokio::sync::oneshot::channel();
    std::thread::Builder::new()
        .name("hx-verify".into())
        .spawn(move || {
            set_idle_priority();
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build();
            match rt {
                Ok(rt) => {
                    let _ = tx.send(Ok(rt.block_on(f())));
                }
                Err(e) => {
                    let _ = tx.send(Err(Error::System(format!("verify runtime: {e}"))));
                }
            }
        })
        .map_err(|e| Error::System(format!("cannot start the verify thread: {e}")))?;
    rx.await
        .map_err(|_| Error::System("the verify thread died".into()))?
}

// ---------------------------------------------------------------------------------------------
// The cheap check
// ---------------------------------------------------------------------------------------------

#[derive(Deserialize)]
struct QIndexFile {
    name: String,
    size: u64,
    chunks: Vec<String>,
}

#[derive(Deserialize)]
struct QIndex {
    chunk_size: usize,
    files: Vec<QIndexFile>,
}

/// Cheap check of a dedup backup: every chunk the index names exists, starts with the gzip magic, is at
/// least a header plus trailer long, and its gzip trailer (CRC32 + length of the raw data, the last 8 bytes)
/// gives the raw length the index expects (all chunks of a file but the last are `chunk_size`, the sum is the
/// file size). Short, empty and cut-off chunks are found for two small reads each, without gunzip. A flipped
/// bit inside a chunk is the job of the full verify.
fn quick_check_dedup(index: &Path) -> Result<usize> {
    let raw = std::fs::read(index)
        .map_err(|e| Error::System(format!("backup index {}: {e}", index.display())))?;
    let idx: QIndex = serde_json::from_slice(&raw)
        .map_err(|e| Error::System(format!("invalid backup index {}: {e}", index.display())))?;
    let root = index
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join(".hxchunks");
    let mut n = 0;
    for f in &idx.files {
        if f.name.contains('/') || f.name.starts_with('.') {
            return Err(Error::System(format!(
                "invalid file name {:?} in the index",
                f.name
            )));
        }
        let mut total = 0u64;
        for (i, h) in f.chunks.iter().enumerate() {
            if h.len() != 64 || !h.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err(Error::System(format!(
                    "invalid chunk id {h:?} in the index"
                )));
            }
            let path = root.join(&h[0..2]).join(&h[2..4]).join(h);
            let bad = |what: &str| Error::System(format!("chunk {h} is {what}"));
            let mut file = std::fs::File::open(&path)
                .map_err(|e| Error::System(format!("chunk {h} is missing or unreadable: {e}")))?;
            let len = file
                .metadata()
                .map_err(|e| bad(&format!("unreadable ({e})")))?
                .len();
            if len == 0 {
                return Err(bad("empty"));
            }
            if len < 18 {
                return Err(bad("cut off (shorter than a gzip header and trailer)"));
            }
            let mut magic = [0u8; 2];
            file.read_exact(&mut magic)
                .map_err(|e| bad(&format!("unreadable ({e})")))?;
            if magic != [0x1f, 0x8b] {
                return Err(bad("not a gzip file"));
            }
            file.seek(SeekFrom::End(-4))
                .map_err(|e| bad(&format!("unreadable ({e})")))?;
            let mut tail = [0u8; 4];
            file.read_exact(&mut tail)
                .map_err(|e| bad(&format!("unreadable ({e})")))?;
            let raw_len = u32::from_le_bytes(tail) as u64;
            let last = i + 1 == f.chunks.len();
            let ok = raw_len > 0
                && raw_len <= idx.chunk_size as u64
                && (last || raw_len == idx.chunk_size as u64);
            if !ok {
                return Err(bad(
                    "cut off or damaged (its gzip trailer does not match the index)",
                ));
            }
            total += raw_len;
            n += 1;
        }
        if total != f.size {
            return Err(Error::System(format!(
                "{}: its chunks hold {total} bytes, the index says {}",
                f.name, f.size
            )));
        }
    }
    Ok(n)
}

impl BackupManager {
    /// Cheap check of a backup just made. tar archives: the file is there and still has the size of the
    /// read-back that produced the recorded SHA-256. dedup: see `quick_check_dedup`.
    pub async fn quick_check(&self, b: &Backup) -> Result<()> {
        let b = b.clone();
        tokio::task::spawn_blocking(move || -> Result<()> {
            let meta = std::fs::metadata(&b.path).map_err(|e| {
                Error::System(format!("archive {} is missing: {e}", b.path.display()))
            })?;
            if b.compression == Compression::Dedup {
                quick_check_dedup(&b.path).map(|_| ())
            } else if meta.len() == 0 {
                Err(Error::System(format!(
                    "archive {} is empty",
                    b.path.display()
                )))
            } else if !b.sha256.is_empty() && meta.len() != b.size {
                Err(Error::System(format!(
                    "archive {} has {} bytes, {} were written",
                    b.path.display(),
                    meta.len(),
                    b.size
                )))
            } else {
                Ok(())
            }
        })
        .await
        .map_err(|e| Error::System(format!("check task failed: {e}")))?
    }

    /// After a backup of a job: the cheap check. `Some(text)` = the job must be red.
    pub(super) async fn check_after_job(&self, b: &Backup) -> Option<String> {
        if !self.store.verify_settings().await.after_job_check {
            return None;
        }
        match self.quick_check(b).await {
            Ok(()) => {
                self.close_alarms_for(b, "a newer backup of the guest passed its check")
                    .await;
                None
            }
            Err(e) => {
                let reason = format!("the new backup failed its check: {e}");
                let catalog = self.catalog_lock.lock().await;
                let Ok(mut bad) = self.get_backup(&b.id).await else {
                    return Some(reason);
                };
                bad.verify_state = Some("failed".into());
                bad.verified_at = Some(now());
                bad.verify_error = Some(e.to_string());
                if let Err(e2) = self.store.put_backup(&bad).await {
                    tracing::warn!("cannot record the failed check of backup {}: {e2}", b.id);
                }
                drop(catalog);
                self.raise_alarm(&bad, &e.to_string()).await;
                Some(reason)
            }
        }
    }

    // ------------------------------------------------------------------------------------------
    // settings, storage activity
    // ------------------------------------------------------------------------------------------

    pub async fn verify_settings(&self) -> VerifySettings {
        self.store.verify_settings().await
    }

    pub async fn update_verify_settings(&self, u: VerifySettingsUpdate) -> Result<VerifySettings> {
        let mut s = self.store.verify_settings().await;
        s.apply(u);
        s.validate()?;
        self.store.put_verify_settings(&s).await?;
        Ok(s)
    }

    /// Where the alarm text goes (horcrux-api connects the alert path).
    pub fn set_verify_hook(&self, hook: VerifyHook) {
        let _ = self.verify_hook.set(hook);
    }

    pub(super) fn enter_storage(&self, label: &str) -> StorageActivity<'_> {
        *self
            .active
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entry(label.to_string())
            .or_insert(0) += 1;
        StorageActivity {
            mgr: self,
            label: label.to_string(),
        }
    }

    fn storage_busy(&self, label: &str) -> bool {
        self.active
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains_key(label)
    }

    // ------------------------------------------------------------------------------------------
    // the alarm
    // ------------------------------------------------------------------------------------------

    fn bad_text(a: &VerifyAlarm) -> String {
        if let Some(target) = a.storage.strip_prefix("remote:") {
            let bid = a.backup_id.split('~').next().unwrap_or(&a.backup_id);
            return format!(
                "The copy of backup {} of {} ({}) at offsite target {target} is damaged or incomplete: {}. \
                 Horcrux copies it again by itself while the local backup exists; if it does not, make a new backup \
                 and copy it: `horcrux backup copy <new backup> --to {target}`. The alarm closes by itself when the \
                 next check of the target finds the copy good.",
                super::short_id(bid),
                a.target_id,
                a.target_name,
                a.reason
            );
        }
        let storage = if a.storage.is_empty() || a.storage == "local" {
            String::new()
        } else {
            format!(" --storage {}", a.storage)
        };
        format!(
            "Backup {} of {} ({}) taken {} cannot be restored: {}. Make a new backup of {} now: \
             `horcrux backup create {}{}` (or Backups > Create in the web page). The alarm closes \
             by itself when a newer backup of {} is good.",
            super::short_id(&a.backup_id),
            a.target_id,
            a.target_name,
            chrono::DateTime::from_timestamp(a.backup_timestamp, 0)
                .map(|t| t.format("%Y-%m-%d %H:%M UTC").to_string())
                .unwrap_or_default(),
            a.reason,
            a.target_id,
            a.target_id,
            storage,
            a.target_id
        )
    }

    async fn emit(&self, e: VerifyEvent) {
        if let Some(h) = self.verify_hook.get() {
            h(e).await;
        }
    }

    /// A bad backup: one alarm per backup, ever.
    async fn raise_alarm(&self, b: &Backup, reason: &str) {
        if self.store.get_alarm(&b.id).await.is_some() {
            return;
        }
        let t = now();
        let a = VerifyAlarm {
            backup_id: b.id.clone(),
            target_id: b.target_id.clone(),
            target_name: b.target_name.clone(),
            storage: b.storage.clone(),
            backup_timestamp: b.timestamp,
            reason: reason.to_string(),
            raised_at: t,
            last_sent: t,
            open: true,
            closed_at: None,
            closed_by: None,
        };
        if let Err(e) = self.store.put_alarm(&a).await {
            tracing::error!("cannot record the alarm of backup {}: {e}", b.id);
            return;
        }
        tracing::error!(
            "backup {} of {} cannot be restored: {reason}",
            b.id,
            b.target_id
        );
        self.emit(VerifyEvent {
            kind: VerifyEventKind::Bad,
            backup_id: a.backup_id.clone(),
            target_id: a.target_id.clone(),
            message: Self::bad_text(&a),
        })
        .await;
    }

    /// A copy at an offsite target failed its check. One alarm per incident: a closed alarm opens
    /// again when the same copy goes bad again.
    pub(super) async fn raise_alarm_for(&self, b: &Backup, _real_id: &str, reason: &str) {
        if let Some(old) = self.store.get_alarm(&b.id).await {
            if old.open {
                return;
            }
        }
        let t = now();
        let a = VerifyAlarm {
            backup_id: b.id.clone(),
            target_id: b.target_id.clone(),
            target_name: b.target_name.clone(),
            storage: b.storage.clone(),
            backup_timestamp: b.timestamp,
            reason: reason.to_string(),
            raised_at: t,
            last_sent: t,
            open: true,
            closed_at: None,
            closed_by: None,
        };
        if self.store.put_alarm(&a).await.is_err() {
            return;
        }
        tracing::error!("copy {} failed its check: {reason}", b.id);
        self.emit(VerifyEvent {
            kind: VerifyEventKind::Bad,
            backup_id: a.backup_id.clone(),
            target_id: a.target_id.clone(),
            message: Self::bad_text(&a),
        })
        .await;
    }

    /// The copy passed its check: its open alarm (if any) closes.
    pub(super) async fn close_remote_alarm(&self, copy: &str, target: &str, real_id: &str) {
        if let Some(a) = self.store.get_alarm(copy).await {
            if a.open {
                let text = format!(
                    "The copy of backup {} of {} at offsite target {target} is good again; the alarm is closed.",
                    super::short_id(real_id),
                    a.target_id
                );
                self.close_alarm(a, "verified", text).await;
            }
        }
    }

    async fn close_alarm(&self, mut a: VerifyAlarm, by: &str, text: String) {
        a.open = false;
        a.closed_at = Some(now());
        a.closed_by = Some(by.to_string());
        if let Err(e) = self.store.put_alarm(&a).await {
            tracing::error!("cannot close the alarm of backup {}: {e}", a.backup_id);
            return;
        }
        self.emit(VerifyEvent {
            kind: VerifyEventKind::Good,
            backup_id: a.backup_id.clone(),
            target_id: a.target_id.clone(),
            message: text,
        })
        .await;
    }

    /// `good` passed a check: every open alarm of the same guest about this or an older backup closes.
    pub(super) async fn close_alarms_for(&self, good: &Backup, why: &str) {
        for a in self.store.alarms().await {
            if a.open
                && !a.storage.starts_with("remote:")
                && a.target_id == good.target_id
                && a.backup_timestamp <= good.timestamp
            {
                let text = format!(
                    "Backups of {} ({}) are good again: backup {} is good ({why}). The earlier alarm about backup {} is closed.",
                    a.target_id,
                    a.target_name,
                    super::short_id(&good.id),
                    super::short_id(&a.backup_id)
                );
                self.close_alarm(a, &good.id, text).await;
            }
        }
    }

    /// Housekeeping: close the alarm of a backup that no longer exists, repeat alarms when asked to.
    pub async fn sync_alarms(&self) {
        let settings = self.store.verify_settings().await;
        let t = now();
        for a in self.store.alarms().await.into_iter().filter(|a| a.open) {
            if let Some(target) = a.storage.strip_prefix("remote:") {
                // an alarm about a copy goes when the target (or the backup) is gone
                if self.store.get_target(target).await.ok().flatten().is_none() {
                    let text = format!(
                        "Offsite target {target} was removed; the alarm about its copy of {} is closed.",
                        a.target_id
                    );
                    self.close_alarm(a, "removed", text).await;
                }
                continue;
            }
            if self
                .store
                .get_backup(&a.backup_id)
                .await
                .ok()
                .flatten()
                .is_none()
            {
                let text = format!(
                    "Backup {} of {} ({}) was removed; the alarm about it is closed.",
                    super::short_id(&a.backup_id),
                    a.target_id,
                    a.target_name
                );
                self.close_alarm(a, "removed", text).await;
            } else if settings.repeat_alarm_days > 0
                && t - a.last_sent >= i64::from(settings.repeat_alarm_days) * 86400
            {
                let mut a2 = a.clone();
                a2.last_sent = t;
                if self.store.put_alarm(&a2).await.is_ok() {
                    self.emit(VerifyEvent {
                        kind: VerifyEventKind::Bad,
                        backup_id: a2.backup_id.clone(),
                        target_id: a2.target_id.clone(),
                        message: format!("(repeated) {}", Self::bad_text(&a2)),
                    })
                    .await;
                }
            }
        }
    }

    /// Called with every recorded full verify (scheduled or pressed by hand).
    pub(super) async fn after_verify(&self, b: &Backup, ok: bool, error: Option<&str>) {
        if ok {
            self.close_alarms_for(b, "verified").await;
        } else {
            self.raise_alarm(b, error.unwrap_or("it failed its verify"))
                .await;
        }
    }

    // ------------------------------------------------------------------------------------------
    // the rolling verify
    // ------------------------------------------------------------------------------------------

    /// Verify with the low priority, store and report. Returns the result and the raw bytes the verify read.
    pub async fn verify_backup_idle(self: &Arc<Self>, id: &str) -> Result<(VerifyResult, u64)> {
        let b = self.get_backup(id).await?;
        let (me, b2) = (self.clone(), b.clone());
        let outcome = run_idle(move || async move { me.verify_archive_sized(&b2).await }).await?;
        self.record_verify(b, outcome).await
    }

    /// One pass of the scheduler at local time `at`: while the window is open, verify the oldest-verified
    /// backups of every enabled, idle storage that still has budget. A started verify is never cut off.
    pub async fn verify_pass(self: &Arc<Self>, at: chrono::DateTime<chrono::Local>) -> PassOutcome {
        self.verify_pass_limited(at, usize::MAX).await
    }

    /// [`verify_pass`] that stops after `limit` verifies (tests: a service that is stopped in the middle).
    pub(super) async fn verify_pass_limited(
        self: &Arc<Self>,
        at: chrono::DateTime<chrono::Local>,
        limit: usize,
    ) -> PassOutcome {
        let Ok(_one) = self.verify_pass_lock.try_lock() else {
            return PassOutcome::default();
        };
        let mut out = PassOutcome::default();
        let mut remote_done = false;
        let started = now();
        let clock = std::time::Instant::now();
        loop {
            let settings = self.store.verify_settings().await;
            let at_now = at + chrono::Duration::from_std(clock.elapsed()).unwrap_or_default();
            if !settings.enabled || !settings.in_window(at_now) || out.checked >= limit {
                break;
            }
            let mut st = self.store.verify_state().await;
            let night = settings.night_key(at_now);
            if !remote_done {
                // the copies at the offsite targets: once per night and target
                remote_done = true;
                self.verify_remote_pass(&night).await;
            }
            if st.night != night {
                st.night = night;
                st.night_bytes.clear();
            }
            let backups = self.store.list_backups().await.unwrap_or_default();
            let t = now();
            let pick = backups
                .iter()
                .filter(|b| settings.storage_enabled(&b.storage))
                .filter(|b| !self.storage_busy(&b.storage))
                .filter(|b| {
                    st.night_bytes.get(&b.storage).copied().unwrap_or(0)
                        < settings.budget_bytes(&b.storage)
                })
                .filter(|b| b.verified_at.is_none_or(|v| t - v >= MIN_GAP_SECS))
                .min_by_key(|b| (b.verified_at.is_some(), b.verified_at, b.timestamp));
            let Some(b) = pick.cloned() else {
                let _ = self.store.put_verify_state(&st).await;
                break;
            };
            st.running = Some(RunningVerify {
                backup_id: b.id.clone(),
                started_at: t,
            });
            let _ = self.store.put_verify_state(&st).await;
            let res = self.verify_backup_idle(&b.id).await;
            let mut st = self.store.verify_state().await;
            st.running = None;
            match res {
                Ok((r, bytes)) => {
                    out.checked += 1;
                    out.bytes += bytes;
                    if !r.ok {
                        out.failed += 1;
                    }
                    // a failed verify read what it could: count at least the archive size
                    let used = if bytes > 0 { bytes } else { b.size };
                    *st.night_bytes.entry(b.storage.clone()).or_insert(0) += used;
                }
                Err(e) => {
                    // the backup vanished meanwhile or the verify thread failed: do not loop on it
                    tracing::warn!("scheduled verify of backup {}: {e}", b.id);
                    *st.night_bytes.entry(b.storage.clone()).or_insert(0) += b.size.max(1);
                }
            }
            st.last_run = Some(LastRun {
                started_at: started,
                finished_at: now(),
                checked: out.checked,
                failed: out.failed,
                bytes: out.bytes,
            });
            let _ = self.store.put_verify_state(&st).await;
        }
        out
    }

    /// The scheduler loop: every `tick`, housekeeping of the alarms and one pass. After a restart it goes on
    /// where it stopped (tonight's budget and every `verified_at` are in the database).
    pub fn start_verify_scheduler(self: Arc<Self>, tick: std::time::Duration) {
        tokio::spawn(async move {
            // a verify the last process was in the middle of is simply chosen again (its verified_at is old)
            let mut st = self.store.verify_state().await;
            if let Some(r) = st.running.take() {
                tracing::info!(
                    "scheduled verify of backup {} was interrupted by a restart; it goes on",
                    r.backup_id
                );
                let _ = self.store.put_verify_state(&st).await;
            }
            loop {
                self.sync_alarms().await;
                let n = self.verify_pass(chrono::Local::now()).await;
                if n.checked > 0 {
                    tracing::info!(
                        "scheduled backup verify: {} checked, {} failed, {} bytes",
                        n.checked,
                        n.failed,
                        n.bytes
                    );
                }
                tokio::time::sleep(tick).await;
            }
        });
    }

    pub async fn verify_status(&self) -> VerifyStatus {
        let s = self.store.verify_settings().await;
        let st = self.store.verify_state().await;
        let backups = self.store.list_backups().await.unwrap_or_default();
        let t = now();
        let mut per: BTreeMap<String, StorageVerifyStatus> = BTreeMap::new();
        for b in &backups {
            let e = per
                .entry(b.storage.clone())
                .or_insert_with(|| StorageVerifyStatus {
                    storage: b.storage.clone(),
                    enabled: s.storage_enabled(&b.storage),
                    backups: 0,
                    failed: 0,
                    never_verified: 0,
                    oldest_verified_at: None,
                    bytes_tonight: st.night_bytes.get(&b.storage).copied().unwrap_or(0),
                    budget_bytes: s.budget_bytes(&b.storage),
                });
            e.backups += 1;
            match b.verify_state.as_deref() {
                Some("failed") => e.failed += 1,
                None => e.never_verified += 1,
                _ => {}
            }
            let v = b.verified_at.unwrap_or(b.timestamp);
            e.oldest_verified_at = Some(e.oldest_verified_at.map_or(v, |o| o.min(v)));
        }
        let oldest = per.values().filter_map(|e| e.oldest_verified_at).min();
        VerifyStatus {
            enabled: s.enabled,
            in_window_now: s.in_window(chrono::Local::now()),
            window: format!("{}-{}", s.window_start, s.window_end),
            last_run: st.last_run,
            running: st.running,
            backups: backups.len(),
            verified_ok: backups
                .iter()
                .filter(|b| b.verify_state.as_deref() == Some("ok"))
                .count(),
            failed: backups
                .iter()
                .filter(|b| b.verify_state.as_deref() == Some("failed"))
                .count(),
            never_verified: backups.iter().filter(|b| b.verify_state.is_none()).count(),
            oldest_verified_at: oldest,
            oldest_verified_age_seconds: oldest.map_or(0, |o| (t - o).max(0)),
            open_alarms: self
                .store
                .alarms()
                .await
                .into_iter()
                .filter(|a| a.open)
                .collect(),
            storages: per.into_values().collect(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backup::archive::{ArchiveFile, Manifest, FORMAT_VERSION, MANIFEST_NAME};
    use crate::backup::{archive, BackupMode, TargetType};
    use chrono::TimeZone;
    use std::path::PathBuf;
    use std::sync::Mutex;

    fn at(h: u32, m: u32) -> chrono::DateTime<chrono::Local> {
        chrono::Local.with_ymd_and_hms(2027, 1, 5, h, m, 0).unwrap()
    }

    /// Pseudo-random bytes (different per seed, no long repeats, so every chunk differs).
    fn noise(seed: u64, n: usize) -> Vec<u8> {
        let mut x = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
        (0..n)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                (x >> 24) as u8
            })
            .collect()
    }

    fn events(m: &BackupManager) -> Arc<Mutex<Vec<VerifyEvent>>> {
        let seen: Arc<Mutex<Vec<VerifyEvent>>> = Arc::default();
        let s2 = seen.clone();
        m.set_verify_hook(Arc::new(move |e| {
            s2.lock().unwrap().push(e);
            Box::pin(async {})
        }));
        seen
    }

    fn kinds(seen: &Arc<Mutex<Vec<VerifyEvent>>>, k: VerifyEventKind) -> usize {
        seen.lock().unwrap().iter().filter(|e| e.kind == k).count()
    }

    /// A real dedup backup (manifest + 5 MiB payload = 2 chunks + the manifest chunk) of `guest` in `dir`.
    async fn dedup_backup(
        m: &BackupManager,
        dir: &Path,
        guest: &str,
        ts: i64,
        seed: u64,
    ) -> Backup {
        let id = format!("{guest}-{ts}-{seed}");
        let stage = dir.join(format!(".stage-{id}"));
        std::fs::create_dir_all(&stage).unwrap();
        let payload = noise(seed, 5 * 1024 * 1024);
        std::fs::write(stage.join("rootfs.bin"), &payload).unwrap();
        let (sha, size) = archive::sha256_file(&stage.join("rootfs.bin")).unwrap();
        let manifest = Manifest {
            format_version: FORMAT_VERSION,
            backup_id: id.clone(),
            target_type: TargetType::Container,
            target_id: guest.into(),
            target_name: format!("{guest}-name"),
            created_at: ts,
            config: serde_json::json!({}),
            runtime: None,
            files: vec![ArchiveFile {
                name: "rootfs.bin".into(),
                kind: "rootfs".into(),
                size,
                sha256: sha,
                format: None,
                source: None,
            }],
        };
        std::fs::write(
            stage.join(MANIFEST_NAME),
            serde_json::to_vec(&manifest).unwrap(),
        )
        .unwrap();
        let out = dir.join(format!("{id}.hxidx"));
        let names = vec![MANIFEST_NAME.to_string(), "rootfs.bin".to_string()];
        archive::write_archive(&stage, &names, &out, &Compression::Dedup).unwrap();
        std::fs::remove_dir_all(&stage).unwrap();
        let (sha256, size) = archive::sha256_file(&out).unwrap();
        let b = Backup {
            id,
            target_type: TargetType::Container,
            target_id: guest.into(),
            target_name: format!("{guest}-name"),
            timestamp: ts,
            size,
            mode: BackupMode::Snapshot,
            compression: Compression::Dedup,
            path: out,
            storage: dir.display().to_string(),
            config_included: true,
            notes: None,
            protected: false,
            sha256,
            job_id: None,
            verify_state: None,
            verified_at: None,
            verify_error: None,
        };
        m.store.put_backup(&b).await.unwrap();
        b
    }

    /// A tar-kind archive: random bytes with the SHA-256 recorded (a damaged one fails at the checksum, before
    /// anything is unpacked).
    async fn tar_backup(m: &BackupManager, dir: &Path, guest: &str, ts: i64, seed: u64) -> Backup {
        let id = format!("{guest}-{ts}-tar{seed}");
        let path = dir.join(format!("{id}.tar.zst"));
        std::fs::write(&path, noise(seed, 300_000)).unwrap();
        let (sha256, size) = archive::sha256_file(&path).unwrap();
        let b = Backup {
            id,
            target_type: TargetType::Vm,
            target_id: guest.into(),
            target_name: format!("{guest}-name"),
            timestamp: ts,
            size,
            mode: BackupMode::Snapshot,
            compression: Compression::Zstd,
            path,
            storage: dir.display().to_string(),
            config_included: true,
            notes: None,
            protected: false,
            sha256,
            job_id: None,
            verify_state: None,
            verified_at: None,
            verify_error: None,
        };
        m.store.put_backup(&b).await.unwrap();
        b
    }

    #[derive(Clone, Copy, Debug)]
    enum Damage {
        Emptied,
        CutOff,
        BitFlipped,
    }

    fn damage_file(p: &Path, how: Damage) {
        let len = std::fs::metadata(p).unwrap().len();
        match how {
            Damage::Emptied => std::fs::write(p, b"").unwrap(),
            Damage::CutOff => std::fs::OpenOptions::new()
                .write(true)
                .open(p)
                .unwrap()
                .set_len(len / 2)
                .unwrap(),
            Damage::BitFlipped => {
                let mut v = std::fs::read(p).unwrap();
                let i = v.len() / 2;
                v[i] ^= 0x10;
                std::fs::write(p, v).unwrap();
            }
        }
    }

    /// The chunk files of the payload of a dedup backup (the big file's first chunk).
    fn payload_chunk(b: &Backup) -> PathBuf {
        let idx: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&b.path).unwrap()).unwrap();
        let files = idx["files"].as_array().unwrap();
        let f = files.iter().find(|f| f["name"] == "rootfs.bin").unwrap();
        let h = f["chunks"][0].as_str().unwrap();
        b.path
            .parent()
            .unwrap()
            .join(".hxchunks")
            .join(&h[0..2])
            .join(&h[2..4])
            .join(h)
    }

    fn damage_backup(b: &Backup, how: Damage) {
        if b.compression == Compression::Dedup {
            damage_file(&payload_chunk(b), how);
        } else {
            damage_file(&b.path, how);
        }
    }

    #[test]
    fn the_window_opens_and_closes_and_can_wrap_over_midnight() {
        let s = VerifySettings::default();
        assert!(!s.in_window(at(1, 59)));
        assert!(s.in_window(at(2, 0)));
        assert!(s.in_window(at(4, 59)));
        assert!(!s.in_window(at(5, 0)));
        let w = VerifySettings {
            window_start: "22:00".into(),
            window_end: "04:00".into(),
            ..Default::default()
        };
        assert!(w.in_window(at(23, 30)) && w.in_window(at(3, 59)));
        assert!(!w.in_window(at(4, 0)) && !w.in_window(at(12, 0)));
        // the budget of a night belongs to the day the window started
        assert_eq!(w.night_key(at(23, 30)), "2027-01-05");
        assert_eq!(w.night_key(at(3, 0)), "2027-01-04");
    }

    #[test]
    fn defaults_are_on_and_settings_are_validated() {
        let s = VerifySettings::default();
        assert!(s.enabled && s.after_job_check);
        assert_eq!((s.byte_budget_gb, s.repeat_alarm_days), (200, 0));
        assert!(s.validate().is_ok());
        for bad in [
            VerifySettings {
                window_start: "25:00".into(),
                ..Default::default()
            },
            VerifySettings {
                window_end: "02:00".into(),
                ..Default::default()
            },
            VerifySettings {
                byte_budget_gb: 0,
                ..Default::default()
            },
            VerifySettings {
                window_start: "2:00".into(),
                ..Default::default()
            },
        ] {
            assert!(bad.validate().is_err(), "{bad:?}");
        }
    }

    #[tokio::test]
    async fn settings_update_only_changes_what_is_sent_and_a_storage_can_be_removed() {
        let m = BackupManager::new();
        let s = m
            .update_verify_settings(VerifySettingsUpdate {
                byte_budget_gb: Some(50),
                storages: Some(BTreeMap::from([(
                    "nas".to_string(),
                    Some(StorageVerify {
                        enabled: false,
                        byte_budget_gb: None,
                    }),
                )])),
                ..Default::default()
            })
            .await
            .unwrap();
        assert!(s.enabled && s.byte_budget_gb == 50 && !s.storages["nas"].enabled);
        let s = m
            .update_verify_settings(VerifySettingsUpdate {
                storages: Some(BTreeMap::from([("nas".to_string(), None)])),
                ..Default::default()
            })
            .await
            .unwrap();
        assert!(s.storages.is_empty() && s.byte_budget_gb == 50);
        assert!(m
            .update_verify_settings(VerifySettingsUpdate {
                window_end: Some("nope".into()),
                ..Default::default()
            })
            .await
            .is_err());
        assert_eq!(
            m.verify_settings().await.byte_budget_gb,
            50,
            "a refused update changes nothing"
        );
    }

    #[tokio::test]
    async fn the_scheduled_run_finds_emptied_cut_off_and_bit_flipped_chunks_and_archives_and_tells_once(
    ) {
        let dir = tempfile::tempdir().unwrap();
        let m = Arc::new(BackupManager::new());
        let seen = events(&m);
        let good = dedup_backup(&m, dir.path(), "100", 1_000, 1).await;
        let mut bad = Vec::new();
        for (i, how) in [Damage::Emptied, Damage::CutOff, Damage::BitFlipped]
            .into_iter()
            .enumerate()
        {
            let d = dedup_backup(&m, dir.path(), &format!("20{i}"), 2_000, 10 + i as u64).await;
            damage_backup(&d, how);
            bad.push((d, how));
            let t = tar_backup(&m, dir.path(), &format!("30{i}"), 3_000, 20 + i as u64).await;
            damage_backup(&t, how);
            bad.push((t, how));
        }
        let out = m.verify_pass(at(3, 0)).await;
        assert_eq!((out.checked, out.failed), (7, 6), "{out:?}");
        for (b, how) in &bad {
            let got = m.get_backup(&b.id).await.unwrap();
            assert_eq!(
                got.verify_state.as_deref(),
                Some("failed"),
                "{:?} {how:?}",
                b.compression
            );
            assert!(got.verify_error.is_some() && got.verified_at.is_some());
        }
        assert_eq!(
            m.get_backup(&good.id)
                .await
                .unwrap()
                .verify_state
                .as_deref(),
            Some("ok")
        );
        // one alarm per bad backup
        assert_eq!(kinds(&seen, VerifyEventKind::Bad), 6);
        let text = seen.lock().unwrap()[0].message.clone();
        assert!(
            text.contains("cannot be restored") && text.contains("Make a new backup of"),
            "{text}"
        );
        assert!(text.contains("horcrux backup create"), "{text}");
        // the same night again, and a press of the Verify button: nothing new is said
        assert_eq!(m.verify_pass(at(3, 30)).await.checked, 0);
        m.verify_backup(&bad[0].0.id).await.unwrap();
        m.sync_alarms().await;
        assert_eq!(
            kinds(&seen, VerifyEventKind::Bad),
            6,
            "no repeat by default"
        );
        assert_eq!(kinds(&seen, VerifyEventKind::Good), 0);
        let st = m.verify_status().await;
        assert_eq!((st.failed, st.verified_ok, st.open_alarms.len()), (6, 1, 6));
        assert!(st.last_run.is_some());
    }

    #[tokio::test]
    async fn retention_during_verify_keeps_the_good_copy_without_resurrecting_pruned_rows() {
        use crate::backup::{PruneMark, PruneRequest, RetentionPolicy};
        let dir = tempfile::tempdir().unwrap();
        let m = BackupManager::new();
        let old = dedup_backup(&m, dir.path(), "100", 1000, 1).await;
        assert!(m.verify_backup(&old.id).await.unwrap().ok);
        let new = dedup_backup(&m, dir.path(), "100", 2000, 2).await;
        let mut req = PruneRequest {
            target_id: "100".into(),
            storage: None,
            policy: RetentionPolicy {
                keep_last: Some(1),
                ..Default::default()
            },
            dry_run: true,
        };
        // Reproduce the night pass between two runs, then fail the newest archive.
        assert!(m
            .prune(&req)
            .await
            .unwrap()
            .iter()
            .all(|d| d.mark == PruneMark::Keep));
        damage_backup(&new, Damage::Emptied);
        assert!(!m.verify_backup(&new.id).await.unwrap().ok);
        req.dry_run = false;
        m.prune(&req).await.unwrap();
        assert!(old.path.exists() && m.get_backup(&old.id).await.is_ok());

        // Pause a second verify just before committing its result. A newer good
        // copy now allows pruning. Simulate archives already gone on disk so
        // this test needs no privileged helper.
        let outcome = m.verify_archive_sized(&old).await;
        assert!(outcome.is_ok());
        let next = dedup_backup(&m, dir.path(), "100", 3000, 3).await;
        assert!(m.verify_backup(&next.id).await.unwrap().ok);
        for b in [&old, &new] {
            std::fs::remove_file(&b.path).unwrap();
        }
        m.prune(&req).await.unwrap();
        assert!(m.record_verify(old.clone(), outcome).await.is_err());
        assert!(m.get_backup(&old.id).await.is_err());
        assert!(m.get_backup(&new.id).await.is_err());
        assert!(next.path.exists() && m.verify_backup(&next.id).await.unwrap().ok);
    }

    #[tokio::test]
    async fn the_next_good_backup_closes_the_alarm_and_says_so() {
        let dir = tempfile::tempdir().unwrap();
        let m = Arc::new(BackupManager::new());
        let seen = events(&m);
        let old = dedup_backup(&m, dir.path(), "100", 1_000, 1).await;
        damage_backup(&old, Damage::Emptied);
        // the cheap check after the job finds it as well (it is what a job of that backup would run)
        assert!(
            m.check_after_job(&old).await.is_some(),
            "a bad backup makes the job red"
        );
        assert_eq!(kinds(&seen, VerifyEventKind::Bad), 1);
        assert_eq!(
            m.get_backup(&old.id).await.unwrap().verify_state.as_deref(),
            Some("failed")
        );
        // another guest's good backup does not close it
        let other = dedup_backup(&m, dir.path(), "101", 1_500, 2).await;
        assert!(m.check_after_job(&other).await.is_none());
        assert_eq!(kinds(&seen, VerifyEventKind::Good), 0);
        // the next good backup of the same guest does
        let new = dedup_backup(&m, dir.path(), "100", 2_000, 3).await;
        assert!(m.check_after_job(&new).await.is_none());
        assert_eq!(kinds(&seen, VerifyEventKind::Good), 1);
        let closing = seen.lock().unwrap().last().unwrap().message.clone();
        assert!(
            closing.contains("good again") && closing.contains("100"),
            "{closing}"
        );
        assert!(m.verify_status().await.open_alarms.is_empty());
        // it stays closed: the old backup verified again (still bad) does not ring again
        m.verify_backup(&old.id).await.unwrap();
        m.verify_backup(&new.id).await.unwrap();
        assert_eq!(
            (
                kinds(&seen, VerifyEventKind::Bad),
                kinds(&seen, VerifyEventKind::Good)
            ),
            (1, 1)
        );
    }

    #[tokio::test]
    async fn a_repeat_is_only_sent_when_asked_for() {
        let dir = tempfile::tempdir().unwrap();
        let m = Arc::new(BackupManager::new());
        let seen = events(&m);
        let b = dedup_backup(&m, dir.path(), "100", 1_000, 1).await;
        damage_backup(&b, Damage::CutOff);
        m.verify_backup(&b.id).await.unwrap();
        m.update_verify_settings(VerifySettingsUpdate {
            repeat_alarm_days: Some(1),
            ..Default::default()
        })
        .await
        .unwrap();
        m.sync_alarms().await;
        assert_eq!(kinds(&seen, VerifyEventKind::Bad), 1, "not due yet");
        let mut a = m.store.get_alarm(&b.id).await.unwrap();
        a.last_sent -= 2 * 86400;
        m.store.put_alarm(&a).await.unwrap();
        m.sync_alarms().await;
        assert_eq!(kinds(&seen, VerifyEventKind::Bad), 2);
        // the bad backup is deleted: the alarm closes
        m.store.delete_backup(&b.id).await.unwrap();
        m.sync_alarms().await;
        assert_eq!(kinds(&seen, VerifyEventKind::Good), 1);
    }

    #[tokio::test]
    async fn the_cheap_check_finds_short_empty_and_cut_off_chunks_and_passes_a_good_backup() {
        let dir = tempfile::tempdir().unwrap();
        let m = BackupManager::new();
        let good = dedup_backup(&m, dir.path(), "100", 1_000, 1).await;
        m.quick_check(&good).await.unwrap();
        for (i, how) in [Damage::Emptied, Damage::CutOff].into_iter().enumerate() {
            let b = dedup_backup(&m, dir.path(), "100", 2_000 + i as i64, 5 + i as u64).await;
            damage_backup(&b, how);
            let e = m.quick_check(&b).await.unwrap_err().to_string();
            assert!(e.contains("chunk"), "{how:?}: {e}");
        }
        let t = tar_backup(&m, dir.path(), "101", 1_000, 9).await;
        m.quick_check(&t).await.unwrap();
        damage_file(&t.path, Damage::CutOff);
        assert!(m.quick_check(&t).await.is_err());
        std::fs::remove_file(&t.path).unwrap();
        assert!(m
            .quick_check(&t)
            .await
            .unwrap_err()
            .to_string()
            .contains("missing"));
    }

    #[tokio::test]
    async fn the_job_check_can_be_switched_off() {
        let dir = tempfile::tempdir().unwrap();
        let m = BackupManager::new();
        let b = dedup_backup(&m, dir.path(), "100", 1_000, 1).await;
        damage_backup(&b, Damage::Emptied);
        m.update_verify_settings(VerifySettingsUpdate {
            after_job_check: Some(false),
            ..Default::default()
        })
        .await
        .unwrap();
        assert!(m.check_after_job(&b).await.is_none());
    }

    #[tokio::test]
    async fn the_oldest_checked_goes_first_and_a_disabled_or_busy_storage_is_left_alone() {
        let d1 = tempfile::tempdir().unwrap();
        let d2 = tempfile::tempdir().unwrap();
        let m = Arc::new(BackupManager::new());
        let a = dedup_backup(&m, d1.path(), "100", 1_000, 1).await;
        let mut b = dedup_backup(&m, d1.path(), "100", 2_000, 2).await;
        b.verify_state = Some("ok".into());
        b.verified_at = Some(now() - 30 * 86400);
        m.store.put_backup(&b).await.unwrap();
        let c = dedup_backup(&m, d2.path(), "101", 1_000, 3).await;
        let s1 = d1.path().display().to_string();
        let s2 = d2.path().display().to_string();
        // the second storage is busy with a backup: it is not touched; never-verified goes before verified
        let busy = m.enter_storage(&s2);
        let out = m.verify_pass_limited(at(3, 0), 1).await;
        assert_eq!(out.checked, 1);
        assert!(
            m.get_backup(&a.id).await.unwrap().verified_at.is_some(),
            "never verified first"
        );
        assert!(m.get_backup(&c.id).await.unwrap().verified_at.is_none());
        m.verify_pass(at(3, 0)).await;
        assert!(
            m.get_backup(&c.id).await.unwrap().verified_at.is_none(),
            "busy storage untouched"
        );
        assert!(m.get_backup(&b.id).await.unwrap().verified_at.unwrap() > now() - 100);
        drop(busy);
        // switched off per storage
        m.update_verify_settings(VerifySettingsUpdate {
            storages: Some(BTreeMap::from([(
                s2.clone(),
                Some(StorageVerify {
                    enabled: false,
                    byte_budget_gb: None,
                }),
            )])),
            ..Default::default()
        })
        .await
        .unwrap();
        assert_eq!(m.verify_pass(at(3, 0)).await.checked, 0);
        m.update_verify_settings(VerifySettingsUpdate {
            storages: Some(BTreeMap::from([(s2, None)])),
            ..Default::default()
        })
        .await
        .unwrap();
        assert_eq!(m.verify_pass(at(3, 0)).await.checked, 1);
        assert!(m.get_backup(&c.id).await.unwrap().verified_at.is_some());
        let _ = s1;
        // outside the window, and switched off: nothing starts
        assert_eq!(m.verify_pass(at(12, 0)).await.checked, 0);
    }

    #[tokio::test]
    async fn the_byte_budget_stops_new_checks_for_the_night() {
        let dir = tempfile::tempdir().unwrap();
        let m = Arc::new(BackupManager::new());
        for i in 0..3 {
            dedup_backup(&m, dir.path(), &format!("10{i}"), 1_000, i as u64).await;
        }
        let label = dir.path().display().to_string();
        // a night that has already used its budget
        let mut st = m.store.verify_state().await;
        st.night = VerifySettings::default().night_key(at(3, 0));
        st.night_bytes.insert(label.clone(), 200 * GB);
        m.store.put_verify_state(&st).await.unwrap();
        assert_eq!(m.verify_pass(at(3, 0)).await.checked, 0);
        // the next night starts with a fresh budget
        let out = m
            .verify_pass(chrono::Local.with_ymd_and_hms(2027, 1, 6, 3, 0, 0).unwrap())
            .await;
        assert_eq!(out.checked, 3);
        assert!(m.store.verify_state().await.night_bytes[&label] > 0);
    }

    #[tokio::test]
    async fn a_restart_in_the_middle_goes_on_where_it_stopped() {
        let dir = tempfile::tempdir().unwrap();
        let store_dir = tempfile::tempdir().unwrap();
        let url = format!("sqlite://{}", store_dir.path().join("hx.db").display());
        let open = || async {
            let db = horcrux_core::db::Database::new(&url).await.unwrap();
            db.migrate().await.unwrap();
            Arc::new(
                BackupManager::with_database(
                    Arc::new(db),
                    dir.path().join("b"),
                    dir.path().join("r"),
                )
                .await
                .unwrap(),
            )
        };
        let m1 = open().await;
        let mut ids = Vec::new();
        for i in 0..4 {
            ids.push(
                dedup_backup(&m1, dir.path(), &format!("10{i}"), 1_000 + i, i as u64)
                    .await
                    .id,
            );
        }
        // an installation from before this feature has no settings row: the default is ON
        assert!(m1.verify_settings().await.enabled);
        assert_eq!(m1.verify_pass_limited(at(3, 0), 2).await.checked, 2);
        // the service is stopped here (one verify recorded as running when it died)
        let mut st = m1.store.verify_state().await;
        st.running = Some(RunningVerify {
            backup_id: ids[3].clone(),
            started_at: now(),
        });
        m1.store.put_verify_state(&st).await.unwrap();
        drop(m1);
        let m2 = open().await;
        assert!(m2.verify_settings().await.enabled);
        let done: Vec<_> = futures::future::join_all(ids.iter().map(|i| m2.get_backup(i))).await;
        assert_eq!(
            done.iter()
                .filter(|b| b.as_ref().unwrap().verified_at.is_some())
                .count(),
            2
        );
        assert_eq!(
            m2.store
                .verify_state()
                .await
                .night_bytes
                .values()
                .filter(|b| **b > 0)
                .count(),
            1,
            "tonight's budget survived"
        );
        let out = m2.verify_pass(at(3, 10)).await;
        assert_eq!(out.checked, 2, "only the two that were left");
        let done: Vec<_> = futures::future::join_all(ids.iter().map(|i| m2.get_backup(i))).await;
        assert!(done
            .iter()
            .all(|b| b.as_ref().unwrap().verify_state.as_deref() == Some("ok")));
        // alarms survive a restart too
        let bad = dedup_backup(&m2, dir.path(), "999", 5_000, 99).await;
        damage_backup(&bad, Damage::Emptied);
        m2.verify_backup(&bad.id).await.unwrap();
        drop(m2);
        let m3 = open().await;
        assert_eq!(m3.verify_status().await.open_alarms.len(), 1);
    }

    #[tokio::test]
    async fn the_scheduled_verify_runs_in_the_idle_io_class() {
        let class = run_idle(|| async {
            let inner = tokio::task::spawn_blocking(current_io_class).await.unwrap();
            (current_io_class(), inner)
        })
        .await
        .unwrap();
        if class.0 < 0 {
            eprintln!("ioprio_get is not allowed here: skipped");
            return;
        }
        assert_eq!(
            class,
            (3, 3),
            "the verify thread and its blocking threads are in the idle class"
        );
        assert_ne!(current_io_class(), 3, "the caller is not changed");
    }
}
