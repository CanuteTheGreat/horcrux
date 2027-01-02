//! The scheduled verify covers the copies at offsite targets.
//!
//! Once per night, inside the same window as the local verify (`verify_sched`), every target gets
//!
//! * a **cheap check** of every backup stored there: `meta.json` opens (wrong key = a problem), the
//!   archive object exists with the size it must have, and for a dedup backup the index opens and
//!   every chunk it names is at the target;
//! * a **sampled download**: about `verify_sample_mb` MiB are read back, decrypted when the target is
//!   encrypted, and hashed. Dedup backups: random chunks are checked against their hash. Archives that
//!   fit in the sample are downloaded completely and checked against the stored sha256; a bigger
//!   archive gets random parts read back (encrypted: every part is authenticated; plain: the read
//!   only proves the bytes are there). The backups sampled longest ago come first, so over time
//!   every backup is covered.
//!
//! A problem raises one alarm per copy (the same alarm path as a bad local backup), marks the copy
//! for a new upload when the local backup still exists (a damaged chunk is removed at the target
//! first, so the next copy sends it again), and the alarm closes by itself when a later check finds
//! the copy good. Results are kept per target in the database and shown on the Offsite page.

use super::remote::{chunk_key, copy_id, get_obj, RemoteMeta, RemoteTarget};
use super::s3::S3Client;
use super::seal::{self, Seal};
use super::{dedup, BackupManager, Compression};
use horcrux_common::{Error, Result};
use rand::seq::SliceRandom;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap};

const MIB: u64 = 1024 * 1024;
const WINDOW: u64 = 16 * MIB;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteProblem {
    pub backup_id: String,
    pub reason: String,
}

/// Result of the last verify of a target's copies.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct RemoteVerifyState {
    /// Night key the scheduled run belongs to (one run per night and target).
    pub night: String,
    pub last_at: Option<i64>,
    /// None = never run.
    pub last_ok: Option<bool>,
    /// The target could not be read at all (connection, credentials, key).
    pub last_error: Option<String>,
    pub backups_checked: u32,
    pub problems: Vec<RemoteProblem>,
    pub sampled_objects: u32,
    pub sampled_bytes: u64,
    /// Backup id -> when a sample of it was last downloaded.
    pub sampled: BTreeMap<String, i64>,
}

fn now() -> i64 {
    chrono::Utc::now().timestamp()
}

/// Size the archive object has at the target.
fn stored_len(m: &RemoteMeta) -> u64 {
    if !m.encrypted {
        m.size
    } else if m.part_size == 0 {
        m.size + seal::OVERHEAD as u64
    } else {
        m.size + m.size.div_ceil(m.part_size).max(1) * seal::OVERHEAD as u64
    }
}

impl BackupManager {
    /// Verify the copies at one target now (cheap check and sample), whatever the night.
    pub async fn verify_target(&self, id: &str) -> Result<RemoteVerifyState> {
        let _g = self.copy_lock.lock().await;
        self.verify_target_locked(id, None).await
    }

    /// Nightly: every target once per night. A target whose copy or retention work is
    /// running is left for the next tick.
    pub(super) async fn verify_remote_pass(&self, night: &str) {
        let Ok(targets) = self.store.list_targets().await else {
            return;
        };
        for t in targets {
            if self
                .store
                .get_remote_verify(&t.id)
                .await
                .is_some_and(|s| s.night == night)
            {
                continue;
            }
            let Ok(_g) = self.copy_lock.try_lock() else {
                return;
            };
            if let Err(e) = self.verify_target_locked(&t.id, Some(night)).await {
                tracing::warn!("verify of the copies at target {}: {e}", t.id);
            }
        }
    }

