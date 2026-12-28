//! Occlumency policy between domains: API, service broker and the host's vsock listener
//! (docs/OCCLUMENCY-POLICY.md, design section 6). Everything lives under `/api/occlumency/policy`.
//!
//! Opt-in: on a host whose `/etc/horcrux/role.toml` does not say `role = "occlumency"` every route answers 424
//! `role-not-occlumency`, `spawn` starts nothing, no table is created and no socket is opened.
//!
//! The loosening of a `red` domain is NOT confirmable here: the API answers 409 and the confirmation is `horcrux policy apply
//! --confirm-loosening` on the host console (design section 6: console or second factor).
//! RBAC: `/api/occlumency/*` = Sys.Audit to read, Sys.Modify to change (privileges.rs).
use super::occlumency_domains::policy_views;
use crate::error::ApiError;
use crate::middleware::auth::AuthUser;
use crate::AppState;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Extension, Json, Router};
use horcrux_convert::probe::Probe;
use horcrux_convert::role::{self, Role};
use horcrux_policy::audit::AuditLog;
use horcrux_policy::broker::{self, Broker, Deliver, Outcome, Request};
use horcrux_policy::paths::{with_netvm, Paths};
use horcrux_policy::store::{ApplyError, Ensured, Nft, RealNft, Store};
use horcrux_policy::*;
use serde::Deserialize;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

pub fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/occlumency/policy", get(status))
        .route("/api/occlumency/policy/preview", post(preview))
        .route("/api/occlumency/policy/apply", post(apply))
        .route("/api/occlumency/policy/undo", post(undo))
        .route("/api/occlumency/policy/history", get(history))
        .route("/api/occlumency/policy/explain", get(explain))
        .route("/api/occlumency/policy/audit", get(audit))
        .route("/api/occlumency/policy/asks", get(asks))
        .route("/api/occlumency/policy/asks/:id", post(answer))
}

#[cfg(feature = "qemu")]
fn running_vm(vm: &str) -> bool {
    horcrux_vm::vm::QemuManager::process_running(vm)
}
#[cfg(not(feature = "qemu"))]
fn running_vm(_vm: &str) -> bool {
    false
}

/// Root-only (the admin socket, peer uid 0, mode 0600), NOT part of the HTTP API: the domain list exactly as the engine sees
/// it, for `horcrux policy ...` on the console.
///
/// The path is a constant, not a literal in `.route(..)`: the RBAC route scans of the integration tests read the source for
/// `.route("...")` and call each hit on the PUBLIC port, where this route does not exist. The test
/// `public_port_does_not_serve_the_local_domain_list` (tests/it/auth_e2e_tests.rs) proves the public port answers 404 for it.
pub const LOCAL_DOMAINS_PATH: &str = "/api/occlumency/policy/domains";

pub fn local_routes() -> Router<Arc<AppState>> {
    Router::new().route(LOCAL_DOMAINS_PATH, get(local_domains))
}

async fn local_domains(
    State(state): State<Arc<AppState>>,
) -> Result<Json<Vec<DomainView>>, ApiError> {
    Ok(Json(policy_views(&state).await.map_err(|e| {
        ApiError::ServiceUnavailable(format!("domain list: {e}"))
    })?))
}

fn role_on() -> bool {
    matches!(role::load_config(&Probe::real()), Some(Ok(c)) if c.role == Role::Occlumency)
}

/// Delivery into a domain: through the same guest tools port the console uses (clipboard, file upload). The caller is
/// always the host; no guest talks to another guest.
struct Deliverer {
    state: Arc<AppState>,
    handle: tokio::runtime::Handle,
    /// domain name -> backing VM id (from the domain list)
    vms: Mutex<std::collections::BTreeMap<String, String>>,
    /// domains whose QEMU was (or is being) started WITH a vsock device. A CID is only believed for these: another domain's
    /// QEMU could claim the CID of a running domain that has no device and speak as it.
    with_vsock: Mutex<std::collections::BTreeSet<String>>,
}

impl Deliver for Deliverer {
    #[cfg(not(feature = "qemu"))]
    fn deliver(&self, _from: &str, _to: &str, _req: &Request) -> Result<String, String> {
        // the guest tools port belongs to the QEMU console code
        Err("this build has no QEMU support: nothing can be delivered into a domain".into())
    }

    #[cfg(feature = "qemu")]
    fn deliver(&self, from: &str, to: &str, req: &Request) -> Result<String, String> {
        let vm = self
            .vms
            .lock()
            .unwrap()
            .get(to)
            .cloned()
            .ok_or("the target domain has no VM id")?;
        self.handle.block_on(async {
            let cfg = self
                .state
                .vm_manager
                .get_vm(&vm)
                .await
                .map_err(|e| e.to_string())?;
            let disk = crate::console::runtime_disk(&cfg).map_err(|e| e.to_string())?;
            let rt = crate::vm::display::DisplayRuntime::load(&disk)
                .await
                .map_err(|e| format!("the domain is not running ({e})"))?;
            let sock = rt
                .guest_tools_socket
                .ok_or("the domain has no guest tools port")?;
            push(&sock, from, req).await
        })
    }
}

/// How long a delivery waits for the target's guest tools port. A console session of the owner holds that port (the QEMU
/// chardev serves one client at a time) and lets go when the viewer closes; waiting a while covers a viewer that is
/// about to close, the error says what to do when it does not.
#[cfg(feature = "qemu")]
const PORT_WAIT: Duration = Duration::from_secs(30);

