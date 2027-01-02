//! Second Horcrux node as an offsite copy, **pull mode**.
//!
//! The node that keeps the copies (B) connects to the node that is backed up (A) over the
//! node-to-node channel and reads its backups. A never holds a credential for B and cannot
//! push, change or delete anything on B: a hacked A cannot reach the copies. The token B sends is
//! a short-lived `cluster-backup-pull` service token that is valid only for `GET /api/backup-peer/`
//! (A's side is [`BackupManager::peer_list`] and friends, served read-only by the API).
//!
//! * B lists A's backups, downloads the ones it does not have (archives resumable, in windows,
//!   checked against A's sha256; dedup backups: the index, then only the chunks B lacks), and
//!   records them in its own catalog as `pull-<source>-<id>` on storage `pull:<source>`.
//! * They are ordinary backups on B: the scheduled verify covers them, and B restores them with
//!   the normal restore (`horcrux backup restore pull-…`).
//! * A pull runs on a schedule (`every_minutes`) from B's scheduler, or by hand. A failed pull
//!   changes nothing on A and is retried on the next round; a half download is continued.
//! * `keep_last` removes the oldest pulled backups of that source on B.

use super::{archive, dedup, now, Backup, BackupManager, Compression};
use horcrux_common::{Error, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::io::AsyncWriteExt;

/// Mints a token for one request to the source node.
pub type TokenFn = Arc<dyn Fn() -> Result<String> + Send + Sync>;

const WINDOW: u64 = 16 * 1024 * 1024;

fn every_default() -> u32 {
    60
}

/// Another Horcrux node this node pulls backups from.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PullSource {
    pub id: String,
    pub name: String,
    /// Base URL of the source's API, e.g. `https://10.0.0.5:8006`.
    pub address: String,
    /// Minutes between pulls.
    #[serde(default = "every_default")]
    pub every_minutes: u32,
    /// Keep the newest N pulled backups of this source (0 = keep all).
    #[serde(default)]
    pub keep_last: u32,
    #[serde(default)]
    pub created_at: i64,
    #[serde(default)]
    pub last_run_at: Option<i64>,
    #[serde(default)]
    pub last_ok: Option<bool>,
    #[serde(default)]
    pub last_error: Option<String>,
    /// Backups the last pull added.
    #[serde(default)]
    pub last_new: u32,
}

/// A backup as the source offers it: the catalog entry (path = file name only) and the size of the
/// file to download (for a space-saving backup that is the index, not the data it stands for).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PeerBackup {
    #[serde(flatten)]
    pub backup: Backup,
    pub file_size: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct PullInput {
    #[serde(default)]
    pub id: String,
    pub name: String,
    pub address: String,
    #[serde(default)]
    pub every_minutes: Option<u32>,
    #[serde(default)]
    pub keep_last: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct PullReport {
    pub new_backups: Vec<String>,
    pub skipped: u32,
    pub failed: Vec<String>,
    pub bytes: u64,
    pub removed: Vec<String>,
}

fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
}

fn local_id(source: &str, remote: &str) -> String {
    format!("pull-{source}-{remote}")
}

struct Peer {
    base: String,
    client: reqwest::Client,
    token: TokenFn,
}

impl Peer {
    fn new(base: &str, token: TokenFn) -> Result<Self> {
        let client = reqwest::Client::builder()
            .danger_accept_invalid_certs(true) // node-to-node, like the other peer calls
            .connect_timeout(std::time::Duration::from_secs(15))
            .timeout(std::time::Duration::from_secs(600))
            .build()
            .map_err(|e| Error::System(format!("http client: {e}")))?;
        Ok(Self {
            base: base.trim_end_matches('/').to_string(),
            client,
            token,
        })
    }

    async fn get(&self, path: &str, range: Option<(u64, u64)>) -> Result<Vec<u8>> {
        let mut req = self
            .client
            .get(format!("{}{path}", self.base))
            .bearer_auth((self.token)()?);
        if let Some((a, b)) = range {
            req = req.header("range", format!("bytes={a}-{b}"));
        }
        let resp = req
            .send()
            .await
            .map_err(|e| Error::System(format!("source node {}: {e}", self.base)))?;
        let st = resp.status();
        if !st.is_success() {
            return Err(Error::System(format!(
                "source node answered {st} for {path}: {}",
                resp.text().await.unwrap_or_default()
            )));
        }
        Ok(resp
            .bytes()
            .await
            .map_err(|e| Error::System(format!("source node {}: {e}", self.base)))?
            .to_vec())
    }
}

