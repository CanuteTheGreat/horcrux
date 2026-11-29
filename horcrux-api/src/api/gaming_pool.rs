//! Gaming pool: GPU adverts, per-user VMs from templates, sessions with a
//! queue, idle timeout and quotas, and the stream endpoint that follows the
//! VM (docs/design/gaming-vm.md section 11, "Phase 5 as built").
//!
//! * `GET|PUT /api/gaming/pool/settings`   pool settings (Sys.Audit / Sys.Modify)
//! * `GET /api/gaming/pool/gpus`           every node's GPUs: model, VRAM, outputs, free/held
//! * `GET /api/gaming/pool/admin`          admin view: GPUs, sessions, queue, usage per user
//! * `GET|POST /api/gaming/pool/templates`, `DELETE .../templates/:id`
//! * `GET /api/gaming/pool/me`             the caller's sessions, usage and quota
//! * `POST /api/gaming/pool/sessions {template}`  play (queued when no GPU is free)
//! * `GET|DELETE /api/gaming/pool/sessions/:id`, `GET .../sessions/:id/endpoint`
//! * `GET /api/gaming/endpoint/:vm`        where the VM's console is now (VM.Console)
//!
//! In a cluster the scheduler runs on the leader (lowest-named online node,
//! like HA recovery); other nodes forward changes to it, report their
//! running VMs, held GPUs and console activity, and receive the session book
//! back, so any node can answer reads and the next leader has the book.
//! A standalone node is its own leader. Everything is a setting
//! ([`GpuPoolSettings`], declarative section `gaming_pool`).
use crate::error::ApiError;
use crate::middleware::auth::AuthUser;
use crate::AppState;
use axum::{
    extract::{Path, State},
    routing::{delete, get, post},
    Extension, Json, Router,
};
use horcrux_common::gpu_pool::{
    AdminView, Endpoint, GamingSession, GamingTemplate, GpuAdvert, GpuPoolSettings, GpuRow,
    GpuWant, MeView, NodeGpus, SessionState, SessionStop, SessionView, TemplateBody, UserRow,
    UserVm,
};
use horcrux_common::{HostPciKind, VmConfig};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use crate::cluster::gaming_sessions::{PoolBook, Refusal};
use crate::cluster::gpu_pool::{self as placement, PlacePolicy};

const STORE_KIND: &str = "gaming_pool";
const STORE_ID: &str = "pool";
/// Role the pool grants the user on their own VM: view and console, no power
/// buttons (the pool owns start and stop).
const USER_ROLE: &str = "GamingUser";

// ------------------------------------------------------------------ state

/// What every node holds and the leader replicates.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Snapshot {
    pub book: PoolBook,
    pub settings: GpuPoolSettings,
}

struct Pool {
    snap: Snapshot,
    loaded: bool,
    saved_version: u64,
}

fn pool() -> &'static tokio::sync::Mutex<Pool> {
    static P: OnceLock<tokio::sync::Mutex<Pool>> = OnceLock::new();
    P.get_or_init(|| {
        tokio::sync::Mutex::new(Pool {
            snap: Snapshot::default(),
            loaded: false,
            saved_version: 0,
        })
    })
}

fn store(state: &AppState) -> crate::db::config_store::ConfigStore {
    crate::db::config_store::ConfigStore::new(&state.database)
}

/// Run `f` on the pool snapshot (loaded from the database on first use) and
/// save it when it changed.
async fn with_pool<R>(state: &AppState, f: impl FnOnce(&mut Snapshot) -> R) -> R {
    let mut p = pool().lock().await;
    if !p.loaded {
        if let Ok(v) = store(state).load_values::<Snapshot>(STORE_KIND).await {
            if let Some(s) = v.into_iter().next() {
                p.snap = s;
            }
        }
        p.saved_version = p.snap.book.version;
        p.loaded = true;
    }
    let r = f(&mut p.snap);
    if p.snap.book.version != p.saved_version {
        p.saved_version = p.snap.book.version;
        let s = p.snap.clone();
        drop(p);
        if let Err(e) = store(state).put(STORE_KIND, STORE_ID, &s).await {
            tracing::error!("gaming pool: could not save the session book: {e}");
        }
    }
    r
}

pub async fn load_settings(state: &AppState) -> GpuPoolSettings {
    with_pool(state, |s| s.settings.clone()).await
}

/// Store new pool settings (API and declarative apply). In a cluster the
/// leader owns them and replicates them with the session book.
pub async fn set_settings(state: &AppState, s: GpuPoolSettings) -> Result<(), String> {
    s.validate()?;
    with_pool(state, |p| {
        if p.settings != s {
            p.settings = s;
            p.book.bump();
        }
    })
    .await;
    Ok(())
}

fn now() -> i64 {
    chrono::Utc::now().timestamp()
}

// ---------------------------------------------------------- cluster views

struct View {
    local: String,
    nodes: Vec<crate::cluster::node::Node>,
    online: Vec<String>,
}

impl View {
    fn leader(&self) -> &str {
        self.online
            .iter()
            .min()
            .map(|s| s.as_str())
            .unwrap_or(self.local.as_str())
    }
    fn is_leader(&self) -> bool {
        self.leader() == self.local
    }
    fn clustered(&self) -> bool {
        self.nodes.len() > 1
    }
}

async fn view(state: &AppState) -> View {
    let local = state
        .cluster_manager
        .get_local_node_name()
        .await
        .unwrap_or_default();
    let nodes = state.cluster_manager.list_nodes_with_local().await;
    let mut online: Vec<String> = nodes
        .iter()
        .filter(|n| {
            n.is_local || n.name == local || n.status == crate::cluster::node::NodeStatus::Online
        })
        .map(|n| n.name.clone())
        .collect();
    if online.is_empty() {
        online.push(local.clone());
    }
    View {
        local,
        nodes,
        online,
    }
}

/// Every node's GPUs. The local node is read live; peers report theirs with
/// their usage heartbeat.
async fn cluster_gpus(v: &View) -> Vec<NodeGpus> {
    let local_gpus = tokio::task::spawn_blocking(crate::cluster::gpu_pool::local_gpus)
        .await
        .unwrap_or_default();
    v.nodes
        .iter()
        .map(|n| {
            let is_local = n.is_local || n.name == v.local;
            NodeGpus {
                node: n.name.clone(),
                online: v.online.contains(&n.name),
                gpus: if is_local {
                    local_gpus.clone()
                } else {
                    n.gpus.clone()
                },
            }
        })
        .collect()
}

fn policy_of(st: &GpuPoolSettings) -> PlacePolicy {
    PlacePolicy {
        compat: st.compat,
        min_vram_mb: st.min_vram_mb,
        offer_single_gpu: st.offer_single_gpu_nodes,
    }
}

/// GPU names of a session's `gpu` field (`addr,addr`).
fn gpu_list(s: &GamingSession) -> Vec<String> {
    s.gpu
        .as_deref()
        .map(|g| g.split(',').map(|x| x.to_string()).collect())
        .unwrap_or_default()
}

/// Mark the cards reserved by sessions that started but whose VM the node has
/// not reported holding yet.
fn reserve(gpus: &mut [NodeGpus], book: &PoolBook) {
    for s in book.sessions.iter().filter(|s| s.holds_gpu()) {
        let Some(node) = s.node.as_deref() else {
            continue;
        };
        let list = gpu_list(s);
        for n in gpus.iter_mut().filter(|n| n.node == node) {
            for g in n.gpus.iter_mut() {
                if list.iter().any(|a| a.eq_ignore_ascii_case(&g.address)) && g.used_by.is_none() {
                    g.used_by = Some(s.vm_id.clone());
                }
            }
        }
    }
}