#[cfg(feature = "qemu")]
async fn push(sock: &std::path::Path, from: &str, req: &Request) -> Result<String, String> {
    use horcrux_guest_proto::{Clipboard, FileData, FileOpen, HostHello, Msg};
    let hh = HostHello {
        clipboard_max_bytes: broker::MAX_TEXT as u32,
        files: matches!(req, Request::File { .. }),
        file_window: 256 << 10,
        file_chunk: 32 << 10,
        file_max_bytes: broker::MAX_FILE as u64,
        ..Default::default()
    };
    let deadline = tokio::time::Instant::now() + PORT_WAIT;
    let mut link = loop {
        match horcrux_vm::console::hxc::guest::connect(sock, Duration::from_secs(4), hh.clone())
            .await?
        {
            Some(l) => break l,
            None if tokio::time::Instant::now() < deadline => {
                tokio::time::sleep(Duration::from_secs(2)).await
            }
            None => {
                return Err("the guest tools did not answer (not installed, not running, or a console window of this domain is open and holds the port: close it and try again)".into())
            }
        }
    };
    let wait = |d| Duration::from_secs(d);
    let mut note = String::new();
    match req {
        Request::Copy { text, .. } => {
            if !link.hello.caps.clipboard {
                return Err("the guest tools have no clipboard (no graphical session or no xclip/wl-clipboard)".into());
            }
            link.tx
                .send(Msg::Clipboard(Clipboard {
                    mime: "text/plain".into(),
                    text: text.clone(),
                }))
                .await
                .map_err(|e| e.to_string())?;
        }
        Request::Url { url, .. } => {
            if link.hello.caps.open_url {
                link.tx
                    .send(Msg::OpenUrl(url.clone()))
                    .await
                    .map_err(|e| e.to_string())?;
            } else if link.hello.caps.clipboard {
                // guest tools from before the link service: the best they can do is hold it in the clipboard
                note = "guest tools cannot open links: delivered as clipboard text".into();
                link.tx
                    .send(Msg::Clipboard(Clipboard {
                        mime: "text/plain".into(),
                        text: url.clone(),
                    }))
                    .await
                    .map_err(|e| e.to_string())?;
            } else {
                return Err(
                    "the guest tools can neither open links nor hold them in a clipboard".into(),
                );
            }
        }
        Request::File { name, data, .. } => {
            if !link.hello.caps.files || !link.hello.caps.incoming {
                return Err("the guest tools in this domain are too old for the fixed Incoming folder (update them); nothing was written".into());
            }
            link.tx
                .send(Msg::FileOpen(FileOpen {
                    id: 1,
                    kind: "incoming".into(),
                    // the SENDER's name, from the host's own record; the guest makes Incoming/<this>/ and nothing else
                    path: from.to_string(),
                    name: name.clone(),
                    size: data.len() as u64,
                    mime: String::new(),
                }))
                .await
                .map_err(|e| e.to_string())?;
            let mut acked = 0u64;
            let mut sent = 0usize;
            let window = 256usize << 10;
            let mut first = true;
            loop {
                // wait for the receiver: first its OK for the open, then progress
                if first || sent >= data.len() || sent as u64 > acked + window as u64 {
                    match tokio::time::timeout(wait(20), link.rx.recv()).await {
                        Ok(Some(Msg::FileStatus(s))) if s.id == 1 => {
                            if let Some(e) = s.error {
                                return Err(format!("the guest refused the file: {e}"));
                            }
                            acked = s.bytes;
                            first = false;
                            if s.done {
                                return Ok(format!("stored as {}", s.path.unwrap_or_default()));
                            }
                        }
                        Ok(Some(_)) => continue,
                        _ => {
                            return Err(
                                "the guest tools stopped answering during the transfer".into()
                            )
                        }
                    }
                    if data.is_empty() {
                        return Ok(String::new());
                    }
                }
                if sent < data.len() {
                    let end = (sent + (32 << 10)).min(data.len());
                    link.tx
                        .send(Msg::FileData(FileData {
                            id: 1,
                            offset: sent as u64,
                            data: data[sent..end].to_vec(),
                        }))
                        .await
                        .map_err(|e| e.to_string())?;
                    sent = end;
                }
            }
        }
    }
    // the guest tools handle messages in order: a Pong for our Ping means the message before it was processed; a guest that
    // refused to open the link says so in a log line before the Pong
    link.tx
        .send(Msg::Ping(0x0cc))
        .await
        .map_err(|e| e.to_string())?;
    let mut refused = None;
    loop {
        match tokio::time::timeout(wait(5), link.rx.recv()).await {
            Ok(Some(Msg::Pong(0x0cc))) => {
                return match refused {
                    Some(why) => Err(why),
                    None => Ok(note),
                }
            }
            Ok(Some(Msg::Log(l))) if l.starts_with("open-url: refused") => refused = Some(l),
            Ok(Some(_)) => continue,
            _ => return Err("the guest tools did not confirm".into()),
        }
    }
}

pub struct Occ {
    paths: Paths,
    store: Store<RealNft>,
    broker: Broker<DelRef>,
    deliver_vms: Arc<Deliverer>,
    /// Serialises everything that changes the kernel rules or the broker's table.
    apply_lock: Mutex<()>,
}

