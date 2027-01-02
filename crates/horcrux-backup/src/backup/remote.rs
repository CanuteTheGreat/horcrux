//! Offsite backup targets: an S3-compatible bucket a backup is copied to
//! after the local backup, and restored from (also on a node that knows
//! nothing but the target).
//!
//! * A target is stored in the database (`backup_target`); its secret key is
//!   encrypted with the product's `EncryptionManager` (AES-256-GCM) and never
//!   leaves the node through the API.
//! * A job's `copy_to` queues one `CopyTask` per new backup (`backup_copy`,
//!   persistent). A worker (the scheduler tick, or "copy now") runs them
//!   one at a time, so the local backup never waits for the network and a
//!   failed copy never touches the local archive.
//! * The archive goes up as an S3 multipart upload; the upload id and the
//!   finished parts are recorded after every part, so a restart or a
//!   broken connection continues where it stopped. `meta.json` is written
//!   LAST: an archive without it is a half copy and is never listed as a
//!   backup.

use super::s3::{S3Client, S3Conn, Throttle};
use super::seal::{self, Seal};
use super::{now, Backup, BackupManager, RestoreRequest, RestoreResult};
use crate::encryption::{EncryptionConfig, EncryptionManager};
use horcrux_common::{Error, Result};
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::sync::Arc;
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};

/// Stored target (the secret is encrypted).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RemoteTarget {
    pub id: String,
    pub name: String,
    /// "s3"
    #[serde(default = "s3_kind")]
    pub kind: String,
    /// Empty = AWS.
    #[serde(default)]
    pub endpoint: String,
    #[serde(default = "default_region")]
    pub region: String,
    pub bucket: String,
    /// Key prefix inside the bucket ("" or "horcrux/node1/").
    #[serde(default)]
    pub prefix: String,
    #[serde(default = "yes")]
    pub path_style: bool,
    pub access_key: String,
    /// base64(nonce + AES-256-GCM(secret key)).
    pub secret_enc: String,
    /// Upload limit in KiB/s, 0 = unlimited.
    #[serde(default)]
    pub bandwidth_kib_s: u64,
    #[serde(default)]
    pub created_at: i64,
    #[serde(default)]
    pub last_test_at: Option<i64>,
    #[serde(default)]
    pub last_test_ok: Option<bool>,
    #[serde(default)]
    pub last_test_error: Option<String>,
    /// Client-side encryption: public fingerprint of the key ("" = copies
    /// are stored as they are).
    #[serde(default)]
    pub key_fp: String,
    /// The key, encrypted like the secret key above. The node keeps it so
    /// scheduled copies can run unattended; the customer's recovery key is
    /// the copy that survives the node.
    #[serde(default)]
    pub key_enc: String,
    /// Retention at the target: keep the newest `keep_last` backups and
    /// those younger than `keep_days` days (0 = that rule is off; both 0 =
    /// keep everything). The newest backup is always kept.
    #[serde(default)]
    pub keep_last: u32,
    #[serde(default)]
    pub keep_days: u32,
    /// Write every object with an object-lock retention of this many days
    /// (0 = none). The bucket must have object lock enabled.
    #[serde(default)]
    pub lock_days: u32,
    /// The nightly verify of this target downloads about this many MiB and
    /// checks them (0 = only the cheap check).
    #[serde(default = "default_sample_mb")]
    pub verify_sample_mb: u32,
    /// What the last test found out about protection against a hacked node:
    /// "" (not tested) | "none" | "delete-refused" | "object-lock".
    #[serde(default)]
    pub protection: String,
}

fn s3_kind() -> String {
    "s3".into()
}
fn default_region() -> String {
    "us-east-1".into()
}
fn default_sample_mb() -> u32 {
    256
}
fn yes() -> bool {
    true
}

/// What the API/CLI/web show and accept: never the secret.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TargetView {
    pub id: String,
    pub name: String,
    pub kind: String,
    pub endpoint: String,
    pub region: String,
    pub bucket: String,
    pub prefix: String,
    pub path_style: bool,
    pub access_key: String,
    pub has_secret: bool,
    pub bandwidth_kib_s: u64,
    pub created_at: i64,
    pub last_test_at: Option<i64>,
    pub last_test_ok: Option<bool>,
    pub last_test_error: Option<String>,
    /// Copies are encrypted on this node before upload.
    pub encrypted: bool,
    pub key_fingerprint: String,
    pub keep_last: u32,
    pub keep_days: u32,
    pub lock_days: u32,
    pub verify_sample_mb: u32,
    /// The last scheduled or manual verify of the copies (None = never).
    pub verify: Option<super::remote_verify::RemoteVerifyState>,
    /// "" | "none" | "delete-refused" | "object-lock" (from the last test)
    pub protection: String,
    /// Would the copies survive a hacked node? None = not tested yet.
    pub protects_against_hacked_node: Option<bool>,
    /// The sentence the page shows.
    pub protection_text: String,
}

/// The plain-words answer to "does this target protect against a hacked node?".
pub fn protection_text(protection: &str) -> &'static str {
    match protection {
        "object-lock" => "YES. The bucket has object lock: a copy cannot be changed or deleted until its retention ends, not even with this node's key.",
        "delete-refused" => "PARTLY. This node's key cannot delete copies, but it can still overwrite them: a hacked node could replace a copy with garbage. Turn on object lock (or bucket versioning) for full protection.",
        "none" => "NO. This node's key can delete and overwrite the copies: anyone who controls this node can destroy them. Use a key that cannot delete, or switch on object lock in the bucket.",
        _ => "Not known yet. Press Test: it finds out whether this target would protect the copies if this node were hacked.",
    }
}

/// What a test found: object lock with a retention wins; a refused delete is
/// only partial (overwrite is still possible).
pub fn classify_protection(retained: bool, delete_refused: bool) -> &'static str {
    // `retained`: the store reports a retention on the probe object. (A
    // versioned lock bucket answers a plain delete with a delete marker and
    // keeps the data, so a delete that "worked" does not disprove the lock.)
    if retained {
        "object-lock"
    } else if delete_refused {
        "delete-refused"
    } else {
        "none"
    }
}

/// What a retention run did.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RetentionReport {
    pub removed_backups: Vec<String>,
    pub kept_backups: u32,
    pub removed_chunks: u32,
    /// Deletes the target refused (object lock or a key that cannot delete):
    /// that is the protection working, not a failure.
    pub refused: u32,
    #[serde(default)]
    pub note: String,
}

/// Answer to creating a target: the recovery key is in it exactly once.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TargetCreated {
    #[serde(flatten)]
    pub target: TargetView,
    /// Shown once, never stored in readable form, never returned again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recovery_key: Option<String>,
}

impl From<&RemoteTarget> for TargetView {
    fn from(t: &RemoteTarget) -> Self {
        Self {
            id: t.id.clone(),
            name: t.name.clone(),
            kind: t.kind.clone(),
            endpoint: t.endpoint.clone(),
            region: t.region.clone(),
            bucket: t.bucket.clone(),
            prefix: t.prefix.clone(),
            path_style: t.path_style,
            access_key: t.access_key.clone(),
            has_secret: !t.secret_enc.is_empty(),
            bandwidth_kib_s: t.bandwidth_kib_s,
            created_at: t.created_at,
            last_test_at: t.last_test_at,
            last_test_ok: t.last_test_ok,
            last_test_error: t.last_test_error.clone(),
            encrypted: !t.key_fp.is_empty(),
            key_fingerprint: t.key_fp.clone(),
            keep_last: t.keep_last,
            keep_days: t.keep_days,
            lock_days: t.lock_days,
            verify_sample_mb: t.verify_sample_mb,
            verify: None,
            protection: t.protection.clone(),
            protects_against_hacked_node: match t.protection.as_str() {
                "" => None,
                "object-lock" => Some(true),
                _ => Some(false),
            },
            protection_text: protection_text(&t.protection).to_string(),
        }
    }
}

