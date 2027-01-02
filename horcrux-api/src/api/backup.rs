//! Backup/restore HTTP API (lane D).
//!
//! `routes(&state)` connects the backup manager to the VM, container and
//! storage managers, starts the backup job scheduler and returns the
//! `/api/backups*`, `/api/backup-jobs*` and `/api/backup-storages` routes.
use crate::alerts::{Alert, AlertSeverity, AlertStatus};
use crate::backup::remote::{
    CopyTask, RemoteBackup, RetentionReport, TargetCreated, TargetInput, TargetView, TestResult,
};
use crate::backup::pull::{PullInput, PullReport, PullSource};
use crate::backup::retention::PruneDecision;
use crate::backup::{
    Backup, BackupConfig, BackupJob, BackupRuntime, BackupUpdate, JobHook, JobRunReport,
    PruneRequest, RestoreRequest, RestoreResult, RetentionPolicy, VerifyResult,
};
use crate::error::ApiError;
use crate::AppState;
use crate::middleware::auth::{AuthUser, CLUSTER_BACKUP_ROLE};
use axum::{
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    Extension,
    routing::{get, post, put},
    Json, Router,
};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::Arc;

type St = State<Arc<AppState>>;

/// Wire the backup manager to the runtime managers, start the scheduler
/// and build the routes.
pub fn routes(state: &Arc<AppState>) -> Router<Arc<AppState>> {
    let hook_state = state.clone();
    let hook: JobHook = Arc::new(move |job: BackupJob, report: JobRunReport| {
        let st = hook_state.clone();
        Box::pin(async move { job_finished(st, job, report).await })
    });
    horcrux_vm::vm::live_copy::set_speed_limit(
        state
            .config
            .backup
            .live_copy_limit_mib_s
            .saturating_mul(1024 * 1024),
    );
    let lxc_path: PathBuf = state.config.backup.lxc_path.clone();
    let attached = state.backup_manager.attach_runtime(BackupRuntime {
        vm_manager: state.vm_manager.clone(),
        container_manager: state.container_manager.clone(),
        storage_manager: Some(state.storage_manager.clone()),
        vm_storage: state.config.paths.vm_storage.clone(),
        lxc_path,
        on_job_finished: Some(hook),
    });
    if attached.is_ok() {
        // Pull mode: this node's read-only token for pulling from other nodes.
        let local_name = std::fs::read_to_string("/etc/hostname")
            .map(|s| s.trim().to_string())
            .unwrap_or_default();
        state
            .backup_manager
            .set_peer_token_fn(Arc::new(move || {
                crate::middleware::auth::generate_cluster_backup_token(&local_name)
                    .map_err(horcrux_common::Error::System)
            }));
        // The alarm of a bad backup goes through the alert path that job failures use.
        let alarm_state = state.clone();
        state
            .backup_manager
            .set_verify_hook(Arc::new(move |e: crate::backup::VerifyEvent| {
                let st = alarm_state.clone();
                Box::pin(async move { verify_event(st, e).await })
            }));
        let tick = state.config.backup.scheduler_tick_secs.max(1);
        // Clean up after a backup interrupted by an API crash/kill before
        // the scheduler can start new ones.
        let bm = state.backup_manager.clone();
        tokio::spawn(async move {
            bm.sweep_interrupted().await;
            bm.clone()
                .start_verify_scheduler(std::time::Duration::from_secs(tick.max(30)));
            bm.start_scheduler(std::time::Duration::from_secs(tick));
        });
    }

    Router::new()
        .route("/api/backups", get(list_backups).post(create_backup))
        .route("/api/backups/tasks", get(list_backup_tasks))
        .route("/api/backups/tasks/:id", get(get_backup_task))
        .route("/api/backups/prune", post(prune_backups))
        .route("/api/backups/verify-status", get(verify_status))
        .route(
            "/api/backups/verify-schedule",
            get(get_verify_schedule).put(put_verify_schedule),
        )
        .route(
            "/api/backups/:id",
            get(get_backup).put(update_backup).delete(delete_backup),
        )
        .route("/api/backups/:id/restore", post(restore_backup))
        .route("/api/backups/:id/verify", post(verify_backup))
        .route("/api/backups/retention/:target_id", post(apply_retention))
        .route("/api/backup-storages", get(list_backup_storages))
        .route("/api/backup-jobs", get(list_jobs).post(create_job))
        .route(
            "/api/backup-jobs/:id",
            get(get_job).put(update_job).delete(delete_job),
        )
        .route("/api/backup-jobs/:id/run", post(run_job))
        .route("/api/backup-targets", get(list_targets).post(add_target))
        .route(
            "/api/backup-targets/:id",
            put(update_target).delete(delete_target),
        )
        .route("/api/backup-targets/:id/test", post(test_target))
        .route("/api/backup-targets/:id/prune", post(prune_target))
        .route("/api/backup-pulls", get(list_pulls).post(add_pull))
        .route("/api/backup-pulls/:id", axum::routing::delete(delete_pull))
        .route("/api/backup-pulls/:id/run", post(run_pull))
        .route("/api/backup-peer/backups", get(peer_list))
        .route("/api/backup-peer/backups/:id/file", get(peer_file))
        .route("/api/backup-peer/backups/:id/chunks/:hash", get(peer_chunk))
        .route("/api/backup-targets/:id/verify", post(verify_target))
        .route("/api/backup-targets/:id/backups", get(list_target_backups))
        .route("/api/backup-targets/:id/restore", post(restore_from_target))
        .route("/api/backup-copies", get(list_copies))
        .route("/api/backups/:id/copy", post(copy_backup))
}