    async fn verify_target_locked(
        &self,
        id: &str,
        night: Option<&str>,
    ) -> Result<RemoteVerifyState> {
        let t = self.get_target(id).await?;
        let mut st = self.store.get_remote_verify(id).await.unwrap_or_default();
        if let Some(n) = night {
            st.night = n.to_string();
        }
        st.last_at = Some(now());
        st.problems.clear();
        st.last_error = None;
        st.backups_checked = 0;
        st.sampled_objects = 0;
        st.sampled_bytes = 0;
        let run = self.verify_target_inner(&t, &mut st).await;
        match run {
            Ok(()) => st.last_ok = Some(st.problems.is_empty()),
            Err(e) => {
                st.last_ok = Some(false);
                st.last_error = Some(e.to_string());
            }
        }
        self.store.put_remote_verify(id, &st).await?;
        Ok(st)
    }

    async fn verify_target_inner(
        &self,
        t: &RemoteTarget,
        st: &mut RemoteVerifyState,
    ) -> Result<()> {
        let c = self.client_of(t).await?;
        let seal_owned = self.seal_of(t).await?;
        let seal = seal_owned.as_ref();
        let (mut metas, unreadable) = self.read_metas(&c, t, seal).await?;
        if unreadable > 0 {
            st.problems.push(RemoteProblem {
                backup_id: String::new(),
                reason: format!(
                    "{unreadable} backup(s) at the target cannot be opened (wrong key, or damaged meta.json)"
                ),
            });
        }
        metas.sort_by_key(|(_, m)| (st.sampled.get(&m.backup.id).copied(), m.backup.timestamp));
        st.backups_checked = metas.len() as u32;

        // ---- cheap check
        let mut chunk_sizes: Option<HashMap<String, u64>> = None;
        let mut hashes_of: HashMap<String, Vec<String>> = HashMap::new();
        let mut bad: BTreeMap<String, String> = BTreeMap::new();
        for (dir, m) in &metas {
            let key = format!("{dir}{}", m.archive);
            match c.head(&key).await? {
                None => {
                    bad.insert(m.backup.id.clone(), "the archive object is missing".into());
                    continue;
                }
                Some((sz, _)) if sz != stored_len(m) => {
                    bad.insert(
                        m.backup.id.clone(),
                        format!(
                            "the archive object has {sz} bytes, expected {}",
                            stored_len(m)
                        ),
                    );
                    continue;
                }
                _ => {}
            }
            if m.backup.compression == Compression::Dedup {
                let hs = match self.index_hashes(&c, seal, &key).await {
                    Ok(h) => h,
                    Err(e) => {
                        bad.insert(
                            m.backup.id.clone(),
                            format!("the index cannot be read: {e}"),
                        );
                        continue;
                    }
                };
                if chunk_sizes.is_none() {
                    let mut map = HashMap::new();
                    for o in c.list(&format!("{}chunks/", t.prefix), None).await?.objects {
                        if let Some(n) = o.key.rsplit('/').next() {
                            map.insert(n.to_string(), o.size);
                        }
                    }
                    chunk_sizes = Some(map);
                }
                let have = chunk_sizes.as_ref().expect("just set");
                let missing = hs
                    .iter()
                    .filter(|h| {
                        let n = match seal {
                            Some(s) => s.chunk_name(h),
                            None => (*h).clone(),
                        };
                        !matches!(have.get(&n), Some(sz) if *sz > 0)
                    })
                    .count();
                if missing > 0 {
                    bad.insert(
                        m.backup.id.clone(),
                        format!(
                            "{missing} of {} chunk(s) are missing at the target",
                            hs.len()
                        ),
                    );
                    continue;
                }
                hashes_of.insert(m.backup.id.clone(), hs);
            }
        }

        // ---- sampled download
        let budget = t.verify_sample_mb as u64 * MIB;
        let mut used = 0u64;
        if budget > 0 {
            for (dir, m) in &metas {
                if used >= budget && st.sampled_objects > 0 {
                    break;
                }
                if bad.contains_key(&m.backup.id) {
                    continue;
                }
                let left = budget.saturating_sub(used);
                let r = if m.backup.compression == Compression::Dedup {
                    let hs = hashes_of.get(&m.backup.id).cloned().unwrap_or_default();
                    self.sample_chunks(&c, t, seal, &hs, left, st).await
                } else {
                    self.sample_archive(&c, seal, dir, m, left, st).await
                };
                match r {
                    Ok(n) => used += n,
                    Err(e) => {
                        bad.insert(m.backup.id.clone(), e.to_string());
                    }
                }
                st.sampled.insert(m.backup.id.clone(), now());
            }
        }
        st.sampled_bytes = used;
        st.sampled
            .retain(|id, _| metas.iter().any(|(_, m)| &m.backup.id == id));

        // ---- consequences
        for (dir, m) in &metas {
            let _ = dir;
            match bad.get(&m.backup.id) {
                Some(reason) => {
                    st.problems.push(RemoteProblem {
                        backup_id: m.backup.id.clone(),
                        reason: reason.clone(),
                    });
                    self.remote_problem(t, m, reason).await;
                }
                None => self.remote_good(t, m).await,
            }
        }
        Ok(())
    }

