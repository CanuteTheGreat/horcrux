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

/// The CSRF token of the caller's cookie session, for pages the node renders
/// (empty when the caller is not a cookie session: bearer tokens and API keys need none).
pub fn session_csrf(user: &Option<Extension<crate::middleware::auth::AuthUser>>) -> String {
    user.as_ref()
        .and_then(|Extension(u)| u.session_id.as_deref())
        .map(crate::middleware::auth::session_csrf_token)
        .unwrap_or_default()
}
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
        .route("/api/console/:vm_id/hxc", get(qemu::page))
        .route("/api/console/:vm_id/hxc/status", get(qemu::status))
        .route("/api/console/:vm_id/hxc/frame", get(qemu::frame))
        .route(
            "/api/console/:vm_id/hxc/ticket",
            axum::routing::post(qemu::ticket),
        )
        .route(
            "/api/console/:vm_id/hxc/local-ticket",
            axum::routing::post(qemu::local_ticket),
        )
        .route(
            "/api/console/:vm_id/hxc/asks/:id",
            axum::routing::post(crate::api::hx_console_ask::answer),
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
pub(super) mod qemu {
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
        user: Option<Extension<AuthUser>>,
    ) -> Result<axum::response::Html<String>, ApiError> {
        // 404 for unknown VMs, like the other console pages; a VM on
        // another member of the cluster is served through this node
        if hx_cluster::locate(&state, &vm_id).await == Located::Unknown {
            state.vm_manager.get_vm(&vm_id).await?;
        }
        // A domain's VM gets the trust bar and frame the node draws from the signed record; a guest that `horcrux role migrate`
        // adopted gets the one its owner chose there (until the domain code has signed a record for it).
        let (label, any) = viewer_label(&state, &vm_id).await?;
        let csrf = crate::api::hx_console::session_csrf(&user);
        if let Some(g) = crate::api::hx_console_ask::gate() {
            g.refresh(&state).await; // the gate knows this domain before the first copy
        }
        Ok(axum::response::Html(match (label.as_ref(), any) {
            (None, true) => hxc::page::html_unlabelled(&vm_id, &csrf),
            (l, _) => hxc::page::html_with_label(&vm_id, &csrf, l),
        }))
    }

    /// The label the viewer draws for `vm_id` and whether the host has any domain at all: the signed record (checked here), else
    /// the owner's choice at migration for an adopted guest. Shared by the web page and `frame`, so both draw the same thing.
    async fn viewer_label(
        state: &AppState,
        vm_id: &str,
    ) -> Result<(Option<horcrux_common::domain::SignedLabel>, bool), ApiError> {
        let adopted = crate::api::hx_console_ask::adopted_label(vm_id);
        let any =
            crate::domain::guard::any() || !crate::api::hx_console_ask::adopted_guests().is_empty();
        let label = if crate::domain::guard::any() {
            crate::domain::label_for_viewer(
                &crate::db::config_store::ConfigStore::new(&state.database),
                vm_id,
            )
            .await?
        } else {
            None
        }
        .or(adopted);
        Ok((label, any))
    }

    /// `GET /api/console/:vm_id/hxc/frame`: what a native viewer (desktop, Android, iOS) draws around the picture, from the same
    /// record the web page uses. Only the trust level (a name from the fixed palette), the label text, the domain name and the
    /// verified flag; the colour is the client's own palette entry for that name, never a string from here or from the guest.
    pub async fn frame(
        State(state): State<Arc<AppState>>,
        Path(vm_id): Path<String>,
    ) -> Result<Json<serde_json::Value>, ApiError> {
        if hx_cluster::locate(&state, &vm_id).await == Located::Unknown {
            state.vm_manager.get_vm(&vm_id).await?;
        }
        let (label, any) = viewer_label(&state, &vm_id).await?;
        if let Some(g) = crate::api::hx_console_ask::gate() {
            g.refresh(&state).await; // a native viewer never loads the page: the gate learns the domain here
        }
        Ok(Json(match (label, any) {
            (Some(l), _) => serde_json::json!({
                "mode": "domain", "trust": l.trust.as_str(), "text": l.text, "name": l.name, "verified": l.verified,
            }),
            (None, true) => serde_json::json!({"mode": "nodomain"}),
            (None, false) => serde_json::json!({"mode": "none"}),
        }))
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
        /// Ask for a view-only session even though the user may send input
        /// (shadowing: watch without touching). Never grants anything the
        /// user's privileges do not: input, microphone and USB are dropped.
        #[serde(default)]
        view_only: bool,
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
        let sandbox = uri.path().starts_with("/api/sandbox/");
        let sandbox_clipboard = if sandbox {
            crate::api::sandbox::clipboard(&state, &vm_id, &user).await?
        } else {
            false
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
                        input: has(Privilege::VmConsoleInput) && !req.view_only,
                        clipboard: has(Privilege::VmConsoleClipboard),
                        mic: has(Privilege::VmConsoleAudioMic) && !req.view_only,
                        files: has(Privilege::VmConsoleFiles),
                        usb: has(Privilege::VmConsoleInput)
                            && has(Privilege::VmConsoleUsb)
                            && !req.view_only,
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
                    allow_input: (sandbox || has(Privilege::VmConsoleInput)) && !req.view_only,
                    allow_clipboard: if sandbox {
                        sandbox_clipboard
                    } else {
                        has(Privilege::VmConsoleClipboard)
                    },
                    allow_mic: !sandbox
                        && has(Privilege::VmConsoleInput)
                        && has(Privilege::VmConsoleAudioMic)
                        && !req.view_only,
                    allow_files: !sandbox && has(Privilege::VmConsoleFiles),
                    allow_usb: !sandbox
                        && has(Privilege::VmConsoleInput)
                        && has(Privilege::VmConsoleUsb)
                        && !req.view_only,
                    candidate_ips: ips,
                    relay_tag,
                    expires_at: 0,
                    grant_id: if sandbox {
                        String::new()
                    } else {
                        uuid::Uuid::new_v4().simple().to_string()
                    },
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
            hxc::relay::ice_servers(
                host.as_deref(),
                &relay_tag,
                horcrux_auth::tls::serving_tls(),
            )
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
        let servers =
            hxc::relay::ice_servers(host.as_deref(), &tag, horcrux_auth::tls::serving_tls());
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
                    allow_mic: input && mic,
                    allow_files: files,
                    allow_usb: input && usb,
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
                    allow_mic: has(Privilege::VmConsoleInput) && has(Privilege::VmConsoleAudioMic),
                    allow_files: has(Privilege::VmConsoleFiles),
                    allow_usb: has(Privilege::VmConsoleInput) && has(Privilege::VmConsoleUsb),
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

    /// Who may see and end other users' console sessions of a VM
    /// (VM.PowerMgmt). Everyone with VM.Console sees and ends
    /// their own.
    fn sees_all_sessions(
        principal: &Option<Extension<crate::auth::store::Principal>>,
        vm_id: &str,
    ) -> bool {
        let acl_path = format!("/vms/{vm_id}");
        principal
            .as_ref()
            .map(|Extension(pr)| pr.has(Privilege::VmPowerMgmt, &acl_path))
            .unwrap_or(false)
    }

    pub async fn sessions(
        Path(vm_id): Path<String>,
        user: Option<Extension<AuthUser>>,
        principal: Option<Extension<crate::auth::store::Principal>>,
    ) -> Result<Json<Vec<hxc::SessionInfo>>, ApiError> {
        let Extension(user) = user.ok_or(ApiError::AuthenticationFailed)?;
        let mut all = broker().sessions(Some(&vm_id)).await;
        if !sees_all_sessions(&principal, &vm_id) {
            all.retain(|s| s.user == user.username);
        }
        Ok(Json(all))
    }

    pub async fn stop_session(
        State(state): State<Arc<AppState>>,
        Path((vm_id, session_id)): Path<(String, String)>,
        user: Option<Extension<AuthUser>>,
        principal: Option<Extension<crate::auth::store::Principal>>,
    ) -> Result<axum::http::StatusCode, ApiError> {
        let Extension(user) = user.ok_or(ApiError::AuthenticationFailed)?;
        let acl_path = format!("/vms/{vm_id}");
        let may_end_any = principal
            .as_ref()
            .map(|Extension(pr)| pr.has(Privilege::VmPowerMgmt, &acl_path))
            .unwrap_or(false);
        let owned = broker()
            .sessions(Some(&vm_id))
            .await
            .iter()
            .any(|s| s.id == session_id && s.user == user.username);
        if !owned && !may_end_any {
            // not theirs: the same answer as for a session that does not exist
            return Err(ApiError::NotFound(format!("console session {session_id}")));
        }
        // an administrator ended it: the client must not resume it anywhere.
        // Revoke the grant BEFORE closing the session: a client that sees the
        // connection drop resumes at once, and with the grant still valid
        // that resume could win the race and reopen the session it was
        // just ended from.
        revoke_session_grant(&state, &session_id).await;
        if broker().stop(Some(&vm_id), Some(&session_id)).await == 0 {
            return Err(ApiError::NotFound(format!("console session {session_id}")));
        }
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
        summary: String,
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
            summary: "Guest tools require a QEMU VM".into(),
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
            if st.running
                && qga.exists()
                && !st
                    .last_install
                    .as_ref()
                    .is_some_and(|s| s.finished.is_none())
            {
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
            Some("no guest tools image found on this node".into())
        } else if !st.guest_agent
            && st.last_install.is_none()
            && !disk
                .as_ref()
                .is_some_and(|d| crate::vm::display::DisplayRuntime::qga_socket(d).exists())
        {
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
        st.summary = hxc::deliver::summary(
            st.last_install.as_ref(),
            st.in_use.as_deref(),
            st.running,
            st.blocked.as_deref(),
        );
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
        if st.running
            && st
                .last_install
                .as_ref()
                .is_some_and(|s| s.state == "waiting")
            && hxc::deliver::try_now(&vm_id)
        {
            return Ok((axum::http::StatusCode::ACCEPTED, Json(st)));
        }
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
        hxc::deliver::record_request(&ticket, &qga).map_err(ApiError::Conflict)?;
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
                    if hxc::deliver::last_install(&vm2).is_some_and(|s| s.state == "stopped") {
                        "guest tools install paused".into()
                    } else if ok {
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

        /// Start the WebRTC session a redeemed ticket buys: the session
        /// id, the SDP answer and the session's first resume grant.
        pub(super) async fn start_session(
            &self,
            t: HxcTicket,
            sdp: &str,
        ) -> Result<(String, String, Option<(String, i64)>), String> {
            let settings = hxc_settings::get();
            if broker().live_sessions_for(&t.vm_id).await
                >= settings.max_sessions_per_guest as usize
            {
                return Err(format!(
                    "this VM already has {} console sessions (max_sessions_per_guest)",
                    settings.max_sessions_per_guest
                ));
            }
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
            let session_id = uuid::Uuid::new_v4().simple().to_string();
            let req = session::SessionRequest {
                session_id: session_id.clone(),
                vm_id: t.vm_id.clone(),
                user: t.username.clone(),
                profile: t.profile,
                allow_input: t.allow_input,
                allow_mic: t.allow_input && t.allow_mic,
                encoder_caps: hxc::encode::caps(&settings).await,
                settings: settings.clone(),
                qmp_socket: rt.qmp_socket,
                candidate_ips: t.candidate_ips.clone(),
                offer_sdp: sdp.to_string(),
                allow_clipboard: t.allow_clipboard,
                allow_files: t.allow_files,
                allow_usb: t.allow_input && t.allow_usb,
                on_file: settings.files.audit.then(|| {
                    let audit = self.audit.clone();
                    let (user, vm, sid) = (t.username.clone(), t.vm_id.clone(), session_id.clone());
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
            };
            let record = vm.display.record_console;
            match session::start(req).await {
                Ok((handle, answer)) => {
                    let handle = broker().add_session(handle).await;
                    let grant = grant_for(&t);
                    if t.vm_id.starts_with("hxs") && t.grant_id.is_empty() {
                        let mut done = handle.done.clone();
                        let id = t.vm_id.clone();
                        tokio::spawn(async move {
                            while !*done.borrow() {
                                if done.changed().await.is_err() {
                                    break;
                                }
                            }
                            if let Some(state) = STATE.get() {
                                crate::api::sandbox::console_closed(state, &id).await;
                            }
                        });
                    }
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
