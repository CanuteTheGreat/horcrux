//! registry-order: 140
use crate::api::ApiClient;
use crate::output::{self, format_bytes, format_relative_time, OutputFormat};
use anyhow::Result;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tabled::Tabled;

/// Retention options shared by `backup prune` and `backup schedule`.
#[derive(clap::Args, Debug, Clone, Default)]
pub struct KeepArgs {
    /// Keep the N newest backups
    #[arg(long)]
    keep_last: Option<u32>,
    /// Keep the newest backup of the last N hours
    #[arg(long)]
    keep_hourly: Option<u32>,
    /// Keep the newest backup of the last N days
    #[arg(long)]
    keep_daily: Option<u32>,
    /// Keep the newest backup of the last N weeks
    #[arg(long)]
    keep_weekly: Option<u32>,
    /// Keep the newest backup of the last N months
    #[arg(long)]
    keep_monthly: Option<u32>,
    /// Keep the newest backup of the last N years
    #[arg(long)]
    keep_yearly: Option<u32>,
}

#[derive(clap::Subcommand)]
pub enum BackupCommands {
    /// List backups
    List {
        /// Only backups of this VM/container
        #[arg(short, long)]
        target: Option<String>,
    },
    /// Show backup details
    Show { id: String },
    /// Back up a VM or container now
    Create {
        /// VM or container ID
        target_id: String,
        /// Backup mode (snapshot, suspend, stop)
        #[arg(short, long, default_value = "snapshot")]
        mode: String,
        /// Compression type (none, lzo, gzip, zstd)
        #[arg(short, long, default_value = "zstd")]
        compression: String,
        /// Storage: "local", a storage pool id, or an absolute directory
        #[arg(short, long, default_value = "local")]
        storage: String,
        /// Notes
        #[arg(short, long)]
        notes: Option<String>,
        /// Protect the backup from pruning/deletion
        #[arg(long)]
        protected: bool,
    },
    /// Restore a backup (to the original guest, or a new id)
    Restore {
        /// Backup ID
        id: String,
        /// Target VM/container ID (default: the original)
        #[arg(short, long)]
        target: Option<String>,
        /// Name of the restored guest
        #[arg(short, long)]
        name: Option<String>,
        /// Overwrite a different existing guest
        #[arg(long)]
        force: bool,
        /// Start the guest after restoring
        #[arg(long)]
        start: bool,
    },
    /// Verify a backup archive (checksums, unpack, qemu-img check)
    Verify { id: String },
    /// Delete a backup
    Delete { id: String },
    /// Apply a retention policy to one guest's backups
    Prune {
        /// VM or container ID
        target_id: String,
        #[command(flatten)]
        keep: KeepArgs,
        /// Only this storage
        #[arg(long)]
        storage: Option<String>,
        /// Only show what would be removed
        #[arg(long)]
        dry_run: bool,
    },
    /// Create a scheduled backup job
    Schedule {
        /// Job ID
        #[arg(short, long)]
        name: String,
        /// Cron schedule ("0 2 * * *") or daily/weekly/monthly
        #[arg(short, long)]
        schedule: String,
        /// VMs/containers to back up (comma-separated)
        #[arg(short, long)]
        vms: String,
        /// Storage: "local", a storage pool id, or an absolute directory
        #[arg(long, default_value = "local")]
        storage: String,
        /// Backup mode (snapshot, suspend, stop)
        #[arg(short, long, default_value = "snapshot")]
        mode: String,
        /// Compression type (none, lzo, gzip, zstd)
        #[arg(short, long, default_value = "zstd")]
        compression: String,
        #[command(flatten)]
        keep: KeepArgs,
        /// Offsite target IDs every backup of the job is copied to (comma-separated)
        #[arg(long)]
        copy_to: Option<String>,
    },
    /// Copy a backup to an offsite target now
    Copy {
        /// Backup ID
        id: String,
        /// Target ID (see `backup target list`)
        #[arg(long)]
        to: String,
    },
    /// Offsite targets (S3-compatible storage) backups are copied to
    Target {
        #[command(subcommand)]
        command: TargetCommands,
    },
    /// Other Horcrux nodes this node PULLS backups from (second node as an offsite copy; the source holds no credentials for this node)
    Pull {
        #[command(subcommand)]
        command: PullCommands,
    },
    /// List scheduled backup jobs
    Jobs,
    /// Run a backup job now
    RunJob { id: String },
    /// Delete a backup job (its backups are kept)
    DeleteJob { id: String },
    /// Show or change the nightly check of the backups (on by default): window, byte budget, per storage
    VerifySchedule {
        /// Switch the nightly check on
        #[arg(long, conflicts_with = "disable")]
        enable: bool,
        /// Switch the nightly check off
        #[arg(long)]
        disable: bool,
        /// Window in local time, HH:MM-HH:MM (default 02:00-05:00); it only decides when a new check starts
        #[arg(long)]
        window: Option<String>,
        /// GB checked per night and storage (default 200)
        #[arg(long)]
        budget_gb: Option<u64>,
        /// Cheap check after every backup job (on by default); a failure makes the job fail
        #[arg(long, value_parser = clap::value_parser!(bool))]
        after_job_check: Option<bool>,
        /// Repeat the alarm of a bad backup every N days (0 = once, the default)
        #[arg(long)]
        repeat_alarm_days: Option<u32>,
        /// The storage the next options are for ("local", a pool id or a directory)
        #[arg(long)]
        storage: Option<String>,
        /// Check the backups of --storage (default)
        #[arg(long, requires = "storage", conflicts_with = "storage_disable")]
        storage_enable: bool,
        /// Do not check the backups of --storage
        #[arg(long, requires = "storage")]
        storage_disable: bool,
        /// GB per night for --storage
        #[arg(long, requires = "storage")]
        storage_budget_gb: Option<u64>,
        /// Forget the settings of --storage (it follows the global ones again)
        #[arg(long, requires = "storage", conflicts_with_all = ["storage_enable", "storage_disable", "storage_budget_gb"])]
        storage_reset: bool,
    },
    /// Show whether the backups are checked: last run, oldest check, failed backups, open alarms
    VerifyStatus,
}