// ----------------------------------------------------------------- reports

/// What a node tells the leader every tick.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Report {
    pub node: String,
    /// VMs whose QEMU runs on the node.
    pub running: Vec<String>,
    /// PCI address -> VM holding it.
    pub held: HashMap<String, String>,
    /// VM -> console input counter.
    pub activity: HashMap<String, u64>,
}

struct Seen {
    at: Instant,
    report: Report,
}

fn reports() -> &'static Mutex<HashMap<String, Seen>> {
    static R: OnceLock<Mutex<HashMap<String, Seen>>> = OnceLock::new();
    R.get_or_init(|| Mutex::new(HashMap::new()))
}

fn remember_report(r: Report) {
    if let Ok(mut m) = reports().lock() {
        m.insert(
            r.node.clone(),
            Seen {
                at: Instant::now(),
                report: r,
            },
        );
    }
}

fn fresh_reports(max_age: Duration) -> Vec<Report> {
    reports()
        .lock()
        .map(|m| {
            m.values()
                .filter(|s| s.at.elapsed() <= max_age)
                .map(|s| s.report.clone())
                .collect()
        })
        .unwrap_or_default()
}

/// This node's report; also refreshes the held-GPU map the heartbeat uses.
async fn local_report(state: &AppState, node: &str) -> Report {
    let mut rep = Report {
        node: node.to_string(),
        ..Default::default()
    };
    for vm in state.vm_manager.list_vms().await {
        if !crate::vm::qemu::QemuManager::process_running(&vm.id) {
            continue;
        }
        rep.running.push(vm.id.clone());
        for d in &vm.hardware.hostpci {
            if let Ok(HostPciKind::Pci(a)) = d.kind() {
                rep.held.insert(a, vm.id.clone());
            }
        }
        rep.activity
            .insert(vm.id.clone(), console_input(&vm.id).await);
    }
    crate::cluster::gpu_pool::set_held(rep.held.clone());
    rep
}

/// Keyboard, pointer and pad events the VM's console viewers sent.
async fn console_input(vm_id: &str) -> u64 {
    crate::api::hx_console::console_input_events(vm_id).await
}

// ---------------------------------------------------------------- peer API

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Call {
    Request {
        user: String,
        groups: Vec<String>,
        template: String,
    },
    End {
        id: String,
        reason: String,
    },
    PutTemplate {
        template: GamingTemplate,
    },
    DeleteTemplate {
        id: String,
    },
    PutSettings {
        settings: GpuPoolSettings,
    },
}

#[derive(Debug, Serialize, Deserialize)]
pub struct StartRequest {
    pub replica: crate::api::ha_loop::HaReplica,
    pub seq: u64,
    pub session: String,
    pub from: String,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct StopRequest {
    pub vm_id: String,
    pub stop: SessionStop,
    pub grace_secs: u64,
}

pub fn peer_routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/ha/peer/gaming/call", post(peer_call))
        .route("/api/ha/peer/gaming/report", post(peer_report))
        .route("/api/ha/peer/gaming/book", post(peer_book))
        .route("/api/ha/peer/gaming/start", post(peer_start))
        .route("/api/ha/peer/gaming/stop", post(peer_stop))
}

async fn peer_call(
    State(state): State<Arc<AppState>>,
    user: Option<Extension<AuthUser>>,
    Json(c): Json<Call>,
) -> Result<Json<serde_json::Value>, ApiError> {
    crate::api::ha_loop::require_peer(&user)?;
    Ok(Json(run_call(&state, c).await?))
}

async fn peer_report(
    State(state): State<Arc<AppState>>,
    user: Option<Extension<AuthUser>>,
    Json(r): Json<Report>,
) -> Result<Json<serde_json::Value>, ApiError> {
    crate::api::ha_loop::require_peer(&user)?;
    let _ = &state;
    remember_report(r);
    Ok(Json(serde_json::json!({"ok": true})))
}

async fn peer_book(
    State(state): State<Arc<AppState>>,
    user: Option<Extension<AuthUser>>,
    Json(s): Json<Snapshot>,
) -> Result<Json<serde_json::Value>, ApiError> {
    crate::api::ha_loop::require_peer(&user)?;
    let adopted = with_pool(&state, |p| {
        let ok = p.book.adopt(s.book.clone());
        if ok {
            p.settings = s.settings.clone();
        }
        ok
    })
    .await;
    Ok(Json(serde_json::json!({"adopted": adopted})))
}

async fn peer_start(
    State(state): State<Arc<AppState>>,
    user: Option<Extension<AuthUser>>,
    Json(req): Json<StartRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    crate::api::ha_loop::require_peer(&user)?;
    start_here(&state, req).await?;
    Ok(Json(serde_json::json!({"ok": true})))
}

async fn peer_stop(
    State(state): State<Arc<AppState>>,
    user: Option<Extension<AuthUser>>,
    Json(req): Json<StopRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    crate::api::ha_loop::require_peer(&user)?;
    stop_here(&state, &req.vm_id, req.stop, req.grace_secs).await;
    Ok(Json(serde_json::json!({"ok": true})))
}

/// Execute a book change on the leader (or forward it there).
async fn call_leader(state: &AppState, c: Call) -> Result<serde_json::Value, ApiError> {
    let v = view(state).await;
    if v.is_leader() {
        return run_call(state, c).await;
    }
    let node = v
        .nodes
        .iter()
        .find(|n| n.name == v.leader())
        .cloned()
        .ok_or_else(|| ApiError::ServiceUnavailable("the pool leader is not known".into()))?;
    crate::api::ha_loop::peer_json::<_, serde_json::Value>(
        state,
        &v.local,
        &node,
        "/api/ha/peer/gaming/call",
        &c,
        Duration::from_secs(20),
    )
    .await
    .map_err(|e| ApiError::ServiceUnavailable(format!("the pool leader {} said: {e}", node.name)))
}

async fn run_call(state: &AppState, c: Call) -> Result<serde_json::Value, ApiError> {
    let t = now();
    match c {
        Call::Request {
            user,
            groups,
            template,
        } => {
            let r = with_pool(state, |p| {
                let st = p.settings.clone();
                p.book.request(&st, &user, &groups, &template, t)
            })
            .await;
            match r {
                Ok(s) => {
                    kick();
                    Ok(serde_json::to_value(s).unwrap_or_default())
                }
                Err(e @ Refusal::UnknownTemplate(_)) => Err(ApiError::NotFound(e.to_string())),
                Err(e @ Refusal::NotAllowed(_)) => Err(ApiError::Forbidden(e.to_string())),
                Err(e) => Err(ApiError::Conflict(e.to_string())),
            }
        }
        Call::End { id, reason } => {
            let ok = with_pool(state, |p| p.book.begin_end(&id, &reason, t)).await;
            if !ok {
                return Err(ApiError::NotFound(format!("no open session {id}")));
            }
            kick();
            Ok(serde_json::json!({"ended": id}))
        }
        Call::PutTemplate { template } => {
            with_pool(state, |p| p.book.put_template(template.clone())).await;
            Ok(serde_json::to_value(template).unwrap_or_default())
        }
        Call::DeleteTemplate { id } => {
            with_pool(state, |p| p.book.remove_template(&id))
                .await
                .map_err(ApiError::Conflict)?;
            Ok(serde_json::json!({"deleted": id}))
        }
        Call::PutSettings { settings } => {
            set_settings(state, settings.clone())
                .await
                .map_err(ApiError::BadRequest)?;
            Ok(serde_json::to_value(settings).unwrap_or_default())
        }
    }
}