impl BackupManager {
    // ------------------------------------------------------------------
    // Source side (A): read-only views the API serves to a pulling node
    // ------------------------------------------------------------------

    /// What a pulling node may see: this node's own backups (never ones it pulled itself),
    /// with the file name instead of the path.
    pub async fn peer_list(&self) -> Result<Vec<PeerBackup>> {
        let mut out = Vec::new();
        for mut b in self.store.list_backups().await? {
            if b.storage.starts_with("pull:") || b.storage.starts_with("remote:") {
                continue;
            }
            if !b.path.exists() {
                continue;
            }
            if b.sha256.is_empty() {
                b.sha256 = archive::sha256_file_async(b.path.clone()).await?.0;
            }
            let file_size = tokio::fs::metadata(&b.path).await?.len();
            let name = b.path.file_name().map(PathBuf::from).unwrap_or_default();
            b.path = name;
            out.push(PeerBackup {
                backup: b,
                file_size,
            });
        }
        Ok(out)
    }

    fn peer_visible(b: &Backup) -> bool {
        !(b.storage.starts_with("pull:") || b.storage.starts_with("remote:"))
    }

    /// Archive (or dedup index) file of a backup and its size.
    pub async fn peer_file(&self, id: &str) -> Result<(PathBuf, u64)> {
        let b = self.get_backup(id).await?;
        if !Self::peer_visible(&b) {
            return Err(Error::NotFound(format!("backup '{id}' not found")));
        }
        let len = tokio::fs::metadata(&b.path)
            .await
            .map_err(|_| Error::NotFound(format!("backup '{id}' has no archive")))?
            .len();
        Ok((b.path, len))
    }

    /// Bytes `a..=b` of a backup's archive (a window of at most 64 MiB); `b` is clipped to the file.
    pub async fn peer_file_range(&self, id: &str, a: u64, b: u64) -> Result<Vec<u8>> {
        use tokio::io::{AsyncReadExt, AsyncSeekExt};
        let (path, len) = self.peer_file(id).await?;
        if a > b || (a >= len && len > 0) {
            return Err(Error::Validation("range not satisfiable".into()));
        }
        if len == 0 {
            return Ok(Vec::new());
        }
        let b = b.min(len - 1).min(a + 64 * 1024 * 1024 - 1);
        let mut f = tokio::fs::File::open(&path).await?;
        f.seek(std::io::SeekFrom::Start(a)).await?;
        let mut buf = vec![0u8; (b - a + 1) as usize];
        f.read_exact(&mut buf).await?;
        Ok(buf)
    }

    /// Packed chunk of a dedup backup.
    pub async fn peer_chunk(&self, id: &str, hash: &str) -> Result<PathBuf> {
        let b = self.get_backup(id).await?;
        if !Self::peer_visible(&b)
            || b.compression != Compression::Dedup
            || !dedup::valid_hash(hash)
        {
            return Err(Error::NotFound("chunk not found".into()));
        }
        let p = dedup::chunk_path(&dedup::chunk_root(&b.path), hash);
        if !p.exists() {
            return Err(Error::NotFound("chunk not found".into()));
        }
        Ok(p)
    }

    // ------------------------------------------------------------------
    // Node that keeps the copies (B)
    // ------------------------------------------------------------------

    /// The API gives the manager the function that mints tokens (the manager itself does not
    /// know the cluster secret).
    pub fn set_peer_token_fn(&self, f: TokenFn) {
        let _ = self.peer_token.set(f);
    }

