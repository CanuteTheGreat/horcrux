//! Update tracks and update policy of this node (docs/UPDATE-POLICY.md): which builds it follows (Stable / Testing / Daily) and what may
//! be installed (None / In-series / All). The setting lives in the database (`horcrux_core::update_policy`); the tracks a machine can
//! really follow, the Portage mask and the status come from `horcrux-update-policy` (sys-apps/horcrux-autoupdate).
//!
//! * `GET  /api/system/updates/policy`   the setting (+ who changed it last)
//! * `PUT  /api/system/updates/policy`   `{track?, updates?}`: admin (Sys.Modify), logged; a track that has no build is refused
//! * `GET  /api/system/updates/status`   policy, the available tracks with newest version and date, installed build and series, notes,
//!   last check / result / next run, reboot needed, history of changes
//! * `POST /api/ha/peer/update/state`    for other cluster nodes: this node's version and whether it is updating (the cluster gate)
//!
//! Without the web service the same works locally, as root: `horcrux-api update-policy show|set` (`horcrux updates ...`).
//! `HORCRUX_SYSROOT` / `HORCRUX_DATA_DIR` move the files under a scratch root for tests.
use super::{helper, rooted, user_of, which};
use crate::error::ApiError;
use crate::handlers::tasks;
use crate::AppState;
use axum::{extract::State, routing::get, routing::post, Extension, Json, Router};
use horcrux_core::db::config_store::ConfigStore;
use horcrux_core::update_policy as up;
use horcrux_helper::proto::{Op, UpdateEngineVerb, UpdateMode, UpdateSetting, UpdateTrack};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::Arc;

type AuthExt = Option<Extension<crate::middleware::auth::AuthUser>>;

pub fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route(
            "/api/system/updates/policy",
            get(get_policy).put(put_policy),
        )
        .route("/api/system/updates/status", get(get_status))
        .route("/api/ha/peer/update/state", post(peer_state))
}

const LOG_KIND: &str = "update_policy_log";

fn conf_texts() -> Vec<String> {
    let main = rooted("/etc/horcrux/autoupdate.conf");
    let mut files = vec![main.clone()];
    let mut dropins: Vec<PathBuf> = std::fs::read_dir(format!("{}.d", main.display()))
        .map(|d| {
            d.filter_map(|e| e.ok())
                .map(|e| e.path())
                .filter(|p| p.extension().is_some_and(|x| x == "conf"))
                .collect()
        })
        .unwrap_or_default();
    dropins.sort();
    files.extend(dropins);
    files
        .iter()
        .filter_map(|p| std::fs::read_to_string(p).ok())
        .collect()
}

fn now() -> i64 {
    chrono::Utc::now().timestamp()
}

#[derive(Debug, Serialize, Deserialize)]
struct Change {
    at: i64,
    by: String,
    from: String,
    to: String,
    via: String,
}

/// The words of an API error (`ApiError` has no Display).
fn msg(e: &ApiError) -> String {
    match e {
        ApiError::Internal(s)
        | ApiError::NotFound(s)
        | ApiError::Forbidden(s)
        | ApiError::BadRequest(s)
        | ApiError::Conflict(s)
        | ApiError::ValidationError(s)
        | ApiError::ServiceUnavailable(s)
        | ApiError::RateLimited(s) => s.clone(),
        ApiError::NotAvailable { message, .. } => message.clone(),
        ApiError::AuthenticationFailed => "authentication failed".into(),
    }
}

fn describe(p: &up::UpdatePolicy) -> String {
    format!("track {}, updates {}", p.track.as_str(), p.updates.as_str())
}