#[derive(clap::Subcommand)]
pub enum TargetCommands {
    /// List offsite targets
    List,
    /// Add an S3-compatible target (AWS, Backblaze B2, MinIO, Wasabi ...)
    Add {
        /// Target ID (letters, digits, - and _)
        id: String,
        /// Bucket name
        #[arg(long)]
        bucket: String,
        /// Endpoint URL (empty = AWS), e.g. https://s3.eu-central-003.backblazeb2.com
        #[arg(long, default_value = "")]
        endpoint: String,
        /// Region
        #[arg(long, default_value = "us-east-1")]
        region: String,
        /// Key prefix inside the bucket
        #[arg(long, default_value = "")]
        prefix: String,
        /// Access key id
        #[arg(long)]
        access_key: String,
        /// Secret key (default: read HORCRUX_TARGET_SECRET, so it stays out of the process list)
        #[arg(long, env = "HORCRUX_TARGET_SECRET", hide_env_values = true)]
        secret_key: Option<String>,
        /// Virtual-hosted style URLs (bucket.host) instead of path style
        #[arg(long)]
        virtual_hosted: bool,
        /// Upload limit in KiB/s (0 = unlimited)
        #[arg(long, default_value_t = 0)]
        bandwidth_kib_s: u64,
        /// Retention at the target: keep the newest N backups (0 = rule off)
        #[arg(long, default_value_t = 0)]
        keep_last: u32,
        /// Retention at the target: keep backups younger than N days (0 = rule off; both 0 = keep all)
        #[arg(long, default_value_t = 0)]
        keep_days: u32,
        /// Object lock: every uploaded object is retained N days (bucket needs object lock; 0 = off)
        #[arg(long, default_value_t = 0)]
        lock_days: u32,
        /// MiB the nightly verify downloads from this target and checks (0 = cheap check only)
        #[arg(long, default_value_t = 256)]
        verify_sample_mb: u32,
        /// Encrypt everything on this node before it is uploaded. A new key is made; its
        /// recovery key is printed ONCE: keep it away from this node, without it the copies cannot be read
        #[arg(long)]
        encrypt: bool,
        /// Recovery key (HXRK-...) of an already encrypted target, to use it on a node that does
        /// not have the key (default: HORCRUX_RECOVERY_KEY)
        #[arg(long, env = "HORCRUX_RECOVERY_KEY", hide_env_values = true)]
        recovery_key: Option<String>,
    },
    /// Change a target (only the options you give); a new secret key replaces the stored one
    Update {
        id: String,
        #[arg(long)]
        bucket: Option<String>,
        #[arg(long)]
        endpoint: Option<String>,
        #[arg(long)]
        region: Option<String>,
        #[arg(long)]
        prefix: Option<String>,
        #[arg(long)]
        access_key: Option<String>,
        /// New secret key (default: HORCRUX_TARGET_SECRET; none = keep the stored one)
        #[arg(long, env = "HORCRUX_TARGET_SECRET", hide_env_values = true)]
        secret_key: Option<String>,
        /// Upload limit in KiB/s (0 = unlimited)
        #[arg(long)]
        bandwidth_kib_s: Option<u64>,
        /// Keep the newest N backups at the target (0 = rule off)
        #[arg(long)]
        keep_last: Option<u32>,
        /// Keep backups younger than N days at the target (0 = rule off)
        #[arg(long)]
        keep_days: Option<u32>,
        /// Object lock retention in days for new objects (0 = off)
        #[arg(long)]
        lock_days: Option<u32>,
        /// MiB the nightly verify downloads from this target and checks (0 = cheap check only)
        #[arg(long)]
        verify_sample_mb: Option<u32>,
    },
    /// Verify the copies at a target now: every backup there is checked, and a sample is downloaded and hashed
    Verify { id: String },
    /// Apply the target's retention now: remove old backups (and chunks nothing uses) there
    Prune { id: String },
    /// Check a target: connect, write, read back, delete a probe object
    Test { id: String },
    /// Remove a target (what is already stored there stays there)
    Delete { id: String },
    /// List the backups stored at a target
    Backups { id: String },
    /// Restore a guest straight from a target (works on a node that has never seen the backup)
    Restore {
        /// Target ID
        id: String,
        /// Backup ID at the target (see `backup target backups`)
        backup_id: String,
        /// Guest VM/container ID to restore to (default: the original)
        #[arg(short, long)]
        target: Option<String>,
        /// Name of the restored guest
        #[arg(short, long)]
        name: Option<String>,
        /// Overwrite a different existing guest
        #[arg(long)]
        force: bool,
        /// Start the guest after restoring
        #[arg(long)]
        start: bool,
    },
    /// Copies (queued, running, done, failed) of backups to targets
    Copies,
}