/// `POST /api/backup-targets` and the body of an update.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct TargetInput {
    #[serde(default)]
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub endpoint: String,
    #[serde(default)]
    pub region: Option<String>,
    pub bucket: String,
    #[serde(default)]
    pub prefix: String,
    #[serde(default)]
    pub path_style: Option<bool>,
    pub access_key: String,
    /// Required on create; on update empty = keep the stored secret.
    #[serde(default)]
    pub secret_key: String,
    #[serde(default)]
    pub bandwidth_kib_s: u64,
    /// Create: encrypt everything on this node before it is uploaded (a new
    /// key is made and its recovery key returned once). Ignored on update:
    /// a target's encryption never changes afterwards.
    #[serde(default)]
    pub keep_last: u32,
    #[serde(default)]
    pub keep_days: u32,
    #[serde(default)]
    pub lock_days: u32,
    #[serde(default = "default_sample_mb")]
    pub verify_sample_mb: u32,
    #[serde(default)]
    pub encrypt: bool,
    /// Create: the recovery key of an encrypted target, to use it on a node
    /// that does not have the key (a new node after a disaster).
    #[serde(default)]
    pub recovery_key: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TestStep {
    pub name: String,
    pub ok: bool,
    pub ms: u64,
    pub detail: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TestResult {
    pub ok: bool,
    pub steps: Vec<TestStep>,
}

/// One queued/running/finished copy of a backup to a target.
#[derive(Debug, Clone, Serialize, Deserialize)]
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
    pub upload_id: Option<String>,
    #[serde(default)]
    pub part_size: u64,
    /// (part number, etag) finished parts.
    #[serde(default)]
    pub parts: Vec<(u32, String)>,
    #[serde(default)]
    pub attempts: u32,
    /// Parts actually transmitted by the latest attempt (less than the part
    /// count when it resumed an interrupted upload).
    #[serde(default)]
    pub sent_parts: u32,
    /// Dedup backups: distinct chunks the index refers to, and how many of
    /// them the latest attempt had to send (the rest was already at the
    /// target).
    #[serde(default)]
    pub chunks_total: u32,
    #[serde(default)]
    pub chunks_sent: u32,
    #[serde(default)]
    pub error: Option<String>,
    #[serde(default)]
    pub queued_at: i64,
    #[serde(default)]
    pub finished_at: Option<i64>,
    /// Object key of the archive at the target once done.
    #[serde(default)]
    pub remote_key: Option<String>,
}

impl CopyTask {
    pub fn id(&self) -> String {
        copy_id(&self.backup_id, &self.target_id)
    }
}

pub fn copy_id(backup_id: &str, target_id: &str) -> String {
    format!("{backup_id}~{target_id}")
}

/// `meta.json` at the target: the catalog entry a new node needs.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RemoteMeta {
    pub format: u32,
    pub backup: Backup,
    /// Archive object name inside the backup's directory.
    pub archive: String,
    pub sha256: String,
    pub size: u64,
    pub copied_at: i64,
    #[serde(default)]
    pub source_node: String,
    /// The archive object is a series of sealed parts (`part_size` bytes of
    /// plaintext each; 0 = one sealed object, as the dedup index).
    #[serde(default)]
    pub encrypted: bool,
    #[serde(default)]
    pub part_size: u64,
}

/// A backup found at a target.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RemoteBackup {
    pub id: String,
    pub target_type: super::TargetType,
    pub target_id: String,
    pub target_name: String,
    pub timestamp: i64,
    pub size: u64,
    pub sha256: String,
    pub source_node: String,
}

const MIN_PART: u64 = 16 * 1024 * 1024;
pub(super) const META: &str = "meta.json";

fn valid_target_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
}

fn slug(name: &str) -> String {
    let s: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    let s = s.trim_matches('-').to_string();
    if s.is_empty() {
        "target".into()
    } else {
        s.chars().take(40).collect()
    }
}

fn norm_prefix(p: &str) -> Result<String> {
    let p = p.trim().trim_matches('/');
    if p.is_empty() {
        return Ok(String::new());
    }
    if p.split('/').any(|s| s.is_empty() || s == "." || s == "..")
        || p.chars().any(|c| c.is_control() || c == '\\')
    {
        return Err(Error::Validation("invalid prefix".into()));
    }
    Ok(format!("{p}/"))
}

/// Object key of a dedup chunk (shared by every backup at the target).
pub(super) fn chunk_key(t: &RemoteTarget, seal: Option<&Seal>, hash: &str) -> String {
    // encrypted: the name is keyed, so it says nothing about the content
    let name = match seal {
        Some(s) => s.chunk_name(hash),
        None => hash.to_string(),
    };
    format!(
        "{}chunks/{}/{}/{}",
        t.prefix,
        &name[0..2],
        &name[2..4],
        name
    )
}

/// Put an object, sealed when the target is encrypted.
async fn put_obj(
    c: &S3Client,
    seal: Option<&Seal>,
    key: &str,
    data: Vec<u8>,
    th: &Throttle,
) -> Result<()> {
    match seal {
        Some(s) => c.put(key, s.seal(key, &data)?, th).await.map(|_| ()),
        None => c.put(key, data, th).await.map(|_| ()),
    }
}

pub(super) async fn get_obj(c: &S3Client, seal: Option<&Seal>, key: &str) -> Result<Vec<u8>> {
    let raw = c.get(key, None).await?;
    match seal {
        Some(s) => s.open(key, &raw),
        None => Ok(raw),
    }
}

pub(super) fn backup_dir(t: &RemoteTarget, backup_id: &str) -> String {
    format!("{}backups/{backup_id}/", t.prefix)
}

impl BackupManager {
    /// The secret-encryption manager (key file created on first use).
    async fn secrets(&self) -> Result<Arc<EncryptionManager>> {
        let path = self.targets_key.clone();
        self.secrets
            .get_or_try_init(|| async move {
                if !path.exists() {
                    if let Some(dir) = path.parent() {
                        tokio::fs::create_dir_all(dir).await?;
                    }
                    let key = EncryptionManager::generate_key_hex();
                    let tmp = path.with_extension("tmp");
                    {
                        use std::io::Write;
                        use std::os::unix::fs::OpenOptionsExt;
                        let mut f = std::fs::OpenOptions::new()
                            .write(true)
                            .create(true)
                            .truncate(true)
                            .mode(0o600)
                            .open(&tmp)
                            .map_err(|e| Error::System(format!("backup target key file: {e}")))?;
                        f.write_all(key.as_bytes())
                            .map_err(|e| Error::System(format!("backup target key file: {e}")))?;
                    }
                    tokio::fs::rename(&tmp, &path).await?;
                }
                let enc = Arc::new(EncryptionManager::new());
                enc.initialize(EncryptionConfig {
                    master_key: None,
                    key_file: Some(path.to_string_lossy().to_string()),
                    auto_generate: false,
                })
                .await?;
                Ok::<_, Error>(enc)
            })
            .await
            .cloned()
    }

