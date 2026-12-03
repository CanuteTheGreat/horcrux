//! Horcrux Console in a cluster (docs/design/horcrux-console.md, phase C4).
//!
//! * **Floating address** (`[console.cluster] vip`): one online node of the
//!   majority partition holds it ([`spawn_vip`]); clients use it (or its
//!   DNS name) for every guest of the cluster. The holder keeps it while it
//!   stays online and quorate (a returning node never takes it back, so a
//!   failback does not cut the sessions that came in through it); when the
//!   holder goes offline the lowest-named online node takes it and
//!   announces it with gratuitous ARP. A node that loses the majority drops
//!   it.
//! * **Owning node**: whichever node takes a console request finds the node
//!   that runs the guest ([`locate`]: this node, the HA placement, then the
//!   peers) and forwards the ticket and the SDP offer there; the owning node
//!   runs the session and the media goes straight to it (its own ICE
//!   candidates, its own relay), so the node that answered the request is
//!   not in the media path.
//! * **Resume**: every session carries a resume grant
//!   (`horcrux_auth::middleware::console_grant`), renewed while it runs.
//!   After a failover or a migration the client posts the grant to
//!   `POST /api/console/resume/ticket` + `.../offer` on the floating
//!   address (no sign-in: the node the user signed in to may be the one that
//!   failed) and gets a new session on the guest's new node with the same
//!   rights.
//!
//! Routes: `GET|PUT /api/cluster/console-endpoint` (Sys.Audit/Sys.Modify on
//! `/cluster`; a PUT is pushed to every online member), peer routes
//! `/api/ha/peer/console/{endpoint,locate,revoke}` (cluster-ha service
//! token), public `/api/console/resume/{ticket,offer}` (the grant is the
//! credential).
use crate::error::ApiError;
use crate::AppState;
use axum::{extract::State, routing::get, Extension, Json, Router};
use horcrux_common::console::ClusterConsoleSettings;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

/// Where a guest runs, as seen from this node.
#[derive(Debug, Clone, PartialEq)]
pub enum Located {
    /// Here (running, or known here and running nowhere else).
    Local,
    /// On another member: its name and API base URL.
    Remote { node: String, base: String },
    /// An HA guest that should run but runs nowhere right now (its node
    /// failed and the cluster is restarting it elsewhere).
    Recovering,
    /// Known on another member, running nowhere (stopped).
    Stopped,
    /// Nowhere this node can find.
    Unknown,
}

/// Request header that marks a forwarded console request: the receiving
/// node serves it itself or refuses, it never forwards again (no loops).
pub const HOP_HEADER: &str = "x-horcrux-console-hop";

fn http() -> &'static reqwest::Client {
    static C: OnceLock<reqwest::Client> = OnceLock::new();
    C.get_or_init(|| {
        // Members serve HTTPS with their own node CA (see the HA supervisor):
        // encrypted, not certificate-authenticated; what is sent is either a
        // signed grant or a single-use ticket, both useless to anyone else
        // beyond what they already allow.
        reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(3))
            .timeout(Duration::from_secs(20))
            .danger_accept_invalid_certs(true)
            .build()
            .unwrap_or_default()
    })
}

/// Find the node that runs `vm_id`.
pub async fn locate(state: &Arc<AppState>, vm_id: &str) -> Located {
    let known_here = state.vm_manager.get_vm(vm_id).await.is_ok();
    #[cfg(feature = "qemu")]
    if known_here && crate::vm::qemu::QemuManager::process_running(vm_id) {
        return Located::Local;
    }
    #[cfg(feature = "cluster")]
    {
        let (found, known_elsewhere) = locate_remote(state, vm_id).await;
        if let Some(r) = found {
            return r;
        }
        // running nowhere: an HA guest the cluster wants running is being
        // restarted after its node failed
        if let Some(r) = state.ha_manager.get_resource(vm_id).await {
            if r.state == crate::ha::HaState::Started {
                return Located::Recovering;
            }
        }
        if !known_here && known_elsewhere {
            return Located::Stopped;
        }
    }
    if known_here {
        Located::Local
    } else {
        Located::Unknown
    }
}