// This area's top-level `horcrux` commands (registered by build.rs, see commands/mod.rs).
#[derive(clap::Subcommand)]
pub enum Cmd {
    /// Manage backups
    Backup {
        #[command(subcommand)]
        command: BackupCommands,
    },
}

impl crate::commands::Area for Cmd {
    async fn run(self, ctx: &mut crate::commands::Ctx<'_>) -> anyhow::Result<()> {
        match self {
            Cmd::Backup { command } => handle_backup_command(command, ctx.api, ctx.output).await,
        }
    }
}


/// A backup as returned by `GET /api/backups`.
#[derive(Debug, Serialize, Deserialize)]
struct Backup {
    id: String,
    target_type: String,
    target_id: String,
    target_name: String,
    timestamp: i64,
    size: u64,
    mode: String,
    compression: String,
    path: String,
    #[serde(default)]
    storage: String,
    #[serde(default)]
    notes: Option<String>,
    #[serde(default)]
    protected: bool,
    #[serde(default)]
    sha256: String,
    #[serde(default)]
    job_id: Option<String>,
    #[serde(default)]
    verify_state: Option<String>,
    #[serde(default)]
    verify_error: Option<String>,
}

#[derive(Tabled, Serialize)]
struct BackupRow {
    id: String,
    guest: String,
    mode: String,
    compression: String,
    size: String,
    storage: String,
    verified: String,
    created: String,
}