/// The stored setting, created from the old conf keys when there is none yet, and with a hand edit of those keys imported.
pub async fn load(db: &horcrux_core::db::Database) -> Result<up::UpdatePolicy, String> {
    let store = ConfigStore::new(db);
    let seen = up::conf_keys(&conf_texts());
    let stored: Option<up::UpdatePolicy> = store
        .load::<up::UpdatePolicy>(up::KIND)
        .await
        .map_err(|e| e.to_string())?
        .into_iter()
        .map(|(_, v)| v)
        .next();
    match stored {
        None => {
            let p = up::migrate_from_conf(&seen, now());
            store
                .put(up::KIND, up::ID, &p)
                .await
                .map_err(|e| e.to_string())?;
            log_change(&store, "autoupdate.conf", "(none stored)", &p, "migration").await;
            Ok(p)
        }
        Some(s) => {
            let (p, said) = up::reconcile(s.clone(), &seen, now());
            if let Some(said) = said {
                store
                    .put(up::KIND, up::ID, &p)
                    .await
                    .map_err(|e| e.to_string())?;
                if p.track != s.track || p.updates != s.updates {
                    log_change(&store, "autoupdate.conf", &describe(&s), &p, &said).await;
                }
            }
            Ok(p)
        }
    }
}

async fn log_change(store: &ConfigStore, by: &str, from: &str, to: &up::UpdatePolicy, via: &str) {
    let at = now();
    let c = Change {
        at,
        by: by.into(),
        from: from.into(),
        to: describe(to),
        via: via.into(),
    };
    let _ = store
        .put(LOG_KIND, &format!("{at:012}-{:020}", rand_suffix()), &c)
        .await;
    horcrux_common::host_info::syslog(
        libc::LOG_NOTICE,
        &format!(
            "horcrux-update-policy: {by}: {} -> {} ({via})",
            c.from, c.to
        ),
    );
}

/// Unique within the process even for two changes in the same second (the history id is "<seconds>-<this>").
fn rand_suffix() -> u64 {
    static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        // temp-name-ok: a history key (seconds-counter) kept in the database, unique inside the one API process by the counter; not a file name
        .map(|d| d.subsec_nanos() as u64)
        .unwrap_or(0);
    (nanos << 16) | (N.fetch_add(1, std::sync::atomic::Ordering::Relaxed) & 0xffff)
}

async fn history(db: &horcrux_core::db::Database) -> Vec<Change> {
    let mut v: Vec<(String, Change)> = ConfigStore::new(db)
        .load(LOG_KIND)
        .await
        .unwrap_or_default();
    v.sort_by(|a, b| b.0.cmp(&a.0));
    v.into_iter().take(10).map(|(_, c)| c).collect()
}

/// Run the engine (`horcrux-update-policy`) through the helper's `update_engine` operation (the Portage mask it writes is root's);
/// None when it is not installed.
async fn engine(verb: UpdateEngineVerb) -> Option<Result<String, String>> {
    engine_with(verb, None).await
}

/// Like `engine`, handing it the setting just read, so it never has to open the database a second time (and cannot use an older copy).
async fn engine_with(
    verb: UpdateEngineVerb,
    policy: Option<&up::UpdatePolicy>,
) -> Option<Result<String, String>> {
    if std::env::var_os("HX_UP_TOOL").is_none() && which("horcrux-update-policy").is_none() {
        return None;
    }
    let setting = policy.map(|p| UpdateSetting {
        track: match p.track {
            up::Track::Stable => UpdateTrack::Stable,
            up::Track::Testing => UpdateTrack::Testing,
            up::Track::Daily => UpdateTrack::Daily,
        },
        updates: match p.updates {
            up::Updates::None => UpdateMode::None,
            up::Updates::InSeries => UpdateMode::InSeries,
            up::Updates::All => UpdateMode::All,
        },
        source: p.source.clone(),
        updated_at: p.updated_at,
        updated_by: p.updated_by.clone(),
    });
    Some(match helper(Op::UpdateEngine { verb, setting }).await {
        Ok(v) => {
            let (out, err) = (
                v["stdout"].as_str().unwrap_or_default(),
                v["stderr"].as_str().unwrap_or_default(),
            );
            if v["ok"].as_bool() == Some(true) {
                Ok(out.to_string())
            } else {
                Err(format!("{out}{err}"))
            }
        }
        Err(e) => Err(e),
    })
}

