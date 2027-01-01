//! Security: vulnerability scanning and the host hardening baseline
//! (docs/design/security-suite.md, user guide docs/SECURITY-SUITE.md).
//!
//! * `GET  /api/security/overview`                  counts for the dashboard
//! * `GET|PUT /api/security/settings`               node settings (declarative `security:`)
//! * `GET  /api/security/targets`                   images and containers that can be scanned
//! * `GET  /api/security/scans`, `POST` {kind,target} list / start a scan (202)
//! * `POST /api/security/scans/all`                 scan every target (202)
//! * `GET|DELETE /api/security/scans/:id`           one scan with findings
//! * `GET  /api/security/hardening`                 evaluate the baseline now
//! * `GET  /api/security/hardening/report?format=text|html|json` download
//! * `POST /api/security/hardening/apply|revert`    {rules?, dry_run?}
//! * `GET  /api/security/host`                      host exposure to Gentoo advisories (GLSA)
//! * `POST /api/security/host/check`                re-check now
//! * `GET  /api/security/activity[/events]`         security activity dashboard and event list (see `activity`)
//! * `GET|POST|DELETE /api/security/blocks`         temporary client blocks
//!
//! * `GET  /api/security/runtime`                    runtime detection status
//! * `GET|DELETE /api/security/runtime/events`      kept detections (`?limit&min_priority&rule&container`)
//! * `GET  /api/security/runtime/rules`             the curated rule file
//! * `/api/security/pentest/...`                    pentest VM templates (see pentest.rs)
//!
//! Reads need Sys.Audit, changes Sys.Modify (privileges.rs area `security`).
pub mod activity;
pub mod guest_secrets;
pub mod hardening;
pub mod host_cve;
pub mod ids;
pub mod ids_api;
pub mod pentest;
pub mod runtime;
pub mod runtime_reader;
pub mod vmscan;
pub mod vulnscan;

use super::system_admin::{data_dir, which};
use crate::error::ApiError;
use crate::AppState;
use axum::{
    extract::{Path, Query, State},
    http::{header, StatusCode},
    response::IntoResponse,
    routing::{get, post},
    Json, Router,
};
use horcrux_common::security::{
    HardeningApplyRequest, HardeningApplyResult, HardeningReport, HostAdvisory, HostCveReport,
    RuleStatus, ScanRequest, ScanResult, ScanStatus, ScanSummary, ScanTarget, ScanTargetKind,
    SecurityOverview, SecuritySettings, SeverityCounts,
};
use serde::Deserialize;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

const SETTINGS_KIND: &str = "security_settings";

pub fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .merge(guest_secrets::routes())
        .route("/api/security/overview", get(overview))
        .route(
            "/api/security/settings",
            get(get_settings).put(put_settings),
        )
        .route("/api/security/targets", get(targets))
        .route("/api/security/scans", get(list_scans).post(start_scan))
        .route("/api/security/scans/all", post(scan_all))
        .route("/api/security/scans/:id", get(get_scan).delete(delete_scan))
        .route("/api/security/hardening", get(hardening_check))
        .route("/api/security/hardening/report", get(hardening_report))
        .route("/api/security/hardening/apply", post(hardening_apply))
        .route("/api/security/hardening/revert", post(hardening_revert))
        .route("/api/security/host", get(host_get))
        .route("/api/security/host/check", post(host_check))
        .route("/api/security/runtime", get(runtime_status))
        .route(
            "/api/security/runtime/events",
            get(runtime_events).delete(runtime_clear),
        )
        .route("/api/security/runtime/rules", get(runtime_rules))
        .route("/api/security/activity/events", get(activity::list_events))
        .route("/api/security/activity", get(activity::dashboard))
        .route("/api/security/activity/check", post(activity::check_now))
        .route(
            "/api/security/blocks",
            get(activity::blocks)
                .post(activity::create_block)
                .delete(activity::delete_block),
        )
        .merge(pentest::routes())
        .merge(ids_api::routes())
}

// ------------------------------------------------------------ runtime detection

async fn runtime_status(
    State(state): State<Arc<AppState>>,
) -> Json<horcrux_common::security::RuntimeStatus> {
    Json(runtime::status(&state).await)
}

#[derive(Deserialize, Default)]
struct RuntimeEventsQuery {
    limit: Option<usize>,
    min_priority: Option<String>,
    rule: Option<String>,
    container: Option<String>,
}

async fn runtime_events(
    State(state): State<Arc<AppState>>,
    Query(q): Query<RuntimeEventsQuery>,
) -> Json<Vec<horcrux_common::security::RuntimeEvent>> {
    let s = load_settings(&state).await.runtime;
    let min = q
        .min_priority
        .as_deref()
        .map(horcrux_common::security::runtime_priority_rank)
        .unwrap_or(0);
    let limit = q.limit.unwrap_or(500).clamp(1, 100_000);
    Json(
        runtime::events(s.keep_events as usize)
            .into_iter()
            .filter(|e| horcrux_common::security::runtime_priority_rank(&e.priority) >= min)
            .filter(|e| q.rule.as_deref().is_none_or(|r| e.rule == r))
            .filter(|e| q.container.as_deref().is_none_or(|c| e.container == c))
            .take(limit)
            .collect(),
    )
}

async fn runtime_clear(State(state): State<Arc<AppState>>) -> StatusCode {
    let s = load_settings(&state).await.runtime;
    runtime::clear_events(s.keep_events as usize);
    StatusCode::NO_CONTENT
}

async fn runtime_rules() -> impl IntoResponse {
    (
        [(header::CONTENT_TYPE, "text/yaml; charset=utf-8")],
        runtime::CURATED_RULES,
    )
}