/// The member running `vm_id` (if any) and whether any member knows it.
#[cfg(feature = "cluster")]
async fn locate_remote(state: &Arc<AppState>, vm_id: &str) -> (Option<Located>, bool) {
    use crate::cluster::node::NodeStatus;
    let Ok(local) = state.cluster_manager.get_local_node_name().await else {
        return (None, false);
    };
    let port = state.config.server.port;
    let peers: Vec<_> = state
        .cluster_manager
        .list_nodes()
        .await
        .into_iter()
        .filter(|n| n.name != local && !n.is_local && n.status == NodeStatus::Online)
        .collect();
    if peers.is_empty() {
        return (None, false);
    }
    // The HA placement names the node directly.
    if let Some(r) = state.ha_manager.get_resource(vm_id).await {
        if let Some(cur) = r.current_node.as_deref() {
            if let Some(n) = peers.iter().find(|n| n.name == cur) {
                if let Some(rep) = peer_runs(&local, &n.api_url(port), vm_id).await {
                    if rep.running {
                        return (
                            Some(Located::Remote {
                                node: n.name.clone(),
                                base: n.api_url(port),
                            }),
                            true,
                        );
                    }
                }
            }
        }
    }
    // Otherwise ask every online member.
    let asks = peers.iter().map(|n| {
        let base = n.api_url(port);
        let local = local.clone();
        async move {
            let rep = peer_runs(&local, &base, vm_id).await;
            (n.name.clone(), base, rep)
        }
    });
    let replies = futures::future::join_all(asks).await;
    let known = replies
        .iter()
        .any(|(_, _, r)| r.as_ref().map(|r| r.known).unwrap_or(false));
    let found = replies
        .into_iter()
        .find(|(_, _, r)| r.as_ref().map(|r| r.running).unwrap_or(false))
        .map(|(node, base, _)| Located::Remote { node, base });
    (found, known)
}

#[derive(Debug, Serialize, Deserialize)]
struct LocateRequest {
    vm: String,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct LocateReply {
    known: bool,
    running: bool,
}

#[cfg(feature = "cluster")]
async fn peer_post<T: Serialize, R: serde::de::DeserializeOwned>(
    local: &str,
    base: &str,
    path: &str,
    body: &T,
) -> Result<R, String> {
    let token = crate::middleware::auth::generate_cluster_ha_token(local)?;
    let r = http()
        .post(format!("{base}{path}"))
        .bearer_auth(token)
        .timeout(Duration::from_secs(5))
        .json(body)
        .send()
        .await
        .map_err(|e| e.to_string())?;
    let st = r.status();
    let text = r.text().await.unwrap_or_default();
    if !st.is_success() {
        return Err(format!("{st}: {text}"));
    }
    serde_json::from_str(&text).map_err(|e| e.to_string())
}

#[cfg(feature = "cluster")]
async fn peer_runs(local: &str, base: &str, vm_id: &str) -> Option<LocateReply> {
    peer_post::<_, LocateReply>(
        local,
        base,
        "/api/ha/peer/console/locate",
        &LocateRequest {
            vm: vm_id.to_string(),
        },
    )
    .await
    .ok()
}

// ------------------------------------------------------------ forwarding

/// A ticket the owning node issued for a client of this node: the offer
/// that redeems it is forwarded there.
#[derive(Debug, Clone)]
pub struct Forward {
    pub node: String,
    pub base: String,
    /// Bound like a local ticket: same user, same signalling connection
    /// (empty for tickets issued through a grant).
    pub user_id: String,
    pub conn_id: String,
    pub expires_at: i64,
}

fn forwards() -> &'static Mutex<HashMap<String, Forward>> {
    static F: OnceLock<Mutex<HashMap<String, Forward>>> = OnceLock::new();
    F.get_or_init(Default::default)
}

pub fn remember_forward(ticket: &str, f: Forward) {
    if let Ok(mut m) = forwards().lock() {
        let now = chrono::Utc::now().timestamp();
        m.retain(|_, v| v.expires_at >= now);
        m.insert(ticket.to_string(), f);
    }
}

/// The forward for `ticket` when it belongs to `user_id` on `conn_id`; it
/// is removed (single use). A wrong user/connection leaves it in place.
pub fn take_forward(ticket: &str, user_id: &str, conn_id: &str) -> Option<Result<Forward, String>> {
    let mut m = forwards().lock().ok()?;
    let f = m.get(ticket)?;
    if f.user_id != user_id || f.conn_id != conn_id {
        return Some(Err(
            "console ticket was issued for another user or signalling connection".into(),
        ));
    }
    let f = m.remove(ticket)?;
    if f.expires_at < chrono::Utc::now().timestamp() {
        return Some(Err("console ticket expired".into()));
    }
    Some(Ok(f))
}

/// POST `body` to `path` on the owning node as a forwarded console request.
pub async fn forward(
    base: &str,
    path: &str,
    body: &serde_json::Value,
) -> Result<serde_json::Value, (u16, String)> {
    let r = http()
        .post(format!("{base}{path}"))
        .header(HOP_HEADER, "1")
        .json(body)
        .send()
        .await
        .map_err(|e| (503, format!("the guest's node does not answer: {e}")))?;
    let st = r.status().as_u16();
    let text = r.text().await.unwrap_or_default();
    if !(200..300).contains(&st) {
        let msg = serde_json::from_str::<serde_json::Value>(&text)
            .ok()
            .and_then(|v| {
                v.get("message")
                    .or_else(|| v.get("error"))
                    .and_then(|m| m.as_str())
                    .map(str::to_string)
            })
            .unwrap_or(text);
        return Err((st, msg));
    }
    serde_json::from_str(&text).map_err(|e| (502, format!("bad answer from the guest's node: {e}")))
}