// ---------------------------------------------------------------- user API

pub fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route(
            "/api/gaming/pool/settings",
            get(get_settings).put(put_settings),
        )
        .route("/api/gaming/pool/gpus", get(gpus))
        .route("/api/gaming/pool/admin", get(admin_view))
        .route(
            "/api/gaming/pool/templates",
            get(list_templates).post(save_template),
        )
        .route("/api/gaming/pool/templates/:id", delete(delete_template))
        .route("/api/gaming/pool/me", get(me))
        .route(
            "/api/gaming/pool/sessions",
            get(list_sessions).post(request_session),
        )
        .route(
            "/api/gaming/pool/sessions/:id",
            get(get_session).delete(end_session),
        )
        .route(
            "/api/gaming/pool/sessions/:id/endpoint",
            get(session_endpoint),
        )
        .route("/api/gaming/endpoint/:vm_id", get(vm_endpoint))
        .merge(peer_routes())
}

async fn get_settings(State(state): State<Arc<AppState>>) -> Json<GpuPoolSettings> {
    Json(load_settings(&state).await)
}

async fn put_settings(
    State(state): State<Arc<AppState>>,
    user: Option<Extension<AuthUser>>,
    Json(s): Json<GpuPoolSettings>,
) -> Result<Json<GpuPoolSettings>, ApiError> {
    s.validate().map_err(ApiError::BadRequest)?;
    call_leader(
        &state,
        Call::PutSettings {
            settings: s.clone(),
        },
    )
    .await?;
    audit(
        &state,
        user.as_ref(),
        "gaming pool settings changed",
        "gaming-pool",
    )
    .await;
    Ok(Json(s))
}

async fn gpus(State(state): State<Arc<AppState>>) -> Json<Vec<NodeGpus>> {
    let v = view(&state).await;
    let mut g = cluster_gpus(&v).await;
    let book = with_pool(&state, |p| p.book.clone()).await;
    reserve(&mut g, &book);
    Json(g)
}

fn session_view(snap: &Snapshot, s: &GamingSession, v: &View, t: i64) -> SessionView {
    let e = snap.book.ends_at(&snap.settings, &s.id, t);
    SessionView {
        queue_position: snap.book.queue_position(&s.id),
        ends_at: e.map(|e| e.at),
        ends_why: e.map(|e| e.why.to_string()),
        endpoint: (s.state == SessionState::Active)
            .then(|| endpoint_url(&snap.settings, v, &s.vm_id, s.node.as_deref())),
        session: s.clone(),
    }
}

fn node_address(v: &View, node: &str) -> Option<String> {
    v.nodes
        .iter()
        .find(|n| n.name == node)
        .map(|n| n.ip.clone())
}

/// The console URL of a VM: the cluster name when one is configured (the
/// node it reaches redirects to the owner), else the owner's own address.
fn endpoint_url(st: &GpuPoolSettings, v: &View, vm_id: &str, node: Option<&str>) -> String {
    let host = if !st.endpoint_name.trim().is_empty() {
        st.endpoint_name.trim().to_string()
    } else {
        node.and_then(|n| node_address(v, n))
            .unwrap_or_else(|| v.local.clone())
    };
    let host = if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]")
    } else {
        host
    };
    format!(
        "{}://{}:{}/api/console/{}/hxc",
        st.endpoint_scheme, host, st.endpoint_port, vm_id
    )
}

async fn caller(
    state: &AppState,
    user: &Option<Extension<AuthUser>>,
) -> Result<(AuthUser, Vec<String>, bool), ApiError> {
    let Some(Extension(u)) = user else {
        return Err(ApiError::AuthenticationFailed);
    };
    let p = crate::auth::store::Principal::load(state.database.pool(), &u.user_id)
        .await
        .map_err(|e| ApiError::Internal(e.to_string()))?;
    let admin = p.has(horcrux_common::auth::Privilege::SysModify, "/nodes");
    Ok((u.clone(), p.groups.clone(), admin))
}

async fn me(
    State(state): State<Arc<AppState>>,
    user: Option<Extension<AuthUser>>,
) -> Result<Json<MeView>, ApiError> {
    let (u, groups, _) = caller(&state, &user).await?;
    let v = view(&state).await;
    let t = now();
    let snap = with_pool(&state, |p| p.clone()).await;
    let (d, m) = PoolBook::resets(t);
    Ok(Json(MeView {
        user: u.username.clone(),
        quota: snap.settings.quota_for(&u.username).clone(),
        usage: snap.book.usage(&u.username, t),
        day_resets_at: d,
        month_resets_at: m,
        sessions: snap
            .book
            .sessions
            .iter()
            .filter(|s| s.user == u.username)
            .rev()
            .take(20)
            .map(|s| session_view(&snap, s, &v, t))
            .collect(),
        templates: snap
            .book
            .templates
            .iter()
            .filter(|t| allowed(t, &u.username, &groups))
            .cloned()
            .collect(),
    }))
}

fn allowed(t: &GamingTemplate, user: &str, groups: &[String]) -> bool {
    t.allowed.is_empty()
        || t.allowed.iter().any(|a| match a.strip_prefix('@') {
            Some(g) => groups.iter().any(|x| x == g),
            None => a == user,
        })
}

async fn list_templates(
    State(state): State<Arc<AppState>>,
    user: Option<Extension<AuthUser>>,
) -> Result<Json<Vec<GamingTemplate>>, ApiError> {
    let (u, groups, admin) = caller(&state, &user).await?;
    let snap = with_pool(&state, |p| p.clone()).await;
    Ok(Json(
        snap.book
            .templates
            .iter()
            .filter(|t| admin || allowed(t, &u.username, &groups))
            .cloned()
            .collect(),
    ))
}

/// The cards a VM was built for: every PCI GPU in its `hostpci` list, read
/// from this node's hardware.
pub fn wants_of(vm: &VmConfig, adverts: &[GpuAdvert]) -> Vec<GpuWant> {
    let mut out = Vec::new();
    for (slot, d) in vm.hardware.hostpci.iter().enumerate() {
        let Ok(HostPciKind::Pci(a)) = d.kind() else {
            continue;
        };
        if let Some(g) = adverts.iter().find(|g| {
            g.address.eq_ignore_ascii_case(&a)
                || g.functions.iter().any(|f| f.eq_ignore_ascii_case(&a))
        }) {
            out.push(GpuWant {
                vendor_id: g.vendor_id.clone(),
                device_id: g.device_id.clone(),
                model: g.model.clone(),
                vram_mb: g.vram_mb,
                allow_single_gpu: d.allow_display_loss,
                slot,
            });
        }
    }
    out
}