// ------------------------------------------------------------ host exposure

fn host_cache() -> &'static Mutex<Option<HostCveReport>> {
    static C: OnceLock<Mutex<Option<HostCveReport>>> = OnceLock::new();
    C.get_or_init(|| Mutex::new(None))
}

/// Advisory ids already reported on this node (so a restart does not
/// notify again); first run only records them.
fn host_seen_path() -> std::path::PathBuf {
    data_dir().join("security").join("host-cve-seen.json")
}

fn load_seen() -> Option<Vec<String>> {
    serde_json::from_slice(&std::fs::read(host_seen_path()).ok()?).ok()
}

fn save_seen(ids: &[String]) {
    let p = host_seen_path();
    if let Some(d) = p.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    if let Ok(b) = serde_json::to_vec(ids) {
        let _ = std::fs::write(p, b);
    }
}

/// Evaluate the host's exposure now and cache it.
pub async fn host_check_now(state: &AppState) -> HostCveReport {
    let s = load_settings(state).await.host_cve;
    let node = node_name();
    let r = if s.enabled {
        let (s2, n2) = (s.clone(), node.clone());
        tokio::task::spawn_blocking(move || host_cve::evaluate(&s2, &n2))
            .await
            .unwrap_or_default()
    } else {
        HostCveReport {
            node,
            checked_at: chrono::Utc::now().timestamp(),
            reason: "The host vulnerability check is turned off (host_cve.enabled).".into(),
            update_command: s.update_command.clone(),
            ..Default::default()
        }
    };
    if let Ok(mut c) = host_cache().lock() {
        *c = Some(r.clone());
    }
    r
}

async fn host_get(State(state): State<Arc<AppState>>) -> Json<HostCveReport> {
    if let Some(r) = host_cache().lock().ok().and_then(|g| g.clone()) {
        return Json(r);
    }
    Json(host_check_now(&state).await)
}

async fn host_check(State(state): State<Arc<AppState>>) -> Json<HostCveReport> {
    Json(host_check_now(&state).await)
}

// ------------------------------------------------------------ settings

fn cell() -> &'static Mutex<Option<SecuritySettings>> {
    static C: OnceLock<Mutex<Option<SecuritySettings>>> = OnceLock::new();
    C.get_or_init(|| Mutex::new(None))
}

/// The node's settings (stored in the database; defaults otherwise).
pub async fn load_settings(state: &AppState) -> SecuritySettings {
    if let Some(s) = cell().lock().ok().and_then(|c| c.clone()) {
        return s;
    }
    let s = crate::db::config_store::ConfigStore::new(&state.database)
        .load_values::<SecuritySettings>(SETTINGS_KIND)
        .await
        .ok()
        .and_then(|v| v.into_iter().next())
        .unwrap_or_default();
    if let Ok(mut c) = cell().lock() {
        *c = Some(s.clone());
    }
    s
}

/// Validate and store (declarative apply).
pub async fn set_settings(state: &AppState, s: SecuritySettings) -> Result<(), String> {
    store_settings(state, s).await.map_err(|e| match e {
        ApiError::NotAvailable { message, hint, .. } => format!("{message} {hint}"),
        ApiError::BadRequest(m)
        | ApiError::Conflict(m)
        | ApiError::Internal(m)
        | ApiError::NotFound(m) => m,
        other => format!("{other:?}"),
    })
}

/// Validate, apply what changes the host (audit rules), then store.
pub async fn store_settings(state: &AppState, s: SecuritySettings) -> Result<(), ApiError> {
    s.validate().map_err(ApiError::BadRequest)?;
    let old = load_settings(state).await;
    if old.audit != s.audit {
        ids_api::apply_audit(&old.audit, &s.audit).await?;
    }
    crate::db::config_store::ConfigStore::new(&state.database)
        .put(SETTINGS_KIND, "default", &s)
        .await
        .map_err(|e| ApiError::Internal(e.to_string()))?;
    if let Ok(mut c) = cell().lock() {
        *c = Some(s);
    }
    // Template images named in `pentest.prefetch` start downloading within
    // a minute (pentest::spawn_background).
    Ok(())
}

async fn get_settings(State(state): State<Arc<AppState>>) -> Json<SecuritySettings> {
    Json(load_settings(&state).await)
}

async fn put_settings(
    State(state): State<Arc<AppState>>,
    Json(s): Json<SecuritySettings>,
) -> Result<Json<SecuritySettings>, ApiError> {
    store_settings(&state, s.clone()).await?;
    Ok(Json(s))
}

// ------------------------------------------------------------ scanning

fn store() -> vulnscan::Store {
    vulnscan::Store::new(&data_dir())
}

fn scanner_bin(s: &SecuritySettings) -> Option<std::path::PathBuf> {
    let p = s.vuln_scan.program();
    if p.starts_with('/') {
        let pb = std::path::PathBuf::from(&p);
        pb.is_file().then_some(pb)
    } else {
        which(&p)
    }
}

fn scanner_missing(s: &SecuritySettings) -> ApiError {
    let (pkg, url) = if s.vuln_scan.scanner == "trivy" {
        (
            "Trivy",
            "https://trivy.dev/latest/getting-started/installation/",
        )
    } else {
        (
            "Grype (app-containers/grype)",
            "https://github.com/anchore/grype#installation",
        )
    };
    ApiError::NotAvailable {
        reason: "scanner-missing",
        message: format!(
            "The vulnerability scanner '{}' is not installed on this node.",
            s.vuln_scan.program()
        ),
        hint: format!(
            "Install {pkg} ({url}), or pick another scanner or its path in Security > Settings."
        ),
    }
}

