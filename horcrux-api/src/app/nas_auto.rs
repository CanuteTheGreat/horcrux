//! NAS snapshot policies and replication tasks (USE=nas): the HTTP handlers,
//! the runs, and the loop that starts them on their cron schedule.
//!
//! The ZFS work is `horcrux_nas::nas::auto`; this file keeps the rows (what to
//! do, and the last result the page shows) and decides when a run is due.

use super::*;
use crate::nas::auto::{
    self, cron_due, cron_next, valid_dataset_name, valid_dataset_pattern, valid_prefix, Node,
    PolicySpec, ReplSpec, Retention,
};
use axum::extract::{Path, State};
use axum::Json;
use std::collections::HashSet;
use std::sync::{LazyLock, Mutex};

/// Ids with a run in progress (policies and tasks have uuids, so one set serves both).
static RUNNING: LazyLock<Mutex<HashSet<String>>> = LazyLock::new(|| Mutex::new(HashSet::new()));

struct RunGuard(String);

impl RunGuard {
    fn take(id: &str) -> Option<RunGuard> {
        let mut r = RUNNING.lock().unwrap_or_else(|e| e.into_inner());
        r.insert(id.to_string()).then(|| RunGuard(id.to_string()))
    }
}

impl Drop for RunGuard {
    fn drop(&mut self) {
        RUNNING
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.0);
    }
}

fn is_running(id: &str) -> bool {
    RUNNING
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .contains(id)
}

fn db_err(what: &str, e: sqlx::Error) -> ApiError {
    ApiError::Internal(format!("{}: {}", what, e))
}

fn now() -> i64 {
    chrono::Utc::now().timestamp()
}

fn opt_u32(v: &serde_json::Value, key: &str) -> Result<Option<Option<u32>>, ApiError> {
    match v.get(key) {
        None => Ok(None),
        Some(serde_json::Value::Null) => Ok(Some(None)),
        Some(x) => match x.as_u64() {
            Some(n) if n <= 1_000_000 => Ok(Some(Some(n as u32))),
            _ => Err(ApiError::BadRequest(format!(
                "'{}' must be a whole number between 0 and 1000000",
                key
            ))),
        },
    }
}

fn check_schedule(expr: &str) -> Result<(), ApiError> {
    crate::nas::scheduler::CronSchedule::parse(expr)
        .map(|_| ())
        .map_err(|e| ApiError::BadRequest(e.to_string()))
}

// ---------------------------------------------------------------------------
// Snapshot policies
// ---------------------------------------------------------------------------

#[derive(sqlx::FromRow, Clone)]
struct PolicyRow {
    id: String,
    name: String,
    target_pattern: String,
    recursive: bool,
    schedule: String,
    prefix: String,
    keep_count: i64,
    keep_hourly: Option<i64>,
    keep_days: Option<i64>,
    keep_weeks: Option<i64>,
    keep_months: Option<i64>,
    enabled: bool,
    last_run: Option<i64>,
    last_status: Option<String>,
    last_message: Option<String>,
    last_created: Option<i64>,
    last_pruned: Option<i64>,
    last_duration_ms: Option<i64>,
    created_at: i64,
    updated_at: i64,
}

// One literal per statement (a checker prepares each against the migrated schema).
const POLICY_BY_ID: &str = "SELECT id, name, target_pattern, recursive, schedule, prefix, keep_count, keep_hourly, keep_days, keep_weeks, keep_months, enabled, last_run, last_status, last_message, last_created, last_pruned, last_duration_ms, created_at, updated_at FROM nas_snapshot_policies WHERE id = ?";
const POLICIES_ALL: &str = "SELECT id, name, target_pattern, recursive, schedule, prefix, keep_count, keep_hourly, keep_days, keep_weeks, keep_months, enabled, last_run, last_status, last_message, last_created, last_pruned, last_duration_ms, created_at, updated_at FROM nas_snapshot_policies ORDER BY name";
const POLICIES_ENABLED: &str = "SELECT id, name, target_pattern, recursive, schedule, prefix, keep_count, keep_hourly, keep_days, keep_weeks, keep_months, enabled, last_run, last_status, last_message, last_created, last_pruned, last_duration_ms, created_at, updated_at FROM nas_snapshot_policies WHERE enabled = 1";

impl PolicyRow {
    fn retention(&self) -> Retention {
        let u = |v: Option<i64>| v.filter(|n| *n > 0).map(|n| n as u32);
        Retention {
            count: u(Some(self.keep_count)),
            hourly: u(self.keep_hourly),
            daily: u(self.keep_days),
            weekly: u(self.keep_weeks),
            monthly: u(self.keep_months),
        }
    }