impl From<Backup> for BackupRow {
    fn from(b: Backup) -> Self {
        Self {
            id: b.id,
            guest: format!("{} {}", b.target_type, b.target_id),
            mode: b.mode,
            compression: b.compression,
            size: format_bytes(b.size),
            storage: b.storage,
            verified: b.verify_state.unwrap_or_else(|| "-".into()),
            created: format_relative_time(b.timestamp),
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
struct BackupJob {
    id: String,
    schedule: String,
    targets: Vec<String>,
    #[serde(default)]
    enabled: bool,
    #[serde(default)]
    storage: String,
    #[serde(default)]
    last_status: Option<String>,
    #[serde(default)]
    last_run: Option<i64>,
    #[serde(default)]
    next_run: Option<i64>,
    #[serde(default)]
    last_error: Option<String>,
}

#[derive(Tabled, Serialize)]
struct JobRow {
    id: String,
    schedule: String,
    targets: String,
    enabled: bool,
    last_run: String,
    status: String,
}

impl From<BackupJob> for JobRow {
    fn from(j: BackupJob) -> Self {
        Self {
            id: j.id,
            schedule: j.schedule,
            targets: j.targets.join(","),
            enabled: j.enabled,
            last_run: j
                .last_run
                .map(format_relative_time)
                .unwrap_or_else(|| "never".into()),
            status: match (j.last_status, j.last_error) {
                (Some(s), Some(e)) => format!("{s}: {e}"),
                (Some(s), None) => s,
                _ => "-".into(),
            },
        }
    }
}

fn keep_json(k: &KeepArgs) -> Value {
    json!({
        "keep_last": k.keep_last,
        "keep_hourly": k.keep_hourly,
        "keep_daily": k.keep_daily,
        "keep_weekly": k.keep_weekly,
        "keep_monthly": k.keep_monthly,
        "keep_yearly": k.keep_yearly,
    })
}

pub async fn handle_backup_command(
    command: BackupCommands,
    api: &ApiClient,
    output_format: &str,
) -> Result<()> {
    let format = OutputFormat::from_str(output_format);
    match command {
        BackupCommands::List { target } => {
            let path = match target {
                Some(t) => format!("/api/backups?target_id={t}"),
                None => "/api/backups".to_string(),
            };
            let backups: Vec<Backup> = api.get(&path).await?;
            let rows: Vec<BackupRow> = backups.into_iter().map(BackupRow::from).collect();
            output::print_output(rows, format)?;
        }
        BackupCommands::Show { id } => {
            let backup: Value = api.get(&format!("/api/backups/{}", id)).await?;
            output::print_single(&backup, format)?;
        }
        BackupCommands::Create {
            target_id,
            mode,
            compression,
            storage,
            notes,
            protected,
        } => {
            let backup: Backup = api
                .post(
                    "/api/backups",
                    &json!({
                        "target_id": target_id,
                        "mode": mode,
                        "compression": compression,
                        "storage": storage,
                        "notes": notes,
                        "protected": protected,
                    }),
                )
                .await?;
            output::print_created("Backup", &backup.path, &backup.id);
        }
        BackupCommands::Restore {
            id,
            target,
            name,
            force,
            start,
        } => {
            let r: Value = api
                .post(
                    &format!("/api/backups/{}/restore", id),
                    &json!({"target_id": target, "name": name, "force": force, "start": start}),
                )
                .await?;
            output::print_success(&format!(
                "Backup '{}' restored to {} {}",
                id,
                r["target_type"].as_str().unwrap_or(""),
                r["target_id"].as_str().unwrap_or("")
            ));
        }
        BackupCommands::Verify { id } => {
            let v: Value = api
                .post(&format!("/api/backups/{}/verify", id), &json!({}))
                .await?;
            if v["ok"].as_bool() == Some(true) {
                output::print_success(&format!("Backup '{}' verified OK", id));
            } else {
                anyhow::bail!(
                    "backup '{}' FAILED verification: {}",
                    id,
                    v["error"].as_str().unwrap_or("unknown error")
                );
            }
        }
        BackupCommands::VerifySchedule {
            enable,
            disable,
            window,
            budget_gb,
            after_job_check,
            repeat_alarm_days,
            storage,
            storage_enable,
            storage_disable,
            storage_budget_gb,
            storage_reset,
        } => {
            let mut body = serde_json::Map::new();
            if enable || disable {
                body.insert("enabled".into(), json!(enable));
            }
            if let Some(w) = window {
                let (a, b) = w
                    .split_once('-')
                    .ok_or_else(|| anyhow::anyhow!("--window must look like 02:00-05:00"))?;
                body.insert("window_start".into(), json!(a.trim()));
                body.insert("window_end".into(), json!(b.trim()));
            }
            if let Some(g) = budget_gb {
                body.insert("byte_budget_gb".into(), json!(g));
            }
            if let Some(v) = after_job_check {
                body.insert("after_job_check".into(), json!(v));
            }
            if let Some(d) = repeat_alarm_days {
                body.insert("repeat_alarm_days".into(), json!(d));
            }
            if let Some(st) = storage {
                let entry = if storage_reset {
                    Value::Null
                } else {
                    // keep what is set for this storage, change what was given
                    let cur: Value = api.get("/api/backups/verify-schedule").await?;
                    let mut e = cur["storages"][&st].clone();
                    if !e.is_object() {
                        e = json!({"enabled": true});
                    }
                    if storage_enable || storage_disable {
                        e["enabled"] = json!(storage_enable);
                    }
                    if let Some(g) = storage_budget_gb {
                        e["byte_budget_gb"] = json!(g);
                    }
                    e
                };
                let mut m = serde_json::Map::new();
                m.insert(st, entry);
                body.insert("storages".into(), Value::Object(m));
            }
            let s: Value = if body.is_empty() {
                api.get("/api/backups/verify-schedule").await?
            } else {
                let r: Value = api
                    .put("/api/backups/verify-schedule", &Value::Object(body))
                    .await?;
                output::print_success("Backup verify schedule saved");
                r
            };
            output::print_single(&s, format)?;
        }
        BackupCommands::VerifyStatus => {
            let s: Value = api.get("/api/backups/verify-status").await?;
            output::print_single(&s, format)?;
        }
        BackupCommands::Delete { id } => {
            api.delete(&format!("/api/backups/{}", id)).await?;
            output::print_deleted("Backup", &id);
        }
        BackupCommands::Prune {
            target_id,
            keep,
            storage,
            dry_run,
        } => {
            let mut body = keep_json(&keep);
            body["target_id"] = json!(target_id);
            body["storage"] = json!(storage);
            body["dry_run"] = json!(dry_run);
            let d: Vec<Value> = api.post("/api/backups/prune", &body).await?;
            for x in &d {
                println!(
                    "{}  {}",
                    x["mark"].as_str().unwrap_or(""),
                    x["backup_id"].as_str().unwrap_or("")
                );
            }
            let removed = d.iter().filter(|x| x["mark"] == "remove").count();
            output::print_success(&format!(
                "{} {} of {} backup(s)",
                if dry_run { "Would remove" } else { "Removed" },
                removed,
                d.len()
            ));
        }
        BackupCommands::Schedule {
            name,
            schedule,
            vms,
            storage,
            mode,
            compression,
            keep,
            copy_to,
        } => {
            let copy_to: Vec<String> = copy_to
                .unwrap_or_default()
                .split(',')
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect();
            let targets: Vec<String> = vms
                .split(',')
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect();
            let job: BackupJob = api
                .post(
                    "/api/backup-jobs",
                    &json!({
                        "id": name, "schedule": schedule, "targets": targets,
                        "storage": storage, "mode": mode, "compression": compression,
                        "retention": keep_json(&keep),
                        "copy_to": copy_to,
                    }),
                )
                .await?;
            output::print_created("Backup job", &job.schedule, &job.id);
        }
        BackupCommands::Copy { id, to } => {
            let t: Value = api
                .post(&format!("/api/backups/{id}/copy"), &json!({"target_id": to}))
                .await?;
            output::print_started(
                "Copy",
                &format!("{} -> {} ({})", id, to, t["state"].as_str().unwrap_or("")),
            );
        }
        BackupCommands::Target { command } => handle_target_command(command, api, format).await?,
        BackupCommands::Pull { command } => handle_pull_command(command, api, format).await?,
        BackupCommands::Jobs => {
            let jobs: Vec<BackupJob> = api.get("/api/backup-jobs").await?;
            let rows: Vec<JobRow> = jobs.into_iter().map(JobRow::from).collect();
            output::print_output(rows, format)?;
        }
        BackupCommands::RunJob { id } => {
            api.post_empty(&format!("/api/backup-jobs/{}/run", id), &json!({}))
                .await?;
            output::print_started("Backup job", &id);
        }
        BackupCommands::DeleteJob { id } => {
            api.delete(&format!("/api/backup-jobs/{}", id)).await?;
            output::print_deleted("Backup job", &id);
        }
    }
    Ok(())
}

#[derive(clap::Subcommand)]
pub enum PullCommands {
    /// List the sources this node pulls from
    List,
    /// Add a source node: this node will read its backups over the node-to-node channel
    Add {
        /// Source ID (letters, digits, - and _)
        id: String,
        /// The source node's API URL, e.g. https://10.0.0.5:8006
        #[arg(long)]
        address: String,
        /// Minutes between pulls
        #[arg(long, default_value_t = 60)]
        every_minutes: u32,
        /// Keep the newest N pulled backups of this source (0 = keep all)
        #[arg(long, default_value_t = 0)]
        keep_last: u32,
    },
    /// Pull from a source now
    Run { id: String },
    /// Forget a source (backups already pulled stay)
    Delete { id: String },
}

#[derive(Tabled, Serialize)]
struct PullRow {
    id: String,
    address: String,
    every: String,
    keep: String,
    last_run: String,
    result: String,
}

async fn handle_pull_command(
    command: PullCommands,
    api: &ApiClient,
    format: OutputFormat,
) -> Result<()> {
    match command {
        PullCommands::List => {
            let v: Vec<Value> = api.get("/api/backup-pulls").await?;
            let rows: Vec<PullRow> = v
                .into_iter()
                .map(|p| PullRow {
                    id: p["id"].as_str().unwrap_or("").into(),
                    address: p["address"].as_str().unwrap_or("").into(),
                    every: format!("{} min", p["every_minutes"].as_u64().unwrap_or(0)),
                    keep: match p["keep_last"].as_u64().unwrap_or(0) {
                        0 => "all".into(),
                        n => format!("last {n}"),
                    },
                    last_run: p["last_run_at"]
                        .as_i64()
                        .and_then(|t| chrono::DateTime::from_timestamp(t, 0))
                        .map(|t| t.format("%Y-%m-%d %H:%M").to_string())
                        .unwrap_or_else(|| "never".into()),
                    result: match (p["last_ok"].as_bool(), p["last_error"].as_str()) {
                        (Some(true), _) => format!("ok, {} new", p["last_new"].as_u64().unwrap_or(0)),
                        (Some(false), Some(e)) => format!("FAILED: {e}"),
                        (Some(false), None) => "FAILED".into(),
                        _ => "-".into(),
                    },
                })
                .collect();
            output::print_output(rows, format)?;
        }
        PullCommands::Add {
            id,
            address,
            every_minutes,
            keep_last,
        } => {
            let p: Value = api
                .post(
                    "/api/backup-pulls",
                    &json!({"id": id, "name": id, "address": address,
                            "every_minutes": every_minutes, "keep_last": keep_last}),
                )
                .await?;
            output::print_created("Pull source", p["address"].as_str().unwrap_or(""), p["id"].as_str().unwrap_or(""));
        }
        PullCommands::Run { id } => {
            let r: Value = api
                .post(&format!("/api/backup-pulls/{}/run", id), &json!({}))
                .await?;
            println!(
                "pulled {} new backup(s), {} already here, {} byte(s) downloaded, {} removed by keep-last",
                r["new_backups"].as_array().map(|a| a.len()).unwrap_or(0),
                r["skipped"].as_u64().unwrap_or(0),
                r["bytes"].as_u64().unwrap_or(0),
                r["removed"].as_array().map(|a| a.len()).unwrap_or(0)
            );
            let failed = r["failed"].as_array().cloned().unwrap_or_default();
            for f in &failed {
                println!("FAILED {}", f.as_str().unwrap_or(""));
            }
            if !failed.is_empty() {
                anyhow::bail!("{} backup(s) could not be pulled from '{id}'", failed.len());
            }
        }
        PullCommands::Delete { id } => {
            api.delete(&format!("/api/backup-pulls/{}", id)).await?;
            output::print_deleted("Pull source", &id);
        }
    }
    Ok(())
}

#[derive(Debug, Serialize, Deserialize)]
struct TargetVerify {
    #[serde(default)]
    last_ok: Option<bool>,
    #[serde(default)]
    problems: Vec<Value>,
}

#[derive(Debug, Serialize, Deserialize)]
struct Target {
    id: String,
    name: String,
    #[serde(default)]
    endpoint: String,
    bucket: String,
    #[serde(default)]
    prefix: String,
    #[serde(default)]
    bandwidth_kib_s: u64,
    #[serde(default)]
    last_test_ok: Option<bool>,
    #[serde(default)]
    last_test_error: Option<String>,
    #[serde(default)]
    encrypted: bool,
    #[serde(default)]
    keep_last: u32,
    #[serde(default)]
    keep_days: u32,
    #[serde(default)]
    protection: String,
    #[serde(default)]
    verify: Option<TargetVerify>,
    #[serde(default)]
    protects_against_hacked_node: Option<bool>,
    /// only in the answer to create
    #[serde(default)]
    recovery_key: Option<String>,
}

#[derive(Tabled, Serialize)]
struct TargetRow {
    id: String,
    endpoint: String,
    bucket: String,
    prefix: String,
    limit: String,
    encrypted: String,
    retention: String,
    protected: String,
    verified: String,
    tested: String,
}

impl From<Target> for TargetRow {
    fn from(t: Target) -> Self {
        Self {
            id: t.id,
            endpoint: if t.endpoint.is_empty() { "AWS".into() } else { t.endpoint },
            bucket: t.bucket,
            prefix: t.prefix,
            limit: if t.bandwidth_kib_s == 0 { "-".into() } else { format!("{} KiB/s", t.bandwidth_kib_s) },
            encrypted: if t.encrypted { "yes".into() } else { "no".into() },
            retention: match (t.keep_last, t.keep_days) {
                (0, 0) => "keep all".into(),
                (n, 0) => format!("last {n}"),
                (0, d) => format!("{d} days"),
                (n, d) => format!("last {n} + {d} days"),
            },
            verified: match t.verify.as_ref().map(|v| (v.last_ok, v.problems.len())) {
                Some((Some(true), _)) => "ok".into(),
                Some((Some(false), n)) if n > 0 => format!("{n} problem(s)"),
                Some((Some(false), _)) => "target unreadable".into(),
                _ => "never".into(),
            },
            protected: match t.protects_against_hacked_node {
                Some(true) => "yes".into(),
                Some(false) => if t.protection == "delete-refused" { "partly".into() } else { "NO".into() },
                None => "not tested".into(),
            },
            tested: match (t.last_test_ok, t.last_test_error) {
                (Some(true), _) => "ok".into(),
                (Some(false), Some(e)) => format!("FAILED: {e}"),
                (Some(false), None) => "FAILED".into(),
                _ => "never".into(),
            },
        }
    }
}

async fn handle_target_command(
    command: TargetCommands,
    api: &ApiClient,
    format: OutputFormat,
) -> Result<()> {
    match command {
        TargetCommands::List => {
            let t: Vec<Target> = api.get("/api/backup-targets").await?;
            output::print_output(t.into_iter().map(TargetRow::from).collect::<Vec<_>>(), format)?;
        }
        TargetCommands::Add {
            id,
            bucket,
            endpoint,
            region,
            prefix,
            access_key,
            secret_key,
            virtual_hosted,
            bandwidth_kib_s,
            keep_last,
            keep_days,
            lock_days,
            verify_sample_mb,
            encrypt,
            recovery_key,
        } => {
            let secret_key = secret_key.filter(|s| !s.is_empty()).ok_or_else(|| {
                anyhow::anyhow!("no secret key: set HORCRUX_TARGET_SECRET (or pass --secret-key)")
            })?;
            let t: Target = api
                .post(
                    "/api/backup-targets",
                    &json!({
                        "id": id, "name": id, "bucket": bucket, "endpoint": endpoint,
                        "region": region, "prefix": prefix, "access_key": access_key,
                        "secret_key": secret_key, "path_style": !virtual_hosted,
                        "bandwidth_kib_s": bandwidth_kib_s,
                        "keep_last": keep_last, "keep_days": keep_days, "lock_days": lock_days,
                        "verify_sample_mb": verify_sample_mb,
                        "encrypt": encrypt,
                        "recovery_key": recovery_key.filter(|k| !k.trim().is_empty()),
                    }),
                )
                .await?;
            output::print_created("Backup target", &t.bucket, &t.id);
            if let Some(rk) = &t.recovery_key {
                println!();
                println!("RECOVERY KEY (shown only this once; it is not stored in readable form):");
                println!();
                println!("    {rk}");
                println!();
                println!("Write it down and keep it away from this node. Without it nobody can read the");
                println!("encrypted copies: not you, not the storage provider. With it, a new node can");
                println!("restore: horcrux backup target add {} ... --recovery-key <key>", t.id);
            }
        }
        TargetCommands::Update {
            id,
            bucket,
            endpoint,
            region,
            prefix,
            access_key,
            secret_key,
            bandwidth_kib_s,
            keep_last,
            keep_days,
            lock_days,
            verify_sample_mb,
        } => {
            let all: Vec<Value> = api.get("/api/backup-targets").await?;
            let cur = all
                .into_iter()
                .find(|t| t["id"] == id.as_str())
                .ok_or_else(|| anyhow::anyhow!("no backup target '{id}'"))?;
            let pick = |new: Option<String>, key: &str| {
                json!(new.unwrap_or_else(|| cur[key].as_str().unwrap_or("").to_string()))
            };
            let body = json!({
                "name": cur["name"], "bucket": pick(bucket, "bucket"),
                "endpoint": pick(endpoint, "endpoint"), "region": pick(region, "region"),
                "prefix": pick(prefix, "prefix"), "access_key": pick(access_key, "access_key"),
                "secret_key": secret_key.unwrap_or_default(), "path_style": cur["path_style"],
                "bandwidth_kib_s": bandwidth_kib_s.unwrap_or(cur["bandwidth_kib_s"].as_u64().unwrap_or(0)),
                "keep_last": keep_last.map(u64::from).unwrap_or(cur["keep_last"].as_u64().unwrap_or(0)),
                "keep_days": keep_days.map(u64::from).unwrap_or(cur["keep_days"].as_u64().unwrap_or(0)),
                "lock_days": lock_days.map(u64::from).unwrap_or(cur["lock_days"].as_u64().unwrap_or(0)),
                "verify_sample_mb": verify_sample_mb.map(u64::from).unwrap_or(cur["verify_sample_mb"].as_u64().unwrap_or(256)),
            });
            let t: Target = api
                .put(&format!("/api/backup-targets/{}", id), &body)
                .await?;
            output::print_success(&format!("Target '{}' updated; run `backup target test {}`", t.id, t.id));
        }
        TargetCommands::Test { id } => {
            let r: Value = api
                .post(&format!("/api/backup-targets/{}/test", id), &json!({}))
                .await?;
            for s in r["steps"].as_array().cloned().unwrap_or_default() {
                println!(
                    "{:<10} {:<4} {:>6} ms  {}",
                    s["name"].as_str().unwrap_or(""),
                    if s["ok"] == true { "ok" } else { "FAIL" },
                    s["ms"].as_u64().unwrap_or(0),
                    s["detail"].as_str().unwrap_or("")
                );
            }
            if r["ok"] == true {
                output::print_success(&format!("Target '{id}' works"));
            } else {
                anyhow::bail!("target '{id}' FAILED the test");
            }
        }
        TargetCommands::Verify { id } => {
            let r: Value = api
                .post(&format!("/api/backup-targets/{}/verify", id), &json!({}))
                .await?;
            println!(
                "{} backup(s) checked, {} object(s) / {} byte(s) downloaded and hashed",
                r["backups_checked"].as_u64().unwrap_or(0),
                r["sampled_objects"].as_u64().unwrap_or(0),
                r["sampled_bytes"].as_u64().unwrap_or(0)
            );
            if let Some(e) = r["last_error"].as_str() {
                anyhow::bail!("target '{id}' could not be read: {e}");
            }
            let problems = r["problems"].as_array().cloned().unwrap_or_default();
            for p in &problems {
                println!("PROBLEM {}: {}", p["backup_id"].as_str().unwrap_or("-"), p["reason"].as_str().unwrap_or(""));
            }
            if !problems.is_empty() {
                anyhow::bail!("{} problem(s) found with the copies at '{id}'", problems.len());
            }
            output::print_success(&format!("The copies at '{id}' are good"));
        }
        TargetCommands::Prune { id } => {
            let r: Value = api
                .post(&format!("/api/backup-targets/{}/prune", id), &json!({}))
                .await?;
            let n = r["removed_backups"].as_array().map(|a| a.len()).unwrap_or(0);
            println!(
                "removed {} backup(s), {} chunk(s); kept {} backup(s); {} delete(s) refused by the target",
                n,
                r["removed_chunks"].as_u64().unwrap_or(0),
                r["kept_backups"].as_u64().unwrap_or(0),
                r["refused"].as_u64().unwrap_or(0)
            );
            if let Some(note) = r["note"].as_str().filter(|n| !n.is_empty()) {
                println!("{note}");
            }
        }
        TargetCommands::Delete { id } => {
            api.delete(&format!("/api/backup-targets/{}", id)).await?;
            output::print_deleted("Backup target", &id);
        }
        TargetCommands::Backups { id } => {
            let v: Vec<Value> = api.get(&format!("/api/backup-targets/{}/backups", id)).await?;
            for b in v {
                println!(
                    "{}  {} {}  {}  {}",
                    b["id"].as_str().unwrap_or(""),
                    b["target_type"].as_str().unwrap_or(""),
                    b["target_id"].as_str().unwrap_or(""),
                    format_bytes(b["size"].as_u64().unwrap_or(0)),
                    format_relative_time(b["timestamp"].as_i64().unwrap_or(0)),
                );
            }
        }
        TargetCommands::Restore { id, backup_id, target, name, force, start } => {
            let r: Value = api
                .post(
                    &format!("/api/backup-targets/{}/restore", id),
                    &json!({"backup_id": backup_id, "target_id": target, "name": name, "force": force, "start": start}),
                )
                .await?;
            output::print_success(&format!(
                "Backup '{}' from target '{}' restored to {} {}",
                backup_id,
                id,
                r["target_type"].as_str().unwrap_or(""),
                r["target_id"].as_str().unwrap_or("")
            ));
        }
        TargetCommands::Copies => {
            let v: Vec<Value> = api.get("/api/backup-copies").await?;
            for c in v {
                println!(
                    "{} -> {}  {}  {}/{}  {}",
                    c["backup_id"].as_str().unwrap_or(""),
                    c["target_id"].as_str().unwrap_or(""),
                    c["state"].as_str().unwrap_or(""),
                    format_bytes(c["bytes_done"].as_u64().unwrap_or(0)),
                    format_bytes(c["size"].as_u64().unwrap_or(0)),
                    c["error"].as_str().unwrap_or("")
                );
            }
        }
    }
    Ok(())
}