static OCC: OnceLock<Arc<Occ>> = OnceLock::new();

impl Occ {
    fn init(state: &Arc<AppState>) -> Arc<Occ> {
        OCC.get_or_init(|| {
            let paths = Paths::under(&PathBuf::from("/"));
            let store = Store::new(&paths.state, RealNft, AuditLog::new(&paths.audit));
            // the real list arrives with the first refresh (spawn), from the domains component; until then: nobody known = every port dropped
            let doms: Vec<DomainView> = vec![];
            let compiled = store
                .compile_active(&doms)
                .or_else(|_| compile(&Policy::default(), &doms))
                .unwrap_or_else(|_| compile(&Policy::default(), &[]).expect("empty compiles"));
            let del = Arc::new(Deliverer {
                state: state.clone(),
                handle: tokio::runtime::Handle::current(),
                vms: Mutex::new(Default::default()),
                with_vsock: Mutex::new(Default::default()),
            });
            let broker = Broker::new(
                compiled,
                &doms,
                AuditLog::new(&paths.audit),
                DelRef(del.clone()),
            );
            Arc::new(Occ {
                paths,
                store,
                broker,
                deliver_vms: del,
                apply_lock: Mutex::new(()),
            })
        })
        .clone()
    }

    /// Put the ACTIVE policy on `doms` (the domains component's list of right now) and hand the result to the broker.
    /// Idempotent and cheap when nothing changed (one `nft list`); loads the rules again when they were flushed.
    /// One caller at a time, so a gate, the watchdog and an apply never interleave.
    fn refresh(&self, doms: &[DomainView]) -> Result<Ensured, String> {
        let _one = self.apply_lock.lock().unwrap_or_else(|e| e.into_inner());
        *self.deliver_vms.vms.lock().unwrap() = doms
            .iter()
            .filter_map(|d| d.vm_id.clone().map(|v| (d.id.clone(), v)))
            .collect();
        // A host with no domain and no table of ours stays untouched. Once the table exists it is kept current,
        // also for an empty list (then every port on a zone bridge is dropped).
        let have_table = !matches!(self.store.nft.stamp(), Ok(None));
        let out = if doms.is_empty() && !have_table {
            Ok(Ensured::Unchanged)
        } else {
            self.store.ensure(doms).map_err(|e| format!("{e:?}"))
        };
        let compiled = match &out {
            Ok(_) => self
                .store
                .compile_active(doms)
                .or_else(|_| compile(&Policy::default(), doms))
                .map_err(|d| format!("{d:?}")),
            Err(e) => Err(e.clone()),
        };
        let compiled = match compiled {
            Ok(c) => c,
            Err(e) => {
                // the kernel rules could not be put on these domains: the broker must not keep deciding with older, looser ones
                if let Ok(c) = compile(&Policy::default(), doms) {
                    self.broker.update(c, doms);
                }
                return Err(e);
            }
        };
        let out = out?;
        self.broker.update(compiled, doms);
        Ok(out)
    }
}

/// The domains as the policy sees them right now (domains component + the net VM when it is up).
async fn live_raw(state: &Arc<AppState>) -> Result<Vec<DomainView>, String> {
    let v = policy_views(state)
        .await
        .map_err(|e| format!("domain list: {e}"))?;
    with_netvm(&Paths::under(&PathBuf::from("/")), v).map_err(|e| format!("domain list: {e}"))
}

async fn live(state: &Arc<AppState>) -> Result<Vec<DomainView>, ApiError> {
    live_raw(state).await.map_err(ApiError::ServiceUnavailable)
}

struct DelRef(Arc<Deliverer>);
impl Deliver for DelRef {
    fn deliver(&self, from: &str, to: &str, req: &Request) -> Result<String, String> {
        self.0.deliver(from, to, req)
    }
    fn running(&self, domain: &str) -> bool {
        let vm = self.0.vms.lock().unwrap().get(domain).cloned();
        let has_device = self.0.with_vsock.lock().unwrap().contains(domain);
        has_device && vm.is_some_and(|v| running_vm(&v))
    }
}

fn occ(state: &Arc<AppState>) -> Result<Arc<Occ>, ApiError> {
    if !role_on() {
        return Err(ApiError::NotAvailable {
            reason: "role-not-occlumency",
            message:
                "This host does not run the Occlumency role, so there is no policy between domains."
                    .into(),
            hint: "The role is chosen at install time or with `horcrux role` on the console."
                .into(),
        });
    }
    Ok(Occ::init(state))
}

async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> T + Send + 'static,
) -> Result<T, ApiError> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|e| ApiError::Internal(e.to_string()))
}

fn refused(d: Vec<Diagnostic>) -> Response {
    let details = d
        .iter()
        .map(|x| x.to_string())
        .collect::<Vec<_>>()
        .join("\n");
    (StatusCode::UNPROCESSABLE_ENTITY, Json(serde_json::json!({"error": "policy-refused", "message": "The file is wrong. The active policy is unchanged.", "details": details, "diagnostics": d}))).into_response()
}