    async fn conn_of(&self, t: &RemoteTarget) -> Result<S3Conn> {
        let enc = self.secrets().await?;
        let secret_key = enc.decrypt_string(&t.secret_enc).await.map_err(|e| {
            Error::System(format!(
                "target '{}': the stored secret cannot be decrypted ({e}); re-enter it with an update",
                t.name
            ))
        })?;
        Ok(S3Conn {
            endpoint: t.endpoint.clone(),
            region: t.region.clone(),
            bucket: t.bucket.clone(),
            access_key: t.access_key.clone(),
            secret_key,
            path_style: t.path_style,
        })
    }

    /// The seal of an encrypted target (None = plain target).
    pub(super) async fn seal_of(&self, t: &RemoteTarget) -> Result<Option<Seal>> {
        if t.key_fp.is_empty() {
            return Ok(None);
        }
        let hexkey = self.secrets().await?.decrypt_string(&t.key_enc).await.map_err(|e| {
            Error::System(format!(
                "target '{}': the stored encryption key cannot be decrypted ({e}); add the target again with its recovery key",
                t.name
            ))
        })?;
        let raw = hex::decode(hexkey.trim())
            .map_err(|_| Error::System("the stored encryption key is damaged".into()))?;
        let master: [u8; 32] = raw
            .try_into()
            .map_err(|_| Error::System("the stored encryption key is damaged".into()))?;
        let s = Seal::from_master(&master);
        if s.fingerprint() != t.key_fp {
            return Err(Error::System(
                "the stored encryption key does not match its fingerprint".into(),
            ));
        }
        Ok(Some(s))
    }

    pub(super) async fn client_of(&self, t: &RemoteTarget) -> Result<S3Client> {
        Ok(S3Client::new(self.conn_of(t).await?)?.with_lock_days(t.lock_days))
    }

    pub(crate) fn validate_input(inp: &TargetInput) -> Result<()> {
        if inp.name.trim().is_empty() {
            return Err(Error::Validation("name is required".into()));
        }
        if inp.bucket.trim().is_empty() {
            return Err(Error::Validation("bucket is required".into()));
        }
        if inp.access_key.trim().is_empty() {
            return Err(Error::Validation("access_key is required".into()));
        }
        if inp.lock_days > 3650 {
            return Err(Error::Validation("lock_days is at most 3650".into()));
        }
        let ep = inp.endpoint.trim();
        if !ep.is_empty() && !(ep.starts_with("http://") || ep.starts_with("https://")) {
            return Err(Error::Validation(
                "endpoint must start with http:// or https:// (empty = AWS)".into(),
            ));
        }
        Ok(())
    }

    // ------------------------------------------------------------------
    // Target CRUD
    // ------------------------------------------------------------------

    pub async fn add_target(&self, inp: TargetInput) -> Result<TargetCreated> {
        Self::validate_input(&inp)?;
        if inp.secret_key.is_empty() {
            return Err(Error::Validation("secret_key is required".into()));
        }
        let id = if inp.id.trim().is_empty() {
            slug(&inp.name)
        } else {
            inp.id.trim().to_string()
        };
        if !valid_target_id(&id) {
            return Err(Error::Validation(
                "invalid target id (letters, digits, '-', '_')".into(),
            ));
        }
        if self.store.get_target(&id).await?.is_some() {
            return Err(Error::Validation(format!("target '{id}' already exists")));
        }
        let secret_enc = self
            .secrets()
            .await?
            .encrypt_string(&inp.secret_key)
            .await?;
        // Client-side encryption: a new key, or the customer's recovery key.
        let (key_fp, key_enc, recovery_key) = match inp
            .recovery_key
            .as_deref()
            .map(str::trim)
            .filter(|k| !k.is_empty())
        {
            Some(rk) => {
                let master = seal::parse_recovery_key(rk)?;
                let s = Seal::from_master(&master);
                let enc = self
                    .secrets()
                    .await?
                    .encrypt_string(&hex::encode(master))
                    .await?;
                (s.fingerprint().to_string(), enc, None)
            }
            None if inp.encrypt => {
                let (master, s) = Seal::generate();
                let enc = self
                    .secrets()
                    .await?
                    .encrypt_string(&hex::encode(master))
                    .await?;
                (
                    s.fingerprint().to_string(),
                    enc,
                    Some(seal::recovery_key(&master)),
                )
            }
            None => (String::new(), String::new(), None),
        };
        let t = RemoteTarget {
            id,
            name: inp.name.trim().to_string(),
            kind: "s3".into(),
            endpoint: inp.endpoint.trim().trim_end_matches('/').to_string(),
            region: inp
                .region
                .filter(|r| !r.trim().is_empty())
                .unwrap_or_else(default_region),
            bucket: inp.bucket.trim().to_string(),
            prefix: norm_prefix(&inp.prefix)?,
            path_style: inp.path_style.unwrap_or(true),
            access_key: inp.access_key.trim().to_string(),
            secret_enc,
            bandwidth_kib_s: inp.bandwidth_kib_s,
            created_at: now(),
            last_test_at: None,
            last_test_ok: None,
            last_test_error: None,
            key_fp,
            key_enc,
            keep_last: inp.keep_last,
            keep_days: inp.keep_days,
            lock_days: inp.lock_days,
            verify_sample_mb: inp.verify_sample_mb,
            protection: String::new(),
        };
        self.store.put_target(&t).await?;
        Ok(TargetCreated {
            target: (&t).into(),
            recovery_key,
        })
    }

    pub async fn update_target(&self, id: &str, inp: TargetInput) -> Result<TargetView> {
        Self::validate_input(&inp)?;
        let mut t = self.get_target(id).await?;
        if !inp.secret_key.is_empty() {
            t.secret_enc = self
                .secrets()
                .await?
                .encrypt_string(&inp.secret_key)
                .await?;
        }
        t.name = inp.name.trim().to_string();
        t.endpoint = inp.endpoint.trim().trim_end_matches('/').to_string();
        if let Some(r) = inp.region.filter(|r| !r.trim().is_empty()) {
            t.region = r;
        }
        t.bucket = inp.bucket.trim().to_string();
        t.prefix = norm_prefix(&inp.prefix)?;
        if let Some(p) = inp.path_style {
            t.path_style = p;
        }
        t.access_key = inp.access_key.trim().to_string();
        t.bandwidth_kib_s = inp.bandwidth_kib_s;
        t.keep_last = inp.keep_last;
        t.keep_days = inp.keep_days;
        t.verify_sample_mb = inp.verify_sample_mb;
        if t.lock_days != inp.lock_days {
            t.protection.clear();
        }
        t.lock_days = inp.lock_days;
        t.last_test_at = None;
        t.last_test_ok = None;
        t.last_test_error = None;
        self.store.put_target(&t).await?;
        Ok((&t).into())
    }

    pub async fn get_target(&self, id: &str) -> Result<RemoteTarget> {
        self.store
            .get_target(id)
            .await?
            .ok_or_else(|| Error::NotFound(format!("backup target '{id}' not found")))
    }

    pub async fn list_targets(&self) -> Result<Vec<TargetView>> {
        let mut out = Vec::new();
        for t in self.store.list_targets().await? {
            let mut v = TargetView::from(&t);
            v.verify = self.store.get_remote_verify(&t.id).await;
            out.push(v);
        }
        Ok(out)
    }