async fn save_template(
    State(state): State<Arc<AppState>>,
    user: Option<Extension<AuthUser>>,
    Json(b): Json<TemplateBody>,
) -> Result<Json<GamingTemplate>, ApiError> {
    let id_ok = !b.id.is_empty()
        && b.id.len() <= 64
        && b.id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
    if !id_ok {
        return Err(ApiError::BadRequest(
            "template id: 1-64 letters, digits, - or _".into(),
        ));
    }
    if b.name.trim().is_empty() || b.name.len() > 128 {
        return Err(ApiError::BadRequest(
            "template name: 1-128 characters".into(),
        ));
    }
    if !matches!(b.vendor.as_str(), "" | "nvidia" | "amd" | "intel") {
        return Err(ApiError::BadRequest(
            "template vendor: nvidia, amd, intel or empty".into(),
        ));
    }
    // The template lives where its source VM lives: read the GPUs there.
    let vm = state.vm_manager.get_vm(&b.source_vm).await.map_err(|_| {
        ApiError::NotFound(format!(
            "source VM {} is not on this node; save the template on the node that holds it",
            b.source_vm
        ))
    })?;
    let adverts = tokio::task::spawn_blocking(crate::cluster::gpu_pool::local_gpus)
        .await
        .unwrap_or_default();
    let gpus = wants_of(&vm, &adverts);
    if gpus.is_empty() {
        return Err(ApiError::BadRequest(format!(
            "VM {} has no GPU passed through (hostpci); build it with the Gaming VM wizard first",
            b.source_vm
        )));
    }
    let t = GamingTemplate {
        id: b.id,
        name: b.name.trim().to_string(),
        description: b.description,
        source_vm: b.source_vm,
        allowed: b.allowed,
        min_vram_mb: b.min_vram_mb,
        vendor: b.vendor,
        gpus,
    };
    call_leader(
        &state,
        Call::PutTemplate {
            template: t.clone(),
        },
    )
    .await?;
    audit(
        &state,
        user.as_ref(),
        &format!("gaming template {} saved", t.id),
        "gaming-pool",
    )
    .await;
    Ok(Json(t))
}

async fn delete_template(
    State(state): State<Arc<AppState>>,
    user: Option<Extension<AuthUser>>,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let r = call_leader(&state, Call::DeleteTemplate { id: id.clone() }).await?;
    audit(
        &state,
        user.as_ref(),
        &format!("gaming template {id} deleted"),
        "gaming-pool",
    )
    .await;
    Ok(Json(r))
}

#[derive(Deserialize)]
struct RequestBody {
    template: String,
}

async fn request_session(
    State(state): State<Arc<AppState>>,
    user: Option<Extension<AuthUser>>,
    Json(b): Json<RequestBody>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let (u, groups, _) = caller(&state, &user).await?;
    let r = call_leader(
        &state,
        Call::Request {
            user: u.username.clone(),
            groups,
            template: b.template.clone(),
        },
    )
    .await?;
    audit(
        &state,
        user.as_ref(),
        &format!("gaming session requested on template {}", b.template),
        "gaming-pool",
    )
    .await;
    Ok(Json(r))
}

async fn list_sessions(
    State(state): State<Arc<AppState>>,
    user: Option<Extension<AuthUser>>,
) -> Result<Json<Vec<SessionView>>, ApiError> {
    let (u, _, admin) = caller(&state, &user).await?;
    let v = view(&state).await;
    let t = now();
    let snap = with_pool(&state, |p| p.clone()).await;
    Ok(Json(
        snap.book
            .sessions
            .iter()
            .filter(|s| admin || s.user == u.username)
            .map(|s| session_view(&snap, s, &v, t))
            .collect(),
    ))
}

async fn own_session(
    state: &AppState,
    user: &Option<Extension<AuthUser>>,
    id: &str,
) -> Result<(GamingSession, bool), ApiError> {
    let (u, _, admin) = caller(state, user).await?;
    let s = with_pool(state, |p| p.book.session(id).cloned())
        .await
        .ok_or_else(|| ApiError::NotFound(format!("no session {id}")))?;
    if s.user != u.username && !admin {
        return Err(ApiError::Forbidden("this is another user's session".into()));
    }
    Ok((s, admin))
}

async fn get_session(
    State(state): State<Arc<AppState>>,
    user: Option<Extension<AuthUser>>,
    Path(id): Path<String>,
) -> Result<Json<SessionView>, ApiError> {
    let (s, _) = own_session(&state, &user, &id).await?;
    let v = view(&state).await;
    let snap = with_pool(&state, |p| p.clone()).await;
    Ok(Json(session_view(&snap, &s, &v, now())))
}

async fn end_session(
    State(state): State<Arc<AppState>>,
    user: Option<Extension<AuthUser>>,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let (s, admin) = own_session(&state, &user, &id).await?;
    let (u, _, _) = caller(&state, &user).await?;
    let reason = if s.user == u.username {
        "user"
    } else {
        "admin"
    };
    let _ = admin;
    let r = call_leader(
        &state,
        Call::End {
            id: id.clone(),
            reason: reason.into(),
        },
    )
    .await?;
    audit(
        &state,
        user.as_ref(),
        &format!("gaming session {id} ended ({reason})"),
        "gaming-pool",
    )
    .await;
    Ok(Json(r))
}

async fn endpoint_for(state: &AppState, vm_id: &str) -> Result<Endpoint, ApiError> {
    let v = view(state).await;
    let st = load_settings(state).await;
    let (node, seq, warnings, ha_state) = match state.ha_manager.get_resource(vm_id).await {
        Some(r) => (
            r.current_node.clone(),
            r.placement_seq,
            r.placement_warnings.clone(),
            Some(r.state),
        ),
        None => (None, 0, Vec::new(), None),
    };
    // A VM that is not an HA resource (standalone node): it runs here.
    let node = node.or_else(|| {
        // (checked below with the VM list)
        None
    });
    let node = match node {
        Some(n) => Some(n),
        None if state.vm_manager.get_vm(vm_id).await.is_ok() => Some(v.local.clone()),
        None => None,
    };
    let report_running: HashSet<String> = fresh_reports(Duration::from_secs(30))
        .into_iter()
        .filter(|r| Some(&r.node) == node.as_ref())
        .flat_map(|r| r.running)
        .collect();
    let local_running = crate::vm::qemu::QemuManager::process_running(vm_id);
    let running = if node.as_deref() == Some(v.local.as_str()) {
        local_running
    } else {
        report_running.contains(vm_id)
    };
    let st_name = if running {
        "running"
    } else if matches!(
        ha_state,
        Some(crate::ha::HaState::Started) | Some(crate::ha::HaState::Migrating)
    ) {
        "restarting"
    } else {
        "stopped"
    };
    Ok(Endpoint {
        vm_id: vm_id.to_string(),
        node_address: node.as_deref().and_then(|n| node_address(&v, n)),
        url: endpoint_url(&st, &v, vm_id, node.as_deref()),
        node,
        state: st_name.to_string(),
        placement_seq: seq,
        warnings,
        retry_secs: st.client_retry_secs,
        retry_interval_secs: st.client_retry_interval_secs,
    })
}

async fn vm_endpoint(
    State(state): State<Arc<AppState>>,
    Path(vm_id): Path<String>,
) -> Result<Json<Endpoint>, ApiError> {
    Ok(Json(endpoint_for(&state, &vm_id).await?))
}

async fn session_endpoint(
    State(state): State<Arc<AppState>>,
    user: Option<Extension<AuthUser>>,
    Path(id): Path<String>,
) -> Result<Json<Endpoint>, ApiError> {
    let (s, _) = own_session(&state, &user, &id).await?;
    if s.vm_id.is_empty() {
        return Err(ApiError::Conflict(
            "the session has no VM yet (it is queued)".into(),
        ));
    }
    Ok(Json(endpoint_for(&state, &s.vm_id).await?))
}