fn scanning_disabled() -> ApiError {
    ApiError::NotAvailable {
        reason: "scanning-disabled",
        message: "Vulnerability scanning is turned off on this node.".into(),
        hint: "Turn it on in Security > Settings (vuln_scan.enabled).".into(),
    }
}

/// Running scan count and the wake-up for queued ones.
fn slots() -> &'static (Mutex<u32>, tokio::sync::Notify) {
    static S: OnceLock<(Mutex<u32>, tokio::sync::Notify)> = OnceLock::new();
    S.get_or_init(|| (Mutex::new(0), tokio::sync::Notify::new()))
}

async fn acquire(max: u32) {
    loop {
        let notified = slots().1.notified();
        {
            let mut n = slots().0.lock().unwrap_or_else(|e| e.into_inner());
            if *n < max.max(1) {
                *n += 1;
                return;
            }
        }
        notified.await;
    }
}

fn release() {
    let mut n = slots().0.lock().unwrap_or_else(|e| e.into_inner());
    *n = n.saturating_sub(1);
    slots().1.notify_waiters();
}

fn scanner_version_cache() -> &'static Mutex<Option<(String, String)>> {
    static V: OnceLock<Mutex<Option<(String, String)>>> = OnceLock::new();
    V.get_or_init(|| Mutex::new(None))
}

async fn scanner_version(bin: &std::path::Path) -> String {
    let key = bin.display().to_string();
    if let Some((k, v)) = scanner_version_cache().lock().ok().and_then(|g| g.clone()) {
        if k == key {
            return v;
        }
    }
    let out = tokio::time::timeout(
        Duration::from_secs(20),
        super::probes::unprivileged_probe(super::probes::Probe::Version(
            super::probes::VersionTool::Scanner,
            &key,
        )),
    )
    .await;
    let v = match out {
        Ok(Ok(o)) => vulnscan::parse_version(&String::from_utf8_lossy(&o.stdout)),
        _ => String::new(),
    };
    if let Ok(mut g) = scanner_version_cache().lock() {
        *g = Some((key, v.clone()));
    }
    v
}

/// Run one scan to completion (the record is already saved as queued).
async fn execute(state: Arc<AppState>, mut rec: ScanResult) {
    let s = load_settings(&state).await;
    let vs = s.vuln_scan.clone();
    // One scan at a time, whatever `max_concurrent` says: each is memory, CPU and IO heavy.
    acquire(1).await;
    rec.summary.status = ScanStatus::Running;
    let st = store();
    let _ = st.save(&rec);
    let kind = rec.summary.kind.unwrap_or(ScanTargetKind::Docker);
    let target = rec.summary.target.clone();
    // Admission: the host decides right before the start (the scan may have queued for an hour). A refusal is a result of
    // its own ("not scanned"), never a silent skip that leaves an older good result on the page.
    let grant = tokio::task::spawn_blocking({
        let cap = vs.max_memory_mb as u64;
        move || {
            horcrux_common::helper_guard::admit(horcrux_common::helper_guard::Class::Scanner, cap)
        }
    })
    .await
    .map_err(|e| e.to_string())
    .and_then(|r| r.map_err(|e| e.to_string()));
    let grant = match grant {
        Ok(g) => g,
        Err(why) => {
            rec.summary.status = ScanStatus::Skipped;
            rec.summary.error = Some(format!("not scanned: {why}"));
            rec.summary.finished = Some(chrono::Utc::now().timestamp());
            if let Err(e) = st.save(&rec) {
                tracing::warn!("security scan {}: {e}", rec.summary.id);
            }
            tracing::warn!(
                "security scan of {} {}: {}",
                kind.label(),
                target,
                rec.summary.error.as_deref().unwrap_or_default()
            );
            release();
            st.prune(vs.keep_scans as usize);
            return;
        }
    };
    let outcome: Result<(String, Vec<horcrux_common::security::VulnFinding>), String> = async {
        let bin = scanner_bin(&s).ok_or("the scanner is not installed")?;
        let version = scanner_version(&bin).await;
        let db = vulnscan::db_dir(&vs, &data_dir());
        let _ = std::fs::create_dir_all(&db);
        if kind.is_vm() {
            // A VM is scanned from its guest agent's inventory (running) or a
            // read-only mount of its disk (stopped); `prepared` cleans up on
            // drop after the scanner has read its input.
            let vms = state.vm_manager.list_vms().await;
            let vm = vmscan::find_vm(&vms, &target)
                .ok_or_else(|| format!("VM '{target}' not found on this node"))?;
            let prepared = vmscan::prepare(&vs, vm).await?;
            let findings =
                run_scanner(&bin, &vs, &grant, kind, &target, prepared.input(), &db).await?;
            Ok((version, findings))
        } else {
            let rootfs = if kind.is_image() {
                None
            } else {
                Some(
                    vulnscan::rootfs(&vs, kind, &target)
                        .ok_or_else(|| format!("{target} has no root file system"))?,
                )
            };
            let input = match &rootfs {
                Some(p) => vulnscan::ScanInput::Dir(p),
                None => vulnscan::ScanInput::Image,
            };
            let findings = run_scanner(&bin, &vs, &grant, kind, &target, input, &db).await?;
            Ok((version, findings))
        }
    }
    .await;
    match outcome {
        Ok((version, f)) => {
            let (f, counts) = vulnscan::finish(f);
            rec.summary.scanner_version = version;
            rec.summary.status = ScanStatus::Done;
            rec.summary.counts = counts;
            rec.findings = f;
        }
        Err(e) => {
            rec.summary.status = ScanStatus::Failed;
            rec.summary.error = Some(e);
        }
    }
    rec.summary.finished = Some(chrono::Utc::now().timestamp());
    if let Err(e) = st.save(&rec) {
        tracing::warn!("security scan {}: {e}", rec.summary.id);
    }
    release();
    st.prune(vs.keep_scans as usize);
    if rec.summary.status == ScanStatus::Done {
        let c = &rec.summary.counts;
        if c.critical + c.high > 0 {
            activity::journal(
                &state,
                activity::ev(
                    "scan",
                    "scan_finding",
                    if c.critical > 0 {
                        "critical"
                    } else {
                        "warning"
                    },
                    None,
                    None,
                    format!(
                        "{} {}: {} critical, {} high vulnerabilities",
                        kind.label(),
                        rec.summary.target,
                        c.critical,
                        c.high
                    ),
                    Some(format!(
                        "Scan {} ({} with a fix)",
                        rec.summary.id, c.fixable
                    )),
                ),
            )
            .await;
        }
        if let Some(min) = vs.notify_threshold() {
            let n = rec.summary.counts.at_least(min);
            if n > 0 {
                notify(
                    &state,
                    if rec.summary.counts.critical > 0 { "critical" } else { "warning" },
                    format!(
                        "{} {}: {n} vulnerabilities at {} or above",
                        kind.label(),
                        rec.summary.target,
                        min.as_str()
                    ),
                    format!(
                        "Scan {} found {} critical, {} high, {} medium ({} with a fix). Open Security > Vulnerabilities on {}.",
                        rec.summary.id,
                        rec.summary.counts.critical,
                        rec.summary.counts.high,
                        rec.summary.counts.medium,
                        rec.summary.counts.fixable,
                        node_name()
                    ),
                )
                .await;
            }
        }
    }
}