    pub async fn delete_target(&self, id: &str) -> Result<()> {
        self.get_target(id).await?;
        let users: Vec<String> = self
            .store
            .list_jobs()
            .await?
            .into_iter()
            .filter(|j| j.copy_to.iter().any(|t| t == id))
            .map(|j| j.id)
            .collect();
        if !users.is_empty() {
            return Err(Error::Validation(format!(
                "target '{id}' is used by backup job(s): {}",
                users.join(", ")
            )));
        }
        self.store.delete_target(id).await?;
        self.store.delete_remote_verify(id).await?;
        // Its queue entries go with it; what is already stored at the
        // target stays there (this never deletes offsite data).
        for c in self.store.list_copies().await? {
            if c.target_id == id {
                self.store.delete_copy(&c.id()).await?;
            }
        }
        Ok(())
    }

    /// Check the connection: bucket reachable, credentials accepted, a
    /// small object can be written, read back and removed.
    pub async fn test_target(&self, id: &str) -> Result<TestResult> {
        let mut t = self.get_target(id).await?;
        let r = self.test_target_inner(&t).await;
        t.last_test_at = Some(now());
        t.last_test_ok = Some(r.ok);
        t.last_test_error = r
            .steps
            .iter()
            .find(|s| !s.ok)
            .map(|s| format!("{}: {}", s.name, s.detail));
        if r.ok {
            if let Some(st) = r.steps.iter().find(|s| s.name == "protection") {
                t.protection = st.detail.split(':').next().unwrap_or("").to_string();
            }
        }
        self.store.put_target(&t).await?;
        Ok(r)
    }

    async fn test_target_inner(&self, t: &RemoteTarget) -> TestResult {
        let mut steps = Vec::new();
        macro_rules! step {
            ($name:expr, $fut:expr) => {{
                let s = std::time::Instant::now();
                let r: Result<String> = $fut.await;
                let ok = r.is_ok();
                steps.push(TestStep {
                    name: $name.into(),
                    ok,
                    ms: s.elapsed().as_millis() as u64,
                    detail: match r {
                        Ok(d) => d,
                        Err(e) => e.to_string(),
                    },
                });
                if !ok {
                    return TestResult { ok: false, steps };
                }
            }};
        }
        let c = match self.client_of(t).await {
            Ok(c) => c,
            Err(e) => {
                return TestResult {
                    ok: false,
                    steps: vec![TestStep {
                        name: "credentials".into(),
                        ok: false,
                        ms: 0,
                        detail: e.to_string(),
                    }],
                }
            }
        };
        step!("connect", async {
            c.check_bucket()
                .await
                .map(|_| format!("bucket {} reachable", t.bucket))
        });
        let seal = match self.seal_of(t).await {
            Ok(s) => s,
            Err(e) => {
                return TestResult {
                    ok: false,
                    steps: vec![TestStep {
                        name: "encryption key".into(),
                        ok: false,
                        ms: 0,
                        detail: e.to_string(),
                    }],
                }
            }
        };
        let seal = seal.as_ref();
        let key = format!("{}.horcrux-test/{}", t.prefix, uuid::Uuid::new_v4());
        let payload = format!("horcrux target test {}", now()).into_bytes();
        step!("write", async {
            put_obj(&c, seal, &key, payload.clone(), &Throttle::unlimited())
                .await
                .map(|_| {
                    if seal.is_some() {
                        format!("{} bytes (encrypted)", payload.len())
                    } else {
                        format!("{} bytes", payload.len())
                    }
                })
        });
        step!("read back", async {
            let got = get_obj(&c, seal, &key).await?;
            if got == payload {
                Ok("content matches".to_string())
            } else {
                Err(Error::System("content differs".into()))
            }
        });
        // A target with object lock / append-only refuses deletes: that is
        // wanted, so the probe object staying is no failure.
        let retained = matches!(
            c.retention_mode(&key).await,
            Ok(Some(m)) if m == "GOVERNANCE" || m == "COMPLIANCE"
        );
        let s = std::time::Instant::now();
        let del = c.delete(&key).await;
        let refused = matches!(&del, Err(e) if super::s3::is_refusal(e));
        steps.push(TestStep {
            name: "delete".into(),
            ok: true,
            ms: s.elapsed().as_millis() as u64,
            detail: match del {
                Ok(()) => "probe object removed: this node's key CAN delete".into(),
                Err(e) => format!("probe object kept (deletes are refused): {e}"),
            },
        });
        let s = std::time::Instant::now();
        let lock = c.object_lock().await.unwrap_or_default();
        let prot = classify_protection(retained && lock.enabled, refused);
        steps.push(TestStep {
            name: "protection".into(),
            ok: true,
            ms: s.elapsed().as_millis() as u64,
            detail: format!(
                "{prot}: {}{}",
                protection_text(prot),
                if lock.enabled {
                    format!(
                        " (bucket object lock on, default retention {} day(s))",
                        lock.default_days
                    )
                } else {
                    String::new()
                }
            ),
        });
        TestResult { ok: true, steps }
    }

    // ------------------------------------------------------------------
    // Copy queue
    // ------------------------------------------------------------------

    /// Queue (or re-queue) the copy of a backup to a target. Cheap: the
    /// upload is done by `run_pending_copies`.
    pub async fn enqueue_copy(&self, backup_id: &str, target_id: &str) -> Result<CopyTask> {
        let b = self.get_backup(backup_id).await?;
        self.get_target(target_id).await?;
        let id = copy_id(backup_id, target_id);
        if let Some(t) = self.store.get_copy(&id).await? {
            if t.state == "pending" || t.state == "running" || t.state == "done" {
                return Ok(t);
            }
        }
        let prev = self.store.get_copy(&id).await?;
        let task = CopyTask {
            backup_id: backup_id.into(),
            target_id: target_id.into(),
            state: "pending".into(),
            size: b.size,
            bytes_done: 0,
            // a failed task keeps its upload id: the retry resumes
            upload_id: prev.as_ref().and_then(|p| p.upload_id.clone()),
            part_size: prev.as_ref().map(|p| p.part_size).unwrap_or(0),
            parts: prev.map(|p| p.parts).unwrap_or_default(),
            attempts: 0,
            sent_parts: 0,
            chunks_total: 0,
            chunks_sent: 0,
            error: None,
            queued_at: now(),
            finished_at: None,
            remote_key: None,
        };
        self.store.put_copy(&task).await?;
        Ok(task)
    }

    pub async fn list_copies(&self, backup_id: Option<&str>) -> Result<Vec<CopyTask>> {
        let mut v = self.store.list_copies().await?;
        if let Some(b) = backup_id {
            v.retain(|c| c.backup_id == b);
        }
        Ok(v)
    }

    /// Run every pending copy (and a failed one that has not used up its
    /// attempts), one after the other. A task found "running" at startup
    /// belongs to a dead process and is resumed.
    pub async fn run_pending_copies(&self) -> usize {
        let Ok(_one_at_a_time) = self.copy_lock.try_lock() else {
            return 0;
        };
        let mut ran = 0;
        let Ok(tasks) = self.store.list_copies().await else {
            return 0;
        };
        for t in tasks {
            let retry = t.state == "failed"
                && t.attempts < 5
                && now() - t.finished_at.unwrap_or(0) > 60 * (1 << t.attempts.min(6));
            if t.state == "pending" || t.state == "running" || retry {
                ran += 1;
                if let Err(e) = self.run_copy_locked(&t.backup_id, &t.target_id).await {
                    tracing::warn!("copy of {} to {} failed: {e}", t.backup_id, t.target_id);
                }
            }
        }
        ran
    }

