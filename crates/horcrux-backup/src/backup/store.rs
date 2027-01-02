//! Backup catalog and job store: in memory, written through to the
//! database's `config_objects` table (kinds `backup` / `backup_job`, see
//! `db::config_store`) when the manager was built with a database, so both
//! survive restarts.
use super::pull::PullSource;
use super::remote::{CopyTask, RemoteTarget};
use super::remote_verify::RemoteVerifyState;
use super::verify_sched::{VerifyAlarm, VerifySettings, VerifyState};
use super::{Backup, BackupJob};
use crate::db::config_store::{kinds, ConfigStore};
use horcrux_common::Result;
use std::collections::HashMap;
use tokio::sync::RwLock;

pub struct Store {
    backups: RwLock<HashMap<String, Backup>>,
    jobs: RwLock<HashMap<String, BackupJob>>,
    targets: RwLock<HashMap<String, RemoteTarget>>,
    copies: RwLock<HashMap<String, CopyTask>>,
    remote_verify: RwLock<HashMap<String, RemoteVerifyState>>,
    pulls: RwLock<HashMap<String, PullSource>>,
    verify_settings: RwLock<VerifySettings>,
    verify_state: RwLock<VerifyState>,
    alarms: RwLock<HashMap<String, VerifyAlarm>>,
    db: Option<ConfigStore>,
}

impl Store {
    pub fn memory() -> Self {
        Self {
            backups: RwLock::new(HashMap::new()),
            jobs: RwLock::new(HashMap::new()),
            targets: RwLock::new(HashMap::new()),
            copies: RwLock::new(HashMap::new()),
            remote_verify: RwLock::new(HashMap::new()),
            pulls: RwLock::new(HashMap::new()),
            verify_settings: RwLock::new(VerifySettings::default()),
            verify_state: RwLock::new(VerifyState::default()),
            alarms: RwLock::new(HashMap::new()),
            db: None,
        }
    }

    /// Load the persisted catalog and jobs.
    pub async fn load(db: ConfigStore) -> Result<Self> {
        let mut backups = HashMap::new();
        for b in db.load_values::<Backup>(kinds::BACKUP).await? {
            if !b.path.exists() {
                tracing::warn!("Backup {} archive {} is missing", b.id, b.path.display());
            }
            backups.insert(b.id.clone(), b);
        }
        let mut jobs = HashMap::new();
        for j in db.load_values::<BackupJob>(kinds::BACKUP_JOB).await? {
            jobs.insert(j.id.clone(), j);
        }
        let mut targets = HashMap::new();
        for t in db.load_values::<RemoteTarget>(kinds::BACKUP_TARGET).await? {
            targets.insert(t.id.clone(), t);
        }
        let mut copies = HashMap::new();
        for c in db.load_values::<CopyTask>(kinds::BACKUP_COPY).await? {
            copies.insert(c.id(), c);
        }
        let mut pulls = HashMap::new();
        for p in db.load_values::<PullSource>(kinds::BACKUP_PULL).await? {
            pulls.insert(p.id.clone(), p);
        }
        let mut remote_verify = HashMap::new();
        for v in db
            .load::<RemoteVerifyState>(kinds::BACKUP_REMOTE_VERIFY)
            .await?
        {
            remote_verify.insert(v.0, v.1);
        }
        // No row = an installation from before the scheduled verify: the defaults (on) apply.
        let settings = db
            .load_values::<VerifySettings>(kinds::BACKUP_VERIFY_SETTINGS)
            .await?
            .into_iter()
            .next()
            .unwrap_or_default();
        let vstate = db
            .load_values::<VerifyState>(kinds::BACKUP_VERIFY_STATE)
            .await?
            .into_iter()
            .next()
            .unwrap_or_default();
        let mut alarms = HashMap::new();
        for a in db
            .load_values::<VerifyAlarm>(kinds::BACKUP_VERIFY_ALARM)
            .await?
        {
            alarms.insert(a.backup_id.clone(), a);
        }
        tracing::info!(
            "Loaded {} backup(s) and {} backup job(s) from database",
            backups.len(),
            jobs.len()
        );
        Ok(Self {
            backups: RwLock::new(backups),
            jobs: RwLock::new(jobs),
            targets: RwLock::new(targets),
            copies: RwLock::new(copies),
            remote_verify: RwLock::new(remote_verify),
            pulls: RwLock::new(pulls),
            verify_settings: RwLock::new(settings),
            verify_state: RwLock::new(vstate),
            alarms: RwLock::new(alarms),
            db: Some(db),
        })
    }