// ---- offsite targets ----

async fn list_targets(State(state): St) -> Result<Json<Vec<TargetView>>, ApiError> {
    Ok(Json(state.backup_manager.list_targets().await?))
}

async fn get_target(
    State(state): St,
    Path(id): Path<String>,
) -> Result<Json<TargetView>, ApiError> {
    Ok(Json((&state.backup_manager.get_target(&id).await?).into()))
}

async fn add_target(
    State(state): St,
    Json(inp): Json<TargetInput>,
) -> Result<(StatusCode, Json<TargetCreated>), ApiError> {
    Ok((
        StatusCode::CREATED,
        Json(state.backup_manager.add_target(inp).await?),
    ))
}

async fn update_target(
    State(state): St,
    Path(id): Path<String>,
    Json(inp): Json<TargetInput>,
) -> Result<Json<TargetView>, ApiError> {
    Ok(Json(state.backup_manager.update_target(&id, inp).await?))
}

async fn delete_target(State(state): St, Path(id): Path<String>) -> Result<StatusCode, ApiError> {
    state.backup_manager.delete_target(&id).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// The "Test" button and `horcrux backup target test`: 200 with the steps
/// whether or not the target works (`ok`), so the page can show why.
async fn test_target(
    State(state): St,
    Path(id): Path<String>,
) -> Result<Json<TestResult>, ApiError> {
    Ok(Json(state.backup_manager.test_target(&id).await?))
}

/// Verify the copies at a target now: cheap check of every backup and a sampled download with hash.
async fn verify_target(
    State(state): St,
    Path(id): Path<String>,
) -> Result<Json<crate::backup::remote_verify::RemoteVerifyState>, ApiError> {
    Ok(Json(state.backup_manager.verify_target(&id).await?))
}

// ---- pull mode: this node keeps copies of other nodes' backups -------------------------------

async fn list_pulls(State(state): St) -> Json<Vec<PullSource>> {
    Json(state.backup_manager.list_pull_sources().await)
}

async fn add_pull(
    State(state): St,
    Json(inp): Json<PullInput>,
) -> Result<(StatusCode, Json<PullSource>), ApiError> {
    Ok((
        StatusCode::CREATED,
        Json(state.backup_manager.add_pull_source(inp).await?),
    ))
}

async fn delete_pull(State(state): St, Path(id): Path<String>) -> Result<StatusCode, ApiError> {
    state.backup_manager.delete_pull_source(&id).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Pull from a source now.
async fn run_pull(
    State(state): St,
    Path(id): Path<String>,
) -> Result<Json<PullReport>, ApiError> {
    Ok(Json(state.backup_manager.pull_now(&id).await?))
}

// ---- pull mode, source side: read-only, only for the `cluster-backup-pull` service token ------

fn require_puller(user: &Option<Extension<AuthUser>>) -> Result<(), ApiError> {
    match user {
        Some(Extension(u)) if u.role == CLUSTER_BACKUP_ROLE => Ok(()),
        _ => Err(ApiError::Forbidden(
            "the backup peer API is only for another cluster node pulling backups".into(),
        )),
    }
}

async fn peer_list(
    State(state): St,
    user: Option<Extension<AuthUser>>,
) -> Result<Json<Vec<crate::backup::pull::PeerBackup>>, ApiError> {
    require_puller(&user)?;
    Ok(Json(state.backup_manager.peer_list().await?))
}

/// A window of a backup's archive: `Range: bytes=a-b` (at most 64 MiB), or the whole file.
async fn peer_file(
    State(state): St,
    user: Option<Extension<AuthUser>>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Result<(StatusCode, Vec<u8>), ApiError> {
    require_puller(&user)?;
    let (_, len) = state.backup_manager.peer_file(&id).await?;
    let (a, b) = match headers
        .get("range")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("bytes="))
        .and_then(|v| v.split_once('-'))
        .and_then(|(a, b)| Some((a.parse::<u64>().ok()?, b.parse::<u64>().ok()?)))
    {
        Some(r) => r,
        None => (0, len.saturating_sub(1)),
    };
    Ok((
        StatusCode::OK,
        state.backup_manager.peer_file_range(&id, a, b).await?,
    ))
}

async fn peer_chunk(
    State(state): St,
    user: Option<Extension<AuthUser>>,
    Path((id, hash)): Path<(String, String)>,
) -> Result<Vec<u8>, ApiError> {
    require_puller(&user)?;
    let p = state.backup_manager.peer_chunk(&id, &hash).await?;
    tokio::fs::read(&p)
        .await
        .map_err(|e| ApiError::Internal(e.to_string()))
}

/// Apply the target's retention now.
async fn prune_target(
    State(state): St,
    Path(id): Path<String>,
) -> Result<Json<RetentionReport>, ApiError> {
    Ok(Json(state.backup_manager.prune_target(&id).await?))
}

async fn list_target_backups(
    State(state): St,
    Path(id): Path<String>,
) -> Result<Json<Vec<RemoteBackup>>, ApiError> {
    Ok(Json(state.backup_manager.list_remote_backups(&id).await?))
}

#[derive(Deserialize)]
struct RestoreFromTarget {
    backup_id: String,
    #[serde(flatten)]
    req: RestoreRequest,
}

async fn restore_from_target(
    State(state): St,
    Path(id): Path<String>,
    Json(body): Json<RestoreFromTarget>,
) -> Result<Json<RestoreResult>, ApiError> {
    Ok(Json(
        state
            .backup_manager
            .restore_from_target(&id, &body.backup_id, body.req, false)
            .await?,
    ))
}

#[derive(Deserialize, Default)]
struct CopyQuery {
    backup_id: Option<String>,
}

async fn list_copies(
    State(state): St,
    Query(q): Query<CopyQuery>,
) -> Result<Json<Vec<CopyTask>>, ApiError> {
    Ok(Json(
        state
            .backup_manager
            .list_copies(q.backup_id.as_deref())
            .await?,
    ))
}

#[derive(Deserialize)]
struct CopyBody {
    target_id: String,
}

/// Queue the copy and start it in the background (202); poll
/// `/api/backup-copies?backup_id=`.
async fn copy_backup(
    State(state): St,
    Path(id): Path<String>,
    Json(body): Json<CopyBody>,
) -> Result<(StatusCode, Json<CopyTask>), ApiError> {
    let task = state
        .backup_manager
        .enqueue_copy(&id, &body.target_id)
        .await?;
    let mgr = state.backup_manager.clone();
    tokio::spawn(async move {
        mgr.run_pending_copies().await;
    });
    Ok((StatusCode::ACCEPTED, Json(task)))
}

/// Send the job result to the configured notification channels (per the
/// job's `notify` setting) and to WebSocket clients.
async fn job_finished(state: Arc<AppState>, job: BackupJob, report: JobRunReport) {
    for r in &report.results {
        if let Some(bid) = &r.backup_id {
            if let Ok(b) = state.backup_manager.get_backup(bid).await {
                state.ws_state.broadcast_backup_completed(
                    b.target_id.clone(),
                    b.id.clone(),
                    b.size,
                    (report.finished_at - report.started_at).max(0) as u64,
                );
            }
        }
    }
    if !report.ok {
        let failed: Vec<serde_json::Value> = report
            .results
            .iter()
            .filter(|r| r.error.is_some())
            .map(|r| serde_json::json!({"target": r.target_id, "error": r.error}))
            .collect();
        let _ = state
            .webhook_manager
            .trigger_event(
                crate::webhooks::WebhookEventType::BackupFailed,
                serde_json::json!({"job_id": job.id, "failed": failed}),
            )
            .await;
    }
    let send = match job.notify.as_deref() {
        Some("always") => true,
        Some("failure") => !report.ok,
        _ => false,
    };
    if !send {
        return;
    }
    let failed: Vec<String> = report
        .results
        .iter()
        .filter_map(|r| r.error.as_ref().map(|e| format!("{}: {e}", r.target_id)))
        .collect();
    let message = if report.ok {
        format!(
            "Backup job {} finished OK: {} guest(s) backed up",
            job.id,
            report.results.len()
        )
    } else {
        format!(
            "Backup job {} FAILED for {} of {} guest(s): {}",
            job.id,
            failed.len(),
            report.results.len(),
            failed.join("; ")
        )
    };
    let alert = Alert {
        id: uuid::Uuid::new_v4().to_string(),
        rule_id: format!("backup-job-{}", job.id),
        rule_name: format!("Backup job {}", job.id),
        severity: if report.ok {
            AlertSeverity::Info
        } else {
            AlertSeverity::Critical
        },
        status: if report.ok {
            AlertStatus::Resolved
        } else {
            AlertStatus::Firing
        },
        message,
        target: if job.all_guests {
            "all guests".to_string()
        } else {
            job.targets.join(",")
        },
        metric_value: failed.len() as f64,
        threshold: 0.0,
        fired_at: report.finished_at,
        resolved_at: None,
        acknowledged_at: None,
        acknowledged_by: None,
    };
    // Legacy alert channels and the Monitoring > Notifications channels.
    state.alert_manager.send_notifications(&alert).await;
}

/// A bad backup (or its closing message) as an alert: same path as a failed job, critical while firing.
async fn verify_event(state: Arc<AppState>, e: crate::backup::VerifyEvent) {
    let bad = e.kind == crate::backup::VerifyEventKind::Bad;
    let alert = Alert {
        id: uuid::Uuid::new_v4().to_string(),
        rule_id: format!("backup-verify-{}", e.backup_id),
        rule_name: "Backup cannot be restored".to_string(),
        severity: if bad {
            AlertSeverity::Critical
        } else {
            AlertSeverity::Info
        },
        status: if bad {
            AlertStatus::Firing
        } else {
            AlertStatus::Resolved
        },
        message: e.message,
        target: e.target_id,
        metric_value: if bad { 1.0 } else { 0.0 },
        threshold: 0.0,
        fired_at: chrono::Utc::now().timestamp(),
        resolved_at: (!bad).then(|| chrono::Utc::now().timestamp()),
        acknowledged_at: None,
        acknowledged_by: None,
    };
    state.alert_manager.send_notifications(&alert).await;
}

/// `GET /api/backups/verify-status`: last run, oldest verified_at, failed count, open alarms.
async fn verify_status(State(state): St) -> Json<crate::backup::VerifyStatus> {
    Json(state.backup_manager.verify_status().await)
}

/// `GET /api/backups/verify-schedule`
async fn get_verify_schedule(State(state): St) -> Json<crate::backup::VerifySettings> {
    Json(state.backup_manager.verify_settings().await)
}

/// `PUT /api/backups/verify-schedule`: only the fields that are sent change.
async fn put_verify_schedule(
    State(state): St,
    Json(u): Json<crate::backup::VerifySettingsUpdate>,
) -> Result<Json<crate::backup::VerifySettings>, ApiError> {
    Ok(Json(state.backup_manager.update_verify_settings(u).await?))
}

#[derive(Deserialize)]
struct ListQuery {
    target_id: Option<String>,
}

async fn list_backups(
    State(state): St,
    Query(q): Query<ListQuery>,
) -> Result<Json<Vec<Backup>>, ApiError> {
    Ok(Json(state.backup_manager.list_backups(q.target_id).await?))
}

async fn get_backup(State(state): St, Path(id): Path<String>) -> Result<Json<Backup>, ApiError> {
    Ok(Json(state.backup_manager.get_backup(&id).await?))
}

/// State of a backup started through `POST /api/backups`.
#[derive(Clone, Serialize)]
struct BackupTask {
    id: String,
    target_id: String,
    /// "running", "ok" or "failed"
    status: String,
    started_at: chrono::DateTime<chrono::Utc>,
    finished_at: Option<chrono::DateTime<chrono::Utc>>,
    backup: Option<Backup>,
    error: Option<String>,
}

fn tasks() -> &'static std::sync::Mutex<std::collections::HashMap<String, BackupTask>> {
    static T: std::sync::OnceLock<std::sync::Mutex<std::collections::HashMap<String, BackupTask>>> =
        std::sync::OnceLock::new();
    T.get_or_init(Default::default)
}

/// Finished tasks kept for polling (newest first); older ones are dropped.
const KEEP_FINISHED_TASKS: usize = 200;

fn task_update(id: &str, f: impl FnOnce(&mut BackupTask)) {
    let mut g = tasks().lock().unwrap_or_else(|e| e.into_inner());
    if let Some(t) = g.get_mut(id) {
        f(t);
    }
    if g.len() > KEEP_FINISHED_TASKS {
        let mut done: Vec<_> = g
            .values()
            .filter(|t| t.finished_at.is_some())
            .map(|t| (t.finished_at, t.id.clone()))
            .collect();
        done.sort();
        let excess = g.len() - KEEP_FINISHED_TASKS;
        for (_, k) in done.into_iter().take(excess) {
            g.remove(&k);
        }
    }
}

#[derive(Deserialize, Default)]
struct CreateQuery {
    /// Answer 202 with a task id at once instead of waiting for the archive.
    #[serde(default, rename = "async")]
    is_async: bool,
}

/// Start the backup as its own task: it runs to completion (and cleans up
/// after itself) even when the caller's connection is dropped.
fn spawn_backup(
    state: &Arc<AppState>,
    payload: BackupConfig,
) -> (
    String,
    tokio::task::JoinHandle<Result<Backup, horcrux_common::Error>>,
) {
    let task_id = uuid::Uuid::new_v4().to_string();
    tasks().lock().unwrap_or_else(|e| e.into_inner()).insert(
        task_id.clone(),
        BackupTask {
            id: task_id.clone(),
            target_id: payload.target_id.clone(),
            status: "running".into(),
            started_at: chrono::Utc::now(),
            finished_at: None,
            backup: None,
            error: None,
        },
    );
    let st = state.clone();
    let tid = task_id.clone();
    let handle = tokio::spawn(async move {
        let started = std::time::Instant::now();
        let result = st.backup_manager.create_backup(payload).await;
        match &result {
            Ok(backup) => {
                st.ws_state.broadcast_backup_completed(
                    backup.target_id.clone(),
                    backup.id.clone(),
                    backup.size,
                    started.elapsed().as_secs(),
                );
                let backup = backup.clone();
                task_update(&tid, |t| {
                    t.status = "ok".into();
                    t.finished_at = Some(chrono::Utc::now());
                    t.backup = Some(backup);
                });
            }
            Err(e) => {
                tracing::error!("backup task {tid}: {e}");
                task_update(&tid, |t| {
                    t.status = "failed".into();
                    t.finished_at = Some(chrono::Utc::now());
                    t.error = Some(e.to_string());
                });
            }
        }
        result
    });
    (task_id, handle)
}

async fn create_backup(
    State(state): St,
    Query(q): Query<CreateQuery>,
    Json(payload): Json<BackupConfig>,
) -> Result<axum::response::Response, ApiError> {
    use axum::response::IntoResponse;
    let (task_id, handle) = spawn_backup(&state, payload);
    if q.is_async {
        let t = tasks().lock().unwrap_or_else(|e| e.into_inner())[&task_id].clone();
        return Ok((StatusCode::ACCEPTED, Json(t)).into_response());
    }
    // Waiting is safe to abandon: the task above keeps going if this
    // request's future is dropped.
    let backup = handle
        .await
        .map_err(|e| horcrux_common::Error::System(format!("backup task failed: {e}")))??;
    Ok((StatusCode::CREATED, Json(backup)).into_response())
}

async fn list_backup_tasks() -> Json<Vec<BackupTask>> {
    let mut v: Vec<BackupTask> = tasks()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .values()
        .cloned()
        .collect();
    v.sort_by_key(|a| std::cmp::Reverse(a.started_at));
    Json(v)
}

async fn get_backup_task(Path(id): Path<String>) -> Result<Json<BackupTask>, ApiError> {
    tasks()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&id)
        .cloned()
        .map(Json)
        .ok_or_else(|| ApiError::NotFound(format!("backup task {id} not found")))
}