fn apply_err(e: ApplyError) -> Response {
    match e {
        ApplyError::Refused(d) => refused(d),
        ApplyError::NeedsConfirmation(c) => (
            StatusCode::CONFLICT,
            Json(serde_json::json!({"error": "needs-confirmation", "message": "This loosens a red domain. Confirm it with `horcrux policy apply --confirm-loosening` on the host console. The active policy is unchanged.", "changes": c})),
        )
            .into_response(),
        ApplyError::Stale { active } => (StatusCode::CONFLICT, Json(serde_json::json!({"error": "stale", "message": "The active policy changed since you looked.", "active_sha256": active}))).into_response(),
        ApplyError::Failed(m) => (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({"error": "apply-failed", "message": m}))).into_response(),
        ApplyError::NothingToUndo => (StatusCode::CONFLICT, Json(serde_json::json!({"error": "nothing-to-undo", "message": "There is no earlier version."}))).into_response(),
    }
}

fn who(u: &AuthUser) -> String {
    format!("api:{}", u.username)
}

async fn status(State(state): State<Arc<AppState>>) -> Result<Json<serde_json::Value>, ApiError> {
    let o = occ(&state)?;
    let doms = live(&state).await.unwrap_or_default();
    blocking(move || {
        let refreshed = o.refresh(&doms);
        let meta = o.store.meta();
        let compiled = o.store.compile_active(&doms).ok();
        let table = horcrux_helper::proto::NftTable::new("hx_policy").ok().is_some_and(|table| {
            horcrux_helper::client::backend()
                .call(horcrux_helper::proto::Op::Nft { cmd: horcrux_helper::proto::NftCmd::ListTable { family: horcrux_helper::proto::NftFamily::Bridge, table } })
                .is_ok()
        });
        serde_json::json!({
            "enabled": true,
            "text": o.store.active_text(),
            "sha256": o.store.active_sha(),
            "version": meta.as_ref().map(|m| m.version),
            "applied_at": meta.as_ref().map(|m| m.applied_at),
            "kernel_table_present": table,
            "rules_active": o.store.enforced(&doms).unwrap_or(false),
            "refresh_error": refreshed.err(),
            "domains": doms.iter().map(|d| serde_json::json!({"id": d.id, "label": d.label, "has_nic": !d.taps.is_empty(), "ports": d.taps.iter().map(|t| t.ifname.clone()).collect::<Vec<_>>(), "vsock_cid": d.vsock_cid, "running": o.deliver_vms.vms.lock().unwrap().get(&d.id).is_some_and(|v| running_vm(v))})).collect::<Vec<_>>(),
            "net_vm_up": doms.iter().any(|d| d.is_netvm),
            "compiles": compiled.is_some(),
            "warnings": compiled.map(|c| c.warnings).unwrap_or_default(),
            "vsock_ports": {"clipboard": PORT_COPY, "file": PORT_FILE, "url": PORT_URL},
        })
    })
    .await
    .map(Json)
}

#[derive(Deserialize)]
struct TextBody {
    text: String,
    #[serde(default)]
    expect_sha256: Option<String>,
}

async fn preview(
    State(state): State<Arc<AppState>>,
    Json(b): Json<TextBody>,
) -> Result<Response, ApiError> {
    let o = occ(&state)?;
    let doms = live(&state).await?;
    blocking(move || {
        Ok(match o.store.preview(&b.text, &doms) {
            Ok(p) => Json(p).into_response(),
            Err(d) => refused(d),
        })
    })
    .await?
}

async fn apply(
    State(state): State<Arc<AppState>>,
    Extension(user): Extension<AuthUser>,
    Json(b): Json<TextBody>,
) -> Result<Response, ApiError> {
    let o = occ(&state)?;
    let w = who(&user);
    let doms = live(&state).await?;
    blocking(move || {
        let _one = o.apply_lock.lock().unwrap_or_else(|e| e.into_inner());
        Ok(
            match o
                .store
                .apply(&b.text, &doms, false, b.expect_sha256.as_deref(), &w)
            {
                Ok(p) => {
                    drop(_one);
                    let _ = o.refresh(&doms);
                    Json(p).into_response()
                }
                Err(e) => apply_err(e),
            },
        )
    })
    .await?
}

async fn undo(
    State(state): State<Arc<AppState>>,
    Extension(user): Extension<AuthUser>,
) -> Result<Response, ApiError> {
    let o = occ(&state)?;
    let w = who(&user);
    let doms = live(&state).await?;
    blocking(move || {
        let one = o.apply_lock.lock().unwrap_or_else(|e| e.into_inner());
        Ok(match o.store.undo(&doms, false, &w) {
            Ok(p) => {
                drop(one);
                let _ = o.refresh(&doms);
                Json(p).into_response()
            }
            Err(e) => apply_err(e),
        })
    })
    .await?
}

async fn history(State(state): State<Arc<AppState>>) -> Result<Json<serde_json::Value>, ApiError> {
    let o = occ(&state)?;
    blocking(move || serde_json::json!({"versions": o.store.history().into_iter().map(|(n, s)| serde_json::json!({"version": n, "sha256": s})).collect::<Vec<_>>()})).await.map(Json)
}

#[derive(Deserialize)]
struct ExplainQ {
    from: String,
    to: String,
}