    /// Hashes named by a dedup index at the target.
    async fn index_hashes(
        &self,
        c: &S3Client,
        seal: Option<&Seal>,
        key: &str,
    ) -> Result<Vec<String>> {
        let data = get_obj(c, seal, key).await?;
        let tmp = self
            .work_dir
            .join("remote")
            .join(format!("vx-{}", uuid::Uuid::new_v4()));
        tokio::fs::create_dir_all(&tmp).await?;
        let ix = tmp.join("index");
        let r = async {
            tokio::fs::write(&ix, data).await?;
            let ix2 = ix.clone();
            tokio::task::spawn_blocking(move || dedup::index_chunks(&ix2))
                .await
                .map_err(|e| Error::System(e.to_string()))?
        }
        .await;
        let _ = tokio::fs::remove_dir_all(&tmp).await;
        r
    }

    /// Download random chunks of a dedup backup and check each against its hash.
    async fn sample_chunks(
        &self,
        c: &S3Client,
        t: &RemoteTarget,
        seal: Option<&Seal>,
        hashes: &[String],
        left: u64,
        st: &mut RemoteVerifyState,
    ) -> Result<u64> {
        let mut pick: Vec<&String> = hashes.iter().collect();
        pick.shuffle(&mut rand::thread_rng());
        let mut used = 0;
        for h in pick.into_iter().take(16) {
            if used >= left && used > 0 {
                break;
            }
            let key = chunk_key(t, seal, h);
            let raw = c
                .get(&key, None)
                .await
                .map_err(|e| Error::System(format!("chunk {h} cannot be read: {e}")))?;
            used += raw.len() as u64;
            let checked = match seal {
                Some(s) => s.open(&key, &raw),
                None => Ok(raw),
            }
            .and_then(|packed| dedup::check_packed(h, &packed));
            if let Err(e) = checked {
                // remove the damaged chunk so the next copy sends it again
                let _ = c.delete(&key).await;
                return Err(Error::System(format!("chunk {h} is damaged: {e}")));
            }
            st.sampled_objects += 1;
        }
        Ok(used)
    }