    pub async fn add_pull_source(&self, inp: PullInput) -> Result<PullSource> {
        if inp.name.trim().is_empty() {
            return Err(Error::Validation("name is required".into()));
        }
        let addr = inp.address.trim().trim_end_matches('/').to_string();
        if !(addr.starts_with("http://") || addr.starts_with("https://")) || addr.len() < 9 {
            return Err(Error::Validation(
                "address must be the source node's API URL, e.g. https://10.0.0.5:8006".into(),
            ));
        }
        let id = if inp.id.trim().is_empty() {
            inp.name
                .trim()
                .to_lowercase()
                .chars()
                .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
                .collect::<String>()
                .trim_matches('-')
                .chars()
                .take(40)
                .collect()
        } else {
            inp.id.trim().to_string()
        };
        if !valid_id(&id) {
            return Err(Error::Validation(
                "invalid id (letters, digits, '-', '_')".into(),
            ));
        }
        if self.store.get_pull(&id).await.is_some() {
            return Err(Error::Validation(format!(
                "pull source '{id}' already exists"
            )));
        }
        let every = inp.every_minutes.unwrap_or(60);
        if every == 0 || every > 7 * 24 * 60 {
            return Err(Error::Validation(
                "every_minutes must be between 1 and 10080".into(),
            ));
        }
        let p = PullSource {
            id,
            name: inp.name.trim().to_string(),
            address: addr,
            every_minutes: every,
            keep_last: inp.keep_last,
            created_at: now(),
            last_run_at: None,
            last_ok: None,
            last_error: None,
            last_new: 0,
        };
        self.store.put_pull(&p).await?;
        Ok(p)
    }

    pub async fn list_pull_sources(&self) -> Vec<PullSource> {
        self.store.list_pulls().await
    }

    /// Forget a source. Backups already pulled stay (they are ordinary backups here).
    pub async fn delete_pull_source(&self, id: &str) -> Result<()> {
        if self.store.get_pull(id).await.is_none() {
            return Err(Error::NotFound(format!("pull source '{id}' not found")));
        }
        self.store.delete_pull(id).await
    }

    /// Pull every source that is due.
    pub(super) async fn run_due_pulls(&self) {
        for p in self.store.list_pulls().await {
            let due = p
                .last_run_at
                .is_none_or(|t| now() - t >= i64::from(p.every_minutes) * 60);
            if due {
                if let Err(e) = self.pull_now(&p.id).await {
                    tracing::warn!("pull from {}: {e}", p.id);
                }
            }
        }
    }

    /// Pull from one source now. One pull at a time.
    pub async fn pull_now(&self, id: &str) -> Result<PullReport> {
        let Some(token) = self.peer_token.get().cloned() else {
            return Err(Error::System(
                "this node has no node-to-node token (cluster secret) yet".into(),
            ));
        };
        let _one = self.pull_lock.lock().await;
        let mut src = self
            .store
            .get_pull(id)
            .await
            .ok_or_else(|| Error::NotFound(format!("pull source '{id}' not found")))?;
        let r = self.pull_inner(&src, token).await;
        src.last_run_at = Some(now());
        match &r {
            Ok(rep) => {
                src.last_ok = Some(rep.failed.is_empty());
                src.last_error = rep.failed.first().cloned();
                src.last_new = rep.new_backups.len() as u32;
            }
            Err(e) => {
                src.last_ok = Some(false);
                src.last_error = Some(e.to_string());
                src.last_new = 0;
            }
        }
        // the source may have been removed meanwhile
        if self.store.get_pull(id).await.is_some() {
            self.store.put_pull(&src).await?;
        }
        r
    }

    async fn pull_inner(&self, src: &PullSource, token: TokenFn) -> Result<PullReport> {
        let peer = Peer::new(&src.address, token)?;
        let raw = peer.get("/api/backup-peer/backups", None).await?;
        let mut remote: Vec<PeerBackup> = serde_json::from_slice(&raw)
            .map_err(|e| Error::System(format!("source node's backup list is unreadable: {e}")))?;
        remote.sort_by_key(|b| b.backup.timestamp);
        let mut rep = PullReport::default();
        for pb in remote {
            let (rb, file_size) = (pb.backup, pb.file_size);
            if !super::valid_guest_id(&rb.id) {
                rep.failed.push(format!("{}: unsafe backup id", rb.id));
                continue;
            }
            let lid = local_id(&src.id, &rb.id);
            if self.store.get_backup(&lid).await?.is_some() {
                rep.skipped += 1;
                continue;
            }
            match self
                .pull_one(&peer, src, &rb, file_size, &lid, &mut rep.bytes)
                .await
            {
                Ok(()) => rep.new_backups.push(lid),
                Err(e) => rep.failed.push(format!("{}: {e}", rb.id)),
            }
        }
        if src.keep_last > 0 {
            let mut mine: Vec<Backup> = self
                .store
                .list_backups()
                .await?
                .into_iter()
                .filter(|b| b.storage == format!("pull:{}", src.id))
                .collect();
            mine.sort_by_key(|b| std::cmp::Reverse(b.timestamp));
            for b in mine.into_iter().skip(src.keep_last.max(1) as usize) {
                if b.protected {
                    continue;
                }
                if self.delete_backup(&b.id).await.is_ok() {
                    rep.removed.push(b.id);
                }
            }
        }
        Ok(rep)
    }