async fn explain(
    State(state): State<Arc<AppState>>,
    Query(q): Query<ExplainQ>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let o = occ(&state)?;
    if !valid_id(&q.from) || !valid_id(&q.to) {
        return Err(ApiError::BadRequest("from and to are domain names".into()));
    }
    let doms = live(&state).await?;
    blocking(move || {
        let c = o.store.compile_active(&doms).map_err(|d| {
            ApiError::ServiceUnavailable(format!(
                "the active policy does not compile against the current domains: {}",
                d.iter()
                    .map(|x| x.to_string())
                    .collect::<Vec<_>>()
                    .join("; ")
            ))
        })?;
        let net: Vec<_> = c
            .net
            .iter()
            .filter(|n| n.from == q.from && n.to == q.to)
            .map(
                |n| serde_json::json!({"service": n.service.to_string(), "rule_line": n.rule_line}),
            )
            .collect();
        let svc: Vec<_> = ServiceKind::ALL
            .iter()
            .map(|k| {
                let (d, l) = c.decide(&q.from, &q.to, *k);
                serde_json::json!({"service": k.as_str(), "decision": d, "rule_line": l})
            })
            .collect();
        Ok(Json(
            serde_json::json!({"from": q.from, "to": q.to, "network": net, "services": svc}),
        ))
    })
    .await?
}

#[derive(Deserialize)]
struct AuditQ {
    #[serde(default)]
    limit: Option<usize>,
    #[serde(default)]
    since: Option<u64>,
}

async fn audit(
    State(state): State<Arc<AppState>>,
    Query(q): Query<AuditQ>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let o = occ(&state)?;
    blocking(move || {
        let a = AuditLog::new(&o.paths.audit);
        let ev = a
            .read(q.limit.unwrap_or(100).clamp(1, 1000), q.since.unwrap_or(0))
            .map_err(|e| ApiError::Internal(e.to_string()))?;
        Ok(Json(
            serde_json::json!({"events": ev, "chain_ok": a.verify().is_ok()}),
        ))
    })
    .await?
}

async fn asks(State(state): State<Arc<AppState>>) -> Result<Json<serde_json::Value>, ApiError> {
    let o = occ(&state)?;
    blocking(move || serde_json::json!({"asks": o.broker.asks()}))
        .await
        .map(Json)
}

#[derive(Deserialize)]
struct AnswerBody {
    answer: String,
}

async fn answer(
    State(state): State<Arc<AppState>>,
    Extension(user): Extension<AuthUser>,
    Path(id): Path<String>,
    Json(b): Json<AnswerBody>,
) -> Result<Response, ApiError> {
    let o = occ(&state)?;
    let allow = match b.answer.as_str() {
        "allow" => true,
        "deny" => false,
        _ => {
            return Err(ApiError::BadRequest(
                "answer is \"allow\" or \"deny\"".into(),
            ))
        }
    };
    if id.len() > 64 || !id.bytes().all(|c| c.is_ascii_hexdigit()) {
        return Err(ApiError::BadRequest("bad prompt id".into()));
    }
    let w = who(&user);
    blocking(move || match o.broker.answer(&id, allow, &w) {
        Ok(Outcome::Delivered) => Json(serde_json::json!({"result": "delivered"})).into_response(),
        Ok(Outcome::Denied(why)) => {
            Json(serde_json::json!({"result": "denied", "reason": why})).into_response()
        }
        Ok(Outcome::Pending(_)) => Json(serde_json::json!({"result": "pending"})).into_response(),
        Ok(Outcome::Failed(why)) => (
            StatusCode::BAD_GATEWAY,
            Json(serde_json::json!({"result": "delivery-failed", "reason": why})),
        )
            .into_response(),
        Err(e) => (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({"error": "no-such-prompt", "message": e})),
        )
            .into_response(),
    })
    .await
}

// ------------------------------------------------------------------------------------------------------------------
// Start-up, the start gate and the watchdog
// ------------------------------------------------------------------------------------------------------------------

/// Does this host use the rules engine? The Occlumency role, or a policy that was activated once (a host that switched
/// back to the server role keeps its domains under the rules they had). A role file that cannot be read counts as yes:
/// in doubt, deny.
fn engine_required() -> bool {
    match role::load_config(&Probe::real()) {
        Some(Ok(c)) if c.role == Role::Occlumency => true,
        Some(Err(_)) => true,
        _ => Paths::under(&PathBuf::from("/"))
            .state
            .join("active.toml")
            .exists(),
    }
}

/// What the domains component asks before it starts a domain.
struct PolicyGate {
    state: Arc<AppState>,
}

impl horcrux_vm::domain::gate::RulesGate for PolicyGate {
    fn required(&self) -> bool {
        engine_required()
    }

