//! Horcrux Console HTTP API and signalling (docs/design/horcrux-console.md).
//!
//! * `GET|PUT /api/console/settings`: the node's `[console]` settings
//!   (Sys.Audit / Sys.Modify on `/`).
//! * `GET /api/console/relay`: the node's relay (WAN access) and port
//!   mapping status (Sys.Audit on `/`).
//! * `GET /api/console/:vm/hxc`: the browser client.
//! * `GET /api/console/:vm/hxc/status`: can this VM be viewed, and why not.
//! * `POST /api/console/:vm/hxc/ticket` `{conn_id, profile?}`: a console
//!   ticket for the caller, bound to their API WebSocket connection; the
//!   input/clipboard/microphone rights are taken from their privileges
//!   (`VM.Console.Input`, `.Clipboard`, `.Audio.Mic`) when it is issued.
//! * `POST /api/console/:vm/hxc/local-ticket` `{uid, profile?}`: a ticket
//!   for the native viewer on this node, redeemable once on the local
//!   socket (`[console] local_socket`) by a peer with that Unix uid; it
//!   hands over the VM's frame ring (raw frames, no encode) and takes input.
//! * `GET /api/console/:vm/hxc/sessions`, `DELETE .../sessions/:id`.
//! * `/api/console/ct/:id/hxc` (page), `.../status`, `.../ticket`,
//!   `.../sessions[/:id]`: the same for an Incus/LXD system container's
//!   desktop (C6; the desktop agent inside it, reached through a proxy
//!   device; RBAC VM.Console* on `/containers/<id>`).
//! * `/api/console/host/:user/hxc` (page), `.../status`, `.../ticket`,
//!   `.../sessions[/:id]`: this computer's own desktop (C6, `hxc::host`);
//!   `:user` is a computer account or `me`. The signed-in account
//!   `<name>@pam` views its own session (a headless one is started when it
//!   has none); anyone else's needs Sys.Console.Desktop on `/nodes/<node>`
//!   and that user's consent. Consent answers are audited.
//! * `GET /api/vms/:id/console/guest-tools` (VM.Audit): can the node
//!   install the Horcrux guest tools into this VM (guest agent channel,
//!   tools CD attached), are they in use, the latest install.
//! * `POST /api/vms/:id/console/guest-tools/install` (VM.Config): install
//!   them now through the QEMU guest agent (Windows MSI, Linux
//!   .deb/.rpm/.apk from the tools CD); 202, then poll the GET. Audited.
//! * WebSocket `/api/ws` message `{"type":"console.offer","ticket","sdp"}`:
//!   redeems the ticket (same user, same connection, once, before expiry)
//!   and answers `ConsoleAnswer {session, sdp, grant, node}` or
//!   `ConsoleError {message}`.
//! * In a cluster (C4, `hx_cluster.rs`): a VM that runs on another member
//!   gets its ticket and session there (this node forwards; the media goes
//!   to that node), and `POST /api/console/resume/ticket` `{grant}` +
//!   `POST /api/console/resume/offer` `{ticket, sdp}` (public: the signed
//!   resume grant is the credential) re-establish a session after a
//!   failover or migration on whichever node runs the VM now.
//!
//! Every route sits under `/api/console/<vm>`, which RBAC already maps to
//! `VM.Console` on `/vms/<vm>`.
use crate::console::hxc_settings;
use crate::error::ApiError;
use crate::AppState;
use axum::{extract::State, routing::get, Extension, Json, Router};
use horcrux_common::console::ConsoleSettings;
use std::sync::Arc;

pub fn routes() -> Router<Arc<AppState>> {
    let r = Router::new().route("/api/console/settings", get(get_settings).put(put_settings));
    #[cfg(feature = "qemu")]
    let r = r
        .route("/api/console/relay", get(qemu::relay_status))
        .route("/api/console/recordings", get(qemu::recordings))
        .route(
            "/api/console/recordings/sweep",
            axum::routing::post(qemu::recordings_sweep),
        )
        .route(
            "/api/console/recordings/:rec_id",
            get(qemu::recording_download).delete(qemu::recording_delete),
        )
        .route("/api/console/ct/:ct_id/hxc", get(qemu::ct_page))
        .route("/api/console/ct/:ct_id/hxc/status", get(qemu::ct_status))
        .route(
            "/api/console/ct/:ct_id/hxc/ticket",
            axum::routing::post(qemu::ct_ticket),
        )
        .route(
            "/api/console/ct/:ct_id/hxc/sessions",
            get(qemu::ct_sessions),
        )
        .route(
            "/api/console/ct/:ct_id/hxc/sessions/:session_id",
            axum::routing::delete(qemu::ct_stop_session),
        )
        .route("/api/console/host/:user/hxc", get(qemu::host_page))
        .route("/api/console/host/:user/hxc/status", get(qemu::host_status))
        .route(
            "/api/console/host/:user/hxc/ticket",
            axum::routing::post(qemu::host_ticket),
        )
        .route(
            "/api/console/host/:user/hxc/sessions",
            get(qemu::host_sessions),
        )
        .route(
            "/api/console/host/:user/hxc/sessions/:session_id",
            axum::routing::delete(qemu::host_stop_session),
        )
        .route("/api/console/:vm_id/hxc", get(qemu::page))
        .route("/api/console/:vm_id/hxc/status", get(qemu::status))
        .route(
            "/api/console/:vm_id/hxc/ticket",
            axum::routing::post(qemu::ticket),
        )
        .route(
            "/api/console/:vm_id/hxc/local-ticket",
            axum::routing::post(qemu::local_ticket),
        )
        .route("/api/console/:vm_id/hxc/sessions", get(qemu::sessions))
        .route(
            "/api/console/:vm_id/hxc/sessions/:session_id",
            axum::routing::delete(qemu::stop_session),
        )
        .route(
            "/api/vms/:id/console/guest-tools",
            get(qemu::guest_tools_status),
        )
        .route(
            "/api/vms/:id/console/guest-tools/install",
            axum::routing::post(qemu::guest_tools_install),
        );
    r
}

/// Routes without a sign-in: the resume grant (or the ticket it bought) is
/// the credential. Merged outside the authenticated router.
pub fn public_routes() -> Router<Arc<AppState>> {
    let r = Router::new();
    #[cfg(feature = "qemu")]
    let r = r
        .route(
            "/api/console/resume/ticket",
            axum::routing::post(qemu::resume_ticket),
        )
        .route(
            "/api/console/resume/offer",
            axum::routing::post(qemu::resume_offer),
        );
    r
}

/// Refuse resume grant `gid` on this node until `until`.
#[cfg(feature = "qemu")]
pub fn broker_revoke(gid: &str, until: i64) {
    qemu::broker().revoke_grant(gid, until);
}

async fn get_settings() -> Json<ConsoleSettings> {
    Json(hxc_settings::get())
}

async fn put_settings(
    State(state): State<Arc<AppState>>,
    user: Option<Extension<crate::middleware::auth::AuthUser>>,
    Json(new): Json<ConsoleSettings>,
) -> Result<Json<ConsoleSettings>, ApiError> {
    let saved = hxc_settings::set(new).map_err(ApiError::ValidationError)?;
    #[cfg(feature = "qemu")]
    crate::console::hxc::relay::apply(&saved).await;
    state
        .audit_logger
        .log(crate::audit::AuditEvent {
            timestamp: chrono::Utc::now(),
            event_type: crate::audit::AuditEventType::ConfigChanged,
            severity: crate::audit::AuditSeverity::Info,
            user: user.map(|Extension(u)| u.username),
            source_ip: None,
            resource: Some("console".into()),
            action: "console settings changed".into(),
            result: crate::audit::AuditResult::Success,
            details: None,
            session_id: None,
        })
        .await;
    Ok(Json(saved))
}

/// Serve the same-host viewer socket (`[console] local_socket`).
#[cfg(feature = "qemu")]
pub async fn start_local_socket(state: &Arc<AppState>) {
    use crate::console::hxc::local::{self, LocalEvent};
    let path = std::path::PathBuf::from(hxc_settings::get().local_socket);
    let vms = state.vm_manager.clone();
    let resolve: local::Resolve = Arc::new(move |vm_id: String| {
        let vms = vms.clone();
        Box::pin(async move {
            let vm = vms.get_vm(&vm_id).await.map_err(|e| e.to_string())?;
            crate::console::runtime_disk(&vm).map_err(|e| e.to_string())
        })
    });
    let audit = state.audit_logger.clone();
    let on_event: local::OnEvent = Arc::new(move |ev: LocalEvent| {
        if !hxc_settings::get().audit_sessions {
            return;
        }
        use crate::audit::{AuditEvent, AuditEventType, AuditResult, AuditSeverity};
        let (kind, ok, user, vm, action, details, session) = match ev {
            LocalEvent::Started {
                user,
                vm,
                session,
                details,
            } => (
                AuditEventType::ConsoleSessionStarted,
                true,
                Some(user),
                Some(vm),
                "local console session started".to_string(),
                details,
                Some(session),
            ),
            LocalEvent::Ended {
                user,
                vm,
                session,
                details,
            } => (
                AuditEventType::ConsoleSessionEnded,
                true,
                Some(user),
                Some(vm),
                "local console session ended".to_string(),
                details,
                Some(session),
            ),
            LocalEvent::Refused { reason, uid } => (
                AuditEventType::ConsoleAccessDenied,
                false,
                None,
                None,
                "local console ticket refused".to_string(),
                format!("{reason} (uid {uid})"),
                None,
            ),
        };
        let audit = audit.clone();
        tokio::spawn(async move {
            audit
                .log(AuditEvent {
                    timestamp: chrono::Utc::now(),
                    event_type: kind,
                    severity: if ok {
                        AuditSeverity::Info
                    } else {
                        AuditSeverity::Warning
                    },
                    user,
                    source_ip: None,
                    resource: vm,
                    action,
                    result: if ok {
                        AuditResult::Success
                    } else {
                        AuditResult::Failure
                    },
                    details: Some(details),
                    session_id: session,
                })
                .await;
        });
    });
    if let Err(e) = local::serve(path, qemu::broker(), hxc_settings::get, resolve, on_event).await {
        tracing::warn!("Horcrux Console local socket not available: {e}");
    }
}

/// The `console.*` WebSocket side channel.
#[cfg(feature = "qemu")]
pub fn side_channel(state: &AppState) -> Arc<dyn crate::websocket::WsSideChannel> {
    Arc::new(qemu::Signalling {
        vm_manager: state.vm_manager.clone(),
        audit: state.audit_logger.clone(),
    })
}

/// Give the signalling side channel the full state (cluster forwarding,
/// grant revocation); set once at startup.
#[cfg(feature = "qemu")]
pub fn set_state(state: &Arc<AppState>) {
    let _ = qemu::STATE.set(state.clone());
    // this computer's desktop (C6): idle headless sessions are logged out
    qemu::sweep_headless_task(state.clone());
    // system containers (C6): console proxy devices an earlier run left
    #[cfg(any(feature = "lxd", feature = "incus"))]
    tokio::spawn(async move {
        crate::console::hxc::container::sweep(&hxc_settings::get()).await;
    });
    // recording retention: at start and every hour
    tokio::spawn(async move {
        loop {
            let s = hxc_settings::get().recording;
            let removed = tokio::task::spawn_blocking(move || {
                crate::console::hxc::record::sweep(&s, chrono::Utc::now())
            })
            .await
            .unwrap_or_default();
            if !removed.is_empty() {
                tracing::info!("console recordings past retention removed: {removed:?}");
            }
            tokio::time::sleep(std::time::Duration::from_secs(3600)).await;
        }
    });
}

#[cfg(feature = "qemu")]
mod qemu {
    use super::*;
    use crate::api::hx_cluster::{self, Located};
    use crate::audit::{AuditEvent, AuditEventType, AuditLogger, AuditResult, AuditSeverity};
    use crate::console::hxc::{self, session, Broker, HxcTicket};
    use crate::middleware::auth::AuthUser;
    use crate::middleware::console_grant::{self, ConsoleGrant};
    use axum::{extract::Path, http::HeaderMap};
    use horcrux_common::auth::Privilege;
    use horcrux_common::console::ConsoleProfile;
    use horcrux_common::VmHypervisor;
    use std::collections::HashMap;
    use std::sync::{Mutex, OnceLock};

    pub static STATE: OnceLock<Arc<AppState>> = OnceLock::new();