/// Where a console page for `vm_id` should go when the VM does not run on
/// this node: a redirect to the owner, or a "restarting" page that retries.
pub async fn console_redirect(state: &AppState, vm_id: &str) -> Option<axum::response::Response> {
    use axum::response::IntoResponse;
    if crate::vm::qemu::QemuManager::process_running(vm_id) {
        return None;
    }
    let r = state.ha_manager.get_resource(vm_id).await?;
    let v = view(state).await;
    let node = r.current_node.clone()?;
    if node == v.local {
        return None;
    }
    let st = load_settings(state).await;
    let target = v.nodes.iter().find(|n| n.name == node);
    let online = v.online.contains(&node);
    if let (Some(n), true) = (target, online) {
        let host = if n.ip.contains(':') && !n.ip.starts_with('[') {
            format!("[{}]", n.ip)
        } else {
            n.ip.clone()
        };
        let url = format!(
            "{}://{}:{}/api/console/{}/hxc",
            st.endpoint_scheme, host, st.endpoint_port, vm_id
        );
        return Some(axum::response::Redirect::temporary(&url).into_response());
    }
    let body = format!(
        "<!doctype html><meta charset=utf-8><meta http-equiv=refresh content=\"{}\"><title>Restarting</title>\
         <body style=\"font:16px system-ui;margin:3em\"><h2>Your gaming VM is restarting on another node</h2>\
         <p>This page reloads by itself until the console is back (about {} s at most).</p>",
        st.client_retry_interval_secs.max(1),
        st.client_retry_secs
    );
    Some(
        (
            axum::http::StatusCode::SERVICE_UNAVAILABLE,
            [(axum::http::header::CONTENT_TYPE, "text/html; charset=utf-8")],
            body,
        )
            .into_response(),
    )
}

/// What the web client needs to find the VM again after the connection broke
/// (injected into the console page).
pub async fn client_settings(state: &AppState) -> (String, u64, u64) {
    let st = load_settings(state).await;
    let entry = if st.endpoint_name.trim().is_empty() {
        String::new()
    } else {
        let host = st.endpoint_name.trim();
        let host = if host.contains(':') && !host.starts_with('[') {
            format!("[{host}]")
        } else {
            host.to_string()
        };
        format!("{}://{}:{}", st.endpoint_scheme, host, st.endpoint_port)
    };
    (entry, st.client_retry_secs, st.client_retry_interval_secs)
}

// ------------------------------------------------------------- admin view

async fn admin_view(State(state): State<Arc<AppState>>) -> Json<AdminView> {
    let v = view(&state).await;
    let t = now();
    let snap = with_pool(&state, |p| p.clone()).await;
    let mut g = cluster_gpus(&v).await;
    reserve(&mut g, &snap.book);
    let mut rows = Vec::new();
    let (mut total, mut free) = (0, 0);
    for n in &g {
        for gpu in &n.gpus {
            total += 1;
            if gpu.is_free(snap.settings.offer_single_gpu_nodes) && n.online {
                free += 1;
            }
            let sess = gpu.used_by.as_ref().and_then(|vm| {
                snap.book
                    .sessions
                    .iter()
                    .find(|s| s.vm_id == *vm && s.holds_gpu())
            });
            rows.push(GpuRow {
                node: n.node.clone(),
                online: n.online,
                gpu: gpu.clone(),
                user: sess.map(|s| s.user.clone()),
                session: sess.map(|s| s.id.clone()),
            });
        }
    }
    let views = |f: &dyn Fn(&GamingSession) -> bool| -> Vec<SessionView> {
        snap.book
            .sessions
            .iter()
            .filter(|s| f(s))
            .map(|s| session_view(&snap, s, &v, t))
            .collect()
    };
    let queue: Vec<SessionView> = snap
        .book
        .queue()
        .into_iter()
        .map(|s| session_view(&snap, s, &v, t))
        .collect();
    let mut recent = views(&|s| s.state == SessionState::Ended);
    recent.reverse();
    recent.truncate(50);
    let queue_blocker = snap.book.queue().first().and_then(|s| {
        snap.book.template(&s.template).map(|tpl| {
            match placement::place(&g, &tpl.gpus, &policy_of(&snap.settings), None, &[]) {
                Ok(_) => "a GPU is free; the scheduler starts it on its next pass".to_string(),
                Err(no) => placement::explain(&no),
            }
        })
    });
    let mut users: Vec<UserRow> = snap
        .book
        .usage_by_user(t)
        .into_iter()
        .map(|(user, usage)| UserRow {
            quota: snap.settings.quota_for(&user).clone(),
            vms: snap.book.vm_count(&user),
            open_sessions: snap
                .book
                .sessions
                .iter()
                .filter(|s| s.user == user && s.is_open())
                .count(),
            user,
            usage,
        })
        .collect();
    users.sort_by(|a, b| b.usage.month_secs.cmp(&a.usage.month_secs));
    Json(AdminView {
        leader: v.leader().to_string(),
        clustered: v.clustered(),
        gpus: rows,
        gpus_total: total,
        gpus_free: free,
        queue,
        active: views(&|s| s.holds_gpu() || s.state == SessionState::Ending),
        recent,
        users,
        templates: snap.book.templates.clone(),
        user_vms: snap.book.user_vms.clone(),
        settings: snap.settings.clone(),
        queue_blocker,
    })
}

async fn audit(state: &AppState, user: Option<&Extension<AuthUser>>, action: &str, resource: &str) {
    use crate::audit::{AuditEvent, AuditEventType, AuditResult, AuditSeverity};
    state
        .audit_logger
        .log(AuditEvent {
            timestamp: chrono::Utc::now(),
            event_type: AuditEventType::ConfigChanged,
            severity: AuditSeverity::Info,
            user: user.map(|Extension(u)| u.username.clone()),
            source_ip: None,
            resource: Some(resource.into()),
            action: action.into(),
            result: AuditResult::Success,
            details: None,
            session_id: None,
        })
        .await;
}

// -------------------------------------------------------------- scheduler

static KICK: OnceLock<tokio::sync::Notify> = OnceLock::new();

fn kicker() -> &'static tokio::sync::Notify {
    KICK.get_or_init(tokio::sync::Notify::new)
}

/// Run the scheduler now instead of at the next period.
pub fn kick() {
    kicker().notify_one();
}

/// Start the node's pool loop (every node reports; the leader schedules).
pub fn spawn(state: Arc<AppState>) {
    static STARTED: OnceLock<()> = OnceLock::new();
    if STARTED.set(()).is_err() {
        return;
    }
    // GPUs of this node for the heartbeat and the pool.
    crate::cluster::gpu_pool::set_local_gpu_provider(Box::new(|| {
        let cfg = crate::vm::tuning::config();
        let quirks = crate::vm::handoff::load_quirks(&cfg.quirks_files);
        crate::vm::handoff::collect_adverts(
            &crate::vm::handoff::Host::default(),
            &quirks,
            &cfg.pci_ids_files,
        )
    }));
    tokio::spawn(async move {
        let mut last_push: HashMap<String, u64> = HashMap::new();
        loop {
            let period = load_settings(&state).await.tick_secs.max(1);
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_secs(period)) => {}
                _ = kicker().notified() => {}
            }
            tick(&state, &mut last_push).await;
        }
    });
}