    fn before_start<'a>(
        &'a self,
        d: &'a horcrux_common::domain::Domain,
    ) -> horcrux_vm::domain::gate::BoxFut<'a, Result<horcrux_vm::domain::gate::StartPlan, String>>
    {
        Box::pin(async move {
            let o = Occ::init(&self.state);
            let doms = live_raw(&self.state).await?;
            let me = doms
                .iter()
                .find(|x| x.id == d.name)
                .ok_or("the domain is not in the rule list (its record does not verify?)")?;
            // a domain with a network must have the one port the rules know; otherwise it would come up unfiltered
            if d.bridge().is_some() && me.taps.is_empty() {
                return Err("its VM config does not match its record (one NIC on its zone bridge), so no rules can name its port".into());
            }
            // the record the list was built from must be the very one that is being started
            if me.vm_id.as_deref() != Some(d.vm_id.as_str()) || me.vsock_cid != Some(d.vsock_cid) {
                return Err("the domain changed while it was being started".into());
            }
            let cid = me.vsock_cid;
            let o2 = o.clone();
            let doms2 = doms.clone();
            let needs = tokio::task::spawn_blocking(move || -> Result<bool, String> {
                o2.refresh(&doms2)?;
                // read it back: the kernel must show exactly these rules before we say yes
                if !o2.store.enforced(&doms2)? {
                    return Err("the kernel does not show the rules after loading them".into());
                }
                let c = o2
                    .store
                    .compile_active(&doms2)
                    .map_err(|e| format!("{e:?}"))?;
                Ok(cid.is_some_and(|cid| c.vsock_for_cid(cid).is_some()))
            })
            .await
            .map_err(|e| e.to_string())??;
            let vsock_cid = if needs { cid } else { None };
            if vsock_cid.is_some() {
                vsock_device_ready()?;
                o.deliver_vms
                    .with_vsock
                    .lock()
                    .unwrap()
                    .insert(d.name.clone());
            } else {
                o.deliver_vms.with_vsock.lock().unwrap().remove(&d.name);
            }
            Ok(horcrux_vm::domain::gate::StartPlan { vsock_cid })
        })
    }
}

/// `/dev/vhost-vsock` must exist for a guest to get its service channel; load the module once if it is missing.
fn vsock_device_ready() -> Result<(), String> {
    let dev = std::path::Path::new("/dev/vhost-vsock");
    if !dev.exists() {
        // the privileged helper loads it (a module of its policy's list)
        if let Ok(name) = horcrux_helper::proto::ModuleName::new("vhost_vsock") {
            let _ = horcrux_helper::client::backend()
                .call(horcrux_helper::proto::Op::ModuleLoad { name });
        }
        for _ in 0..20 {
            if dev.exists() {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }
    if dev.exists() {
        Ok(())
    } else {
        Err("this kernel has no vhost-vsock (/dev/vhost-vsock), which the services between domains need".into())
    }
}

/// Called once at API start. Installs the start gate always (it does nothing on a host without the role and without an
/// active policy), and starts the watchdog and the vsock listeners only when the engine is in use.
pub fn spawn(state: Arc<AppState>) {
    horcrux_vm::domain::gate::install(Arc::new(PolicyGate {
        state: state.clone(),
    }));
    tokio::spawn(async move {
        let mut events = horcrux_vm::domain::events();
        let mut bad = 0u32;
        let mut started = false;
        let mut serving = false;
        loop {
            // asked again every round: a policy applied later (on a host that started without one) is watched from then on
            if engine_required() {
                let o = Occ::init(&state);
                // The first round fails closed before anything else: the rules for the domains that exist right now. Domains
                // that were left running by a previous manager are covered too; when the rules cannot be loaded they are stopped.
                watch_once(&state, &o, &mut bad, !started).await;
                started = true;
                if !serving && role_on() {
                    serving = true;
                    for port in [PORT_COPY, PORT_FILE, PORT_URL] {
                        let o = o.clone();
                        tokio::spawn(vsock::serve(o, port));
                    }
                }
                let o3 = o.clone();
                let _ = tokio::task::spawn_blocking(move || o3.broker.expire()).await;
            }
            // a change in the domains component is in the rules at once; the timer is only the safety net
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_secs(5)) => {}
                ev = events.recv() => {
                    if let Err(tokio::sync::broadcast::error::RecvError::Closed) = ev {
                        tokio::time::sleep(Duration::from_secs(1)).await;
                    }
                }
            }
        }
    });
}

/// One round of the watchdog: put the rules on the domains of right now and prove it by reading the kernel back.
/// Two failed rounds in a row (or one at start-up) = the rules cannot be loaded: every running domain is stopped,
/// because a domain must never run on without its rules. The stop is audited.
async fn watch_once(state: &Arc<AppState>, o: &Arc<Occ>, bad: &mut u32, startup: bool) {
    let result: Result<usize, String> = async {
        let doms = live_raw(state).await?;
        let o2 = o.clone();
        tokio::task::spawn_blocking(move || {
            o2.refresh(&doms)?;
            if !doms.is_empty() && !o2.store.enforced(&doms)? {
                return Err("the kernel does not show the rules after loading them".to_string());
            }
            Ok(doms.len())
        })
        .await
        .map_err(|e| e.to_string())?
    }
    .await;
    match result {
        Ok(_) => *bad = 0,
        Err(e) => {
            *bad += 1;
            tracing::warn!("occlumency policy: the rules are not active: {e}");
            if startup || *bad >= 2 {
                stop_running_domains(state, o, &e).await;
            }
        }
    }
}

async fn stop_running_domains(state: &Arc<AppState>, o: &Arc<Occ>, why: &str) {
    let store = crate::db::config_store::ConfigStore::new(&state.database);
    let Ok(all) = crate::domain::list(&store).await else {
        return;
    };
    for d in all {
        let running = state
            .vm_manager
            .get_vm(&d.vm_id)
            .await
            .map(|c| {
                matches!(
                    c.status,
                    horcrux_common::VmStatus::Running | horcrux_common::VmStatus::Paused
                )
            })
            .unwrap_or(false)
            || horcrux_vm::vm::QemuManager::process_running(&d.vm_id);
        if !running {
            continue;
        }
        let r = state.vm_manager.stop_vm(&d.vm_id).await;
        let _ = o.broker.audit_log().append(
            "rules-lost",
            "host",
            &d.id,
            "policy",
            if r.is_ok() { "stopped" } else { "stop-failed" },
            "watchdog",
            &format!(
                "the rules cannot be loaded ({why}); the domain is stopped rather than left running without them"
            ),
        );
    }
}