// ------------------------------------------------------------ endpoint config

pub fn routes() -> Router<Arc<AppState>> {
    let r = Router::new().route(
        "/api/cluster/console-endpoint",
        get(get_endpoint).put(put_endpoint),
    );
    #[cfg(feature = "cluster")]
    let r = r
        .route(
            "/api/ha/peer/console/endpoint",
            axum::routing::post(peer_endpoint),
        )
        .route(
            "/api/ha/peer/console/locate",
            axum::routing::post(peer_locate),
        )
        .route(
            "/api/ha/peer/console/revoke",
            axum::routing::post(peer_revoke),
        );
    r
}

/// What `GET /api/cluster/console-endpoint` shows.
#[derive(Debug, Serialize)]
pub struct EndpointView {
    #[serde(flatten)]
    pub settings: ClusterConsoleSettings,
    /// This node holds the floating address now.
    pub held_here: bool,
    /// The member that reported holding it (this node included).
    pub holder: Option<String>,
    /// Interface the address sits on here, when held here.
    pub interface: Option<String>,
    /// Why this node does not take the address, when that is not simply
    /// "another node holds it".
    pub note: Option<String>,
    /// Members the last PUT reached (`node: ok | error`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pushed: Option<HashMap<String, String>>,
    /// SHA-256 of the certificate this node serves (the same on every
    /// member after `share_certificate`) and the names it is valid for.
    pub certificate_sha256: String,
    pub certificate_names: Vec<String>,
}

/// `PUT /api/cluster/console-endpoint`.
#[derive(Debug, Deserialize)]
pub struct PutEndpoint {
    #[serde(flatten)]
    pub settings: ClusterConsoleSettings,
    /// Issue one certificate (this node's local CA) for the floating
    /// address, its DNS name and every member's name and address, and
    /// install it on every member: clients then trust whichever node holds
    /// the address (a browser's exception or a pinned fingerprint stays
    /// valid across a failover).
    #[serde(default)]
    pub share_certificate: bool,
}

