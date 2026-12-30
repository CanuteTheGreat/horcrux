//! Node-local disposable Linux VMs managed through the normal QEMU manager.
use super::{guest_state, hx_console::qemu as console};
use crate::auth::store::Principal;
use crate::db::config_store::ConfigStore;
use crate::error::ApiError;
use crate::middleware::auth::AuthUser;
use crate::vm::{self, QemuManager};
use crate::AppState;
use axum::{
    extract::{Path, Request, State},
    http::{Method, StatusCode},
    middleware::Next,
    response::{Html, IntoResponse, Response},
    routing::{delete, get, post},
    Extension, Json, Router,
};
use horcrux_common::{
    auth::Privilege,
    sandbox::{Launch, Network, Options, Session},
    DisplayProtocol, VmArchitecture, VmConfig, VmHypervisor, VmStatus,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{
    collections::{BTreeMap, HashSet},
    net::Ipv4Addr,
    path::{Path as FsPath, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

use vm::sandbox::SETTINGS_KIND as SETTINGS;
const SESSIONS: &str = "sandbox_session";
static OPERATIONS: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[derive(Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Settings {
    base: Option<String>,
    defaults: Options,
    presets: BTreeMap<String, Options>,
    shares: BTreeMap<String, PathBuf>,
    allow_full_network: bool,
    max_sessions: usize,
    max_memory_mb: u64,
    max_cpus: u32,
    max_time_secs: u64,
    operation_timeout_secs: u64,
    /// The first address of a reserved /16 used in /30 increments.
    link_pool: Ipv4Addr,
    dns: Ipv4Addr,
    blocked_ipv4: Vec<String>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            base: None,
            defaults: Options {
                time_limit_secs: Some(3600),
                ..Default::default()
            },
            presets: BTreeMap::new(),
            shares: BTreeMap::new(),
            allow_full_network: false,
            max_sessions: 8,
            max_memory_mb: 8192,
            max_cpus: 8,
            max_time_secs: 86_400,
            operation_timeout_secs: 120,
            link_pool: Ipv4Addr::new(198, 18, 0, 0),
            dns: Ipv4Addr::new(1, 1, 1, 1),
            blocked_ipv4: Vec::new(),
        }
    }
}

impl Settings {
    fn timeout(&self) -> Duration {
        Duration::from_secs(self.operation_timeout_secs)
    }

    fn validate(&self) -> Result<(), ApiError> {
        if !(1..=16_382).contains(&self.max_sessions)
            || self.max_memory_mb == 0
            || self.max_cpus == 0
            || self.max_time_secs == 0
            || self.max_time_secs > i64::MAX as u64 / 2
            || self.operation_timeout_secs == 0
            || u32::from(self.link_pool) & 0xffff != 0
            || self
                .blocked_ipv4
                .iter()
                .any(|cidr| !vm::sandbox::valid_cidr(cidr))
        {
            return Err(ApiError::ValidationError(
                "invalid sandbox limits or network settings".into(),
            ));
        }
        Ok(())
    }

    fn check_options(&self, options: &Options) -> Result<(), ApiError> {
        if options
            .memory_mb
            .is_some_and(|m| m == 0 || m > self.max_memory_mb)
            || options.cpus.is_some_and(|c| c == 0 || c > self.max_cpus)
            || options
                .time_limit_secs
                .is_some_and(|s| s == 0 || s > self.max_time_secs)
            || options
                .startup_command
                .as_ref()
                .is_some_and(|s| s.len() > 8192 || s.contains('\0'))
        {
            return Err(ApiError::ValidationError(
                "sandbox resources, time limit or startup command exceed the configured limits"
                    .into(),
            ));
        }
        if options.network == Some(Network::Full) && !self.allow_full_network {
            return Err(ApiError::Forbidden(
                "full network access is disabled on this node".into(),
            ));
        }
        if options
            .share
            .as_ref()
            .is_some_and(|name| !self.shares.contains_key(name))
        {
            return Err(ApiError::ValidationError("unknown sandbox share".into()));
        }
        Ok(())
    }
}

#[derive(Clone, Serialize, Deserialize)]
struct Record {
    session: Session,
    owner: String,
    gateway: Option<Ipv4Addr>,
    kept: bool,
}

fn store(state: &AppState) -> ConfigStore {
    ConfigStore::new(&state.database)
}

async fn settings(state: &AppState) -> Result<Settings, ApiError> {
    Ok(store(state)
        .load_values(SETTINGS)
        .await?
        .into_iter()
        .next()
        .unwrap_or_default())
}

async fn records(state: &AppState) -> Result<Vec<Record>, ApiError> {
    Ok(store(state).load_values(SESSIONS).await?)
}

async fn record(state: &AppState, id: &str) -> Result<Option<Record>, ApiError> {
    if !id.starts_with("hxs") {
        return Ok(None);
    }
    Ok(records(state)
        .await?
        .into_iter()
        .find(|r| r.session.id == id))
}

fn directory(state: &AppState, id: &str) -> PathBuf {
    state.config.paths.vm_storage.join("sandbox").join(id)
}

pub fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/sandbox", get(list).post(start))
        .route("/api/sandbox/catalog", get(catalog))
        .route("/api/sandbox/settings", get(get_settings).put(put_settings))
        .route("/api/sandbox/:id", delete(stop))
        .route("/api/sandbox/:id/keep", post(keep))
        .route("/api/sandbox/:id/console", get(page))
        .route("/api/sandbox/:id/console/status", get(console::status))
        .route("/api/sandbox/:id/console/ticket", post(console::ticket))
}

async fn get_settings(State(state): State<Arc<AppState>>) -> Result<Json<Settings>, ApiError> {
    Ok(Json(settings(&state).await?))
}

async fn put_settings(
    State(state): State<Arc<AppState>>,
    Json(mut cfg): Json<Settings>,
) -> Result<Json<Settings>, ApiError> {
    let _lock = OPERATIONS.lock().await;
    cfg.validate()?;
    cfg.check_options(&cfg.defaults)?;
    for preset in cfg.presets.values() {
        cfg.check_options(preset)?;
    }
    for path in cfg.shares.values_mut() {
        *path = path.canonicalize()?;
        if !path.is_dir() || path.parent().is_none() {
            return Err(ApiError::ValidationError(
                "sandbox shares must point to a host directory below /".into(),
            ));
        }
    }
    if let Some(base) = &cfg.base {
        validate_base(&state, base).await?;
        if state
            .snapshot_scheduler
            .list_schedules()
            .await
            .iter()
            .any(|schedule| schedule.vm_id == *base)
        {
            return Err(ApiError::Conflict(
                "remove snapshot schedules for the sandbox base first".into(),
            ));
        }
    }
    if settings(&state).await?.base != cfg.base && records(&state).await?.iter().any(|r| !r.kept) {
        return Err(ApiError::Conflict(
            "stop active sandboxes before changing the base VM".into(),
        ));
    }
    store(&state).put(SETTINGS, "node", &cfg).await?;
    Ok(Json(cfg))
}

async fn catalog(State(state): State<Arc<AppState>>) -> Result<Json<serde_json::Value>, ApiError> {
    let cfg = settings(&state).await?;
    Ok(Json(json!({
        "configured": cfg.base.is_some(),
        "defaults": cfg.defaults,
        "presets": cfg.presets,
        "shares": cfg.shares.keys().collect::<Vec<_>>(),
        "allow_full_network": cfg.allow_full_network,
    })))
}

async fn validate_base(state: &AppState, id: &str) -> Result<VmConfig, ApiError> {
    let v = state.vm_manager.get_vm(id).await?;
    if record(state, id).await?.is_some_and(|r| !r.kept)
        || v.status != VmStatus::Stopped
        || QemuManager::process_running(id)
        || v.hypervisor != VmHypervisor::Qemu
        || v.architecture != VmArchitecture::X86_64
        || v.disks.len() != 1
        || v.display.protocol != DisplayProtocol::None
        || v.display.video == horcrux_common::VideoDevice::None
        || v.display.record_console
        || !v.hardware.guest_agent
    {
        return Err(ApiError::ValidationError("use a stopped x86_64 QEMU VM with one qcow2 disk, a video card, display protocol none, and the QEMU guest agent enabled".into()));
    }
    let mut hw = v.hardware.clone();
    hw.guest_agent = false;
    hw.cpu_type = None;
    hw.cpu_flags.clear();
    hw.boot.clear();
    hw.adv.vmgenid = None;
    if serde_json::to_value(hw)? != serde_json::to_value(horcrux_common::VmHardware::default())? {
        return Err(ApiError::ValidationError("the sandbox base requires i440FX, SeaBIOS and hardware without networks, attached media, passthrough or advanced devices".into()));
    }
    let disk = FsPath::new(&v.disks[0].path);
    if !disk.is_absolute()
        || disk.extension().is_none_or(|e| e != "qcow2")
        || !disk.symlink_metadata()?.file_type().is_file()
        || vm::qemu::cloudinit_seed(disk).exists()
    {
        return Err(ApiError::ValidationError(
            "use a local regular qcow2 file without a cloud-init seed".into(),
        ));
    }
    let path = horcrux_helper::proto::AbsPath::new(&disk.to_string_lossy())
        .map_err(|e| ApiError::ValidationError(e.to_string()))?;
    let reply = tokio::task::spawn_blocking(move || {
        horcrux_helper::client::backend().call(horcrux_helper::proto::Op::ImageInfo { path })
    })
    .await
    .map_err(|e| ApiError::Internal(e.to_string()))?
    .map_err(|_| ApiError::Conflict("could not read the sandbox base disk".into()))?;
    let info: serde_json::Value = serde_json::from_str(reply["text"].as_str().unwrap_or_default())?;
    if info["format"] != "qcow2"
        || info.get("backing-filename").is_some()
        || info.pointer("/format-specific/data/data-file").is_some()
    {
        return Err(ApiError::ValidationError(
            "use an independent qcow2 disk for the sandbox base".into(),
        ));
    }
    Ok(v)
}

async fn list(
    State(state): State<Arc<AppState>>,
    Extension(user): Extension<AuthUser>,
) -> Result<Json<Vec<Session>>, ApiError> {
    Ok(Json(
        records(&state)
            .await?
            .into_iter()
            .filter(|r| !r.kept && r.owner == user.user_id)
            .map(|r| r.session)
            .collect(),
    ))
}

async fn start(
    State(state): State<Arc<AppState>>,
    Extension(user): Extension<AuthUser>,
    Json(req): Json<Launch>,
) -> Result<Json<Session>, ApiError> {
    // The browser can cancel a launch request. Complete it and record the
    // expiry even if the caller disconnects while QEMU is starting.
    tokio::spawn(async move { launch(&state, user.user_id, req).await })
        .await
        .map_err(|e| ApiError::Internal(e.to_string()))?
        .map(Json)
}

async fn launch(state: &Arc<AppState>, owner: String, req: Launch) -> Result<Session, ApiError> {
    let _lock = OPERATIONS.lock().await;
    if guest_state::engine::stopping() {
        return Err(ApiError::Conflict("the node is stopping its guests".into()));
    }
    let started = Instant::now();
    let cfg = settings(state).await?;
    let base = cfg
        .base
        .as_deref()
        .ok_or_else(|| ApiError::Conflict("configure a sandbox base VM first".into()))?;
    let source = validate_base(state, base).await?;
    let settings = crate::console::hxc_settings::get();
    if !settings.enabled {
        return Err(ApiError::Conflict(
            "enable Horcrux Console on this node first".into(),
        ));
    }
    let mut opts = cfg.defaults.clone();
    if let Some(preset) = &req.preset {
        opts = opts.overlay(
            cfg.presets
                .get(preset)
                .cloned()
                .ok_or_else(|| ApiError::NotFound(format!("sandbox preset {preset}")))?,
        );
    }
    opts = opts.overlay(req.options);
    opts.share = opts.share.filter(|s| !s.is_empty());
    opts.startup_command = opts.startup_command.filter(|s| !s.is_empty());
    opts.memory_mb.get_or_insert(source.memory);
    opts.cpus.get_or_insert(source.cpus);
    opts.time_limit_secs.get_or_insert(cfg.max_time_secs);
    opts.clipboard.get_or_insert(false);
    let network = *opts.network.get_or_insert_default();
    cfg.check_options(&opts)?;
    let share = opts.share.as_ref().map(|name| &cfg.shares[name]);
    if let Some(path) = share {
        if !path.is_dir() || path.canonicalize()? != *path {
            return Err(ApiError::Conflict(
                "sandbox share directory has changed".into(),
            ));
        }
    }
    let records = records(state).await?;
    if records.iter().filter(|r| !r.kept).count() >= cfg.max_sessions {
        return Err(ApiError::Conflict(
            "the node's sandbox limit has been reached".into(),
        ));
    }
    let gateway = if network == Network::InternetOnly {
        vm::sandbox::check_network().await?;
        let used: HashSet<_> = records.iter().filter_map(|r| r.gateway).collect();
        let base = u32::from(cfg.link_pool);
        Some(
            (1..16_383)
                .map(|n| Ipv4Addr::from(base + n * 4 + 1))
                .find(|addr| !used.contains(addr))
                .ok_or_else(|| ApiError::Conflict("the sandbox link pool is full".into()))?,
        )
    } else {
        None
    };
    let id = format!("hxs{}", &uuid::Uuid::new_v4().simple().to_string()[..12]);
    let now = chrono::Utc::now().timestamp();
    let mut entry = Record {
        session: Session {
            id: id.clone(),
            console_url: format!("/api/sandbox/{id}/console"),
            started_at: now,
            expires_at: now + opts.time_limit_secs.unwrap() as i64,
            start_ms: 0,
            resumed: false,
            options: opts.clone(),
        },
        owner,
        gateway,
        kept: false,
    };
    store(state).put(SESSIONS, &id, &entry).await?;
    let result = async {
        let dir = directory(state, &id);
        tokio::fs::create_dir_all(&dir).await?;
        let cloner = vm::clone::VmCloneManager::new(dir.to_string_lossy().into());
        let mut vm = cloner
            .clone_vm(
                &source,
                vm::clone::CloneOptions {
                    id: Some(id.clone()),
                    name: format!("Sandbox {id}"),
                    mode: vm::clone::CloneMode::Linked,
                    start: false,
                    mac_addresses: None,
                    description: None,
                    network_config: None,
                },
            )
            .await?;
        vm.memory = opts.memory_mb.unwrap();
        vm.cpus = opts.cpus.unwrap();
        let saved = guest_state::engine::load_saved(state, guest_state::GuestKind::Vm, base);
        let mut warm = None;
        if share.is_none()
            && vm.memory == source.memory
            && vm.cpus == source.cpus
            && source.hardware.adv.vmgenid.is_some()
        {
            if let Some((file, metadata)) = saved
                .as_ref()
                .and_then(|s| s.state_file.as_deref().zip(s.vm.as_ref()))
            {
                let file = FsPath::new(file);
                match state
                    .vm_manager
                    .check_saved_state(base, file, metadata)
                    .await
                {
                    Ok(()) => warm = Some((file, metadata)),
                    Err(e) => tracing::warn!("sandbox base saved state is stale: {e}"),
                }
            }
        }
        state.vm_manager.import_vm(vm).await?;
        if let Some(gateway) = gateway {
            vm::sandbox::prepare_network(
                &id,
                gateway,
                Ipv4Addr::from(u32::from(gateway) + 1),
                cfg.dns,
                &cfg.blocked_ipv4,
            )
            .await?;
        }
        let vm = state
            .vm_manager
            .boot_sandbox(
                &id,
                network,
                share.map(PathBuf::as_path),
                warm,
                cfg.timeout(),
            )
            .await?;
        let disk = crate::console::runtime_disk(&vm)?;
        let availability = crate::console::hxc::availability(&settings, Some(disk.clone())).await;
        if let Some(reason) = availability.reason {
            return Err(ApiError::ServiceUnavailable(reason));
        }

        entry.session.start_ms = started.elapsed().as_millis() as u64;
        entry.session.started_at = chrono::Utc::now().timestamp();
        entry.session.expires_at = entry.session.started_at + opts.time_limit_secs.unwrap() as i64;
        entry.session.resumed = warm.is_some();
        store(state).put(SESSIONS, &id, &entry).await?;
        if let Some(command) = opts.startup_command {
            let socket = vm::display::DisplayRuntime::qga_socket(&disk);
            let budget = cfg.timeout();
            tokio::spawn(async move {
                let run = async {
                    while vm::devices::qga_exec(&socket, "guest-ping", json!({}), 2)
                        .await
                        .is_err()
                    {
                        tokio::time::sleep(Duration::from_secs(1)).await;
                    }
                    vm::devices::qga_exec(
                        &socket,
                        "guest-exec",
                        json!({"path": "/bin/sh", "arg": ["-lc", command]}),
                        10,
                    )
                    .await
                };
                if !matches!(tokio::time::timeout(budget, run).await, Ok(Ok(_))) {
                    tracing::warn!("sandbox {id}: the startup command could not be submitted");
                }
            });
        }
        Ok(entry.session.clone())
    }
    .await;
    if result.is_err() {
        if let Err(e) = cleanup(state, &entry).await {
            tracing::warn!("sandbox launch cleanup: {e:?}");
        }
    }
    result
}

async fn cleanup(state: &AppState, entry: &Record) -> Result<(), ApiError> {
    let id = &entry.session.id;
    if !entry.kept {
        state.vm_manager.discard_sandbox(id).await?;
        match tokio::fs::remove_dir_all(directory(state, id)).await {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
        let _ = tokio::fs::remove_file(vm::qemu::qemu_log(id)).await;
    }
    if entry.gateway.is_some() {
        vm::sandbox::remove_network(id).await?;
    }
    store(state).delete(SESSIONS, id).await?;
    Ok(())
}

async fn owned(state: &AppState, id: &str, user: &AuthUser) -> Result<Record, ApiError> {
    record(state, id)
        .await?
        .filter(|r| !r.kept && r.owner == user.user_id)
        .ok_or_else(|| ApiError::NotFound(format!("sandbox {id}")))
}

async fn stop(
    State(state): State<Arc<AppState>>,
    Extension(user): Extension<AuthUser>,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    let _lock = OPERATIONS.lock().await;
    cleanup(&state, &owned(&state, &id, &user).await?).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn keep(
    State(state): State<Arc<AppState>>,
    Extension(user): Extension<AuthUser>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<String>,
) -> Result<Json<VmConfig>, ApiError> {
    if !principal.has(Privilege::VmAllocate, "/vms") {
        return Err(ApiError::Forbidden(
            "keeping a sandbox requires VM.Allocate on /vms".into(),
        ));
    }
    let _lock = OPERATIONS.lock().await;
    let mut entry = owned(&state, &id, &user).await?;
    let vm = state
        .vm_manager
        .flatten_sandbox(&id, settings(&state).await?.timeout())
        .await?;
    if entry.gateway.is_some() {
        entry.kept = true;
        store(&state).put(SESSIONS, &id, &entry).await?;
    } else {
        store(&state).delete(SESSIONS, &id).await?;
    }
    Ok(Json(vm))
}

async fn page(Path(id): Path<String>, user: Option<Extension<AuthUser>>) -> Html<String> {
    Html(crate::console::hxc::page::sandbox_html(
        &id,
        &crate::api::hx_console::session_csrf(&user),
    ))
}

/// Existing VM management never mutates the base or manages a disposable
/// guest through a route that bypasses its owner and lifecycle.
pub async fn protect(
    State(state): State<Arc<AppState>>,
    params: Option<Path<std::collections::HashMap<String, String>>>,
    request: Request,
    next: Next,
) -> Response {
    let uri = request.uri().path().to_owned();
    let method = request.method().clone();
    let user = request.extensions().get::<AuthUser>().cloned();
    let Some(Path(params)) = params else {
        return next.run(request).await;
    };
    let Some(id) = params.get("id").or_else(|| params.get("vm_id")) else {
        return next.run(request).await;
    };
    // Sandbox launch/cleanup/keep are serialized with writes to the sandbox's
    // own VM (`hxs...`) and to the designated base VM. Every other VM's
    // writes must NOT queue here: this lock was held for a whole request,
    // so a Reboot/Shut down waiting up to a minute for a guest that ignores
    // ACPI blocked every Stop and Start on the node (a Stop clicked during
    // the wait sat invisible behind it, and was dropped when the browser
    // gave up).
    let writes_vm = !uri.starts_with("/api/sandbox/")
        && method != Method::GET
        && method != Method::HEAD
        && (uri.starts_with("/api/vms/") || uri.starts_with("/api/console/"));
    let _lock = if writes_vm && serialized_with_sandbox(&state, id).await {
        Some(OPERATIONS.lock().await)
    } else {
        None
    };
    let result = async {
        if uri.starts_with("/api/sandbox/") {
            if uri.ends_with("/console") || uri.contains("/console/") {
                let user = user.as_ref().ok_or(ApiError::AuthenticationFailed)?;
                owned(&state, id, user).await?;
            }
        } else if record(&state, id).await?.is_some_and(|r| !r.kept) {
            return Err(ApiError::NotFound(format!("VM {id}")));
        } else if method != Method::GET
            && method != Method::HEAD
            && settings(&state).await?.base.as_deref() == Some(id.as_str())
        {
            return Err(ApiError::Conflict(
                "the designated sandbox base is read-only".into(),
            ));
        }
        Ok(())
    }
    .await;
    match result {
        Ok(()) => next.run(request).await,
        Err(e) => e.into_response(),
    }
}

pub async fn clipboard(state: &AppState, id: &str, user: &AuthUser) -> Result<bool, ApiError> {
    Ok(owned(state, id, user)
        .await?
        .session
        .options
        .clipboard
        .unwrap_or(false))
}

/// Whether writes to VM `id` must wait for sandbox operations: a sandbox's
/// own VM, or the designated base VM.
async fn serialized_with_sandbox(state: &AppState, id: &str) -> bool {
    id.starts_with("hxs")
        || settings(state)
            .await
            .map(|s| s.base.as_deref() == Some(id))
            .unwrap_or(true)
}

pub async fn disposable_ids(state: &AppState) -> HashSet<String> {
    records(state)
        .await
        .unwrap_or_default()
        .into_iter()
        .filter(|r| !r.kept)
        .map(|r| r.session.id)
        .collect()
}

pub async fn managed_ids(state: &AppState) -> HashSet<String> {
    let mut ids = disposable_ids(state).await;
    if let Ok(cfg) = settings(state).await {
        ids.extend(cfg.base);
    }
    ids
}

pub async fn sweep(state: &AppState, all: bool) {
    let _lock = OPERATIONS.lock().await;
    match records(state).await {
        Ok(records) => {
            let now = chrono::Utc::now().timestamp();
            for r in records {
                let running = QemuManager::process_running(&r.session.id);
                if (!r.kept && (all || now >= r.session.expires_at)) || !running {
                    if let Err(e) = cleanup(state, &r).await {
                        tracing::warn!("sandbox {} cleanup: {e:?}", r.session.id);
                    }
                }
            }
        }
        Err(e) => tracing::warn!("sandbox lifecycle: {e:?}"),
    }
}

pub async fn console_closed(state: &AppState, id: &str) {
    let _lock = OPERATIONS.lock().await;
    if let Ok(Some(r)) = record(state, id).await {
        if !r.kept {
            if let Err(e) = cleanup(state, &r).await {
                tracing::warn!("sandbox {id} console cleanup: {e:?}");
            }
        }
    }
}