async fn available_tracks() -> Option<Vec<Value>> {
    let out = engine(UpdateEngineVerb::Tracks).await?.ok()?;
    serde_json::from_str(&out).ok()
}

#[derive(Debug, Deserialize, Default)]
pub struct SetReq {
    pub track: Option<String>,
    pub updates: Option<String>,
}

/// Validate and store a change; also used by the local command. Returns the new setting and what the Portage mask did.
pub async fn set(
    db: &horcrux_core::db::Database,
    req: &SetReq,
    by: &str,
    via: &str,
) -> Result<(up::UpdatePolicy, String), ApiError> {
    let old = load(db).await.map_err(ApiError::Internal)?;
    let mut p = old.clone();
    if let Some(t) = &req.track {
        p.track = up::Track::parse(t).map_err(ApiError::ValidationError)?;
        // never an empty track: only a track that has a build is accepted (the engine reads the synced overlay); without the engine
        // (a node that does not use Portage) there is nothing to check against
        if p.track != old.track {
            if let Some(tracks) = available_tracks().await {
                let ok = tracks
                    .iter()
                    .any(|x| x["track"] == p.track.as_str() && x["available"] == true);
                if !ok {
                    let what = match p.track {
                        up::Track::Stable => "Stable has no release yet",
                        up::Track::Testing => "Testing has no release candidate yet",
                        up::Track::Daily => "Daily has no build for this machine",
                    };
                    return Err(ApiError::ValidationError(format!(
                        "{what}. It is offered as soon as the first one exists."
                    )));
                }
            }
        }
    }
    if let Some(u) = &req.updates {
        p.updates = up::Updates::parse(u).map_err(ApiError::ValidationError)?;
    }
    if p.track == old.track && p.updates == old.updates {
        return Ok((old, "unchanged".into()));
    }
    p.source = "user".into();
    p.updated_at = now();
    p.updated_by = by.into();
    let store = ConfigStore::new(db);
    store
        .put(up::KIND, up::ID, &p)
        .await
        .map_err(|e| ApiError::Internal(e.to_string()))?;
    log_change(&store, by, &describe(&old), &p, via).await;
    // the policy must hold in Portage itself: write the mask now, not at the next run
    let applied = match engine_with(UpdateEngineVerb::Apply, Some(&p)).await {
        None => "no policy tool installed".to_string(),
        Some(Ok(s)) => s.trim().to_string(),
        Some(Err(e)) => format!("the Portage mask could not be written: {}", e.trim()),
    };
    Ok((p, applied))
}

#[derive(Serialize)]
struct PolicyView {
    track: up::Track,
    updates: up::Updates,
    source: String,
    updated_at: i64,
    updated_by: String,
}

fn view(p: &up::UpdatePolicy) -> PolicyView {
    PolicyView {
        track: p.track,
        updates: p.updates,
        source: p.source.clone(),
        updated_at: p.updated_at,
        updated_by: p.updated_by.clone(),
    }
}

async fn get_policy(State(state): State<Arc<AppState>>) -> Result<Json<Value>, ApiError> {
    let p = load(&state.database).await.map_err(ApiError::Internal)?;
    Ok(Json(serde_json::to_value(view(&p)).unwrap_or_default()))
}