    /// Run one copy now (manual "copy now" / `horcrux backup copy`).
    pub async fn run_copy(&self, backup_id: &str, target_id: &str) -> Result<CopyTask> {
        self.enqueue_copy(backup_id, target_id).await?;
        let _g = self.copy_lock.lock().await;
        self.run_copy_locked(backup_id, target_id).await
    }

    async fn run_copy_locked(&self, backup_id: &str, target_id: &str) -> Result<CopyTask> {
        let id = copy_id(backup_id, target_id);
        let mut task = self
            .store
            .get_copy(&id)
            .await?
            .ok_or_else(|| Error::NotFound("copy task not found".into()))?;
        if task.state == "done" {
            return Ok(task);
        }
        task.state = "running".into();
        task.attempts += 1;
        task.error = None;
        self.store.put_copy(&task).await?;
        let r = self.copy_once(&mut task).await;
        match &r {
            Ok(()) => {
                task.state = "done".into();
                task.error = None;
                task.upload_id = None;
                task.parts.clear();
            }
            Err(e) => {
                task.state = "failed".into();
                task.error = Some(e.to_string());
            }
        }
        task.finished_at = Some(now());
        self.store.put_copy(&task).await?;
        if r.is_ok() {
            // retention never makes the copy fail
            match self.prune_target_locked(target_id).await {
                Ok(rep) if !rep.removed_backups.is_empty() => tracing::info!(
                    "retention at target {target_id}: removed {} backup(s), {} chunk(s)",
                    rep.removed_backups.len(),
                    rep.removed_chunks
                ),
                Ok(_) => {}
                Err(e) => tracing::warn!("retention at target {target_id} failed: {e}"),
            }
        }
        r.map(|_| task)
    }

    /// A space-saving (dedup) backup: only the chunks the target does not
    /// hold yet travel, then the index (the small file that makes the
    /// chunks a backup), then `meta.json`. A crash in between leaves chunks
    /// (shared, reusable by the next copy) but nothing that looks like a
    /// backup.
    async fn copy_dedup(
        &self,
        c: &S3Client,
        t: &RemoteTarget,
        b: &Backup,
        task: &mut CopyTask,
        throttle: &Throttle,
    ) -> Result<()> {
        use super::dedup;
        let seal_owned = self.seal_of(t).await?;
        let seal = seal_owned.as_ref();
        let sealed_extra = if seal.is_some() {
            seal::OVERHEAD as u64
        } else {
            0
        };
        let index = b.path.clone();
        let (idx_sha, idx_len) = super::archive::sha256_file_async(index.clone())
            .await
            .map_err(|e| Error::System(format!("local index {}: {e}", index.display())))?;
        let file_name = index
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(|| Error::System("index has no file name".into()))?
            .to_string();
        let ix = index.clone();
        let hashes = tokio::task::spawn_blocking(move || dedup::index_chunks(&ix))
            .await
            .map_err(|e| Error::System(format!("index task failed: {e}")))??;
        let root = dedup::chunk_root(&index);
        task.chunks_total = hashes.len() as u32;
        task.chunks_sent = 0;
        task.sent_parts = 0;
        task.bytes_done = 0;

        // What does the target already hold? Few chunks: ask for each. Many:
        // one listing of the chunk area is cheaper.
        let mut have = std::collections::HashSet::new();
        if hashes.len() > 512 {
            let mut names = std::collections::HashSet::new();
            for o in c.list(&format!("{}chunks/", t.prefix), None).await?.objects {
                if let Some(h) = o.key.rsplit('/').next() {
                    if dedup::valid_hash(h) && o.size > 0 {
                        names.insert(h.to_string());
                    }
                }
            }
            for h in &hashes {
                let name = match seal {
                    Some(s) => s.chunk_name(h),
                    None => h.clone(),
                };
                if names.contains(&name) {
                    have.insert(h.clone());
                }
            }
        } else {
            for h in &hashes {
                if matches!(c.head(&chunk_key(t, seal, h)).await?, Some((sz, _)) if sz > 0) {
                    have.insert(h.clone());
                }
            }
        }
        let missing: Vec<&String> = hashes.iter().filter(|h| !have.contains(*h)).collect();
        let mut total = 0u64;
        for h in &missing {
            total += tokio::fs::metadata(dedup::chunk_path(&root, h))
                .await
                .map(|m| m.len())
                .map_err(|e| Error::System(format!("chunk {h} is missing locally: {e}")))?;
        }
        task.size = total;
        self.store.put_copy(task).await?;
        for (i, h) in missing.iter().enumerate() {
            let packed = tokio::fs::read(dedup::chunk_path(&root, h)).await?;
            dedup::check_packed(h, &packed)?;
            let n = packed.len() as u64;
            put_obj(c, seal, &chunk_key(t, seal, h), packed, throttle).await?;
            task.bytes_done += n;
            task.chunks_sent += 1;
            if i % 16 == 15 {
                self.store.put_copy(task).await?;
            }
        }

        let dir = backup_dir(t, &b.id);
        let key = format!("{dir}{file_name}");
        put_obj(c, seal, &key, tokio::fs::read(&index).await?, throttle).await?;
        match c.head(&key).await? {
            Some((sz, _)) if sz == idx_len + sealed_extra => {}
            _ => {
                return Err(Error::System(
                    "after upload the index is missing or has the wrong size".into(),
                ))
            }
        }
        let mut meta_backup = b.clone();
        meta_backup.path = std::path::PathBuf::from(&file_name);
        meta_backup.sha256 = idx_sha.clone();
        let meta = RemoteMeta {
            format: 1,
            backup: meta_backup,
            archive: file_name,
            sha256: idx_sha,
            size: idx_len,
            copied_at: now(),
            source_node: hostname(),
            encrypted: seal.is_some(),
            part_size: 0,
        };
        let body = serde_json::to_vec_pretty(&meta).map_err(|e| Error::System(e.to_string()))?;
        put_obj(
            c,
            seal,
            &format!("{dir}{META}"),
            body,
            &Throttle::unlimited(),
        )
        .await?;
        task.remote_key = Some(key);
        Ok(())
    }