/// What a member receives with the endpoint settings.
#[derive(Debug, Serialize, Deserialize)]
struct PeerEndpoint {
    #[serde(flatten)]
    settings: ClusterConsoleSettings,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    certificate: Option<SharedCert>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct SharedCert {
    chain: String,
    key: String,
}

async fn view(state: &Arc<AppState>) -> EndpointView {
    let s = crate::console::hxc_settings::get().cluster;
    let held = crate::cluster::usage::held_console_vip();
    let st = vip_state().lock().map(|g| g.clone()).unwrap_or_default();
    let mut holder = None;
    if !held.is_empty() {
        holder = state.cluster_manager.get_local_node_name().await.ok();
    } else {
        for n in state.cluster_manager.list_nodes().await {
            if !n.console_vip.is_empty() {
                holder = Some(n.name);
                break;
            }
        }
    }
    let cert = state.tls_manager.current_info();
    EndpointView {
        settings: s,
        held_here: !held.is_empty(),
        holder,
        interface: st.interface,
        note: st.note,
        pushed: None,
        certificate_sha256: cert.fingerprint_sha256,
        certificate_names: cert.san,
    }
}

async fn get_endpoint(State(state): State<Arc<AppState>>) -> Json<EndpointView> {
    Json(view(&state).await)
}

fn save(new: ClusterConsoleSettings) -> Result<(), String> {
    let mut s = crate::console::hxc_settings::get();
    s.cluster = new;
    crate::console::hxc_settings::set(s).map(|_| ())
}

/// One certificate for the cluster endpoint, from this node's local CA.
async fn issue_cluster_cert(
    state: &Arc<AppState>,
    s: &ClusterConsoleSettings,
) -> Result<SharedCert, ApiError> {
    let vip = s
        .vip_parsed()
        .map_err(ApiError::ValidationError)?
        .ok_or_else(|| {
            ApiError::ValidationError("share_certificate needs the floating address (vip)".into())
        })?
        .0;
    let mut names = crate::tls::default_names();
    names.push(vip.to_string());
    if !s.name.is_empty() {
        names.push(s.name.clone());
    }
    for n in state.cluster_manager.list_nodes().await {
        names.push(n.name.clone());
        if !n.ip.is_empty() {
            names.push(n.ip.trim_matches(|c| c == '[' || c == ']').to_string());
        }
    }
    names.sort();
    names.dedup();
    let (ca, ca_key) = crate::tls::ensure_local_ca(&state.tls_manager.ca_dir())
        .map_err(|e| ApiError::Internal(format!("local CA: {e}")))?;
    let cn = if s.name.is_empty() {
        vip.to_string()
    } else {
        s.name.clone()
    };
    let (chain, key) = crate::tls::issue_from_local_ca(&ca, &ca_key, &cn, &names, 825)
        .map_err(|e| ApiError::Internal(e.to_string()))?;
    Ok(SharedCert { chain, key })
}

async fn put_endpoint(
    State(state): State<Arc<AppState>>,
    user: Option<Extension<crate::middleware::auth::AuthUser>>,
    Json(req): Json<PutEndpoint>,
) -> Result<Json<EndpointView>, ApiError> {
    let new = req.settings;
    new.validate().map_err(ApiError::ValidationError)?;
    let cert = if req.share_certificate {
        let c = issue_cluster_cert(&state, &new).await?;
        state
            .tls_manager
            .install(&c.chain, &c.key, "cluster-console")
            .map_err(|e| ApiError::Internal(e.to_string()))?;
        Some(c)
    } else {
        None
    };
    save(new.clone()).map_err(ApiError::ValidationError)?;
    #[allow(unused_mut)]
    let mut pushed: HashMap<String, String> = HashMap::new();
    #[cfg(feature = "cluster")]
    {
        use crate::cluster::node::NodeStatus;
        if let Ok(local) = state.cluster_manager.get_local_node_name().await {
            let port = state.config.server.port;
            for n in state.cluster_manager.list_nodes().await {
                if n.name == local || n.is_local {
                    continue;
                }
                let r = if n.status == NodeStatus::Online {
                    peer_post::<_, serde_json::Value>(
                        &local,
                        &n.api_url(port),
                        "/api/ha/peer/console/endpoint",
                        &PeerEndpoint {
                            settings: new.clone(),
                            certificate: cert.clone(),
                        },
                    )
                    .await
                    .map(|_| "ok".to_string())
                    .unwrap_or_else(|e| format!("error: {e}"))
                } else {
                    "offline: set it there when it is back".to_string()
                };
                pushed.insert(n.name, r);
            }
        }
    }
    state
        .audit_logger
        .log(crate::audit::AuditEvent {
            timestamp: chrono::Utc::now(),
            event_type: crate::audit::AuditEventType::ConfigChanged,
            severity: crate::audit::AuditSeverity::Info,
            user: user.map(|Extension(u)| u.username),
            source_ip: None,
            resource: Some("console".into()),
            action: "cluster console endpoint changed".into(),
            result: crate::audit::AuditResult::Success,
            details: Some(format!(
                "vip={:?} name={:?} shared_certificate={}",
                new.vip,
                new.name,
                cert.is_some()
            )),
            session_id: None,
        })
        .await;
    let mut v = view(&state).await;
    v.pushed = Some(pushed);
    Ok(Json(v))
}

#[cfg(feature = "cluster")]
fn require_peer(
    user: &Option<Extension<crate::middleware::auth::AuthUser>>,
) -> Result<(), ApiError> {
    match user {
        Some(Extension(u)) if u.role == crate::middleware::auth::CLUSTER_HA_ROLE => Ok(()),
        _ => Err(ApiError::Forbidden(
            "the console peer API is only for other cluster nodes".into(),
        )),
    }
}

#[cfg(feature = "cluster")]
async fn peer_endpoint(
    State(state): State<Arc<AppState>>,
    user: Option<Extension<crate::middleware::auth::AuthUser>>,
    Json(req): Json<PeerEndpoint>,
) -> Result<Json<serde_json::Value>, ApiError> {
    require_peer(&user)?;
    req.settings.validate().map_err(ApiError::ValidationError)?;
    if let Some(c) = &req.certificate {
        state
            .tls_manager
            .install(&c.chain, &c.key, "cluster-console")
            .map_err(|e| ApiError::ValidationError(format!("certificate: {e}")))?;
    }
    save(req.settings).map_err(ApiError::ValidationError)?;
    Ok(Json(serde_json::json!({"ok": true})))
}

#[cfg(feature = "cluster")]
async fn peer_locate(
    State(state): State<Arc<AppState>>,
    user: Option<Extension<crate::middleware::auth::AuthUser>>,
    Json(req): Json<LocateRequest>,
) -> Result<Json<LocateReply>, ApiError> {
    require_peer(&user)?;
    let known = state.vm_manager.get_vm(&req.vm).await.is_ok();
    #[cfg(feature = "qemu")]
    let running = known && crate::vm::qemu::QemuManager::process_running(&req.vm);
    #[cfg(not(feature = "qemu"))]
    let running = false;
    Ok(Json(LocateReply { known, running }))
}

#[derive(Debug, Serialize, Deserialize)]
pub struct RevokeRequest {
    pub gid: String,
    pub until: i64,
}

#[cfg(feature = "cluster")]
async fn peer_revoke(
    user: Option<Extension<crate::middleware::auth::AuthUser>>,
    Json(req): Json<RevokeRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    require_peer(&user)?;
    #[cfg(feature = "qemu")]
    super::hx_console::broker_revoke(&req.gid, req.until);
    #[cfg(not(feature = "qemu"))]
    let _ = req;
    Ok(Json(serde_json::json!({"ok": true})))
}

/// Tell every online member that resume grant `gid` is revoked.
pub async fn broadcast_revoke(state: &Arc<AppState>, gid: &str, until: i64) {
    #[cfg(feature = "cluster")]
    {
        use crate::cluster::node::NodeStatus;
        let Ok(local) = state.cluster_manager.get_local_node_name().await else {
            return;
        };
        let port = state.config.server.port;
        let req = RevokeRequest {
            gid: gid.to_string(),
            until,
        };
        for n in state.cluster_manager.list_nodes().await {
            if n.name == local || n.is_local || n.status != NodeStatus::Online {
                continue;
            }
            if let Err(e) = peer_post::<_, serde_json::Value>(
                &local,
                &n.api_url(port),
                "/api/ha/peer/console/revoke",
                &req,
            )
            .await
            {
                tracing::warn!("console: revoking grant on {}: {e}", n.name);
            }
        }
    }
    #[cfg(not(feature = "cluster"))]
    let _ = (state, gid, until);
}

// ------------------------------------------------------------ floating address

#[derive(Debug, Clone, Default)]
struct VipState {
    /// `addr/prefix` and interface we added, while held.
    held: Option<(String, String)>,
    interface: Option<String>,
    note: Option<String>,
}

fn vip_state() -> &'static Mutex<VipState> {
    static S: OnceLock<Mutex<VipState>> = OnceLock::new();
    S.get_or_init(Default::default)
}