async fn put_policy(
    State(state): State<Arc<AppState>>,
    u: AuthExt,
    Json(req): Json<SetReq>,
) -> Result<Json<Value>, ApiError> {
    let by = user_of(&u);
    let r = set(&state.database, &req, &by, "api").await;
    let (p, applied) = match &r {
        Ok(x) => x.clone(),
        Err(e) => {
            tasks::record_done("update-policy", "updates", &by, &Err(msg(e)));
            return Err(match r {
                Err(e) => e,
                Ok(_) => unreachable!(),
            });
        }
    };
    tasks::record_done(
        "update-policy",
        "updates",
        &by,
        &Ok(format!("{}; {applied}", describe(&p))),
    );
    state
        .audit_logger
        .log(crate::audit::AuditEvent {
            timestamp: chrono::Utc::now(),
            event_type: crate::audit::AuditEventType::ConfigChanged,
            severity: crate::audit::AuditSeverity::Info,
            user: Some(by),
            source_ip: None,
            resource: Some("updates".into()),
            action: "update policy changed".into(),
            result: crate::audit::AuditResult::Success,
            session_id: None,
            details: Some(describe(&p)),
        })
        .await;
    let mut v = serde_json::to_value(view(&p)).unwrap_or_default();
    v["mask"] = json!(applied);
    Ok(Json(v))
}

async fn get_status(State(state): State<Arc<AppState>>) -> Result<Json<Value>, ApiError> {
    let p = load(&state.database).await.map_err(ApiError::Internal)?;
    let Some(out) = engine_with(UpdateEngineVerb::Status, Some(&p)).await else {
        return Err(ApiError::NotAvailable {
            reason: "update-policy-missing",
            message: "This node does not have the update policy tool, so tracks and versions cannot be shown.".into(),
            hint: "It ships with sys-apps/horcrux-autoupdate on Gentoo-based Horcrux installs.".into(),
        });
    };
    let mut v: Value = out
        .map_err(ApiError::Internal)
        .and_then(|s| serde_json::from_str(&s).map_err(|e| ApiError::Internal(e.to_string())))?;
    v["policy"] = serde_json::to_value(view(&p)).unwrap_or_default();
    v["history"] = serde_json::to_value(history(&state.database).await).unwrap_or_default();
    Ok(Json(v))
}

// ------------------------------------------------------------------ cluster: this node's state for the gate of the others

fn installed_version() -> Option<String> {
    let dir = rooted("/var/db/pkg/app-emulation");
    let mut best: Option<String> = None;
    for e in std::fs::read_dir(dir).ok()?.flatten() {
        let n = e.file_name().to_string_lossy().to_string();
        if let Some(v) = n.strip_prefix("horcrux-bin-") {
            if v.chars().next().is_some_and(|c| c.is_ascii_digit())
                && best.as_deref().is_none_or(|b| v > b)
            {
                best = Some(v.to_string());
            }
        }
    }
    best
}

/// What a peer needs to decide whether it may update now (the engine's `gate`).
pub fn local_state() -> Value {
    let st: Value = std::fs::read_to_string(
        std::env::var("HX_AU_STATE").unwrap_or_else(|_| "/var/lib/horcrux-autoupdate".into())
            + "/status.json",
    )
    .ok()
    .and_then(|s| serde_json::from_str(&s).ok())
    .unwrap_or(Value::Null);
    json!({
        "version": installed_version(),
        "updating": st["result"] == "running",
        "last_result": st["result"],
        "finished": st["finished"],
    })
}

async fn peer_state(u: AuthExt) -> Result<Json<Value>, ApiError> {
    match &u {
        Some(Extension(x)) if x.role == crate::middleware::auth::CLUSTER_HA_ROLE => {
            Ok(Json(local_state()))
        }
        _ => Err(ApiError::Forbidden(
            "this route is only for other cluster nodes".into(),
        )),
    }
}