    async fn copy_once(&self, task: &mut CopyTask) -> Result<()> {
        let b = self.get_backup(&task.backup_id).await?;
        let t = self.get_target(&task.target_id).await?;
        let c = self.client_of(&t).await?;
        let throttle = Throttle::new(t.bandwidth_kib_s.saturating_mul(1024));
        let seal_owned = self.seal_of(&t).await?;
        let seal = seal_owned.as_ref();
        let extra = if seal.is_some() {
            seal::OVERHEAD as u64
        } else {
            0
        };
        if b.compression == super::Compression::Dedup {
            return self.copy_dedup(&c, &t, &b, task, &throttle).await;
        }
        let meta_len = tokio::fs::metadata(&b.path)
            .await
            .map_err(|e| Error::System(format!("local archive {}: {e}", b.path.display())))?
            .len();
        let file_name = b
            .path
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(|| Error::System("archive has no file name".into()))?
            .to_string();
        let dir = backup_dir(&t, &b.id);
        let key = format!("{dir}{file_name}");
        // The checksum of what we send; computed once if the catalog has none.
        let sha = if b.sha256.is_empty() {
            super::archive::sha256_file_async(b.path.clone()).await?.0
        } else {
            b.sha256.clone()
        };
        if task.size != meta_len {
            // the local file is not what was queued: start over
            task.size = meta_len;
            task.upload_id = None;
            task.parts.clear();
        }
        task.bytes_done = 0;
        task.sent_parts = 0;

        let part_size = if task.part_size > 0 {
            task.part_size
        } else {
            MIN_PART.max(meta_len.div_ceil(9000))
        };
        task.part_size = part_size;

        // Encrypted: every part is its own sealed blob (AAD = key#part), so
        // the same multipart path serves, also for an archive of one part.
        let total_parts = meta_len.div_ceil(part_size).max(1) as u32;
        let sealed_len = meta_len
            + if seal.is_some() {
                total_parts as u64 * extra
            } else {
                0
            };
        if meta_len <= part_size && seal.is_none() {
            let data = tokio::fs::read(&b.path).await?;
            c.put(&key, data, &throttle).await?;
            task.sent_parts = 1;
            task.bytes_done = meta_len;
        } else {
            // Resume: does the store still hold the upload we started?
            let mut done: Vec<(u32, String)> = Vec::new();
            let mut upload_id = None;
            if let Some(uid) = task.upload_id.clone() {
                if let Some(parts) = c.list_parts(&key, &uid).await? {
                    for (n, etag, size) in parts {
                        let off = (n as u64 - 1) * part_size;
                        let want = part_size.min(meta_len.saturating_sub(off)) + extra;
                        if size == want {
                            done.push((n, etag));
                        }
                    }
                    upload_id = Some(uid);
                }
            }
            let upload_id = match upload_id {
                Some(u) => u,
                None => {
                    done.clear();
                    c.create_multipart(&key).await?
                }
            };
            task.upload_id = Some(upload_id.clone());
            task.parts = done.clone();
            self.store.put_copy(task).await?;

            let mut f = tokio::fs::File::open(&b.path).await?;
            for n in 1..=total_parts {
                if done.iter().any(|(p, _)| *p == n) {
                    task.bytes_done += part_size.min(meta_len - (n as u64 - 1) * part_size);
                    continue;
                }
                let off = (n as u64 - 1) * part_size;
                let len = part_size.min(meta_len - off) as usize;
                let mut buf = vec![0u8; len];
                f.seek(std::io::SeekFrom::Start(off)).await?;
                f.read_exact(&mut buf).await?;
                if let Some(sl) = seal {
                    buf = sl.seal(&format!("{key}#{n}"), &buf)?;
                }
                let etag = c.upload_part(&key, &upload_id, n, buf, &throttle).await?;
                done.push((n, etag));
                task.sent_parts += 1;
                task.parts = done.clone();
                task.bytes_done += len as u64;
                self.store.put_copy(task).await?;
            }
            done.sort();
            c.complete_multipart(&key, &upload_id, &done).await?;
        }

        // The object must really be there with the right size.
        match c.head(&key).await? {
            Some((sz, _)) if sz == sealed_len => {}
            Some((sz, _)) => {
                return Err(Error::System(format!(
                    "after upload the object has {sz} bytes, expected {sealed_len}"
                )))
            }
            None => return Err(Error::System("after upload the object is missing".into())),
        }

        // The index goes last: only now does the copy exist as a backup.
        let mut meta_backup = b.clone();
        meta_backup.path = std::path::PathBuf::from(&file_name);
        meta_backup.sha256 = sha.clone();
        let meta = RemoteMeta {
            format: 1,
            backup: meta_backup,
            archive: file_name,
            sha256: sha,
            size: meta_len,
            copied_at: now(),
            source_node: hostname(),
            encrypted: seal.is_some(),
            part_size,
        };
        let body = serde_json::to_vec_pretty(&meta).map_err(|e| Error::System(e.to_string()))?;
        put_obj(
            &c,
            seal,
            &format!("{dir}{META}"),
            body,
            &Throttle::unlimited(),
        )
        .await?;
        task.remote_key = Some(key);
        Ok(())
    }

    // ------------------------------------------------------------------
    // Read back from a target
    // ------------------------------------------------------------------

    /// Every complete backup at a target with its `meta.json` (directory,
    /// meta), and how many `meta.json` could not be opened.
    pub(super) async fn read_metas(
        &self,
        c: &S3Client,
        t: &RemoteTarget,
        seal: Option<&Seal>,
    ) -> Result<(Vec<(String, RemoteMeta)>, u32)> {
        let listing = c.list(&format!("{}backups/", t.prefix), Some("/")).await?;
        let mut out = Vec::new();
        let mut unreadable = 0;
        for p in listing.prefixes {
            let mk = format!("{p}{META}");
            let raw = match c.get(&mk, None).await {
                Ok(r) => r,
                Err(_) => continue,
            };
            let raw = match seal {
                Some(s) => match s.open(&mk, &raw) {
                    Ok(r) => r,
                    Err(_) => {
                        unreadable += 1;
                        continue;
                    }
                },
                None => raw,
            };
            let Ok(m) = serde_json::from_slice::<RemoteMeta>(&raw) else {
                unreadable += 1;
                continue;
            };
            out.push((p, m));
        }
        Ok((out, unreadable))
    }

    /// Complete backups at a target (those with a `meta.json`), newest first.
    pub async fn list_remote_backups(&self, target_id: &str) -> Result<Vec<RemoteBackup>> {
        let t = self.get_target(target_id).await?;
        let c = self.client_of(&t).await?;
        let seal_owned = self.seal_of(&t).await?;
        let (metas, unreadable) = self.read_metas(&c, &t, seal_owned.as_ref()).await?;
        let mut out: Vec<RemoteBackup> = metas
            .into_iter()
            .map(|(_, m)| RemoteBackup {
                id: m.backup.id.clone(),
                target_type: m.backup.target_type.clone(),
                target_id: m.backup.target_id.clone(),
                target_name: m.backup.target_name.clone(),
                timestamp: m.backup.timestamp,
                size: m.backup.size,
                sha256: m.sha256,
                source_node: m.source_node,
            })
            .collect();
        if out.is_empty() && unreadable > 0 {
            return Err(Error::System(format!(
                "{unreadable} backup(s) at the target cannot be opened: wrong recovery key, or the target holds unencrypted copies"
            )));
        }
        out.sort_by(|a, b| b.timestamp.cmp(&a.timestamp).then_with(|| b.id.cmp(&a.id)));
        Ok(out)
    }

    // ------------------------------------------------------------------
    // Retention at the target
    // ------------------------------------------------------------------

    /// Apply the target's retention now (also run after every successful
    /// copy). Deletes are never forced: a target that refuses them (object
    /// lock, a key without delete rights) keeps its copies and the run says
    /// how many deletes were refused.
    pub async fn prune_target(&self, id: &str) -> Result<RetentionReport> {
        let _g = self.copy_lock.lock().await;
        self.prune_target_locked(id).await
    }