/// Run the scanner process on one input (low priority, time-limited) and
/// parse its findings. Shared by image, container and VM scans.
async fn run_scanner(
    bin: &std::path::Path,
    vs: &horcrux_common::security::VulnScanSettings,
    grant: &horcrux_common::helper_guard::Grant,
    kind: ScanTargetKind,
    target: &str,
    input: vulnscan::ScanInput<'_>,
    db: &std::path::Path,
) -> Result<Vec<horcrux_common::security::VulnFinding>, String> {
    let (args, mut env) = vulnscan::command(vs, kind, target, input, db);
    let cap_mb = grant.limit_mb;
    // Go runtimes (grype, trivy) collect harder as they near this soft limit.
    env.push(("GOMEMLIMIT".into(), format!("{}MiB", cap_mb * 3 / 4)));
    let mut cmd = tokio::process::Command::new(bin);
    cmd.args(&args)
        .envs(env)
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true);
    // Own cgroup with a hard memory limit and no swap, low CPU and IO weight, niceness, idle IO class and oom_score_adj
    // 1000 (the kernel takes the scanner before any guest). Without a cgroup the watchdog below is the limit.
    grant.apply(cmd.as_std_mut());
    cmd.stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    let child = cmd.spawn().map_err(|e| format!("{}: {e}", bin.display()))?;
    let pid = child.id();
    let capped = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let watcher = pid.map(|pid| {
        let capped = capped.clone();
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_secs(2)).await;
                match proc_rss_mb(pid) {
                    Some(mb) if mb > cap_mb => {
                        capped.store(true, std::sync::atomic::Ordering::SeqCst);
                        // SAFETY: plain kill(2) of our own child.
                        unsafe { nix::libc::kill(pid as i32, nix::libc::SIGKILL) };
                        break;
                    }
                    Some(_) => {}
                    None => break,
                }
            }
        })
    });
    let res = tokio::time::timeout(
        Duration::from_secs(vs.timeout_secs as u64),
        child.wait_with_output(),
    )
    .await;
    if let Some(w) = watcher {
        w.abort();
    }
    if capped.load(std::sync::atomic::Ordering::SeqCst) || grant.hit_limit() {
        return Err(format!(
            "memory limit reached: the scanner needed more than {cap_mb} MB and was stopped; the host keeps the rest for its guests (limit = what the host can spare, see vuln_scan.max_memory_mb)"
        ));
    }
    let out = res
        .map_err(|_| {
            format!(
                "the scan took longer than {} s and was stopped",
                vs.timeout_secs
            )
        })?
        .map_err(|e| format!("{}: {e}", bin.display()))?;
    let stdout = String::from_utf8_lossy(&out.stdout);
    if !out.status.success() && stdout.trim().is_empty() {
        let err = String::from_utf8_lossy(&out.stderr);
        let last: Vec<&str> = err.lines().rev().take(6).collect();
        return Err(format!(
            "scanner exited with {}: {}",
            out.status,
            last.into_iter().rev().collect::<Vec<_>>().join(" | ")
        ));
    }
    vulnscan::parse_output(&vs.scanner, &stdout)
}

/// Resident set size of a process in MiB (None once it is gone).
fn proc_rss_mb(pid: u32) -> Option<u64> {
    let st = std::fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
    let kb = st
        .lines()
        .find_map(|l| l.strip_prefix("VmRSS:"))?
        .split_whitespace()
        .next()?
        .parse::<u64>()
        .ok()?;
    Some(kb / 1024)
}

pub fn node_name() -> String {
    hostname::get()
        .map(|h| h.to_string_lossy().to_string())
        .unwrap_or_else(|_| "horcrux".into())
}