async fn tick(state: &Arc<AppState>, last_push: &mut HashMap<String, u64>) {
    let v = view(state).await;
    let rep = local_report(state, &v.local).await;
    if !v.is_leader() {
        if let Some(n) = v.nodes.iter().find(|n| n.name == v.leader()) {
            let _ = crate::api::ha_loop::peer_json::<_, serde_json::Value>(
                state,
                &v.local,
                n,
                "/api/ha/peer/gaming/report",
                &rep,
                Duration::from_secs(5),
            )
            .await;
        }
        return;
    }
    remember_report(rep);
    leader_tick(state, &v).await;
    // replicate the book (and settings) to the peers that are behind
    let snap = with_pool(state, |p| p.clone()).await;
    for n in v
        .nodes
        .iter()
        .filter(|n| !(n.is_local || n.name == v.local) && v.online.contains(&n.name))
    {
        if last_push.get(&n.name) == Some(&snap.book.version) {
            continue;
        }
        let r = crate::api::ha_loop::peer_json::<_, serde_json::Value>(
            state,
            &v.local,
            n,
            "/api/ha/peer/gaming/book",
            &snap,
            Duration::from_secs(5),
        )
        .await;
        if r.is_ok() {
            last_push.insert(n.name.clone(), snap.book.version);
        }
    }
}

struct StartJob {
    session: String,
    user: String,
    template: GamingTemplate,
    node: String,
    /// (slot, card address, allow display loss)
    picks: Vec<(usize, String, bool)>,
    warnings: Vec<String>,
}

struct StopJob {
    vm_id: String,
    node: Option<String>,
    stop: SessionStop,
    grace: u64,
}

fn in_flight() -> &'static Mutex<HashSet<String>> {
    static S: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
    S.get_or_init(|| Mutex::new(HashSet::new()))
}

async fn leader_tick(state: &Arc<AppState>, v: &View) {
    let t = now();
    let st = load_settings(state).await;
    let max_age = Duration::from_secs(st.tick_secs * 3 + 10);
    let reps = fresh_reports(max_age);
    let mut running_on: HashMap<String, String> = HashMap::new();
    let mut held_by_node: HashMap<String, HashMap<String, String>> = HashMap::new();
    let mut activity: HashMap<String, u64> = HashMap::new();
    for r in &reps {
        for vm in &r.running {
            running_on.insert(vm.clone(), r.node.clone());
        }
        held_by_node.insert(r.node.clone(), r.held.clone());
        for (vm, c) in &r.activity {
            activity.insert(vm.clone(), *c);
        }
    }
    let reporting: HashSet<String> = reps.iter().map(|r| r.node.clone()).collect();
    let mut gpus = cluster_gpus(v).await;
    // the HA record says where a VM was restarted, with the warnings
    let mut ha_place: HashMap<String, (String, Vec<String>)> = HashMap::new();
    for r in state.ha_manager.list_resources().await {
        if let Some(n) = r.current_node.clone() {
            ha_place.insert(r.vm_id.clone(), (n, r.placement_warnings.clone()));
        }
    }

    let mut starts: Vec<StartJob> = Vec::new();
    let mut stops: Vec<StopJob> = Vec::new();
    let mut ha_stopped: Vec<String> = Vec::new();

    with_pool(state, |p| {
        let book = &mut p.book;
        let set = p.settings.clone();
        for (vm, c) in &activity {
            book.observe_activity(vm, *c, t);
        }
        book.expire_queue(&set, t);
        book.prune(&set, t);
        reserve(&mut gpus, book);

        let sessions: Vec<GamingSession> = book.sessions.clone();
        for s in &sessions {
            let run_node = running_on.get(&s.vm_id).cloned();
            match s.state {
                SessionState::Starting => {
                    if let Some(n) = run_node {
                        book.mark_active(&s.id, &n, t);
                    }
                }
                SessionState::Active => {
                    match run_node {
                        Some(n) => {
                            if s.node.as_deref() != Some(n.as_str()) {
                                let held = held_by_node.get(&n);
                                let gpu = held.and_then(|h| {
                                    let mut a: Vec<&String> = h
                                        .iter()
                                        .filter(|(_, vm)| **vm == s.vm_id)
                                        .map(|(a, _)| a)
                                        .collect();
                                    a.sort();
                                    a.first().map(|x| x.to_string())
                                });
                                let w = ha_place
                                    .get(&s.vm_id)
                                    .map(|(_, w)| w.clone())
                                    .unwrap_or_default();
                                book.follow_vm(&s.vm_id, &n, gpu.as_deref(), w);
                            }
                        }
                        None => {
                            // not running where it should: the user shut
                            // Windows down, or it crashed and HA has not
                            // brought it back; wait a grace period, and only
                            // judge a node that reported.
                            let node_reported = s
                                .node
                                .as_ref()
                                .map(|n| reporting.contains(n))
                                .unwrap_or(false);
                            let since = s.started_at.unwrap_or(t);
                            if node_reported && t - since > set.vm_report_grace_secs as i64 + 30 {
                                // HA may be restarting it: the HA record still
                                // says Started and the node is the same
                                book.begin_end(&s.id, "vm_stopped", t);
                                ha_stopped.push(s.vm_id.clone());
                            }
                        }
                    }
                }
                SessionState::Ending => {
                    if run_node.is_none() {
                        book.mark_ended(&s.id, t);
                    } else if let Some(n) = run_node {
                        // still running after the grace time: power off
                        if t - s.ended_at.or(s.started_at).unwrap_or(t)
                            > set.stop_grace_secs as i64 + 30
                        {
                            stops.push(StopJob {
                                vm_id: s.vm_id.clone(),
                                node: Some(n),
                                stop: SessionStop::Poweroff,
                                grace: 0,
                            });
                        }
                    }
                }
                _ => {}
            }
        }
        for id in book.start_timeouts(&set, t) {
            if let Some(s) = book.session(&id).cloned() {
                book.mark_failed(&id, "the VM did not start in time", t);
                stops.push(StopJob {
                    vm_id: s.vm_id.clone(),
                    node: s.node.clone(),
                    stop: SessionStop::Poweroff,
                    grace: 0,
                });
                ha_stopped.push(s.vm_id);
            }
        }
        for d in book.due_stops(&set, t) {
            if let Some(s) = book.session(&d.session).cloned() {
                if book.begin_end(&d.session, &d.reason, t) {
                    ha_stopped.push(s.vm_id.clone());
                    stops.push(StopJob {
                        vm_id: s.vm_id,
                        node: s.node,
                        stop: set.stop,
                        grace: set.stop_grace_secs,
                    });
                }
            }
        }
        // an Ending session whose stop job was not issued yet (user pressed
        // stop, admin ended it): issue it once
        for s in book
            .sessions
            .iter()
            .filter(|s| s.state == SessionState::Ending && s.ended_at.is_none())
        {
            if !stops.iter().any(|j| j.vm_id == s.vm_id) && !s.vm_id.is_empty() {
                ha_stopped.push(s.vm_id.clone());
                stops.push(StopJob {
                    vm_id: s.vm_id.clone(),
                    node: s.node.clone().or_else(|| running_on.get(&s.vm_id).cloned()),
                    stop: set.stop,
                    grace: set.stop_grace_secs,
                });
            }
        }
        let _ = book.due_warnings(&set, t);

        // place waiting sessions, oldest first
        let policy = policy_of(&set);
        for s in book.next_to_start(&set, t) {
            let Some(tpl) = book.template(&s.template).cloned() else {
                book.mark_failed(&s.id, "the template was deleted", t);
                continue;
            };
            if tpl.gpus.is_empty() {
                book.mark_failed(&s.id, "the template has no GPU", t);
                continue;
            }
            let mut wants = tpl.gpus.clone();
            for w in wants.iter_mut() {
                w.allow_single_gpu |= set.offer_single_gpu_nodes;
            }
            let mut pol = policy.clone();
            pol.min_vram_mb = pol.min_vram_mb.max(tpl.min_vram_mb);
            let mut cand_nodes = gpus.clone();
            if !tpl.vendor.is_empty() {
                for n in cand_nodes.iter_mut() {
                    n.gpus.retain(|g| g.vendor_family() == tpl.vendor);
                }
            }
            let Ok(c) = placement::place(&cand_nodes, &wants, &pol, None, &[]) else {
                continue; // no card for it yet: stays queued
            };
            let addrs: Vec<String> = c.picks.iter().map(|p| p.gpu.address.clone()).collect();
            book.mark_starting(
                &s.id,
                &s.vm_id,
                &c.node,
                &addrs.join(","),
                c.warnings.clone(),
                t,
            );
            // reserve for the rest of this pass
            for n in gpus.iter_mut().filter(|n| n.node == c.node) {
                for g in n.gpus.iter_mut().filter(|g| addrs.contains(&g.address)) {
                    g.used_by = Some(format!("session {}", s.id));
                }
            }
            starts.push(StartJob {
                session: s.id.clone(),
                user: s.user.clone(),
                template: tpl.clone(),
                node: c.node.clone(),
                picks: c
                    .picks
                    .iter()
                    .map(|p| {
                        (
                            wants[p.want].slot,
                            p.gpu.address.clone(),
                            wants[p.want].allow_single_gpu,
                        )
                    })
                    .collect(),
                warnings: c.warnings.clone(),
            });
        }
    })
    .await;

    if v.clustered() {
        for vm in ha_stopped {
            let _ = state
                .ha_manager
                .update_resource_state(&vm, crate::ha::HaState::Stopped, None)
                .await;
        }
    }
    for j in stops {
        let st = st.clone();
        let state = state.clone();
        let local = v.local.clone();
        let nodes = v.nodes.clone();
        tokio::spawn(async move {
            run_stop(&state, &local, &nodes, j, &st).await;
        });
    }
    for j in starts {
        let key = format!("start:{}", j.session);
        if !in_flight()
            .lock()
            .map(|mut s| s.insert(key.clone()))
            .unwrap_or(false)
        {
            continue;
        }
        let state = state.clone();
        let local = v.local.clone();
        let nodes = v.nodes.clone();
        let clustered = v.clustered();
        tokio::spawn(async move {
            let r = run_start(&state, &local, &nodes, clustered, &j).await;
            if let Ok(mut s) = in_flight().lock() {
                s.remove(&key);
            }
            let t = now();
            match r {
                Ok(vm_id) => {
                    tracing::info!(
                        "gaming pool: session {} of {} starting VM {vm_id} on {}",
                        j.session,
                        j.user,
                        j.node
                    );
                }
                Err((retry, e)) => {
                    tracing::warn!("gaming pool: session {} could not start: {e}", j.session);
                    with_pool(&state, |p| {
                        if retry {
                            p.book.requeue(&j.session);
                        } else {
                            p.book.mark_failed(&j.session, &e, t);
                        }
                    })
                    .await;
                }
            }
            kick();
        });
    }
}