    async fn prune_target_locked(&self, id: &str) -> Result<RetentionReport> {
        use super::dedup;
        let t = self.get_target(id).await?;
        let mut rep = RetentionReport::default();
        if t.keep_last == 0 && t.keep_days == 0 {
            rep.note = "no retention is set for this target: everything is kept".into();
            return Ok(rep);
        }
        let c = self.client_of(&t).await?;
        let seal_owned = self.seal_of(&t).await?;
        let seal = seal_owned.as_ref();
        let (mut metas, unreadable) = self.read_metas(&c, &t, seal).await?;
        metas.sort_by(|a, b| {
            b.1.backup
                .timestamp
                .cmp(&a.1.backup.timestamp)
                .then_with(|| b.1.backup.id.cmp(&a.1.backup.id))
        });
        let cutoff = now() - t.keep_days as i64 * 86400;
        let keep = |i: usize, m: &RemoteMeta| {
            i == 0
                || (t.keep_last > 0 && (i as u32) < t.keep_last)
                || (t.keep_days > 0 && m.backup.timestamp >= cutoff)
        };
        let mut kept: Vec<&(String, RemoteMeta)> = Vec::new();
        let mut gone: Vec<&(String, RemoteMeta)> = Vec::new();
        for (i, e) in metas.iter().enumerate() {
            if keep(i, &e.1) {
                kept.push(e);
            } else {
                gone.push(e);
            }
        }
        rep.kept_backups = kept.len() as u32;
        for (dir, m) in &gone {
            let objs = c.list(dir, None).await?.objects;
            // meta.json first: from that moment it is no backup any more
            let mk = format!("{dir}{META}");
            match c.delete(&mk).await {
                Ok(()) => {}
                Err(e) if super::s3::is_refusal(&e) => {
                    rep.refused += 1;
                    rep.kept_backups += 1;
                    continue;
                }
                Err(e) => return Err(e),
            }
            for o in objs.iter().filter(|o| o.key != mk) {
                match c.delete(&o.key).await {
                    Ok(()) => {}
                    Err(e) if super::s3::is_refusal(&e) => rep.refused += 1,
                    Err(e) => return Err(e),
                }
            }
            rep.removed_backups.push(m.backup.id.clone());
        }
        // Chunks no remaining backup refers to. Only when every meta.json
        // could be read (otherwise a chunk may still be in use), and never a
        // chunk younger than a day (a copy in progress sends chunks first).
        let any_dedup = metas
            .iter()
            .any(|(_, m)| m.backup.compression == super::Compression::Dedup);
        if !rep.removed_backups.is_empty() && any_dedup {
            if unreadable > 0 {
                rep.note = format!(
                    "{unreadable} backup(s) could not be opened: unused chunks were not cleaned up"
                );
                return Ok(rep);
            }
            let removed: std::collections::HashSet<&String> = rep.removed_backups.iter().collect();
            let mut used = std::collections::HashSet::new();
            let tmp = self
                .work_dir
                .join("remote")
                .join(format!("gc-{}", uuid::Uuid::new_v4()));
            tokio::fs::create_dir_all(&tmp).await?;
            let mut failed = None;
            for (dir, m) in metas.iter().filter(|(_, m)| {
                !removed.contains(&m.backup.id) && m.backup.compression == super::Compression::Dedup
            }) {
                let ix = tmp.join("index");
                let got = get_obj(&c, seal, &format!("{dir}{}", m.archive)).await;
                let r = match got {
                    Ok(data) => {
                        tokio::fs::write(&ix, data).await?;
                        let ixc = ix.clone();
                        tokio::task::spawn_blocking(move || dedup::index_chunks(&ixc))
                            .await
                            .map_err(|e| Error::System(e.to_string()))
                            .and_then(|r| r)
                    }
                    Err(e) => Err(e),
                };
                match r {
                    Ok(hs) => {
                        for h in hs {
                            used.insert(match seal {
                                Some(s) => s.chunk_name(&h),
                                None => h,
                            });
                        }
                    }
                    Err(e) => {
                        failed = Some(format!("index of {} unreadable ({e})", m.backup.id));
                        break;
                    }
                }
            }
            let _ = tokio::fs::remove_dir_all(&tmp).await;
            if let Some(why) = failed {
                rep.note = format!("unused chunks were not cleaned up: {why}");
                return Ok(rep);
            }
            let fresh = now()
                - self
                    .chunk_grace_secs
                    .load(std::sync::atomic::Ordering::Relaxed);
            for o in c.list(&format!("{}chunks/", t.prefix), None).await?.objects {
                let name = o.key.rsplit('/').next().unwrap_or("");
                if used.contains(name) || o.modified == 0 || o.modified > fresh {
                    continue;
                }
                match c.delete(&o.key).await {
                    Ok(()) => rep.removed_chunks += 1,
                    Err(e) if super::s3::is_refusal(&e) => rep.refused += 1,
                    Err(e) => return Err(e),
                }
            }
        }
        Ok(rep)
    }