/// Send a `security` event through the notification channels.
async fn notify(state: &AppState, severity: &str, title: String, body: String) {
    let msg = crate::notification_channels::Message {
        title,
        body,
        severity: severity.into(),
        event: "security".into(),
        alert: None,
    };
    if let Some(store) = state.alert_manager.channel_store() {
        store.dispatch(&msg).await;
    }
}

/// Queue a scan; returns its record (status queued).
async fn queue(
    state: &Arc<AppState>,
    kind: ScanTargetKind,
    target: &str,
    by: &str,
) -> Result<ScanSummary, ApiError> {
    let s = load_settings(state).await;
    if !s.vuln_scan.enabled {
        return Err(scanning_disabled());
    }
    if scanner_bin(&s).is_none() {
        return Err(scanner_missing(&s));
    }
    vulnscan::valid_target(kind, target).map_err(ApiError::BadRequest)?;
    if kind.is_vm() {
        // The VM must exist on this node; its disk/agent is resolved at scan
        // time (the live disk is never read).
        let vms = state.vm_manager.list_vms().await;
        if vmscan::find_vm(&vms, target).is_none() {
            return Err(ApiError::NotFound(format!("VM '{target}'")));
        }
    } else if !kind.is_image() && vulnscan::rootfs(&s.vuln_scan, kind, target).is_none() {
        return Err(ApiError::NotFound(format!(
            "{} '{target}' (no root file system found)",
            kind.label()
        )));
    }
    let rec = ScanResult {
        summary: ScanSummary {
            id: uuid::Uuid::new_v4().simple().to_string()[..16].to_string(),
            kind: Some(kind),
            target: target.to_string(),
            scanner: s.vuln_scan.scanner.clone(),
            status: ScanStatus::Queued,
            created: chrono::Utc::now().timestamp(),
            requested_by: by.to_string(),
            ..Default::default()
        },
        findings: vec![],
    };
    store().save(&rec).map_err(ApiError::Internal)?;
    let sum = rec.summary.clone();
    tokio::spawn(execute(state.clone(), rec));
    Ok(sum)
}

/// Every scannable image and container on this node.
pub async fn list_targets(state: &AppState) -> Vec<ScanTarget> {
    let s = load_settings(state).await.vuln_scan;
    let mut out = Vec::new();
    for (kind, engine) in [
        (
            ScanTargetKind::Podman,
            horcrux_helper::proto::EngineKind::Podman,
        ),
        (
            ScanTargetKind::Docker,
            horcrux_helper::proto::EngineKind::Docker,
        ),
    ] {
        // the image list of the engine (what `docker images` prints), a typed call of the helper that owns the engine's socket
        let rows = tokio::task::spawn_blocking(move || {
            horcrux_helper::client::backend()
                .call(horcrux_helper::proto::Op::Engine {
                    engine,
                    call: horcrux_helper::proto::EngineCall::ImageList {},
                })
                .ok()
        })
        .await
        .ok()
        .flatten();
        if let Some(v) = rows {
            let mut t = String::new();
            for i in v["images"].as_array().into_iter().flatten() {
                let id = i["id"].as_str().unwrap_or("");
                let tags: Vec<&str> = i["tags"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|x| x.as_str())
                    .collect();
                if tags.is_empty() {
                    t.push_str(&format!("<none>:<none> {id}\n"));
                }
                for tag in tags {
                    t.push_str(&format!("{tag} {id}\n"));
                }
            }
            out.extend(vulnscan::parse_image_list(kind, &t));
        }
    }
    out.extend(vulnscan::list_rootfs(
        ScanTargetKind::Lxc,
        std::path::Path::new(&s.lxc_path),
    ));
    out.extend(vulnscan::list_rootfs(
        ScanTargetKind::Incus,
        &std::path::Path::new(&s.incus_path).join("containers"),
    ));
    if s.vm_disk_scan || s.vm_agent_scan {
        out.extend(vmscan::vm_targets(&state.vm_manager.list_vms().await));
    }
    let latest = vulnscan::latest_by_target(&store().list());
    for t in &mut out {
        t.last_scan = latest
            .get(&(t.kind.as_str().to_string(), t.name.clone()))
            .cloned();
    }
    out
}

async fn targets(State(state): State<Arc<AppState>>) -> Json<Vec<ScanTarget>> {
    Json(list_targets(&state).await)
}

#[derive(Deserialize, Default)]
struct ScanListQ {
    kind: Option<ScanTargetKind>,
    target: Option<String>,
    limit: Option<usize>,
}

async fn list_scans(Query(q): Query<ScanListQ>) -> Json<Vec<ScanSummary>> {
    let v: Vec<ScanSummary> = store()
        .list()
        .into_iter()
        .filter(|s| q.kind.is_none() || s.kind == q.kind)
        .filter(|s| q.target.as_deref().is_none_or(|t| s.target == t))
        .take(q.limit.unwrap_or(500))
        .collect();
    Json(v)
}

fn caller(u: &Option<axum::Extension<crate::middleware::auth::AuthUser>>) -> String {
    super::system_admin::user_of(u)
}

async fn start_scan(
    State(state): State<Arc<AppState>>,
    user: Option<axum::Extension<crate::middleware::auth::AuthUser>>,
    Json(req): Json<ScanRequest>,
) -> Result<(StatusCode, Json<ScanSummary>), ApiError> {
    let s = queue(&state, req.kind, req.target.trim(), &caller(&user)).await?;
    Ok((StatusCode::ACCEPTED, Json(s)))
}