/// One node's view for the holder decision.
#[derive(Debug, Clone, PartialEq)]
pub struct Member {
    pub name: String,
    pub online: bool,
    /// Reported holding the floating address.
    pub holds: bool,
}

/// Should this node (`local`, holding it now or not) hold the floating
/// address? `members` are the OTHER registered nodes.
///
/// * Only a node that sees a majority (more than half of all registered
///   nodes, itself included) holds it; a single node always does.
/// * Sticky: a holder keeps it; another online holder with a lower name
///   wins a tie (both claimed it during a partition that just healed).
/// * Nobody online holds it: the lowest-named online node takes it.
pub fn should_hold(local: &str, held: bool, members: &[Member]) -> bool {
    let total = members.len() + 1;
    let online = members.iter().filter(|m| m.online).count() + 1;
    if online * 2 <= total {
        return false;
    }
    let other_holders: Vec<&Member> = members.iter().filter(|m| m.online && m.holds).collect();
    if held {
        return !other_holders.iter().any(|m| m.name.as_str() < local);
    }
    if !other_holders.is_empty() {
        return false;
    }
    members
        .iter()
        .filter(|m| m.online)
        .all(|m| local < m.name.as_str())
}

/// Interface and prefix for `ip` from `ip -j addr` output: the interface
/// with an address whose subnet contains it.
pub fn pick_interface(ip_j_addr: &str, ip: std::net::IpAddr) -> Option<(String, u8)> {
    let v: serde_json::Value = serde_json::from_str(ip_j_addr).ok()?;
    for link in v.as_array()? {
        let name = link.get("ifname")?.as_str()?.to_string();
        if name == "lo" {
            continue;
        }
        for a in link
            .get("addr_info")
            .and_then(|a| a.as_array())
            .into_iter()
            .flatten()
        {
            let (Some(local), Some(plen)) = (
                a.get("local").and_then(|l| l.as_str()),
                a.get("prefixlen").and_then(|p| p.as_u64()),
            ) else {
                continue;
            };
            let Ok(net) = local.parse::<std::net::IpAddr>() else {
                continue;
            };
            if net == ip {
                continue;
            }
            if same_subnet(net, ip, plen as u8) {
                return Some((name, plen as u8));
            }
        }
    }
    None
}

fn same_subnet(a: std::net::IpAddr, b: std::net::IpAddr, plen: u8) -> bool {
    use std::net::IpAddr::*;
    match (a, b) {
        (V4(a), V4(b)) => {
            if plen == 0 || plen > 32 {
                return false;
            }
            let m = u32::MAX << (32 - plen as u32);
            u32::from(a) & m == u32::from(b) & m
        }
        (V6(a), V6(b)) => {
            if plen == 0 || plen > 128 {
                return false;
            }
            let m = u128::MAX << (128 - plen as u32);
            u128::from(a) & m == u128::from(b) & m
        }
        _ => false,
    }
}