type StartErr = (bool, String);

fn fatal<E: std::fmt::Display>(e: E) -> StartErr {
    (false, e.to_string())
}

/// The user's VM for the template: cloned from the template's source VM the
/// first time, registered with HA (cluster) and given to the user.
async fn ensure_user_vm(
    state: &Arc<AppState>,
    clustered: bool,
    j: &StartJob,
) -> Result<String, StartErr> {
    let existing = with_pool(state, |p| {
        p.book
            .user_vm(&j.user, &j.template.id)
            .map(|v| v.vm_id.clone())
    })
    .await;
    if let Some(id) = existing {
        if state.vm_manager.get_vm(&id).await.is_ok() {
            return Ok(id);
        }
    }
    let st = load_settings(state).await;
    let source = state
        .database
        .get_vm(&j.template.source_vm)
        .await
        .map_err(|_| {
            fatal(format!(
                "the template's source VM {} is not on this node",
                j.template.source_vm
            ))
        })?;
    let mut ts = now();
    let id = loop {
        let id = format!("gp-{ts}");
        if state.vm_manager.get_vm(&id).await.is_err()
            && !state
                .config
                .paths
                .vm_storage
                .join(format!("{id}.qcow2"))
                .exists()
        {
            break id;
        }
        ts += 1;
    };
    let cloned = state
        .clone_manager
        .clone_vm(
            &source,
            crate::vm::clone::CloneOptions {
                name: format!("{} ({})", j.template.name, j.user),
                id: Some(id.clone()),
                mode: if st.clone_linked {
                    crate::vm::clone::CloneMode::Linked
                } else {
                    crate::vm::clone::CloneMode::Full
                },
                start: false,
                mac_addresses: None,
                description: Some(format!("Gaming pool VM of {}", j.user)),
                network_config: None,
            },
        )
        .await
        .map_err(fatal)?;
    state.database.create_vm(&cloned).await.map_err(fatal)?;
    // the user gets console access to this VM and nothing else
    let pool = state.database.pool();
    if let Ok(Some(u)) = crate::auth::store::find_user(pool, &j.user).await {
        let _ = ensure_user_role(pool).await;
        let _ = crate::auth::store::add_acl(
            pool,
            &format!("/vms/{id}"),
            "user",
            &u.id,
            USER_ROLE,
            false,
        )
        .await;
    }
    if clustered {
        let group = st.ha_group.clone();
        let _ = state
            .ha_manager
            .add_resource(crate::ha::HaConfig {
                vm_id: id.clone(),
                group,
                max_restart: st.ha_max_restart,
                max_relocate: st.ha_max_relocate,
                state: crate::ha::HaState::Stopped,
                architecture: Default::default(),
                required_passthrough_devices: j
                    .template
                    .gpus
                    .iter()
                    .map(|w| crate::cluster::node::PassthroughDeviceRequirement {
                        vendor_id: w.vendor_id.clone(),
                        device_id: w.device_id.clone(),
                        device_name: w.model.clone(),
                    })
                    .collect(),
            })
            .await;
        if let Ok(local) = state.cluster_manager.get_local_node_name().await {
            let _ = state
                .ha_manager
                .update_resource_state(&id, crate::ha::HaState::Stopped, Some(local))
                .await;
        }
        if !state.ha_manager.is_enabled().await {
            state.ha_manager.enable().await;
        }
    }
    with_pool(state, |p| {
        p.book.add_user_vm(UserVm {
            user: j.user.clone(),
            template: j.template.id.clone(),
            vm_id: id.clone(),
            created: now(),
        })
    })
    .await;
    Ok(id)
}

async fn ensure_user_role(pool: &sqlx::SqlitePool) -> Result<(), String> {
    use horcrux_common::auth::Privilege as P;
    if crate::auth::store::get_role(pool, USER_ROLE)
        .await
        .map_err(|e| e.to_string())?
        .is_some()
    {
        return Ok(());
    }
    let role = crate::auth::store::RoleRecord {
        name: USER_ROLE.into(),
        description: "See and use the console of a gaming pool VM (the pool starts and stops it)"
            .into(),
        privileges: vec![
            P::VmAudit,
            P::VmConsole,
            P::VmConsoleInput,
            P::VmConsoleClipboard,
            P::VmConsoleAudioMic,
        ],
        builtin: false,
    };
    crate::auth::store::upsert_role(pool, &role, true)
        .await
        .map_err(|e| e.to_string())
}