async fn scan_all(
    State(state): State<Arc<AppState>>,
    user: Option<axum::Extension<crate::middleware::auth::AuthUser>>,
) -> Result<(StatusCode, Json<Vec<ScanSummary>>), ApiError> {
    let by = caller(&user);
    let mut out = Vec::new();
    for t in list_targets(&state).await {
        out.push(queue(&state, t.kind, &t.name, &by).await?);
    }
    Ok((StatusCode::ACCEPTED, Json(out)))
}

async fn get_scan(Path(id): Path<String>) -> Result<Json<ScanResult>, ApiError> {
    store()
        .get(&id)
        .map(Json)
        .ok_or_else(|| ApiError::NotFound(format!("scan {id}")))
}

async fn delete_scan(Path(id): Path<String>) -> Result<StatusCode, ApiError> {
    match store().get(&id) {
        None => Err(ApiError::NotFound(format!("scan {id}"))),
        Some(r) if matches!(r.summary.status, ScanStatus::Queued | ScanStatus::Running) => {
            Err(ApiError::Conflict("the scan is still running".into()))
        }
        Some(_) => {
            store().delete(&id);
            Ok(StatusCode::NO_CONTENT)
        }
    }
}

// ------------------------------------------------------------ hardening

async fn facts(state: &AppState) -> hardening::Facts {
    let sshd = if which("sshd").is_some() {
        super::system_admin::helper(horcrux_helper::proto::Op::HostAdmin {
            verb: horcrux_helper::proto::HostVerb::SshdConfig,
        })
        .await
        .ok()
        .map(|o| hardening::parse_sshd_t(&super::system_admin::helper_text(&o)))
    } else {
        None
    };
    let firewall_tables = if which("nft").is_some() {
        Some(
            super::system_admin::helper(horcrux_helper::proto::Op::HostAdmin {
                verb: horcrux_helper::proto::HostVerb::NftTables,
            })
            .await
            .map(|o| {
                super::system_admin::helper_text(&o)
                    .lines()
                    .filter(|l| l.starts_with("table "))
                    .count() as u32
            })
            .unwrap_or(0),
        )
    } else {
        None
    };
    let mut time_sync = false;
    if let Some(b) = super::system_admin::host::detect_ntp() {
        for u in b.units() {
            if super::system_admin::services::is_active(u)
                .await
                .unwrap_or(false)
            {
                time_sync = true;
                break;
            }
        }
    }
    let mut programs = Vec::new();
    for r in hardening::RULES {
        if let hardening::Check::Present(n) | hardening::Check::Absent(n) = r.check {
            for p in n {
                if which(p).is_some() {
                    programs.push(p.to_string());
                }
            }
        }
    }
    let (audit_installed, auditd_running, audit_rules) = ids_api::audit_facts().await;
    let (aide_installed, integrity_active) = ids_api::integrity_facts(state).await;
    hardening::Facts {
        audit: audit_installed.then_some(auditd_running && audit_rules > 0),
        integrity: aide_installed.then_some(integrity_active),
        sshd,
        firewall_tables,
        access_log: horcrux_core::config::HorcruxConfig::load()
            .access_log
            .enabled,
        time_sync,
        programs,
    }
}

fn last_report() -> &'static Mutex<Option<HardeningReport>> {
    static R: OnceLock<Mutex<Option<HardeningReport>>> = OnceLock::new();
    R.get_or_init(|| Mutex::new(None))
}

/// Evaluate the baseline now (and remember it for the overview).
pub async fn check_now(state: &AppState) -> HardeningReport {
    let s = load_settings(state).await;
    let f = facts(state).await;
    let st = hardening::load_state(&data_dir());
    let r = hardening::evaluate(
        &s.hardening,
        &f,
        &st,
        &node_name(),
        chrono::Utc::now().timestamp(),
    );
    if let Ok(mut g) = last_report().lock() {
        *g = Some(r.clone());
    }
    r
}

async fn hardening_check(State(state): State<Arc<AppState>>) -> Json<HardeningReport> {
    Json(check_now(&state).await)
}

#[derive(Deserialize, Default)]
struct ReportQ {
    format: Option<String>,
}

async fn hardening_report(
    State(state): State<Arc<AppState>>,
    Query(q): Query<ReportQ>,
) -> impl IntoResponse {
    let r = check_now(&state).await;
    let day = chrono::Utc::now().format("%Y%m%d");
    let (ct, ext, body) = match q.format.as_deref().unwrap_or("text") {
        "html" => (
            "text/html; charset=utf-8",
            "html",
            hardening::render_html(&r),
        ),
        "json" => (
            "application/json",
            "json",
            serde_json::to_string_pretty(&r).unwrap_or_default(),
        ),
        _ => (
            "text/plain; charset=utf-8",
            "txt",
            hardening::render_text(&r),
        ),
    };
    (
        [
            (header::CONTENT_TYPE, ct.to_string()),
            (
                header::CONTENT_DISPOSITION,
                format!("attachment; filename=\"hardening-{}-{day}.{ext}\"", r.node),
            ),
        ],
        body,
    )
}

/// One change at a time: apply/revert record previous values.
fn hardening_lock() -> &'static tokio::sync::Mutex<()> {
    static L: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();
    L.get_or_init(|| tokio::sync::Mutex::new(()))
}

async fn hardening_apply(
    State(state): State<Arc<AppState>>,
    Json(req): Json<HardeningApplyRequest>,
) -> Result<Json<HardeningApplyResult>, ApiError> {
    let _g = hardening_lock().lock().await;
    let s = load_settings(&state).await;
    let r = check_now(&state).await;
    let dd = data_dir();
    let mut st = hardening::load_state(&dd);
    let res = hardening::apply(&s.hardening, &r, &req.rules, req.dry_run, &mut st);
    if !req.dry_run {
        hardening::save_state(&dd, &st).map_err(ApiError::Internal)?;
        check_now(&state).await;
    }
    Ok(Json(res))
}