    /// Live session -> its resume grant id (revoked when the session is
    /// stopped by an administrator or closed by its user).
    fn session_grants() -> &'static Mutex<HashMap<String, String>> {
        static M: OnceLock<Mutex<HashMap<String, String>>> = OnceLock::new();
        M.get_or_init(Default::default)
    }

    async fn local_node(state: &AppState) -> String {
        state
            .cluster_manager
            .get_local_node_name()
            .await
            .unwrap_or_default()
    }

    fn api_error((status, msg): (u16, String)) -> ApiError {
        match status {
            400 => ApiError::BadRequest(msg),
            401 | 403 => ApiError::Forbidden(msg),
            404 => ApiError::NotFound(msg),
            409 => ApiError::Conflict(msg),
            422 => ApiError::ValidationError(msg),
            _ => ApiError::ServiceUnavailable(msg),
        }
    }

    /// A signed resume grant for the session `t` buys.
    fn grant_for(t: &HxcTicket) -> Option<(String, i64)> {
        if t.grant_id.is_empty() {
            return None;
        }
        let window = hxc_settings::get().cluster.resume_window_secs as i64;
        console_grant::sign(
            ConsoleGrant {
                typ: String::new(),
                gid: t.grant_id.clone(),
                vm: t.vm_id.clone(),
                user: t.username.clone(),
                uid: t.user_id.clone(),
                input: t.allow_input,
                clipboard: t.allow_clipboard,
                mic: t.allow_mic,
                files: t.allow_files,
                usb: t.allow_usb,
                profile: t.profile.name().to_string(),
                origin: t.origin.clone(),
                iat: 0,
                exp: 0,
            },
            window,
        )
        .map_err(|e| tracing::warn!("console: {e}"))
        .ok()
    }

    /// The node's console broker (tickets and live sessions).
    pub fn broker() -> &'static Broker {
        static B: OnceLock<Broker> = OnceLock::new();
        B.get_or_init(Broker::new)
    }

    async fn vm_disk(
        state: &AppState,
        vm_id: &str,
    ) -> Result<Option<std::path::PathBuf>, ApiError> {
        let vm = state.vm_manager.get_vm(vm_id).await?;
        if vm.hypervisor != VmHypervisor::Qemu {
            return Ok(None);
        }
        Ok(crate::console::runtime_disk(&vm).ok())
    }

    pub async fn page(
        State(state): State<Arc<AppState>>,
        Path(vm_id): Path<String>,
    ) -> Result<axum::response::Html<String>, ApiError> {
        // 404 for unknown VMs, like the other console pages; a VM on
        // another member of the cluster is served through this node
        if hx_cluster::locate(&state, &vm_id).await == Located::Unknown {
            state.vm_manager.get_vm(&vm_id).await?;
        }
        Ok(axum::response::Html(hxc::page::html(&vm_id)))
    }

    pub async fn status(
        State(state): State<Arc<AppState>>,
        Path(vm_id): Path<String>,
    ) -> Result<Json<hxc::Availability>, ApiError> {
        let settings = hxc_settings::get();
        match hx_cluster::locate(&state, &vm_id).await {
            Located::Remote { node, .. } => {
                // the guest's own node decides at ticket time
                let mut a = hxc::availability(&settings, None).await;
                a.available = settings.enabled;
                a.reason = (!settings.enabled).then(|| {
                    "The Horcrux Console is turned off on this node (Settings > Console)".into()
                });
                a.vm_has_dbus_display = true;
                a.node = Some(node);
                Ok(Json(a))
            }
            l @ (Located::Recovering | Located::Stopped) => {
                let mut a = hxc::availability(&settings, None).await;
                a.available = false;
                a.reason = Some(if l == Located::Recovering {
                    "The VM's node failed; the cluster is starting it on another node".into()
                } else {
                    "The VM is stopped (on another node of the cluster)".into()
                });
                Ok(Json(a))
            }
            _ => {
                let disk = vm_disk(&state, &vm_id).await?;
                let mut a = hxc::availability(&settings, disk).await;
                a.node = Some(local_node(&state).await);
                Ok(Json(a))
            }
        }
    }

    // ---------------------------------------------------- recordings (C5)

    /// `GET /api/console/recordings` (Sys.Audit on `/`).
    pub async fn recordings() -> Json<Vec<hxc::record::RecordingInfo>> {
        Json(hxc::record::list(&hxc_settings::get().recording))
    }

    fn rec_audit(user: &Option<Extension<AuthUser>>, id: &str, action: &str) -> AuditEvent {
        let mut e = event(
            AuditEventType::ConfigChanged,
            true,
            user.as_ref()
                .map(|Extension(u)| u.username.as_str())
                .unwrap_or(""),
            "",
            action.to_string(),
            Some(format!("recording={id}")),
            None,
        );
        e.resource = Some("console-recording".into());
        e
    }

    /// `GET /api/console/recordings/:id`: the video (Matroska), audited.
    pub async fn recording_download(
        State(state): State<Arc<AppState>>,
        Path(id): Path<String>,
        user: Option<Extension<AuthUser>>,
    ) -> Result<axum::response::Response, ApiError> {
        use axum::response::IntoResponse;
        let path = hxc::record::file_of(&hxc_settings::get().recording, &id)
            .ok_or_else(|| ApiError::NotFound(format!("recording {id}")))?;
        let file = tokio::fs::File::open(&path)
            .await
            .map_err(|e| ApiError::Internal(format!("{}: {e}", path.display())))?;
        let len = file.metadata().await.map(|m| m.len()).unwrap_or(0);
        state
            .audit_logger
            .log(rec_audit(&user, &id, "console recording downloaded"))
            .await;
        let stream = futures::stream::unfold(file, |mut f| async move {
            use tokio::io::AsyncReadExt;
            let mut buf = vec![0u8; 256 * 1024];
            match f.read(&mut buf).await {
                Ok(0) => None,
                Ok(n) => {
                    buf.truncate(n);
                    Some((Ok::<_, std::io::Error>(axum::body::Bytes::from(buf)), f))
                }
                Err(e) => Some((Err(e), f)),
            }
        });
        Ok((
            [
                (
                    axum::http::header::CONTENT_TYPE,
                    "video/x-matroska".to_string(),
                ),
                (axum::http::header::CONTENT_LENGTH, len.to_string()),
                (
                    axum::http::header::CONTENT_DISPOSITION,
                    format!("attachment; filename=\"horcrux-console-{id}.mkv\""),
                ),
            ],
            axum::body::Body::from_stream(stream),
        )
            .into_response())
    }

    /// `DELETE /api/console/recordings/:id` (Sys.Modify on `/`), audited.
    pub async fn recording_delete(
        State(state): State<Arc<AppState>>,
        Path(id): Path<String>,
        user: Option<Extension<AuthUser>>,
    ) -> Result<axum::http::StatusCode, ApiError> {
        let s = hxc_settings::get().recording;
        if hxc::record::list(&s).iter().any(|r| r.id == id && r.active) {
            return Err(ApiError::Conflict(
                "this recording is still being written (its session runs)".into(),
            ));
        }
        if !hxc::record::delete(&s, &id) {
            return Err(ApiError::NotFound(format!("recording {id}")));
        }
        state
            .audit_logger
            .log(rec_audit(&user, &id, "console recording deleted"))
            .await;
        Ok(axum::http::StatusCode::NO_CONTENT)
    }

    /// `POST /api/console/recordings/sweep` (Sys.Modify): apply the
    /// retention now; answers the removed recordings.
    pub async fn recordings_sweep(
        State(state): State<Arc<AppState>>,
        user: Option<Extension<AuthUser>>,
    ) -> Json<Vec<String>> {
        let s = hxc_settings::get().recording;
        let removed =
            tokio::task::spawn_blocking(move || hxc::record::sweep(&s, chrono::Utc::now()))
                .await
                .unwrap_or_default();
        for id in &removed {
            state
                .audit_logger
                .log(rec_audit(
                    &user,
                    id,
                    "console recording removed (retention)",
                ))
                .await;
        }
        Json(removed)
    }

    #[derive(serde::Deserialize)]
    pub struct TicketRequest {
        conn_id: String,
        #[serde(default)]
        profile: Option<ConsoleProfile>,
        /// The client's window in pixels: a headless desktop session's
        /// virtual monitor starts at this size (this computer's desktop).
        #[serde(default)]
        width: Option<u32>,
        #[serde(default)]
        height: Option<u32>,
    }

    pub async fn relay_status() -> Json<hxc::relay::RelayStatus> {
        Json(hxc::relay::status(&hxc_settings::get()))
    }

    #[derive(serde::Serialize, Default)]
    pub struct TicketResponse {
        /// ICE servers (the node's relay with this session's credentials)
        /// when WAN access is on; empty otherwise.
        ice_servers: Vec<hxc::relay::IceServer>,
        /// `relay` when clients must use the relay only, else `all`.
        ice_transport_policy: &'static str,
        ticket: String,
        expires_at: i64,
        profile: ConsoleProfile,
        input: bool,
        clipboard: bool,
        microphone: bool,
        /// File/drive transfer and print jobs (VM.Console.Files).
        files: bool,
        /// USB redirection (VM.Console.USB).
        usb: bool,
        /// The node that runs the session (the guest's node).
        node: String,
    }

    pub async fn ticket(
        State(state): State<Arc<AppState>>,
        Path(vm_id): Path<String>,
        uri: axum::http::Uri,
        headers: HeaderMap,
        user: Option<Extension<AuthUser>>,
        principal: Option<Extension<crate::auth::store::Principal>>,
        Json(req): Json<TicketRequest>,
    ) -> Result<Json<serde_json::Value>, ApiError> {
        let Extension(user) = user.ok_or(ApiError::AuthenticationFailed)?;
        let settings = hxc_settings::get();
        if req.conn_id.trim().is_empty() || req.conn_id.len() > 64 {
            return Err(ApiError::BadRequest("conn_id is required".into()));
        }
        let acl_path = format!("/vms/{vm_id}");
        // Cluster service tokens carry no principal; they never get input.
        let has = |p: Privilege| {
            principal
                .as_ref()
                .map(|Extension(pr)| pr.has(p, &acl_path))
                .unwrap_or(false)
        };
        let profile = req.profile.unwrap_or(settings.default_profile);
        let origin = local_node(&state).await;
        match hx_cluster::locate(&state, &vm_id).await {
            Located::Unknown => {
                return Err(ApiError::NotFound(format!("VM {vm_id}")));
            }
            Located::Recovering => {
                return Err(ApiError::ServiceUnavailable(
                    "The VM's node failed; the cluster is starting it on another node".into(),
                ));
            }
            Located::Stopped => {
                return Err(ApiError::Conflict(format!(
                    "VM {vm_id} is stopped (on another node of the cluster)"
                )));
            }
            Located::Remote { node, base } => {
                // The guest runs on another member: it issues the ticket
                // (its relay, its candidates) for a grant signed here with
                // this node's view of the user's rights.
                let (grant, _) = console_grant::sign(
                    ConsoleGrant {
                        typ: String::new(),
                        gid: uuid::Uuid::new_v4().simple().to_string(),
                        vm: vm_id.clone(),
                        user: user.username.clone(),
                        uid: user.user_id.clone(),
                        input: has(Privilege::VmConsoleInput),
                        clipboard: has(Privilege::VmConsoleClipboard),
                        mic: has(Privilege::VmConsoleAudioMic),
                        files: has(Privilege::VmConsoleFiles),
                        usb: has(Privilege::VmConsoleUsb),
                        profile: profile.name().to_string(),
                        origin,
                        iat: 0,
                        exp: 0,
                    },
                    settings.cluster.resume_window_secs as i64,
                )
                .map_err(ApiError::Internal)?;
                let mut v = hx_cluster::forward(
                    &base,
                    "/api/console/resume/ticket",
                    &serde_json::json!({"grant": grant, "resume": false}),
                )
                .await
                .map_err(api_error)?;
                let ticket = v["ticket"].as_str().unwrap_or_default().to_string();
                if ticket.is_empty() {
                    return Err(ApiError::ServiceUnavailable(
                        "the guest's node answered without a ticket".into(),
                    ));
                }
                hx_cluster::remember_forward(
                    &ticket,
                    hx_cluster::Forward {
                        node: node.clone(),
                        base,
                        user_id: user.user_id.clone(),
                        conn_id: req.conn_id.clone(),
                        expires_at: v["expires_at"].as_i64().unwrap_or(0),
                    },
                );
                v["node"] = serde_json::json!(node);
                front_relay(&mut v, &uri, &headers);
                return Ok(Json(v));
            }
            Located::Local => {}
        }
        let disk = vm_disk(&state, &vm_id).await?;
        let avail = hxc::availability(&settings, disk).await;
        if let Some(reason) = avail.reason {
            return Err(ApiError::ServiceUnavailable(reason));
        }
        let (ips, relay_tag, ice_servers) = ice_for(&settings, &uri, &headers).await;
        let t = broker()
            .issue(
                HxcTicket {
                    ticket: String::new(),
                    vm_id: vm_id.clone(),
                    user_id: user.user_id.clone(),
                    username: user.username.clone(),
                    conn_id: req.conn_id,
                    profile,
                    allow_input: has(Privilege::VmConsoleInput),
                    allow_clipboard: has(Privilege::VmConsoleClipboard),
                    allow_mic: has(Privilege::VmConsoleAudioMic),
                    allow_files: has(Privilege::VmConsoleFiles),
                    allow_usb: has(Privilege::VmConsoleUsb),
                    candidate_ips: ips,
                    relay_tag,
                    expires_at: 0,
                    grant_id: uuid::Uuid::new_v4().simple().to_string(),
                    origin: origin.clone(),
                    resumed: false,
                },
                settings.ticket_lifetime_secs,
            )
            .await;
        Ok(Json(ticket_json(&t, ice_servers, origin)))
    }

    fn ticket_json(
        t: &HxcTicket,
        ice_servers: Vec<hxc::relay::IceServer>,
        node: String,
    ) -> serde_json::Value {
        let policy = if !ice_servers.is_empty() && hxc::relay::force_relay() {
            "relay"
        } else {
            "all"
        };
        serde_json::to_value(TicketResponse {
            ice_servers,
            ice_transport_policy: policy,
            ticket: t.ticket.clone(),
            expires_at: t.expires_at,
            profile: t.profile,
            input: t.allow_input,
            clipboard: t.allow_clipboard,
            microphone: t.allow_mic,
            files: t.allow_files,
            usb: t.allow_usb,
            node,
        })
        .unwrap_or_default()
    }

    /// ICE candidates and relay credentials for a client that reached this
    /// node as `host` (HTTP/1.1 sends Host; HTTP/2, browsers over TLS,
    /// carries the authority in the request URI instead).
    async fn ice_for(
        settings: &horcrux_common::console::ConsoleSettings,
        uri: &axum::http::Uri,
        headers: &HeaderMap,
    ) -> (Vec<std::net::IpAddr>, String, Vec<hxc::relay::IceServer>) {
        let host = headers
            .get(axum::http::header::HOST)
            .and_then(|h| h.to_str().ok())
            .map(str::to_string)
            .or_else(|| uri.authority().map(|a| a.to_string()));
        let ips = hxc::candidate_ips(settings, host.as_deref()).await;
        let relay_tag = if hxc::relay::running() {
            uuid::Uuid::new_v4().simple().to_string()
        } else {
            String::new()
        };
        let ice_servers = if relay_tag.is_empty() {
            Vec::new()
        } else {
            hxc::relay::ice_servers(host.as_deref(), &relay_tag)
        };
        (ips, relay_tag, ice_servers)
    }

    /// A ticket the guest's node issued for a client of this node: when
    /// this node runs the relay (WAN access), the client uses it (the
    /// address the client reached, e.g. the cluster's floating address,
    /// is the one the router forwards); the relay forwards to the guest's
    /// node on the LAN. The credentials expire with
    /// `wan.relay_credential_lifetime_secs`.
    fn front_relay(v: &mut serde_json::Value, uri: &axum::http::Uri, headers: &HeaderMap) {
        if !hxc::relay::running() {
            return;
        }
        let host = headers
            .get(axum::http::header::HOST)
            .and_then(|h| h.to_str().ok())
            .map(str::to_string)
            .or_else(|| uri.authority().map(|a| a.to_string()));
        let tag = uuid::Uuid::new_v4().simple().to_string();
        let servers = hxc::relay::ice_servers(host.as_deref(), &tag);
        if servers.is_empty() {
            return;
        }
        v["ice_servers"] = serde_json::to_value(servers).unwrap_or_default();
        v["ice_transport_policy"] = serde_json::json!(if hxc::relay::force_relay() {
            "relay"
        } else {
            "all"
        });
    }

    #[derive(serde::Deserialize)]
    pub struct ResumeTicketRequest {
        grant: String,
        /// The client lost its session and re-establishes it (audited as
        /// a resume); false when another member forwards a first ticket.
        #[serde(default)]
        resume: bool,
    }

    /// `POST /api/console/resume/ticket` `{grant, resume?}` (no sign-in).
    pub async fn resume_ticket(
        State(state): State<Arc<AppState>>,
        uri: axum::http::Uri,
        headers: HeaderMap,
        Json(req): Json<ResumeTicketRequest>,
    ) -> Result<Json<serde_json::Value>, ApiError> {
        let g = match console_grant::verify(&req.grant) {
            Ok(g) => g,
            Err(e) => {
                deny(&state, "", "", e.clone()).await;
                return Err(ApiError::Forbidden(e));
            }
        };
        if broker().grant_revoked(&g.gid) {
            let msg = "this console session was ended; open the console again".to_string();
            deny(&state, &g.user, &g.vm, msg.clone()).await;
            return Err(ApiError::Forbidden(msg));
        }
        let settings = hxc_settings::get();
        // this computer's own desktop: only this node has it
        if let Some(target) = hxc::host::host_of(&g.vm) {
            let target = target.to_string();
            return host_resume_ticket(&state, g, target, req.resume, &uri, &headers).await;
        }
        // a system container's desktop: served by the node that has it
        if let Some(ct) = hxc::container_of(&g.vm) {
            let ct = ct.to_string();
            return ct_resume_ticket(&state, g, ct, req.resume, &uri, &headers).await;
        }
        match hx_cluster::locate(&state, &g.vm).await {
            Located::Unknown => {
                return Err(ApiError::NotFound(format!(
                    "VM {} does not exist on any node of the cluster",
                    g.vm
                )))
            }
            // its node failed: HA is restarting it elsewhere (retry)
            Located::Recovering => {
                return Err(ApiError::ServiceUnavailable(format!(
                    "VM {} is being restarted on another node",
                    g.vm
                )))
            }
            Located::Stopped => return Err(ApiError::Conflict(format!("VM {} is stopped", g.vm))),
            Located::Remote { node, base } => {
                if headers.contains_key(hx_cluster::HOP_HEADER) {
                    return Err(ApiError::Conflict(format!(
                        "VM {} runs on {node}, not on this node",
                        g.vm
                    )));
                }
                let mut v = hx_cluster::forward(
                    &base,
                    "/api/console/resume/ticket",
                    &serde_json::json!({"grant": req.grant, "resume": req.resume}),
                )
                .await
                .map_err(api_error)?;
                if let Some(t) = v["ticket"].as_str() {
                    hx_cluster::remember_forward(
                        t,
                        hx_cluster::Forward {
                            node: node.clone(),
                            base,
                            user_id: String::new(),
                            conn_id: String::new(),
                            expires_at: v["expires_at"].as_i64().unwrap_or(0),
                        },
                    );
                }
                v["node"] = serde_json::json!(node);
                front_relay(&mut v, &uri, &headers);
                return Ok(Json(v));
            }
            Located::Local => {}
        }
        if !crate::vm::qemu::QemuManager::process_running(&g.vm) {
            return Err(ApiError::Conflict(format!("VM {} is stopped", g.vm)));
        }
        let disk = vm_disk(&state, &g.vm).await?;
        let avail = hxc::availability(&settings, disk).await;
        if let Some(reason) = avail.reason {
            // e.g. the guest is still starting after a failover: retry
            return Err(ApiError::ServiceUnavailable(reason));
        }
        // This node's own view of the user, when it knows them: a grant
        // never gives more than this node would (disabled account, no
        // VM.Console here = refused).
        let acl_path = format!("/vms/{}", g.vm);
        let pool = state.database.pool();
        let (input, clipboard, mic, files, usb) =
            match crate::auth::store::find_user(pool, &g.user).await {
                Ok(Some(u)) => {
                    if !u.enabled {
                        let msg = "this account is disabled".to_string();
                        deny(&state, &g.user, &g.vm, msg.clone()).await;
                        return Err(ApiError::Forbidden(msg));
                    }
                    let p = crate::auth::store::Principal::load(pool, &u.id)
                        .await
                        .map_err(|e| ApiError::Internal(e.to_string()))?;
                    if !p.has(Privilege::VmConsole, &acl_path) {
                        let msg = format!("{} has no VM.Console on {acl_path} here", g.user);
                        deny(&state, &g.user, &g.vm, msg.clone()).await;
                        return Err(ApiError::Forbidden(msg));
                    }
                    (
                        g.input && p.has(Privilege::VmConsoleInput, &acl_path),
                        g.clipboard && p.has(Privilege::VmConsoleClipboard, &acl_path),
                        g.mic && p.has(Privilege::VmConsoleAudioMic, &acl_path),
                        g.files && p.has(Privilege::VmConsoleFiles, &acl_path),
                        g.usb && p.has(Privilege::VmConsoleUsb, &acl_path),
                    )
                }
                _ => (g.input, g.clipboard, g.mic, g.files, g.usb),
            };
        let (ips, relay_tag, ice_servers) = ice_for(&settings, &uri, &headers).await;
        let profile = serde_json::from_value::<ConsoleProfile>(serde_json::json!(g.profile))
            .unwrap_or(settings.default_profile);
        let t = broker()
            .issue(
                HxcTicket {
                    ticket: String::new(),
                    vm_id: g.vm.clone(),
                    user_id: g.uid.clone(),
                    username: g.user.clone(),
                    conn_id: format!("grant:{}", g.gid),
                    profile,
                    allow_input: input,
                    allow_clipboard: clipboard,
                    allow_mic: mic,
                    allow_files: files,
                    allow_usb: usb,
                    candidate_ips: ips,
                    relay_tag,
                    expires_at: 0,
                    grant_id: g.gid.clone(),
                    origin: g.origin.clone(),
                    resumed: req.resume,
                },
                settings.ticket_lifetime_secs,
            )
            .await;
        Ok(Json(ticket_json(&t, ice_servers, local_node(&state).await)))
    }

    /// A resume grant for a container's desktop (the session was lost,
    /// e.g. the network dropped): a new ticket on this node, never with
    /// more rights than this node gives the user now.
    async fn ct_resume_ticket(
        state: &Arc<AppState>,
        g: ConsoleGrant,
        ct_id: String,
        resume: bool,
        uri: &axum::http::Uri,
        headers: &HeaderMap,
    ) -> Result<Json<serde_json::Value>, ApiError> {
        let settings = hxc_settings::get();
        let c = state.container_manager.get_container(&ct_id).await?;
        if c.status != horcrux_common::ContainerStatus::Running {
            return Err(ApiError::Conflict(format!(
                "container {ct_id} is not running"
            )));
        }
        let acl = ct_acl(&ct_id);
        let pool = state.database.pool();
        let (input, clipboard, files) = match crate::auth::store::find_user(pool, &g.user).await {
            Ok(Some(u)) => {
                if !u.enabled {
                    let msg = "this account is disabled".to_string();
                    deny(state, &g.user, &g.vm, msg.clone()).await;
                    return Err(ApiError::Forbidden(msg));
                }
                let p = crate::auth::store::Principal::load(pool, &u.id)
                    .await
                    .map_err(|e| ApiError::Internal(e.to_string()))?;
                if !p.has(Privilege::VmConsole, &acl) {
                    let msg = format!("{} has no VM.Console on {acl} here", g.user);
                    deny(state, &g.user, &g.vm, msg.clone()).await;
                    return Err(ApiError::Forbidden(msg));
                }
                (
                    g.input && p.has(Privilege::VmConsoleInput, &acl),
                    g.clipboard && p.has(Privilege::VmConsoleClipboard, &acl),
                    g.files && p.has(Privilege::VmConsoleFiles, &acl),
                )
            }
            _ => {
                let msg = format!("{} is not a user of this node", g.user);
                deny(state, &g.user, &g.vm, msg.clone()).await;
                return Err(ApiError::Forbidden(msg));
            }
        };
        let (ips, relay_tag, ice_servers) = ice_for(&settings, uri, headers).await;
        let profile = serde_json::from_value::<ConsoleProfile>(serde_json::json!(g.profile))
            .unwrap_or(settings.default_profile);
        let t = broker()
            .issue(
                HxcTicket {
                    ticket: String::new(),
                    vm_id: g.vm.clone(),
                    user_id: g.uid.clone(),
                    username: g.user.clone(),
                    conn_id: format!("grant:{}", g.gid),
                    profile,
                    allow_input: input,
                    allow_clipboard: clipboard,
                    allow_mic: false,
                    allow_files: files,
                    allow_usb: false,
                    candidate_ips: ips,
                    relay_tag,
                    expires_at: 0,
                    grant_id: g.gid.clone(),
                    origin: g.origin.clone(),
                    resumed: resume,
                },
                settings.ticket_lifetime_secs,
            )
            .await;
        Ok(Json(ticket_json(&t, ice_servers, local_node(state).await)))
    }

    #[derive(serde::Deserialize)]
    pub struct ResumeOfferRequest {
        ticket: String,
        sdp: String,
    }

    /// `POST /api/console/resume/offer` `{ticket, sdp}`: start the session
    /// a grant ticket bought (here, or on the node that issued it).
    pub async fn resume_offer(
        State(state): State<Arc<AppState>>,
        Json(req): Json<ResumeOfferRequest>,
    ) -> Result<Json<serde_json::Value>, ApiError> {
        if req.sdp.is_empty() || req.sdp.len() > 64 * 1024 {
            return Err(ApiError::BadRequest("an SDP offer is required".into()));
        }
        match broker().redeem_grant(&req.ticket).await {
            Ok(t) => {
                let sig = Signalling {
                    vm_manager: state.vm_manager.clone(),
                    audit: state.audit_logger.clone(),
                };
                let (session, sdp, grant) = sig
                    .start_session(t, &req.sdp)
                    .await
                    .map_err(ApiError::ServiceUnavailable)?;
                Ok(Json(serde_json::json!({
                    "session": session, "sdp": sdp,
                    "grant": grant.as_ref().map(|g| g.0.clone()),
                    "grant_expires_at": grant.map(|g| g.1),
                    "node": local_node(&state).await,
                })))
            }
            Err(hxc::RedeemError::Unknown) => match hx_cluster::take_forward(&req.ticket, "", "") {
                Some(Ok(f)) => {
                    let mut v = hx_cluster::forward(
                        &f.base,
                        "/api/console/resume/offer",
                        &serde_json::json!({"ticket": req.ticket, "sdp": req.sdp}),
                    )
                    .await
                    .map_err(api_error)?;
                    v["node"] = serde_json::json!(f.node);
                    Ok(Json(v))
                }
                Some(Err(e)) => Err(ApiError::Forbidden(e)),
                None => Err(ApiError::NotFound(hxc::RedeemError::Unknown.to_string())),
            },
            Err(e) => Err(ApiError::Forbidden(e.to_string())),
        }
    }

    async fn deny(state: &AppState, user: &str, vm: &str, why: String) {
        if !hxc_settings::get().audit_sessions {
            return;
        }
        state
            .audit_logger
            .log(event(
                AuditEventType::ConsoleAccessDenied,
                false,
                user,
                vm,
                "console resume refused".into(),
                Some(why),
                None,
            ))
            .await;
    }

    #[derive(serde::Deserialize)]
    pub struct LocalTicketRequest {
        /// Unix uid of the viewer process that will redeem the ticket.
        uid: u32,
        #[serde(default)]
        profile: Option<ConsoleProfile>,
    }

    #[derive(serde::Serialize)]
    pub struct LocalTicketResponse {
        ticket: String,
        expires_at: i64,
        profile: ConsoleProfile,
        input: bool,
        socket: String,
    }

    pub async fn local_ticket(
        State(state): State<Arc<AppState>>,
        Path(vm_id): Path<String>,
        user: Option<Extension<AuthUser>>,
        principal: Option<Extension<crate::auth::store::Principal>>,
        Json(req): Json<LocalTicketRequest>,
    ) -> Result<Json<LocalTicketResponse>, ApiError> {
        let Extension(user) = user.ok_or(ApiError::AuthenticationFailed)?;
        let settings = hxc_settings::get();
        if !settings.enabled {
            return Err(ApiError::ServiceUnavailable(
                "The Horcrux Console is turned off on this node (Settings > Console)".into(),
            ));
        }
        let disk = vm_disk(&state, &vm_id).await?.ok_or_else(|| {
            ApiError::ServiceUnavailable("Only QEMU VMs have the Horcrux Console".into())
        })?;
        if !hxc::vm_dbus_display(&disk).await {
            return Err(ApiError::ServiceUnavailable(
                "This VM is not running with the D-Bus display; start (or restart) it".into(),
            ));
        }
        let acl_path = format!("/vms/{vm_id}");
        let has = |p: Privilege| {
            principal
                .as_ref()
                .map(|Extension(pr)| pr.has(p, &acl_path))
                .unwrap_or(false)
        };
        let t = broker()
            .issue(
                HxcTicket {
                    ticket: String::new(),
                    vm_id: vm_id.clone(),
                    user_id: user.user_id.clone(),
                    username: user.username.clone(),
                    conn_id: format!("local:{}", req.uid),
                    profile: req.profile.unwrap_or(settings.default_profile),
                    allow_input: has(Privilege::VmConsoleInput),
                    allow_clipboard: has(Privilege::VmConsoleClipboard),
                    allow_mic: has(Privilege::VmConsoleAudioMic),
                    allow_files: has(Privilege::VmConsoleFiles),
                    allow_usb: has(Privilege::VmConsoleUsb),
                    candidate_ips: Vec::new(),
                    // Same-host viewers use the local socket, never the relay.
                    relay_tag: String::new(),
                    expires_at: 0,
                    // The viewer is on this node: nothing to resume elsewhere.
                    grant_id: String::new(),
                    origin: String::new(),
                    resumed: false,
                },
                settings.ticket_lifetime_secs,
            )
            .await;
        Ok(Json(LocalTicketResponse {
            ticket: t.ticket,
            expires_at: t.expires_at,
            profile: t.profile,
            input: t.allow_input,
            socket: settings.local_socket,
        }))
    }

    pub async fn sessions(Path(vm_id): Path<String>) -> Json<Vec<hxc::SessionInfo>> {
        Json(broker().sessions(Some(&vm_id)).await)
    }

    pub async fn stop_session(
        State(state): State<Arc<AppState>>,
        Path((vm_id, session_id)): Path<(String, String)>,
    ) -> Result<axum::http::StatusCode, ApiError> {
        if broker().stop(Some(&vm_id), Some(&session_id)).await == 0 {
            return Err(ApiError::NotFound(format!("console session {session_id}")));
        }
        // an administrator ended it: the client must not resume it anywhere
        revoke_session_grant(&state, &session_id).await;
        Ok(axum::http::StatusCode::NO_CONTENT)
    }

    async fn revoke_session_grant(state: &Arc<AppState>, session_id: &str) {
        let gid = session_grants()
            .lock()
            .ok()
            .and_then(|mut m| m.remove(session_id));
        if let Some(gid) = gid {
            let until = chrono::Utc::now().timestamp()
                + hxc_settings::get().cluster.resume_window_secs as i64;
            broker().revoke_grant(&gid, until);
            hx_cluster::broadcast_revoke(state, &gid, until).await;
        }
    }

    #[derive(serde::Serialize)]
    pub struct GuestToolsStatus {
        vm: String,
        running: bool,
        /// The VM has the QEMU guest agent channel and the agent answers.
        guest_agent: bool,
        guest_os: Option<String>,
        /// The guest tools CD is attached to this run of the VM.
        tools_cd: bool,
        /// The guest-tools port exists in this run.
        tools_port: bool,
        /// A live console session uses the tools (their OS and version).
        in_use: Option<String>,
        auto_install: bool,
        /// Why an install can't run now (None = it can).
        blocked: Option<String>,
        last_install: Option<hxc::deliver::InstallState>,
    }

    async fn tools_status(state: &AppState, vm_id: &str) -> Result<GuestToolsStatus, ApiError> {
        let vm = state.vm_manager.get_vm(vm_id).await?;
        let settings = hxc_settings::get();
        let mut st = GuestToolsStatus {
            vm: vm_id.to_string(),
            running: false,
            guest_agent: false,
            guest_os: None,
            tools_cd: false,
            tools_port: false,
            in_use: None,
            auto_install: settings.guest_tools_auto_install,
            blocked: None,
            last_install: hxc::deliver::last_install(vm_id),
        };
        if vm.hypervisor != VmHypervisor::Qemu {
            st.blocked = Some("the Horcrux guest tools are for QEMU VMs".into());
            return Ok(st);
        }
        let disk = crate::console::runtime_disk(&vm).ok();
        let rt = match &disk {
            Some(d) => crate::vm::display::DisplayRuntime::load(d).await.ok(),
            None => None,
        };
        st.running = crate::vm::qemu::QemuManager::process_running(&vm.id) && rt.is_some();
        if let (Some(d), Some(rt)) = (&disk, &rt) {
            st.tools_cd = rt.guest_tools_iso.is_some();
            st.tools_port = rt.guest_tools_socket.is_some();
            let qga = crate::vm::display::DisplayRuntime::qga_socket(d);
            if st.running && qga.exists() {
                if let Ok(os) =
                    crate::vm::devices::qga_exec(&qga, "guest-get-osinfo", serde_json::json!({}), 5)
                        .await
                {
                    st.guest_agent = true;
                    st.guest_os = os
                        .get("pretty-name")
                        .or_else(|| os.get("name"))
                        .and_then(|v| v.as_str())
                        .map(str::to_string);
                }
            }
        }
        st.in_use = broker()
            .sessions(Some(vm_id))
            .await
            .into_iter()
            .find_map(|s| s.stats.guest_tools.clone());
        st.blocked = if !st.running {
            Some("the VM is not running".into())
        } else if !st.tools_cd {
            Some("this run of the VM has no guest tools CD (the node needs the guest tools image, [console] guest_tools_iso; restart the VM after installing it)".into())
        } else if !st.guest_agent {
            Some("the QEMU guest agent does not answer (enable \"QEMU guest agent\" in the VM's hardware and install qemu-guest-agent / the virtio-win guest agent in the guest)".into())
        } else if st
            .last_install
            .as_ref()
            .map(|l| l.state == "installing")
            .unwrap_or(false)
        {
            Some("an install is already running".into())
        } else {
            None
        };
        Ok(st)
    }

    pub async fn guest_tools_status(
        State(state): State<Arc<AppState>>,
        Path(vm_id): Path<String>,
    ) -> Result<Json<GuestToolsStatus>, ApiError> {
        Ok(Json(tools_status(&state, &vm_id).await?))
    }

    pub async fn guest_tools_install(
        State(state): State<Arc<AppState>>,
        Path(vm_id): Path<String>,
        user: Option<Extension<AuthUser>>,
    ) -> Result<(axum::http::StatusCode, Json<GuestToolsStatus>), ApiError> {
        let Extension(user) = user.ok_or(ApiError::AuthenticationFailed)?;
        let st = tools_status(&state, &vm_id).await?;
        if let Some(reason) = &st.blocked {
            return Err(ApiError::Conflict(reason.clone()));
        }
        let vm = state.vm_manager.get_vm(&vm_id).await?;
        let disk = crate::console::runtime_disk(&vm)?;
        let qga = crate::vm::display::DisplayRuntime::qga_socket(&disk);
        // Record "installing" before spawning: the 202 below must already
        // show it (the spawned task may not have run yet when we answer),
        // and a refused second request is not audited as requested.
        let ticket =
            hxc::deliver::begin_install(&vm_id, &user.username).map_err(ApiError::Conflict)?;
        let audit = state.audit_logger.clone();
        audit
            .log(event(
                AuditEventType::GuestToolsInstall,
                true,
                &user.username,
                &vm_id,
                "guest tools install requested".into(),
                st.guest_os.clone(),
                None,
            ))
            .await;
        let (vm2, name) = (vm_id.clone(), user.username.clone());
        let timeout = hxc_settings::get().guest_tools_install_timeout_secs.into();
        tokio::spawn(async move {
            let r = hxc::deliver::run_install(ticket, &qga, timeout).await;
            let (ok, detail) = match &r {
                Ok(rep) => (
                    rep.ok,
                    format!("{} (exit {:?})", rep.message, rep.exit_code),
                ),
                Err(e) => (false, e.clone()),
            };
            audit
                .log(event(
                    AuditEventType::GuestToolsInstall,
                    ok,
                    &name,
                    &vm2,
                    if ok {
                        "guest tools installed".into()
                    } else {
                        "guest tools install failed".into()
                    },
                    Some(detail),
                    None,
                ))
                .await;
        });
        let st = tools_status(&state, &vm_id).await?;
        Ok((axum::http::StatusCode::ACCEPTED, Json(st)))
    }

    // ------------------------------------- system containers (C6)
    //
    // `/api/console/ct/:id/hxc...`: the same page, ticket, offer and
    // session handling as VMs, for an Incus/LXD system container whose
    // desktop agent the node reaches through a proxy device
    // (`hxc::container`). Sessions are the broker's `ct/<id>`; RBAC is
    // VM.Console(.Input/.Clipboard/.Files) on `/containers/<id>` (the
    // privileges cover VMs and containers, like the other consoles).

    fn ct_acl(id: &str) -> String {
        format!("/containers/{id}")
    }

    #[cfg(not(any(feature = "lxd", feature = "incus")))]
    fn ct_not_compiled() -> String {
        "this node was built without Incus/LXD support: system containers have no Horcrux Console"
            .into()
    }

    /// The container behind `id` and its daemon (Incus or LXD), or why
    /// its desktop cannot be shown.
    #[cfg(any(feature = "lxd", feature = "incus"))]
    fn ct_backend(
        c: &horcrux_common::ContainerConfig,
    ) -> Result<crate::console::lxd::Backend, String> {
        use crate::console::lxd::Backend;
        use horcrux_common::ContainerRuntime;
        match c.runtime {
            #[cfg(feature = "incus")]
            ContainerRuntime::Incus => Ok(Backend::Incus),
            #[cfg(feature = "lxd")]
            ContainerRuntime::Lxd => Ok(Backend::Lxd),
            ref rt => Err(format!(
                "The Horcrux Console shows the desktop of Incus or LXD system containers; this is \
                 {} container (it keeps its text console and terminal). Create an Incus system \
                 container for a desktop.",
                match rt {
                    ContainerRuntime::Lxc => "an LXC",
                    ContainerRuntime::Docker => "a Docker",
                    ContainerRuntime::Podman => "a Podman",
                    ContainerRuntime::Lxd => "an LXD (not compiled into this node)",
                    ContainerRuntime::Incus => "an Incus (not compiled into this node)",
                }
            )),
        }
    }

    fn runtime_name(c: &horcrux_common::ContainerConfig) -> String {
        format!("{:?}", c.runtime).to_lowercase()
    }

    /// Who else views this container's desktop (one viewer at a time).
    async fn ct_viewer(key: &str) -> Option<String> {
        broker()
            .sessions(Some(key))
            .await
            .into_iter()
            .map(|s| s.user)
            .next()
    }

    /// `GET /api/console/ct/:id/hxc`: the browser client for the desktop.
    pub async fn ct_page(
        State(state): State<Arc<AppState>>,
        Path(ct_id): Path<String>,
    ) -> Result<axum::response::Html<String>, ApiError> {
        state.container_manager.get_container(&ct_id).await?;
        Ok(axum::response::Html(hxc::page::container_html(&ct_id)))
    }

    /// `GET /api/console/ct/:id/hxc/status`: can this container's desktop
    /// be viewed now, and exactly why not.
    pub async fn ct_status(
        State(state): State<Arc<AppState>>,
        Path(ct_id): Path<String>,
        user: Option<Extension<AuthUser>>,
    ) -> Result<Json<hxc::Availability>, ApiError> {
        let settings = hxc_settings::get();
        let c = state.container_manager.get_container(&ct_id).await?;
        let mut probe = hxc::ContainerProbe {
            runtime: runtime_name(&c),
            running: c.status == horcrux_common::ContainerStatus::Running,
            ..Default::default()
        };
        let mut a = ct_availability(
            &settings,
            &c,
            &mut probe,
            user.map(|Extension(u)| u.username),
        )
        .await;
        a.container = Some(probe);
        a.node = Some(local_node(&state).await);
        Ok(Json(a))
    }

    async fn ct_availability(
        settings: &horcrux_common::console::ConsoleSettings,
        c: &horcrux_common::ContainerConfig,
        probe: &mut hxc::ContainerProbe,
        user: Option<String>,
    ) -> hxc::Availability {
        let off = |r: &str| {
            hxc::Availability::container(settings, Some(r.to_string()), Default::default())
        };
        if !settings.enabled {
            return off("The Horcrux Console is turned off on this node (Settings > Console)");
        }
        if !settings.containers.enabled {
            return off("The Horcrux Console for containers is turned off on this node (System > Horcrux Console > Containers)");
        }
        #[cfg(not(any(feature = "lxd", feature = "incus")))]
        {
            let _ = (c, probe, user);
            off(&ct_not_compiled())
        }
        #[cfg(any(feature = "lxd", feature = "incus"))]
        {
            let backend = match ct_backend(c) {
                Ok(b) => b,
                Err(e) => return off(&e),
            };
            let key = hxc::container_key(&c.id);
            if let Some(v) = ct_viewer(&key).await {
                probe.running = true;
                probe.viewer = Some(v.clone());
                // the agent serves that session; the same user takes it over
                if user.as_deref() == Some(v.as_str()) {
                    probe.capture = true;
                    return hxc::Availability::container(settings, None, Default::default());
                }
                return off(&format!(
                    "{v} is viewing this container's desktop (one Horcrux Console session per container desktop)"
                ));
            }
            let att = match hxc::container::attach(settings, backend, &c.name).await {
                Ok(a) => a,
                Err(e) => return off(&e),
            };
            probe.running = true;
            let wait = std::time::Duration::from_millis(settings.containers.agent_wait_ms as u64);
            let reason = match hxc::container::probe_agent(&att.socket, wait).await {
                Ok(Some(h)) => {
                    probe.agent = Some(format!("{} (agent {})", h.os_version, h.agent_version));
                    let p = hxc::container::capture_problem(&h);
                    probe.capture = p.is_none();
                    p
                }
                Ok(None) => Some(format!(
                    "No Horcrux desktop agent answers in the container: install the \
                     horcrux-guest-tools package in it and enable the horcrux-guest-agent \
                     service (it listens on {} in a container)",
                    settings.containers.agent_socket
                )),
                Err(e) => Some(format!(
                    "The container's console socket does not answer: {e}"
                )),
            };
            hxc::container::release(settings, att).await;
            hxc::Availability::container(settings, reason, Default::default())
        }
    }

    /// `POST /api/console/ct/:id/hxc/ticket` `{conn_id, profile?}`.
    pub async fn ct_ticket(
        State(state): State<Arc<AppState>>,
        Path(ct_id): Path<String>,
        uri: axum::http::Uri,
        headers: HeaderMap,
        user: Option<Extension<AuthUser>>,
        principal: Option<Extension<crate::auth::store::Principal>>,
        Json(req): Json<TicketRequest>,
    ) -> Result<Json<serde_json::Value>, ApiError> {
        let Extension(user) = user.ok_or(ApiError::AuthenticationFailed)?;
        let settings = hxc_settings::get();
        if req.conn_id.trim().is_empty() || req.conn_id.len() > 64 {
            return Err(ApiError::BadRequest("conn_id is required".into()));
        }
        let c = state.container_manager.get_container(&ct_id).await?;
        if !settings.enabled || !settings.containers.enabled {
            return Err(ApiError::ServiceUnavailable(
                "The Horcrux Console for containers is turned off on this node".into(),
            ));
        }
        let backend: Result<(), String> = {
            #[cfg(any(feature = "lxd", feature = "incus"))]
            {
                ct_backend(&c).map(|_| ())
            }
            #[cfg(not(any(feature = "lxd", feature = "incus")))]
            {
                Err(ct_not_compiled())
            }
        };
        backend.map_err(ApiError::ServiceUnavailable)?;
        if c.status != horcrux_common::ContainerStatus::Running {
            return Err(ApiError::Conflict(format!(
                "Container {ct_id} is not running: start it to view its desktop"
            )));
        }
        let acl = ct_acl(&ct_id);
        let has = |p: Privilege| {
            principal
                .as_ref()
                .map(|Extension(pr)| pr.has(p, &acl))
                .unwrap_or(false)
        };
        let key = hxc::container_key(&ct_id);
        if let Some(v) = ct_viewer(&key).await.filter(|v| *v != user.username) {
            return Err(ApiError::Conflict(format!(
                "{v} is viewing this container's desktop (one Horcrux Console session per container desktop)"
            )));
        }
        let rights = Rights {
            input: has(Privilege::VmConsoleInput),
            clipboard: has(Privilege::VmConsoleClipboard),
            files: has(Privilege::VmConsoleFiles),
        };
        Ok(Json(
            issue_agent_ticket(&state, key, &user, req, rights, &uri, &headers).await,
        ))
    }

    /// What a ticket for an agent-only desktop (container, this computer)
    /// lets the viewer do (no QEMU: no microphone path, no USB).
    #[derive(Clone, Copy)]
    struct Rights {
        input: bool,
        clipboard: bool,
        files: bool,
    }

    /// A ticket on this node for the agent-only desktop `key` (container
    /// or this computer's desktop): one code path for both.
    async fn issue_agent_ticket(
        state: &AppState,
        key: String,
        user: &AuthUser,
        req: TicketRequest,
        rights: Rights,
        uri: &axum::http::Uri,
        headers: &HeaderMap,
    ) -> serde_json::Value {
        let settings = hxc_settings::get();
        let origin = local_node(state).await;
        let (ips, relay_tag, ice_servers) = ice_for(&settings, uri, headers).await;
        let t = broker()
            .issue(
                HxcTicket {
                    ticket: String::new(),
                    vm_id: key,
                    user_id: user.user_id.clone(),
                    username: user.username.clone(),
                    conn_id: req.conn_id,
                    profile: req.profile.unwrap_or(settings.default_profile),
                    allow_input: rights.input,
                    allow_clipboard: rights.clipboard,
                    allow_mic: false,
                    allow_files: rights.files,
                    allow_usb: false,
                    candidate_ips: ips,
                    relay_tag,
                    expires_at: 0,
                    grant_id: uuid::Uuid::new_v4().simple().to_string(),
                    origin: origin.clone(),
                    resumed: false,
                },
                settings.ticket_lifetime_secs,
            )
            .await;
        if let (Some(w), Some(h)) = (req.width, req.height) {
            window_sizes()
                .lock()
                .map(|mut m| {
                    m.retain(|_, (_, at)| at.elapsed() < std::time::Duration::from_secs(600));
                    m.insert(t.ticket.clone(), ((w, h), std::time::Instant::now()))
                })
                .ok();
        }
        ticket_json(&t, ice_servers, origin)
    }

    /// Ticket -> the client's window size (a headless desktop's first
    /// virtual monitor), until the ticket is redeemed.
    #[allow(clippy::type_complexity)]
    fn window_sizes() -> &'static Mutex<HashMap<String, ((u32, u32), std::time::Instant)>> {
        static M: OnceLock<Mutex<HashMap<String, ((u32, u32), std::time::Instant)>>> =
            OnceLock::new();
        M.get_or_init(Default::default)
    }

    /// `GET /api/console/ct/:id/hxc/sessions`.
    pub async fn ct_sessions(Path(ct_id): Path<String>) -> Json<Vec<hxc::SessionInfo>> {
        Json(broker().sessions(Some(&hxc::container_key(&ct_id))).await)
    }

    /// `DELETE /api/console/ct/:id/hxc/sessions/:session`.
    pub async fn ct_stop_session(
        State(state): State<Arc<AppState>>,
        Path((ct_id, session_id)): Path<(String, String)>,
    ) -> Result<axum::http::StatusCode, ApiError> {
        stop_session(State(state), Path((hxc::container_key(&ct_id), session_id))).await
    }

    // ---- this computer's own desktop (C6, `hxc::host`) ----
    //
    // `/api/console/host/<user|me>/hxc...`: RBAC only signs the caller in
    // (privileges.rs); these handlers decide. The viewer's own account
    // (`<name>@pam`) views its own session; anyone else's needs
    // Sys.Console.Desktop on `/nodes/<node>`, and the desktop's user
    // always answers (the portal's dialog, or the agent's on X11).

    /// The computer account `who` names (`me` = the viewer's own) and
    /// whether it is the viewer's own.
    fn host_target(user: &AuthUser, who: &str) -> Result<(String, bool), ApiError> {
        let own = hxc::host::system_user_of(&user.username);
        if who == "me" {
            return match own {
                Some(u) => Ok((u.to_string(), true)),
                None => Err(ApiError::Forbidden(format!(
                    "{} is not an account of this computer: sign in with your computer \
                     account (<name>@pam) to view your own desktop",
                    user.username
                ))),
            };
        }
        if !hxc::host::valid_user(who) {
            return Err(ApiError::BadRequest(format!(
                "{who:?} is not a valid account name"
            )));
        }
        Ok((who.to_string(), own == Some(who)))
    }

    /// May the viewer see `target`'s desktop on node `node`?
    fn host_may_view(
        principal: Option<&crate::auth::store::Principal>,
        user: &str,
        target: &str,
        own: bool,
        node: &str,
    ) -> Result<(), String> {
        if own {
            return Ok(());
        }
        let acl = format!("/nodes/{node}");
        if principal
            .map(|p| p.has(Privilege::SysConsoleDesktop, &acl))
            .unwrap_or(false)
        {
            return Ok(());
        }
        Err(format!(
            "{user} may not view {target}'s desktop: that needs Sys.Console.Desktop on {acl} \
             (and {target}'s consent)"
        ))
    }

    /// Where the agent of `user`'s desktop listens now.
    enum HostDesk {
        /// Their graphical login session (consent needed).
        Session {
            socket: std::path::PathBuf,
            session: hxc::host::LoginSession,
        },
        /// A headless session the node started for them.
        Headless(std::path::PathBuf),
        /// Not signed in to a desktop.
        None,
    }

    async fn host_desk(
        s: &horcrux_common::console::HostDesktopSettings,
        user: &str,
        uid: u32,
    ) -> Result<HostDesk, String> {
        if let Some(sock) = hxc::host::headless_socket(user) {
            if sock.exists() {
                return Ok(HostDesk::Headless(sock));
            }
        }
        let all = hxc::host::sessions().await?;
        match hxc::host::pick(&all, uid) {
            Some(sess) => Ok(HostDesk::Session {
                socket: hxc::host::runtime_dir(uid).await.join(&s.agent_socket),
                session: sess.clone(),
            }),
            None => Ok(HostDesk::None),
        }
    }

    fn host_off(user: &str) -> String {
        format!(
            "The Horcrux desktop agent is not running in {user}'s desktop session: install the \
             horcrux-guest-tools package (it starts with the desktop: systemd user unit \
             horcrux-console-agent.service or the XDG autostart entry), then sign out and in again"
        )
    }

    /// Fill `probe`; the reason when the desktop cannot be viewed now.
    async fn host_probe(
        settings: &horcrux_common::console::ConsoleSettings,
        probe: &mut hxc::HostProbe,
        may: Result<(), String>,
        viewer: &str,
    ) -> Option<String> {
        if !settings.enabled {
            return Some(
                "The Horcrux Console is turned off on this node (System > Horcrux Console)".into(),
            );
        }
        let hd = &settings.host_desktop;
        if !hd.enabled {
            return Some(
                "Viewing this computer's desktop is turned off (System > Horcrux Console > \
                 This computer's desktop)"
                    .into(),
            );
        }
        if let Err(e) = may {
            return Some(e);
        }
        let user = probe.user.clone();
        let Some((uid, _, _)) = hxc::host::account(&user) else {
            return Some(format!("{user} is not an account of this computer"));
        };
        let key = hxc::host::host_key(&user);
        if let Some(v) = ct_viewer(&key).await {
            probe.viewer = Some(v.clone());
            if v == viewer {
                // their own session is taken over
                return None;
            }
            return Some(format!(
                "{v} is viewing {user}'s desktop (one Horcrux Console session per desktop)"
            ));
        }
        let socket = match host_desk(hd, &user, uid).await {
            Err(e) => {
                return Some(format!(
                    "This computer's login manager (logind/elogind) does not answer: {e}"
                ))
            }
            Ok(HostDesk::None) => {
                if !probe.own {
                    return Some(format!(
                        "{user} is not signed in to a desktop on this computer (only {user} can \
                         start a desktop session for themselves)"
                    ));
                }
                if !hd.headless {
                    return Some(format!(
                        "{user} is not signed in to a desktop on this computer, and headless \
                         desktop sessions are turned off (System > Horcrux Console > This \
                         computer's desktop)"
                    ));
                }
                if !std::path::Path::new(&hd.headless_command).exists() {
                    return Some(format!(
                        "{user} is not signed in to a desktop on this computer, and the headless \
                         desktop program {} is not installed (Horcrux desktop edition)",
                        hd.headless_command
                    ));
                }
                probe.headless = true;
                return None;
            }
            Ok(HostDesk::Headless(sock)) => {
                probe.headless = true;
                sock
            }
            Ok(HostDesk::Session { socket, session }) => {
                probe.session = Some(session.id.clone());
                probe.session_type = Some(session.kind.clone());
                probe.consent = true;
                socket
            }
        };
        if let Err(e) = hxc::host::socket_ok(&socket, uid) {
            tracing::debug!("console: host desktop agent of {user}: {e}");
            return Some(host_off(&user));
        }
        let wait = std::time::Duration::from_millis(hd.agent_wait_ms as u64);
        match hxc::guest::connect_as(&socket, wait, Default::default(), Some(uid)).await {
            Ok(Some(l)) => {
                let h = l.hello;
                probe.agent = Some(format!("{} (agent {})", h.os_version, h.agent_version));
                probe.capture = h.caps.capture.first().cloned();
                if h.caps.capture.is_empty() {
                    Some(format!(
                        "The desktop agent in {user}'s session cannot capture this desktop \
                         (a Wayland session needs the agent built with PipeWire support: \
                         Gentoo USE=wayland on app-emulation/horcrux-guest-tools)"
                    ))
                } else if !h.caps.codecs.iter().any(|c| c == "h264") {
                    Some(
                        "The desktop agent finds no H.264 encoder (install FFmpeg with libx264)"
                            .into(),
                    )
                } else {
                    None
                }
            }
            Ok(None) => Some(host_off(&user)),
            Err(e) => {
                tracing::debug!("console: host desktop agent of {user}: {e}");
                Some(host_off(&user))
            }
        }
    }

    /// `GET /api/console/host/:user/hxc`: the browser client.
    pub async fn host_page(
        Path(who): Path<String>,
        user: Option<Extension<AuthUser>>,
    ) -> Result<axum::response::Html<String>, ApiError> {
        let Extension(user) = user.ok_or(ApiError::AuthenticationFailed)?;
        let (target, _) = host_target(&user, &who)?;
        Ok(axum::response::Html(hxc::page::host_html(&target, &who)))
    }

    /// `GET /api/console/host/:user/hxc/status`: can this desktop be
    /// viewed now, and exactly why not.
    pub async fn host_status(
        State(state): State<Arc<AppState>>,
        Path(who): Path<String>,
        user: Option<Extension<AuthUser>>,
        principal: Option<Extension<crate::auth::store::Principal>>,
    ) -> Result<Json<hxc::Availability>, ApiError> {
        let Extension(user) = user.ok_or(ApiError::AuthenticationFailed)?;
        let settings = hxc_settings::get();
        let node = local_node(&state).await;
        let (target, own) = match host_target(&user, &who) {
            Ok(t) => t,
            // the node page asks for `me`: say why there is nothing to show
            Err(ApiError::Forbidden(m)) if who == "me" => {
                let mut a = hxc::Availability::host(&settings, Some(m), hxc::HostProbe::default());
                a.node = Some(node);
                return Ok(Json(a));
            }
            Err(e) => return Err(e),
        };
        let may = host_may_view(
            principal.as_ref().map(|Extension(p)| p),
            &user.username,
            &target,
            own,
            &node,
        );
        let mut probe = hxc::HostProbe {
            user: target,
            own,
            ..Default::default()
        };
        let reason = host_probe(&settings, &mut probe, may, &user.username).await;
        let mut a = hxc::Availability::host(&settings, reason, probe);
        a.node = Some(node);
        Ok(Json(a))
    }

    /// `POST /api/console/host/:user/hxc/ticket` `{conn_id, profile?,
    /// width?, height?}`.
    #[allow(clippy::too_many_arguments)]
    pub async fn host_ticket(
        State(state): State<Arc<AppState>>,
        Path(who): Path<String>,
        uri: axum::http::Uri,
        headers: HeaderMap,
        user: Option<Extension<AuthUser>>,
        principal: Option<Extension<crate::auth::store::Principal>>,
        Json(req): Json<TicketRequest>,
    ) -> Result<Json<serde_json::Value>, ApiError> {
        let Extension(user) = user.ok_or(ApiError::AuthenticationFailed)?;
        let settings = hxc_settings::get();
        if req.conn_id.trim().is_empty() || req.conn_id.len() > 64 {
            return Err(ApiError::BadRequest("conn_id is required".into()));
        }
        let (target, own) = host_target(&user, &who)?;
        let node = local_node(&state).await;
        let may = host_may_view(
            principal.as_ref().map(|Extension(p)| p),
            &user.username,
            &target,
            own,
            &node,
        );
        if let Err(e) = may {
            deny(
                &state,
                &user.username,
                &hxc::host::host_key(&target),
                e.clone(),
            )
            .await;
            return Err(ApiError::Forbidden(e));
        }
        let mut probe = hxc::HostProbe {
            user: target.clone(),
            own,
            ..Default::default()
        };
        if let Some(reason) = host_probe(&settings, &mut probe, Ok(()), &user.username).await {
            return Err(ApiError::ServiceUnavailable(reason));
        }
        // someone else's session: view and control only (their clipboard
        // and files stay theirs)
        let rights = Rights {
            input: true,
            clipboard: own,
            files: own,
        };
        Ok(Json(
            issue_agent_ticket(
                &state,
                hxc::host::host_key(&target),
                &user,
                req,
                rights,
                &uri,
                &headers,
            )
            .await,
        ))
    }

    /// `GET /api/console/host/:user/hxc/sessions` (the viewer's own
    /// desktop, or Sys.Console.Desktop).
    pub async fn host_sessions(
        State(state): State<Arc<AppState>>,
        Path(who): Path<String>,
        user: Option<Extension<AuthUser>>,
        principal: Option<Extension<crate::auth::store::Principal>>,
    ) -> Result<Json<Vec<hxc::SessionInfo>>, ApiError> {
        let Extension(user) = user.ok_or(ApiError::AuthenticationFailed)?;
        let (target, own) = host_target(&user, &who)?;
        let node = local_node(&state).await;
        host_may_view(
            principal.as_ref().map(|Extension(p)| p),
            &user.username,
            &target,
            own,
            &node,
        )
        .map_err(ApiError::Forbidden)?;
        Ok(Json(
            broker().sessions(Some(&hxc::host::host_key(&target))).await,
        ))
    }

    /// `DELETE /api/console/host/:user/hxc/sessions/:session`.
    pub async fn host_stop_session(
        State(state): State<Arc<AppState>>,
        Path((who, session_id)): Path<(String, String)>,
        user: Option<Extension<AuthUser>>,
        principal: Option<Extension<crate::auth::store::Principal>>,
    ) -> Result<axum::http::StatusCode, ApiError> {
        let Extension(user) = user.ok_or(ApiError::AuthenticationFailed)?;
        let (target, own) = host_target(&user, &who)?;
        let node = local_node(&state).await;
        host_may_view(
            principal.as_ref().map(|Extension(p)| p),
            &user.username,
            &target,
            own,
            &node,
        )
        .map_err(ApiError::Forbidden)?;
        stop_session(
            State(state),
            Path((hxc::host::host_key(&target), session_id)),
        )
        .await
    }

    /// A resume grant for this computer's desktop: the viewer's rights are
    /// checked again (a disabled account, or a lost Sys.Console.Desktop,
    /// is refused) and the desktop's user answers again unless the portal
    /// remembers them.
    async fn host_resume_ticket(
        state: &Arc<AppState>,
        g: ConsoleGrant,
        target: String,
        resume: bool,
        uri: &axum::http::Uri,
        headers: &HeaderMap,
    ) -> Result<Json<serde_json::Value>, ApiError> {
        let settings = hxc_settings::get();
        let pool = state.database.pool();
        let node = local_node(state).await;
        let own = hxc::host::system_user_of(&g.user) == Some(target.as_str());
        let principal = match crate::auth::store::find_user(pool, &g.user).await {
            Ok(Some(u)) if u.enabled => crate::auth::store::Principal::load(pool, &u.id)
                .await
                .map_err(|e| ApiError::Internal(e.to_string()))?,
            Ok(Some(_)) => {
                let msg = "this account is disabled".to_string();
                deny(state, &g.user, &g.vm, msg.clone()).await;
                return Err(ApiError::Forbidden(msg));
            }
            _ => {
                let msg = format!("{} is not a user of this node", g.user);
                deny(state, &g.user, &g.vm, msg.clone()).await;
                return Err(ApiError::Forbidden(msg));
            }
        };
        let may = host_may_view(Some(&principal), &g.user, &target, own, &node);
        if let Err(e) = may {
            deny(state, &g.user, &g.vm, e.clone()).await;
            return Err(ApiError::Forbidden(e));
        }
        let mut probe = hxc::HostProbe {
            user: target,
            own,
            ..Default::default()
        };
        if let Some(reason) = host_probe(&settings, &mut probe, Ok(()), &g.user).await {
            return Err(ApiError::ServiceUnavailable(reason));
        }
        let (ips, relay_tag, ice_servers) = ice_for(&settings, uri, headers).await;
        let profile = serde_json::from_value::<ConsoleProfile>(serde_json::json!(g.profile))
            .unwrap_or(settings.default_profile);
        let t = broker()
            .issue(
                HxcTicket {
                    ticket: String::new(),
                    vm_id: g.vm.clone(),
                    user_id: g.uid.clone(),
                    username: g.user.clone(),
                    conn_id: format!("grant:{}", g.gid),
                    profile,
                    allow_input: g.input,
                    allow_clipboard: g.clipboard && own,
                    allow_mic: false,
                    allow_files: g.files && own,
                    allow_usb: false,
                    candidate_ips: ips,
                    relay_tag,
                    expires_at: 0,
                    grant_id: g.gid.clone(),
                    origin: g.origin.clone(),
                    resumed: resume,
                },
                settings.ticket_lifetime_secs,
            )
            .await;
        Ok(Json(ticket_json(&t, ice_servers, node)))
    }

    impl Signalling {
        /// The session request for this computer's desktop: the agent of
        /// the user's graphical session, or a headless session started now
        /// for the viewer's own account. Returns the request and whether
        /// it is a headless session (its viewer count).
        async fn host_request(
            &self,
            t: &HxcTicket,
            target: &str,
            sdp: &str,
            session_id: &str,
            settings: &horcrux_common::console::ConsoleSettings,
        ) -> Result<(session::SessionRequest, bool), String> {
            let hd = &settings.host_desktop;
            if !settings.enabled || !hd.enabled {
                return Err("Viewing this computer's desktop is turned off on this node".into());
            }
            let own = hxc::host::system_user_of(&t.username) == Some(target);
            let (uid, _, _) = hxc::host::account(target)
                .ok_or_else(|| format!("{target} is not an account of this computer"))?;
            take_over(&t.vm_id, &t.username, &format!("{target}'s desktop")).await?;
            let (socket, headless) = match host_desk(hd, target, uid).await? {
                HostDesk::Session { socket, .. } => (socket, false),
                HostDesk::Headless(sock) => (sock, true),
                HostDesk::None if own && hd.headless => {
                    let size = window_sizes()
                        .lock()
                        .ok()
                        .and_then(|mut m| m.remove(&t.ticket))
                        .map(|(s, _)| s)
                        .unwrap_or((0, 0));
                    let started = std::time::Instant::now();
                    let sock = hxc::host::start_headless(hd, target, uid, size).await?;
                    self.audit
                        .log(event(
                            AuditEventType::ConsoleConsent,
                            true,
                            &t.username,
                            &t.vm_id,
                            "headless desktop session started".into(),
                            Some(format!(
                                "PAM service {} for {target}; ready in {} ms; ends {} s after \
                                 its last viewer leaves",
                                hd.headless_pam_service,
                                started.elapsed().as_millis(),
                                hd.headless_idle_secs
                            )),
                            Some(session_id.to_string()),
                        ))
                        .await;
                    (sock, true)
                }
                HostDesk::None => {
                    return Err(format!(
                        "{target} is not signed in to a desktop on this computer"
                    ))
                }
            };
            hxc::host::socket_ok(&socket, uid).map_err(|e| {
                tracing::warn!("console: host desktop of {target}: {e}");
                host_off(target)
            })?;
            // every answer of the desktop's user is audited
            let audit = self.audit.clone();
            let (viewer, key, sid) = (t.username.clone(), t.vm_id.clone(), session_id.to_string());
            let on_consent: session::ConsentHook = Arc::new(move |consent, message| {
                let ok = matches!(
                    consent.as_str(),
                    "granted" | "restored" | "headless" | "pending" | "ended"
                );
                let ev = event(
                    if ok {
                        AuditEventType::ConsoleConsent
                    } else {
                        AuditEventType::ConsoleAccessDenied
                    },
                    ok,
                    &viewer,
                    &key,
                    format!("console desktop consent: {consent}"),
                    message,
                    Some(sid.clone()),
                );
                let audit = audit.clone();
                tokio::spawn(async move { audit.log(ev).await });
            });
            let req = session::SessionRequest {
                session_id: session_id.to_string(),
                vm_id: t.vm_id.clone(),
                user: t.username.clone(),
                profile: t.profile,
                allow_input: t.allow_input,
                encoder_caps: Default::default(),
                settings: settings.clone(),
                qmp_socket: std::path::PathBuf::new(),
                agent_only: true,
                candidate_ips: t.candidate_ips.clone(),
                offer_sdp: sdp.to_string(),
                allow_clipboard: t.allow_clipboard && own,
                allow_files: t.allow_files && own,
                on_file: self.file_hook(t, session_id, settings),
                allow_usb: false,
                on_usb: None,
                guest_tools_socket: Some(socket),
                serial_socket: None,
                qga_socket: None,
                guest_tools_cd: false,
                relay_tag: (!t.relay_tag.is_empty()).then(|| t.relay_tag.clone()),
                virtual_display: false,
                grant_renew: (!t.grant_id.is_empty()).then(|| {
                    let t = t.clone();
                    Arc::new(move || grant_for(&t)) as session::GrantRenew
                }),
                record: false,
                host: Some(session::HostDesktop {
                    uid,
                    viewer_is_owner: own,
                    on_consent: Some(on_consent),
                }),
            };
            Ok((req, headless))
        }
    }

    /// Headless desktop sessions nobody viewed for `headless_idle_secs`
    /// are logged out (every 30 s).
    pub fn sweep_headless_task(state: Arc<AppState>) {
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(std::time::Duration::from_secs(30)).await;
                let s = hxc_settings::get().host_desktop;
                let idle = std::time::Duration::from_secs(s.headless_idle_secs as u64);
                for user in hxc::host::sweep_headless(idle) {
                    tracing::info!("console: headless desktop of {user} idle: logged out");
                    state
                        .audit_logger
                        .log(event(
                            AuditEventType::ConsoleConsent,
                            true,
                            &user,
                            &hxc::host::host_key(&user),
                            "headless desktop session ended".into(),
                            Some(format!("nobody viewed it for {} s", s.headless_idle_secs)),
                            None,
                        ))
                        .await;
                }
            }
        });
    }

    /// One viewer at a time on an agent-only desktop (the agent serves one
    /// connection): the same user's earlier session is taken over, anyone
    /// else's refuses.
    async fn take_over(key: &str, user: &str, what: &str) -> Result<(), String> {
        for s in broker().sessions(Some(key)).await {
            if s.user != user {
                return Err(format!(
                    "{} is viewing {what} (one Horcrux Console session per desktop)",
                    s.user
                ));
            }
            broker().stop(Some(key), Some(&s.id)).await;
        }
        for _ in 0..50 {
            if broker().live_sessions_for(key).await == 0 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        Ok(())
    }

    #[cfg(any(feature = "lxd", feature = "incus"))]
    impl Signalling {
        /// The session request for a container's ticket, with the claim on
        /// its proxy device (released when the session ends).
        async fn ct_request(
            &self,
            t: &HxcTicket,
            ct_id: &str,
            sdp: &str,
            session_id: &str,
            settings: &horcrux_common::console::ConsoleSettings,
        ) -> Result<(session::SessionRequest, hxc::container::Attached), String> {
            let state = STATE.get().ok_or("the node is still starting")?;
            let c = state
                .container_manager
                .get_container(ct_id)
                .await
                .map_err(|e| e.to_string())?;
            let backend = ct_backend(&c)?;
            take_over(&t.vm_id, &t.username, "this container's desktop").await?;
            let a = hxc::container::attach(settings, backend, &c.name).await?;
            let req = session::SessionRequest {
                session_id: session_id.to_string(),
                vm_id: t.vm_id.clone(),
                user: t.username.clone(),
                profile: t.profile,
                allow_input: t.allow_input,
                encoder_caps: Default::default(),
                settings: settings.clone(),
                qmp_socket: std::path::PathBuf::new(),
                agent_only: true,
                candidate_ips: t.candidate_ips.clone(),
                offer_sdp: sdp.to_string(),
                allow_clipboard: t.allow_clipboard,
                allow_files: t.allow_files,
                on_file: self.file_hook(t, session_id, settings),
                allow_usb: false,
                on_usb: None,
                guest_tools_socket: Some(a.socket.clone()),
                serial_socket: None,
                qga_socket: None,
                guest_tools_cd: false,
                relay_tag: (!t.relay_tag.is_empty()).then(|| t.relay_tag.clone()),
                virtual_display: false,
                grant_renew: (!t.grant_id.is_empty()).then(|| {
                    let t = t.clone();
                    Arc::new(move || grant_for(&t)) as session::GrantRenew
                }),
                record: false,
                host: None,
            };
            Ok((req, a))
        }
    }

    pub struct Signalling {
        pub vm_manager: Arc<crate::vm::VmManager>,
        pub audit: Arc<AuditLogger>,
    }

    fn event(
        kind: AuditEventType,
        ok: bool,
        user: &str,
        vm: &str,
        action: String,
        details: Option<String>,
        session: Option<String>,
    ) -> AuditEvent {
        AuditEvent {
            timestamp: chrono::Utc::now(),
            event_type: kind,
            severity: if ok {
                AuditSeverity::Info
            } else {
                AuditSeverity::Warning
            },
            user: Some(user.to_string()),
            source_ip: None,
            resource: Some(vm.to_string()),
            action,
            result: if ok {
                AuditResult::Success
            } else {
                AuditResult::Failure
            },
            details,
            session_id: session,
        }
    }

    fn error(message: impl Into<String>) -> Option<serde_json::Value> {
        Some(serde_json::json!({"type": "ConsoleError", "data": {"message": message.into()}}))
    }

    impl Signalling {
        async fn offer(
            &self,
            user: AuthUser,
            conn_id: String,
            msg: serde_json::Value,
        ) -> Option<serde_json::Value> {
            let ticket = msg.get("ticket").and_then(|t| t.as_str()).unwrap_or("");
            let sdp = msg.get("sdp").and_then(|t| t.as_str()).unwrap_or("");
            if sdp.is_empty() || sdp.len() > 64 * 1024 {
                return error("an SDP offer is required");
            }
            let settings = hxc_settings::get();
            let refused = match broker().redeem(ticket, &user.user_id, &conn_id).await {
                Ok(t) => return self.answer(t, sdp).await,
                Err(hxc::RedeemError::Unknown) => {
                    // a ticket the guest's node issued for this client
                    match hx_cluster::take_forward(ticket, &user.user_id, &conn_id) {
                        Some(Ok(f)) => {
                            return match hx_cluster::forward(
                                &f.base,
                                "/api/console/resume/offer",
                                &serde_json::json!({"ticket": ticket, "sdp": sdp}),
                            )
                            .await
                            {
                                Ok(v) => Some(serde_json::json!({"type": "ConsoleAnswer",
                                    "data": {"session": v["session"], "sdp": v["sdp"],
                                        "grant": v["grant"], "grant_expires_at": v["grant_expires_at"],
                                        "node": f.node}})),
                                Err((_, m)) => error(m),
                            };
                        }
                        Some(Err(e)) => return error(e),
                        None => hxc::RedeemError::Unknown,
                    }
                }
                Err(e) => e,
            };
            if settings.audit_sessions {
                self.audit
                    .log(event(
                        AuditEventType::ConsoleAccessDenied,
                        false,
                        &user.username,
                        "",
                        "console ticket refused".into(),
                        Some(refused.to_string()),
                        None,
                    ))
                    .await;
            }
            error(refused.to_string())
        }

        async fn answer(&self, t: HxcTicket, sdp: &str) -> Option<serde_json::Value> {
            match self.start_session(t, sdp).await {
                Ok((session_id, answer, grant)) => {
                    Some(serde_json::json!({"type": "ConsoleAnswer",
                    "data": {"session": session_id, "sdp": answer,
                        "grant": grant.as_ref().map(|g| g.0.clone()),
                        "grant_expires_at": grant.map(|g| g.1),
                        "node": match STATE.get() { Some(st) => local_node(st).await, None => String::new() }}}))
                }
                Err(e) => error(e),
            }
        }

        /// The audit hook of a session's file transfers.
        fn file_hook(
            &self,
            t: &HxcTicket,
            session_id: &str,
            settings: &horcrux_common::console::ConsoleSettings,
        ) -> Option<session::FileHook> {
            settings.files.audit.then(|| {
                let audit = self.audit.clone();
                let (user, vm, sid) = (t.username.clone(), t.vm_id.clone(), session_id.to_string());
                Arc::new(move |e: hxc::files::FileEvent| {
                    let audit = audit.clone();
                    let ev = event(
                        AuditEventType::ConsoleFileTransfer,
                        e.ok,
                        &user,
                        &vm,
                        match e.direction {
                            "upload" => format!("console file upload: {}", e.name),
                            "download" => format!("console file download: {}", e.name),
                            _ => format!("console print job: {}", e.name),
                        },
                        Some(format!(
                            "direction={} path={:?} bytes={}{}",
                            e.direction,
                            e.path,
                            e.size,
                            e.error.map(|x| format!(" error={x:?}")).unwrap_or_default()
                        )),
                        Some(sid.clone()),
                    );
                    tokio::spawn(async move { audit.log(ev).await });
                }) as session::FileHook
            })
        }

        /// The session request for a QEMU VM's ticket.
        async fn vm_request(
            &self,
            t: &HxcTicket,
            sdp: &str,
            session_id: &str,
            settings: &horcrux_common::console::ConsoleSettings,
        ) -> Result<session::SessionRequest, String> {
            let vm = match self.vm_manager.get_vm(&t.vm_id).await {
                Ok(v) => v,
                Err(e) => return Err(e.to_string()),
            };
            let disk = match crate::console::runtime_disk(&vm) {
                Ok(d) => d,
                Err(e) => return Err(e.to_string()),
            };
            let rt = match crate::vm::display::DisplayRuntime::load(&disk).await {
                Ok(rt) if rt.dbus_display => rt,
                Ok(_) => {
                    return Err("This VM is not running with the D-Bus display; restart it".into())
                }
                Err(e) => return Err(e.to_string()),
            };
            Ok(session::SessionRequest {
                session_id: session_id.to_string(),
                vm_id: t.vm_id.clone(),
                user: t.username.clone(),
                profile: t.profile,
                allow_input: t.allow_input,
                encoder_caps: hxc::encode::caps(settings).await,
                settings: settings.clone(),
                qmp_socket: rt.qmp_socket,
                agent_only: false,
                candidate_ips: t.candidate_ips.clone(),
                offer_sdp: sdp.to_string(),
                allow_clipboard: t.allow_clipboard,
                allow_files: t.allow_files,
                on_file: self.file_hook(t, session_id, settings),
                allow_usb: t.allow_usb,
                on_usb: settings.usb.audit.then(|| {
                    let audit = self.audit.clone();
                    let (user, vm, sid) =
                        (t.username.clone(), t.vm_id.clone(), session_id.to_string());
                    Arc::new(move |e: hxc::usb::UsbEvent| {
                        let audit = audit.clone();
                        let ev = event(
                            AuditEventType::ConsoleUsb,
                            e.action != "refused",
                            &user,
                            &vm,
                            format!(
                                "console USB {}: {} ({:04x}:{:04x})",
                                match e.action {
                                    "attach" => "attached",
                                    "detach" => "detached",
                                    _ => "refused",
                                },
                                if e.name.is_empty() {
                                    "unnamed device"
                                } else {
                                    &e.name
                                },
                                e.vid,
                                e.pid
                            ),
                            Some(format!(
                                "vendor/product id and name as the viewer's client reported them{}",
                                e.error.map(|x| format!("; {x}")).unwrap_or_default()
                            )),
                            Some(sid.clone()),
                        );
                        tokio::spawn(async move { audit.log(ev).await });
                    }) as session::UsbHook
                }),
                guest_tools_socket: rt.guest_tools_socket.clone(),
                serial_socket: Some(rt.serial_socket.clone()),
                qga_socket: Some(crate::vm::display::DisplayRuntime::qga_socket(&disk)),
                guest_tools_cd: rt.guest_tools_iso.is_some(),
                relay_tag: (!t.relay_tag.is_empty()).then(|| t.relay_tag.clone()),
                virtual_display: crate::vm::handoff::wants_virtual_display(
                    &settings.virtual_display,
                    crate::vm::handoff::load_record(&disk).as_ref(),
                ),
                grant_renew: (!t.grant_id.is_empty()).then(|| {
                    let t = t.clone();
                    Arc::new(move || grant_for(&t)) as session::GrantRenew
                }),
                record: vm.display.record_console,
                host: None,
            })
        }

        /// Start the WebRTC session a redeemed ticket buys: the session
        /// id, the SDP answer and the session's first resume grant.
        pub(super) async fn start_session(
            &self,
            t: HxcTicket,
            sdp: &str,
        ) -> Result<(String, String, Option<(String, i64)>), String> {
            let settings = hxc_settings::get();
            let session_id = uuid::Uuid::new_v4().simple().to_string();
            // a system container's desktop (C6): its agent, no QEMU
            #[cfg(any(feature = "lxd", feature = "incus"))]
            let mut attached = None;
            // this computer's own desktop (C6): a headless one counts viewers
            let mut headless_of: Option<String> = None;
            let req = if let Some(target) = hxc::host::host_of(&t.vm_id) {
                let (req, headless) = self
                    .host_request(&t, target, sdp, &session_id, &settings)
                    .await?;
                if headless {
                    headless_of = Some(target.to_string());
                }
                req
            } else if let Some(ct) = hxc::container_of(&t.vm_id) {
                #[cfg(any(feature = "lxd", feature = "incus"))]
                {
                    let (req, a) = self.ct_request(&t, ct, sdp, &session_id, &settings).await?;
                    attached = Some(a);
                    req
                }
                #[cfg(not(any(feature = "lxd", feature = "incus")))]
                {
                    let _ = ct;
                    return Err(ct_not_compiled());
                }
            } else {
                if broker().live_sessions_for(&t.vm_id).await
                    >= settings.max_sessions_per_guest as usize
                {
                    return Err(format!(
                        "this VM already has {} console sessions (max_sessions_per_guest)",
                        settings.max_sessions_per_guest
                    ));
                }
                self.vm_request(&t, sdp, &session_id, &settings).await?
            };
            let record = req.record;
            let started = session::start(req).await;
            #[cfg(any(feature = "lxd", feature = "incus"))]
            if let Some(a) = attached {
                // the proxy device stays while the session runs
                match &started {
                    Ok((handle, _)) => {
                        let mut done = handle.done.clone();
                        tokio::spawn(async move {
                            while !*done.borrow() {
                                if done.changed().await.is_err() {
                                    break;
                                }
                            }
                            hxc::container::release(&hxc_settings::get(), a).await;
                        });
                    }
                    Err(_) => hxc::container::release(&settings, a).await,
                }
            }
            if let (Some(u), Ok((handle, _))) = (headless_of, &started) {
                hxc::host::headless_viewer(&u, true);
                let mut done = handle.done.clone();
                tokio::spawn(async move {
                    while !*done.borrow() {
                        if done.changed().await.is_err() {
                            break;
                        }
                    }
                    hxc::host::headless_viewer(&u, false);
                });
            }
            match started {
                Ok((handle, answer)) => {
                    let handle = broker().add_session(handle).await;
                    let grant = grant_for(&t);
                    if record {
                        // recordings are always audited (audit_sessions or not)
                        self.audit
                            .log(event(
                                AuditEventType::ConsoleSessionStarted,
                                true,
                                &t.username,
                                &t.vm_id,
                                "console session recorded".into(),
                                Some(format!(
                                    "the VM records its console sessions; kept up to {} days in {}",
                                    settings.recording.retention_days, settings.recording.dir
                                )),
                                Some(session_id.clone()),
                            ))
                            .await;
                        let audit = self.audit.clone();
                        let (user, vm, sid) =
                            (t.username.clone(), t.vm_id.clone(), session_id.clone());
                        let mut done = handle.done.clone();
                        let stats = handle.stats.clone();
                        tokio::spawn(async move {
                            while !*done.borrow() {
                                if done.changed().await.is_err() {
                                    break;
                                }
                            }
                            let id = stats.lock().ok().and_then(|s| s.recording.clone());
                            audit
                                .log(event(
                                    AuditEventType::ConsoleSessionEnded,
                                    id.is_some(),
                                    &user,
                                    &vm,
                                    "console session recording finished".into(),
                                    Some(match &id {
                                        Some(id) => format!("recording={id}"),
                                        None => "no picture was sent: nothing recorded".into(),
                                    }),
                                    Some(sid),
                                ))
                                .await;
                        });
                    }
                    if !t.grant_id.is_empty() {
                        if let Ok(mut m) = session_grants().lock() {
                            m.insert(session_id.clone(), t.grant_id.clone());
                        }
                        let sid = session_id.clone();
                        let mut done = handle.done.clone();
                        tokio::spawn(async move {
                            while !*done.borrow() {
                                if done.changed().await.is_err() {
                                    break;
                                }
                            }
                            if let Ok(mut m) = session_grants().lock() {
                                m.remove(&sid);
                            }
                        });
                    }
                    if settings.audit_sessions {
                        self.audit
                            .log(event(
                                AuditEventType::ConsoleSessionStarted,
                                true,
                                &t.username,
                                &t.vm_id,
                                if t.resumed {
                                    format!("console session resumed ({})", t.profile.name())
                                } else {
                                    format!("console session started ({})", t.profile.name())
                                },
                                Some(format!(
                                    "input={} clipboard={} relay_offered={} candidates={:?}{}",
                                    t.allow_input,
                                    t.allow_clipboard,
                                    !t.relay_tag.is_empty(),
                                    t.candidate_ips,
                                    if t.grant_id.is_empty() || t.origin.is_empty() {
                                        String::new()
                                    } else {
                                        format!(" signed_in_on={}", t.origin)
                                    }
                                )),
                                Some(session_id.clone()),
                            ))
                            .await;
                        let audit = self.audit.clone();
                        let (user, vm, sid) =
                            (t.username.clone(), t.vm_id.clone(), session_id.clone());
                        tokio::spawn(async move {
                            let mut done = handle.done.clone();
                            while !*done.borrow() {
                                if done.changed().await.is_err() {
                                    break;
                                }
                            }
                            let s = handle.stats.lock().map(|s| s.clone()).unwrap_or_default();
                            audit
                                .log(event(
                                    AuditEventType::ConsoleSessionEnded,
                                    true,
                                    &user,
                                    &vm,
                                    "console session ended".into(),
                                    Some(format!(
                                        "reason={} path={} frames={} bytes={} keys={} pointer={} input_denied={}",
                                        s.end_reason.unwrap_or_default(),
                                        s.path.unwrap_or_else(|| "none".into()),
                                        s.frames_sent,
                                        s.bytes_sent,
                                        s.keys_in,
                                        s.pointer_in,
                                        s.input_denied
                                    )),
                                    Some(sid),
                                ))
                                .await;
                        });
                    }
                    Ok((session_id, answer, grant))
                }
                Err(e) => Err(e),
            }
        }
    }

    impl crate::websocket::WsSideChannel for Signalling {
        fn handle(
            &self,
            user: AuthUser,
            conn_id: String,
            message: serde_json::Value,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Option<serde_json::Value>> + Send>>
        {
            let this = Signalling {
                vm_manager: self.vm_manager.clone(),
                audit: self.audit.clone(),
            };
            Box::pin(async move {
                match message.get("type").and_then(|t| t.as_str()) {
                    Some("console.offer") => this.offer(user, conn_id, message).await,
                    Some("console.stop") => {
                        let sid = message
                            .get("session")
                            .and_then(|s| s.as_str())
                            .unwrap_or("");
                        // only the session's own user may stop it this way
                        if let Some(s) = broker().get(sid).await {
                            if s.user == user.username {
                                s.stop();
                                if let Some(st) = STATE.get() {
                                    revoke_session_grant(st, sid).await;
                                }
                            }
                        }
                        None
                    }
                    _ => error("unknown console message"),
                }
            })
        }
    }
}