async fn ip(args: &[&str]) -> Result<String, String> {
    let out = tokio::process::Command::new("ip")
        .args(args)
        .output()
        .await
        .map_err(|e| format!("ip: {e}"))?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
    }
    Ok(String::from_utf8_lossy(&out.stdout).to_string())
}

/// `addr/prefix` and interface for the configured floating address.
async fn resolve(s: &ClusterConsoleSettings) -> Result<Option<(String, String)>, String> {
    let Some((addr, plen)) = s.vip_parsed()? else {
        return Ok(None);
    };
    let fam = if addr.is_ipv4() { "-4" } else { "-6" };
    let j = ip(&["-j", fam, "addr", "show"]).await?;
    let picked = pick_interface(&j, addr);
    let iface = if !s.vip_interface.is_empty() {
        s.vip_interface.clone()
    } else {
        picked
            .as_ref()
            .map(|(i, _)| i.clone())
            .ok_or_else(|| format!("no interface here has an address in the subnet of {addr}"))?
    };
    let plen = plen
        .or_else(|| picked.map(|(_, p)| p))
        .unwrap_or(if addr.is_ipv4() { 32 } else { 128 });
    Ok(Some((format!("{addr}/{plen}"), iface)))
}

async fn has_addr(cidr: &str, iface: &str) -> bool {
    let addr = cidr.split('/').next().unwrap_or(cidr);
    ip(&["-o", "addr", "show", "dev", iface])
        .await
        .map(|o| {
            o.split_whitespace()
                .any(|w| w.split('/').next() == Some(addr))
        })
        .unwrap_or(false)
}

async fn acquire(cidr: &str, iface: &str, announce: u32) -> Result<(), String> {
    if !has_addr(cidr, iface).await {
        // nodad: the address is ours by cluster decision, not by DAD
        let v6 = cidr.contains(':');
        let mut args = vec!["addr", "add", cidr, "dev", iface];
        if v6 {
            args.push("nodad");
        }
        ip(&args).await?;
    }
    let addr: std::net::IpAddr = cidr
        .split('/')
        .next()
        .unwrap_or("")
        .parse()
        .map_err(|_| "bad address".to_string())?;
    if let std::net::IpAddr::V4(v4) = addr {
        let iface = iface.to_string();
        tokio::spawn(async move {
            for i in 0..announce {
                if let Err(e) = garp::announce(&iface, v4) {
                    tracing::warn!("console floating address: gratuitous ARP on {iface}: {e}");
                    break;
                }
                if i + 1 < announce {
                    tokio::time::sleep(Duration::from_millis(500)).await;
                }
            }
        });
    }
    Ok(())
}

async fn release(cidr: &str, iface: &str) {
    if has_addr(cidr, iface).await {
        if let Err(e) = ip(&["addr", "del", cidr, "dev", iface]).await {
            tracing::warn!("console floating address: removing {cidr} from {iface}: {e}");
        }
    }
}

/// Drop the floating address if this node holds it (shutdown).
pub async fn release_on_shutdown() {
    let held = vip_state().lock().ok().and_then(|mut g| g.held.take());
    if let Some((cidr, iface)) = held {
        release(&cidr, &iface).await;
        crate::cluster::usage::set_held_console_vip("");
    }
}