async fn hardening_revert(
    State(state): State<Arc<AppState>>,
    Json(req): Json<HardeningApplyRequest>,
) -> Result<Json<HardeningApplyResult>, ApiError> {
    let _g = hardening_lock().lock().await;
    let s = load_settings(&state).await;
    let dd = data_dir();
    let mut st = hardening::load_state(&dd);
    let res = hardening::revert(&s.hardening, &req.rules, req.dry_run, &mut st);
    if !req.dry_run {
        hardening::save_state(&dd, &st).map_err(ApiError::Internal)?;
        check_now(&state).await;
    }
    Ok(Json(res))
}

// ------------------------------------------------------------ overview

async fn overview(State(state): State<Arc<AppState>>) -> Json<SecurityOverview> {
    let s = load_settings(&state).await;
    let bin = scanner_bin(&s);
    let version = match &bin {
        Some(b) => scanner_version(b).await,
        None => String::new(),
    };
    let targets = list_targets(&state).await;
    let scans = store().list();
    let mut counts = SeverityCounts::default();
    let mut scanned = 0;
    for t in &targets {
        if let Some(l) = t
            .last_scan
            .as_ref()
            .filter(|l| l.status == ScanStatus::Done)
        {
            scanned += 1;
            for sev in horcrux_common::security::Severity::ALL {
                for _ in 0..l.counts.get(sev) {
                    counts.add(sev, false);
                }
            }
            counts.fixable += l.counts.fixable;
        }
    }
    let rep = match last_report().lock().ok().and_then(|g| g.clone()) {
        Some(r) => r,
        None => check_now(&state).await,
    };
    Json(SecurityOverview {
        scanner_available: bin.is_some(),
        scanner: s.vuln_scan.scanner.clone(),
        scanner_version: version,
        scanning_enabled: s.vuln_scan.enabled,
        targets: targets.len() as u32,
        targets_scanned: scanned,
        counts,
        running_scans: scans
            .iter()
            .filter(|x| matches!(x.status, ScanStatus::Queued | ScanStatus::Running))
            .count() as u32,
        last_scan_at: scans.iter().filter_map(|x| x.finished).max(),
        hardening_score: rep.score,
        hardening_failed: rep.failed,
        hardening_manual: rep.manual,
        hardening_checked_at: Some(rep.checked_at),
        runtime_enabled: s.runtime.enabled,
        runtime_running: runtime::is_running(),
        runtime_events_24h: runtime::events_since(
            s.runtime.keep_events as usize,
            chrono::Utc::now().timestamp() - 86400,
        ),
    })
}

// ------------------------------------------------------------ schedule

/// Periodic scans and baseline checks. Due times follow the newest scan /
/// check on record, so a restart does not rescan everything at once.
pub fn spawn_scheduler(state: Arc<AppState>) {
    runtime::spawn_supervisor(state.clone());
    ids_api::spawn(state.clone());
    // Scans that a restart cut off are not running any more: say so before anything is queued.
    let cut = store().fail_interrupted();
    if cut > 0 {
        tracing::info!("security scans: {cut} scan(s) cut off by the last restart marked failed");
    }
    tokio::spawn(async move {
        // Let the node finish starting before the first look.
        tokio::time::sleep(Duration::from_secs(120)).await;
        let mut last_check: Option<i64> = None;
        let mut previous_fail: Option<Vec<String>> = None;
        let mut last_host: Option<i64> = None;
        loop {
            let s = load_settings(&state).await;
            let now = chrono::Utc::now().timestamp();
            let vs = &s.vuln_scan;
            if vs.enabled && vs.schedule_hours > 0 && scanner_bin(&s).is_some() {
                let period = vs.schedule_hours as i64 * 3600;
                for t in list_targets(&state).await {
                    if !vs.schedule_kinds.contains(&t.kind) {
                        continue;
                    }
                    // A scan that was not started for lack of memory is tried again within the hour, not a day later.
                    let due = t.last_scan.as_ref().is_none_or(|l| {
                        let wait = if l.status == ScanStatus::Skipped {
                            period.min(3600)
                        } else {
                            period
                        };
                        now - l.created >= wait
                    });
                    let busy = store().list().iter().any(|x| {
                        x.target == t.name
                            && x.kind == Some(t.kind)
                            && matches!(x.status, ScanStatus::Queued | ScanStatus::Running)
                    });
                    if due && !busy {
                        let _ = queue(&state, t.kind, &t.name, "scheduler").await;
                    }
                }
            }
            let hc = &s.host_cve;
            if hc.enabled
                && hc.schedule_hours > 0
                && last_host.is_none_or(|l| now - l >= hc.schedule_hours as i64 * 3600)
            {
                let r = host_check_now(&state).await;
                last_host = Some(now);
                if r.supported {
                    let ids: Vec<String> = r.advisories.iter().map(|a| a.id.clone()).collect();
                    if let Some(seen) = load_seen() {
                        let new: Vec<&HostAdvisory> = r
                            .advisories
                            .iter()
                            .filter(|a| !seen.contains(&a.id))
                            .collect();
                        if hc.notify_on_new && !new.is_empty() {
                            let worst = if new.iter().any(|a| a.severity == "high") {
                                "critical"
                            } else {
                                "warning"
                            };
                            notify(
                                &state,
                                worst,
                                format!(
                                    "{} new security advisor{} affect{} {}",
                                    new.len(),
                                    if new.len() == 1 { "y" } else { "ies" },
                                    if new.len() == 1 { "s" } else { "" },
                                    r.node
                                ),
                                format!(
                                    "{}. Update with: {}. Details: Security > Overview.",
                                    new.iter()
                                        .map(|a| format!(
                                            "{} ({})",
                                            a.id,
                                            a.packages
                                                .iter()
                                                .map(|p| p.package.as_str())
                                                .collect::<Vec<_>>()
                                                .join(", ")
                                        ))
                                        .collect::<Vec<_>>()
                                        .join("; "),
                                    r.update_command
                                ),
                            )
                            .await;
                        }
                    }
                    save_seen(&ids);
                }
            }
            let h = &s.hardening;
            if h.schedule_hours > 0
                && last_check.is_none_or(|l| now - l >= h.schedule_hours as i64 * 3600)
            {
                let r = check_now(&state).await;
                last_check = Some(now);
                let failing: Vec<String> = r
                    .rules
                    .iter()
                    .filter(|x| matches!(x.status, RuleStatus::Fail))
                    .map(|x| x.id.clone())
                    .collect();
                if let Some(prev) = &previous_fail {
                    let new: Vec<&String> = failing.iter().filter(|x| !prev.contains(x)).collect();
                    if !new.is_empty() {
                        activity::journal(
                            &state,
                            activity::ev(
                                "hardening",
                                "hardening_regression",
                                "warning",
                                None,
                                None,
                                format!(
                                    "Hardening drift on {}: {} rule(s) now failing",
                                    r.node,
                                    new.len()
                                ),
                                Some(
                                    new.iter()
                                        .map(|s| s.as_str())
                                        .collect::<Vec<_>>()
                                        .join(", "),
                                ),
                            ),
                        )
                        .await;
                    }
                    if h.notify_on_regression && !new.is_empty() {
                        notify(
                            &state,
                            "warning",
                            format!(
                                "Hardening regression on {}: {} rule(s) now failing",
                                r.node,
                                new.len()
                            ),
                            format!(
                                "Newly failing: {}. Score {:.1}%. Open Security > Hardening.",
                                new.iter()
                                    .map(|s| s.as_str())
                                    .collect::<Vec<_>>()
                                    .join(", "),
                                r.score
                            ),
                        )
                        .await;
                    }
                }
                previous_fail = Some(failing);
            }
            tokio::time::sleep(Duration::from_secs(300)).await;
        }
    });
}