    pub async fn put_backup(&self, b: &Backup) -> Result<()> {
        let mut map = self.backups.write().await;
        if let Some(db) = &self.db {
            db.put(kinds::BACKUP, &b.id, b).await?;
        }
        map.insert(b.id.clone(), b.clone());
        Ok(())
    }

    pub async fn get_backup(&self, id: &str) -> Result<Option<Backup>> {
        Ok(self.backups.read().await.get(id).cloned())
    }

    /// All backups, newest first.
    pub async fn list_backups(&self) -> Result<Vec<Backup>> {
        let mut list: Vec<Backup> = self.backups.read().await.values().cloned().collect();
        list.sort_by(|a, b| b.timestamp.cmp(&a.timestamp).then_with(|| b.id.cmp(&a.id)));
        Ok(list)
    }

    pub async fn delete_backup(&self, id: &str) -> Result<()> {
        let mut map = self.backups.write().await;
        if let Some(db) = &self.db {
            db.delete(kinds::BACKUP, id).await?;
        }
        map.remove(id);
        Ok(())
    }

    pub async fn put_job(&self, j: &BackupJob) -> Result<()> {
        let mut map = self.jobs.write().await;
        if let Some(db) = &self.db {
            db.put(kinds::BACKUP_JOB, &j.id, j).await?;
        }
        map.insert(j.id.clone(), j.clone());
        Ok(())
    }

    pub async fn list_jobs(&self) -> Result<Vec<BackupJob>> {
        let mut list: Vec<BackupJob> = self.jobs.read().await.values().cloned().collect();
        list.sort_by(|a, b| a.id.cmp(&b.id));
        Ok(list)
    }

    pub async fn get_job(&self, id: &str) -> Result<Option<BackupJob>> {
        Ok(self.jobs.read().await.get(id).cloned())
    }

    pub async fn delete_job(&self, id: &str) -> Result<bool> {
        let mut map = self.jobs.write().await;
        if !map.contains_key(id) {
            return Ok(false);
        }
        if let Some(db) = &self.db {
            db.delete(kinds::BACKUP_JOB, id).await?;
        }
        map.remove(id);
        Ok(true)
    }

    pub async fn verify_settings(&self) -> VerifySettings {
        self.verify_settings.read().await.clone()
    }

    pub async fn put_verify_settings(&self, s: &VerifySettings) -> Result<()> {
        let mut cur = self.verify_settings.write().await;
        if let Some(db) = &self.db {
            db.put(kinds::BACKUP_VERIFY_SETTINGS, "global", s).await?;
        }
        *cur = s.clone();
        Ok(())
    }

    pub async fn verify_state(&self) -> VerifyState {
        self.verify_state.read().await.clone()
    }

    pub async fn put_verify_state(&self, s: &VerifyState) -> Result<()> {
        let mut cur = self.verify_state.write().await;
        if let Some(db) = &self.db {
            db.put(kinds::BACKUP_VERIFY_STATE, "global", s).await?;
        }
        *cur = s.clone();
        Ok(())
    }

    /// Every alarm record, open and closed.
    pub async fn alarms(&self) -> Vec<VerifyAlarm> {
        let mut v: Vec<VerifyAlarm> = self.alarms.read().await.values().cloned().collect();
        v.sort_by(|a, b| {
            a.raised_at
                .cmp(&b.raised_at)
                .then(a.backup_id.cmp(&b.backup_id))
        });
        v
    }

    pub async fn get_alarm(&self, backup_id: &str) -> Option<VerifyAlarm> {
        self.alarms.read().await.get(backup_id).cloned()
    }