mod vsock {
    //! The host side of the guest -> host service channel (AF_VSOCK, host CID 2). The peer CID comes from the kernel.
    use super::*;
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use tokio::io::unix::AsyncFd;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    const MAX_CONN: usize = 16;

    fn listen(port: u32) -> std::io::Result<OwnedFd> {
        unsafe {
            let s = libc::socket(
                libc::AF_VSOCK,
                libc::SOCK_STREAM | libc::SOCK_NONBLOCK | libc::SOCK_CLOEXEC,
                0,
            );
            if s < 0 {
                return Err(std::io::Error::last_os_error());
            }
            let fd = OwnedFd::from_raw_fd(s);
            let mut sa: libc::sockaddr_vm = std::mem::zeroed();
            sa.svm_family = libc::AF_VSOCK as libc::sa_family_t;
            sa.svm_cid = libc::VMADDR_CID_ANY;
            sa.svm_port = port;
            if libc::bind(
                s,
                &sa as *const _ as *const libc::sockaddr,
                std::mem::size_of::<libc::sockaddr_vm>() as u32,
            ) != 0
                || libc::listen(s, 32) != 0
            {
                return Err(std::io::Error::last_os_error());
            }
            Ok(fd)
        }
    }

    fn accept(l: &OwnedFd) -> std::io::Result<(OwnedFd, u32)> {
        unsafe {
            let mut sa: libc::sockaddr_vm = std::mem::zeroed();
            let mut len = std::mem::size_of::<libc::sockaddr_vm>() as u32;
            let c = libc::accept4(
                l.as_raw_fd(),
                &mut sa as *mut _ as *mut libc::sockaddr,
                &mut len,
                libc::SOCK_NONBLOCK | libc::SOCK_CLOEXEC,
            );
            if c < 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok((OwnedFd::from_raw_fd(c), sa.svm_cid))
        }
    }

    pub async fn serve(o: Arc<Occ>, port: u32) {
        let l = match listen(port) {
            Ok(l) => l,
            Err(e) => {
                tracing::info!("occlumency policy: no vsock listener on port {port} ({e}); services between domains are unavailable on this kernel");
                return;
            }
        };
        // the fd is an OwnedFd that stays open and owned by the AsyncFd, which is what tokio's I/O-safety note asks for
        #[allow(deprecated)]
        let afd = match AsyncFd::new(l) {
            Ok(a) => a,
            Err(_) => return,
        };
        let sem = Arc::new(tokio::sync::Semaphore::new(MAX_CONN));
        loop {
            let mut g = match afd.readable().await {
                Ok(g) => g,
                Err(_) => return,
            };
            loop {
                match accept(afd.get_ref()) {
                    Ok((fd, cid)) => {
                        // the allow-list is checked before a single byte is read
                        let o2 = o.clone();
                        let ok =
                            tokio::task::spawn_blocking(move || o2.broker.allow_connect(cid, port))
                                .await
                                .unwrap_or(false);
                        let permit = sem.clone().try_acquire_owned();
                        if !ok || permit.is_err() {
                            drop(fd);
                            continue;
                        }
                        let o = o.clone();
                        tokio::spawn(async move {
                            let _permit = permit;
                            let _ = tokio::time::timeout(
                                Duration::from_secs(90),
                                conn(o, fd, cid, port),
                            )
                            .await;
                        });
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        g.clear_ready();
                        break;
                    }
                    Err(_) => break,
                }
            }
        }
    }

    async fn conn(o: Arc<Occ>, fd: OwnedFd, cid: u32, port: u32) -> std::io::Result<()> {
        // read/write/shutdown work on any stream socket, so tokio's UnixStream does the polling for the vsock fd
        let std_s = std::os::unix::net::UnixStream::from(fd);
        let s = tokio::net::UnixStream::from_std(std_s)?;
        conn_io(s, move |line, payload| {
            o.broker.handle(cid, port, &line, &payload)
        })
        .await
    }