    fn json(&self) -> serde_json::Value {
        let since = self.last_run.unwrap_or(self.created_at);
        serde_json::json!({
            "id": self.id,
            "name": self.name,
            "dataset": self.target_pattern,
            "recursive": self.recursive,
            "schedule": self.schedule,
            "prefix": self.prefix,
            "retention": {
                "count": self.keep_count,
                "hourly": self.keep_hourly,
                "daily": self.keep_days,
                "weekly": self.keep_weeks,
                "monthly": self.keep_months,
            },
            "enabled": self.enabled,
            "created_at": self.created_at,
            "updated_at": self.updated_at,
            "last_run": self.last_run,
            "last_status": self.last_status,
            "last_message": self.last_message,
            "last_created": self.last_created,
            "last_pruned": self.last_pruned,
            "last_duration_ms": self.last_duration_ms,
            "next_run": if self.enabled { cron_next(&self.schedule, since) } else { None },
            "running": is_running(&self.id),
        })
    }
}

async fn load_policy(state: &AppState, id: &str) -> Result<Option<PolicyRow>, ApiError> {
    sqlx::query_as::<_, PolicyRow>(POLICY_BY_ID)
        .bind(id)
        .fetch_optional(state.database.pool())
        .await
        .map_err(|e| db_err("snapshot policy", e))
}

pub async fn nas_list_snapshot_policies(
    State(state): State<Arc<AppState>>,
) -> Result<Json<Vec<serde_json::Value>>, ApiError> {
    let rows = sqlx::query_as::<_, PolicyRow>(POLICIES_ALL)
        .fetch_all(state.database.pool())
        .await
        .map_err(|e| db_err("snapshot policies", e))?;
    Ok(Json(rows.iter().map(PolicyRow::json).collect()))
}

/// Fill a row from a request body (create: over defaults, update: over the stored row).
/// A policy or task moved over from the old NAS scheduler has the name and schedule but no dataset.
fn no_dataset_yet(what: &str) -> ApiError {
    ApiError::BadRequest(format!(
        "This {what} has no dataset yet (it came from the old NAS scheduler, which never stored one). Set the dataset or datasets, then switch it on."
    ))
}

fn apply_policy_body(row: &mut PolicyRow, body: &serde_json::Value) -> Result<(), ApiError> {
    if let Some(n) = body.get("name") {
        let n = n
            .as_str()
            .map(str::trim)
            .filter(|n| !n.is_empty() && n.len() <= 100)
            .ok_or_else(|| ApiError::BadRequest("'name' must be 1-100 characters".to_string()))?;
        row.name = n.to_string();
    }
    if let Some(d) = body.get("dataset").or_else(|| body.get("target_pattern")) {
        let d = d.as_str().unwrap_or("");
        if !valid_dataset_pattern(d) {
            return Err(ApiError::BadRequest(format!(
                "'dataset' must be a dataset path such as tank/data, or a pattern such as tank/* (got '{}')",
                d
            )));
        }
        row.target_pattern = d.to_string();
    }
    if let Some(r) = body.get("recursive") {
        row.recursive = r
            .as_bool()
            .ok_or_else(|| ApiError::BadRequest("'recursive' must be true or false".to_string()))?;
    }
    if let Some(s) = body.get("schedule") {
        let s = s.as_str().unwrap_or("").trim();
        check_schedule(s)?;
        row.schedule = s.to_string();
    }
    if let Some(p) = body.get("prefix") {
        let p = p.as_str().unwrap_or("");
        if !valid_prefix(p) {
            return Err(ApiError::BadRequest(
                "'prefix' must be 1-32 letters, digits, '_', '.' or '-'".to_string(),
            ));
        }
        row.prefix = p.to_string();
    }
    if let Some(e) = body.get("enabled") {
        row.enabled = e
            .as_bool()
            .ok_or_else(|| ApiError::BadRequest("'enabled' must be true or false".to_string()))?;
    }
    if let Some(r) = body.get("retention") {
        if !r.is_object() {
            return Err(ApiError::BadRequest(
                "'retention' must be an object {count, hourly, daily, weekly, monthly}".to_string(),
            ));
        }
        // a retention object replaces the whole retention: what it does not name is off
        row.keep_count = 0;
        row.keep_hourly = None;
        row.keep_days = None;
        row.keep_weeks = None;
        row.keep_months = None;
        if let Some(Some(n)) = opt_u32(r, "count")? {
            row.keep_count = n as i64;
        }
        row.keep_hourly = opt_u32(r, "hourly")?.flatten().map(|n| n as i64);
        row.keep_days = opt_u32(r, "daily")?.flatten().map(|n| n as i64);
        row.keep_weeks = opt_u32(r, "weekly")?.flatten().map(|n| n as i64);
        row.keep_months = opt_u32(r, "monthly")?.flatten().map(|n| n as i64);
    }
    Ok(())
}