/// Every minute: ask the other cluster nodes for their state and keep the answer where the root-run updater can read it
/// (`/var/lib/horcrux/update-peers.json`). A single node removes the file. The updater treats a stale file as "cannot be checked".
#[cfg(feature = "cluster")]
pub fn spawn_peer_poll(state: Arc<AppState>) {
    tokio::spawn(async move {
        let path = super::data_dir().join("update-peers.json");
        loop {
            tokio::time::sleep(std::time::Duration::from_secs(60)).await;
            let local = state
                .cluster_manager
                .get_local_node_name()
                .await
                .unwrap_or_default();
            let nodes = state.cluster_manager.list_nodes().await;
            let others: Vec<_> = nodes
                .into_iter()
                .filter(|n| n.name != local && !n.is_local)
                .collect();
            if others.is_empty() {
                let _ = std::fs::remove_file(&path);
                continue;
            }
            let mut out = Vec::new();
            for n in others {
                let online = n.status == crate::cluster::node::NodeStatus::Online;
                let mut e = json!({"name": n.name, "online": online});
                if online {
                    match crate::handlers::peer::call_peer::<_, Value>(
                        &state,
                        &n,
                        "/api/ha/peer/update/state",
                        &json!({}),
                    )
                    .await
                    {
                        Ok(s) => {
                            if let Some(o) = e.as_object_mut() {
                                if let Some(m) = s.as_object() {
                                    o.extend(m.clone());
                                }
                            }
                        }
                        Err(_) => e["online"] = json!(false),
                    }
                }
                out.push(e);
            }
            let tmp = path.with_extension("json.new");
            if std::fs::write(&tmp, json!({"at": now(), "nodes": out}).to_string()).is_ok() {
                let _ = std::fs::rename(&tmp, &path);
            }
        }
    });
}

// ------------------------------------------------------------------ local command: works without the web service

pub const CLI_USAGE: &str = "horcrux-api update-policy show [--json] | set [--track stable|testing|daily] [--updates none|in-series|all] [--json]";

/// `horcrux-api update-policy ...` (root; `horcrux updates` runs it). Exit code 0 ok, 1 refused, 2 usage.
pub async fn cli_main(args: &[String]) -> i32 {
    let json_out = args.iter().any(|a| a == "--json");
    let Some(cmd) = args.first().map(String::as_str) else {
        eprintln!("usage: {CLI_USAGE}");
        return 2;
    };
    if !matches!(cmd, "show" | "set") {
        eprintln!("usage: {CLI_USAGE}");
        return 2;
    }
    let cfg = horcrux_core::config::HorcruxConfig::load();
    let db = match horcrux_core::db::Database::new(&cfg.database.url).await {
        Ok(d) => d,
        Err(e) => {
            eprintln!("horcrux-api update-policy: cannot open the database: {e}");
            return 1;
        }
    };
    if let Err(e) = db.migrate().await {
        eprintln!("horcrux-api update-policy: {e}");
        return 1;
    }
    let by = std::env::var("SUDO_USER").unwrap_or_else(|_| "root".into());
    let (p, note) = if cmd == "set" {
        let mut req = SetReq::default();
        let mut i = 1;
        while i < args.len() {
            match args[i].as_str() {
                "--track" if i + 1 < args.len() => {
                    req.track = Some(args[i + 1].clone());
                    i += 1;
                }
                "--updates" if i + 1 < args.len() => {
                    req.updates = Some(args[i + 1].clone());
                    i += 1;
                }
                "--json" => {}
                o => {
                    eprintln!("horcrux-api update-policy: unexpected {o:?}\nusage: {CLI_USAGE}");
                    return 2;
                }
            }
            i += 1;
        }
        if req.track.is_none() && req.updates.is_none() {
            eprintln!("usage: {CLI_USAGE}");
            return 2;
        }
        match set(&db, &req, &by, "cli").await {
            Ok(x) => x,
            Err(e) => {
                eprintln!("horcrux-api update-policy: {}", msg(&e));
                return 1;
            }
        }
    } else {
        match load(&db).await {
            Ok(p) => (p, String::new()),
            Err(e) => {
                eprintln!("horcrux-api update-policy: {e}");
                return 1;
            }
        }
    };
    if json_out {
        let mut v = serde_json::to_value(view(&p)).unwrap_or_default();
        if !note.is_empty() {
            v["mask"] = json!(note);
        }
        println!("{v}");
    } else {
        println!(
            "track: {}\nupdates: {}",
            p.track.as_str(),
            p.updates.as_str()
        );
        if !note.is_empty() {
            println!("{note}");
        }
    }
    0
}