    /// Download one backup from a target into a local directory and check it
    /// against the checksum recorded with it. A partial download is
    /// continued. Returns a catalog entry (not stored) pointing at the file.
    pub async fn download_backup(
        &self,
        t: &RemoteTarget,
        backup_id: &str,
        dest: &Path,
    ) -> Result<Backup> {
        if !super::valid_guest_id(backup_id) {
            return Err(Error::Validation("invalid backup id".into()));
        }
        let c = self.client_of(t).await?;
        let seal_owned = self.seal_of(t).await?;
        let seal = seal_owned.as_ref();
        let dir = backup_dir(t, backup_id);
        let raw = c.get(&format!("{dir}{META}"), None).await.map_err(|e| {
            Error::NotFound(format!(
                "backup '{backup_id}' is not (completely) at target '{}': {e}",
                t.id
            ))
        })?;
        let raw = match seal {
            Some(s) => s.open(&format!("{dir}{META}"), &raw)?,
            None => raw,
        };
        let meta: RemoteMeta = serde_json::from_slice(&raw)
            .map_err(|e| Error::System(format!("meta.json at the target is unreadable: {e}")))?;
        // The file name comes from the target: never let it leave `dest`.
        if meta.archive.is_empty()
            || meta.archive.contains('/')
            || meta.archive.contains('\\')
            || meta.archive.starts_with('.')
        {
            return Err(Error::System(
                "meta.json names an unsafe archive file".into(),
            ));
        }
        tokio::fs::create_dir_all(dest).await?;
        let part = dest.join(format!("{}.part", meta.archive));
        let final_path = dest.join(&meta.archive);
        let key = format!("{dir}{}", meta.archive);
        let mut have = tokio::fs::metadata(&part)
            .await
            .map(|m| m.len())
            .unwrap_or(0);
        if have > meta.size {
            tokio::fs::remove_file(&part).await.ok();
            have = 0;
        }
        if meta.encrypted && seal.is_none() {
            return Err(Error::System(
                "this backup is encrypted but the target has no key: add the target with its recovery key".into(),
            ));
        }
        if meta.encrypted && meta.part_size > 0 {
            // whole sealed parts only: continue after the last complete one
            have -= have % meta.part_size;
            tokio::fs::OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(false)
                .open(&part)
                .await?
                .set_len(have)
                .await?;
        }
        let mut f = tokio::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&part)
            .await?;
        const CHUNK: u64 = 16 * 1024 * 1024;
        if let (true, Some(sl)) = (meta.encrypted, seal) {
            if meta.part_size == 0 {
                // one sealed object (the dedup index)
                let data = sl.open(&key, &c.get(&key, None).await?)?;
                tokio::fs::File::create(&part)
                    .await?
                    .write_all(&data)
                    .await?;
                have = data.len() as u64;
                drop(f);
                f = tokio::fs::OpenOptions::new()
                    .append(true)
                    .open(&part)
                    .await?;
            } else {
                let total = meta.size.div_ceil(meta.part_size).max(1);
                let step = meta.part_size + seal::OVERHEAD as u64;
                let mut n = have / meta.part_size + 1;
                while n <= total {
                    let off = (n - 1) * step;
                    let plain = meta.part_size.min(meta.size - (n - 1) * meta.part_size);
                    let data = c
                        .get(&key, Some((off, off + plain + seal::OVERHEAD as u64 - 1)))
                        .await?;
                    let data = sl.open(&format!("{key}#{n}"), &data)?;
                    if data.len() as u64 != plain {
                        return Err(Error::System(format!("part {n} has the wrong size")));
                    }
                    f.write_all(&data).await?;
                    have += plain;
                    n += 1;
                }
            }
        } else {
            while have < meta.size {
                let end = (have + CHUNK).min(meta.size) - 1;
                let data = c.get(&key, Some((have, end))).await?;
                if data.len() as u64 != end - have + 1 {
                    return Err(Error::System(format!(
                        "short read from the target at byte {have}"
                    )));
                }
                f.write_all(&data).await?;
                have += data.len() as u64;
            }
        }
        let _ = have;
        f.flush().await?;
        drop(f);
        let (sum, _) = super::archive::sha256_file_async(part.clone()).await?;
        if sum != meta.sha256 {
            tokio::fs::remove_file(&part).await.ok();
            return Err(Error::System(format!(
                "downloaded archive does not match its checksum (expected {}, got {sum}): the copy at the target is damaged",
                meta.sha256
            )));
        }
        tokio::fs::rename(&part, &final_path).await?;
        if meta.backup.compression == super::Compression::Dedup {
            // The index names the chunks; fetch them next to it, where the
            // normal extract/verify code looks for them.
            use super::dedup;
            let ix = final_path.clone();
            let hashes = tokio::task::spawn_blocking(move || dedup::index_chunks(&ix))
                .await
                .map_err(|e| Error::System(format!("index task failed: {e}")))??;
            let root = dedup::chunk_root(&final_path);
            for h in hashes {
                let p = dedup::chunk_path(&root, &h);
                if tokio::fs::metadata(&p).await.is_ok() {
                    continue;
                }
                if let Some(d) = p.parent() {
                    tokio::fs::create_dir_all(d).await?;
                }
                let ck = chunk_key(t, seal, &h);
                let data = get_obj(&c, seal, &ck).await.map_err(|e| {
                    Error::System(format!(
                        "chunk {h} of backup '{backup_id}' is missing or unreadable at the target: {e}"
                    ))
                })?;
                dedup::check_packed(&h, &data).map_err(|e| {
                    Error::System(format!("the copy at the target is damaged: {e}"))
                })?;
                let tmp = p.with_extension("part");
                tokio::fs::write(&tmp, &data).await?;
                tokio::fs::rename(&tmp, &p).await?;
            }
        }
        let mut b = meta.backup;
        b.path = final_path;
        b.sha256 = meta.sha256;
        b.size = meta.size;
        Ok(b)
    }

    /// Restore a guest straight from a target. Works on a node whose
    /// catalog has never seen the backup: only the target settings are
    /// needed. The archive is downloaded, verified, restored and (unless
    /// `keep_download`) removed again.
    pub async fn restore_from_target(
        &self,
        target_id: &str,
        backup_id: &str,
        req: RestoreRequest,
        keep_download: bool,
    ) -> Result<RestoreResult> {
        let t = self.get_target(target_id).await?;
        let dest = self
            .work_dir
            .join("remote")
            .join(format!("{}-{}", t.id, uuid::Uuid::new_v4()));
        let result = async {
            let mut b = self.download_backup(&t, backup_id, &dest).await?;
            // A private catalog entry: the node's own catalog is not touched.
            let temp_id = format!("remote-{}", uuid::Uuid::new_v4().simple());
            b.id = temp_id.clone();
            b.protected = false;
            b.storage = format!("remote:{}", t.id);
            self.store.put_backup(&b).await?;
            let r = self.restore_backup(&temp_id, req).await;
            let _ = self.store.delete_backup(&temp_id).await;
            let mut r = r?;
            r.backup_id = backup_id.to_string();
            Ok::<_, Error>(r)
        }
        .await;
        if !keep_download {
            let _ = tokio::fs::remove_dir_all(&dest).await;
        }
        result
    }
}

fn hostname() -> String {
    std::fs::read_to_string("/etc/hostname")
        .map(|s| s.trim().to_string())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefix_rules() {
        assert_eq!(norm_prefix("").unwrap(), "");
        assert_eq!(norm_prefix("/a/b/").unwrap(), "a/b/");
        assert!(norm_prefix("a/../b").is_err());
        assert!(norm_prefix("a//b").is_err());
    }

    #[tokio::test]
    async fn secret_is_encrypted_and_not_in_view() {
        let dir = tempfile::tempdir().unwrap();
        let m = BackupManager::with_restore_dir(dir.path().to_path_buf());
        let v = m
            .add_target(TargetInput {
                name: "Wasabi EU".into(),
                bucket: "b".into(),
                access_key: "AK".into(),
                secret_key: "SUPERSECRET".into(),
                ..Default::default()
            })
            .await
            .unwrap();
        assert!(v.recovery_key.is_none());
        let v = v.target;
        assert_eq!(v.id, "wasabi-eu");
        assert!(v.has_secret);
        assert!(!v.encrypted);
        let stored = m.get_target("wasabi-eu").await.unwrap();
        assert!(!stored.secret_enc.contains("SUPERSECRET"));
        assert!(!serde_json::to_string(&v).unwrap().contains("SUPERSECRET"));
        assert_eq!(m.conn_of(&stored).await.unwrap().secret_key, "SUPERSECRET");
    }

    #[tokio::test]
    async fn encrypted_target_keeps_key_only_encrypted_and_recovery_key_reopens_it() {
        let dir = tempfile::tempdir().unwrap();
        let m = BackupManager::with_restore_dir(dir.path().to_path_buf());
        let inp = |id: &str| TargetInput {
            id: id.into(),
            name: "E".into(),
            bucket: "b".into(),
            access_key: "AK".into(),
            secret_key: "S".into(),
            ..Default::default()
        };
        let c = m
            .add_target(TargetInput {
                encrypt: true,
                ..inp("enc")
            })
            .await
            .unwrap();
        let rk = c.recovery_key.clone().expect("shown once");
        assert!(c.target.encrypted && !c.target.key_fingerprint.is_empty());
        let stored = m.get_target("enc").await.unwrap();
        let master = seal::parse_recovery_key(&rk).unwrap();
        assert!(!stored.key_enc.contains(&hex::encode(master)));
        assert!(!serde_json::to_string(&c.target).unwrap().contains("HXRK"));
        // a second node: same bucket, only the recovery key
        let dir2 = tempfile::tempdir().unwrap();
        let m2 = BackupManager::with_restore_dir(dir2.path().to_path_buf());
        let c2 = m2
            .add_target(TargetInput {
                recovery_key: Some(rk),
                ..inp("enc")
            })
            .await
            .unwrap();
        assert!(c2.recovery_key.is_none());
        assert_eq!(c2.target.key_fingerprint, c.target.key_fingerprint);
        // a wrong key is refused at once
        assert!(m2
            .add_target(TargetInput {
                recovery_key: Some("HXRK-nope".into()),
                ..inp("x")
            })
            .await
            .is_err());
    }

    #[test]
    fn protection_is_classified_in_plain_words() {
        // the store reports a retention on what was written
        assert_eq!(classify_protection(true, true), "object-lock");
        assert_eq!(classify_protection(true, false), "object-lock");
        // nothing retained and deletes work: no protection
        assert_eq!(classify_protection(false, false), "none");
        // deletes refused without retention: only partial
        assert_eq!(classify_protection(false, true), "delete-refused");
        assert!(protection_text("none").starts_with("NO."));
        assert!(protection_text("object-lock").starts_with("YES."));
        assert!(protection_text("delete-refused").starts_with("PARTLY."));
        assert!(protection_text("").contains("Not known"));
    }
}