    pub async fn put_alarm(&self, a: &VerifyAlarm) -> Result<()> {
        let mut map = self.alarms.write().await;
        if let Some(db) = &self.db {
            db.put(kinds::BACKUP_VERIFY_ALARM, &a.backup_id, a).await?;
        }
        map.insert(a.backup_id.clone(), a.clone());
        Ok(())
    }

    pub async fn put_target(&self, t: &RemoteTarget) -> Result<()> {
        let mut map = self.targets.write().await;
        if let Some(db) = &self.db {
            db.put(kinds::BACKUP_TARGET, &t.id, t).await?;
        }
        map.insert(t.id.clone(), t.clone());
        Ok(())
    }

    pub async fn get_target(&self, id: &str) -> Result<Option<RemoteTarget>> {
        Ok(self.targets.read().await.get(id).cloned())
    }

    pub async fn list_targets(&self) -> Result<Vec<RemoteTarget>> {
        let mut v: Vec<RemoteTarget> = self.targets.read().await.values().cloned().collect();
        v.sort_by(|a, b| a.id.cmp(&b.id));
        Ok(v)
    }

    pub async fn delete_target(&self, id: &str) -> Result<()> {
        let mut map = self.targets.write().await;
        if let Some(db) = &self.db {
            db.delete(kinds::BACKUP_TARGET, id).await?;
        }
        map.remove(id);
        Ok(())
    }

    pub async fn put_pull(&self, p: &PullSource) -> Result<()> {
        let mut map = self.pulls.write().await;
        if let Some(db) = &self.db {
            db.put(kinds::BACKUP_PULL, &p.id, p).await?;
        }
        map.insert(p.id.clone(), p.clone());
        Ok(())
    }

    pub async fn get_pull(&self, id: &str) -> Option<PullSource> {
        self.pulls.read().await.get(id).cloned()
    }

    pub async fn list_pulls(&self) -> Vec<PullSource> {
        let mut v: Vec<PullSource> = self.pulls.read().await.values().cloned().collect();
        v.sort_by(|a, b| a.id.cmp(&b.id));
        v
    }

    pub async fn delete_pull(&self, id: &str) -> Result<()> {
        let mut map = self.pulls.write().await;
        if let Some(db) = &self.db {
            db.delete(kinds::BACKUP_PULL, id).await?;
        }
        map.remove(id);
        Ok(())
    }

    pub async fn put_remote_verify(&self, target: &str, v: &RemoteVerifyState) -> Result<()> {
        let mut map = self.remote_verify.write().await;
        if let Some(db) = &self.db {
            db.put(kinds::BACKUP_REMOTE_VERIFY, target, v).await?;
        }
        map.insert(target.to_string(), v.clone());
        Ok(())
    }

    pub async fn get_remote_verify(&self, target: &str) -> Option<RemoteVerifyState> {
        self.remote_verify.read().await.get(target).cloned()
    }

    pub async fn delete_remote_verify(&self, target: &str) -> Result<()> {
        let mut map = self.remote_verify.write().await;
        if let Some(db) = &self.db {
            db.delete(kinds::BACKUP_REMOTE_VERIFY, target).await?;
        }
        map.remove(target);
        Ok(())
    }

    pub async fn put_copy(&self, c: &CopyTask) -> Result<()> {
        let mut map = self.copies.write().await;
        if let Some(db) = &self.db {
            db.put(kinds::BACKUP_COPY, &c.id(), c).await?;
        }
        map.insert(c.id(), c.clone());
        Ok(())
    }

    pub async fn get_copy(&self, id: &str) -> Result<Option<CopyTask>> {
        Ok(self.copies.read().await.get(id).cloned())
    }

    pub async fn list_copies(&self) -> Result<Vec<CopyTask>> {
        let mut v: Vec<CopyTask> = self.copies.read().await.values().cloned().collect();
        v.sort_by(|a, b| {
            a.queued_at
                .cmp(&b.queued_at)
                .then_with(|| a.id().cmp(&b.id()))
        });
        Ok(v)
    }

    pub async fn delete_copy(&self, id: &str) -> Result<()> {
        let mut map = self.copies.write().await;
        if let Some(db) = &self.db {
            db.delete(kinds::BACKUP_COPY, id).await?;
        }
        map.remove(id);
        Ok(())
    }
}