async fn vip_tick(state: &Arc<AppState>) {
    let s = crate::console::hxc_settings::get().cluster;
    let mut st = vip_state().lock().map(|g| g.clone()).unwrap_or_default();
    let want = match resolve(&s).await {
        Ok(w) => w,
        Err(e) => {
            st.note = Some(e);
            None
        }
    };
    // The configuration changed or went away: drop what we hold.
    if let Some((cidr, iface)) = st.held.clone() {
        if want.as_ref() != Some(&(cidr.clone(), iface.clone())) {
            release(&cidr, &iface).await;
            st.held = None;
            tracing::info!("console floating address {cidr} released (configuration changed)");
        }
    }
    let Some((cidr, iface)) = want else {
        crate::cluster::usage::set_held_console_vip("");
        st.interface = None;
        if s.vip.is_empty() {
            st.note = None;
        }
        if let Ok(mut g) = vip_state().lock() {
            *g = st;
        }
        return;
    };
    let local = state
        .cluster_manager
        .get_local_node_name()
        .await
        .unwrap_or_default();
    let members: Vec<Member> = state
        .cluster_manager
        .list_nodes()
        .await
        .into_iter()
        .filter(|n| n.name != local && !n.is_local)
        .map(|n| Member {
            online: n.status == crate::cluster::node::NodeStatus::Online,
            holds: !n.console_vip.is_empty(),
            name: n.name,
        })
        .collect();
    let held = st.held.is_some();
    let hold = should_hold(&local, held, &members);
    st.note = None;
    if hold {
        let first = !held;
        match acquire(&cidr, &iface, if first { s.announce_count } else { 0 }).await {
            Ok(()) => {
                if first {
                    tracing::info!("console floating address {cidr} taken on {iface}");
                }
                st.held = Some((cidr.clone(), iface.clone()));
                st.interface = Some(iface);
                crate::cluster::usage::set_held_console_vip(&cidr);
            }
            Err(e) => {
                st.note = Some(format!("could not add {cidr} to {iface}: {e}"));
                st.held = None;
                crate::cluster::usage::set_held_console_vip("");
            }
        }
    } else {
        if held {
            release(&cidr, &iface).await;
            tracing::info!("console floating address {cidr} released");
        }
        st.held = None;
        st.interface = None;
        crate::cluster::usage::set_held_console_vip("");
        let online = members.iter().filter(|m| m.online).count() + 1;
        if online * 2 <= members.len() + 1 {
            st.note = Some("this node does not see a majority of the cluster".into());
        }
    }
    if let Ok(mut g) = vip_state().lock() {
        *g = st;
    }
}

/// Keep the floating address on exactly one node (see [`should_hold`]).
pub fn spawn_vip(state: Arc<AppState>) {
    static STARTED: OnceLock<()> = OnceLock::new();
    if STARTED.set(()).is_err() {
        return;
    }
    tokio::spawn(async move {
        loop {
            vip_tick(&state).await;
            let secs = crate::console::hxc_settings::get()
                .cluster
                .vip_check_secs
                .max(1);
            tokio::time::sleep(Duration::from_secs(secs as u64)).await;
        }
    });
}

/// Gratuitous ARP: tell the segment that `ip` now lives at this host's MAC.
mod garp {
    use nix::libc;
    use std::net::Ipv4Addr;

    fn mac_of(iface: &str) -> Result<[u8; 6], String> {
        let s = std::fs::read_to_string(format!("/sys/class/net/{iface}/address"))
            .map_err(|e| format!("{iface}: {e}"))?;
        let mut mac = [0u8; 6];
        let parts: Vec<&str> = s.trim().split(':').collect();
        if parts.len() != 6 {
            return Err(format!("{iface}: no Ethernet address"));
        }
        for (i, p) in parts.iter().enumerate() {
            mac[i] = u8::from_str_radix(p, 16).map_err(|e| e.to_string())?;
        }
        Ok(mac)
    }

    /// The Ethernet frame of a gratuitous ARP request for `ip` from `mac`.
    pub fn frame(mac: [u8; 6], ip: Ipv4Addr) -> [u8; 42] {
        let mut f = [0u8; 42];
        f[0..6].copy_from_slice(&[0xff; 6]);
        f[6..12].copy_from_slice(&mac);
        f[12..14].copy_from_slice(&0x0806u16.to_be_bytes());
        f[14..16].copy_from_slice(&1u16.to_be_bytes()); // Ethernet
        f[16..18].copy_from_slice(&0x0800u16.to_be_bytes()); // IPv4
        f[18] = 6;
        f[19] = 4;
        f[20..22].copy_from_slice(&1u16.to_be_bytes()); // request
        f[22..28].copy_from_slice(&mac);
        f[28..32].copy_from_slice(&ip.octets());
        // target hardware address zero, target protocol address = ip
        f[38..42].copy_from_slice(&ip.octets());
        f
    }