    /// The wire protocol on any stream: one JSON header line, `size` raw bytes, one JSON answer line.
    pub(super) async fn conn_io<S, F>(mut s: S, handle: F) -> std::io::Result<()>
    where
        S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
        F: FnOnce(Vec<u8>, Vec<u8>) -> Outcome + Send + 'static,
    {
        let mut line = Vec::new();
        let mut b = [0u8; 1];
        loop {
            if tokio::time::timeout(Duration::from_secs(10), s.read_exact(&mut b))
                .await
                .is_err()
            {
                return Ok(());
            }
            line.push(b[0]);
            if b[0] == b'\n' || line.len() > broker::MAX_HEADER {
                break;
            }
        }
        let size = match broker::parse_header(&line) {
            Ok((_, n)) => n as usize,
            Err(_) => 0,
        };
        // grown as the bytes arrive: a header that claims 64 MiB costs nothing until the bytes really come
        let mut payload = Vec::new();
        if size > 0 {
            match tokio::time::timeout(
                Duration::from_secs(60),
                (&mut s).take(size as u64).read_to_end(&mut payload),
            )
            .await
            {
                Ok(Ok(n)) if n == size => {}
                _ => return Ok(()),
            }
        }
        let out = tokio::task::spawn_blocking(move || handle(line, payload))
            .await
            .unwrap_or(Outcome::Denied("internal error"));
        let reply = match out {
            Outcome::Delivered => r#"{"ok":true}"#.to_string(),
            Outcome::Denied(r) => format!("{{\"denied\":\"{r}\"}}"),
            // the sender is not told what the user chose
            Outcome::Pending(_) => r#"{"pending":true}"#.to_string(),
            // details are in the host's audit log; the sender learns only that it did not arrive
            Outcome::Failed(_) => r#"{"failed":"not delivered"}"#.to_string(),
        };
        let _ = s.write_all(reply.as_bytes()).await;
        let _ = s.write_all(b"\n").await;
        let _ = s.shutdown().await;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[derive(Default)]
    struct Sink(Mutex<Vec<(String, String)>>);
    struct SinkRef(Arc<Sink>);
    impl Deliver for SinkRef {
        fn deliver(&self, _from: &str, to: &str, r: &Request) -> Result<String, String> {
            self.0
                 .0
                .lock()
                .unwrap()
                .push((to.into(), format!("{:?}", r.kind())));
            Ok(String::new())
        }
    }

    fn dom(id: &str, label: &str, cid: u32) -> DomainView {
        DomainView {
            id: id.into(),
            label: label.into(),
            taps: vec![TapView {
                ifname: format!("tap{id}"),
                mac: format!("52:54:00:00:00:{cid:02x}"),
                ipv4: Some(format!("10.1.0.{cid}")),
                bridge: "hxz-w".into(),
            }],
            vsock_cid: Some(cid),
            is_netvm: false,
            vm_id: None,
        }
    }

    /// One request over a socket pair, the way a guest would send it; returns the answer line.
    async fn call(b: Arc<Broker<SinkRef>>, cid: u32, port: u32, wire: Vec<u8>) -> String {
        let (mut g, h) = tokio::io::duplex(1 << 16);
        let bb = b.clone();
        let t = tokio::spawn(async move {
            vsock::conn_io(h, move |l, p| bb.handle(cid, port, &l, &p)).await
        });
        g.write_all(&wire).await.unwrap();
        let mut out = String::new();
        g.read_to_string(&mut out).await.unwrap();
        t.await.unwrap().unwrap();
        out
    }

    #[tokio::test]
    async fn ask_flow_over_the_wire_and_the_answer_endpoint_logic() {
        let doms = vec![dom("work", "blue", 10), dom("personal", "green", 11)];
        let pol = parse("version = 1\n[[rule]]\nfrom = \"work\"\nto = \"personal\"\nclipboard = \"ask\"\nurl = \"allow\"\n").unwrap();
        let c = compile(&pol, &doms).unwrap();
        let d = tempfile::tempdir().unwrap();
        let sink = Arc::new(Sink::default());
        let b = Arc::new(Broker::new(
            c,
            &doms,
            AuditLog::new(d.path().join("a.jsonl")),
            SinkRef(sink.clone()),
        ));

        // ask: the sender only learns "pending"; nothing is delivered yet
        let r = call(
            b.clone(),
            10,
            4100,
            b"{\"op\":\"copy\",\"to\":\"personal\",\"size\":5}\nhello".to_vec(),
        )
        .await;
        assert_eq!(r.trim(), r#"{"pending":true}"#);
        assert!(sink.0.lock().unwrap().is_empty());
        let asks = b.asks();
        assert_eq!(asks.len(), 1);
        assert_eq!(
            (asks[0].from.label.as_str(), asks[0].to.label.as_str()),
            ("blue", "green")
        );
        // the user answers on the host
        assert_eq!(
            b.answer(&asks[0].id, true, "admin").unwrap(),
            Outcome::Delivered
        );
        assert_eq!(sink.0.lock().unwrap().len(), 1);

        // allow: delivered at once
        let r = call(
            b.clone(),
            10,
            4102,
            b"{\"op\":\"url\",\"to\":\"personal\",\"size\":0,\"url\":\"https://example.org/\"}\n"
                .to_vec(),
        )
        .await;
        assert_eq!(r.trim(), r#"{"ok":true}"#);
        assert_eq!(sink.0.lock().unwrap().len(), 2);

        // deny: not in the policy (personal -> work), and garbage, and an unknown peer
        let r = call(
            b.clone(),
            11,
            4100,
            b"{\"op\":\"copy\",\"to\":\"work\",\"size\":1}\nx".to_vec(),
        )
        .await;
        assert!(r.contains("denied"), "{r}");
        let r = call(b.clone(), 10, 4100, b"not json at all\n".to_vec()).await;
        assert!(r.contains("denied"), "{r}");
        let r = call(
            b.clone(),
            77,
            4102,
            b"{\"op\":\"url\",\"to\":\"personal\",\"size\":0,\"url\":\"https://example.org/\"}\n"
                .to_vec(),
        )
        .await;
        assert!(r.contains("denied"), "{r}");
        assert_eq!(
            sink.0.lock().unwrap().len(),
            2,
            "nothing else was delivered"
        );
        assert!(b.audit_log().verify().is_ok());
    }
}