    async fn pull_one(
        &self,
        peer: &Peer,
        src: &PullSource,
        rb: &Backup,
        file_size: u64,
        lid: &str,
        bytes: &mut u64,
    ) -> Result<()> {
        let name = rb
            .path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("")
            .to_string();
        // the name comes from another node: it must stay inside our directory
        if name.is_empty() || name.contains('/') || name.contains('\\') || name.starts_with('.') {
            return Err(Error::System(
                "the source names an unsafe archive file".into(),
            ));
        }
        let dir = self.work_dir.join("pull").join(&src.id);
        tokio::fs::create_dir_all(&dir).await?;
        let final_path = dir.join(format!("{}-{name}", rb.id));
        let part = dir.join(format!("{}-{name}.part", rb.id));
        self.download_file(
            peer,
            &format!("/api/backup-peer/backups/{}/file", rb.id),
            &part,
            file_size,
        )
        .await?;
        let (sum, len) = archive::sha256_file_async(part.clone()).await?;
        if !rb.sha256.is_empty() && sum != rb.sha256 {
            let _ = tokio::fs::remove_file(&part).await;
            return Err(Error::System(format!(
                "downloaded archive does not match the source's checksum (expected {}, got {sum})",
                rb.sha256
            )));
        }
        tokio::fs::rename(&part, &final_path).await?;
        *bytes += len;
        if rb.compression == Compression::Dedup {
            let ix = final_path.clone();
            let hashes = tokio::task::spawn_blocking(move || dedup::index_chunks(&ix))
                .await
                .map_err(|e| Error::System(e.to_string()))??;
            let root = dedup::chunk_root(&final_path);
            for h in hashes {
                let p = dedup::chunk_path(&root, &h);
                if tokio::fs::metadata(&p).await.is_ok() {
                    continue;
                }
                if let Some(d) = p.parent() {
                    tokio::fs::create_dir_all(d).await?;
                }
                let data = peer
                    .get(
                        &format!("/api/backup-peer/backups/{}/chunks/{h}", rb.id),
                        None,
                    )
                    .await?;
                dedup::check_packed(&h, &data)
                    .map_err(|e| Error::System(format!("chunk from the source is damaged: {e}")))?;
                *bytes += data.len() as u64;
                let tmp = p.with_extension("part");
                tokio::fs::write(&tmp, &data).await?;
                tokio::fs::rename(&tmp, &p).await?;
            }
        }
        let mut b = rb.clone();
        b.id = lid.to_string();
        b.path = final_path;
        b.storage = format!("pull:{}", src.id);
        b.protected = false;
        b.job_id = None;
        b.verify_state = None;
        b.verified_at = None;
        b.verify_error = None;
        b.notes = Some(format!(
            "pulled from node {} ({}), backup {}",
            src.name, src.address, rb.id
        ));
        self.store.put_backup(&b).await
    }

    /// Download `path` into `part` in windows, continuing a partial file.
    async fn download_file(&self, peer: &Peer, path: &str, part: &Path, size: u64) -> Result<()> {
        let mut have = tokio::fs::metadata(part)
            .await
            .map(|m| m.len())
            .unwrap_or(0);
        if have > size {
            let _ = tokio::fs::remove_file(part).await;
            have = 0;
        }
        let mut f = tokio::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(part)
            .await?;
        while have < size {
            let end = (have + WINDOW).min(size) - 1;
            let data = peer.get(path, Some((have, end))).await?;
            if data.len() as u64 != end - have + 1 {
                return Err(Error::System(format!(
                    "short read from the source at byte {have}"
                )));
            }
            f.write_all(&data).await?;
            have += data.len() as u64;
        }
        f.flush().await?;
        Ok(())
    }
}