/// Write the picked cards into the VM's `hostpci` (managed: Horcrux hands
/// them over when the VM starts and takes them back when it stops).
pub fn assign_cards(cfg: &mut VmConfig, picks: &[(usize, String, bool)]) {
    for (slot, addr, allow_loss) in picks {
        if let Some(d) = cfg.hardware.hostpci.get_mut(*slot) {
            d.device = addr.clone();
            d.managed = true;
            d.allow_display_loss = *allow_loss;
        }
    }
}

async fn run_start(
    state: &Arc<AppState>,
    local: &str,
    nodes: &[crate::cluster::node::Node],
    clustered: bool,
    j: &StartJob,
) -> Result<String, StartErr> {
    let vm_id = ensure_user_vm(state, clustered, j).await?;
    let mut cfg = state.vm_manager.get_vm(&vm_id).await.map_err(fatal)?;
    assign_cards(&mut cfg, &j.picks);
    if j.node == local {
        start_config_here(state, &cfg).await?;
        if clustered {
            let seq = state
                .ha_manager
                .get_resource(&vm_id)
                .await
                .map(|r| r.placement_seq + 1)
                .unwrap_or(1);
            state
                .ha_manager
                .set_placement(&vm_id, local, seq, false)
                .await;
            state
                .ha_manager
                .set_placement_warnings(&vm_id, j.warnings.clone())
                .await;
        }
        return Ok(vm_id);
    }
    // another node: give it the definition and the HA record, then start
    let n = nodes
        .iter()
        .find(|n| n.name == j.node)
        .ok_or_else(|| fatal(format!("unknown node {}", j.node)))?;
    let res = state
        .ha_manager
        .get_resource(&vm_id)
        .await
        .ok_or_else(|| fatal("the VM is not an HA resource"))?;
    let seq = res.placement_seq + 1;
    let group = state.ha_manager.get_group(&res.group).await;
    let mut resource = res;
    resource.placement_warnings = j.warnings.clone();
    let req = StartRequest {
        replica: crate::api::ha_loop::HaReplica {
            vm: cfg,
            resource,
            group,
        },
        seq,
        session: j.session.clone(),
        from: local.to_string(),
    };
    crate::api::ha_loop::peer_json::<_, serde_json::Value>(
        state,
        local,
        n,
        "/api/ha/peer/gaming/start",
        &req,
        Duration::from_secs(120),
    )
    .await
    .map_err(|e| (e.contains("409") || e.contains("Conflict"), e))?;
    state
        .ha_manager
        .set_placement(&vm_id, &j.node, seq, false)
        .await;
    state
        .ha_manager
        .set_placement_warnings(&vm_id, j.warnings.clone())
        .await;
    Ok(vm_id)
}

fn api_to_start_err(e: ApiError) -> StartErr {
    let retry = matches!(e, ApiError::Conflict(_));
    (retry, format!("{e:?}"))
}

/// Start the VM on this node with `cfg` (its cards already chosen).
async fn start_config_here(state: &Arc<AppState>, cfg: &VmConfig) -> Result<(), StartErr> {
    for d in &cfg.disks {
        if !std::path::Path::new(&d.path).exists() {
            return Err(fatal(format!(
                "disk {} of VM {} is not visible on this node: pool VMs need storage shared between the nodes",
                d.path, cfg.id
            )));
        }
    }
    if state.vm_manager.get_vm(&cfg.id).await.is_err() {
        let mut c = cfg.clone();
        c.status = horcrux_common::VmStatus::Stopped;
        state.vm_manager.import_vm(c).await.map_err(fatal)?;
    } else {
        state
            .vm_manager
            .update_config(
                &cfg.id,
                crate::vm::hardware::VmConfigUpdate {
                    hardware: Some(cfg.hardware.clone()),
                    ..Default::default()
                },
            )
            .await
            .map_err(|e| api_to_start_err(ApiError::from(e)))?;
    }
    state
        .vm_manager
        .start_vm(&cfg.id)
        .await
        .map_err(|e| api_to_start_err(ApiError::from(e)))?;
    Ok(())
}

/// The target side of a remote start.
async fn start_here(state: &Arc<AppState>, req: StartRequest) -> Result<(), ApiError> {
    let local = state.cluster_manager.get_local_node_name().await?;
    let id = req.replica.vm.id.clone();
    let _guard = crate::api::ha_loop::RecoveryGuard::new(&id);
    // the HA record first, so the stale-copy sweep knows where the VM lives
    let _ = state
        .ha_manager
        .apply_peer_resource(req.replica.resource.clone(), req.replica.group.clone())
        .await;
    start_config_here(state, &req.replica.vm)
        .await
        .map_err(|(retry, e)| {
            if retry {
                ApiError::Conflict(e)
            } else {
                ApiError::Internal(e)
            }
        })?;
    state
        .ha_manager
        .set_placement(&id, &local, req.seq, false)
        .await;
    state
        .ha_manager
        .set_placement_warnings(&id, req.replica.resource.placement_warnings.clone())
        .await;
    Ok(())
}

async fn run_stop(
    state: &Arc<AppState>,
    local: &str,
    nodes: &[crate::cluster::node::Node],
    j: StopJob,
    _st: &GpuPoolSettings,
) {
    let node = j.node.clone().unwrap_or_else(|| local.to_string());
    if node == local {
        stop_here(state, &j.vm_id, j.stop, j.grace).await;
    } else if let Some(n) = nodes.iter().find(|n| n.name == node) {
        let r = crate::api::ha_loop::peer_json::<_, serde_json::Value>(
            state,
            local,
            n,
            "/api/ha/peer/gaming/stop",
            &StopRequest {
                vm_id: j.vm_id.clone(),
                stop: j.stop,
                grace_secs: j.grace,
            },
            Duration::from_secs(j.grace.max(10) + 30),
        )
        .await;
        if let Err(e) = r {
            tracing::warn!("gaming pool: stopping {} on {node}: {e}", j.vm_id);
        }
    }
}

/// Stop a VM on this node: ACPI shutdown (forced after the grace time),
/// save (needs encrypted storage; otherwise a shutdown) or power off.
async fn stop_here(state: &Arc<AppState>, vm_id: &str, stop: SessionStop, grace: u64) {
    if !crate::vm::qemu::QemuManager::process_running(vm_id) {
        return;
    }
    if stop == SessionStop::Poweroff {
        crate::vm::migrate::kill_qemu(vm_id).await;
        let _ = state.vm_manager.stop_vm(vm_id).await;
        return;
    }
    let st = state.clone();
    let id = vm_id.to_string();
    let stopper = tokio::spawn(async move { st.vm_manager.stop_vm(&id).await });
    match tokio::time::timeout(Duration::from_secs(grace.max(1) + 30), stopper).await {
        Ok(_) => {}
        Err(_) => {
            tracing::warn!("gaming pool: {vm_id} did not shut down in {grace} s, powering off");
            crate::vm::migrate::kill_qemu(vm_id).await;
            let _ = state.vm_manager.stop_vm(vm_id).await;
        }
    }
}

/// Settings summary line for logs and tests.
pub fn describe(st: &GpuPoolSettings) -> String {
    format!(
        "compat={:?} idle={}s max={}s queue<={} tick={}s",
        st.compat, st.idle_timeout_secs, st.max_session_secs, st.queue_max, st.tick_secs
    )
}