pub async fn nas_create_snapshot_policy(
    State(state): State<Arc<AppState>>,
    Json(body): Json<serde_json::Value>,
) -> Result<Json<serde_json::Value>, ApiError> {
    if body.get("name").is_none() {
        return Err(ApiError::BadRequest("Missing 'name' field".to_string()));
    }
    if body
        .get("dataset")
        .or_else(|| body.get("target_pattern"))
        .is_none()
    {
        return Err(ApiError::BadRequest("Missing 'dataset' field".to_string()));
    }
    let t = now();
    let mut row = PolicyRow {
        id: uuid::Uuid::new_v4().to_string(),
        name: String::new(),
        target_pattern: String::new(),
        recursive: true,
        schedule: "0 * * * *".to_string(), // hourly
        prefix: "hxauto".to_string(),
        keep_count: 0,
        keep_hourly: Some(24),
        keep_days: Some(7),
        keep_weeks: Some(4),
        keep_months: None,
        enabled: true,
        last_run: None,
        last_status: None,
        last_message: None,
        last_created: None,
        last_pruned: None,
        last_duration_ms: None,
        created_at: t,
        updated_at: t,
    };
    apply_policy_body(&mut row, &body)?;

    sqlx::query(
        "INSERT INTO nas_snapshot_policies (id, name, target_pattern, recursive, schedule, prefix, keep_count, keep_hourly, keep_days, keep_weeks, keep_months, enabled, created_at, updated_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(&row.id)
    .bind(&row.name)
    .bind(&row.target_pattern)
    .bind(row.recursive)
    .bind(&row.schedule)
    .bind(&row.prefix)
    .bind(row.keep_count)
    .bind(row.keep_hourly)
    .bind(row.keep_days)
    .bind(row.keep_weeks)
    .bind(row.keep_months)
    .bind(row.enabled)
    .bind(row.created_at)
    .bind(row.updated_at)
    .execute(state.database.pool())
    .await
    .map_err(|e| {
        if e.to_string().contains("UNIQUE") {
            ApiError::Conflict(format!("A snapshot policy named '{}' exists", row.name))
        } else {
            db_err("Failed to create snapshot policy", e)
        }
    })?;
    Ok(Json(row.json()))
}

pub async fn nas_get_snapshot_policy(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    match load_policy(&state, &id).await? {
        Some(p) => Ok(Json(p.json())),
        None => Err(ApiError::NotFound("Policy not found".to_string())),
    }
}

pub async fn nas_update_snapshot_policy(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(body): Json<serde_json::Value>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let mut row = load_policy(&state, &id)
        .await?
        .ok_or_else(|| ApiError::NotFound("Policy not found".to_string()))?;
    apply_policy_body(&mut row, &body)?;
    if row.enabled && row.target_pattern.trim().is_empty() {
        return Err(no_dataset_yet("policy"));
    }
    row.updated_at = now();
    sqlx::query(
        "UPDATE nas_snapshot_policies SET name = ?, target_pattern = ?, recursive = ?, schedule = ?, prefix = ?, keep_count = ?, keep_hourly = ?, keep_days = ?, keep_weeks = ?, keep_months = ?, enabled = ?, updated_at = ? WHERE id = ?",
    )
    .bind(&row.name)
    .bind(&row.target_pattern)
    .bind(row.recursive)
    .bind(&row.schedule)
    .bind(&row.prefix)
    .bind(row.keep_count)
    .bind(row.keep_hourly)
    .bind(row.keep_days)
    .bind(row.keep_weeks)
    .bind(row.keep_months)
    .bind(row.enabled)
    .bind(row.updated_at)
    .bind(&id)
    .execute(state.database.pool())
    .await
    .map_err(|e| {
        if e.to_string().contains("UNIQUE") {
            ApiError::Conflict(format!("A snapshot policy named '{}' exists", row.name))
        } else {
            db_err("Failed to update snapshot policy", e)
        }
    })?;
    Ok(Json(row.json()))
}

pub async fn nas_delete_snapshot_policy(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<(), ApiError> {
    let result = sqlx::query("DELETE FROM nas_snapshot_policies WHERE id = ?")
        .bind(&id)
        .execute(state.database.pool())
        .await
        .map_err(|e| db_err("Failed to delete policy", e))?;
    if result.rows_affected() == 0 {
        return Err(ApiError::NotFound("Policy not found".to_string()));
    }
    Ok(())
}

/// Run a policy now (the same run the schedule starts) in the background.
pub async fn nas_run_snapshot_policy(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let p = load_policy(&state, &id)
        .await?
        .ok_or_else(|| ApiError::NotFound("Policy not found".to_string()))?;
    if p.target_pattern.trim().is_empty() {
        return Err(no_dataset_yet("policy"));
    }
    let guard = RunGuard::take(&id)
        .ok_or_else(|| ApiError::Conflict("This policy is running already".to_string()))?;
    let st = state.clone();
    tokio::spawn(async move {
        run_policy(&st, p, guard).await;
    });
    Ok(Json(
        serde_json::json!({"status": "started", "policy_id": id}),
    ))
}

async fn run_policy(state: &AppState, p: PolicyRow, _guard: RunGuard) {
    let pool = state.database.pool();
    let started = std::time::Instant::now();
    let t0 = now();
    if let Err(e) = sqlx::query(
        "UPDATE nas_snapshot_policies SET last_run = ?, last_status = 'running', last_message = NULL WHERE id = ?",
    )
    .bind(t0)
    .bind(&p.id)
    .execute(pool)
    .await
    {
        tracing::error!("snapshot policy {}: cannot record the run: {}", p.name, e);
    }

    let outcome = auto::run_snapshot_policy(&PolicySpec {
        pattern: p.target_pattern.clone(),
        recursive: p.recursive,
        prefix: p.prefix.clone(),
        retention: p.retention(),
    })
    .await;
    let status = if outcome.ok() { "success" } else { "failed" };
    let msg = outcome.message();
    if outcome.ok() {
        tracing::info!("snapshot policy {}: {}", p.name, msg);
    } else {
        tracing::warn!("snapshot policy {} failed: {}", p.name, msg);
    }
    if let Err(e) = sqlx::query(
        "UPDATE nas_snapshot_policies SET last_status = ?, last_message = ?, last_created = ?, last_pruned = ?, last_duration_ms = ? WHERE id = ?",
    )
    .bind(status)
    .bind(&msg)
    .bind(outcome.created.len() as i64)
    .bind(outcome.pruned.len() as i64)
    .bind(started.elapsed().as_millis() as i64)
    .bind(&p.id)
    .execute(pool)
    .await
    {
        tracing::error!("snapshot policy {}: cannot record the result: {}", p.name, e);
    }
}

// ---------------------------------------------------------------------------
// Replication tasks
// ---------------------------------------------------------------------------

#[derive(sqlx::FromRow, Clone)]
struct TaskRow {
    id: String,
    name: String,
    source_dataset: String,
    dest_dataset: String,
    dest_host: Option<String>,
    ssh_key_id: Option<String>,
    ssh_port: Option<i64>,
    ssh_user: String,
    recursive: bool,
    compressed: bool,
    rate_limit_kbps: Option<i64>,
    schedule: Option<String>,
    enabled: bool,
    last_run: Option<i64>,
    last_status: Option<String>,
    last_message: Option<String>,
    last_snapshot: Option<String>,
    last_bytes_transferred: Option<i64>,
    last_duration_secs: Option<i64>,
    created_at: i64,
    updated_at: i64,
}

const TASK_BY_ID: &str = "SELECT id, name, source_dataset, dest_dataset, dest_host, ssh_key_id, ssh_port, ssh_user, recursive, compressed, rate_limit_kbps, schedule, enabled, last_run, last_status, last_message, last_snapshot, last_bytes_transferred, last_duration_secs, created_at, updated_at FROM nas_replication_tasks WHERE id = ?";
const TASKS_ALL: &str = "SELECT id, name, source_dataset, dest_dataset, dest_host, ssh_key_id, ssh_port, ssh_user, recursive, compressed, rate_limit_kbps, schedule, enabled, last_run, last_status, last_message, last_snapshot, last_bytes_transferred, last_duration_secs, created_at, updated_at FROM nas_replication_tasks ORDER BY name";
const TASKS_SCHEDULED: &str = "SELECT id, name, source_dataset, dest_dataset, dest_host, ssh_key_id, ssh_port, ssh_user, recursive, compressed, rate_limit_kbps, schedule, enabled, last_run, last_status, last_message, last_snapshot, last_bytes_transferred, last_duration_secs, created_at, updated_at FROM nas_replication_tasks WHERE enabled = 1 AND schedule IS NOT NULL AND schedule != ''";

impl TaskRow {
    fn node(&self) -> Option<Node> {
        self.dest_host.as_ref().map(|h| Node::Ssh {
            host: h.clone(),
            port: self.ssh_port.unwrap_or(22).clamp(1, 65535) as u16,
            user: self.ssh_user.clone(),
            key: self.ssh_key_id.clone(),
        })
    }

    fn json(&self) -> serde_json::Value {
        let since = self.last_run.unwrap_or(self.created_at);
        let sched = self.schedule.clone().filter(|s| !s.is_empty());
        serde_json::json!({
            "id": self.id,
            "name": self.name,
            "source_dataset": self.source_dataset,
            // the names the first version of this API used, and the table's own
            "target_host": self.dest_host,
            "target_dataset": self.dest_dataset,
            "dest_host": self.dest_host,
            "dest_dataset": self.dest_dataset,
            "transport": if self.dest_host.is_some() { "ssh" } else { "local" },
            "ssh_port": self.ssh_port.unwrap_or(22),
            "ssh_user": self.ssh_user,
            "ssh_key": self.ssh_key_id,
            "recursive": self.recursive,
            "compressed": self.compressed,
            "rate_limit_kbps": self.rate_limit_kbps,
            "schedule": self.schedule,
            "enabled": self.enabled,
            "created_at": self.created_at,
            "updated_at": self.updated_at,
            "last_run": self.last_run,
            "last_status": self.last_status,
            "last_message": self.last_message,
            "last_snapshot": self.last_snapshot,
            "last_bytes": self.last_bytes_transferred,
            "last_duration_secs": self.last_duration_secs,
            "next_run": match (&sched, self.enabled) {
                (Some(s), true) => cron_next(s, since),
                _ => None,
            },
            "running": is_running(&self.id),
        })
    }
}

async fn load_task(state: &AppState, id: &str) -> Result<Option<TaskRow>, ApiError> {
    sqlx::query_as::<_, TaskRow>(TASK_BY_ID)
        .bind(id)
        .fetch_optional(state.database.pool())
        .await
        .map_err(|e| db_err("replication task", e))
}

fn is_local_host(h: &str) -> bool {
    matches!(h.trim(), "" | "local" | "localhost" | "this node")
}

fn apply_task_body(row: &mut TaskRow, body: &serde_json::Value) -> Result<(), ApiError> {
    if let Some(n) = body.get("name") {
        let n = n
            .as_str()
            .map(str::trim)
            .filter(|n| !n.is_empty() && n.len() <= 100)
            .ok_or_else(|| ApiError::BadRequest("'name' must be 1-100 characters".to_string()))?;
        row.name = n.to_string();
    }
    if let Some(s) = body.get("source_dataset") {
        let s = s.as_str().unwrap_or("");
        if !valid_dataset_name(s) {
            return Err(ApiError::BadRequest(format!(
                "'source_dataset' must be a dataset path such as tank/data (got '{}')",
                s
            )));
        }
        row.source_dataset = s.to_string();
    }
    if let Some(d) = body
        .get("target_dataset")
        .or_else(|| body.get("dest_dataset"))
    {
        let d = d.as_str().unwrap_or("");
        if !valid_dataset_name(d) || !d.contains('/') {
            return Err(ApiError::BadRequest(format!(
                "'target_dataset' must be a dataset below a pool, such as backup/tank-copy (got '{}')",
                d
            )));
        }
        row.dest_dataset = d.to_string();
    }
    if let Some(h) = body.get("target_host").or_else(|| body.get("dest_host")) {
        match h.as_str() {
            None if h.is_null() => row.dest_host = None,
            Some(h) if is_local_host(h) => row.dest_host = None,
            Some(h) => {
                let ok = !h.starts_with('-')
                    && h.chars()
                        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | ':' | '_'));
                if !ok {
                    return Err(ApiError::BadRequest(format!(
                        "Invalid 'target_host' '{}'",
                        h
                    )));
                }
                row.dest_host = Some(h.to_string());
            }
            None => {
                return Err(ApiError::BadRequest(
                    "'target_host' must be text".to_string(),
                ))
            }
        }
    }
    if let Some(p) = body.get("ssh_port") {
        match p.as_u64() {
            Some(p) if (1..=65535).contains(&p) => row.ssh_port = Some(p as i64),
            _ => {
                return Err(ApiError::BadRequest(
                    "'ssh_port' must be 1-65535".to_string(),
                ))
            }
        }
    }
    if let Some(u) = body.get("ssh_user") {
        let u = u.as_str().unwrap_or("");
        let ok = !u.is_empty()
            && u.len() <= 32
            && !u.starts_with('-')
            && u.chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'));
        if !ok {
            return Err(ApiError::BadRequest("Invalid 'ssh_user'".to_string()));
        }
        row.ssh_user = u.to_string();
    }
    if let Some(k) = body.get("ssh_key").or_else(|| body.get("ssh_key_id")) {
        match k.as_str() {
            None if k.is_null() => row.ssh_key_id = None,
            Some("") => row.ssh_key_id = None,
            Some(k)
                if k.starts_with('/')
                    && !k.contains("..")
                    && k.chars().all(|c| {
                        c.is_ascii_alphanumeric() || matches!(c, '/' | '_' | '.' | '-')
                    }) =>
            {
                row.ssh_key_id = Some(k.to_string())
            }
            _ => {
                return Err(ApiError::BadRequest(
                    "'ssh_key' must be the absolute path of a private key file".to_string(),
                ))
            }
        }
    }
    for (key, slot) in [
        ("recursive", &mut row.recursive),
        ("compressed", &mut row.compressed),
    ] {
        if let Some(v) = body.get(key) {
            *slot = v
                .as_bool()
                .ok_or_else(|| ApiError::BadRequest(format!("'{}' must be true or false", key)))?;
        }
    }
    if let Some(v) = opt_u32(body, "rate_limit_kbps")? {
        row.rate_limit_kbps = v.filter(|n| *n > 0).map(|n| n as i64);
    }
    if let Some(s) = body.get("schedule") {
        match s.as_str() {
            None if s.is_null() => row.schedule = None,
            Some(s) if s.trim().is_empty() => row.schedule = None, // manual runs only
            Some(s) => {
                check_schedule(s.trim())?;
                row.schedule = Some(s.trim().to_string());
            }
            None => return Err(ApiError::BadRequest("'schedule' must be text".to_string())),
        }
    }
    if let Some(e) = body.get("enabled") {
        row.enabled = e
            .as_bool()
            .ok_or_else(|| ApiError::BadRequest("'enabled' must be true or false".to_string()))?;
    }
    Ok(())
}