async fn update_backup(
    State(state): St,
    Path(id): Path<String>,
    Json(update): Json<BackupUpdate>,
) -> Result<Json<Backup>, ApiError> {
    Ok(Json(state.backup_manager.update_backup(&id, update).await?))
}

async fn delete_backup(State(state): St, Path(id): Path<String>) -> Result<StatusCode, ApiError> {
    state.backup_manager.delete_backup(&id).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn restore_backup(
    State(state): St,
    Path(id): Path<String>,
    body: Option<Json<RestoreRequest>>,
) -> Result<Json<RestoreResult>, ApiError> {
    let req = body.map(|Json(r)| r).unwrap_or_default();
    Ok(Json(state.backup_manager.restore_backup(&id, req).await?))
}

async fn verify_backup(
    State(state): St,
    Path(id): Path<String>,
) -> Result<Json<VerifyResult>, ApiError> {
    Ok(Json(state.backup_manager.verify_backup(&id).await?))
}

async fn prune_backups(
    State(state): St,
    Json(req): Json<PruneRequest>,
) -> Result<Json<Vec<PruneDecision>>, ApiError> {
    Ok(Json(state.backup_manager.prune(&req).await?))
}

async fn apply_retention(
    State(state): St,
    Path(target_id): Path<String>,
    Json(policy): Json<RetentionPolicy>,
) -> Result<Json<Vec<PruneDecision>>, ApiError> {
    Ok(Json(
        state
            .backup_manager
            .apply_retention(&target_id, &policy)
            .await?,
    ))
}

/// A place backups can be written to.
#[derive(Serialize)]
struct BackupStorage {
    /// Value to pass as `storage`.
    id: String,
    /// Human name of the storage (the pool's name; the id is a UUID for pools).
    name: String,
    /// Directory archives are written to.
    path: String,
    /// "default" or the pool's storage type.
    kind: String,
    available_gb: Option<u64>,
    total_gb: Option<u64>,
}

async fn list_backup_storages(State(state): St) -> Json<Vec<BackupStorage>> {
    let mut out = Vec::new();
    let local = state.backup_manager.default_storage().to_path_buf();
    let cap = crate::storage::fs_capacity_gb(&local.to_string_lossy()).or_else(|| {
        local
            .parent()
            .and_then(|p| crate::storage::fs_capacity_gb(&p.to_string_lossy()))
    });
    out.push(BackupStorage {
        id: "local".into(),
        name: "local".into(),
        path: local.to_string_lossy().into(),
        kind: "default".into(),
        total_gb: cap.map(|c| c.0),
        available_gb: cap.map(|c| c.1),
    });
    for pool in state.storage_manager.list_pools().await {
        if let Ok((id, dir)) = state.backup_manager.resolve_storage(&pool.id).await {
            out.push(BackupStorage {
                name: if pool.name.is_empty() {
                    id.clone()
                } else {
                    pool.name.clone()
                },
                id,
                path: dir.to_string_lossy().into(),
                kind: format!("{:?}", pool.storage_type).to_lowercase(),
                total_gb: Some(pool.total),
                available_gb: Some(pool.available),
            });
        }
    }
    // A storage pool with the id "local" (the one created on first start)
    // takes that id over: resolve_storage("local") picks the pool, so the
    // default directory would be a second, unreachable "local" entry.
    if out.iter().skip(1).any(|s| s.id == "local") {
        out.remove(0);
    }
    Json(out)
}

async fn list_jobs(State(state): St) -> Result<Json<Vec<BackupJob>>, ApiError> {
    Ok(Json(state.backup_manager.list_jobs().await?))
}

async fn get_job(State(state): St, Path(id): Path<String>) -> Result<Json<BackupJob>, ApiError> {
    Ok(Json(state.backup_manager.get_job(&id).await?))
}

async fn create_job(
    State(state): St,
    Json(job): Json<BackupJob>,
) -> Result<(StatusCode, Json<BackupJob>), ApiError> {
    Ok((
        StatusCode::CREATED,
        Json(state.backup_manager.create_job(job).await?),
    ))
}

async fn update_job(
    State(state): St,
    Path(id): Path<String>,
    Json(job): Json<BackupJob>,
) -> Result<Json<BackupJob>, ApiError> {
    Ok(Json(state.backup_manager.update_job(&id, job).await?))
}

async fn delete_job(State(state): St, Path(id): Path<String>) -> Result<StatusCode, ApiError> {
    state.backup_manager.delete_job(&id).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Serialize)]
struct RunStarted {
    job_id: String,
    started: bool,
}

/// Start a job in the background (202); its outcome lands on the job
/// (`last_run`/`last_status`/`last_error`) and in the backup list.
async fn run_job(
    State(state): St,
    Path(id): Path<String>,
) -> Result<(StatusCode, Json<RunStarted>), ApiError> {
    let job = state.backup_manager.get_job(&id).await?;
    let mgr = state.backup_manager.clone();
    let job_id = job.id.clone();
    tokio::spawn(async move {
        if let Err(e) = mgr.run_job(&job_id).await {
            tracing::error!("backup job {job_id}: {e}");
        }
    });
    Ok((
        StatusCode::ACCEPTED,
        Json(RunStarted {
            job_id: job.id,
            started: true,
        }),
    ))
}