    /// Read back an archive: completely (and hashed) when it fits the sample, else random parts.
    async fn sample_archive(
        &self,
        c: &S3Client,
        seal: Option<&Seal>,
        dir: &str,
        m: &RemoteMeta,
        left: u64,
        st: &mut RemoteVerifyState,
    ) -> Result<u64> {
        let key = format!("{dir}{}", m.archive);
        let whole = m.size <= left;
        let read_err = |e: Error| Error::System(format!("the archive cannot be read back: {e}"));
        // single sealed object (index) or plain single object read as windows
        match (seal, m.encrypted, m.part_size) {
            (Some(s), true, 0) => {
                let data = s
                    .open(&key, &c.get(&key, None).await.map_err(read_err)?)
                    .map_err(|e| Error::System(format!("the archive is damaged: {e}")))?;
                if hex::encode(Sha256::digest(&data)) != m.sha256 {
                    return Err(Error::System(
                        "the archive does not match its checksum".into(),
                    ));
                }
                st.sampled_objects += 1;
                Ok(data.len() as u64)
            }
            (Some(s), true, part) => {
                let total = m.size.div_ceil(part).max(1);
                let step = part + seal::OVERHEAD as u64;
                let mut order: Vec<u64> = (1..=total).collect();
                if !whole {
                    order.shuffle(&mut rand::thread_rng());
                    order.truncate(((left / part).max(1)) as usize);
                }
                let mut hasher = Sha256::new();
                let mut used = 0;
                for n in if whole { (1..=total).collect() } else { order } {
                    let plain = part.min(m.size - (n - 1) * part);
                    let off = (n - 1) * step;
                    let raw = c
                        .get(&key, Some((off, off + plain + seal::OVERHEAD as u64 - 1)))
                        .await
                        .map_err(read_err)?;
                    let data = s
                        .open(&format!("{key}#{n}"), &raw)
                        .map_err(|e| Error::System(format!("part {n} is damaged: {e}")))?;
                    used += raw.len() as u64;
                    hasher.update(&data);
                    st.sampled_objects += 1;
                }
                if whole && hex::encode(hasher.finalize()) != m.sha256 {
                    return Err(Error::System(
                        "the archive does not match its checksum".into(),
                    ));
                }
                Ok(used)
            }
            _ => {
                if whole {
                    let mut hasher = Sha256::new();
                    let mut off = 0;
                    while off < m.size {
                        let end = (off + WINDOW).min(m.size) - 1;
                        let data = c.get(&key, Some((off, end))).await.map_err(read_err)?;
                        if data.len() as u64 != end - off + 1 {
                            return Err(Error::System(format!("short read at byte {off}")));
                        }
                        hasher.update(&data);
                        off += data.len() as u64;
                    }
                    if hex::encode(hasher.finalize()) != m.sha256 {
                        return Err(Error::System(
                            "the archive does not match its checksum".into(),
                        ));
                    }
                    st.sampled_objects += 1;
                    Ok(m.size)
                } else {
                    // too big for the sample and no hash per part: prove that random windows can be read
                    let windows = m.size.div_ceil(WINDOW);
                    let mut used = 0;
                    let mut picks: Vec<u64> = (0..windows).collect();
                    picks.shuffle(&mut rand::thread_rng());
                    for w in picks.into_iter().take(((left / WINDOW).max(1)) as usize) {
                        let off = w * WINDOW;
                        let end = (off + WINDOW).min(m.size) - 1;
                        let data = c.get(&key, Some((off, end))).await.map_err(read_err)?;
                        if data.len() as u64 != end - off + 1 {
                            return Err(Error::System(format!("short read at byte {off}")));
                        }
                        used += data.len() as u64;
                        st.sampled_objects += 1;
                    }
                    Ok(used)
                }
            }
        }
    }

    /// A copy failed the check: one alarm, and (if the local backup still exists) a new upload.
    async fn remote_problem(&self, t: &RemoteTarget, m: &RemoteMeta, reason: &str) {
        let id = copy_id(&m.backup.id, &t.id);
        let mut b = m.backup.clone();
        b.id = id.clone();
        b.storage = format!("remote:{}", t.id);
        self.raise_alarm_for(&b, &m.backup.id, reason).await;
        if let Ok(Some(mut task)) = self.store.get_copy(&id).await {
            if self
                .store
                .get_backup(&m.backup.id)
                .await
                .ok()
                .flatten()
                .is_some()
            {
                task.state = "failed".into();
                task.attempts = 0;
                task.error = Some(format!("the copy at the target failed its check: {reason}"));
                task.finished_at = Some(0);
                task.upload_id = None;
                task.parts.clear();
                let _ = self.store.put_copy(&task).await;
            }
        }
    }

    async fn remote_good(&self, t: &RemoteTarget, m: &RemoteMeta) {
        let id = copy_id(&m.backup.id, &t.id);
        self.close_remote_alarm(&id, &t.id, &m.backup.id).await;
    }
}