pub async fn nas_list_replication_tasks(
    State(state): State<Arc<AppState>>,
) -> Result<Json<Vec<serde_json::Value>>, ApiError> {
    let rows = sqlx::query_as::<_, TaskRow>(TASKS_ALL)
        .fetch_all(state.database.pool())
        .await
        .map_err(|e| db_err("replication tasks", e))?;
    Ok(Json(rows.iter().map(TaskRow::json).collect()))
}

pub async fn nas_create_replication_task(
    State(state): State<Arc<AppState>>,
    Json(body): Json<serde_json::Value>,
) -> Result<Json<serde_json::Value>, ApiError> {
    for k in ["name", "source_dataset"] {
        if body.get(k).is_none() {
            return Err(ApiError::BadRequest(format!("Missing '{}' field", k)));
        }
    }
    if body
        .get("target_dataset")
        .or_else(|| body.get("dest_dataset"))
        .is_none()
    {
        return Err(ApiError::BadRequest(
            "Missing 'target_dataset' field".to_string(),
        ));
    }
    let t = now();
    let mut row = TaskRow {
        id: uuid::Uuid::new_v4().to_string(),
        name: String::new(),
        source_dataset: String::new(),
        dest_dataset: String::new(),
        dest_host: None,
        ssh_key_id: None,
        ssh_port: Some(22),
        ssh_user: "root".to_string(),
        recursive: true,
        compressed: true,
        rate_limit_kbps: None,
        schedule: Some("0 0 * * *".to_string()), // daily
        enabled: true,
        last_run: None,
        last_status: None,
        last_message: None,
        last_snapshot: None,
        last_bytes_transferred: None,
        last_duration_secs: None,
        created_at: t,
        updated_at: t,
    };
    apply_task_body(&mut row, &body)?;
    if row.dest_host.is_none() && row.source_dataset == row.dest_dataset {
        return Err(ApiError::BadRequest(
            "A local task needs a destination that differs from the source".to_string(),
        ));
    }

    sqlx::query(
        "INSERT INTO nas_replication_tasks (id, name, source_dataset, dest_dataset, dest_host, transport, ssh_key_id, ssh_port, ssh_user, recursive, compressed, rate_limit_kbps, schedule, enabled, created_at, updated_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(&row.id)
    .bind(&row.name)
    .bind(&row.source_dataset)
    .bind(&row.dest_dataset)
    .bind(&row.dest_host)
    .bind(if row.dest_host.is_some() { "ssh" } else { "local" })
    .bind(&row.ssh_key_id)
    .bind(row.ssh_port)
    .bind(&row.ssh_user)
    .bind(row.recursive)
    .bind(row.compressed)
    .bind(row.rate_limit_kbps)
    .bind(&row.schedule)
    .bind(row.enabled)
    .bind(row.created_at)
    .bind(row.updated_at)
    .execute(state.database.pool())
    .await
    .map_err(|e| {
        if e.to_string().contains("UNIQUE") {
            ApiError::Conflict(format!("A replication task named '{}' exists", row.name))
        } else {
            db_err("Failed to create replication task", e)
        }
    })?;
    Ok(Json(row.json()))
}

pub async fn nas_get_replication_task(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    match load_task(&state, &id).await? {
        Some(t) => Ok(Json(t.json())),
        None => Err(ApiError::NotFound("Task not found".to_string())),
    }
}

pub async fn nas_update_replication_task(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(body): Json<serde_json::Value>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let mut row = load_task(&state, &id)
        .await?
        .ok_or_else(|| ApiError::NotFound("Task not found".to_string()))?;
    apply_task_body(&mut row, &body)?;
    if row.enabled && (row.source_dataset.trim().is_empty() || row.dest_dataset.trim().is_empty()) {
        return Err(no_dataset_yet("task"));
    }
    row.updated_at = now();
    sqlx::query(
        "UPDATE nas_replication_tasks SET name = ?, source_dataset = ?, dest_dataset = ?, dest_host = ?, transport = ?, ssh_key_id = ?, ssh_port = ?, ssh_user = ?, recursive = ?, compressed = ?, rate_limit_kbps = ?, schedule = ?, enabled = ?, updated_at = ? WHERE id = ?",
    )
    .bind(&row.name)
    .bind(&row.source_dataset)
    .bind(&row.dest_dataset)
    .bind(&row.dest_host)
    .bind(if row.dest_host.is_some() { "ssh" } else { "local" })
    .bind(&row.ssh_key_id)
    .bind(row.ssh_port)
    .bind(&row.ssh_user)
    .bind(row.recursive)
    .bind(row.compressed)
    .bind(row.rate_limit_kbps)
    .bind(&row.schedule)
    .bind(row.enabled)
    .bind(row.updated_at)
    .bind(&id)
    .execute(state.database.pool())
    .await
    .map_err(|e| {
        if e.to_string().contains("UNIQUE") {
            ApiError::Conflict(format!("A replication task named '{}' exists", row.name))
        } else {
            db_err("Failed to update replication task", e)
        }
    })?;
    Ok(Json(row.json()))
}

pub async fn nas_delete_replication_task(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<(), ApiError> {
    // the history goes with the task whether or not the connection enforces foreign keys
    sqlx::query("DELETE FROM nas_replication_history WHERE task_id = ?")
        .bind(&id)
        .execute(state.database.pool())
        .await
        .map_err(|e| db_err("Failed to delete task history", e))?;
    let result = sqlx::query("DELETE FROM nas_replication_tasks WHERE id = ?")
        .bind(&id)
        .execute(state.database.pool())
        .await
        .map_err(|e| db_err("Failed to delete task", e))?;
    if result.rows_affected() == 0 {
        return Err(ApiError::NotFound("Task not found".to_string()));
    }
    Ok(())
}

/// Run a task now (the same run the schedule starts) in the background.
pub async fn nas_run_replication_task(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let t = load_task(&state, &id)
        .await?
        .ok_or_else(|| ApiError::NotFound("Task not found".to_string()))?;
    if t.source_dataset.trim().is_empty() || t.dest_dataset.trim().is_empty() {
        return Err(no_dataset_yet("task"));
    }
    let guard = RunGuard::take(&id)
        .ok_or_else(|| ApiError::Conflict("This task is running already".to_string()))?;
    let history_id = start_task_run(&state, &t, "manual").await?;
    let out = serde_json::json!({
        "status": "started",
        "task_id": t.id,
        "task_name": t.name,
        "source": t.source_dataset,
        "target_host": t.dest_host,
        "target_dataset": t.dest_dataset,
        "history_id": history_id,
    });
    let st = state.clone();
    tokio::spawn(async move {
        run_task(&st, t, history_id, guard).await;
    });
    Ok(Json(out))
}

async fn start_task_run(state: &AppState, t: &TaskRow, trigger: &str) -> Result<i64, ApiError> {
    let t0 = now();
    sqlx::query(
        "UPDATE nas_replication_tasks SET last_run = ?, last_status = 'running', last_message = NULL WHERE id = ?",
    )
    .bind(t0)
    .bind(&t.id)
    .execute(state.database.pool())
    .await
    .map_err(|e| db_err("Failed to record the run", e))?;
    let r = sqlx::query(
        "INSERT INTO nas_replication_history (task_id, started_at, status, trigger_kind) VALUES (?, ?, 'running', ?)",
    )
    .bind(&t.id)
    .bind(t0)
    .bind(trigger)
    .execute(state.database.pool())
    .await
    .map_err(|e| db_err("Failed to record the run", e))?;
    Ok(r.last_insert_rowid())
}

async fn run_task(state: &AppState, t: TaskRow, history_id: i64, _guard: RunGuard) {
    let pool = state.database.pool();
    let started = std::time::Instant::now();
    let res = auto::run_replication(&ReplSpec {
        task_id: t.id.clone(),
        source: t.source_dataset.clone(),
        dest: t.dest_dataset.clone(),
        dest_node: t.node(),
        recursive: t.recursive,
        compressed: t.compressed,
        rate_limit_kbps: t.rate_limit_kbps.map(|n| n as u32),
        keep_dest: 10,
    })
    .await;
    let secs = started.elapsed().as_secs() as i64;
    let end = now();
    let (status, msg, snap, bytes, err) = match &res {
        Ok(o) => (
            "success",
            o.message(),
            Some(o.snapshot.clone()),
            Some(o.bytes as i64),
            None,
        ),
        Err(e) => {
            let m = auto::plain(e);
            ("failed", m.clone(), None, None, Some(m))
        }
    };
    match &res {
        Ok(_) => tracing::info!("replication {}: {}", t.name, msg),
        Err(_) => tracing::warn!("replication {} failed: {}", t.name, msg),
    }
    if let Err(e) = sqlx::query(
        "UPDATE nas_replication_history SET completed_at = ?, status = ?, snapshot_name = ?, bytes_transferred = ?, duration_secs = ?, error_message = ? WHERE id = ?",
    )
    .bind(end)
    .bind(status)
    .bind(&snap)
    .bind(bytes)
    .bind(secs)
    .bind(&err)
    .bind(history_id)
    .execute(pool)
    .await
    {
        tracing::error!("replication {}: cannot record the history: {}", t.name, e);
    }
    if let Err(e) = sqlx::query(
        "UPDATE nas_replication_tasks SET last_status = ?, last_message = ?, last_snapshot = COALESCE(?, last_snapshot), last_bytes_transferred = ?, last_duration_secs = ? WHERE id = ?",
    )
    .bind(status)
    .bind(&msg)
    .bind(&snap)
    .bind(bytes)
    .bind(secs)
    .bind(&t.id)
    .execute(pool)
    .await
    {
        tracing::error!("replication {}: cannot record the result: {}", t.name, e);
    }
}

pub async fn nas_get_replication_history(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<Json<Vec<serde_json::Value>>, ApiError> {
    #[allow(clippy::type_complexity)]
    let history = sqlx::query_as::<
        _,
        (
            i64,
            i64,
            Option<i64>,
            String,
            Option<String>,
            Option<String>,
            Option<i64>,
            Option<i64>,
            String,
        ),
    >(
        "SELECT id, started_at, completed_at, status, snapshot_name, error_message, bytes_transferred, duration_secs, trigger_kind FROM nas_replication_history WHERE task_id = ? ORDER BY started_at DESC, id DESC LIMIT 50",
    )
    .bind(&id)
    .fetch_all(state.database.pool())
    .await
    .map_err(|e| db_err("replication history", e))?;

    Ok(Json(
        history
            .iter()
            .map(
                |(id, started, completed, status, snap, error, bytes, secs, trigger)| {
                    serde_json::json!({
                        "id": id,
                        "started_at": started,
                        "completed_at": completed,
                        "status": status,
                        "snapshot_name": snap,
                        "error_message": error,
                        "bytes_transferred": bytes,
                        "duration_secs": secs,
                        "trigger": trigger,
                    })
                },
            )
            .collect(),
    ))
}

// ---------------------------------------------------------------------------
// The schedule
// ---------------------------------------------------------------------------

/// Start the loop that runs due policies and tasks. A run the previous process
/// left as 'running' is marked 'interrupted' first.
pub fn spawn(state: Arc<AppState>) {
    tokio::spawn(async move {
        let pool = state.database.pool();
        if let Err(e) = sqlx::query(
            "UPDATE nas_snapshot_policies SET last_status = 'interrupted', last_message = 'the node restarted during the run' WHERE last_status = 'running'",
        )
        .execute(pool)
        .await
        {
            tracing::error!("snapshot policies: cannot clear stale runs: {}", e);
        }
        if let Err(e) = sqlx::query(
            "UPDATE nas_replication_tasks SET last_status = 'interrupted', last_message = 'the node restarted during the run' WHERE last_status = 'running'",
        )
        .execute(pool)
        .await
        {
            tracing::error!("replication tasks: cannot clear stale runs: {}", e);
        }
        if let Err(e) = sqlx::query(
            "UPDATE nas_replication_history SET status = 'failed', completed_at = ?, error_message = 'the node restarted during the run' WHERE status = 'running'",
        )
        .bind(now())
        .execute(pool)
        .await
        {
            tracing::error!("replication history: cannot clear stale runs: {}", e);
        }

        loop {
            tokio::time::sleep(std::time::Duration::from_secs(15)).await;
            tick(&state).await;
        }
    });
}

async fn tick(state: &Arc<AppState>) {
    let t = now();
    let pool = state.database.pool();
    match sqlx::query_as::<_, PolicyRow>(POLICIES_ENABLED)
        .fetch_all(pool)
        .await
    {
        Ok(rows) => {
            for p in rows {
                let since = p.last_run.unwrap_or(p.created_at);
                match cron_due(&p.schedule, since, t) {
                    Ok(true) => {
                        if let Some(g) = RunGuard::take(&p.id) {
                            let st = state.clone();
                            tokio::spawn(async move { run_policy(&st, p, g).await });
                        }
                    }
                    Ok(false) => {}
                    Err(e) => tracing::warn!("snapshot policy {}: bad schedule: {}", p.name, e),
                }
            }
        }
        Err(e) => tracing::error!("snapshot policies: {}", e),
    }
    match sqlx::query_as::<_, TaskRow>(TASKS_SCHEDULED)
        .fetch_all(pool)
        .await
    {
        Ok(rows) => {
            for task in rows {
                let since = task.last_run.unwrap_or(task.created_at);
                let sched = task.schedule.clone().unwrap_or_default();
                match cron_due(&sched, since, t) {
                    Ok(true) => {
                        if let Some(g) = RunGuard::take(&task.id) {
                            match start_task_run(state, &task, "schedule").await {
                                Ok(h) => {
                                    let st = state.clone();
                                    tokio::spawn(async move { run_task(&st, task, h, g).await });
                                }
                                Err(e) => {
                                    tracing::error!("replication {}: {:?}", task.name, e)
                                }
                            }
                        }
                    }
                    Ok(false) => {}
                    Err(e) => tracing::warn!("replication {}: bad schedule: {}", task.name, e),
                }
            }
        }
        Err(e) => tracing::error!("replication tasks: {}", e),
    }
}