#[cfg(test)]
mod memory_limit_tests {
    use super::*;
    use horcrux_common::helper_guard::{admit_with, Class, HostMem};
    use std::os::unix::fs::PermissionsExt;

    /// Real effect, needs a cgroup v2 root this process may write to (`ci/cgroup-limit-e2e.sh` provides one in a capped
    /// container): a scanner that eats memory without end is stopped at its limit, the scan fails with a clear message, and a
    /// stand-in guest process next to it lives. Run with `--ignored`.
    #[tokio::test]
    #[ignore = "needs a writable cgroup v2 root: run by ci/cgroup-limit-e2e.sh"]
    async fn scanner_bigger_than_its_limit_fails_cleanly_and_the_guest_lives() {
        let root = std::path::PathBuf::from(
            std::env::var("HX_CGROUP_ROOT").unwrap_or_else(|_| "/sys/fs/cgroup".into()),
        );
        let dir = tempfile::tempdir().unwrap();
        let fake = dir.path().join("grype");
        // `tail /dev/zero` grows without end (no newline in /dev/zero): the worst scanner.
        std::fs::write(&fake, "#!/bin/sh\nexec tail /dev/zero\n").unwrap();
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
        let host = HostMem {
            total_mb: 31510,
            available_mb: 20_000,
            swap_total_mb: 0,
            swap_free_mb: 0,
            psi_some_avg10: None,
        };
        let grant = admit_with(&root, &host, Class::Scanner, 768).unwrap();
        assert_eq!(grant.limit_mb, 768);
        assert!(
            grant.cgroup().is_some(),
            "no cgroup: the test harness gives no writable cgroup v2 root"
        );
        // The guest stand-in: lives outside the helper cgroup.
        let mut guest = std::process::Command::new("sleep")
            .arg("300")
            .spawn()
            .unwrap();
        let vs = horcrux_common::security::VulnScanSettings::default();
        let started = std::time::Instant::now();
        let res = run_scanner(
            &fake,
            &vs,
            &grant,
            ScanTargetKind::Lxc,
            "big",
            vulnscan::ScanInput::Dir(dir.path()),
            dir.path(),
        )
        .await;
        let err = res.expect_err("the runaway scanner must fail");
        assert!(err.starts_with("memory limit reached"), "{err}");
        assert!(err.contains("768 MB"), "{err}");
        assert!(
            started.elapsed() < Duration::from_secs(60),
            "stopped quickly, not after the 30 min timeout"
        );
        assert!(
            guest.try_wait().unwrap().is_none(),
            "the guest stand-in must still run"
        );
        // The kernel never let the class cgroup pass its limit (+ a little for the page cache of the binary).
        let peak: u64 = std::fs::read_to_string(grant.cgroup().unwrap().join("memory.peak"))
            .map(|t| t.trim().parse().unwrap_or(0))
            .unwrap_or(0);
        assert!(peak <= 830 * 1024 * 1024, "peak {peak}");
        let _ = guest.kill();
        let _ = guest.wait();
    }
}