    pub fn announce(iface: &str, ip: Ipv4Addr) -> Result<(), String> {
        let mac = mac_of(iface)?;
        let ifindex = nix::net::if_::if_nametoindex(iface).map_err(|e| format!("{iface}: {e}"))?;
        let f = frame(mac, ip);
        // SAFETY: plain socket syscalls on a descriptor owned here; the
        // address struct is zeroed and filled for AF_PACKET.
        unsafe {
            let fd = libc::socket(
                libc::AF_PACKET,
                libc::SOCK_RAW,
                (libc::ETH_P_ARP as u16).to_be() as i32,
            );
            if fd < 0 {
                return Err(std::io::Error::last_os_error().to_string());
            }
            let mut sa: libc::sockaddr_ll = std::mem::zeroed();
            sa.sll_family = libc::AF_PACKET as u16;
            sa.sll_protocol = (libc::ETH_P_ARP as u16).to_be();
            sa.sll_ifindex = ifindex as i32;
            sa.sll_halen = 6;
            sa.sll_addr[..6].copy_from_slice(&[0xff; 6]);
            let n = libc::sendto(
                fd,
                f.as_ptr() as *const libc::c_void,
                f.len(),
                0,
                &sa as *const libc::sockaddr_ll as *const libc::sockaddr,
                std::mem::size_of::<libc::sockaddr_ll>() as u32,
            );
            let err = std::io::Error::last_os_error();
            libc::close(fd);
            if n < 0 {
                return Err(err.to_string());
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn m(name: &str, online: bool, holds: bool) -> Member {
        Member {
            name: name.into(),
            online,
            holds,
        }
    }

    #[test]
    fn one_holder_in_the_majority() {
        // standalone node: always
        assert!(should_hold("n1", false, &[]));
        // nobody holds it: the lowest-named online node takes it
        let all = [m("n2", true, false), m("n3", true, false)];
        assert!(should_hold("n1", false, &all));
        assert!(!should_hold(
            "n2",
            false,
            &[m("n1", true, false), m("n3", true, false)]
        ));
        // the lowest node is offline: the next one takes it
        assert!(should_hold(
            "n2",
            false,
            &[m("n1", false, false), m("n3", true, false)]
        ));
        // no majority: never, and a holder drops it
        assert!(!should_hold(
            "n1",
            false,
            &[m("n2", false, false), m("n3", false, false)]
        ));
        assert!(!should_hold(
            "n1",
            true,
            &[m("n2", false, false), m("n3", false, false)]
        ));
        // two-node cluster with one node down: no majority
        assert!(!should_hold("n1", true, &[m("n2", false, false)]));
    }

    #[test]
    fn the_holder_keeps_it_when_a_lower_node_returns() {
        // n2 took over while n1 was down; n1 comes back: n2 keeps it
        assert!(should_hold(
            "n2",
            true,
            &[m("n1", true, false), m("n3", true, false)]
        ));
        assert!(!should_hold(
            "n1",
            false,
            &[m("n2", true, true), m("n3", true, false)]
        ));
        // after a healed partition both claim it: the lower name wins
        assert!(should_hold(
            "n1",
            true,
            &[m("n2", true, true), m("n3", true, false)]
        ));
        assert!(!should_hold(
            "n2",
            true,
            &[m("n1", true, true), m("n3", true, false)]
        ));
        // an offline node's stale claim does not count
        assert!(should_hold(
            "n2",
            false,
            &[m("n1", false, true), m("n3", true, false)]
        ));
    }

    #[test]
    fn interface_by_subnet() {
        let j = r#"[{"ifname":"lo","addr_info":[{"local":"127.0.0.1","prefixlen":8}]},
            {"ifname":"eth0","addr_info":[{"local":"10.9.0.5","prefixlen":24}]},
            {"ifname":"eth1","addr_info":[{"local":"192.0.2.7","prefixlen":24}]}]"#;
        assert_eq!(
            pick_interface(j, "192.0.2.50".parse().unwrap()),
            Some(("eth1".into(), 24))
        );
        assert_eq!(pick_interface(j, "198.51.100.1".parse().unwrap()), None);
        let j6 = r#"[{"ifname":"br0","addr_info":[{"local":"2001:db8::5","prefixlen":64}]}]"#;
        assert_eq!(
            pick_interface(j6, "2001:db8::50".parse().unwrap()),
            Some(("br0".into(), 64))
        );
    }

    #[test]
    fn gratuitous_arp_frame_layout() {
        let f = garp::frame([2, 0, 0, 0, 0, 9], "192.0.2.50".parse().unwrap());
        assert_eq!(&f[0..6], &[0xff; 6]);
        assert_eq!(&f[6..12], &[2, 0, 0, 0, 0, 9]);
        assert_eq!(&f[12..14], &[0x08, 0x06]);
        assert_eq!(&f[20..22], &[0, 1]);
        assert_eq!(&f[28..32], &[192, 0, 2, 50]);
        assert_eq!(&f[38..42], &[192, 0, 2, 50]);
        assert_eq!(&f[32..38], &[0; 6]);
    }

    #[test]
    fn forwards_are_single_use_and_bound() {
        let exp = chrono::Utc::now().timestamp() + 60;
        let f = |u: &str, c: &str| Forward {
            node: "n2".into(),
            base: "https://n2".into(),
            user_id: u.into(),
            conn_id: c.into(),
            expires_at: exp,
        };
        remember_forward("t-fwd-1", f("u1", "c1"));
        assert!(take_forward("t-fwd-1", "u2", "c1").unwrap().is_err());
        assert!(take_forward("t-fwd-1", "u1", "c2").unwrap().is_err());
        assert_eq!(
            take_forward("t-fwd-1", "u1", "c1").unwrap().unwrap().node,
            "n2"
        );
        assert!(take_forward("t-fwd-1", "u1", "c1").is_none());
    }
}
