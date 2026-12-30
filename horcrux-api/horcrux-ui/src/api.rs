//! API client for communicating with Horcrux backend

#![allow(dead_code)]

use horcrux_common::VmConfig;
use serde::{de::DeserializeOwned, Deserialize, Serialize};

const AUTH_TOKEN_KEY: &str = "horcrux_auth_token";

/// Relative API base - see `resolve_api_url`'s doc comment for why this must
/// never be an absolute `http://host:port` URL again.
const API_BASE: &str = "/api";

/// Resolve an API path (e.g. "/vms") to the URL actually used for the request.
/// Always same-origin/relative by default, so this works regardless of what
/// host:port the page itself was loaded from: production (horcrux-api serves
/// horcrux-ui/dist itself on one port - see main.rs's ServeDir fallback), a
/// local `trunk serve` dev server (proxied to the backend via Trunk.toml), or
/// a remote/tunneled QA run that only forwards the frontend's port.
///
/// This used to be a hardcoded `http://localhost:8006` absolute URL, which
/// broke as soon as the browser's own "localhost" wasn't literally the
/// backend host - e.g. an SSM port-forward tunnel forwarding only the
/// frontend's port, or any real split-host deployment. The backend also has
/// no CorsLayer, so that cross-origin call failed before it even reached the
/// network tab as a real HTTP response - it surfaced as a bare
/// "TypeError: Failed to fetch" (2026-10-12 QA finding on the /vms page).
fn resolve_api_url(path: &str) -> String {
    if path.starts_with("http") || path.starts_with("/api") {
        path.to_string()
    } else {
        format!("/api{}", path)
    }
}

/// Store the JWT auth token in browser localStorage after a successful login.
pub fn set_auth_token(token: &str) {
    if let Some(storage) = web_sys::window().and_then(|w| w.local_storage().ok().flatten()) {
        let _ = storage.set_item(AUTH_TOKEN_KEY, token);
    }
}

/// Read the stored JWT auth token, if any.
pub fn get_auth_token() -> Option<String> {
    web_sys::window()
        .and_then(|w| w.local_storage().ok().flatten())
        .and_then(|storage| storage.get_item(AUTH_TOKEN_KEY).ok().flatten())
}

/// Clear the stored JWT auth token (on logout).
pub fn clear_auth_token() {
    if let Some(storage) = web_sys::window().and_then(|w| w.local_storage().ok().flatten()) {
        let _ = storage.remove_item(AUTH_TOKEN_KEY);
    }
}

/// Apply the stored Authorization header to a request builder, if a token is present.
fn with_auth(request: reqwasm::http::Request) -> reqwasm::http::Request {
    if let Some(token) = get_auth_token() {
        request.header("Authorization", &format!("Bearer {}", token))
    } else {
        request
    }
}

/// Request builders that carry the stored auth token, for pages that build
/// raw `reqwasm` requests (the NAS pages used unauthenticated
/// `Request::get(...)` and every call came back 401).
pub mod authed {
    use reqwasm::http::Request;

    pub fn get(url: &str) -> Request {
        super::with_auth(Request::get(url))
    }
    pub fn post(url: &str) -> Request {
        super::with_auth(Request::post(url))
    }
    pub fn put(url: &str) -> Request {
        super::with_auth(Request::put(url))
    }
    pub fn delete(url: &str) -> Request {
        super::with_auth(Request::delete(url))
    }
    pub fn patch(url: &str) -> Request {
        super::with_auth(Request::patch(url))
    }
}

/// Build an ApiError from a non-2xx response, keeping the server's error
/// message (e.g. a 422 validation reason) so forms can show the user why.
async fn http_error(response: reqwasm::http::Response) -> ApiError {
    let status = response.status();
    let body = response.text().await.unwrap_or_default();
    ApiError {
        message: error_text(status, &body),
    }
}

/// User-facing text for a failed request: the API's `message`, plus its
/// `details` (the real cause; a 500 used to show only "An internal server
/// error occurred").
pub fn error_text(status: u16, body: &str) -> String {
    let v = serde_json::from_str::<serde_json::Value>(body).ok();
    let field = |k: &str| {
        v.as_ref()
            .and_then(|v| v.get(k))
            .and_then(|m| m.as_str())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
    };
    let detail = match (
        field("message").or_else(|| field("error")),
        field("details"),
    ) {
        (Some(m), Some(d)) if m != d => format!("{}: {}", m, d),
        (Some(m), _) => m,
        (None, Some(d)) => d,
        (None, None) if v.is_none() => body.trim().chars().take(300).collect(),
        (None, None) => String::new(),
    };
    // 424 NOT_AVAILABLE: this node lacks something (Docker, a log source, ...).
    // Keep the reason code in the text so pages can show an empty state
    // (`ApiError::unavailable`); `message` is what is missing, `details` what to do.
    if status == 424 {
        if let (Some(reason), Some(msg)) = (field("reason"), field("message")) {
            // "<what is missing>\n<what to do>\n(424 <reason>)": readable as it is,
            // and `parse_unavailable` gets the parts back.
            return format!(
                "{}\n{}\n(424 {})",
                msg,
                field("details").unwrap_or_default(),
                reason
            );
        }
    }
    // What the user reads: the server's reason first, the status code only as a
    // short "(404)" suffix (Proxmox style), never "HTTP 404:" or a raw JSON/HTML body.
    let detail = if looks_raw(&detail) {
        String::new()
    } else {
        detail
    };
    if detail.is_empty() {
        format!("{} ({})", status_phrase(status), status)
    } else {
        format!("{} ({})", detail, status)
    }
}

/// A response body that is markup or JSON (a proxy error page, an object
/// without `message`): never shown to the user as the error text.
fn looks_raw(s: &str) -> bool {
    let t = s.trim_start();
    t.starts_with('<') || t.starts_with('{') || t.starts_with('[')
}

/// Plain words for a status code when the server gave no reason.
pub fn status_phrase(status: u16) -> &'static str {
    match status {
        400 => "The request was not accepted",
        401 => "Your session has ended; log in again",
        403 => "You don't have permission to do this",
        404 => "Not found (it may have been removed)",
        405 | 501 => "This node does not support that action",
        408 | 504 => "The server took too long to answer; try again",
        409 => "That conflicts with the current state; reload and try again",
        413 => "That upload is too large",
        422 => "The request was refused",
        429 => "Too many requests; wait a moment and try again",
        502 | 503 => "The server is not reachable right now; try again",
        s if s >= 500 => "The server hit an internal error",
        _ => "The request failed",
    }
}

/// The status code `error_text` put at the end of a message ("... (403)").
pub fn status_of(message: &str) -> Option<u16> {
    let inner = message.trim_end().strip_suffix(')')?;
    let (_, code) = inner.rsplit_once('(')?;
    // "(404)", or "(424 docker-missing)" for a node that lacks something
    let n: u16 = code.split(' ').next()?.parse().ok()?;
    (100..600).contains(&n).then_some(n)
}

/// A 424 `NOT_AVAILABLE` answer: the node lacks something the page needs.
#[derive(Clone, Debug, PartialEq)]
pub struct Unavailable {
    pub reason: String,
    pub what: String,
    pub todo: String,
}

/// Parse the text `error_text` builds for a 424 answer.
pub fn parse_unavailable(text: &str) -> Option<Unavailable> {
    let (rest, tail) = text.trim_end().rsplit_once("\n(424 ")?;
    let reason = tail.strip_suffix(')')?;
    if reason.is_empty() || reason.contains(char::is_whitespace) {
        return None;
    }
    let (what, todo) = rest.split_once('\n').unwrap_or((rest, ""));
    Some(Unavailable {
        reason: reason.to_string(),
        what: what.trim().to_string(),
        todo: todo.trim().to_string(),
    })
}

/// Generic JSON fetch helper
pub async fn fetch_json<T: DeserializeOwned>(path: &str) -> Result<T, ApiError> {
    let url = resolve_api_url(path);

    let response = with_auth(reqwasm::http::Request::get(&url))
        .send()
        .await
        .map_err(|e| ApiError {
            message: e.to_string(),
        })?;

    if response.ok() {
        let text = response.text().await.map_err(|e| ApiError {
            message: e.to_string(),
        })?;
        decode_body(&text)
    } else {
        Err(http_error(response).await)
    }
}

/// True when `msg` is a browser transport failure (the request never produced
/// an HTTP response: connection cut, network change, proxy timeout), as opposed
/// to an error the server answered with. `fetch` reports these as
/// "TypeError: Failed to fetch" (Chrome/Edge), "NetworkError when attempting to
/// fetch resource." (Firefox) or "Load failed" (Safari).
pub fn is_transport_error(msg: &str) -> bool {
    let m = msg.to_ascii_lowercase();
    m.contains("failed to fetch") || m.contains("networkerror") || m.contains("load failed")
}

/// POST request helper
pub async fn post_json<T: DeserializeOwned, B: Serialize>(
    path: &str,
    body: &B,
) -> Result<T, ApiError> {
    let url = resolve_api_url(path);

    let response = with_auth(reqwasm::http::Request::post(&url))
        .header("Content-Type", "application/json")
        .body(serde_json::to_string(body).unwrap())
        .send()
        .await
        .map_err(|e| ApiError {
            message: e.to_string(),
        })?;

    if response.ok() {
        let text = response.text().await.map_err(|e| ApiError {
            message: e.to_string(),
        })?;
        decode_body(&text)
    } else {
        Err(http_error(response).await)
    }
}

/// PUT request helper
pub async fn put_json<T: DeserializeOwned, B: Serialize>(
    path: &str,
    body: &B,
) -> Result<T, ApiError> {
    let url = resolve_api_url(path);

    let response = with_auth(reqwasm::http::Request::put(&url))
        .header("Content-Type", "application/json")
        .body(serde_json::to_string(body).unwrap())
        .send()
        .await
        .map_err(|e| ApiError {
            message: e.to_string(),
        })?;

    if response.ok() {
        let text = response.text().await.map_err(|e| ApiError {
            message: e.to_string(),
        })?;
        decode_body(&text)
    } else {
        Err(http_error(response).await)
    }
}

/// Decode a successful response body. Endpoints that answer with a bare
/// status code (201/204, empty body) decode as JSON `null`, so callers
/// typed `Result<(), _>` succeed instead of reporting "EOF while parsing"
/// for an action that actually worked (run backup job, restore, ...).
pub fn decode_body<T: DeserializeOwned>(text: &str) -> Result<T, ApiError> {
    let text = if text.trim().is_empty() { "null" } else { text };
    serde_json::from_str(text).map_err(|e| ApiError {
        message: e.to_string(),
    })
}

/// DELETE request helper
pub async fn delete_json(path: &str) -> Result<(), ApiError> {
    let url = resolve_api_url(path);

    let response = with_auth(reqwasm::http::Request::delete(&url))
        .send()
        .await
        .map_err(|e| ApiError {
            message: e.to_string(),
        })?;

    if response.ok() {
        Ok(())
    } else {
        Err(http_error(response).await)
    }
}

/// POST without body helper
pub async fn post_empty(path: &str) -> Result<(), ApiError> {
    let url = resolve_api_url(path);

    let response = with_auth(reqwasm::http::Request::post(&url))
        .send()
        .await
        .map_err(|e| ApiError {
            message: e.to_string(),
        })?;

    if response.ok() {
        Ok(())
    } else {
        Err(http_error(response).await)
    }
}

/// POST with a JSON body for endpoints that reply with a bare status code
/// (no JSON body) — `post_json` would wrongly report these as failures
/// because it always tries to parse a JSON response.
pub async fn post_json_no_response<B: Serialize>(path: &str, body: &B) -> Result<(), ApiError> {
    let url = resolve_api_url(path);

    let response = with_auth(reqwasm::http::Request::post(&url))
        .header("Content-Type", "application/json")
        .body(serde_json::to_string(body).unwrap())
        .send()
        .await
        .map_err(|e| ApiError {
            message: e.to_string(),
        })?;

    if response.ok() {
        Ok(())
    } else {
        Err(http_error(response).await)
    }
}

/// Generic text fetch helper
pub async fn fetch_text(path: &str) -> Result<String, ApiError> {
    let url = resolve_api_url(path);

    let response = with_auth(reqwasm::http::Request::get(&url))
        .send()
        .await
        .map_err(|e| ApiError {
            message: e.to_string(),
        })?;

    if response.ok() {
        response.text().await.map_err(|e| ApiError {
            message: e.to_string(),
        })
    } else {
        Err(http_error(response).await)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ApiError {
    pub message: String,
}

impl ApiError {
    /// `Some` when the server answered 424 `NOT_AVAILABLE` (see `Unavailable`).
    pub fn unavailable(&self) -> Option<Unavailable> {
        parse_unavailable(&self.message)
    }
}

impl std::fmt::Display for ApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.message)
    }
}

impl std::error::Error for ApiError {}

impl ApiError {
    /// The server refused for lack of a privilege (HTTP 403): the panel or
    /// page should say "no permission", not "could not reach the backend".
    pub fn is_forbidden(&self) -> bool {
        status_of(&self.message) == Some(403)
    }
}

/// Get all VMs
pub async fn get_vms() -> Result<Vec<VmConfig>, ApiError> {
    fetch_json("/vms").await
}

/// Create a new VM
pub async fn create_vm(config: VmConfig) -> Result<VmConfig, ApiError> {
    post_json("/vms", &config).await
}

/// Create a QEMU VM with an OS type (`linux`, `windows11`, `windows_server`,
/// `other`): the server sets machine, firmware, TPM, disk and network models.
pub async fn create_vm_with_os(
    config: VmConfig,
    os: horcrux_common::OsKind,
) -> Result<VmConfig, ApiError> {
    let mut body = serde_json::to_value(&config).map_err(|e| ApiError {
        message: e.to_string(),
    })?;
    body["os_type"] = serde_json::to_value(os).unwrap_or_default();
    post_json("/vms", &body).await
}

/// `GET /api/vms/os-types`: only what the form shows beyond the shared type.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct OsTypes {
    /// Path of the virtio-win driver disc in the ISO library, if any.
    #[serde(default)]
    pub drivers_iso: Option<String>,
}

pub async fn get_os_types() -> Result<OsTypes, ApiError> {
    fetch_json("/vms/os-types").await
}

/// Create an LXD/Incus VM from an instance image (`debian/12`,
/// `images:alpine/3.20`, or a local alias).
pub async fn create_vm_from_image(config: VmConfig, image: &str) -> Result<VmConfig, ApiError> {
    let mut body = serde_json::to_value(&config).map_err(|e| ApiError {
        message: e.to_string(),
    })?;
    body["image"] = serde_json::Value::String(image.to_string());
    post_json("/vms", &body).await
}

/// Replace a stopped VM's disk with a cloud/disk image (URL or a file in
/// the server's images directory / a storage pool).
pub async fn import_vm_disk(vm_id: &str, source: &str) -> Result<VmConfig, ApiError> {
    post_json(
        &format!("/vms/{}/import-disk", vm_id),
        &serde_json::json!({ "source": source }),
    )
    .await
}

/// Start a VM
pub async fn start_vm(vm_id: &str) -> Result<(), ApiError> {
    post_empty(&format!("/vms/{}/start", vm_id)).await
}

/// "Discard and start": the VM has a saved state that no longer matches its
/// disks; set it aside (kept on the host, not deleted) and start normally.
pub async fn start_vm_discard_state(vm_id: &str) -> Result<(), ApiError> {
    post_empty(&format!("/vms/{}/start?discard_state=true", vm_id)).await
}

/// Did Start fail because the saved state is stale (HTTP 409 offering
/// "Discard and start")?
pub fn is_stale_state_conflict(e: &ApiError) -> bool {
    e.message.contains("Discard and start")
}

/// Was a shut down / reboot ended because the user used Force off meanwhile?
/// (Then Force off is the result to show, not an error.)
pub fn is_cancelled_by_force_off(e: &ApiError) -> bool {
    e.message.contains("Force off was requested")
}

/// A VM's real state and what its running power action (shut down, reboot,
/// ...) is doing right now: "waiting for the guest to power off, 25 s left".
#[derive(Clone, Debug, serde::Deserialize)]
pub struct VmPowerView {
    pub state: horcrux_common::VmStatus,
    pub action: Option<horcrux_common::power_ops::PowerStatus>,
}

pub async fn vm_power_status(vm_id: &str) -> Result<VmPowerView, ApiError> {
    fetch_json(&format!("/vms/{}/power", urlencoding::encode(vm_id))).await
}

/// Stop (force off) a VM; answers only once the VM process is really gone.
pub async fn stop_vm(vm_id: &str) -> Result<(), ApiError> {
    post_empty(&format!("/vms/{}/stop", vm_id)).await
}

/// Delete a VM with its unused (detached, kept) disks, and (like Proxmox's purge) take it out of
/// every backup job and remove its replication jobs, so none keeps failing on it.
pub async fn delete_vm(vm_id: &str) -> Result<(), ApiError> {
    delete_json(&format!(
        "/vms/{}?purge=1&destroy_unreferenced_disks=1",
        vm_id
    ))
    .await
}

/// Host metrics shown on the dashboard (flattened view of the API's
/// `monitoring::NodeMetrics`, whose CPU/memory figures are nested).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(from = "NodeMetricsWire")]
pub struct NodeMetrics {
    pub hostname: String,
    pub timestamp: i64,
    pub cpu_usage: f64,
    pub memory_used: u64,
    pub memory_total: u64,
    pub uptime_seconds: u64,
}

#[derive(Deserialize)]
struct NodeMetricsWire {
    hostname: String,
    timestamp: i64,
    cpu: NodeCpuWire,
    memory: NodeMemoryWire,
    uptime_seconds: u64,
}

#[derive(Deserialize)]
struct NodeCpuWire {
    usage_percent: f64,
}

#[derive(Deserialize)]
struct NodeMemoryWire {
    total_bytes: u64,
    used_bytes: u64,
}

impl From<NodeMetricsWire> for NodeMetrics {
    fn from(w: NodeMetricsWire) -> Self {
        Self {
            hostname: w.hostname,
            timestamp: w.timestamp,
            cpu_usage: w.cpu.usage_percent,
            memory_used: w.memory.used_bytes,
            memory_total: w.memory.total_bytes,
            uptime_seconds: w.uptime_seconds,
        }
    }
}

/// Get node metrics. `None` until the collector has taken its first sample.
pub async fn get_node_metrics() -> Result<Option<NodeMetrics>, ApiError> {
    fetch_json("/monitoring/node").await
}

/// One point of a metric history (`GET /api/monitoring/history/:metric`).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct HistoryPoint {
    pub timestamp: i64,
    pub value: f64,
}

/// A metric's history between `from` and `to` (unix seconds), e.g.
/// `vm.<id>.cpu.usage`.
pub async fn get_metric_history(
    metric: &str,
    from: i64,
    to: i64,
) -> Result<Vec<HistoryPoint>, ApiError> {
    fetch_json(&format!(
        "/monitoring/history/{}?from={from}&to={to}",
        urlencoding::encode(metric)
    ))
    .await
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Alert {
    pub id: String,
    pub rule_name: String,
    pub severity: String,
    pub status: String,
    pub message: String,
    pub target: String,
    pub fired_at: i64,
}

/// Get active alerts
pub async fn get_active_alerts() -> Result<Vec<ActiveAlert>, ApiError> {
    fetch_json("/alerts/active").await
}

/// A cluster node exactly as `GET /api/cluster/nodes` returns it
/// (horcrux-api `cluster::node::Node`). `memory_total` is in **bytes**.
///
/// This used to carry a nested `resources` object (cpu_cores/memory_mb/
/// disk_gb) that the API has never sent; with `#[serde(default)]` it
/// silently zeroed out, so every node on /ha/cluster showed
/// "0 CPU cores / 0 MB RAM".
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ClusterNode {
    #[serde(default)]
    pub id: u32,
    pub name: String,
    pub ip: String,
    /// "online" | "offline" | "unknown"
    pub status: String,
    /// Placement/HA weight (0-1000, default 100): higher-weighted nodes are
    /// preferred for placement and HA failover.
    #[serde(default = "default_node_priority")]
    pub priority: u32,
    #[serde(default)]
    pub is_local: bool,
    pub architecture: String,
    pub cpu_cores: u32,
    /// Total RAM in bytes.
    pub memory_total: u64,
    /// Live CPU utilisation in percent, reported by the node's own
    /// heartbeat. `None` = unknown (unreachable / never reported) -- show it
    /// as unknown, never as 0%.
    #[serde(default)]
    pub cpu_usage: Option<f64>,
    /// Live RAM in use, bytes. `None` = unknown, same rules as `cpu_usage`.
    #[serde(default)]
    pub memory_used: Option<u64>,
    /// Unix seconds of the node's last successful usage report.
    #[serde(default)]
    pub last_seen: Option<i64>,
    /// Why the node has its current status, when the heartbeat had more
    /// to say ("not answering", "unverified: ..." when whatever answers at
    /// the address can't prove it is this node, "up, usage unknown: ...").
    #[serde(default)]
    pub status_reason: Option<String>,
    /// Operator-set role/labels/per-guest limits; `None` = unrestricted
    /// compute node.
    #[serde(default)]
    pub caps: Option<NodeCaps>,
    /// CPU family the node reports: "intel" | "amd" | "" (unknown).
    #[serde(default)]
    pub cpu_vendor: String,
    /// x86-64 level 1..4; 0 = unknown.
    #[serde(default)]
    pub cpu_level: u8,
    /// Fastest link up, Mbit/s; 0 = unknown.
    #[serde(default)]
    pub uplink_mbps: u64,
    /// Whole NVMe namespaces; 0 = none/unknown.
    #[serde(default)]
    pub nvme_disks: u32,
}

/// Mirror of `cluster::roles::NodeCaps` (`PUT /api/cluster/nodes/:name/caps`).
/// `role` is "storage" | "compute" | "witness"; memory is in **bytes**.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct NodeCaps {
    #[serde(default)]
    pub role: String,
    #[serde(default)]
    pub labels: Vec<String>,
    #[serde(default)]
    pub max_guest_vcpus: Option<u32>,
    #[serde(default)]
    pub max_guest_memory: Option<u64>,
    /// Corosync vote weight (None = 1, 0 = non-voting, max 10).
    #[serde(default)]
    pub quorum_votes: Option<u32>,
}

fn default_node_priority() -> u32 {
    100
}

impl ClusterNode {
    /// "amd-v3 | 25 GbE | 4 NVMe" for the node list; unknown parts are left
    /// out, "" when the node has reported nothing (older node).
    pub fn hardware_label(&self) -> String {
        let mut parts: Vec<String> = Vec::new();
        match (self.cpu_vendor.as_str(), self.cpu_level) {
            ("", 0) => {}
            (v, 0) => parts.push(v.to_string()),
            ("", l) => parts.push(format!("x86-64-v{l}")),
            (v, l) => parts.push(format!("{v}-v{l}")),
        }
        if self.uplink_mbps > 0 {
            parts.push(crate::pages::ha::cluster_management::nic_speed_label(Some(
                self.uplink_mbps,
            )));
        }
        if self.nvme_disks > 0 {
            parts.push(format!("{} NVMe", self.nvme_disks));
        }
        parts.join(" | ")
    }

    /// Fraction (0.0-1.0) of RAM in use, when both figures are known.
    pub fn memory_used_fraction(&self) -> Option<f64> {
        match self.memory_used {
            Some(used) if self.memory_total > 0 => Some(used as f64 / self.memory_total as f64),
            _ => None,
        }
    }

    /// Combined load score in 0.0-1.0 (mean of CPU and RAM utilisation);
    /// `None` unless both live figures are known.
    pub fn load_score(&self) -> Option<f64> {
        let cpu = self.cpu_usage?.clamp(0.0, 100.0) / 100.0;
        let mem = self.memory_used_fraction()?.clamp(0.0, 1.0);
        Some((cpu + mem) / 2.0)
    }

    /// Human-readable live usage, e.g. "12.5% CPU, 3.2 / 16.0 GB RAM", with
    /// each unknown figure spelled out as unknown rather than 0.
    pub fn usage_label(&self) -> String {
        const GIB: f64 = 1024.0 * 1024.0 * 1024.0;
        let cpu = match self.cpu_usage {
            Some(c) => format!("{:.1}% CPU", c),
            None => "CPU unknown".to_string(),
        };
        let mem = match self.memory_used {
            Some(used) if self.memory_total > 0 => format!(
                "{:.1} / {:.1} GB RAM",
                used as f64 / GIB,
                self.memory_total as f64 / GIB
            ),
            Some(used) => format!("{:.1} GB RAM used", used as f64 / GIB),
            None => "RAM unknown".to_string(),
        };
        format!("{}, {}", cpu, mem)
    }
}

/// Pick a migration target: the online node (other than `source_node`)
/// with the lowest combined CPU+RAM load, tie-broken by higher placement
/// weight. Only nodes reporting real live usage are eligible -- a node whose
/// usage is unknown is never auto-picked (the operator can still choose it
/// by hand). Returns `None` when no node qualifies.
pub fn pick_migration_target(nodes: &[ClusterNode], source_node: Option<&str>) -> Option<String> {
    nodes
        .iter()
        .filter(|n| n.status == "online")
        .filter(|n| source_node != Some(n.name.as_str()))
        .filter_map(|n| n.load_score().map(|score| (n, score)))
        .min_by(|(a, sa), (b, sb)| {
            sa.partial_cmp(sb)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| b.priority.cmp(&a.priority))
        })
        .map(|(n, _)| n.name.clone())
}

/// Get cluster nodes
pub async fn get_cluster_nodes() -> Result<Vec<ClusterNode>, ApiError> {
    fetch_json("/cluster/nodes").await
}

/// Remove a node from the cluster (`DELETE /api/cluster/nodes/:name`:
/// 204; 404 unknown node; 409 for the local node).
pub async fn remove_cluster_node(name: &str) -> Result<(), ApiError> {
    delete_json(&format!("/cluster/nodes/{}", name)).await
}

/// Set (or with `None` clear) a node's role, labels and per-guest limits
/// (`PUT /api/cluster/nodes/:name/caps`, 200 with no body).
pub async fn set_node_caps(name: &str, caps: Option<&NodeCaps>) -> Result<(), ApiError> {
    let url = resolve_api_url(&format!("/cluster/nodes/{}/caps", name));
    let response = with_auth(reqwasm::http::Request::put(&url))
        .header("Content-Type", "application/json")
        .body(serde_json::to_string(&caps).unwrap())
        .send()
        .await
        .map_err(|e| ApiError {
            message: e.to_string(),
        })?;
    if response.ok() {
        Ok(())
    } else {
        Err(http_error(response).await)
    }
}

/// One sampled node of `GET /api/cluster/power/status` (idle power-down, area 7).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PowerNodeStatus {
    pub name: String,
    #[serde(default)]
    pub labels: Vec<String>,
    #[serde(default)]
    pub powered_on: bool,
    #[serde(default)]
    pub running_guests: u32,
    #[serde(default)]
    pub cpu_percent: f32,
    #[serde(default)]
    pub hosts_osds: bool,
    /// Pinned by HA / passthrough devices; never powered down.
    #[serde(default)]
    pub pinned: bool,
    #[serde(default)]
    pub votes: u32,
    /// `null`, `"Bmc"` or `{"Wol":[..6 bytes..]}`.
    #[serde(default)]
    pub wake: Option<serde_json::Value>,
}

/// Policy the planner ran with.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PowerPolicyView {
    pub idle_cpu_percent: f32,
    pub min_online: usize,
}

/// `GET /api/cluster/power/status`: sampled nodes plus the `power-managed`
/// nodes that could be shut down quorum-safely right now. Read-only.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PowerStatus {
    #[serde(default)]
    pub power_down: Vec<String>,
    pub policy: PowerPolicyView,
    #[serde(default)]
    pub nodes: Vec<PowerNodeStatus>,
}

/// `GET /api/cluster/quorum/plan` (area 3): the corosync vote plan for the
/// current membership. Read-only.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct QuorumPlanView {
    #[serde(default)]
    pub nodes: usize,
    pub total_votes: u32,
    pub quorum: u32,
    pub tolerated_vote_loss: u32,
    #[serde(default)]
    pub split_brain_risk: bool,
    #[serde(default)]
    pub auto_tie_breaker: bool,
    #[serde(default)]
    pub qdevice_host: Option<String>,
    #[serde(default)]
    pub qdevice_votes: u32,
    #[serde(default)]
    pub warnings: Vec<String>,
}

pub async fn get_quorum_plan() -> Result<QuorumPlanView, ApiError> {
    fetch_json("/cluster/quorum/plan").await
}

/// One row of `GET /api/cluster/nics` (area 5): a physical NIC or bond.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct NicView {
    pub name: String,
    #[serde(default)]
    pub speed_mbps: Option<u64>,
    #[serde(default)]
    pub mtu: u32,
    #[serde(default)]
    pub up: bool,
    #[serde(default)]
    pub driver: Option<String>,
    #[serde(default)]
    pub is_bond: bool,
    #[serde(default)]
    pub bond_mode: Option<String>,
    #[serde(default)]
    pub slaves: Vec<String>,
    #[serde(default)]
    pub sriov_vfs: u32,
}

/// `GET /api/cluster/nics`: this node's links, the fastest link and the
/// migration / Ceph-recovery cap derived from it, plus policy warnings.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NicsView {
    #[serde(default)]
    pub nics: Vec<NicView>,
    #[serde(default)]
    pub best_speed_mbps: Option<u64>,
    #[serde(default)]
    pub background_cap_mbps: Option<u64>,
    #[serde(default)]
    pub warnings: Vec<String>,
    /// Other nodes whose reported fastest link is below the policy minimum.
    #[serde(default)]
    pub peer_warnings: Vec<String>,
}

pub async fn get_local_nics() -> Result<NicsView, ApiError> {
    fetch_json("/cluster/nics").await
}

/// `GET /api/cluster/cpu-groups` (area 1): each node's CPU compatibility
/// group, the cluster baseline and the QEMU model safe on every node.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CpuGroupsView {
    #[serde(default)]
    pub nodes: Vec<(String, String)>,
    #[serde(default)]
    pub mixed_vendors: bool,
    #[serde(default)]
    pub common_baseline: Option<String>,
    #[serde(default)]
    pub recommended_cpu_model: Option<String>,
    #[serde(default)]
    pub warnings: Vec<String>,
}

pub async fn get_cpu_groups() -> Result<CpuGroupsView, ApiError> {
    fetch_json("/cluster/cpu-groups").await
}

/// `PUT /api/cluster/quorum/qdevice`: persist (`Some((host, algorithm))`) or
/// clear (`None`) the external quorum device. The server answers 422 on a bad
/// host or algorithm.
pub async fn put_qdevice(setting: Option<(&str, &str)>) -> Result<(), ApiError> {
    #[derive(Serialize)]
    struct Body<'a> {
        host: &'a str,
        algorithm: &'a str,
    }
    let body = setting.map(|(host, algorithm)| Body { host, algorithm });
    put_json::<serde_json::Value, _>("/cluster/quorum/qdevice", &body)
        .await
        .map(|_| ())
}

/// `GET/PUT /api/cluster/power/auto`: is the automatic idle power-down loop on
/// (on this node), and is it forced on by `HORCRUX_IDLE_POWER=1`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PowerAuto {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub forced_by_env: bool,
}

pub async fn get_power_auto() -> Result<PowerAuto, ApiError> {
    fetch_json("/cluster/power/auto").await
}

pub async fn put_power_auto(enabled: bool) -> Result<PowerAuto, ApiError> {
    #[derive(Serialize)]
    struct Body {
        enabled: bool,
    }
    put_json("/cluster/power/auto", &Body { enabled }).await
}

pub async fn get_cluster_power_status() -> Result<PowerStatus, ApiError> {
    fetch_json("/cluster/power/status").await
}

/// `POST /api/cluster/power/down`: gracefully power one idle node off through
/// its BMC. The server re-checks that the planner still lists it (409 if not).
pub async fn power_down_node(node: &str) -> Result<(), ApiError> {
    #[derive(Serialize)]
    struct Body<'a> {
        node: &'a str,
    }
    post_json_no_response("/cluster/power/down", &Body { node }).await
}

/// Why a node is (not) a power-down candidate, for the power panel.
pub fn power_node_note(n: &PowerNodeStatus, candidate: bool) -> String {
    if candidate {
        return "idle: can be powered down".to_string();
    }
    if !n.powered_on {
        return "powered off".to_string();
    }
    if !n.labels.iter().any(|l| l == "power-managed") {
        return "not opted in (label power-managed)".to_string();
    }
    if n.pinned {
        return "pinned by HA or passthrough".to_string();
    }
    if n.hosts_osds {
        return "hosts Ceph OSDs".to_string();
    }
    if n.running_guests > 0 {
        return format!("{} running guest(s)", n.running_guests);
    }
    "kept online (quorum or minimum online nodes)".to_string()
}

/// Set a node's placement/HA weight (0-1000).
pub async fn set_node_priority(name: &str, priority: u32) -> Result<(), ApiError> {
    #[derive(Serialize)]
    struct Body {
        priority: u32,
    }
    let url = resolve_api_url(&format!("/cluster/nodes/{}/priority", name));
    let response = with_auth(reqwasm::http::Request::patch(&url))
        .header("Content-Type", "application/json")
        .body(serde_json::to_string(&Body { priority }).unwrap())
        .send()
        .await
        .map_err(|e| ApiError {
            message: e.to_string(),
        })?;

    if response.ok() {
        Ok(())
    } else {
        Err(http_error(response).await)
    }
}

// Container Management APIs

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Container {
    pub id: String,
    #[serde(default)]
    pub vmid: String,
    pub name: String,
    #[serde(default)]
    pub hostname: String,
    #[serde(default)]
    pub node: String,
    pub runtime: String,
    /// The API's ContainerConfig carries the image name as `rootfs`.
    #[serde(alias = "rootfs")]
    pub image: String,
    pub status: String,
    #[serde(default)]
    pub cpus: u32,
    #[serde(default)]
    pub maxmem: u64,
    /// Memory limit in MB as the API reports it (0 = no limit).
    #[serde(default)]
    pub memory: u64,
    pub created_at: Option<String>,
}

/// Get all containers
pub async fn get_containers() -> Result<Vec<Container>, ApiError> {
    fetch_json("/containers").await
}

/// Body of `POST /api/containers` (horcrux_common::ContainerConfig).
#[derive(Clone, Debug, Default, Serialize)]
pub struct CreateContainerRequest {
    pub id: String,
    pub name: String,
    pub runtime: String,
    pub memory: u64,
    pub cpus: u32,
    /// Image (docker/podman) or rootfs/template (lxc/lxd/incus).
    pub rootfs: String,
    pub status: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub env: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub ports: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub volumes: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub command: Vec<String>,
    /// LXC settings (runtime "lxc" only).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lxc: Option<horcrux_common::LxcOptions>,
}

/// Create a container
pub async fn create_container(req: &CreateContainerRequest) -> Result<Container, ApiError> {
    post_json("/containers", req).await
}

/// Start a container
pub async fn start_container(container_id: &str) -> Result<(), ApiError> {
    post_json_no_response(
        &format!("/containers/{}/start", container_id),
        &serde_json::json!({}),
    )
    .await
}

/// Stop a container
pub async fn stop_container(container_id: &str) -> Result<(), ApiError> {
    post_json_no_response(
        &format!("/containers/{}/stop", container_id),
        &serde_json::json!({}),
    )
    .await
}

/// Delete a container
pub async fn delete_container(container_id: &str) -> Result<(), ApiError> {
    delete_json(&format!("/containers/{}", container_id)).await
}

// ---- LXC (lane J: pct/pveam parity) -----------------------------------
// Types shared with the API come from horcrux_common (LxcOptions,
// LxcTemplate, LxcCatalogEntry, LxcSnapshot), so they can't drift.

pub use horcrux_common::{LxcCatalogEntry, LxcOptions, LxcSnapshot, LxcTemplate};

/// GET /api/containers/:id (full config, including `lxc`).
pub async fn get_container_config(id: &str) -> Result<horcrux_common::ContainerConfig, ApiError> {
    fetch_json(&format!("/containers/{}", urlencoding::encode(id))).await
}

/// `horcrux-api` container::lxc::LxcBridge.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct LxcBridge {
    pub name: String,
    pub vlan_aware: bool,
}

/// GET /api/lxc/host (container::lxc::LxcHostInfo).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct LxcHostInfo {
    pub available: bool,
    pub version: Option<String>,
    pub arch: String,
    pub lxc_path: String,
    pub template_dir: String,
    pub apparmor: bool,
    pub bridges: Vec<LxcBridge>,
}

/// GET/PUT /api/containers/:id/lxc/config (container::lxc::LxcConfigView).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct LxcConfigView {
    pub id: String,
    pub name: String,
    pub memory: u64,
    pub cpus: u32,
    pub template: String,
    pub distro: String,
    pub arch: String,
    pub rootfs_kind: String,
    pub lxc: LxcOptions,
    pub pending: Vec<String>,
    pub raw_config: String,
}

pub async fn get_lxc_host() -> Result<LxcHostInfo, ApiError> {
    fetch_json("/lxc/host").await
}

pub fn lxc_catalog_path(arch: Option<&str>, refresh: bool) -> String {
    let mut p = format!("/lxc/templates/catalog?refresh={refresh}");
    if let Some(a) = arch {
        p.push_str(&format!("&arch={}", urlencoding::encode(a)));
    }
    p
}

pub async fn get_lxc_catalog(
    arch: Option<&str>,
    refresh: bool,
) -> Result<Vec<LxcCatalogEntry>, ApiError> {
    fetch_json(&lxc_catalog_path(arch, refresh)).await
}

pub async fn get_lxc_templates() -> Result<Vec<LxcTemplate>, ApiError> {
    fetch_json("/lxc/templates").await
}

pub async fn download_lxc_template(e: &LxcCatalogEntry) -> Result<LxcTemplate, ApiError> {
    post_json(
        "/lxc/templates",
        &serde_json::json!({
            "distro": e.distro, "release": e.release, "arch": e.arch, "variant": e.variant
        }),
    )
    .await
}

/// DELETE /api/lxc/templates/<distro>/<release>/<arch>/<variant>
pub fn lxc_template_path(id: &str) -> String {
    format!(
        "/lxc/templates/{}",
        id.split('/')
            .map(|c| urlencoding::encode(c).into_owned())
            .collect::<Vec<_>>()
            .join("/")
    )
}

pub async fn delete_lxc_template(id: &str) -> Result<(), ApiError> {
    delete_json(&lxc_template_path(id)).await
}

fn ct_path(id: &str, rest: &str) -> String {
    format!("/containers/{}{}", urlencoding::encode(id), rest)
}

pub async fn shutdown_container(
    id: &str,
    timeout: Option<u32>,
    force: bool,
) -> Result<horcrux_common::ContainerConfig, ApiError> {
    post_json(
        &ct_path(id, "/shutdown"),
        &serde_json::json!({"timeout": timeout, "force": force}),
    )
    .await
}

pub async fn reboot_container(id: &str) -> Result<horcrux_common::ContainerConfig, ApiError> {
    post_json(&ct_path(id, "/reboot"), &serde_json::json!({})).await
}

pub async fn pause_container(id: &str) -> Result<horcrux_common::ContainerConfig, ApiError> {
    post_json(&ct_path(id, "/pause"), &serde_json::json!({})).await
}

pub async fn resume_container(id: &str) -> Result<horcrux_common::ContainerConfig, ApiError> {
    post_json(&ct_path(id, "/resume"), &serde_json::json!({})).await
}

pub async fn kill_container(id: &str) -> Result<horcrux_common::ContainerConfig, ApiError> {
    post_json(&ct_path(id, "/stop"), &serde_json::json!({})).await
}

pub async fn get_lxc_config(id: &str) -> Result<LxcConfigView, ApiError> {
    fetch_json(&ct_path(id, "/lxc/config")).await
}

pub async fn update_lxc_config(
    id: &str,
    memory: Option<u64>,
    cpus: Option<u32>,
    lxc: &LxcOptions,
) -> Result<LxcConfigView, ApiError> {
    put_json(
        &ct_path(id, "/lxc/config"),
        &serde_json::json!({"memory": memory, "cpus": cpus, "lxc": lxc}),
    )
    .await
}

pub async fn resize_container_disk(id: &str, disk_gb: u64) -> Result<LxcConfigView, ApiError> {
    post_json(
        &ct_path(id, "/resize"),
        &serde_json::json!({ "disk_gb": disk_gb }),
    )
    .await
}

pub async fn get_container_snapshots(id: &str) -> Result<Vec<LxcSnapshot>, ApiError> {
    fetch_json(&ct_path(id, "/snapshots")).await
}

pub async fn create_container_snapshot(
    id: &str,
    name: &str,
    comment: Option<String>,
) -> Result<LxcSnapshot, ApiError> {
    post_json(
        &ct_path(id, "/snapshots"),
        &serde_json::json!({"name": name, "comment": comment}),
    )
    .await
}

pub async fn rollback_container_snapshot(
    id: &str,
    snap: &str,
) -> Result<horcrux_common::ContainerConfig, ApiError> {
    post_json(
        &ct_path(
            id,
            &format!("/snapshots/{}/rollback", urlencoding::encode(snap)),
        ),
        &serde_json::json!({}),
    )
    .await
}

pub async fn delete_container_snapshot(id: &str, snap: &str) -> Result<(), ApiError> {
    delete_json(&ct_path(
        id,
        &format!("/snapshots/{}", urlencoding::encode(snap)),
    ))
    .await
}

pub async fn clone_container(
    id: &str,
    target: &str,
) -> Result<horcrux_common::ContainerConfig, ApiError> {
    post_json(
        &ct_path(id, "/clone"),
        &serde_json::json!({"target_id": target, "target_name": target, "snapshot": false}),
    )
    .await
}

// Snapshot Management APIs

/// Get snapshots for a VM
pub async fn get_vm_snapshots(vm_id: &str) -> Result<Vec<VmSnapshot>, ApiError> {
    fetch_json(&format!("/vms/{}/snapshots", vm_id)).await
}

/// Create a snapshot
pub async fn create_snapshot(
    vm_id: &str,
    name: &str,
    description: Option<String>,
    include_memory: bool,
) -> Result<VmSnapshot, ApiError> {
    post_json(
        &format!("/vms/{}/snapshots", vm_id),
        &serde_json::json!({
            "name": name,
            "description": description,
            "include_memory": include_memory,
        }),
    )
    .await
}

/// Restore a snapshot
pub async fn restore_snapshot(vm_id: &str, snapshot_id: &str) -> Result<RestoreOutcome, ApiError> {
    restore_snapshot_with(vm_id, snapshot_id, false).await
}

/// What a rollback did (`summary` is shown as it is, never a fixed "rolled back").
#[derive(Debug, Clone, Default, Deserialize)]
pub struct RestoreOutcome {
    #[serde(default)]
    pub summary: String,
    #[serde(default)]
    pub settings_note: Option<String>,
}

/// Restore a snapshot; `restore_memory`: a RAM snapshot of a stopped VM
/// starts the VM and resumes it where the snapshot was taken.
pub async fn restore_snapshot_with(
    vm_id: &str,
    snapshot_id: &str,
    restore_memory: bool,
) -> Result<RestoreOutcome, ApiError> {
    post_json(
        &format!("/vms/{}/snapshots/{}/restore", vm_id, snapshot_id),
        &serde_json::json!({ "restore_memory": restore_memory }),
    )
    .await
}

/// Delete a snapshot
pub async fn delete_snapshot(vm_id: &str, snapshot_id: &str) -> Result<(), ApiError> {
    delete_json(&format!("/vms/{}/snapshots/{}", vm_id, snapshot_id)).await
}

// Clone Management APIs

/// Clone job as shown on the Clones page (view of the API's
/// `vm::clone_progress::CloneJob`).
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(from = "CloneJobWire")]
pub struct CloneJob {
    pub job_id: String,
    pub source_vm_id: String,
    pub target_vm_name: String,
    /// Current stage (e.g. "copying_disks"), or "-" when not started.
    pub clone_type: String,
    pub status: String,
    /// 0.0 - 1.0
    pub progress: f64,
    pub created_at: String,
}

#[derive(Deserialize)]
struct CloneJobWire {
    id: String,
    source_vm_id: String,
    target_vm_name: String,
    state: String,
    #[serde(default)]
    stage: Option<serde_json::Value>,
    progress: u8,
    created_at: String,
}

impl From<CloneJobWire> for CloneJob {
    fn from(w: CloneJobWire) -> Self {
        let stage = match w.stage {
            Some(serde_json::Value::String(s)) => s,
            Some(serde_json::Value::Object(m)) => m.keys().next().cloned().unwrap_or_default(),
            _ => String::new(),
        };
        Self {
            job_id: w.id,
            source_vm_id: w.source_vm_id,
            target_vm_name: w.target_vm_name,
            clone_type: if stage.is_empty() {
                "-".to_string()
            } else {
                stage
            },
            status: w.state,
            progress: f64::from(w.progress.min(100)) / 100.0,
            created_at: crate::utils::format_rfc3339(&w.created_at),
        }
    }
}

/// Get all clone jobs
pub async fn get_clone_jobs() -> Result<Vec<CloneJob>, ApiError> {
    fetch_json("/clone-jobs").await
}

// Replication Management APIs

/// Replication job as shown on the Replication page (view of the API's
/// `vm::replication::ReplicationJob`).
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(from = "ReplicationJobWire")]
pub struct ReplicationJob {
    pub id: String,
    pub vm_id: String,
    pub source_node: String,
    pub target_node: String,
    pub schedule: String,
    pub enabled: bool,
    pub last_sync: Option<String>,
    pub status: String,
    /// Error of the last failed run (shown under the status in the row).
    pub last_error: Option<String>,
}

#[derive(Deserialize)]
struct ReplicationJobWire {
    id: String,
    source_vm_id: String,
    target_node: String,
    #[serde(default)]
    target_pool: String,
    schedule: serde_json::Value,
    enabled: bool,
    #[serde(default)]
    last_run: Option<i64>,
    #[serde(default)]
    last_status: Option<String>,
    #[serde(default)]
    last_error: Option<String>,
}

/// "hourly" | {"daily":{"hour":2}} | {"weekly":{"day":1,"hour":3}} | ...
pub fn describe_replication_schedule(v: &serde_json::Value) -> String {
    match v {
        serde_json::Value::String(s) => s.clone(),
        serde_json::Value::Object(m) => m
            .iter()
            .next()
            .map(|(kind, args)| match args.as_object() {
                Some(a) if !a.is_empty() => {
                    let mut parts: Vec<String> =
                        a.iter().map(|(k, v)| format!("{k}={v}")).collect();
                    parts.sort();
                    format!("{kind} ({})", parts.join(", "))
                }
                _ => kind.clone(),
            })
            .unwrap_or_default(),
        other => other.to_string(),
    }
}

impl From<ReplicationJobWire> for ReplicationJob {
    fn from(w: ReplicationJobWire) -> Self {
        Self {
            id: w.id,
            vm_id: w.source_vm_id,
            source_node: "local".to_string(),
            target_node: if w.target_pool.is_empty() {
                w.target_node
            } else {
                format!("{}:{}", w.target_node, w.target_pool)
            },
            schedule: describe_replication_schedule(&w.schedule),
            enabled: w.enabled,
            last_sync: w.last_run.map(crate::utils::format_unix_secs),
            status: match w.last_status.as_deref() {
                Some("failed") => "failed".to_string(),
                Some("running") => "running".to_string(),
                _ if !w.enabled => "disabled".to_string(),
                _ if w.last_run.is_some() => "ok".to_string(),
                _ => "scheduled".to_string(),
            },
            last_error: w.last_error.filter(|e| !e.is_empty()),
        }
    }
}

/// Get all replication jobs
pub async fn get_replication_jobs() -> Result<Vec<ReplicationJob>, ApiError> {
    fetch_json("/replication/jobs").await
}

/// Execute a replication job
pub async fn execute_replication(job_id: &str) -> Result<(), ApiError> {
    post_json_no_response(
        &format!("/replication/jobs/{}/execute", job_id),
        &serde_json::json!({}),
    )
    .await
}

/// Body of POST /api/replication/jobs (the API's CreateReplicationJobRequest).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct CreateReplicationRequest {
    pub source_vm_id: String,
    pub source_snapshot: String,
    pub target_node: String,
    pub target_pool: String,
    /// "hourly" | "daily" | "weekly" | "manual"
    pub schedule: String,
    pub retention_count: u32,
    pub enabled: bool,
}

/// Create a replication job
pub async fn create_replication(
    req: &CreateReplicationRequest,
) -> Result<ReplicationJob, ApiError> {
    post_json("/replication/jobs", req).await
}

/// Delete a replication job
pub async fn delete_replication(job_id: &str) -> Result<(), ApiError> {
    delete_json(&format!("/replication/jobs/{}", job_id)).await
}

// =============================================================================
// Console APIs
// =============================================================================

/// `POST /api/console/:vm_id/{vnc,serial}` response (horcrux-api
/// `console::ConsoleInfo`). Only the one-time `ticket` matters to the
/// browser: it authenticates the console WebSocket.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ConsoleInfo {
    pub vm_id: String,
    pub console_type: String,
    #[serde(default)]
    pub host: String,
    #[serde(default)]
    pub port: u16,
    pub ticket: String,
    #[serde(default)]
    pub ws_port: u16,
    #[serde(default)]
    pub ws_path: String,
    /// VNC/SPICE password for this VM run.
    #[serde(default)]
    pub password: Option<String>,
}

/// Create a SPICE console session (port + per-start password).
pub async fn create_spice_console(vm_id: &str) -> Result<ConsoleInfo, ApiError> {
    post_json(
        &format!("/console/{}/spice", urlencoding::encode(vm_id)),
        &(),
    )
    .await
}

/// `.vv` connection file for remote-viewer (same-origin, cookie auth).
pub fn spice_vv_url(vm_id: &str) -> String {
    format!(
        "{}/console/{}/spice.vv",
        API_BASE,
        urlencoding::encode(vm_id)
    )
}

/// Change a stopped VM's display / video / sound (PUT /api/vms/:id/display).
pub async fn set_vm_display(
    vm_id: &str,
    display: &horcrux_common::VmDisplay,
) -> Result<horcrux_common::VmConfig, ApiError> {
    put_json(
        &format!("/vms/{}/display", urlencoding::encode(vm_id)),
        display,
    )
    .await
}

/// Server-rendered noVNC page for a VM. It creates its own console ticket
/// and derives ws/wss + host:port from wherever it is loaded, so it works
/// both embedded in an iframe and opened in its own tab.
pub fn novnc_page_url(vm_id: &str) -> String {
    format!("{}/console/{}/novnc", API_BASE, urlencoding::encode(vm_id))
}

/// Create a serial console session; returns the ticket for
/// [`serial_console_ws_path`].
pub async fn create_serial_console(vm_id: &str) -> Result<ConsoleInfo, ApiError> {
    post_json(
        &format!("/console/{}/serial", urlencoding::encode(vm_id)),
        &(),
    )
    .await
}

/// Path of the serial-console WebSocket for a ticket (pass it through
/// [`resolve_ws_url`]).
pub fn serial_console_ws_path(ticket: &str) -> String {
    format!("{}/console/ws/serial/{}", API_BASE, ticket)
}

/// Extended VM information for backup and template operations. The API
/// returns `horcrux_common::VmConfig` (`status`, no `state`/`vmid`/`node`),
/// so this is built from that shape instead of failing to deserialize
/// ("missing field `state`" broke the HA groups and migration pages).
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(from = "VmInfoWire")]
pub struct VmInfo {
    pub id: String,
    pub vmid: String,
    pub name: String,
    pub state: String,
    pub status: String,
    pub node: String,
    pub cpus: u32,
    pub maxcpu: u32,
    pub memory: u64,
    pub maxmem: u64,
    pub disk_size: u64,
}

#[derive(Deserialize)]
struct VmInfoWire {
    id: String,
    name: String,
    #[serde(default)]
    status: String,
    #[serde(default)]
    node: Option<String>,
    #[serde(default)]
    cpus: u32,
    /// MB
    #[serde(default)]
    memory: u64,
    #[serde(default)]
    disk_size: u64,
}

impl From<VmInfoWire> for VmInfo {
    fn from(w: VmInfoWire) -> Self {
        Self {
            vmid: w.id.clone(),
            id: w.id,
            name: w.name,
            state: w.status.clone(),
            status: w.status,
            node: w.node.unwrap_or_else(|| "local".to_string()),
            cpus: w.cpus,
            maxcpu: w.cpus,
            memory: w.memory,
            maxmem: w.memory * 1024 * 1024,
            disk_size: w.disk_size,
        }
    }
}

/// Virtual machine representation for HA operations
pub type VirtualMachine = VmInfo;

/// Get virtual machines
pub async fn get_virtual_machines() -> Result<Vec<VirtualMachine>, ApiError> {
    fetch_json("/vms").await
}

// =============================================================================
// Metrics Types
// =============================================================================

/// Query for metrics
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MetricQuery {
    pub metric: String,
    #[serde(default)]
    pub labels: std::collections::HashMap<String, String>,
    pub start_time: Option<chrono::DateTime<chrono::Utc>>,
    pub end_time: Option<chrono::DateTime<chrono::Utc>>,
    #[serde(default = "default_step")]
    pub step: u64,
}

fn default_step() -> u64 {
    60
}

/// A single data point in a metric result
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MetricDataPoint {
    pub timestamp: chrono::DateTime<chrono::Utc>,
    pub value: f64,
    #[serde(default)]
    pub labels: std::collections::HashMap<String, String>,
}

/// Result from a metrics query
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MetricResult {
    pub metric: String,
    #[serde(default)]
    pub labels: std::collections::HashMap<String, String>,
    pub values: Vec<MetricDataPoint>,
}

// =============================================================================
// Authentication & User Management APIs
// =============================================================================

/// User information from API
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct User {
    pub id: String,
    pub username: String,
    #[serde(default)]
    pub email: String,
    pub role: String,
    pub realm: String,
    pub enabled: bool,
    /// Roles granted on `/`.
    #[serde(default)]
    pub roles: Vec<String>,
    pub comment: Option<String>,
    /// Unix seconds.
    #[serde(default)]
    pub last_login: Option<i64>,
    #[serde(default)]
    pub groups: Vec<String>,
    #[serde(default)]
    pub tfa_required: bool,
    #[serde(default)]
    pub tfa_configured: bool,
}

/// Role definition
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Role {
    pub name: String,
    pub description: String,
    pub permissions: Vec<Permission>,
}

/// Permission for a resource path
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Permission {
    pub path: String,
    pub privileges: Vec<String>,
}

/// API Token information
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ApiToken {
    pub id: String,
    pub user: String,
    pub enabled: bool,
    pub expire: Option<i64>,
    pub comment: Option<String>,
    pub created_at: Option<String>,
    pub last_used: Option<String>,
}

/// User session information
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct UserSession {
    pub session_id: String,
    pub username: String,
    pub realm: String,
    pub created: i64,
    pub expires: i64,
    pub ip_address: Option<String>,
    pub user_agent: Option<String>,
}

/// Login request
#[derive(Clone, Debug, Serialize)]
pub struct LoginRequest {
    pub username: String,
    pub password: String,
    pub realm: Option<String>,
}

/// Login response
#[derive(Clone, Debug, Deserialize)]
pub struct LoginResponse {
    pub ticket: String,
    pub csrf_token: String,
    pub username: String,
    pub roles: Vec<String>,
    /// Logged in, but must enroll a second factor before anything else.
    #[serde(default)]
    pub tfa_setup_required: bool,
}

/// Create user request
#[derive(Clone, Debug, Serialize)]
pub struct CreateUserRequest {
    pub username: String,
    pub password: String,
    pub email: String,
    pub role: String,
    pub realm: String,
    pub enabled: bool,
    pub comment: Option<String>,
}

/// Update user request
#[derive(Clone, Debug, Serialize)]
pub struct UpdateUserRequest {
    pub email: Option<String>,
    pub role: Option<String>,
    pub enabled: Option<bool>,
    pub comment: Option<String>,
}

/// Change password request
#[derive(Clone, Debug, Serialize)]
pub struct ChangePasswordRequest {
    pub old_password: String,
    pub new_password: String,
}

/// Create API token request
#[derive(Clone, Debug, Serialize)]
pub struct CreateApiTokenRequest {
    pub comment: Option<String>,
    pub expire: Option<i64>,
    pub permissions: Option<Vec<String>>,
}

// ============================================================================
// Kubernetes Workload Data Structures
// ============================================================================

/// Human "age" (5m, 3h, 2d) of a Kubernetes object from its RFC 3339
/// creation time, as `kubectl get` shows it.
pub fn k8s_age(created_at: Option<&str>) -> String {
    let Some(t) = created_at.and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok()) else {
        return "-".to_string();
    };
    let secs = (chrono::Utc::now() - t.with_timezone(&chrono::Utc))
        .num_seconds()
        .max(0);
    match secs {
        s if s < 120 => format!("{}s", s),
        s if s < 7200 => format!("{}m", s / 60),
        s if s < 172_800 => format!("{}h", s / 3600),
        s => format!("{}d", s / 86_400),
    }
}

/// Kubernetes pod (view of the API's `kubernetes::types::PodInfo`).
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(from = "KubernetesPodWire")]
pub struct KubernetesPod {
    pub name: String,
    pub namespace: String,
    pub status: PodStatus,
    pub ready: String,
    pub restarts: u32,
    pub age: String,
    pub node: Option<String>,
    pub containers: Vec<PodContainer>,
    pub labels: std::collections::HashMap<String, String>,
    pub annotations: std::collections::HashMap<String, String>,
}

/// One container of a pod.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PodContainer {
    pub name: String,
    #[serde(default)]
    pub image: String,
    #[serde(default)]
    pub ready: bool,
    #[serde(default)]
    pub restart_count: i32,
}

#[derive(Deserialize)]
struct KubernetesPodWire {
    name: String,
    namespace: String,
    status: String,
    #[serde(default)]
    node_name: Option<String>,
    #[serde(default)]
    containers: Vec<PodContainer>,
    #[serde(default)]
    labels: std::collections::HashMap<String, String>,
    #[serde(default)]
    annotations: std::collections::HashMap<String, String>,
    #[serde(default)]
    created_at: Option<String>,
    #[serde(default)]
    restart_count: i32,
}

impl From<KubernetesPodWire> for KubernetesPod {
    fn from(w: KubernetesPodWire) -> Self {
        let mut phase = w.status;
        if let Some(first) = phase.get(..1) {
            phase = first.to_uppercase() + &phase[1..];
        }
        let ready = w.containers.iter().filter(|c| c.ready).count();
        Self {
            ready: format!("{}/{}", ready, w.containers.len()),
            restarts: w.restart_count.max(0) as u32,
            age: k8s_age(w.created_at.as_deref()),
            name: w.name,
            namespace: w.namespace,
            status: PodStatus {
                phase,
                reason: None,
                message: None,
            },
            node: w.node_name,
            containers: w.containers,
            labels: w.labels,
            annotations: w.annotations,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PodStatus {
    pub phase: String,
    pub reason: Option<String>,
    pub message: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ContainerStatus {
    pub name: String,
    pub ready: bool,
    pub restart_count: u32,
    pub state: ContainerState,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ContainerState {
    pub running: Option<ContainerStateRunning>,
    pub waiting: Option<ContainerStateWaiting>,
    pub terminated: Option<ContainerStateTerminated>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ContainerStateRunning {
    pub started_at: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ContainerStateWaiting {
    pub reason: Option<String>,
    pub message: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ContainerStateTerminated {
    pub exit_code: i32,
    pub reason: Option<String>,
    pub message: Option<String>,
    pub started_at: Option<String>,
    pub finished_at: Option<String>,
}

/// Kubernetes deployment (view of the API's `DeploymentInfo`).
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(from = "KubernetesDeploymentWire")]
pub struct KubernetesDeployment {
    pub name: String,
    pub namespace: String,
    pub replicas: DeploymentReplicas,
    pub strategy: String,
    pub age: String,
    pub labels: std::collections::HashMap<String, String>,
    pub annotations: std::collections::HashMap<String, String>,
    pub conditions: Vec<DeploymentCondition>,
}

#[derive(Deserialize)]
struct KubernetesDeploymentWire {
    name: String,
    namespace: String,
    #[serde(default)]
    replicas: i32,
    #[serde(default)]
    ready_replicas: i32,
    #[serde(default)]
    available_replicas: i32,
    #[serde(default)]
    updated_replicas: i32,
    #[serde(default)]
    labels: std::collections::HashMap<String, String>,
    #[serde(default)]
    strategy: String,
    #[serde(default)]
    created_at: Option<String>,
}

impl From<KubernetesDeploymentWire> for KubernetesDeployment {
    fn from(w: KubernetesDeploymentWire) -> Self {
        let n = |v: i32| v.max(0) as u32;
        let unavailable = n(w.replicas).saturating_sub(n(w.available_replicas));
        Self {
            replicas: DeploymentReplicas {
                desired: n(w.replicas),
                current: n(w.updated_replicas),
                ready: n(w.ready_replicas),
                available: n(w.available_replicas),
                unavailable: (unavailable > 0).then_some(unavailable),
            },
            age: k8s_age(w.created_at.as_deref()),
            name: w.name,
            namespace: w.namespace,
            strategy: w.strategy,
            labels: w.labels,
            annotations: Default::default(),
            conditions: Vec::new(),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DeploymentReplicas {
    pub desired: u32,
    pub current: u32,
    pub ready: u32,
    pub available: u32,
    pub unavailable: Option<u32>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DeploymentCondition {
    pub condition_type: String,
    pub status: String,
    pub reason: Option<String>,
    pub message: Option<String>,
    pub last_update_time: String,
}

/// Kubernetes service (view of the API's `ServiceInfo`).
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(from = "KubernetesServiceWire")]
pub struct KubernetesService {
    pub name: String,
    pub namespace: String,
    pub service_type: String,
    pub cluster_ip: String,
    pub external_ips: Vec<String>,
    pub ports: Vec<ServicePort>,
    pub age: String,
    pub selector: std::collections::HashMap<String, String>,
    pub labels: std::collections::HashMap<String, String>,
}

#[derive(Deserialize)]
struct KubernetesServiceWire {
    name: String,
    namespace: String,
    service_type: String,
    #[serde(default)]
    cluster_ip: Option<String>,
    #[serde(default)]
    external_ip: Option<String>,
    #[serde(default)]
    ports: Vec<ServicePort>,
    #[serde(default)]
    selector: std::collections::HashMap<String, String>,
    #[serde(default)]
    labels: std::collections::HashMap<String, String>,
    #[serde(default)]
    created_at: Option<String>,
}

impl From<KubernetesServiceWire> for KubernetesService {
    fn from(w: KubernetesServiceWire) -> Self {
        Self {
            age: k8s_age(w.created_at.as_deref()),
            name: w.name,
            namespace: w.namespace,
            service_type: w.service_type,
            cluster_ip: w.cluster_ip.unwrap_or_else(|| "None".to_string()),
            external_ips: w.external_ip.into_iter().collect(),
            ports: w.ports,
            selector: w.selector,
            labels: w.labels,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ServicePort {
    pub name: Option<String>,
    pub protocol: String,
    pub port: u16,
    #[serde(default)]
    pub target_port: Option<String>,
    #[serde(default)]
    pub node_port: Option<u16>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CreateServiceRequest {
    pub name: String,
    pub service_type: String,
    pub ports: Vec<ServicePort>,
    pub selector: std::collections::HashMap<String, String>,
    pub labels: Option<std::collections::HashMap<String, String>>,
}

/// Kubernetes ingress (view of the API's `IngressInfo`).
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(from = "KubernetesIngressWire")]
pub struct KubernetesIngress {
    pub name: String,
    pub namespace: String,
    pub class: Option<String>,
    pub hosts: Vec<String>,
    pub age: String,
    pub rules: Vec<IngressRule>,
    pub tls: Vec<IngressTLS>,
    pub labels: std::collections::HashMap<String, String>,
}

#[derive(Deserialize)]
struct KubernetesIngressWire {
    name: String,
    namespace: String,
    #[serde(default)]
    ingress_class: Option<String>,
    #[serde(default)]
    rules: Vec<IngressRule>,
    #[serde(default)]
    tls: Vec<IngressTLS>,
    #[serde(default)]
    labels: std::collections::HashMap<String, String>,
    #[serde(default)]
    created_at: Option<String>,
}

impl From<KubernetesIngressWire> for KubernetesIngress {
    fn from(w: KubernetesIngressWire) -> Self {
        let mut hosts: Vec<String> = w.rules.iter().filter_map(|r| r.host.clone()).collect();
        hosts.dedup();
        Self {
            age: k8s_age(w.created_at.as_deref()),
            name: w.name,
            namespace: w.namespace,
            class: w.ingress_class,
            hosts,
            rules: w.rules,
            tls: w.tls,
            labels: w.labels,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct IngressRule {
    pub host: Option<String>,
    pub paths: Vec<IngressPath>,
}

/// Ingress path. Sent as-is on create; read from the API's
/// `{path, path_type, backend_service, backend_port}`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct IngressPath {
    pub path: String,
    pub path_type: String,
    #[serde(alias = "backend_service")]
    pub service_name: String,
    #[serde(
        alias = "backend_port",
        deserialize_with = "port_from_string_or_number"
    )]
    pub service_port: u16,
}

fn port_from_string_or_number<'de, D: serde::Deserializer<'de>>(d: D) -> Result<u16, D::Error> {
    let v = serde_json::Value::deserialize(d)?;
    Ok(match v {
        serde_json::Value::Number(n) => n.as_u64().unwrap_or(0) as u16,
        serde_json::Value::String(s) => s.parse().unwrap_or(0),
        _ => 0,
    })
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct IngressTLS {
    pub hosts: Vec<String>,
    #[serde(default, deserialize_with = "string_or_null")]
    pub secret_name: String,
}

fn string_or_null<'de, D: serde::Deserializer<'de>>(d: D) -> Result<String, D::Error> {
    Ok(Option::<String>::deserialize(d)?.unwrap_or_default())
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CreateIngressRequest {
    pub name: String,
    pub ingress_class: Option<String>,
    pub rules: Vec<IngressRule>,
    pub tls: Option<Vec<IngressTLS>>,
    pub labels: Option<std::collections::HashMap<String, String>>,
    pub annotations: Option<std::collections::HashMap<String, String>>,
}

/// Get all users
pub async fn get_users() -> Result<Vec<User>, ApiError> {
    fetch_json("/users").await
}

/// Get a specific user by ID
pub async fn get_user(user_id: &str) -> Result<User, ApiError> {
    fetch_json(&format!("/users/{}", user_id)).await
}

/// Create a new user
pub async fn create_user(request: CreateUserRequest) -> Result<User, ApiError> {
    post_json("/users", &request).await
}

/// Update a user
pub async fn update_user(user_id: &str, request: UpdateUserRequest) -> Result<User, ApiError> {
    post_json(&format!("/users/{}", user_id), &request).await
}

/// Delete a user
pub async fn delete_user(user_id: &str) -> Result<(), ApiError> {
    delete_json(&format!("/users/{}", user_id)).await
}

/// Enable/disable a user
pub async fn toggle_user(user_id: &str, enabled: bool) -> Result<(), ApiError> {
    post_json(
        &format!("/users/{}/toggle", user_id),
        &serde_json::json!({"enabled": enabled}),
    )
    .await
}

/// Get all roles
pub async fn get_roles() -> Result<Vec<Role>, ApiError> {
    fetch_json("/roles").await
}

/// Get a specific role
pub async fn get_role(role_name: &str) -> Result<Role, ApiError> {
    fetch_json(&format!("/roles/{}", role_name)).await
}

/// Create a new role
pub async fn create_role(role: Role) -> Result<Role, ApiError> {
    post_json("/roles", &role).await
}

/// Update a role
pub async fn update_role(role_name: &str, role: Role) -> Result<Role, ApiError> {
    post_json(&format!("/roles/{}", role_name), &role).await
}

/// Delete a role
pub async fn delete_role(role_name: &str) -> Result<(), ApiError> {
    delete_json(&format!("/roles/{}", role_name)).await
}

/// Get permissions for a user
pub async fn get_user_permissions(user_id: &str) -> Result<Vec<Permission>, ApiError> {
    fetch_json(&format!("/users/{}/permissions", user_id)).await
}

/// Add permission to a user
pub async fn add_user_permission(user_id: &str, permission: Permission) -> Result<(), ApiError> {
    post_json(&format!("/users/{}/permissions", user_id), &permission).await
}

/// Remove permission from a user
pub async fn remove_user_permission(user_id: &str, path: &str) -> Result<(), ApiError> {
    delete_json(&format!("/users/{}/permissions?path={}", user_id, path)).await
}

/// Get all active sessions
pub async fn get_active_sessions() -> Result<Vec<UserSession>, ApiError> {
    fetch_json("/auth/sessions").await
}

/// Terminate a user session
pub async fn terminate_session(session_id: &str) -> Result<(), ApiError> {
    delete_json(&format!("/auth/sessions/{}", session_id)).await
}

/// Terminate all sessions for a user
pub async fn terminate_user_sessions(user_id: &str) -> Result<(), ApiError> {
    delete_json(&format!("/users/{}/sessions", user_id)).await
}

/// Get API tokens for a user
pub async fn get_user_api_tokens(user_id: &str) -> Result<Vec<ApiToken>, ApiError> {
    fetch_json(&format!("/users/{}/api-keys", user_id)).await
}

/// Create a new API token for a user
pub async fn create_api_token(
    user_id: &str,
    request: CreateApiTokenRequest,
) -> Result<ApiToken, ApiError> {
    post_json(&format!("/users/{}/api-keys", user_id), &request).await
}

/// Update an API token
pub async fn update_api_token(
    user_id: &str,
    token_id: &str,
    request: CreateApiTokenRequest,
) -> Result<ApiToken, ApiError> {
    post_json(
        &format!("/users/{}/api-keys/{}", user_id, token_id),
        &request,
    )
    .await
}

/// Delete an API token
pub async fn delete_api_token(user_id: &str, token_id: &str) -> Result<(), ApiError> {
    delete_json(&format!("/users/{}/api-keys/{}", user_id, token_id)).await
}

/// Toggle an API token (enable/disable)
pub async fn toggle_api_token(
    user_id: &str,
    token_id: &str,
    enabled: bool,
) -> Result<(), ApiError> {
    post_json(
        &format!("/users/{}/api-keys/{}/toggle", user_id, token_id),
        &serde_json::json!({"enabled": enabled}),
    )
    .await
}

/// Change user password
pub async fn change_password(
    user_id: &str,
    request: ChangePasswordRequest,
) -> Result<(), ApiError> {
    post_json(&format!("/users/{}/password", user_id), &request).await
}

/// Login user. Either logged in, or a second factor is needed next.
pub async fn login(request: LoginRequest) -> Result<LoginOutcome, ApiError> {
    let v: serde_json::Value = post_json("/auth/login", &request).await?;
    login_outcome(v)
}

fn login_outcome(v: serde_json::Value) -> Result<LoginOutcome, ApiError> {
    if v["tfa_required"].as_bool().unwrap_or(false) {
        let ch: TfaChallenge = serde_json::from_value(v).map_err(|e| ApiError {
            message: e.to_string(),
        })?;
        return Ok(LoginOutcome::SecondFactor(ch));
    }
    let r: LoginResponse = serde_json::from_value(v).map_err(|e| ApiError {
        message: e.to_string(),
    })?;
    set_auth_token(&r.ticket);
    Ok(LoginOutcome::LoggedIn(r))
}

/// Finish a login with a second factor (`method`: totp, recovery, webauthn).
pub async fn login_tfa(
    ticket: &str,
    method: &str,
    code: Option<String>,
    credential: Option<serde_json::Value>,
) -> Result<LoginOutcome, ApiError> {
    let v: serde_json::Value = post_json(
        "/auth/tfa",
        &serde_json::json!({"ticket": ticket, "method": method, "code": code, "credential": credential}),
    )
    .await?;
    login_outcome(v)
}

/// Logout current user
pub async fn logout() -> Result<(), ApiError> {
    let result = post_empty("/auth/logout").await;
    clear_auth_token();
    result
}

/// Verify current session
pub async fn verify_session() -> Result<bool, ApiError> {
    match fetch_json::<serde_json::Value>("/auth/verify").await {
        Ok(v) => Ok(v["valid"].as_bool().unwrap_or(false)),
        Err(_) => Ok(false),
    }
}

// ============================================================================
// Kubernetes Workload Management APIs
// ============================================================================

/// Get pods in a namespace
pub async fn get_pods(cluster_id: &str, namespace: &str) -> Result<Vec<KubernetesPod>, ApiError> {
    fetch_json(&format!(
        "/k8s/clusters/{}/namespaces/{}/pods",
        cluster_id, namespace
    ))
    .await
}

/// Get pod details
pub async fn get_pod(
    cluster_id: &str,
    namespace: &str,
    pod_name: &str,
) -> Result<KubernetesPod, ApiError> {
    fetch_json(&format!(
        "/k8s/clusters/{}/namespaces/{}/pods/{}",
        cluster_id, namespace, pod_name
    ))
    .await
}

/// Delete a pod
pub async fn delete_pod(cluster_id: &str, namespace: &str, pod_name: &str) -> Result<(), ApiError> {
    delete_json(&format!(
        "/k8s/clusters/{}/namespaces/{}/pods/{}",
        cluster_id, namespace, pod_name
    ))
    .await
}

/// Get pod logs
pub async fn get_pod_logs(
    cluster_id: &str,
    namespace: &str,
    pod_name: &str,
    container: Option<&str>,
) -> Result<String, ApiError> {
    let mut url = format!(
        "/k8s/clusters/{}/namespaces/{}/pods/{}/logs",
        cluster_id, namespace, pod_name
    );
    if let Some(container) = container {
        url = format!("{}?container={}", url, container);
    }
    fetch_text(&url).await
}

/// Get deployments in a namespace
pub async fn get_deployments(
    cluster_id: &str,
    namespace: &str,
) -> Result<Vec<KubernetesDeployment>, ApiError> {
    fetch_json(&format!(
        "/k8s/clusters/{}/namespaces/{}/deployments",
        cluster_id, namespace
    ))
    .await
}

/// Get deployment details
pub async fn get_deployment(
    cluster_id: &str,
    namespace: &str,
    deployment_name: &str,
) -> Result<KubernetesDeployment, ApiError> {
    fetch_json(&format!(
        "/k8s/clusters/{}/namespaces/{}/deployments/{}",
        cluster_id, namespace, deployment_name
    ))
    .await
}

/// Scale deployment
pub async fn scale_deployment(
    cluster_id: &str,
    namespace: &str,
    deployment_name: &str,
    replicas: u32,
) -> Result<(), ApiError> {
    post_json(
        &format!(
            "/k8s/clusters/{}/namespaces/{}/deployments/{}/scale",
            cluster_id, namespace, deployment_name
        ),
        &serde_json::json!({"replicas": replicas}),
    )
    .await
}

/// Restart deployment
pub async fn restart_deployment(
    cluster_id: &str,
    namespace: &str,
    deployment_name: &str,
) -> Result<(), ApiError> {
    post_empty(&format!(
        "/k8s/clusters/{}/namespaces/{}/deployments/{}/restart",
        cluster_id, namespace, deployment_name
    ))
    .await
}

/// Delete deployment
pub async fn delete_deployment(
    cluster_id: &str,
    namespace: &str,
    deployment_name: &str,
) -> Result<(), ApiError> {
    delete_json(&format!(
        "/k8s/clusters/{}/namespaces/{}/deployments/{}",
        cluster_id, namespace, deployment_name
    ))
    .await
}

/// Get services in a namespace
pub async fn get_services(
    cluster_id: &str,
    namespace: &str,
) -> Result<Vec<KubernetesService>, ApiError> {
    fetch_json(&format!(
        "/k8s/clusters/{}/namespaces/{}/services",
        cluster_id, namespace
    ))
    .await
}

/// Get service details
pub async fn get_service(
    cluster_id: &str,
    namespace: &str,
    service_name: &str,
) -> Result<KubernetesService, ApiError> {
    fetch_json(&format!(
        "/k8s/clusters/{}/namespaces/{}/services/{}",
        cluster_id, namespace, service_name
    ))
    .await
}

/// Create service
pub async fn create_service(
    cluster_id: &str,
    namespace: &str,
    service: CreateServiceRequest,
) -> Result<KubernetesService, ApiError> {
    post_json(
        &format!(
            "/k8s/clusters/{}/namespaces/{}/services",
            cluster_id, namespace
        ),
        &service,
    )
    .await
}

/// Delete service
pub async fn delete_service(
    cluster_id: &str,
    namespace: &str,
    service_name: &str,
) -> Result<(), ApiError> {
    delete_json(&format!(
        "/k8s/clusters/{}/namespaces/{}/services/{}",
        cluster_id, namespace, service_name
    ))
    .await
}

/// Get ingresses in a namespace
pub async fn get_ingresses(
    cluster_id: &str,
    namespace: &str,
) -> Result<Vec<KubernetesIngress>, ApiError> {
    fetch_json(&format!(
        "/k8s/clusters/{}/namespaces/{}/ingresses",
        cluster_id, namespace
    ))
    .await
}

/// Get ingress details
pub async fn get_ingress(
    cluster_id: &str,
    namespace: &str,
    ingress_name: &str,
) -> Result<KubernetesIngress, ApiError> {
    fetch_json(&format!(
        "/k8s/clusters/{}/namespaces/{}/ingresses/{}",
        cluster_id, namespace, ingress_name
    ))
    .await
}

/// Create ingress
pub async fn create_ingress(
    cluster_id: &str,
    namespace: &str,
    ingress: CreateIngressRequest,
) -> Result<KubernetesIngress, ApiError> {
    post_json(
        &format!(
            "/k8s/clusters/{}/namespaces/{}/ingresses",
            cluster_id, namespace
        ),
        &ingress,
    )
    .await
}

/// Delete ingress
pub async fn delete_ingress(
    cluster_id: &str,
    namespace: &str,
    ingress_name: &str,
) -> Result<(), ApiError> {
    delete_json(&format!(
        "/k8s/clusters/{}/namespaces/{}/ingresses/{}",
        cluster_id, namespace, ingress_name
    ))
    .await
}

// ============================================================================
// HA Management Data Structures
// ============================================================================

/// HA-managed resource (view of the API's `ha::HaResource`).
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(from = "HaResourceWire")]
pub struct HaResource {
    pub resource_id: String,
    pub resource_type: String, // vm, container
    pub priority: u32,
    pub state: String, // started, stopped, migrating, error, disabled
    #[serde(default)]
    pub enabled: bool,
    pub group: String,
    pub current_node: Option<String>,
}

#[derive(Deserialize)]
struct HaResourceWire {
    vm_id: String,
    #[serde(default)]
    group: String,
    state: String,
    #[serde(default)]
    current_node: Option<String>,
    #[serde(default)]
    max_restart: u32,
}

impl From<HaResourceWire> for HaResource {
    fn from(w: HaResourceWire) -> Self {
        let state = w.state.to_lowercase();
        Self {
            resource_id: w.vm_id,
            resource_type: "vm".to_string(),
            priority: w.max_restart,
            enabled: state != "disabled",
            state,
            group: w.group,
            current_node: w.current_node,
        }
    }
}

/// HA group (view of the API's `ha::HaGroup`, which is keyed by name).
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(from = "HaGroupWire")]
pub struct HaGroup {
    pub id: String,
    pub name: String,
    pub priority: u32,
    pub max_restart: u32,
    pub max_relocate: u32,
    pub enabled: bool,
    pub comment: Option<String>,
    pub resources: Vec<HaResource>,
    #[serde(default)]
    pub vm_ids: Vec<String>,
    pub nodes: Vec<String>,
    pub state: String, // active, inactive, maintenance
    pub restricted: bool,
    pub nofailback: bool,
}

#[derive(Deserialize)]
struct HaGroupWire {
    name: String,
    #[serde(default)]
    nodes: Vec<String>,
    #[serde(default)]
    restricted: bool,
    #[serde(default)]
    no_failback: bool,
}

impl From<HaGroupWire> for HaGroup {
    fn from(w: HaGroupWire) -> Self {
        Self {
            id: w.name.clone(),
            name: w.name,
            priority: 0,
            max_restart: 0,
            max_relocate: 0,
            enabled: true,
            comment: None,
            resources: Vec::new(),
            vm_ids: Vec::new(),
            nodes: w.nodes,
            state: "active".to_string(),
            restricted: w.restricted,
            nofailback: w.no_failback,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct HaResourceAssignment {
    pub group_id: String,
    pub resource_id: String,
    pub resource_type: String,
    pub priority: u32,
    pub state: String,
}

// ============================================================================
// Migration Management Data Structures
// ============================================================================

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MigrationJob {
    pub job_id: String,
    pub resource_type: String, // vm, container
    pub resource_id: String,
    pub source_node: String,
    pub target_node: String,
    pub migration_type: String, // online, offline
    pub status: String,         // pending, running, completed, failed, cancelled
    pub progress: u32,          // 0-100
    pub start_time: chrono::DateTime<chrono::Utc>,
    pub end_time: Option<chrono::DateTime<chrono::Utc>>,
    pub error: Option<String>,
    pub bandwidth_limit: Option<u64>,
    pub timeout: u32,
    pub force: bool,
    pub with_local_disks: bool,
    pub estimated_duration: Option<u32>, // minutes
    pub transferred_bytes: u64,
    pub remaining_bytes: Option<u64>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BulkMigrationJob {
    pub job_id: String,
    pub target_node: String,
    pub resources: Vec<(String, String)>, // (type, id) pairs
    pub max_workers: u32,
    pub migration_type: String,
    pub status: String,
    pub start_time: chrono::DateTime<chrono::Utc>,
    pub end_time: Option<chrono::DateTime<chrono::Utc>>,
    pub completed_count: usize,
    pub failed_count: usize,
    pub total_count: usize,
}

// ============================================================================
// Helm Management Data Structures
// ============================================================================

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct HelmRepository {
    pub name: String,
    pub url: String,
    pub description: Option<String>,
    /// Set for repositories added through Horcrux (helm records no date).
    #[serde(default)]
    pub added_at: Option<String>,
    pub status: String,
    pub last_update: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AddHelmRepoRequest {
    pub name: String,
    pub url: String,
    pub username: Option<String>,
    pub password: Option<String>,
    pub force_update: Option<bool>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct HelmChart {
    pub name: String,
    pub version: String,
    pub app_version: Option<String>,
    pub description: String,
    pub repository: String,
    pub icon: Option<String>,
    pub keywords: Vec<String>,
    pub maintainers: Vec<HelmMaintainer>,
    pub created: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct HelmMaintainer {
    pub name: String,
    pub email: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct HelmRelease {
    pub name: String,
    pub namespace: String,
    pub revision: u32,
    pub status: String,
    pub chart: String,
    pub app_version: Option<String>,
    pub updated: String,
    pub description: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct HelmInstallRequest {
    pub name: String,
    pub chart: String,
    pub version: Option<String>,
    pub values: Option<serde_json::Value>,
    pub create_namespace: Option<bool>,
    pub wait: Option<bool>,
    pub timeout: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct HelmValues {
    pub values: serde_json::Value,
    pub computed_values: serde_json::Value,
    pub user_supplied_values: serde_json::Value,
}

/// Kubernetes ConfigMap (view of the API's `ConfigMapInfo`).
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(from = "KubernetesConfigMapWire")]
pub struct KubernetesConfigMap {
    pub name: String,
    pub namespace: String,
    pub data: std::collections::HashMap<String, String>,
    pub binary_data: Option<std::collections::HashMap<String, String>>,
    pub labels: std::collections::HashMap<String, String>,
    pub annotations: std::collections::HashMap<String, String>,
    pub age: String,
    pub created_at: Option<chrono::DateTime<chrono::Utc>>,
}

#[derive(Deserialize)]
struct KubernetesConfigMapWire {
    name: String,
    namespace: String,
    #[serde(default)]
    data: std::collections::HashMap<String, String>,
    #[serde(default)]
    binary_data_keys: Vec<String>,
    #[serde(default)]
    labels: std::collections::HashMap<String, String>,
    #[serde(default)]
    annotations: std::collections::HashMap<String, String>,
    #[serde(default)]
    created_at: Option<String>,
}

impl From<KubernetesConfigMapWire> for KubernetesConfigMap {
    fn from(w: KubernetesConfigMapWire) -> Self {
        Self {
            age: k8s_age(w.created_at.as_deref()),
            created_at: w
                .created_at
                .as_deref()
                .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
                .map(|t| t.with_timezone(&chrono::Utc)),
            binary_data: (!w.binary_data_keys.is_empty()).then(|| {
                w.binary_data_keys
                    .into_iter()
                    .map(|k| (k, String::new()))
                    .collect()
            }),
            name: w.name,
            namespace: w.namespace,
            data: w.data,
            labels: w.labels,
            annotations: w.annotations,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CreateConfigMapRequest {
    pub name: String,
    pub data: std::collections::HashMap<String, String>,
    pub binary_data: Option<std::collections::HashMap<String, String>>,
    pub labels: Option<std::collections::HashMap<String, String>>,
    pub annotations: Option<std::collections::HashMap<String, String>>,
}

/// Kubernetes Secret (view of the API's `SecretInfo`). The API never sends
/// secret values, only the key names: `data` maps each key to "".
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(from = "KubernetesSecretWire")]
pub struct KubernetesSecret {
    pub name: String,
    pub namespace: String,
    pub secret_type: Option<String>,
    pub data: std::collections::HashMap<String, String>,
    pub labels: Option<std::collections::HashMap<String, String>>,
    pub annotations: Option<std::collections::HashMap<String, String>>,
    pub age: String,
    pub created_at: Option<chrono::DateTime<chrono::Utc>>,
}

#[derive(Deserialize)]
struct KubernetesSecretWire {
    name: String,
    namespace: String,
    #[serde(default)]
    secret_type: Option<String>,
    #[serde(default)]
    data_keys: Vec<String>,
    #[serde(default)]
    labels: Option<std::collections::HashMap<String, String>>,
    #[serde(default)]
    annotations: Option<std::collections::HashMap<String, String>>,
    #[serde(default)]
    created_at: Option<String>,
}

impl From<KubernetesSecretWire> for KubernetesSecret {
    fn from(w: KubernetesSecretWire) -> Self {
        Self {
            age: k8s_age(w.created_at.as_deref()),
            created_at: w
                .created_at
                .as_deref()
                .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
                .map(|t| t.with_timezone(&chrono::Utc)),
            data: w
                .data_keys
                .into_iter()
                .map(|k| (k, String::new()))
                .collect(),
            name: w.name,
            namespace: w.namespace,
            secret_type: w.secret_type,
            labels: w.labels,
            annotations: w.annotations,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CreateSecretRequest {
    pub name: String,
    pub secret_type: String,
    pub data: std::collections::HashMap<String, String>,
    pub string_data: Option<std::collections::HashMap<String, String>>,
    pub labels: Option<std::collections::HashMap<String, String>>,
    pub annotations: Option<std::collections::HashMap<String, String>>,
}

// ============================================================================
// Helm Management APIs
// ============================================================================

/// Get Helm repositories
pub async fn get_helm_repositories() -> Result<Vec<HelmRepository>, ApiError> {
    fetch_json("/k8s/helm/repos").await
}

/// Add Helm repository
pub async fn add_helm_repository(request: AddHelmRepoRequest) -> Result<HelmRepository, ApiError> {
    post_json("/k8s/helm/repos", &request).await
}

/// Update Helm repository
pub async fn update_helm_repository(repo_name: &str) -> Result<(), ApiError> {
    post_empty(&format!("/k8s/helm/repos/{}/update", repo_name)).await
}

/// Remove Helm repository
pub async fn remove_helm_repository(repo_name: &str) -> Result<(), ApiError> {
    delete_json(&format!("/k8s/helm/repos/{}", repo_name)).await
}

/// Search Helm charts
pub async fn search_helm_charts(
    query: &str,
    repo: Option<&str>,
) -> Result<Vec<HelmChart>, ApiError> {
    let mut url = format!("/k8s/helm/charts?query={}", query);
    if let Some(repo) = repo {
        url = format!("{}&repo={}", url, repo);
    }
    fetch_json(&url).await
}

/// Get chart details
pub async fn get_helm_chart(repo: &str, chart: &str) -> Result<HelmChart, ApiError> {
    fetch_json(&format!("/k8s/helm/charts/{}/{}", repo, chart)).await
}

/// Get chart versions
pub async fn get_helm_chart_versions(repo: &str, chart: &str) -> Result<Vec<String>, ApiError> {
    fetch_json(&format!("/k8s/helm/charts/{}/{}/versions", repo, chart)).await
}

/// Get chart values
pub async fn get_helm_chart_values(
    repo: &str,
    chart: &str,
    version: Option<&str>,
) -> Result<serde_json::Value, ApiError> {
    let mut url = format!("/k8s/helm/charts/{}/{}/values", repo, chart);
    if let Some(version) = version {
        url = format!("{}?version={}", url, version);
    }
    fetch_json(&url).await
}

/// Get Helm releases
pub async fn get_helm_releases(
    cluster_id: &str,
    namespace: Option<&str>,
) -> Result<Vec<HelmRelease>, ApiError> {
    let mut url = format!("/k8s/clusters/{}/helm/releases", cluster_id);
    if let Some(namespace) = namespace {
        url = format!("{}?namespace={}", url, namespace);
    }
    fetch_json(&url).await
}

/// Get Helm release details
pub async fn get_helm_release(
    cluster_id: &str,
    namespace: &str,
    release_name: &str,
) -> Result<HelmRelease, ApiError> {
    fetch_json(&format!(
        "/k8s/clusters/{}/helm/releases/{}/{}",
        cluster_id, namespace, release_name
    ))
    .await
}

/// Install Helm chart
pub async fn install_helm_chart(
    cluster_id: &str,
    namespace: &str,
    request: HelmInstallRequest,
) -> Result<HelmRelease, ApiError> {
    post_json(
        &format!(
            "/k8s/clusters/{}/namespaces/{}/helm/install",
            cluster_id, namespace
        ),
        &request,
    )
    .await
}

/// Upgrade Helm release
pub async fn upgrade_helm_release(
    cluster_id: &str,
    namespace: &str,
    release_name: &str,
    request: HelmInstallRequest,
) -> Result<HelmRelease, ApiError> {
    post_json(
        &format!(
            "/k8s/clusters/{}/namespaces/{}/helm/releases/{}/upgrade",
            cluster_id, namespace, release_name
        ),
        &request,
    )
    .await
}

/// Uninstall Helm release
pub async fn uninstall_helm_release(
    cluster_id: &str,
    namespace: &str,
    release_name: &str,
) -> Result<(), ApiError> {
    delete_json(&format!(
        "/k8s/clusters/{}/namespaces/{}/helm/releases/{}",
        cluster_id, namespace, release_name
    ))
    .await
}

/// Get Helm release values
pub async fn get_helm_release_values(
    cluster_id: &str,
    namespace: &str,
    release_name: &str,
) -> Result<HelmValues, ApiError> {
    fetch_json(&format!(
        "/k8s/clusters/{}/namespaces/{}/helm/releases/{}/values",
        cluster_id, namespace, release_name
    ))
    .await
}

/// Get Helm release history
pub async fn get_helm_release_history(
    cluster_id: &str,
    namespace: &str,
    release_name: &str,
) -> Result<Vec<HelmRelease>, ApiError> {
    fetch_json(&format!(
        "/k8s/clusters/{}/namespaces/{}/helm/releases/{}/history",
        cluster_id, namespace, release_name
    ))
    .await
}

/// Rollback Helm release
pub async fn rollback_helm_release(
    cluster_id: &str,
    namespace: &str,
    release_name: &str,
    revision: u32,
) -> Result<HelmRelease, ApiError> {
    post_json(
        &format!(
            "/k8s/clusters/{}/namespaces/{}/helm/releases/{}/rollback",
            cluster_id, namespace, release_name
        ),
        &serde_json::json!({"revision": revision}),
    )
    .await
}

// ============================================================================
// Configuration Management APIs
// ============================================================================

/// Get ConfigMaps in a namespace
pub async fn get_configmaps(
    cluster_id: &str,
    namespace: &str,
) -> Result<Vec<KubernetesConfigMap>, ApiError> {
    fetch_json(&format!(
        "/k8s/clusters/{}/namespaces/{}/configmaps",
        cluster_id, namespace
    ))
    .await
}

/// Get ConfigMap details
pub async fn get_configmap(
    cluster_id: &str,
    namespace: &str,
    configmap_name: &str,
) -> Result<KubernetesConfigMap, ApiError> {
    fetch_json(&format!(
        "/k8s/clusters/{}/namespaces/{}/configmaps/{}",
        cluster_id, namespace, configmap_name
    ))
    .await
}

/// Create ConfigMap
pub async fn create_configmap(
    cluster_id: &str,
    namespace: &str,
    request: CreateConfigMapRequest,
) -> Result<KubernetesConfigMap, ApiError> {
    post_json(
        &format!(
            "/k8s/clusters/{}/namespaces/{}/configmaps",
            cluster_id, namespace
        ),
        &request,
    )
    .await
}

/// Update ConfigMap
pub async fn update_configmap(
    cluster_id: &str,
    namespace: &str,
    configmap_name: &str,
    request: CreateConfigMapRequest,
) -> Result<KubernetesConfigMap, ApiError> {
    post_json(
        &format!(
            "/k8s/clusters/{}/namespaces/{}/configmaps/{}",
            cluster_id, namespace, configmap_name
        ),
        &request,
    )
    .await
}

/// Delete ConfigMap
pub async fn delete_configmap(
    cluster_id: &str,
    namespace: &str,
    configmap_name: &str,
) -> Result<(), ApiError> {
    delete_json(&format!(
        "/k8s/clusters/{}/namespaces/{}/configmaps/{}",
        cluster_id, namespace, configmap_name
    ))
    .await
}

/// Get Secrets in a namespace
pub async fn get_secrets(
    cluster_id: &str,
    namespace: &str,
) -> Result<Vec<KubernetesSecret>, ApiError> {
    fetch_json(&format!(
        "/k8s/clusters/{}/namespaces/{}/secrets",
        cluster_id, namespace
    ))
    .await
}

/// Get Secret details
pub async fn get_secret(
    cluster_id: &str,
    namespace: &str,
    secret_name: &str,
) -> Result<KubernetesSecret, ApiError> {
    fetch_json(&format!(
        "/k8s/clusters/{}/namespaces/{}/secrets/{}",
        cluster_id, namespace, secret_name
    ))
    .await
}

/// Create Secret
pub async fn create_secret(
    cluster_id: &str,
    namespace: &str,
    request: CreateSecretRequest,
) -> Result<KubernetesSecret, ApiError> {
    post_json(
        &format!(
            "/k8s/clusters/{}/namespaces/{}/secrets",
            cluster_id, namespace
        ),
        &request,
    )
    .await
}

/// Update Secret
pub async fn update_secret(
    cluster_id: &str,
    namespace: &str,
    secret_name: &str,
    request: CreateSecretRequest,
) -> Result<KubernetesSecret, ApiError> {
    post_json(
        &format!(
            "/k8s/clusters/{}/namespaces/{}/secrets/{}",
            cluster_id, namespace, secret_name
        ),
        &request,
    )
    .await
}

/// Delete Secret
pub async fn delete_secret(
    cluster_id: &str,
    namespace: &str,
    secret_name: &str,
) -> Result<(), ApiError> {
    delete_json(&format!(
        "/k8s/clusters/{}/namespaces/{}/secrets/{}",
        cluster_id, namespace, secret_name
    ))
    .await
}

// ============================================================================
// Kubernetes API Aliases (for consistency with page imports)
// ============================================================================

/// Get ConfigMaps in a namespace (alias)
pub async fn get_kubernetes_configmaps(
    cluster_id: &str,
    namespace: Option<&str>,
) -> Result<Vec<KubernetesConfigMap>, ApiError> {
    get_configmaps(cluster_id, namespace.unwrap_or("default")).await
}

/// Create ConfigMap (alias)
pub async fn create_kubernetes_configmap(
    cluster_id: &str,
    namespace: &str,
    request: CreateConfigMapRequest,
) -> Result<KubernetesConfigMap, ApiError> {
    create_configmap(cluster_id, namespace, request).await
}

/// Update ConfigMap (alias)
pub async fn update_kubernetes_configmap(
    cluster_id: &str,
    namespace: &str,
    configmap_name: &str,
    request: CreateConfigMapRequest,
) -> Result<KubernetesConfigMap, ApiError> {
    update_configmap(cluster_id, namespace, configmap_name, request).await
}

/// Delete ConfigMap (alias)
pub async fn delete_kubernetes_configmap(
    cluster_id: &str,
    namespace: &str,
    configmap_name: &str,
) -> Result<(), ApiError> {
    delete_configmap(cluster_id, namespace, configmap_name).await
}

/// Get Secrets in a namespace (alias)
pub async fn get_kubernetes_secrets(
    cluster_id: &str,
    namespace: Option<&str>,
) -> Result<Vec<KubernetesSecret>, ApiError> {
    get_secrets(cluster_id, namespace.unwrap_or("default")).await
}

/// Create Secret (alias)
pub async fn create_kubernetes_secret(
    cluster_id: &str,
    namespace: &str,
    request: CreateSecretRequest,
) -> Result<KubernetesSecret, ApiError> {
    create_secret(cluster_id, namespace, request).await
}

/// Update Secret (alias)
pub async fn update_kubernetes_secret(
    cluster_id: &str,
    namespace: &str,
    secret_name: &str,
    request: CreateSecretRequest,
) -> Result<KubernetesSecret, ApiError> {
    update_secret(cluster_id, namespace, secret_name, request).await
}

/// Delete Secret (alias)
pub async fn delete_kubernetes_secret(
    cluster_id: &str,
    namespace: &str,
    secret_name: &str,
) -> Result<(), ApiError> {
    delete_secret(cluster_id, namespace, secret_name).await
}

// =============================================================================
// Backup & restore: types and calls live in api/backup.rs (lane D)
// =============================================================================
pub mod backup;
pub mod ceph;
pub mod dashboards;
pub mod libvirt;
pub mod metric_servers;
pub mod ovf;
pub mod passthrough;
pub mod platform;
pub mod proxmox;
pub mod remote_play;
pub mod s3;
pub mod san;
pub mod sdn;
pub mod sdn_zones;
pub mod vm_devices;

/// Snapshot-schedule retention (used by the snapshot pages).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RetentionPolicy {
    pub keep_hourly: Option<u32>,
    pub keep_daily: Option<u32>,
    pub keep_weekly: Option<u32>,
    pub keep_monthly: Option<u32>,
    pub keep_yearly: Option<u32>,
    pub max_age_days: Option<u32>,
}

/// VM snapshot as shown in the UI (view of the API's
/// `vm::snapshot::VmSnapshot`).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(from = "VmSnapshotWire")]
pub struct VmSnapshot {
    pub id: String,
    pub vm_id: String,
    pub name: String,
    pub description: Option<String>,
    pub parent_id: Option<String>,
    /// Unix seconds (shown in the browser's zone by `utils::Time`).
    pub created_at: i64,
    pub memory_included: bool,
    /// What the snapshot holds on its own: its saved RAM/device state
    /// (qcow2 internal snapshots share their disk clusters with the image).
    pub state_bytes: u64,
    pub children: Vec<String>,
    /// A rollback also puts the VM's settings (CPUs, memory, hardware)
    /// back; false = a snapshot from before that: disks only.
    pub settings_saved: bool,
}

impl VmSnapshot {
    /// The Size column: the saved VM state, or "disk only".
    pub fn size_label(&self) -> String {
        if self.state_bytes == 0 {
            return "disk only".to_string();
        }
        let b = self.state_bytes as f64;
        if b >= 1024.0 * 1024.0 * 1024.0 {
            format!("{:.1} GB RAM state", b / (1024.0 * 1024.0 * 1024.0))
        } else if b >= 1024.0 * 1024.0 {
            format!("{:.1} MB RAM state", b / (1024.0 * 1024.0))
        } else {
            format!("{:.1} KB RAM state", b / 1024.0)
        }
    }
}

#[derive(Deserialize)]
struct VmSnapshotWire {
    id: String,
    vm_id: String,
    name: String,
    #[serde(default)]
    description: Option<String>,
    created_at: i64,
    #[serde(default)]
    parent_snapshot: Option<String>,
    #[serde(default)]
    memory_snapshot: Option<String>,
    #[serde(default)]
    memory_included: bool,
    #[serde(default)]
    vm_state: String,
    #[serde(default)]
    vm_state_bytes: u64,
    #[serde(default)]
    settings_saved: bool,
}

impl From<VmSnapshotWire> for VmSnapshot {
    fn from(w: VmSnapshotWire) -> Self {
        // Snapshots taken before the API reported `memory_included`: a live
        // (`Running`) snapshot was a savevm with RAM. (Their disk
        // `size_bytes` was the whole image file, not the snapshot, so it is
        // not shown as the snapshot's size.)
        let memory = w.memory_included || w.memory_snapshot.is_some() || w.vm_state == "Running";
        Self {
            id: w.id,
            vm_id: w.vm_id,
            name: w.name,
            description: w.description,
            parent_id: w.parent_snapshot,
            created_at: w.created_at,
            memory_included: memory,
            state_bytes: w.vm_state_bytes,
            children: Vec::new(),
            settings_saved: w.settings_saved,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateSnapshotRequest {
    pub name: String,
    pub description: Option<String>,
    pub include_memory: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RestoreSnapshotRequest {
    pub restore_memory: Option<bool>,
    /// None = the server's default (restore the saved settings when there are some).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub restore_settings: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SnapshotTreeNode {
    pub snapshot: VmSnapshot,
    pub children: Vec<SnapshotTreeNode>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SnapshotSchedule {
    pub id: String,
    pub vm_id: String,
    pub name: String,
    pub description: Option<String>,
    pub schedule: String, // Cron expression
    pub retention_policy: RetentionPolicy,
    pub include_memory: bool,
    pub enabled: bool,
    pub created_at: String,
    pub last_run: Option<String>,
    pub next_run: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateSnapshotScheduleRequest {
    pub vm_id: String,
    pub name: String,
    pub description: Option<String>,
    pub schedule: String,
    pub retention_policy: RetentionPolicy,
    pub include_memory: bool,
    pub enabled: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SnapshotQuota {
    pub id: String,
    pub name: String,
    pub description: Option<String>,
    pub quota_type: QuotaType,
    pub limit_value: u64,
    pub storage_path: String,
    pub cleanup_policy: CleanupPolicy,
    pub enabled: bool,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[allow(clippy::enum_variant_names)]
pub enum QuotaType {
    MaxCount,
    MaxSize,
    MaxAge,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum CleanupPolicy {
    OldestFirst,
    LargestFirst,
    Manual,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateSnapshotQuotaRequest {
    pub name: String,
    pub description: Option<String>,
    pub quota_type: QuotaType,
    pub limit_value: u64,
    pub storage_path: String,
    pub cleanup_policy: CleanupPolicy,
    pub enabled: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QuotaUsage {
    pub quota_id: String,
    pub current_size_bytes: u64,
    pub current_count: u32,
    pub max_size_bytes: u64,
    pub max_count: Option<u32>,
    pub usage_percent: f32,
    pub is_warning: bool,
    pub is_exceeded: bool,
    #[serde(default)]
    pub snapshots: Vec<serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QuotaSummary {
    pub total_quotas: u64,
    pub exceeded_quotas: u64,
    pub warning_quotas: u64,
    pub healthy_quotas: u64,
    pub total_size_bytes: u64,
    pub total_max_bytes: u64,
    pub overall_usage_percent: f32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EnforceQuotaRequest {
    pub snapshot_ids: Vec<String>,
}

/// Template as the Templates page shows it, built from the API's
/// `template::Template` (`created` unix time, `disk_path`, memory/cpus).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(from = "TemplateWire")]
pub struct VmTemplate {
    pub id: String,
    pub name: String,
    pub description: Option<String>,
    pub source_vm_id: String,
    pub created_at: String,
    pub config: serde_json::Value,
    /// Space the template disk takes on storage (bytes).
    pub size_bytes: u64,
    /// The disk's virtual (guest-visible) size (bytes).
    pub virtual_size_bytes: u64,
    pub storage_location: String,
}

#[derive(Deserialize)]
struct TemplateWire {
    #[serde(default)]
    disk_size_bytes: u64,
    #[serde(default)]
    virtual_size_bytes: u64,
    id: String,
    name: String,
    #[serde(default)]
    description: Option<String>,
    source_vm_id: String,
    #[serde(default)]
    created: i64,
    #[serde(default)]
    disk_path: String,
    #[serde(default)]
    storage_type: String,
    #[serde(default)]
    memory: u64,
    #[serde(default)]
    cpus: u32,
    #[serde(default)]
    os_type: serde_json::Value,
}

impl From<TemplateWire> for VmTemplate {
    fn from(w: TemplateWire) -> Self {
        Self {
            id: w.id,
            name: w.name,
            description: w.description,
            source_vm_id: w.source_vm_id,
            created_at: crate::utils::format_unix_secs(w.created),
            config: serde_json::json!({
                "memory": w.memory,
                "cpus": w.cpus,
                "os_type": w.os_type,
                "storage_type": w.storage_type,
            }),
            size_bytes: w.disk_size_bytes,
            virtual_size_bytes: w.virtual_size_bytes,
            storage_location: w.disk_path,
        }
    }
}

/// Body of POST /api/templates (the API names the source VM `vm_id`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateTemplateRequest {
    pub name: String,
    pub description: Option<String>,
    #[serde(rename = "vm_id", alias = "source_vm_id")]
    pub source_vm_id: String,
}

// Duplicate VM Snapshot function removed - using first definition

/// Get snapshot details
pub async fn get_vm_snapshot(vm_id: &str, snapshot_id: &str) -> Result<VmSnapshot, ApiError> {
    fetch_json(&format!("/vms/{}/snapshots/{}", vm_id, snapshot_id)).await
}

/// Create a new VM snapshot
pub async fn create_vm_snapshot(
    vm_id: &str,
    request: CreateSnapshotRequest,
) -> Result<VmSnapshot, ApiError> {
    post_json(&format!("/vms/{}/snapshots", vm_id), &request).await
}

/// Delete a VM snapshot
pub async fn delete_vm_snapshot(vm_id: &str, snapshot_id: &str) -> Result<(), ApiError> {
    delete_json(&format!("/vms/{}/snapshots/{}", vm_id, snapshot_id)).await
}

/// Restore a VM snapshot
pub async fn restore_vm_snapshot(
    vm_id: &str,
    snapshot_id: &str,
    request: RestoreSnapshotRequest,
) -> Result<RestoreOutcome, ApiError> {
    post_json(
        &format!("/vms/{}/snapshots/{}/restore", vm_id, snapshot_id),
        &request,
    )
    .await
}

/// Get snapshot tree for a VM
pub async fn get_vm_snapshot_tree(vm_id: &str) -> Result<Vec<SnapshotTreeNode>, ApiError> {
    fetch_json(&format!("/vms/{}/snapshots/tree", vm_id)).await
}

// Snapshot Schedule API Functions
/// List all snapshot schedules
pub async fn get_snapshot_schedules() -> Result<Vec<SnapshotSchedule>, ApiError> {
    fetch_json("/snapshot-schedules").await
}

/// Get snapshot schedule details
pub async fn get_snapshot_schedule(id: &str) -> Result<SnapshotSchedule, ApiError> {
    fetch_json(&format!("/snapshot-schedules/{}", id)).await
}

/// Create a new snapshot schedule
pub async fn create_snapshot_schedule(
    request: CreateSnapshotScheduleRequest,
) -> Result<SnapshotSchedule, ApiError> {
    post_json("/snapshot-schedules", &request).await
}

/// Update a snapshot schedule
pub async fn update_snapshot_schedule(
    id: &str,
    request: CreateSnapshotScheduleRequest,
) -> Result<SnapshotSchedule, ApiError> {
    put_json(&format!("/snapshot-schedules/{}", id), &request).await
}

/// Delete a snapshot schedule
pub async fn delete_snapshot_schedule(id: &str) -> Result<(), ApiError> {
    delete_json(&format!("/snapshot-schedules/{}", id)).await
}

// Snapshot Quota API Functions
/// List all snapshot quotas
pub async fn get_snapshot_quotas() -> Result<Vec<SnapshotQuota>, ApiError> {
    fetch_json("/snapshot-quotas").await
}

/// Get snapshot quota details
pub async fn get_snapshot_quota(id: &str) -> Result<SnapshotQuota, ApiError> {
    fetch_json(&format!("/snapshot-quotas/{}", id)).await
}

/// Create a new snapshot quota
pub async fn create_snapshot_quota(
    request: CreateSnapshotQuotaRequest,
) -> Result<SnapshotQuota, ApiError> {
    post_json("/snapshot-quotas", &request).await
}

/// Update a snapshot quota
pub async fn update_snapshot_quota(
    id: &str,
    request: CreateSnapshotQuotaRequest,
) -> Result<SnapshotQuota, ApiError> {
    put_json(&format!("/snapshot-quotas/{}", id), &request).await
}

/// Delete a snapshot quota
pub async fn delete_snapshot_quota(id: &str) -> Result<(), ApiError> {
    delete_json(&format!("/snapshot-quotas/{}", id)).await
}

/// Get snapshot quota usage
pub async fn get_snapshot_quota_usage(id: &str) -> Result<QuotaUsage, ApiError> {
    fetch_json(&format!("/snapshot-quotas/{}/usage", id)).await
}

/// Get snapshot quota summary
pub async fn get_snapshot_quota_summary() -> Result<QuotaSummary, ApiError> {
    fetch_json("/snapshot-quotas/summary").await
}

/// Enforce snapshot quota
pub async fn enforce_snapshot_quota(
    id: &str,
    request: EnforceQuotaRequest,
) -> Result<(), ApiError> {
    post_json(&format!("/snapshot-quotas/{}/enforce", id), &request).await
}

// Template API Functions
/// List all templates
pub async fn get_templates() -> Result<Vec<VmTemplate>, ApiError> {
    fetch_json("/templates").await
}

/// Get template details
pub async fn get_template(id: &str) -> Result<VmTemplate, ApiError> {
    fetch_json(&format!("/templates/{}", id)).await
}

/// Create a new template
pub async fn create_template(request: CreateTemplateRequest) -> Result<VmTemplate, ApiError> {
    post_json("/templates", &request).await
}

/// Delete a template
pub async fn delete_template(id: &str) -> Result<(), ApiError> {
    delete_json(&format!("/templates/{}", id)).await
}

/// Id for a new VM made by cloning a template: the same `vm-<unix time>`
/// scheme as Create VM (a VM clone gets one from the API).
pub fn new_vm_id() -> String {
    format!("vm-{}", chrono::Utc::now().timestamp())
}

/// Body of POST /api/templates/:id/clone (the API's template::CloneRequest).
/// `mode` is "full" (independent copy) or "linked" (qcow2 overlay on the
/// template disk); anything else is sent as "full".
pub fn clone_template_body(name: &str, mode: &str) -> serde_json::Value {
    let mode = if mode == "linked" { "linked" } else { "full" };
    serde_json::json!({
        "new_vm_id": new_vm_id(),
        "new_vm_name": name.trim(),
        "clone_type": mode,
        "storage_pool": null,
        "cloudinit_config": null,
    })
}

/// Clone a template into a new VM; returns the API's clone response.
pub async fn clone_template(
    id: &str,
    name: String,
    mode: &str,
) -> Result<serde_json::Value, ApiError> {
    post_json(
        &format!("/templates/{}/clone", id),
        &clone_template_body(&name, mode),
    )
    .await
}

/// The id the next clone gets when none is chosen (`GET /api/vms/next-id`).
pub async fn next_vm_id_hint() -> Result<String, ApiError> {
    let v: serde_json::Value = fetch_json("/vms/next-id").await?;
    Ok(v["id"].as_str().unwrap_or_default().to_string())
}

/// Clone a VM (POST /api/vms/:id/clone); returns the new VM. `mode` is
/// "full" or "linked"; the API picks the next free id (`vm-104`).
pub async fn clone_vm(
    vm_id: &str,
    name: &str,
    mode: &str,
    start: bool,
) -> Result<horcrux_common::VmConfig, ApiError> {
    post_json(
        &format!("/vms/{}/clone", vm_id),
        &clone_vm_body(name, mode, start),
    )
    .await
}

/// Body of POST /api/vms/:id/clone.
pub fn clone_vm_body(name: &str, mode: &str, start: bool) -> serde_json::Value {
    serde_json::json!({"name": name.trim(), "mode": mode, "start": start})
}

/// Clone a VM with its file disks placed in storage pool `storage`
/// (`None` = the node's VM storage directory), from its current state or
/// from snapshot `snapshot` (id).
pub async fn clone_vm_to(
    vm_id: &str,
    name: &str,
    mode: &str,
    start: bool,
    storage: Option<&str>,
    snapshot: Option<&str>,
    new_id: Option<&str>,
) -> Result<horcrux_common::VmConfig, ApiError> {
    let mut body = clone_vm_body(name, mode, start);
    // Empty = the API picks the next free number.
    if let Some(i) = new_id.map(str::trim).filter(|i| !i.is_empty()) {
        body["id"] = serde_json::Value::String(i.to_string());
    }
    if let Some(s) = storage.filter(|s| !s.is_empty()) {
        body["storage"] = serde_json::Value::String(s.to_string());
    }
    // Clone > Snapshot: the VM as it was at that snapshot (always full).
    if let Some(s) = snapshot.filter(|s| !s.is_empty()) {
        body["snapshot"] = serde_json::Value::String(s.to_string());
        body["mode"] = serde_json::Value::String("full".to_string());
    }
    post_json(&format!("/vms/{}/clone", vm_id), &body).await
}

// =============================================================================
// High Availability & Clustering API
// =============================================================================

// Duplicate removed - using the first ClusterNode definition

/// Body of `POST /api/cluster/nodes/:name`. Only the address is required;
/// the server fills in the rest (architecture defaults to "unknown").
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AddNodeRequest {
    pub address: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub architecture: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub priority: Option<u32>,
}

/// `GET /api/cluster/architecture` exactly as horcrux-api sends it
/// (`cluster::ArchitectureSummary`). This is the original, documented
/// contract (openapi.yaml, CLI); the UI previously expected an invented
/// `{total_nodes, online_nodes, total_vms, architectures, load_balance_mode}`
/// shape and failed with "missing field `total_nodes`".
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ClusterArchitecture {
    pub x86_64_nodes: u32,
    pub aarch64_nodes: u32,
    pub other_nodes: u32,
    pub is_mixed: bool,
}

impl ClusterArchitecture {
    pub fn total_nodes(&self) -> u32 {
        self.x86_64_nodes + self.aarch64_nodes + self.other_nodes
    }
}

/// Body of `POST /api/cluster/find-node`; the response is the chosen
/// node's name as a bare JSON string.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FindNodeRequest {
    pub architecture: String,
    pub memory_mb: u64,
    pub cpu_cores: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub min_priority: Option<u32>,
}

// Removed duplicate HA/Migration structs - using first definitions

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateHaResourceRequest {
    pub vm_id: String,
    pub priority: u32,
    pub group_id: Option<String>,
    pub failover_domain: Vec<String>,
    pub auto_failover: bool,
    pub max_restart_attempts: u32,
    pub restart_policy_delay: u32,
}

/// HA overview (view of `GET /api/ha/status`).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(from = "HaStatusWire")]
pub struct HaStatus {
    pub cluster_status: HaClusterStatus,
    pub resources: Vec<HaResourceStatus>,
    pub last_failover: Option<String>,
    pub total_failovers: u32,
}

#[derive(Deserialize)]
struct HaStatusWire {
    #[serde(default)]
    migrating: usize,
    #[serde(default)]
    total_failovers: u32,
    #[serde(default)]
    last_failover: Option<String>,
    #[serde(default)]
    resources: Vec<HaStatusResourceWire>,
}

#[derive(Deserialize)]
struct HaStatusResourceWire {
    vm_id: String,
    state: String,
    #[serde(default)]
    current_node: Option<String>,
    #[serde(default)]
    preferred_node: Option<String>,
    #[serde(default)]
    restart_count: u32,
}

impl From<HaStatusWire> for HaStatus {
    fn from(w: HaStatusWire) -> Self {
        let resources: Vec<HaResourceStatus> = w
            .resources
            .into_iter()
            .map(|r| {
                let (status, health) = match r.state.as_str() {
                    "Started" => (HaResourceState::Running, HealthCheckStatus::Healthy),
                    "Stopped" | "Disabled" => {
                        (HaResourceState::Stopped, HealthCheckStatus::Unknown)
                    }
                    "Migrating" => (HaResourceState::Migrating, HealthCheckStatus::Warning),
                    "Error" => (HaResourceState::Failed, HealthCheckStatus::Critical),
                    _ => (HaResourceState::Unknown, HealthCheckStatus::Unknown),
                };
                HaResourceStatus {
                    vm_id: r.vm_id,
                    current_node: r.current_node.unwrap_or_else(|| "-".to_string()),
                    desired_node: r.preferred_node,
                    status,
                    health_check: health,
                    last_migration: None,
                    restart_count: r.restart_count,
                }
            })
            .collect();
        let failed = resources
            .iter()
            .any(|r| matches!(r.status, HaResourceState::Failed));
        Self {
            cluster_status: if failed {
                HaClusterStatus::Failed
            } else if w.migrating > 0 {
                HaClusterStatus::Degraded
            } else {
                HaClusterStatus::Active
            },
            resources,
            last_failover: w.last_failover,
            total_failovers: w.total_failovers,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum HaClusterStatus {
    Active,
    Degraded,
    Failed,
    Maintenance,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HaResourceStatus {
    pub vm_id: String,
    pub current_node: String,
    pub desired_node: Option<String>,
    pub status: HaResourceState,
    pub health_check: HealthCheckStatus,
    pub last_migration: Option<String>,
    pub restart_count: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum HaResourceState {
    Running,
    Stopped,
    Migrating,
    Failed,
    Unknown,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum HealthCheckStatus {
    Healthy,
    Warning,
    Critical,
    Unknown,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MigrationRequest {
    pub target_node: String,
    pub migration_type: Option<String>,
    pub bandwidth_limit: Option<u64>,
    pub force: Option<bool>,
}

// Cluster Management API Functions (duplicate get_cluster_nodes removed)

/// Add a new node to the cluster (server replies 201 with no body).
pub async fn add_cluster_node(name: &str, request: &AddNodeRequest) -> Result<(), ApiError> {
    post_json_no_response(&format!("/cluster/nodes/{}", name), request).await
}

/// Get cluster architecture information
pub async fn get_cluster_architecture() -> Result<ClusterArchitecture, ApiError> {
    fetch_json("/cluster/architecture").await
}

/// Find the best node for a VM; returns the node name.
pub async fn find_best_node_for_vm(request: &FindNodeRequest) -> Result<String, ApiError> {
    post_json("/cluster/find-node", request).await
}

// HA Management API Functions
/// List all HA resources
pub async fn get_ha_resources() -> Result<Vec<HaResource>, ApiError> {
    fetch_json("/ha/resources").await
}

/// Add a VM to HA management
pub async fn add_ha_resource(request: CreateHaResourceRequest) -> Result<(), ApiError> {
    post_json_no_response(
        "/ha/resources",
        &serde_json::json!({
            "vm_id": request.vm_id,
            "group": request.group_id.unwrap_or_default(),
            "priority": request.priority,
        }),
    )
    .await
}

/// Remove a VM from HA management
pub async fn remove_ha_resource(vm_id: &str) -> Result<(), ApiError> {
    delete_json(&format!("/ha/resources/{}", vm_id)).await
}

/// Get HA cluster status
pub async fn get_ha_status() -> Result<HaStatus, ApiError> {
    fetch_json("/ha/status").await
}

/// List all HA groups
pub async fn get_ha_groups() -> Result<Vec<HaGroup>, ApiError> {
    fetch_json("/ha/groups").await
}

/// Create a new HA group
pub async fn create_ha_group(group: HaGroup) -> Result<HaGroup, ApiError> {
    post_json_no_response(
        "/ha/groups",
        &serde_json::json!({
            "name": group.name,
            "nodes": group.nodes,
            "restricted": group.restricted,
            "no_failback": group.nofailback,
        }),
    )
    .await?;
    Ok(group)
}

// Migration API Functions
/// Start VM migration
pub async fn migrate_vm(vm_id: &str, request: MigrationRequest) -> Result<MigrationJob, ApiError> {
    post_json(&format!("/migrate/{}", vm_id), &request).await
}

/// One row of `GET /api/cluster/nodes/:name/migration-targets`: a candidate
/// node for a guest running on `:name`, its CPU group and, when live migration
/// is blocked (AMD<->Intel, older x86-64 level), the reason.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MigrationTarget {
    pub node: String,
    pub group: String,
    pub live_migration_allowed: bool,
    #[serde(default)]
    pub reason: Option<String>,
}

/// Live-migration verdict per target node for a guest running on `source`.
pub async fn get_migration_targets(source: &str) -> Result<Vec<MigrationTarget>, ApiError> {
    fetch_json(&format!("/cluster/nodes/{}/migration-targets", source)).await
}

/// Option-label suffix for a target in the migrate dialog ("" when live
/// migration is allowed or the node is unknown).
pub fn migration_target_note(targets: &[MigrationTarget], node: &str) -> String {
    targets
        .iter()
        .find(|t| t.node == node)
        .map(|t| match (&t.live_migration_allowed, &t.reason) {
            (false, Some(r)) => format!(" - offline only: {}", r),
            (false, None) => " - offline only".to_string(),
            _ => format!(" - {}", t.group),
        })
        .unwrap_or_default()
}

/// Get migration status
pub async fn get_migration_status(vm_id: &str) -> Result<MigrationJob, ApiError> {
    fetch_json(&format!("/migrate/{}/status", vm_id)).await
}

// Additional HA Management API Functions for the UI components
/// Update an existing HA group
pub async fn update_ha_group(group: HaGroup) -> Result<HaGroup, ApiError> {
    let url = resolve_api_url(&format!("/ha/groups/{}", group.name));
    let body = serde_json::json!({
        "nodes": group.nodes,
        "restricted": group.restricted,
        "no_failback": group.nofailback,
    });
    let response = with_auth(reqwasm::http::Request::put(&url))
        .header("Content-Type", "application/json")
        .body(body.to_string())
        .send()
        .await
        .map_err(|e| ApiError {
            message: e.to_string(),
        })?;
    if response.ok() {
        Ok(group)
    } else {
        Err(http_error(response).await)
    }
}

/// Delete an HA group
pub async fn delete_ha_group(group_id: String) -> Result<(), ApiError> {
    delete_json(&format!("/ha/groups/{}", group_id)).await
}

/// Assign resource to HA group
pub async fn assign_resource_to_ha_group(assignment: HaResourceAssignment) -> Result<(), ApiError> {
    post_json_no_response(
        &format!("/ha/groups/{}/resources", assignment.group_id),
        &serde_json::json!({
            "resource_id": assignment.resource_id,
            "priority": assignment.priority,
        }),
    )
    .await
}

// Migration Management API Functions for the UI components
/// Get all migration jobs
pub async fn get_migration_jobs() -> Result<Vec<MigrationJob>, ApiError> {
    fetch_json("/migration/jobs").await
}

/// Create migration job
pub async fn create_migration_job(job: MigrationJob) -> Result<MigrationJob, ApiError> {
    post_json("/migration/jobs", &job).await
}

/// Cancel migration job
pub async fn cancel_migration_job(job_id: String) -> Result<(), ApiError> {
    delete_json(&format!("/migration/jobs/{}", job_id)).await
}

/// Create bulk migration job
pub async fn create_bulk_migration_job(
    job: BulkMigrationJob,
) -> Result<BulkMigrationJob, ApiError> {
    post_json("/migration/bulk", &job).await
}

// ============================================================================
// Monitoring & Alerting Data Structures
// ============================================================================

/// An alert rule exactly as `GET /api/alerts/rules` returns it
/// (horcrux-api `alerts::rules::AlertRule`).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct AlertRule {
    pub id: String,
    pub name: String,
    pub description: String,
    /// info / warning / critical
    pub severity: String,
    pub enabled: bool,
    pub condition: AlertCondition,
}

/// horcrux-api `alerts::rules::AlertCondition`.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct AlertCondition {
    /// cpu_usage / memory_usage / disk_usage / disk_io / network_io /
    /// node_load / vm_count (see [`ALERT_METRIC_TYPES`])
    pub metric_type: String,
    /// greaterthan / lessthan / equal / notequal (see [`ALERT_OPERATORS`])
    pub operator: String,
    pub threshold: f64,
    /// Which node / VM / container ids it applies to: `*`, `vm-*`, `vm-100`
    pub target_pattern: String,
    /// How long the condition must hold before the alert fires
    pub duration_seconds: u64,
}

/// (value, label) of every metric type the API evaluates.
pub const ALERT_METRIC_TYPES: &[(&str, &str)] = &[
    ("cpu_usage", "CPU usage %"),
    ("memory_usage", "Memory usage %"),
    ("disk_usage", "Disk usage % (node data directory)"),
    ("disk_io", "Disk I/O (bytes/s, VMs and containers)"),
    ("network_io", "Network I/O (bytes/s, VMs and containers)"),
    ("node_load", "Node load average (1 min)"),
    ("vm_count", "VM count"),
];

/// (value, symbol) of every comparison operator the API accepts.
pub const ALERT_OPERATORS: &[(&str, &str)] = &[
    ("greaterthan", ">"),
    ("lessthan", "<"),
    ("equal", "=="),
    ("notequal", "!="),
];

/// Human label of a metric type value (falls back to the raw value).
pub fn alert_metric_label(metric_type: &str) -> &str {
    ALERT_METRIC_TYPES
        .iter()
        .find(|(v, _)| *v == metric_type)
        .map(|(_, l)| *l)
        .unwrap_or(metric_type)
}

/// Symbol of an operator value (falls back to the raw value).
pub fn alert_operator_symbol(operator: &str) -> &str {
    ALERT_OPERATORS
        .iter()
        .find(|(v, _)| *v == operator)
        .map(|(_, s)| *s)
        .unwrap_or(operator)
}

/// A fired alert exactly as `GET /api/alerts/active` and
/// `GET /api/alerts/history` return it (horcrux-api `alerts::Alert`).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ActiveAlert {
    pub id: String,
    pub rule_id: String,
    pub rule_name: String,
    /// info / warning / critical
    pub severity: String,
    /// firing / resolved / acknowledged
    pub status: String,
    pub message: String,
    /// The node, VM or container id the alert is about
    pub target: String,
    pub metric_value: f64,
    pub threshold: f64,
    /// Unix seconds
    pub fired_at: i64,
    pub resolved_at: Option<i64>,
    pub acknowledged_at: Option<i64>,
    pub acknowledged_by: Option<String>,
}

/// Format unix seconds in the browser's zone and clock style.
pub fn format_unix_time(ts: i64) -> String {
    crate::utils::format_local(ts)
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct NotificationChannel {
    pub id: String,
    pub name: String,
    pub description: Option<String>,
    pub channel_type: String, // email, slack, teams, discord, pagerduty, webhook
    pub enabled: bool,
    pub config: NotificationChannelConfig,
    pub created_at: chrono::DateTime<chrono::Utc>,
    pub last_used: Option<chrono::DateTime<chrono::Utc>>,
    pub success_count: u32,
    pub failure_count: u32,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum NotificationChannelConfig {
    Email {
        address: String,
        smtp_server: String,
        smtp_port: u16,
        username: String,
        password: String,
        use_tls: bool,
    },
    Slack {
        webhook_url: String,
        channel: Option<String>,
        username: Option<String>,
        icon_emoji: Option<String>,
    },
    Teams {
        webhook_url: String,
    },
    Discord {
        webhook_url: String,
        username: Option<String>,
        avatar_url: Option<String>,
    },
    PagerDuty {
        integration_key: String,
        #[serde(default)]
        routing_key: String,
        severity: String,
    },
    Webhook {
        url: String,
        method: String,
        headers: std::collections::HashMap<String, String>,
        auth: Option<WebhookAuth>,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum WebhookAuth {
    BasicAuth { username: String, password: String },
    BearerToken { token: String },
    ApiKey { key: String, header: String },
}

// ============================================================================
// Metrics & Query Management Data Structures
// ============================================================================

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct MetricDefinition {
    pub name: String,
    pub description: String,
    pub metric_type: String, // counter, gauge, histogram, summary
    pub labels: Vec<String>,
    pub unit: Option<String>,
    pub help: String,
    pub scrape_interval: String,
    pub retention: String,
    pub cardinality: u64,
    pub last_scraped: String,
    pub source: String,   // prometheus, node_exporter, custom, etc.
    pub category: String, // system, application, network, storage
}

// Metrics API Functions

pub async fn get_alert_rules() -> Result<Vec<AlertRule>, ApiError> {
    fetch_json("/alerts/rules").await
}

/// `POST /api/alerts/rules` answers 201 with no body.
pub async fn create_alert_rule(rule: AlertRule) -> Result<(), ApiError> {
    post_json_no_response("/alerts/rules", &rule).await
}

pub async fn update_alert_rule(rule: AlertRule) -> Result<AlertRule, ApiError> {
    put_json(&format!("/alerts/rules/{}", rule.id), &rule).await
}

pub async fn delete_alert_rule(rule_id: String) -> Result<(), ApiError> {
    delete_json(&format!("/alerts/rules/{}", rule_id)).await
}

pub async fn toggle_alert_rule(rule_id: String, enabled: bool) -> Result<AlertRule, ApiError> {
    put_json(
        &format!("/alerts/rules/{}/toggle", rule_id),
        &serde_json::json!({"enabled": enabled}),
    )
    .await
}

/// Reply of `POST /api/alerts/rules/:id/test`.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct AlertRuleTestResult {
    /// Enabled notification channels the test alert was sent to
    pub channels: usize,
    pub delivered: usize,
    pub failed: usize,
}

/// Fired alerts, newest first (`GET /api/alerts/history`).
pub async fn get_alert_history(limit: usize) -> Result<Vec<ActiveAlert>, ApiError> {
    fetch_json(&format!("/alerts/history?limit={}", limit)).await
}

pub async fn get_notification_channels() -> Result<Vec<NotificationChannel>, ApiError> {
    fetch_json("/notifications/channels").await
}

/// An event webhook as `GET /api/webhooks` returns it: the configuration
/// (secret and header values masked) plus its delivery counters.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct WebhookConfig {
    pub id: String,
    pub name: String,
    pub url: String,
    #[serde(default)]
    pub headers: std::collections::HashMap<String, String>,
    pub events: Vec<WebhookEventName>,
    pub enabled: bool,
    #[serde(default)]
    pub secret: Option<String>,
    #[serde(default)]
    pub retry_count: u32,
    #[serde(default)]
    pub timeout_seconds: u64,
    #[serde(default)]
    pub last_triggered: Option<chrono::DateTime<chrono::Utc>>,
    #[serde(default)]
    pub success_count: u64,
    #[serde(default)]
    pub failure_count: u64,
}

/// A webhook event subscription: a built-in event (`"vm_started"`) or a
/// custom one (`{"custom": "name"}`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum WebhookEventName {
    Builtin(String),
    Custom { custom: String },
}

impl WebhookEventName {
    pub fn label(&self) -> String {
        match self {
            WebhookEventName::Builtin(s) => s.clone(),
            WebhookEventName::Custom { custom } => format!("custom:{custom}"),
        }
    }
}

// (Duplicate alert/notification functions removed - already defined above)
pub async fn delete_notification_channel(channel_id: String) -> Result<(), ApiError> {
    delete_json(&format!("/notifications/channels/{}", channel_id)).await
}

/// Test notification channel
pub async fn test_notification_channel(channel_id: String) -> Result<(), ApiError> {
    post_json(&format!("/notifications/channels/{}/test", channel_id), &()).await
}

/// Send a test alert for a rule to every enabled notification channel.
pub async fn test_alert_rule(rule_id: String) -> Result<AlertRuleTestResult, ApiError> {
    post_json(&format!("/alerts/rules/{}/test", rule_id), &()).await
}

/// Acknowledge a firing alert (`POST /api/alerts/:rule_id/:target/acknowledge`).
pub async fn acknowledge_alert(alert: &ActiveAlert, user: &str) -> Result<(), ApiError> {
    post_json_no_response(
        &format!(
            "/alerts/{}/{}/acknowledge",
            urlencoding::encode(&alert.rule_id),
            urlencoding::encode(&alert.target)
        ),
        &serde_json::json!({ "user": user }),
    )
    .await
}

/// A running silence (`GET /api/alerts/silences`).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct AlertSilence {
    pub rule_id: String,
    pub target: String,
    /// Unix seconds the silence ends
    pub until: i64,
    pub created_at: i64,
    pub created_by: String,
    #[serde(default)]
    pub comment: String,
}

pub async fn get_alert_silences() -> Result<Vec<AlertSilence>, ApiError> {
    fetch_json("/alerts/silences").await
}

/// Mute an active alert's rule/target (`POST /api/alerts/:id/silence`).
pub async fn silence_alert(
    alert_id: &str,
    minutes: u64,
    comment: &str,
) -> Result<AlertSilence, ApiError> {
    post_json(
        &format!("/alerts/{}/silence", urlencoding::encode(alert_id)),
        &serde_json::json!({ "minutes": minutes, "comment": comment }),
    )
    .await
}

pub async fn unsilence_alert(alert_id: &str) -> Result<(), ApiError> {
    delete_json(&format!(
        "/alerts/{}/silence",
        urlencoding::encode(alert_id)
    ))
    .await
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct AlertPreviewTarget {
    pub target: String,
    pub value: f64,
    pub holds: bool,
}

/// `POST /api/alerts/preview`: what a not-yet-saved condition would do now.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct AlertPreview {
    pub targets: Vec<AlertPreviewTarget>,
    pub would_fire: usize,
    pub duration_seconds: u64,
    pub channels: usize,
    pub note: Option<String>,
}

pub async fn preview_alert_condition(c: &AlertCondition) -> Result<AlertPreview, ApiError> {
    post_json("/alerts/preview", c).await
}

/// Create notification channel
pub async fn create_notification_channel(
    channel: NotificationChannel,
) -> Result<NotificationChannel, ApiError> {
    post_json("/notifications/channels", &channel).await
}

/// Update notification channel
pub async fn update_notification_channel(
    channel_id: &str,
    channel: NotificationChannel,
) -> Result<NotificationChannel, ApiError> {
    put_json(&format!("/notifications/channels/{}", channel_id), &channel).await
}

/// Get webhook configurations
pub async fn get_webhook_configs() -> Result<Vec<WebhookConfig>, ApiError> {
    fetch_json("/webhooks").await
}

/// Query metrics
pub async fn query_metrics(query: MetricQuery) -> Result<MetricResult, ApiError> {
    post_json("/metrics/query", &query).await
}

/// Get available metrics
pub async fn get_available_metrics() -> Result<Vec<MetricDefinition>, ApiError> {
    fetch_json("/metrics/definitions").await
}

// ============================================================================
// System Configuration Data Structures
// ============================================================================

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SystemConfiguration {
    pub hostname: String,
    pub domain: Option<String>,
    pub timezone: String,
    pub locale: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct SystemConfigOptions {
    pub timezones: Vec<String>,
    pub locales: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct NetworkInterface {
    pub name: String,
    pub method: String, // dhcp, static, manual
    pub address: Option<String>,
    pub netmask: Option<String>,
    pub gateway: Option<String>,
    pub mtu: Option<u16>,
    pub auto: bool,
    pub bridge: Option<String>,
    pub bridge_ports: Option<Vec<String>>,
    pub vlan_id: Option<u16>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DnsConfiguration {
    pub servers: Vec<String>,
    pub search_domains: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct NtpConfiguration {
    pub servers: Vec<String>,
    pub timezone: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SystemHealth {
    pub hostname: String,
    pub uptime: u64,
    pub load_average: [f64; 3],
    pub memory_usage: MemoryUsage,
    pub disk_usage: Vec<DiskUsage>,
    pub network_stats: Vec<NetworkStats>,
    pub system_info: SystemInfo,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MemoryUsage {
    pub total: u64,
    pub used: u64,
    pub free: u64,
    pub available: u64,
    pub buffers: u64,
    pub cached: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DiskUsage {
    pub device: String,
    pub mount_point: String,
    pub total: u64,
    pub used: u64,
    pub available: u64,
    pub filesystem: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct NetworkStats {
    pub interface: String,
    pub rx_bytes: u64,
    pub tx_bytes: u64,
    pub rx_packets: u64,
    pub tx_packets: u64,
    pub rx_errors: u64,
    pub tx_errors: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SystemInfo {
    pub kernel_version: String,
    pub arch: String,
    pub cpu_model: String,
    pub cpu_cores: u32,
    pub total_memory: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ServiceStatus {
    pub name: String,
    pub status: String, // active, inactive, failed, unknown
    pub enabled: bool,
    pub description: String,
    pub pid: Option<u32>,
    pub memory_usage: Option<u64>,
    pub cpu_usage: Option<f64>,
}

// Removing duplicates - using extended versions below

// System Configuration API Functions
/// Get system configuration
pub async fn get_system_configuration() -> Result<SystemConfiguration, ApiError> {
    fetch_json("/system/config").await
}

/// Time zones and locales the node itself offers (its current ones included)
pub async fn get_system_config_options() -> Result<SystemConfigOptions, ApiError> {
    fetch_json("/system/config/options").await
}

/// Update system configuration
pub async fn update_system_configuration(config: SystemConfiguration) -> Result<(), ApiError> {
    post_json("/system/config", &config).await
}

/// One container runtime as probed live on the node.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct ContainerRuntimeProbe {
    pub runtime: String,
    pub label: String,
    pub compiled: bool,
    pub available: bool,
    pub version: Option<String>,
    pub reason: Option<String>,
    pub message: Option<String>,
    pub hint: Option<String>,
}

/// GET /api/containers/runtimes: what works, the default, slider bounds.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct ContainerRuntimes {
    pub runtimes: Vec<ContainerRuntimeProbe>,
    pub default: Option<String>,
    pub host: HostCapabilities,
    #[serde(default)]
    pub lxc_disk_available_gb: u64,
}

pub async fn get_container_runtimes(refresh: bool) -> Result<ContainerRuntimes, ApiError> {
    fetch_json(if refresh {
        "/containers/runtimes?refresh=1"
    } else {
        "/containers/runtimes"
    })
    .await
}

/// Get network interfaces
pub async fn get_network_interfaces() -> Result<Vec<NetworkInterface>, ApiError> {
    fetch_json("/system/network/interfaces").await
}

/// Update network interface
pub async fn update_network_interface(interface: NetworkInterface) -> Result<(), ApiError> {
    post_json(
        &format!("/system/network/interfaces/{}", interface.name),
        &interface,
    )
    .await
}

/// Get DNS configuration
pub async fn get_dns_configuration() -> Result<DnsConfiguration, ApiError> {
    fetch_json("/system/network/dns").await
}

/// Update DNS configuration
pub async fn update_dns_configuration(config: DnsConfiguration) -> Result<(), ApiError> {
    post_json("/system/network/dns", &config).await
}

/// Get NTP configuration
pub async fn get_ntp_configuration() -> Result<NtpConfiguration, ApiError> {
    fetch_json("/system/time/ntp").await
}

/// Update NTP configuration
pub async fn update_ntp_configuration(config: NtpConfiguration) -> Result<(), ApiError> {
    post_json("/system/time/ntp", &config).await
}

/// Get system health
pub async fn get_system_health() -> Result<SystemHealth, ApiError> {
    fetch_json("/system/health").await
}

/// Host memory headroom (`GET /api/nodes/memory`): committed guest RAM vs host RAM, ARC, zram, PSI, warnings.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct MemoryHeadroom {
    pub ram_total_mb: u64,
    pub ram_available_mb: u64,
    pub guests_committed_mb: u64,
    pub guests_running: usize,
    #[serde(default)]
    pub guests_used_mb: Option<u64>,
    #[serde(default)]
    pub ram_free_mb: Option<u64>,
    #[serde(default)]
    pub page_cache_mb: Option<u64>,
    pub arc_size_mb: Option<u64>,
    #[serde(default)]
    pub arc_min_mb: Option<u64>,
    pub arc_max_mb: Option<u64>,
    pub arc_unbounded: bool,
    pub zram_total_mb: u64,
    pub zram_used_mb: u64,
    pub disk_swap_mb: u64,
    pub psi_some_avg10: Option<f64>,
    pub psi_full_avg10: Option<f64>,
    pub headroom_mb: i64,
    pub overcommitted: bool,
    pub warnings: Vec<String>,
}

impl MemoryHeadroom {
    /// guests / programs / cache / free (see `horcrux_common::memory`): the one place the UI says what is used.
    pub fn split(&self) -> horcrux_common::memory::MemSplit {
        horcrux_common::memory::split(horcrux_common::memory::MemInput {
            total_mb: self.ram_total_mb,
            available_mb: self.ram_available_mb,
            free_mb: self.ram_free_mb,
            arc_size_mb: self.arc_size_mb,
            arc_min_mb: self.arc_min_mb.unwrap_or(0),
            page_cache_mb: self.page_cache_mb,
            guests_mb: self.guests_used_mb.unwrap_or(self.guests_committed_mb),
            refused: false,
        })
    }

    /// "17.9 GiB of 62.0 GiB in use (guests 12.0, programs 5.9) - 12.2 GiB cache, 31.9 GiB free - Nothing is short"
    pub fn summary(&self) -> String {
        use horcrux_common::memory::{fmt_gib, gib, verdict};
        let s = self.split();
        format!(
            "{} of {} in use (guests {:.1}, programs {:.1}); {} cache can be given back, {} free. {}",
            fmt_gib(s.guests_mb + s.programs_mb),
            fmt_gib(s.total_mb),
            gib(s.guests_mb),
            gib(s.programs_mb),
            fmt_gib(s.cache_mb),
            fmt_gib(s.free_mb),
            verdict(&s)
        )
    }
}

pub async fn get_memory_headroom() -> Result<MemoryHeadroom, ApiError> {
    fetch_json("/nodes/memory").await
}

/// Get services status
pub async fn get_services_status() -> Result<Vec<ServiceStatus>, ApiError> {
    fetch_json("/system/services").await
}

/// Control service (start, stop, restart, enable, disable)
pub async fn control_service(service_name: &str, action: &str) -> Result<(), ApiError> {
    post_json(
        &format!("/system/services/{}/{}", service_name, action),
        &(),
    )
    .await
}

// Removing old get_system_logs - using the extended version with filters below

/// A background task the server started (see the Tasks page).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TaskRef {
    pub upid: String,
    #[serde(default)]
    pub pending: Option<usize>,
}

/// Package names can contain `/` and `+` (`app-editors/vim`); keep them in one path segment.
fn enc_segment(s: &str) -> String {
    s.replace('%', "%25")
        .replace('/', "%2F")
        .replace('+', "%2B")
        .replace(' ', "%20")
}

/// Search packages
pub async fn search_packages(query: &str) -> Result<Vec<PackageInfo>, ApiError> {
    fetch_json(&format!("/system/packages/search?q={}", enc_segment(query))).await
}

/// Install package
pub async fn install_package(package_name: &str) -> Result<TaskRef, ApiError> {
    post_json(
        &format!("/system/packages/{}/install", enc_segment(package_name)),
        &(),
    )
    .await
}

/// Remove package
pub async fn remove_package(package_name: &str) -> Result<TaskRef, ApiError> {
    post_json(
        &format!("/system/packages/{}/remove", enc_segment(package_name)),
        &(),
    )
    .await
}

/// Update package database
pub async fn update_package_database() -> Result<TaskRef, ApiError> {
    post_json("/system/packages/update", &()).await
}

// ============================================================================
// System Management Extensions for Logs, Package Manager, and Diagnostics
// ============================================================================

/// Filters of the system log page (the API's query parameters).
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct LogFilters {
    pub level: Option<String>,
    pub service: Option<String>,
    pub search: Option<String>,
    pub limit: Option<u32>,
    /// Absolute (`2026-11-25 10:00`) or relative (`1h`) start / end.
    pub since: Option<String>,
    pub until: Option<String>,
    /// Minimum priority 0 (emerg) .. 7 (debug).
    pub priority: Option<u8>,
    pub unit: Option<String>,
    /// SYSLOG_IDENTIFIER; `*` is a wildcard.
    pub identifier: Option<String>,
    pub kernel: bool,
    /// `0` current boot, `-1` previous, or a boot id.
    pub boot: Option<String>,
    pub node: Option<String>,
}

impl LogFilters {
    /// `a=b&c=d` (percent-encoded), without a leading `?`.
    pub fn query(&self) -> String {
        let enc = |s: &str| urlencoding::encode(s).into_owned();
        let mut p: Vec<String> = Vec::new();
        let mut add = |k: &str, v: &Option<String>| {
            if let Some(v) = v.as_deref().map(str::trim).filter(|v| !v.is_empty()) {
                p.push(format!("{k}={}", enc(v)));
            }
        };
        add("level", &self.level);
        add("service", &self.service);
        add("search", &self.search);
        add("since", &self.since);
        add("until", &self.until);
        add("unit", &self.unit);
        add("identifier", &self.identifier);
        add("boot", &self.boot);
        add("node", &self.node);
        if let Some(l) = self.limit {
            p.push(format!("limit={l}"));
        }
        if let Some(l) = self.priority {
            p.push(format!("priority={l}"));
        }
        if self.kernel {
            p.push("kernel=true".into());
        }
        p.join("&")
    }
}

/// Get system logs with extended filtering
pub async fn get_system_logs(filters: LogFilters) -> Result<Vec<LogEntry>, ApiError> {
    let q = filters.query();
    fetch_json(&if q.is_empty() {
        "/system/logs".to_string()
    } else {
        format!("/system/logs?{q}")
    })
    .await
}

/// Clear system logs
pub async fn clear_system_logs() -> Result<(), ApiError> {
    delete_json("/system/logs").await
}

/// Export system logs
pub async fn export_system_logs(filters: LogFilters, format: String) -> Result<String, ApiError> {
    let q = filters.query();
    let mut url = format!("/system/logs/export?format={format}");
    if !q.is_empty() {
        url.push('&');
        url.push_str(&q);
    }
    fetch_text(&url).await
}

fn node_query(node: Option<&str>) -> String {
    match node.map(str::trim).filter(|n| !n.is_empty()) {
        Some(n) => format!("?node={}", urlencoding::encode(n)),
        None => String::new(),
    }
}

/// One boot of a node (`GET /api/system/logs/boots`).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct LogBoot {
    pub index: i64,
    pub boot_id: String,
    #[serde(default)]
    pub first_us: Option<i64>,
    #[serde(default)]
    pub last_us: Option<i64>,
    #[serde(default)]
    pub first_entry: Option<String>,
    #[serde(default)]
    pub last_entry: Option<String>,
    #[serde(default)]
    pub source: String,
}

pub async fn get_log_boots(node: Option<&str>) -> Result<Vec<LogBoot>, ApiError> {
    fetch_json(&format!("/system/logs/boots{}", node_query(node))).await
}

/// Units / services to choose from (`GET /api/system/logs/units`).
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct LogUnits {
    pub kind: String,
    pub units: Vec<String>,
}

pub async fn get_log_units(node: Option<&str>) -> Result<LogUnits, ApiError> {
    fetch_json(&format!("/system/logs/units{}", node_query(node))).await
}

/// Which log source a node has and what it cannot give.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct LogInfo {
    pub node: String,
    pub source: String,
    #[serde(default)]
    pub file: Option<String>,
    #[serde(default)]
    pub limitations: Vec<String>,
    pub max_lines: usize,
    pub default_lines: usize,
    pub follow_idle_secs: u64,
    pub follow_max_secs: u64,
}

pub async fn get_log_info(node: Option<&str>) -> Result<LogInfo, ApiError> {
    fetch_json(&format!("/system/logs/info{}", node_query(node))).await
}

pub async fn get_log_settings() -> Result<horcrux_common::system_logs::LogSettings, ApiError> {
    fetch_json("/system/logs/settings").await
}

pub async fn put_log_settings(
    s: &horcrux_common::system_logs::LogSettings,
) -> Result<horcrux_common::system_logs::LogSettings, ApiError> {
    put_json("/system/logs/settings", s).await
}

/// Single-use ticket for the live log WebSocket.
pub async fn get_log_stream_ticket() -> Result<WsTicketResponse, ApiError> {
    post_json("/system/logs/stream/ticket", &()).await
}

// Package Manager Extensions
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PackageInfo {
    pub name: String,
    pub description: String,
    pub status: String, // installed, upgradeable, not-installed
    pub installed_version: Option<String>,
    pub available_version: Option<String>,
    pub size: Option<u64>,
    /// Why the package may not be removed here (base system / Horcrux).
    #[serde(default)]
    pub remove_blocker: Option<String>,
}

/// Get installed packages
pub async fn get_installed_packages() -> Result<Vec<PackageInfo>, ApiError> {
    fetch_json("/system/packages").await
}

/// Upgrade package
pub async fn upgrade_package(package_name: &str) -> Result<TaskRef, ApiError> {
    post_json(
        &format!("/system/packages/{}/upgrade", enc_segment(package_name)),
        &(),
    )
    .await
}

/// Upgrade all packages
pub async fn upgrade_all_packages() -> Result<TaskRef, ApiError> {
    post_json("/system/packages/upgrade-all", &()).await
}

/// Bulk install packages
pub async fn bulk_install_packages(package_names: Vec<String>) -> Result<TaskRef, ApiError> {
    post_json("/system/packages/bulk-install", &package_names).await
}

// Diagnostics System
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SystemDiagnostics {
    pub overall_health_score: f64,
    pub critical_issues_count: u32,
    pub warning_count: u32,
    pub last_check_time: String,
    pub performance_metrics: PerformanceMetrics,
    pub security_status: SecurityStatus,
    pub available_tests: Vec<DiagnosticTest>,
    pub system_issues: Vec<SystemIssue>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PerformanceMetrics {
    pub cpu_score: f64,
    pub memory_score: f64,
    pub disk_score: f64,
    pub network_score: f64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SecurityStatus {
    pub score: f64,
    pub vulnerability_count: u32,
    pub compliance_level: f64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DiagnosticTest {
    pub name: String,
    pub category: String,
    pub description: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DiagnosticTestResult {
    pub passed: bool,
    pub message: String,
    pub duration_ms: u64,
    pub error_details: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SystemIssue {
    pub severity: String,
    pub category: String,
    pub description: String,
    pub recommendation: Option<String>,
}

/// Get system diagnostics
pub async fn get_system_diagnostics() -> Result<SystemDiagnostics, ApiError> {
    fetch_json("/system/diagnostics").await
}

/// Run diagnostic test
pub async fn run_diagnostic_test(test_name: &str) -> Result<DiagnosticTestResult, ApiError> {
    post_json(&format!("/system/diagnostics/tests/{}", test_name), &()).await
}

/// Run all diagnostic tests
pub async fn run_all_diagnostic_tests(
) -> Result<std::collections::HashMap<String, DiagnosticTestResult>, ApiError> {
    post_json("/system/diagnostics/tests/run-all", &()).await
}

/// Generate diagnostic report
pub async fn generate_diagnostic_report(format: &str) -> Result<String, ApiError> {
    fetch_text(&format!("/system/diagnostics/report?format={}", format)).await
}

/// One system log entry: journald or syslog file, newest first from the list.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct LogEntry {
    pub timestamp: String,
    pub level: String,
    pub service: Option<String>,
    pub message: String,
    pub details: Option<String>,
    #[serde(default)]
    pub ts_us: Option<i64>,
    /// 0 (emerg) .. 7 (debug).
    #[serde(default)]
    pub priority: Option<u8>,
    #[serde(default)]
    pub priority_name: Option<String>,
    /// The log file carries no priority; it was guessed from the text.
    #[serde(default)]
    pub priority_inferred: bool,
    #[serde(default)]
    pub unit: Option<String>,
    #[serde(default)]
    pub identifier: Option<String>,
    #[serde(default)]
    pub pid: Option<u32>,
    #[serde(default)]
    pub boot_id: Option<String>,
    #[serde(default)]
    pub hostname: Option<String>,
    #[serde(default)]
    pub kernel: bool,
    #[serde(default)]
    pub node: Option<String>,
}

// ============================================================================
// Custom Dashboard System Data Structures
// ============================================================================

// ============================================================================
// Custom Dashboard System API Functions
// ============================================================================

// ============================================================================
// Audit log (mirrors horcrux-api `api::audit_view` and the main router's
// /audit/security-events, /audit/failed-logins, /audit/brute-force)
// ============================================================================

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AuditEvent {
    pub timestamp: String,
    pub event_type: String,
    pub severity: String,
    pub user: Option<String>,
    pub source_ip: Option<String>,
    pub resource: Option<String>,
    pub action: String,
    pub result: String,
    pub details: Option<String>,
    pub session_id: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct AuditQuery {
    pub event_type: String,
    pub user: String,
    pub severity: String,
    pub result: String,
    pub search: String,
    pub limit: usize,
    pub offset: usize,
}

impl AuditQuery {
    /// `a=b&c=d` for the non-empty fields.
    pub fn to_query(&self) -> String {
        let mut p: Vec<String> = Vec::new();
        for (k, v) in [
            ("event_type", &self.event_type),
            ("user", &self.user),
            ("severity", &self.severity),
            ("result", &self.result),
            ("search", &self.search),
        ] {
            if !v.is_empty() && v != "all" {
                p.push(format!("{}={}", k, urlencoding::encode(v)));
            }
        }
        if self.limit > 0 {
            p.push(format!("limit={}", self.limit));
        }
        if self.offset > 0 {
            p.push(format!("offset={}", self.offset));
        }
        p.join("&")
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AuditPage {
    pub total: usize,
    pub events: Vec<AuditEvent>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AuditFilterOptions {
    pub event_types: Vec<String>,
    pub users: Vec<String>,
    pub severities: Vec<String>,
    pub results: Vec<String>,
    pub source_ips: Vec<String>,
}

pub async fn search_audit(q: &AuditQuery) -> Result<AuditPage, ApiError> {
    fetch_json(&format!("/audit/search?{}", q.to_query())).await
}

pub async fn get_audit_filter_options() -> Result<AuditFilterOptions, ApiError> {
    fetch_json("/audit/filter-options").await
}

/// The export as text (CSV or JSON) with the same filters.
pub async fn export_audit(q: &AuditQuery, format: &str) -> Result<String, ApiError> {
    fetch_text(&format!("/audit/export?format={}&{}", format, q.to_query())).await
}

pub async fn get_audit_security_events() -> Result<Vec<AuditEvent>, ApiError> {
    fetch_json("/audit/security-events?limit=200").await
}

pub async fn get_audit_failed_logins() -> Result<Vec<AuditEvent>, ApiError> {
    fetch_json("/audit/failed-logins?limit=200").await
}

/// Users with at least 5 failed logins in the last 10 minutes.
pub async fn get_audit_brute_force() -> Result<Vec<String>, ApiError> {
    fetch_json("/audit/brute-force").await
}

// Forensics API Functions

// ============================================================================
// MFA Management Data Structures
// ============================================================================

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MfaStatus {
    pub enabled: bool,
    pub methods: Vec<MfaMethod>,
    pub backup_codes_remaining: u32,
    pub last_verified: Option<String>,
    pub trusted_devices: Vec<TrustedDevice>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MfaMethod {
    pub id: String,
    pub method_type: String,
    pub name: String,
    pub enabled: bool,
    pub registered_at: String,
    pub last_used: Option<String>,
    pub is_primary: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TotpSetup {
    #[serde(default)]
    pub setup_id: String,
    pub secret: String,
    pub qr_code_url: String,
    #[serde(default)]
    pub backup_codes: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TrustedDevice {
    pub id: String,
    pub name: String,
    pub device_type: String,
    pub browser: String,
    pub os: String,
    pub ip_address: String,
    pub location: Option<String>,
    pub trusted_at: String,
    pub expires_at: String,
    pub last_used: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MfaEnforcementPolicy {
    pub global_enforcement: bool,
    pub grace_period_days: u32,
    pub required_for_roles: Vec<String>,
    pub allowed_methods: Vec<String>,
    pub require_backup_codes: bool,
    pub max_trusted_devices: u32,
    pub trusted_device_expiry_days: u32,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct UserMfaStatus {
    pub user_id: String,
    pub username: String,
    pub email: String,
    pub mfa_enabled: bool,
    pub methods_count: u32,
    pub last_mfa_activity: Option<String>,
    pub enforcement_status: String,
}

// MFA API Functions
pub async fn get_mfa_status() -> Result<MfaStatus, ApiError> {
    fetch_json("/auth/mfa/status").await
}

pub async fn initiate_totp_setup() -> Result<TotpSetup, ApiError> {
    post_json("/auth/mfa/totp/setup", &()).await
}

/// Confirm a TOTP setup; returns new recovery codes (empty if the user
/// already had some).
pub async fn verify_totp_setup(
    setup_id: String,
    code: String,
    name: String,
) -> Result<Vec<String>, ApiError> {
    let v: serde_json::Value = post_json(
        "/auth/mfa/totp/verify",
        &serde_json::json!({"setup_id": setup_id, "code": code, "name": name}),
    )
    .await?;
    Ok(codes_of(&v))
}

fn codes_of(v: &serde_json::Value) -> Vec<String> {
    v["recovery_codes"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|x| x.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

/// Register a security key / passkey: server options -> browser ceremony ->
/// server verification. Returns new recovery codes (if any).
pub async fn register_webauthn_credential(name: String) -> Result<Vec<String>, ApiError> {
    let start: serde_json::Value = post_json(
        "/auth/mfa/webauthn/register",
        &serde_json::json!({"name": name}),
    )
    .await?;
    let credential = crate::webauthn::create(&start["publicKey"]).await?;
    let v: serde_json::Value = post_json(
        "/auth/mfa/webauthn/register/finish",
        &serde_json::json!({"challenge_id": start["challenge_id"], "credential": credential, "name": name}),
    )
    .await?;
    Ok(codes_of(&v))
}

pub async fn regenerate_mfa_backup_codes() -> Result<Vec<String>, ApiError> {
    post_json("/auth/mfa/backup-codes/regenerate", &()).await
}

/// Remove a second factor; confirm with a current code or the password.
pub async fn disable_mfa(method_id: String, verification_code: String) -> Result<(), ApiError> {
    let body = if verification_code.chars().all(|c| c.is_ascii_digit())
        || verification_code.contains('-')
    {
        serde_json::json!({"code": verification_code})
    } else {
        serde_json::json!({"password": verification_code})
    };
    post_json_no_response(&format!("/auth/mfa/methods/{}/disable", method_id), &body).await
}

pub async fn get_mfa_enforcement_policy() -> Result<MfaEnforcementPolicy, ApiError> {
    fetch_json("/auth/mfa/policy").await
}

pub async fn update_mfa_enforcement_policy(policy: MfaEnforcementPolicy) -> Result<(), ApiError> {
    put_json("/auth/mfa/policy", &policy).await
}

pub async fn get_users_mfa_status() -> Result<Vec<UserMfaStatus>, ApiError> {
    fetch_json("/auth/mfa/users").await
}

pub async fn reset_user_mfa(user_id: String) -> Result<(), ApiError> {
    post_json(&format!("/auth/mfa/users/{}/reset", user_id), &()).await
}

pub async fn enforce_user_mfa(user_id: String) -> Result<(), ApiError> {
    post_json(&format!("/auth/mfa/users/{}/enforce", user_id), &()).await
}

// =============================================================================
// Storage Management API
// =============================================================================

// Storage Pool Info (for volume management)
/// Storage pool as the Storage page shows it. The API returns
/// `storage::StoragePool` (`storage_type`, sizes in GB, `enabled`), which
/// this used to fail to deserialize ("missing field `pool_type`"), so the
/// page broke as soon as one pool existed.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(from = "StoragePoolWire")]
pub struct StoragePoolInfo {
    pub id: String,
    pub name: String,
    pub pool_type: String,
    pub total_bytes: u64,
    pub used_bytes: u64,
    pub available_bytes: u64,
    pub status: String,
    pub path: Option<String>,
    /// What the pool's space comes from (`zfs:<zpool>`, `<fstype>:<device>`);
    /// pools with the same backing share their free space.
    pub backing: Option<String>,
}

/// Capacity of all pools with every shared filesystem / zpool counted once:
/// (total, used, available) bytes. Pools on one backing report the same free
/// space, so the group's size is its largest pool (a dataset with a quota is
/// a part of it); pools without a known backing count on their own.
pub fn storage_totals(pools: &[StoragePoolInfo]) -> (u64, u64, u64) {
    let mut groups: std::collections::BTreeMap<String, (u64, u64)> = Default::default();
    for (i, p) in pools.iter().enumerate() {
        let key = p.backing.clone().unwrap_or_else(|| format!("pool#{i}"));
        let e = groups.entry(key).or_insert((0, 0));
        e.0 = e.0.max(p.total_bytes);
        e.1 = e.1.max(p.available_bytes);
    }
    let total: u64 = groups.values().map(|g| g.0).sum();
    let avail: u64 = groups.values().map(|g| g.1.min(g.0)).sum();
    (total, total - avail, avail)
}

#[derive(Deserialize)]
struct StoragePoolWire {
    id: String,
    name: String,
    storage_type: String,
    #[serde(default)]
    path: Option<String>,
    /// GB
    #[serde(default)]
    available: u64,
    /// GB
    #[serde(default)]
    total: u64,
    #[serde(default = "default_true")]
    enabled: bool,
    #[serde(default)]
    backing: Option<String>,
}

fn default_true() -> bool {
    true
}

impl From<StoragePoolWire> for StoragePoolInfo {
    fn from(w: StoragePoolWire) -> Self {
        const GB: u64 = 1024 * 1024 * 1024;
        Self {
            id: w.id,
            name: w.name,
            pool_type: w.storage_type,
            total_bytes: w.total * GB,
            used_bytes: w.total.saturating_sub(w.available) * GB,
            available_bytes: w.available * GB,
            status: if w.enabled { "active" } else { "disabled" }.to_string(),
            path: w.path,
            backing: w.backing,
        }
    }
}

// Disk Management Types
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiskInfo {
    pub id: String,
    pub name: String,
    pub path: String,
    pub size_bytes: u64,
    pub used_bytes: u64,
    pub model: String,
    pub serial: String,
    pub disk_type: String,
    pub interface: String,
    pub partitions: Vec<PartitionInfo>,
    pub smart_status: String,
    pub temperature: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PartitionInfo {
    pub id: String,
    pub name: String,
    pub path: String,
    pub size_bytes: u64,
    pub used_bytes: u64,
    pub filesystem: String,
    pub mount_point: Option<String>,
    pub label: Option<String>,
}

// SMART Monitoring Types
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SmartDiskInfo {
    pub id: String,
    pub name: String,
    pub path: String,
    pub model: String,
    pub serial: String,
    pub firmware: String,
    pub capacity_bytes: u64,
    pub disk_type: String,
    pub interface: String,
    pub smart_enabled: bool,
    pub smart_status: SmartStatus,
    pub temperature: Option<u32>,
    pub power_on_hours: Option<u64>,
    pub power_cycle_count: Option<u64>,
    pub attributes: Vec<SmartAttribute>,
    pub last_test: Option<SmartTestResult>,
    pub health_score: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub enum SmartStatus {
    Healthy,
    Warning,
    Critical,
    Unknown,
}

impl SmartStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            SmartStatus::Healthy => "healthy",
            SmartStatus::Warning => "warning",
            SmartStatus::Critical => "critical",
            SmartStatus::Unknown => "unknown",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SmartAttribute {
    pub id: u8,
    pub name: String,
    pub value: u64,
    pub worst: u64,
    pub threshold: u64,
    pub raw_value: String,
    pub status: String,
    pub description: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SmartTestResult {
    pub test_type: String,
    pub status: String,
    pub started_at: String,
    pub completed_at: Option<String>,
    pub lifetime_hours: u64,
    pub error_count: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SmartAlert {
    pub id: String,
    pub disk_id: String,
    pub disk_name: String,
    pub alert_type: String,
    pub severity: String,
    pub message: String,
    pub attribute_id: Option<u8>,
    pub attribute_name: Option<String>,
    pub created_at: String,
    pub acknowledged: bool,
}

// Disk Management API
pub async fn get_disk_list() -> Result<Vec<DiskInfo>, ApiError> {
    fetch_json("/storage/disks").await
}

pub async fn get_disk_details(disk_id: &str) -> Result<DiskInfo, ApiError> {
    fetch_json(&format!("/storage/disks/{}", disk_id)).await
}

pub async fn get_disk_partitions(disk_id: &str) -> Result<Vec<PartitionInfo>, ApiError> {
    fetch_json(&format!("/storage/disks/{}/partitions", disk_id)).await
}

// Storage pool volumes (per-pool routes; see crates/horcrux-api-handlers/src/handlers/storage_volumes.rs)
/// `GET /api/storage/pools/:id/volumes` item.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PoolVolume {
    pub name: String,
    pub path: String,
    #[serde(default)]
    pub format: String,
    /// Virtual size in bytes.
    pub size_bytes: u64,
    /// Bytes allocated on the pool.
    #[serde(default)]
    pub allocated_bytes: u64,
}

fn pool_volumes_path(pool_id: &str) -> String {
    format!("/storage/pools/{}/volumes", urlencoding::encode(pool_id))
}

pub async fn list_pool_volumes(pool_id: &str) -> Result<Vec<PoolVolume>, ApiError> {
    fetch_json(&pool_volumes_path(pool_id)).await
}

/// Create an empty qcow2 volume of `size_gb` GB.
pub async fn create_pool_volume(
    pool_id: &str,
    name: &str,
    size_gb: u64,
) -> Result<PoolVolume, ApiError> {
    post_json(
        &pool_volumes_path(pool_id),
        &serde_json::json!({"name": name, "size": size_gb}),
    )
    .await
}

/// Grow a volume to `size_gb` GB.
pub async fn resize_pool_volume(
    pool_id: &str,
    name: &str,
    size_gb: u64,
) -> Result<PoolVolume, ApiError> {
    post_json(
        &format!(
            "{}/{}/resize",
            pool_volumes_path(pool_id),
            urlencoding::encode(name)
        ),
        &serde_json::json!({"size": size_gb}),
    )
    .await
}

pub async fn delete_pool_volume(pool_id: &str, name: &str) -> Result<(), ApiError> {
    delete_json(&format!(
        "{}/{}",
        pool_volumes_path(pool_id),
        urlencoding::encode(name)
    ))
    .await
}

// SMART Monitoring API
pub async fn get_smart_disk_info() -> Result<Vec<SmartDiskInfo>, ApiError> {
    fetch_json("/storage/smart/disks").await
}

pub async fn get_smart_disk_details(disk_id: &str) -> Result<SmartDiskInfo, ApiError> {
    fetch_json(&format!("/storage/smart/disks/{}", disk_id)).await
}

pub async fn get_smart_alerts() -> Result<Vec<SmartAlert>, ApiError> {
    fetch_json("/storage/smart/alerts").await
}

pub async fn acknowledge_smart_alert(alert_id: &str) -> Result<serde_json::Value, ApiError> {
    put_json(
        &format!("/storage/smart/alerts/{}/acknowledge", alert_id),
        &(),
    )
    .await
}

pub async fn start_smart_test(
    disk_id: &str,
    test_type: &str,
) -> Result<serde_json::Value, ApiError> {
    post_json(
        &format!("/storage/smart/disks/{}/test", disk_id),
        &serde_json::json!({"test_type": test_type}),
    )
    .await
}

pub async fn get_smart_test_status(disk_id: &str) -> Result<serde_json::Value, ApiError> {
    fetch_json(&format!("/storage/smart/disks/{}/test/status", disk_id)).await
}

pub async fn enable_smart_monitoring(disk_id: &str) -> Result<serde_json::Value, ApiError> {
    post_json(&format!("/storage/smart/disks/{}/enable", disk_id), &()).await
}

pub async fn disable_smart_monitoring(disk_id: &str) -> Result<serde_json::Value, ApiError> {
    post_json(&format!("/storage/smart/disks/{}/disable", disk_id), &()).await
}

// Storage Migration API
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MigrationStoragePool {
    pub id: String,
    pub name: String,
    pub pool_type: String,
    pub node: String,
    pub total_bytes: u64,
    pub available_bytes: u64,
    pub status: String,
}

pub async fn get_migration_storage_pools() -> Result<Vec<MigrationStoragePool>, ApiError> {
    fetch_json("/storage/pools").await
}

// Storage Pools API (generic)
pub async fn get_storage_pools() -> Result<Vec<StoragePoolInfo>, ApiError> {
    fetch_json("/storage/pools").await
}

pub async fn get_storage_pool(pool_id: &str) -> Result<StoragePoolInfo, ApiError> {
    fetch_json(&format!("/storage/pools/{}", pool_id)).await
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CreateStoragePoolRequest {
    pub name: String,
    pub pool_type: String,
    pub path: Option<String>,
    pub config: serde_json::Value,
}

pub async fn create_storage_pool(
    request: CreateStoragePoolRequest,
) -> Result<StoragePoolInfo, ApiError> {
    post_json("/storage/pools", &request).await
}

/// `PUT /api/storage/pools/:id`: rename / enable / disable a pool.
pub async fn update_storage_pool(
    pool_id: &str,
    name: &str,
    enabled: bool,
) -> Result<StoragePoolInfo, ApiError> {
    put_json(
        &format!("/storage/pools/{}", urlencoding::encode(pool_id)),
        &serde_json::json!({"name": name, "enabled": enabled}),
    )
    .await
}

pub async fn delete_storage_pool(pool_id: &str) -> Result<(), ApiError> {
    delete_json(&format!("/storage/pools/{}", pool_id)).await
}

// ---------------------------------------------------------------------
// Container images / volumes / networks / stacks / WebSocket tickets
// (Portainer-parity container management - see PORTAINER_COMPARISON.md)
// ---------------------------------------------------------------------

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ImageInfo {
    pub id: String,
    pub repo_tags: Vec<String>,
    pub size: i64,
    pub created: i64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ContainerVolumeInfo {
    pub name: String,
    pub driver: String,
    pub mountpoint: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ContainerNetworkInfo {
    pub id: String,
    pub name: String,
    pub driver: String,
    pub scope: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct StackServiceSummary {
    pub service_name: String,
    pub container_id: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct StackSummary {
    pub id: String,
    pub name: String,
    pub runtime: String,
    pub services: Vec<StackServiceSummary>,
    pub created_at: i64,
    pub updated_at: i64,
    #[serde(default)]
    pub unsupported_features: Vec<String>,
    #[serde(default)]
    pub compose_yaml: Option<String>,
}

/// Answer of `PUT /api/stacks/:id`.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct StackUpdateReport {
    #[serde(default)]
    pub recreated: Vec<String>,
    #[serde(default)]
    pub unchanged: Vec<String>,
    #[serde(default)]
    pub added: Vec<String>,
    #[serde(default)]
    pub removed: Vec<String>,
}

pub async fn get_stack(id: &str) -> Result<StackSummary, ApiError> {
    fetch_json(&format!("/stacks/{}", urlencoding::encode(id))).await
}

/// Update a deployed stack: new compose file and/or extra environment for
/// every service (`KEY -> value`). Services whose config changed are
/// recreated one at a time; volumes are kept.
pub async fn update_stack(
    id: &str,
    compose_yaml: Option<&str>,
    env: &std::collections::BTreeMap<String, String>,
) -> Result<StackUpdateReport, ApiError> {
    put_json(
        &format!("/stacks/{}", urlencoding::encode(id)),
        &serde_json::json!({ "compose_yaml": compose_yaml, "env": env }),
    )
    .await
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct WsTicketResponse {
    pub ticket: String,
    pub ws_path: String,
}

pub async fn get_images(runtime: &str) -> Result<Vec<ImageInfo>, ApiError> {
    fetch_json(&format!("/images?runtime={}", runtime)).await
}

#[derive(Serialize)]
struct PullImageBody<'a> {
    name: &'a str,
    tag: &'a str,
    runtime: &'a str,
}

#[derive(Deserialize)]
pub struct PullImageResponse {
    pub lines: Vec<serde_json::Value>,
}

pub async fn pull_image(name: &str, tag: &str, runtime: &str) -> Result<(), ApiError> {
    let _: PullImageResponse =
        post_json("/images/pull", &PullImageBody { name, tag, runtime }).await?;
    Ok(())
}

pub async fn remove_image(id: &str, runtime: &str) -> Result<(), ApiError> {
    delete_json(&format!("/images/{}?runtime={}", id, runtime)).await
}

pub async fn get_container_volumes(runtime: &str) -> Result<Vec<ContainerVolumeInfo>, ApiError> {
    fetch_json(&format!("/volumes?runtime={}", runtime)).await
}

#[derive(Serialize)]
struct CreateVolumeBody<'a> {
    name: &'a str,
    runtime: &'a str,
}

pub async fn create_volume(name: &str, runtime: &str) -> Result<ContainerVolumeInfo, ApiError> {
    post_json("/volumes", &CreateVolumeBody { name, runtime }).await
}

pub async fn remove_volume(name: &str, runtime: &str) -> Result<(), ApiError> {
    delete_json(&format!("/volumes/{}?runtime={}", name, runtime)).await
}

pub async fn get_container_networks(runtime: &str) -> Result<Vec<ContainerNetworkInfo>, ApiError> {
    fetch_json(&format!("/container-networks?runtime={}", runtime)).await
}

#[derive(Serialize)]
struct CreateNetworkBody<'a> {
    name: &'a str,
    runtime: &'a str,
}

pub async fn create_container_network(name: &str, runtime: &str) -> Result<String, ApiError> {
    post_json("/container-networks", &CreateNetworkBody { name, runtime }).await
}

pub async fn remove_container_network(id: &str, runtime: &str) -> Result<(), ApiError> {
    delete_json(&format!("/container-networks/{}?runtime={}", id, runtime)).await
}

pub async fn get_stacks() -> Result<Vec<StackSummary>, ApiError> {
    fetch_json("/stacks").await
}

#[derive(Serialize)]
struct DeployStackBody<'a> {
    name: &'a str,
    compose_yaml: &'a str,
    runtime: &'a str,
}

pub async fn deploy_stack(
    name: &str,
    compose_yaml: &str,
    runtime: &str,
) -> Result<StackSummary, ApiError> {
    post_json(
        "/stacks",
        &DeployStackBody {
            name,
            compose_yaml,
            runtime,
        },
    )
    .await
}

pub async fn start_stack(id: &str) -> Result<(), ApiError> {
    post_empty(&format!("/stacks/{}/start", id)).await
}

pub async fn stop_stack(id: &str) -> Result<(), ApiError> {
    post_empty(&format!("/stacks/{}/stop", id)).await
}

pub async fn remove_stack(id: &str) -> Result<(), ApiError> {
    delete_json(&format!("/stacks/{}", id)).await
}

pub async fn get_container_logs_ticket(
    container_id: &str,
    runtime: &str,
) -> Result<WsTicketResponse, ApiError> {
    post_json(
        &format!(
            "/containers/{}/logs-ticket?runtime={}",
            container_id, runtime
        ),
        &(),
    )
    .await
}

#[derive(Serialize)]
struct ExecTicketBody<'a> {
    command: Vec<String>,
    runtime: &'a str,
}

pub async fn get_container_exec_ticket(
    container_id: &str,
    command: &str,
    runtime: &str,
) -> Result<WsTicketResponse, ApiError> {
    let cmd: Vec<String> = if command.trim().is_empty() {
        vec!["/bin/sh".to_string()]
    } else {
        crate::pages::container_create::split_command(command)
            .unwrap_or_else(|_| command.split_whitespace().map(str::to_string).collect())
    };
    post_json(
        &format!("/containers/{}/exec-ticket", container_id),
        &ExecTicketBody {
            command: cmd,
            runtime,
        },
    )
    .await
}

pub async fn get_container_events_ticket(runtime: &str) -> Result<WsTicketResponse, ApiError> {
    post_json(
        &format!("/containers/events-ticket?runtime={}", runtime),
        &(),
    )
    .await
}

/// Build an absolute `ws://`/`wss://` URL for a relative API path such as
/// the `ws_path` returned by the ticket endpoints above - matching how the
/// VM console page derives its WebSocket URL from the current page origin.
pub fn resolve_ws_url(ws_path: &str) -> String {
    let window = web_sys::window().expect("no window");
    let location = window.location();
    let protocol = if location.protocol().unwrap_or_default() == "https:" {
        "wss:"
    } else {
        "ws:"
    };
    let host = location.host().unwrap_or_default();
    format!("{protocol}//{host}{ws_path}")
}

// =============================================================================
// Build-time features (USE flags) - see crate::features
// =============================================================================

/// `GET /api/features`: the USE-flag features this server was built with.
pub async fn get_features() -> Result<crate::features::FeaturesResponse, ApiError> {
    fetch_json("/features").await
}

// ---------------------------------------------------------------------
// Container system consoles (LXC / LXD / Incus)
// ---------------------------------------------------------------------

/// Ticket for a container's interactive system console
/// (`POST /api/containers/:id/console-ticket?runtime=`).
pub async fn get_container_console_ticket(
    container_id: &str,
    runtime: &str,
) -> Result<WsTicketResponse, ApiError> {
    post_json(
        &format!(
            "/containers/{}/console-ticket?runtime={}",
            urlencoding::encode(container_id),
            urlencoding::encode(runtime)
        ),
        &(),
    )
    .await
}

#[cfg(test)]
#[allow(clippy::items_after_test_module)] // moving ~500 lines of tests would conflict with every open UI branch; clippy 1.101
mod tests {
    //! Contract tests: the UI structs must deserialize the JSON horcrux-api
    //! actually sends. Each sample below is the real serialized shape of the
    //! named server type.
    use super::*;

    #[test]
    fn zfs_host_with_cache_is_not_short() {
        // 62 GiB host: the old formula said 57 used; 12.2 GiB of it is ARC.
        let m = MemoryHeadroom {
            ram_total_mb: 62 * 1024,
            ram_available_mb: 5 * 1024,
            ram_free_mb: Some(5 * 1024),
            page_cache_mb: Some(0),
            arc_size_mb: Some(12_493),
            guests_committed_mb: 30 * 1024,
            ..Default::default()
        };
        let text = m.summary();
        assert!(text.contains("12.2 GiB cache"), "{text}");
        assert!(text.ends_with("Nothing is short"), "{text}");
        assert!(text.contains("of 62.0 GiB in use"), "{text}");
    }

    #[test]
    fn storage_totals_count_a_shared_zpool_once() {
        let pool = |name: &str, total: u64, avail: u64, backing: Option<&str>| -> StoragePoolInfo {
            serde_json::from_value(serde_json::json!({
                "id": name, "name": name, "storage_type": "directory",
                "total": total, "available": avail, "backing": backing,
            }))
            .unwrap()
        };
        const G: u64 = 1024 * 1024 * 1024;
        let pools = vec![
            pool("local", 12283, 11946, Some("zfs:rpool")),
            pool("vmdata", 12005, 11946, Some("zfs:rpool")),
            pool("kali", 160, 151, Some("zfs:rpool")),
            pool("usb", 100, 40, Some("ext4:/dev/sdb1")),
            pool("lvm", 50, 50, None),
        ];
        let (t, u, a) = storage_totals(&pools);
        assert_eq!(t, (12283 + 100 + 50) * G);
        assert_eq!(a, (11946 + 40 + 50) * G);
        assert_eq!(u, t - a);
    }

    #[test]
    fn ha_status_carries_the_failover_count_from_the_server() {
        let st: HaStatus = serde_json::from_str(
            r#"{"total_resources":1,"running":1,"stopped":0,"migrating":0,
                "total_failovers":2,"last_failover":"2026-11-19T12:25:35+00:00",
                "resources":[{"vm_id":"ha-vm","state":"Started","current_node":"node3"}]}"#,
        )
        .unwrap();
        assert_eq!(st.total_failovers, 2);
        assert_eq!(
            st.last_failover.as_deref(),
            Some("2026-11-19T12:25:35+00:00")
        );
        assert_eq!(st.resources.len(), 1);
    }

    #[test]
    fn migration_target_note_explains_offline_only_nodes() {
        let t: Vec<MigrationTarget> = serde_json::from_str(
            r#"[{"node":"r6525","group":"amd-v3","live_migration_allowed":true,"reason":null},
                {"node":"r430","group":"intel-v3","live_migration_allowed":false,"reason":"CPU vendor differs"}]"#,
        )
        .unwrap();
        assert_eq!(migration_target_note(&t, "r6525"), " - amd-v3");
        assert_eq!(
            migration_target_note(&t, "r430"),
            " - offline only: CPU vendor differs"
        );
        assert_eq!(migration_target_note(&t, "nope"), "");
    }

    #[test]
    fn transport_errors_are_told_apart_from_server_errors() {
        assert!(is_transport_error("TypeError: Failed to fetch"));
        assert!(is_transport_error(
            "NetworkError when attempting to fetch resource."
        ));
        assert!(is_transport_error("Load failed"));
        assert!(!is_transport_error("stack e2e already exists"));
        assert!(!is_transport_error("HTTP 500: INTERNAL_ERROR"));
    }

    #[test]
    fn a_424_not_available_answer_becomes_an_unavailable_state() {
        let body = r#"{"status":424,"error":"NOT_AVAILABLE","message":"Docker isn't installed on this node.","details":"Install app-containers/docker.","reason":"docker-missing"}"#;
        let text = error_text(424, body);
        let u = ApiError { message: text }.unavailable().expect("parsed");
        assert_eq!(u.reason, "docker-missing");
        assert_eq!(u.what, "Docker isn't installed on this node.");
        assert_eq!(u.todo, "Install app-containers/docker.");
        // a plain 500 is still an error, not an empty state
        let e = ApiError {
            message: error_text(500, r#"{"message":"boom"}"#),
        };
        assert!(e.unavailable().is_none());
    }

    #[test]
    fn error_text_includes_the_api_details() {
        let body = r#"{"status":500,"error":"INTERNAL_ERROR","message":"An internal server error occurred","details":"nftables: permission denied"}"#;
        assert_eq!(
            error_text(500, body),
            "An internal server error occurred: nftables: permission denied (500)"
        );
        assert_eq!(
            error_text(404, ""),
            "Not found (it may have been removed) (404)"
        );
        assert_eq!(error_text(502, "bad gateway"), "bad gateway (502)");
    }

    #[test]
    fn error_text_never_shows_raw_bodies_or_http_prefixes() {
        // the console's 422 for a stopped VM: the reason, not the JSON object
        let body = r#"{"status":422,"error":"VALIDATION_ERROR","message":"VM is not running (no console state); start it first","timestamp":"2026-11-27T12:00:00Z"}"#;
        assert_eq!(
            error_text(422, body),
            "VM is not running (no console state); start it first (422)"
        );
        // JSON without a message, an HTML proxy page, a JSON array: the status phrase only
        for raw in [
            r#"{"status":500}"#,
            "<html><body>502 Bad Gateway</body></html>",
            "[1,2]",
        ] {
            let t = error_text(502, raw);
            assert_eq!(
                t, "The server is not reachable right now; try again (502)",
                "{raw}"
            );
        }
        for code in [400u16, 401, 403, 404, 409, 422, 500, 503] {
            let t = error_text(code, "");
            assert!(!t.contains("HTTP"), "{t}");
            assert!(!t.contains('{'), "{t}");
            assert_eq!(status_of(&t), Some(code), "{t}");
        }
        assert_eq!(status_of("Disk (vda) failed"), None);
    }

    #[test]
    fn rbac_refusals_are_recognised_as_no_permission() {
        // the body rbac_middleware sends for a missing privilege
        let body = r#"{"error":"forbidden","message":"Permission check failed: Sys.Audit on /","required_privilege":"Sys.Audit","path":"/"}"#;
        let e = ApiError {
            message: error_text(403, body),
        };
        assert!(e.is_forbidden(), "{}", e.message);
        assert!(ApiError {
            message: error_text(403, "")
        }
        .is_forbidden());
        for other in [
            error_text(401, ""),
            error_text(500, body),
            "Quota (4030)".into(),
        ] {
            assert!(!ApiError { message: other }.is_forbidden());
        }
    }

    fn me_with(is_admin: bool, perms: &[(&str, &[&str])]) -> Me {
        serde_json::from_value(serde_json::json!({
            "user": {"id": "u1", "username": "u1", "email": "", "role": "VMUser", "roles": [],
                     "groups": [], "enabled": true, "realm": "local", "tfa_required": false},
            "is_admin": is_admin,
            "permissions": perms.iter().map(|(k, v)| (k.to_string(), serde_json::json!(v)))
                .collect::<serde_json::Map<_, _>>(),
        }))
        .expect("Me json")
    }

    #[test]
    fn me_can_at_follows_acl_paths() {
        // a VMUser: VM privileges on /vms only, nothing on /
        let vm_user = me_with(
            false,
            &[("/", &[]), ("/vms", &["VM.Audit", "VM.PowerMgmt"])],
        );
        assert!(!vm_user.can_at("Sys.Audit", "/"));
        assert!(!vm_user.can_at("Sys.Audit", "/cluster"));
        assert!(!vm_user.can_at("User.Modify", "/access/users"));
        assert!(vm_user.can_at("VM.Audit", "/vms/100"));
        assert!(!vm_user.can_at("VM.Audit", "/containers"));
        // a grant on / covers every path below it
        let auditor = me_with(false, &[("/", &["Sys.Audit"])]);
        assert!(auditor.can_at("Sys.Audit", "/cluster"));
        assert!(!auditor.can_at("User.Modify", "/access/users"));
        // administrators hold everything
        assert!(me_with(true, &[]).can_at("User.Modify", "/access/users"));
    }

    #[test]
    fn empty_success_body_decodes_as_unit() {
        let r: Result<(), ApiError> = decode_body("");
        assert!(r.is_ok());
        let v: serde_json::Value = decode_body("{\"id\":\"x\"}").unwrap();
        assert_eq!(v["id"], "x");
    }

    #[test]
    fn template_and_storage_pool_read_the_api_shapes() {
        // /snapshots: a live savevm snapshot shows Memory = Yes and its RAM
        // state as the size; a disk-only one "disk only"; a snapshot from
        // before memory_included existed is judged by vm_state.
        let live: VmSnapshot = serde_json::from_value(serde_json::json!({
            "id": "s1", "vm_id": "vm1", "name": "qa-snap1", "created_at": 0,
            "vm_state": "Running", "memory_snapshot": null, "memory_included": true,
            "vm_state_bytes": 141557760u64,
            "disk_snapshots": [{"size_bytes": 141557760u64}]
        }))
        .unwrap();
        assert!(live.memory_included);
        assert_eq!(live.size_label(), "135.0 MB RAM state");
        let old: VmSnapshot = serde_json::from_value(serde_json::json!({
            "id": "s0", "vm_id": "vm1", "name": "old", "created_at": 0,
            "vm_state": "Running", "memory_snapshot": null,
            "disk_snapshots": [{"size_bytes": 685000000u64}]
        }))
        .unwrap();
        assert!(old.memory_included, "legacy live snapshot had RAM");
        assert_eq!(old.size_label(), "disk only", "never the whole image size");
        let disk: VmSnapshot = serde_json::from_value(serde_json::json!({
            "id": "s2", "vm_id": "vm1", "name": "d", "created_at": 0,
            "vm_state": "Stopped", "memory_included": false, "vm_state_bytes": 0
        }))
        .unwrap();
        assert!(!disk.memory_included);
        assert_eq!(disk.size_label(), "disk only");
        let t: VmTemplate = serde_json::from_str(r#"{"id":"template-1","name":"t","description":null,"source_vm_id":"vm1","created":1792200000,"disk_path":"/var/lib/horcrux/vms/templates/template-1.qcow2","storage_type":"directory","memory":512,"cpus":2,"os_type":"linux","cloudinit_template":null,"disk_size_bytes":58933248,"virtual_size_bytes":10737418240}"#).unwrap();
        assert_eq!(t.source_vm_id, "vm1");
        assert_eq!(
            (t.size_bytes, t.virtual_size_bytes),
            (58933248, 10737418240)
        );
        assert!(t.storage_location.ends_with("template-1.qcow2"));
        let p: StoragePoolInfo = serde_json::from_str(r#"{"id":"p1","name":"dir","storage_type":"directory","path":"/srv","available":10,"total":20,"enabled":true}"#).unwrap();
        assert_eq!(p.pool_type, "directory");
        assert_eq!(p.used_bytes, 10 * 1024 * 1024 * 1024);
        let req = serde_json::to_value(CreateTemplateRequest {
            name: "n".into(),
            description: None,
            source_vm_id: "vm1".into(),
        })
        .unwrap();
        assert_eq!(req["vm_id"], "vm1");
        assert_eq!(clone_template_body("w", "linked")["clone_type"], "linked");
        assert_eq!(clone_template_body("w", "full")["clone_type"], "full");
        assert_eq!(clone_template_body("w", "bogus")["clone_type"], "full");
        let id = clone_template_body("Web Server 2", "full")["new_vm_id"]
            .as_str()
            .unwrap()
            .to_string();
        assert!(
            id.strip_prefix("vm-")
                .is_some_and(|t| !t.is_empty() && t.chars().all(|c| c.is_ascii_digit())),
            "{id}"
        );
        assert_eq!(
            clone_vm_body(" Web 2 ", "linked", false),
            serde_json::json!({"name": "Web 2", "mode": "linked", "start": false})
        );
    }

    /// horcrux-api `cluster::node::Node` (GET /api/cluster/nodes).
    const NODES_JSON: &str = r#"[
        {"id":1,"name":"node-primary","ip":"10.0.0.1","status":"online","priority":300,
         "is_local":true,"architecture":"x86_64","cpu_cores":8,"memory_total":17179869184},
        {"id":2,"name":"node-arm","ip":"10.0.0.2","status":"offline","priority":50,
         "is_local":false,"architecture":"aarch64","cpu_cores":4,"memory_total":4294967296}
    ]"#;

    #[test]
    fn cluster_nodes_deserialize_from_real_api_shape() {
        let nodes: Vec<ClusterNode> = serde_json::from_str(NODES_JSON).expect("must deserialize");
        assert_eq!(nodes.len(), 2);
        let n = &nodes[0];
        assert_eq!(n.name, "node-primary");
        assert_eq!(n.ip, "10.0.0.1");
        assert_eq!(n.status, "online");
        assert_eq!(n.architecture, "x86_64");
        // Top-level fields, not a nested `resources` object the API never sends.
        assert_eq!(n.cpu_cores, 8);
        assert_eq!(n.memory_total, 17_179_869_184);
        assert_eq!(n.priority, 300);
        assert!(n.is_local);
        assert_eq!(nodes[1].priority, 50);
        assert_eq!(nodes[1].cpu_cores, 4);
    }

    #[test]
    fn cluster_node_usage_is_unknown_when_api_omits_or_nulls_it() {
        let nodes: Vec<ClusterNode> = serde_json::from_str(NODES_JSON).unwrap();
        assert_eq!(nodes[0].cpu_usage, None);
        assert_eq!(nodes[0].memory_used, None);
        assert_eq!(nodes[0].usage_label(), "CPU unknown, RAM unknown");
        let n: ClusterNode = serde_json::from_str(
            r#"{"name":"n","ip":"10.0.0.9","status":"online","architecture":"x86_64",
                "cpu_cores":2,"memory_total":1073741824,
                "cpu_usage":null,"memory_used":null,"last_seen":null}"#,
        )
        .unwrap();
        assert_eq!(n.cpu_usage, None);
        assert_eq!(n.load_score(), None);
    }

    #[test]
    fn cluster_node_live_usage_deserializes() {
        // horcrux-api `cluster::node::Node` with live usage filled in by the
        // node heartbeat.
        let n: ClusterNode = serde_json::from_str(
            r#"{"id":3,"name":"n","ip":"10.0.0.9","status":"online","priority":100,
                "is_local":false,"architecture":"x86_64","cpu_cores":8,
                "memory_total":17179869184,"cpu_usage":12.5,
                "memory_used":4294967296,"last_seen":1760000000}"#,
        )
        .unwrap();
        assert_eq!(n.cpu_usage, Some(12.5));
        assert_eq!(n.memory_used, Some(4_294_967_296));
        assert_eq!(n.last_seen, Some(1_760_000_000));
        assert_eq!(n.memory_used_fraction(), Some(0.25));
        assert_eq!(n.usage_label(), "12.5% CPU, 4.0 / 16.0 GB RAM");
    }

    fn usage_node(name: &str, status: &str, cpu: Option<f64>, used_gb: Option<u64>) -> ClusterNode {
        ClusterNode {
            id: 0,
            name: name.into(),
            ip: "10.0.0.1".into(),
            status: status.into(),
            priority: 100,
            is_local: false,
            architecture: "x86_64".into(),
            cpu_cores: 8,
            memory_total: 16 << 30,
            cpu_usage: cpu,
            memory_used: used_gb.map(|g| g << 30),
            last_seen: None,
            status_reason: None,
            caps: None,
            cpu_vendor: String::new(),
            cpu_level: 0,
            uplink_mbps: 0,
            nvme_disks: 0,
        }
    }

    #[test]
    fn hardware_label_lists_only_what_the_node_reported() {
        let mut n = usage_node("a", "online", None, None);
        assert_eq!(n.hardware_label(), "");
        n.cpu_vendor = "amd".into();
        n.cpu_level = 4;
        n.uplink_mbps = 25_000;
        n.nvme_disks = 4;
        assert_eq!(n.hardware_label(), "amd-v4 | 25 GbE | 4 NVMe");
        n.cpu_vendor = "intel".into();
        n.cpu_level = 0;
        n.uplink_mbps = 1_000;
        n.nvme_disks = 0;
        assert_eq!(n.hardware_label(), "intel | 1 GbE");
    }

    #[test]
    fn migration_target_is_least_loaded_reporting_node() {
        let nodes = vec![
            usage_node("busy", "online", Some(90.0), Some(14)),
            usage_node("idle", "online", Some(5.0), Some(2)),
            usage_node("mid", "online", Some(40.0), Some(8)),
        ];
        assert_eq!(pick_migration_target(&nodes, None).as_deref(), Some("idle"));
        // Never the node the resource already lives on.
        assert_eq!(
            pick_migration_target(&nodes, Some("idle")).as_deref(),
            Some("mid")
        );
    }

    #[test]
    fn migration_target_never_picks_unknown_or_offline_nodes() {
        // The old picker treated missing usage as 0 and so always chose
        // whichever node it knew nothing about.
        let nodes = vec![
            usage_node("unknown", "online", None, None),
            usage_node("half-known", "online", Some(1.0), None),
            usage_node("down", "offline", Some(0.0), Some(0)),
            usage_node("loaded", "online", Some(70.0), Some(12)),
        ];
        assert_eq!(
            pick_migration_target(&nodes, None).as_deref(),
            Some("loaded")
        );
        let none_known = vec![usage_node("unknown", "online", None, None)];
        assert_eq!(pick_migration_target(&none_known, None), None);
    }

    #[test]
    fn migration_target_tie_breaks_on_placement_weight() {
        let mut a = usage_node("a", "online", Some(10.0), Some(4));
        let mut b = usage_node("b", "online", Some(10.0), Some(4));
        a.priority = 100;
        b.priority = 500;
        assert_eq!(pick_migration_target(&[a, b], None).as_deref(), Some("b"));
    }

    #[test]
    fn cluster_node_priority_defaults_for_older_servers() {
        let n: ClusterNode = serde_json::from_str(
            r#"{"name":"n","ip":"10.0.0.9","status":"unknown","architecture":"x86_64",
                "cpu_cores":2,"memory_total":1073741824}"#,
        )
        .unwrap();
        assert_eq!(n.priority, 100);
    }

    #[test]
    fn cluster_architecture_deserializes_from_real_api_shape() {
        // horcrux-api `cluster::ArchitectureSummary` (GET /api/cluster/architecture).
        let json = r#"{"x86_64_nodes":2,"aarch64_nodes":1,"other_nodes":1,"is_mixed":true}"#;
        let arch: ClusterArchitecture = serde_json::from_str(json).expect("must deserialize");
        assert_eq!(arch.x86_64_nodes, 2);
        assert_eq!(arch.aarch64_nodes, 1);
        assert_eq!(arch.other_nodes, 1);
        assert!(arch.is_mixed);
        assert_eq!(arch.total_nodes(), 4);
    }

    #[test]
    fn add_node_request_serializes_what_the_api_accepts() {
        let body = serde_json::to_value(AddNodeRequest {
            address: "192.168.1.100".into(),
            architecture: Some("aarch64".into()),
            priority: Some(200),
        })
        .unwrap();
        assert_eq!(
            body,
            serde_json::json!({"address":"192.168.1.100","architecture":"aarch64","priority":200})
        );
        let body = serde_json::to_value(AddNodeRequest {
            address: "10.0.0.5".into(),
            architecture: None,
            priority: None,
        })
        .unwrap();
        assert_eq!(body, serde_json::json!({"address":"10.0.0.5"}));
    }

    #[test]
    fn find_node_request_serializes_what_the_api_accepts() {
        // horcrux-api main.rs `FindNodeRequest {architecture, memory_mb, cpu_cores, min_priority}`.
        let body = serde_json::to_value(FindNodeRequest {
            architecture: "x86_64".into(),
            memory_mb: 2048,
            cpu_cores: 2,
            min_priority: Some(150),
        })
        .unwrap();
        assert_eq!(
            body,
            serde_json::json!({"architecture":"x86_64","memory_mb":2048,"cpu_cores":2,"min_priority":150})
        );
        // The response is the node name as a bare JSON string.
        let node: String = serde_json::from_str(r#""node-primary""#).unwrap();
        assert_eq!(node, "node-primary");
    }

    #[test]
    fn console_info_deserializes_from_real_api_shape() {
        // horcrux-api `console::ConsoleInfo` (POST /api/console/:vm_id/serial).
        let json = r#"{"vm_id":"vm-100","console_type":"serial","host":"127.0.0.1",
                       "port":0,"ticket":"abc123","ws_port":0}"#;
        let info: ConsoleInfo = serde_json::from_str(json).expect("must deserialize");
        assert_eq!(info.ticket, "abc123");
        assert_eq!(info.console_type, "serial");
    }

    #[test]
    fn console_urls_point_at_real_server_routes() {
        // Routes registered in horcrux-api main.rs:
        //   GET /api/console/:vm_id/novnc and GET /api/console/ws/serial/:ticket_id
        assert_eq!(novnc_page_url("vm-100"), "/api/console/vm-100/novnc");
        assert_eq!(novnc_page_url("a b"), "/api/console/a%20b/novnc");
        assert_eq!(serial_console_ws_path("t1"), "/api/console/ws/serial/t1");
        // No hardcoded host/port: the noVNC page derives them from its origin.
        assert!(!novnc_page_url("vm-100").contains("localhost"));
    }
}

// =============================================================================
// Access control: login realms, second factors, groups, ACL, realms, TLS
// =============================================================================

/// Result of a password login.
#[derive(Clone, Debug)]
pub enum LoginOutcome {
    LoggedIn(LoginResponse),
    SecondFactor(TfaChallenge),
}

/// A pending second-factor step.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TfaChallenge {
    pub ticket: String,
    pub username: String,
    pub methods: Vec<String>,
    #[serde(default)]
    pub webauthn: Option<serde_json::Value>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct LoginRealm {
    pub name: String,
    #[serde(rename = "type")]
    pub realm_type: String,
    #[serde(default)]
    pub comment: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct LoginRealms {
    pub realms: Vec<LoginRealm>,
    #[serde(default)]
    pub registration_enabled: bool,
}

pub async fn get_login_realms() -> Result<LoginRealms, ApiError> {
    fetch_json("/auth/realms").await
}

/// The logged-in user and their effective privileges per path.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Me {
    pub user: User,
    pub is_admin: bool,
    pub permissions: std::collections::HashMap<String, Vec<String>>,
    #[serde(default)]
    pub scope: Option<String>,
    #[serde(default)]
    pub tfa_required: bool,
}

impl Me {
    pub fn can(&self, privilege: &str) -> bool {
        self.permissions
            .values()
            .any(|p| p.iter().any(|x| x == privilege))
    }

    /// Whether the user holds `privilege` on ACL `path` (an administrator
    /// holds everything; a grant on an ancestor path covers the children).
    /// Mirrors what the server's rbac middleware checks, so the UI can hide
    /// actions and skip reads the role would only get a 403 for.
    pub fn can_at(&self, privilege: &str, path: &str) -> bool {
        if self.is_admin {
            return true;
        }
        let held = |key: &str| {
            self.permissions
                .get(key)
                .is_some_and(|p| p.iter().any(|x| x == privilege))
        };
        let mut cur = path.trim_end_matches('/');
        while !cur.is_empty() {
            if held(cur) {
                return true;
            }
            cur = cur.rfind('/').map_or("", |i| &cur[..i]);
        }
        held("/")
    }
}

pub async fn get_me() -> Result<Me, ApiError> {
    fetch_json("/auth/me").await
}

pub async fn change_own_password(
    old_password: String,
    new_password: String,
) -> Result<(), ApiError> {
    post_json_no_response(
        "/auth/password",
        &serde_json::json!({"old_password": old_password, "new_password": new_password}),
    )
    .await
}

/// Require (or stop requiring) a second factor for one account.
pub async fn set_user_tfa_required(user_id: &str, required: bool) -> Result<(), ApiError> {
    put_json::<serde_json::Value, _>(
        &format!("/users/{}", user_id),
        &serde_json::json!({"tfa_required": required}),
    )
    .await
    .map(|_| ())
}

/// Replace an account's group memberships.
pub async fn set_user_groups(user_id: &str, groups: Vec<String>) -> Result<(), ApiError> {
    put_json::<serde_json::Value, _>(
        &format!("/users/{}/groups", user_id),
        &serde_json::json!({"groups": groups}),
    )
    .await
    .map(|_| ())
}

/// Move a system account to the role's host group (`PUT /api/users/:id/system-role`).
pub async fn set_system_role(user_id: &str, role: &str) -> Result<(), ApiError> {
    put_json::<serde_json::Value, _>(
        &format!("/users/{}/system-role", user_id),
        &serde_json::json!({"role": role}),
    )
    .await
    .map(|_| ())
}

pub async fn admin_set_password(user_id: &str, new_password: String) -> Result<(), ApiError> {
    post_json_no_response(
        &format!("/users/{}/password", user_id),
        &serde_json::json!({"new_password": new_password}),
    )
    .await
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Group {
    pub name: String,
    #[serde(default)]
    pub comment: Option<String>,
    #[serde(default)]
    pub members: Vec<String>,
}

pub async fn get_groups() -> Result<Vec<Group>, ApiError> {
    fetch_json("/groups").await
}

pub async fn create_group(
    name: String,
    comment: Option<String>,
    members: Vec<String>,
) -> Result<(), ApiError> {
    post_json_no_response(
        "/groups",
        &serde_json::json!({"name": name, "comment": comment, "members": members}),
    )
    .await
}

pub async fn update_group(
    name: &str,
    comment: Option<String>,
    members: Vec<String>,
) -> Result<(), ApiError> {
    put_json::<serde_json::Value, _>(
        &format!("/groups/{}", name),
        &serde_json::json!({"comment": comment, "members": members}),
    )
    .await
    .map(|_| ())
}

pub async fn delete_group(name: &str) -> Result<(), ApiError> {
    delete_json(&format!("/groups/{}", name)).await
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct AclEntry {
    #[serde(default)]
    pub id: i64,
    pub path: String,
    pub subject_type: String,
    pub subject: String,
    #[serde(default)]
    pub subject_name: String,
    pub role: String,
    pub propagate: bool,
}

pub async fn get_acl() -> Result<Vec<AclEntry>, ApiError> {
    fetch_json("/acl").await
}

pub async fn add_acl(
    path: String,
    subject_type: String,
    subject: String,
    role: String,
    propagate: bool,
) -> Result<(), ApiError> {
    post_json_no_response(
        "/acl",
        &serde_json::json!({"path": path, "subject_type": subject_type, "subject": subject, "role": role, "propagate": propagate}),
    )
    .await
}

pub async fn remove_acl(e: &AclEntry) -> Result<(), ApiError> {
    delete_json(&format!(
        "/acl?path={}&subject_type={}&subject={}&role={}",
        urlencoding::encode(&e.path),
        urlencoding::encode(&e.subject_type),
        urlencoding::encode(&e.subject),
        urlencoding::encode(&e.role)
    ))
    .await
}

pub async fn get_privileges() -> Result<Vec<String>, ApiError> {
    fetch_json("/privileges").await
}

/// An authentication realm (PAM, LDAP, Active Directory, OpenID Connect).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Realm {
    pub name: String,
    pub realm_type: String,
    #[serde(default = "yes")]
    pub enabled: bool,
    #[serde(default)]
    pub comment: Option<String>,
    #[serde(default)]
    pub config: serde_json::Value,
    #[serde(default)]
    pub default_group: Option<String>,
    #[serde(default)]
    pub tfa_required: bool,
}

fn yes() -> bool {
    true
}

pub async fn get_realms() -> Result<Vec<Realm>, ApiError> {
    fetch_json("/access/realms").await
}

pub async fn create_realm(r: &Realm) -> Result<(), ApiError> {
    post_json_no_response("/access/realms", r).await
}

pub async fn update_realm(r: &Realm) -> Result<(), ApiError> {
    put_json::<serde_json::Value, _>(&format!("/access/realms/{}", r.name), r)
        .await
        .map(|_| ())
}

pub async fn delete_realm(name: &str) -> Result<(), ApiError> {
    delete_json(&format!("/access/realms/{}", name)).await
}

pub async fn test_realm(
    name: &str,
    username: Option<String>,
    password: Option<String>,
) -> Result<serde_json::Value, ApiError> {
    post_json(
        &format!("/access/realms/{}/test", name),
        &serde_json::json!({"username": username, "password": password}),
    )
    .await
}

#[derive(Clone, Debug, Serialize, Deserialize, Default, PartialEq)]
pub struct CertificateInfo {
    pub subject: String,
    pub issuer: String,
    pub valid_from: String,
    pub valid_until: String,
    #[serde(default)]
    pub not_after_unix: i64,
    pub serial_number: String,
    pub fingerprint_sha256: String,
    pub san: Vec<String>,
    #[serde(default)]
    pub source: String,
    #[serde(default)]
    pub self_signed: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize, Default, PartialEq)]
pub struct AcmeConfig {
    pub directory_url: String,
    #[serde(default)]
    pub contact_email: Option<String>,
    pub domains: Vec<String>,
    #[serde(default)]
    pub ca_cert: Option<String>,
    #[serde(default)]
    pub auto_renew: bool,
    #[serde(default)]
    pub renew_days_before: i64,
    #[serde(default)]
    pub accept_tos: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct TlsStatus {
    pub config: serde_json::Value,
    pub certificate: CertificateInfo,
    #[serde(default)]
    pub acme: Option<AcmeConfig>,
    #[serde(default)]
    pub acme_last_result: Option<serde_json::Value>,
}

pub async fn get_tls_status() -> Result<TlsStatus, ApiError> {
    fetch_json("/tls/status").await
}

pub async fn regenerate_self_signed(san: Vec<String>) -> Result<CertificateInfo, ApiError> {
    post_json(
        "/tls/certificate/generate",
        &serde_json::json!({"san": san}),
    )
    .await
}

pub async fn upload_certificate(
    cert_pem: String,
    key_pem: String,
) -> Result<CertificateInfo, ApiError> {
    post_json(
        "/tls/certificate/upload",
        &serde_json::json!({"cert_pem": cert_pem, "key_pem": key_pem}),
    )
    .await
}

pub async fn save_acme_config(cfg: &AcmeConfig) -> Result<(), ApiError> {
    put_json::<serde_json::Value, _>("/tls/acme", cfg)
        .await
        .map(|_| ())
}

pub async fn order_acme_certificate() -> Result<CertificateInfo, ApiError> {
    post_json("/tls/acme/order", &serde_json::json!({})).await
}

// ---------------------------------------------------------------------------
// VM hardware (network cards, CD-ROM, boot order), power actions and the ISO
// library - crates/horcrux-api-handlers/src/handlers/vm_hw.rs.
// ---------------------------------------------------------------------------

/// A Linux bridge on the host a VM NIC can attach to.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct HostBridge {
    pub name: String,
    pub vlan_aware: bool,
}

/// An ISO image in the ISO library.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct IsoFile {
    /// A download's task (progress, log, result on the Tasks page).
    #[serde(default)]
    pub task: Option<String>,
    pub name: String,
    pub path: String,
    pub size: u64,
    #[serde(default)]
    pub downloading: bool,
    #[serde(default)]
    pub error: Option<String>,
    /// Storage pool holding it (`""`: the image library).
    #[serde(default)]
    pub storage: String,
    #[serde(default)]
    pub storage_name: String,
}

/// A place ISOs can be picked from or added to.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct IsoStorage {
    pub id: String,
    pub name: String,
    pub dir: String,
    /// GB free.
    #[serde(default)]
    pub available: u64,
}

/// What the host can run: slider bounds in the Create VM form.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct HostCapabilities {
    pub cpus: u32,
    pub memory_mb: u64,
    pub memory_reserve_mb: u64,
    pub max_vm_memory_mb: u64,
    /// GB free where disks go when no pool is chosen.
    #[serde(default)]
    pub default_disk_available_gb: u64,
}

/// Networks a new VM's first NIC attaches to.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct DefaultNetworks {
    pub qemu: Option<String>,
    pub incus: Option<String>,
    pub lxd: Option<String>,
    #[serde(rename = "override")]
    pub override_network: Option<String>,
}

/// GET|PUT /api/vms/defaults
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct VmDefaults {
    #[serde(default)]
    pub default_network: Option<String>,
}

pub async fn get_vm_defaults() -> Result<VmDefaults, ApiError> {
    fetch_json("/vms/defaults").await
}

pub async fn put_vm_defaults(d: &VmDefaults) -> Result<VmDefaults, ApiError> {
    put_json("/vms/defaults", d).await
}

/// GET /api/vms/host-options
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct VmHostOptions {
    pub bridges: Vec<HostBridge>,
    pub isos: Vec<IsoFile>,
    pub iso_dir: String,
    /// UEFI (OVMF) firmware is installed on the node.
    #[serde(default)]
    pub ovmf: bool,
    /// swtpm is installed (VM TPM 2.0).
    #[serde(default)]
    pub swtpm: bool,
    /// KVM is available (CPU type "host").
    #[serde(default)]
    pub kvm: bool,
    /// Storage pools a VM disk can be created in (Create VM / Add disk).
    #[serde(default)]
    pub storage_pools: Vec<VmDiskPool>,
    #[serde(default)]
    pub iso_storages: Vec<IsoStorage>,
    #[serde(default)]
    pub default_iso_storage: String,
    #[serde(default)]
    pub host: HostCapabilities,
    #[serde(default)]
    pub default_networks: DefaultNetworks,
    /// Wired host interfaces a NIC can use directly as macvtap (no bridge).
    #[serde(default)]
    pub macvtap_uplinks: Vec<String>,
}

/// A storage pool offered for VM disks (`VmHostOptions::storage_pools`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VmDiskPool {
    pub id: String,
    pub name: String,
    pub storage_type: String,
    pub path: String,
    /// GB free.
    #[serde(default)]
    pub available: u64,
}

/// PUT /api/vms/:id/config body (absent fields stay as they are).
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct VmConfigUpdate {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cpus: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub memory: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hardware: Option<horcrux_common::VmHardware>,
}

pub async fn get_vm_host_options() -> Result<VmHostOptions, ApiError> {
    fetch_json("/vms/host-options").await
}

pub async fn get_vm(vm_id: &str) -> Result<VmConfig, ApiError> {
    fetch_json(&format!("/vms/{}", urlencoding::encode(vm_id))).await
}

/// `GET /api/vms/:id/tpm`: TPM model and whether its state exists.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct VmTpmStatus {
    pub enabled: bool,
    pub model: horcrux_common::TpmModel,
    pub state_present: bool,
    pub state_expected: bool,
    pub state_bytes: u64,
    pub blocked: bool,
}

pub async fn get_vm_tpm(vm_id: &str) -> Result<VmTpmStatus, ApiError> {
    fetch_json(&format!("/vms/{}/tpm", urlencoding::encode(vm_id))).await
}

/// `GET /api/vms/:id/last-exit`: why the VM's QEMU ended on its own.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct VmLastExitResponse {
    pub last_exit: Option<horcrux_common::VmLastExit>,
}

pub async fn get_vm_last_exit(vm_id: &str) -> Result<VmLastExitResponse, ApiError> {
    fetch_json(&format!("/vms/{}/last-exit", urlencoding::encode(vm_id))).await
}

/// `POST /api/vms/:id/tpm/reset`: delete the TPM state (explicit, confirmed).
pub async fn reset_vm_tpm(vm_id: &str) -> Result<VmTpmStatus, ApiError> {
    post_json(
        &format!("/vms/{}/tpm/reset", urlencoding::encode(vm_id)),
        &serde_json::json!({ "confirm_data_loss": true }),
    )
    .await
}

pub async fn update_vm_config(vm_id: &str, upd: &VmConfigUpdate) -> Result<VmConfig, ApiError> {
    put_json(&format!("/vms/{}/config", urlencoding::encode(vm_id)), upd).await
}

/// One edited field of a VM and what happens to it (`mode`: `live` = now,
/// `restart` = after the VM is started again, `blocked`).
#[derive(Debug, Clone, Default, Deserialize)]
pub struct VmApplyField {
    pub field: String,
    #[serde(default)]
    pub current: serde_json::Value,
    #[serde(default)]
    pub new: serde_json::Value,
    #[serde(default)]
    pub mode: String,
    #[serde(default)]
    pub reason: String,
    #[serde(default)]
    pub note: Option<String>,
    #[serde(default)]
    pub result: String,
}

/// `apply` of `PUT /vms/:id/config` (see docs/VM-API-PENDING.md).
#[derive(Debug, Clone, Default, Deserialize)]
pub struct VmApply {
    #[serde(default)]
    pub fields: Vec<VmApplyField>,
    #[serde(default)]
    pub applied: Vec<String>,
    #[serde(default)]
    pub pending_restart: Vec<String>,
}

/// The VM plus what happened to each edited field.
#[derive(Debug, Clone, Deserialize)]
pub struct VmConfigAnswer {
    #[serde(flatten)]
    pub config: VmConfig,
    #[serde(default)]
    pub apply: Option<VmApply>,
}

/// Save a VM's settings; for a running VM the answer says which fields
/// applied now and which wait for the next start.
pub async fn update_vm_config_answer(
    vm_id: &str,
    upd: &VmConfigUpdate,
) -> Result<VmConfigAnswer, ApiError> {
    put_json(&format!("/vms/{}/config", urlencoding::encode(vm_id)), upd).await
}

/// What saving `upd` would do, field by field; changes nothing.
pub async fn preview_vm_config(vm_id: &str, upd: &VmConfigUpdate) -> Result<VmApply, ApiError> {
    let a: VmConfigAnswer = put_json(
        &format!("/vms/{}/config?dry_run=1", urlencoding::encode(vm_id)),
        upd,
    )
    .await?;
    Ok(a.apply.unwrap_or_default())
}

/// One edit waiting for the next start of a VM.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct VmPendingEntry {
    pub field: String,
    #[serde(default)]
    pub current: serde_json::Value,
    #[serde(default)]
    pub pending: serde_json::Value,
    #[serde(default)]
    pub reason: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct VmPendingView {
    #[serde(default)]
    pub running: bool,
    #[serde(default)]
    pub pending: Vec<VmPendingEntry>,
    #[serde(default)]
    pub restart_required: bool,
}

pub async fn get_vm_pending(vm_id: &str) -> Result<VmPendingView, ApiError> {
    fetch_json(&format!("/vms/{}/pending", urlencoding::encode(vm_id))).await
}

/// Revert one waiting edit (`Some(field)`) or all of them.
pub async fn revert_vm_pending(
    vm_id: &str,
    field: Option<&str>,
) -> Result<VmPendingView, ApiError> {
    let path = match field {
        Some(f) => format!(
            "/vms/{}/pending/{}",
            urlencoding::encode(vm_id),
            urlencoding::encode(f)
        ),
        None => format!("/vms/{}/pending", urlencoding::encode(vm_id)),
    };
    let url = resolve_api_url(&path);
    let response = with_auth(reqwasm::http::Request::delete(&url))
        .send()
        .await
        .map_err(|e| ApiError {
            message: e.to_string(),
        })?;
    if response.ok() {
        let text = response.text().await.map_err(|e| ApiError {
            message: e.to_string(),
        })?;
        decode_body(&text)
    } else {
        Err(http_error(response).await)
    }
}

/// A person's name for a field key of the pending-change API
/// (`hardware.nets.1` -> "Network card 1").
pub fn pending_field_label(key: &str) -> String {
    match key {
        "name" => "Name".into(),
        "cpus" => "CPUs".into(),
        "memory" => "Memory (MB)".into(),
        "hardware.machine" => "Chipset".into(),
        "hardware.firmware" => "Firmware".into(),
        "hardware.tpm" => "TPM".into(),
        "hardware.balloon" => "Memory ballooning".into(),
        "hardware.cdrom" => "CD-ROM".into(),
        "hardware.boot" => "Boot order".into(),
        "hardware.cpu_type" => "CPU type".into(),
        "hardware.adv.max_cpus" => "Max CPUs".into(),
        "hardware.adv.max_memory_mb" => "Max memory (MB)".into(),
        "hardware.adv.hotplug_slots" => "Hot-plug slots".into(),
        k => {
            if let Some(n) = k.strip_prefix("hardware.nets.") {
                format!("Network card {n}")
            } else if let Some(r) = k.strip_prefix("disks.") {
                match r.split_once('.') {
                    Some((n, "size_gb")) => format!("Disk {n} size (GB)"),
                    _ => format!("New disk {r}"),
                }
            } else {
                k.trim_start_matches("hardware.")
                    .trim_start_matches("adv.")
                    .replace(['_', '.'], " ")
            }
        }
    }
}

/// A field value for people: `null` = off/none, a card or disk as a short summary.
pub fn pending_value_text(v: &serde_json::Value) -> String {
    match v {
        serde_json::Value::Null => "off".into(),
        serde_json::Value::Bool(true) => "on".into(),
        serde_json::Value::Bool(false) => "off".into(),
        serde_json::Value::String(s) => s.clone(),
        serde_json::Value::Number(n) => n.to_string(),
        serde_json::Value::Object(o) => {
            let g = |k: &str| o.get(k).map(pending_value_text).unwrap_or_default();
            if o.contains_key("bridge") {
                format!("{} on {}", g("model"), g("bridge"))
            } else if o.contains_key("size_gb") {
                format!("{} GB {}", g("size_gb"), g("bus"))
            } else {
                v.to_string()
            }
        }
        other => other.to_string(),
    }
}

/// ACPI shutdown; `force_stop` stops the VM if the guest ignores it.
pub async fn shutdown_vm(
    vm_id: &str,
    timeout: u64,
    force_stop: bool,
) -> Result<VmConfig, ApiError> {
    post_json(
        &format!("/vms/{}/shutdown", urlencoding::encode(vm_id)),
        &serde_json::json!({ "timeout": timeout, "force_stop": force_stop }),
    )
    .await
}

pub async fn reboot_vm(vm_id: &str) -> Result<VmConfig, ApiError> {
    post_json(
        &format!("/vms/{}/reboot", urlencoding::encode(vm_id)),
        &serde_json::json!({}),
    )
    .await
}

/// POST /api/vms/:id/disks body.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct VmDiskSpec {
    pub size_gb: u64,
    pub bus: String,
    pub cache: String,
    pub discard: bool,
    pub ssd: bool,
    pub iothread: bool,
    /// Storage pool id; `None` = the VM storage directory.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub storage: Option<String>,
}

/// PUT /api/vms/:id/disks/:index body (absent fields stay as they are).
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct VmDiskUpdate {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub size_gb: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bus: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub discard: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ssd: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub iothread: Option<bool>,
    /// Guest PCI position (`0x0a`, `pci.3:0x01`); `""` clears it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pci: Option<String>,
    /// I/O limits replacing the disk's current ones (all-empty = unlimited);
    /// a running VM takes them at once.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub throttle: Option<horcrux_common::DiskThrottle>,
}

pub async fn add_vm_disk(vm_id: &str, spec: &VmDiskSpec) -> Result<VmConfig, ApiError> {
    post_json(&format!("/vms/{}/disks", urlencoding::encode(vm_id)), spec).await
}

pub async fn update_vm_disk(
    vm_id: &str,
    index: usize,
    upd: &VmDiskUpdate,
) -> Result<VmConfig, ApiError> {
    put_json(
        &format!("/vms/{}/disks/{index}", urlencoding::encode(vm_id)),
        upd,
    )
    .await
}

/// Detach disk `index`; `delete_file` also deletes its image.
pub async fn remove_vm_disk(vm_id: &str, index: usize, delete_file: bool) -> Result<(), ApiError> {
    delete_json(&format!(
        "/vms/{}/disks/{index}?delete_file={delete_file}",
        urlencoding::encode(vm_id)
    ))
    .await
}

/// Pause a running VM (its CPUs stop; memory stays). `POST /api/vms/:id/pause`.
pub async fn pause_vm(vm_id: &str) -> Result<VmConfig, ApiError> {
    post_json(
        &format!("/vms/{}/pause", urlencoding::encode(vm_id)),
        &serde_json::json!({}),
    )
    .await
}

/// Resume a paused VM. `POST /api/vms/:id/resume`.
pub async fn resume_vm(vm_id: &str) -> Result<VmConfig, ApiError> {
    post_json(
        &format!("/vms/{}/resume", urlencoding::encode(vm_id)),
        &serde_json::json!({}),
    )
    .await
}

pub async fn reset_vm(vm_id: &str) -> Result<VmConfig, ApiError> {
    post_json(
        &format!("/vms/{}/reset", urlencoding::encode(vm_id)),
        &serde_json::json!({}),
    )
    .await
}

pub async fn list_isos() -> Result<Vec<IsoFile>, ApiError> {
    fetch_json("/storage/isos").await
}

/// Download an ISO from a URL into `storage` (`""` = image library),
/// optionally verified against `sha256`.
pub async fn download_iso(
    url: &str,
    filename: Option<&str>,
    storage: &str,
    sha256: Option<&str>,
) -> Result<IsoFile, ApiError> {
    post_json(
        "/storage/isos/download",
        &serde_json::json!({ "url": url, "filename": filename, "storage": storage, "sha256": sha256 }),
    )
    .await
}

/// Upload a browser `File` into the ISO directory of `storage` (`""` =
/// image library) as the raw request body, optionally verified against `sha256`.
pub async fn upload_iso(
    storage: &str,
    file: web_sys::File,
    sha256: Option<&str>,
) -> Result<IsoFile, ApiError> {
    let mut q = format!(
        "/storage/isos/upload?filename={}&storage={}",
        urlencoding::encode(&file.name()),
        urlencoding::encode(storage)
    );
    if let Some(h) = sha256 {
        q.push_str(&format!("&sha256={}", urlencoding::encode(h)));
    }
    let url = resolve_api_url(&q);
    let response = with_auth(reqwasm::http::Request::post(&url))
        .body(file)
        .send()
        .await
        .map_err(|e| ApiError {
            message: e.to_string(),
        })?;
    if response.ok() {
        let text = response.text().await.map_err(|e| ApiError {
            message: e.to_string(),
        })?;
        decode_body(&text)
    } else {
        Err(http_error(response).await)
    }
}

pub async fn delete_iso(name: &str, storage: &str) -> Result<(), ApiError> {
    delete_json(&format!(
        "/storage/isos/{}?storage={}",
        urlencoding::encode(name),
        urlencoding::encode(storage)
    ))
    .await
}

// Storage content types (Infrastructure > Storage Content) - crates/horcrux-api-handlers/src/handlers/storage_content.rs.

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct ContentTypeInfo {
    pub id: String,
    pub label: String,
    pub dir: String,
    pub extensions: Vec<String>,
    pub uploadable: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct ContentItem {
    pub content: String,
    pub name: String,
    pub size: u64,
    pub path: String,
    pub modified: i64,
}

pub async fn get_content_types() -> Result<Vec<ContentTypeInfo>, ApiError> {
    fetch_json("/storage/content-types").await
}

pub async fn list_pool_content(pool: &str, content: &str) -> Result<Vec<ContentItem>, ApiError> {
    fetch_json(&format!(
        "/storage/pools/{}/content?content={}",
        urlencoding::encode(pool),
        urlencoding::encode(content)
    ))
    .await
}

pub async fn delete_pool_content(pool: &str, content: &str, name: &str) -> Result<(), ApiError> {
    delete_json(&format!(
        "/storage/pools/{}/content/{}/{}",
        urlencoding::encode(pool),
        urlencoding::encode(content),
        urlencoding::encode(name)
    ))
    .await
}

/// Upload a browser `File` as the raw request body (streamed by the browser,
/// not read into memory).
pub async fn upload_pool_content(
    pool: &str,
    content: &str,
    file: web_sys::File,
) -> Result<ContentItem, ApiError> {
    let url = resolve_api_url(&format!(
        "/storage/pools/{}/upload?content={}&filename={}",
        urlencoding::encode(pool),
        urlencoding::encode(content),
        urlencoding::encode(&file.name())
    ));
    let response = with_auth(reqwasm::http::Request::post(&url))
        .body(file)
        .send()
        .await
        .map_err(|e| ApiError {
            message: e.to_string(),
        })?;
    if response.ok() {
        let text = response.text().await.map_err(|e| ApiError {
            message: e.to_string(),
        })?;
        decode_body(&text)
    } else {
        Err(http_error(response).await)
    }
}

// Resource pools (Datacenter > Pools) - horcrux-api/src/api/resource_pools.rs.

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct ResourcePool {
    pub id: String,
    #[serde(default)]
    pub comment: String,
    #[serde(default)]
    pub vms: Vec<String>,
    #[serde(default)]
    pub containers: Vec<String>,
    #[serde(default)]
    pub storages: Vec<String>,
}

pub async fn list_resource_pools() -> Result<Vec<ResourcePool>, ApiError> {
    fetch_json("/pools").await
}

pub async fn create_resource_pool(pool: &ResourcePool) -> Result<ResourcePool, ApiError> {
    post_json("/pools", pool).await
}

pub async fn update_resource_pool(pool: &ResourcePool) -> Result<ResourcePool, ApiError> {
    put_json(
        &format!("/pools/{}", urlencoding::encode(&pool.id)),
        &serde_json::json!({
            "comment": pool.comment,
            "vms": pool.vms,
            "containers": pool.containers,
            "storages": pool.storages,
        }),
    )
    .await
}

pub async fn delete_resource_pool(id: &str) -> Result<(), ApiError> {
    delete_json(&format!("/pools/{}", urlencoding::encode(id))).await
}

// Firewall objects (Network > Firewall Objects) - horcrux-api/src/api/firewall_objects.rs.

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct FwIpSet {
    pub name: String,
    #[serde(default)]
    pub comment: String,
    #[serde(default)]
    pub entries: Vec<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct FwAlias {
    pub name: String,
    pub cidr: String,
    #[serde(default)]
    pub comment: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct FwOptions {
    pub policy_in: String,
    pub policy_out: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct FwMacro {
    pub name: String,
    pub description: String,
    pub rules: Vec<(String, String)>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct FwLogEntry {
    pub time: String,
    pub iface_in: String,
    pub iface_out: String,
    pub src: String,
    pub dst: String,
    pub proto: String,
    pub sport: String,
    pub dport: String,
    pub raw: String,
}

pub async fn list_fw_ipsets() -> Result<Vec<FwIpSet>, ApiError> {
    fetch_json("/firewall/ipsets").await
}
pub async fn create_fw_ipset(set: &FwIpSet) -> Result<FwIpSet, ApiError> {
    post_json("/firewall/ipsets", set).await
}
pub async fn delete_fw_ipset(name: &str) -> Result<(), ApiError> {
    delete_json(&format!("/firewall/ipsets/{}", urlencoding::encode(name))).await
}
pub async fn add_fw_ipset_entry(name: &str, cidr: &str) -> Result<FwIpSet, ApiError> {
    post_json(
        &format!("/firewall/ipsets/{}/entries", urlencoding::encode(name)),
        &serde_json::json!({ "cidr": cidr }),
    )
    .await
}
pub async fn remove_fw_ipset_entry(name: &str, cidr: &str) -> Result<(), ApiError> {
    delete_json(&format!(
        "/firewall/ipsets/{}/entries/{}",
        urlencoding::encode(name),
        urlencoding::encode(cidr)
    ))
    .await
}
pub async fn list_fw_aliases() -> Result<Vec<FwAlias>, ApiError> {
    fetch_json("/firewall/aliases").await
}
pub async fn create_fw_alias(a: &FwAlias) -> Result<FwAlias, ApiError> {
    post_json("/firewall/aliases", a).await
}
pub async fn delete_fw_alias(name: &str) -> Result<(), ApiError> {
    delete_json(&format!("/firewall/aliases/{}", urlencoding::encode(name))).await
}
pub async fn list_fw_macros() -> Result<Vec<FwMacro>, ApiError> {
    fetch_json("/firewall/macros").await
}
pub async fn get_fw_options() -> Result<FwOptions, ApiError> {
    fetch_json("/firewall/options").await
}
pub async fn set_fw_options(o: &FwOptions) -> Result<FwOptions, ApiError> {
    put_json("/firewall/options", o).await
}
pub async fn get_fw_log(limit: usize) -> Result<Vec<FwLogEntry>, ApiError> {
    fetch_json(&format!("/firewall/log?limit={limit}")).await
}
pub async fn apply_datacenter_firewall() -> Result<(), ApiError> {
    post_json_no_response("/firewall/datacenter/apply", &serde_json::json!({})).await
}

// Inventory: search, tags, tree (Resources, VM detail) - horcrux-api/src/api/inventory.rs.

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct InvResource {
    pub kind: String,
    pub id: String,
    pub name: String,
    pub status: String,
    pub tags: Vec<String>,
    pub pool: Option<String>,
    pub link: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct InvTreeNode {
    pub kind: String,
    pub id: String,
    pub name: String,
    pub status: String,
    pub tags: Vec<String>,
    pub link: String,
    pub children: Vec<InvTreeNode>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct InvTagCount {
    pub tag: String,
    pub count: usize,
}

pub async fn search_resources(
    q: &str,
    kind: &str,
    tag: &str,
    status: &str,
) -> Result<Vec<InvResource>, ApiError> {
    fetch_json(&format!(
        "/search?q={}&kind={}&tag={}&status={}",
        urlencoding::encode(q),
        urlencoding::encode(kind),
        urlencoding::encode(tag),
        urlencoding::encode(status)
    ))
    .await
}

pub async fn get_resource_tree() -> Result<InvTreeNode, ApiError> {
    fetch_json("/tree").await
}

pub async fn list_inventory_tags() -> Result<Vec<InvTagCount>, ApiError> {
    fetch_json("/tags").await
}

pub async fn put_guest_tags(
    kind: &str,
    id: &str,
    tags: &[String],
) -> Result<Vec<String>, ApiError> {
    let base = if kind == "container" {
        "containers"
    } else {
        "vms"
    };
    put_json(
        &format!("/{base}/{}/tags", urlencoding::encode(id)),
        &serde_json::json!({ "tags": tags }),
    )
    .await
}

/// Human-readable byte size.
pub fn human_bytes(n: u64) -> String {
    const U: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut v = n as f64;
    let mut i = 0;
    while v >= 1024.0 && i < U.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    if i == 0 {
        format!("{n} B")
    } else {
        format!("{v:.1} {}", U[i])
    }
}

// Host bridges (Infrastructure > Host Bridges) - crates/horcrux-api-handlers/src/handlers/host_net.rs.

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct BridgeInfo {
    pub name: String,
    pub vlan_aware: bool,
    pub up: bool,
    pub ports: Vec<String>,
    pub addresses: Vec<String>,
    /// VLAN ids the kernel has on each uplink port (compressed ranges).
    #[serde(default)]
    pub port_vlans: std::collections::BTreeMap<String, Vec<String>>,
    pub managed: bool,
    #[serde(default)]
    pub comment: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct NewBridge {
    pub name: String,
    pub vlan_aware: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub address: Option<String>,
    pub ports: Vec<String>,
    /// VLAN ids / ranges ("20", "100-110") trunked on every port.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub trunk_vlans: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub comment: Option<String>,
}

/// PUT /api/network/bridges/:name - change the trunk VLANs on the live bridge.
/// PUT /api/network/bridges/:name with the editable fields of a managed
/// bridge (address "" removes it; ports replace the list).
pub async fn update_bridge(
    name: &str,
    address: &str,
    ports: &[String],
    comment: &str,
    revert_after_secs: u64,
) -> Result<serde_json::Value, ApiError> {
    put_json(
        &format!(
            "/network/bridges/{}?revert_after={revert_after_secs}",
            urlencoding::encode(name)
        ),
        &serde_json::json!({ "address": address, "ports": ports, "comment": comment }),
    )
    .await
}

/// Keep a bridge change made with a revert timer.
pub async fn confirm_bridge_change(name: &str) -> Result<(), ApiError> {
    post_json_no_response(
        &format!("/network/bridges/{}/confirm", urlencoding::encode(name)),
        &serde_json::json!({}),
    )
    .await
}

pub async fn set_bridge_trunk_vlans(
    name: &str,
    vlans: &[String],
) -> Result<serde_json::Value, ApiError> {
    put_json(
        &format!("/network/bridges/{}", urlencoding::encode(name)),
        &serde_json::json!({ "trunk_vlans": vlans }),
    )
    .await
}

pub async fn list_bridges() -> Result<Vec<BridgeInfo>, ApiError> {
    fetch_json("/network/bridges").await
}

/// A host network interface (`GET /api/network/interfaces`).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Default)]
pub struct HostInterface {
    pub name: String,
    pub kind: String,
    pub state: String,
    #[serde(default)]
    pub carrier: bool,
    #[serde(default)]
    pub mac: Option<String>,
    #[serde(default)]
    pub mtu: u32,
    #[serde(default)]
    pub speed_mbps: Option<u32>,
    #[serde(default)]
    pub master: Option<String>,
    #[serde(default)]
    pub vlan_parent: Option<String>,
    #[serde(default)]
    pub vlan_id: Option<u16>,
    #[serde(default)]
    pub addresses: Vec<String>,
    #[serde(default)]
    pub bridge_port_ok: bool,
    #[serde(default)]
    pub bridge_port_note: Option<String>,
}

pub async fn list_host_interfaces() -> Result<Vec<HostInterface>, ApiError> {
    fetch_json("/network/interfaces").await
}

/// A Horcrux-managed VLAN interface (`/api/network/vlans`).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Default)]
pub struct ManagedVlan {
    #[serde(default)]
    pub name: String,
    pub parent: String,
    pub id: u16,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub address: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub comment: Option<String>,
}

pub async fn list_vlans() -> Result<Vec<ManagedVlan>, ApiError> {
    fetch_json("/network/vlans").await
}

pub async fn create_vlan(v: &ManagedVlan) -> Result<ManagedVlan, ApiError> {
    post_json("/network/vlans", v).await
}

pub async fn delete_vlan(name: &str) -> Result<(), ApiError> {
    delete_json(&format!("/network/vlans/{}", urlencoding::encode(name))).await
}

/// A Horcrux-managed Linux bond (`/api/network/bonds`).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Default)]
pub struct ManagedBond {
    pub name: String,
    #[serde(default)]
    pub mode: String,
    pub slaves: Vec<String>,
    #[serde(default)]
    pub miimon: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub xmit_hash_policy: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub address: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub comment: Option<String>,
}

pub async fn list_bonds() -> Result<Vec<ManagedBond>, ApiError> {
    fetch_json("/network/bonds").await
}

pub async fn create_bond(b: &ManagedBond) -> Result<ManagedBond, ApiError> {
    post_json("/network/bonds", b).await
}

pub async fn delete_bond(name: &str) -> Result<(), ApiError> {
    delete_json(&format!("/network/bonds/{}", urlencoding::encode(name))).await
}

pub async fn create_bridge(b: &NewBridge) -> Result<NewBridge, ApiError> {
    post_json("/network/bridges", b).await
}

pub async fn delete_bridge(name: &str) -> Result<(), ApiError> {
    delete_json(&format!("/network/bridges/{}", urlencoding::encode(name))).await
}

// Management link (Infrastructure > Management Link) - horcrux-api/src/api/mgmt_net.rs.

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct MgmtBond {
    pub name: String,
    pub mode: String,
    pub miimon: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub xmit_hash_policy: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lacp_rate: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub primary: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct MgmtRecord {
    #[serde(default)]
    pub version: u32,
    pub interfaces: Vec<String>,
    #[serde(default)]
    pub bond: Option<MgmtBond>,
    #[serde(default)]
    pub vlan: Option<u16>,
    #[serde(default)]
    pub address_interface: String,
    #[serde(default)]
    pub mode: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub address: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gateway: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dns: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stack: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Default)]
pub struct MgmtMember {
    pub name: String,
    #[serde(default)]
    pub link: String,
    #[serde(default)]
    pub aggregator_id: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Default)]
pub struct MgmtLive {
    #[serde(default)]
    pub bond_mode: Option<String>,
    #[serde(default)]
    pub active_member: Option<String>,
    #[serde(default)]
    pub lacp_partner: Option<String>,
    #[serde(default)]
    pub members: Vec<MgmtMember>,
    #[serde(default)]
    pub addresses: Vec<String>,
    #[serde(default)]
    pub address_interface_up: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct MgmtView {
    pub record: MgmtRecord,
    #[serde(default)]
    pub live: MgmtLive,
    #[serde(default)]
    pub bond_modes: Vec<String>,
    #[serde(default)]
    pub hash_policies: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct MgmtUpdateResult {
    pub record: MgmtRecord,
    #[serde(default)]
    pub applied: bool,
    #[serde(default)]
    pub log: Vec<String>,
}

/// GET /api/network/management - recorded layout + live state (424 when not recorded).
pub async fn get_mgmt_link() -> Result<MgmtView, ApiError> {
    fetch_json("/network/management").await
}

/// PUT /api/network/management - write the layout for the next boot (or apply now).
pub async fn set_mgmt_link(
    record: &MgmtRecord,
    apply_now: bool,
) -> Result<MgmtUpdateResult, ApiError> {
    put_json(
        "/network/management",
        &serde_json::json!({ "record": record, "apply_now": apply_now }),
    )
    .await
}

// DHCP + DNS per network (Infrastructure > DHCP & DNS) - crates/horcrux-api-handlers/src/handlers/net_dhcp.rs.

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct DhcpStaticLease {
    pub mac: String,
    pub ip: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hostname: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct DhcpNetwork {
    #[serde(default)]
    pub id: String,
    pub bridge: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vlan: Option<u16>,
    pub address: String,
    pub range_start: String,
    pub range_end: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gateway: Option<String>,
    #[serde(default)]
    pub dns_servers: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub domain: Option<String>,
    #[serde(default)]
    pub lease_time: String,
    #[serde(default)]
    pub dns_enabled: bool,
    #[serde(default)]
    pub upstream_dns: Vec<String>,
    #[serde(default)]
    pub static_leases: Vec<DhcpStaticLease>,
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub serve_node: String,
    // read-only, set by the server
    #[serde(default, skip_serializing)]
    pub iface: String,
    #[serde(default, skip_serializing)]
    pub serving_here: bool,
    #[serde(default, skip_serializing)]
    pub running: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct DhcpLease {
    pub expires: i64,
    pub mac: String,
    pub ip: String,
    #[serde(default)]
    pub hostname: Option<String>,
}

pub async fn list_dhcp_networks() -> Result<Vec<DhcpNetwork>, ApiError> {
    fetch_json("/network/dhcp").await
}

pub async fn create_dhcp_network(n: &DhcpNetwork) -> Result<DhcpNetwork, ApiError> {
    post_json("/network/dhcp", n).await
}

pub async fn delete_dhcp_network(id: &str) -> Result<(), ApiError> {
    delete_json(&format!("/network/dhcp/{}", urlencoding::encode(id))).await
}

pub async fn add_dhcp_static_lease(id: &str, l: &DhcpStaticLease) -> Result<DhcpNetwork, ApiError> {
    post_json(
        &format!("/network/dhcp/{}/static-leases", urlencoding::encode(id)),
        l,
    )
    .await
}

pub async fn delete_dhcp_static_lease(id: &str, mac: &str) -> Result<(), ApiError> {
    delete_json(&format!(
        "/network/dhcp/{}/static-leases/{}",
        urlencoding::encode(id),
        urlencoding::encode(mac)
    ))
    .await
}

pub async fn dhcp_leases(id: &str) -> Result<Vec<DhcpLease>, ApiError> {
    fetch_json(&format!("/network/dhcp/{}/leases", urlencoding::encode(id))).await
}

// VM firewall (VM Hardware page) - /api/vms/:id/firewall/rules.

/// A firewall rule (`firewall::FirewallRule` on the server).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct GuestFirewallRule {
    pub id: String,
    pub enabled: bool,
    /// ACCEPT, DROP, REJECT
    pub action: String,
    /// "in" = to the guest, "out" = from it
    pub direction: String,
    /// tcp, udp, icmp, icmpv6, any (null = any)
    pub protocol: Option<String>,
    pub source: Option<String>,
    pub dest: Option<String>,
    pub sport: Option<String>,
    pub dport: Option<String>,
    pub comment: Option<String>,
    pub log: bool,
    pub position: u32,
}

/// GET /api/containers/:id/firewall/rules
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct ContainerFirewall {
    pub rules: Vec<GuestFirewallRule>,
    pub interface_prefix: String,
    pub interfaces: Vec<String>,
}

pub async fn get_container_firewall(ct_id: &str) -> Result<ContainerFirewall, ApiError> {
    fetch_json(&format!(
        "/containers/{}/firewall/rules",
        urlencoding::encode(ct_id)
    ))
    .await
}

pub async fn add_container_firewall(
    ct_id: &str,
    rule: &GuestFirewallRule,
) -> Result<GuestFirewallRule, ApiError> {
    post_json(
        &format!("/containers/{}/firewall/rules", urlencoding::encode(ct_id)),
        rule,
    )
    .await
}

pub async fn delete_container_firewall(ct_id: &str, rule_id: &str) -> Result<(), ApiError> {
    delete_json(&format!(
        "/containers/{}/firewall/rules/{}",
        urlencoding::encode(ct_id),
        urlencoding::encode(rule_id)
    ))
    .await
}

pub async fn list_vm_firewall(vm_id: &str) -> Result<Vec<GuestFirewallRule>, ApiError> {
    fetch_json(&format!(
        "/vms/{}/firewall/rules",
        urlencoding::encode(vm_id)
    ))
    .await
}

pub async fn add_vm_firewall(
    vm_id: &str,
    rule: &GuestFirewallRule,
) -> Result<GuestFirewallRule, ApiError> {
    post_json(
        &format!("/vms/{}/firewall/rules", urlencoding::encode(vm_id)),
        rule,
    )
    .await
}

pub async fn delete_vm_firewall(vm_id: &str, rule_id: &str) -> Result<(), ApiError> {
    delete_json(&format!(
        "/vms/{}/firewall/rules/{}",
        urlencoding::encode(vm_id),
        urlencoding::encode(rule_id)
    ))
    .await
}

// ---- HA failover: cluster create/join, fencing devices, HA events ---------

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct FencingDeviceView {
    pub id: String,
    pub node: String,
    pub agent_type: String,
    pub address: String,
    #[serde(default)]
    pub username: Option<String>,
    #[serde(default)]
    pub has_password: bool,
    #[serde(default)]
    pub priority: u32,
}

#[derive(Debug, Clone, Serialize)]
pub struct NewFencingDevice {
    pub id: String,
    pub node: String,
    pub agent_type: String,
    pub address: String,
    pub username: Option<String>,
    pub password: Option<String>,
    pub port: Option<u16>,
    pub options: std::collections::HashMap<String, String>,
    pub priority: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct HaEventView {
    pub timestamp: String,
    pub vm_id: String,
    pub node: String,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ClusterStatusView {
    pub name: Option<String>,
    pub total_nodes: usize,
    pub online_nodes: usize,
    pub has_quorum: Option<bool>,
}

#[derive(Debug, Clone, Serialize)]
pub struct CreateClusterRequest {
    pub name: String,
    pub address: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct JoinClusterRequest {
    pub peer: String,
    pub username: String,
    pub password: String,
    pub address: String,
}

pub async fn get_cluster_status_view() -> Result<ClusterStatusView, ApiError> {
    fetch_json("/cluster/status").await
}

pub async fn create_cluster(request: &CreateClusterRequest) -> Result<(), ApiError> {
    post_json_no_response("/cluster/create", request).await
}

pub async fn join_cluster(request: &JoinClusterRequest) -> Result<(), ApiError> {
    post_json_no_response("/cluster/join", request).await
}

pub async fn list_fencing_devices() -> Result<Vec<FencingDeviceView>, ApiError> {
    fetch_json("/ha/fencing/devices").await
}

pub async fn add_fencing_device(device: &NewFencingDevice) -> Result<(), ApiError> {
    post_json_no_response("/ha/fencing/devices", device).await
}

pub async fn delete_fencing_device(id: &str) -> Result<(), ApiError> {
    delete_json(&format!("/ha/fencing/devices/{}", id)).await
}

pub async fn list_ha_events() -> Result<Vec<HaEventView>, ApiError> {
    fetch_json("/ha/events?limit=50").await
}

// ---------------------------------------------------------------------------
// Guest power: save state on host shutdown, resume on boot
// (`/api/nodes/guest-power`, `/api/{vms,containers}/:id/{save,resume}-state`).
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct NodePower {
    pub stop_action: String,
    pub start_action: String,
    pub start_delay_secs: u32,
    pub save_dir: Option<String>,
    pub save_timeout_secs: u64,
    pub shutdown_timeout_secs: u64,
    pub max_parallel: usize,
    pub drain_on_shutdown: bool,
    pub drain_timeout_secs: u64,
    #[serde(default = "default_save_fallback")]
    pub save_fallback: String,
    #[serde(default = "default_save_encryption")]
    pub save_encryption: String,
    #[serde(default)]
    pub resume_stagger_secs: u32,
    #[serde(default = "default_stop_margin")]
    pub stop_margin_secs: u64,
    /// A passthrough VM hibernates itself through the guest tools.
    #[serde(default = "default_true")]
    pub guest_hibernate: bool,
    #[serde(default = "default_hibernate_timeout")]
    pub hibernate_timeout_secs: u64,
    #[serde(default = "default_hibernate_probe")]
    pub hibernate_probe_secs: u64,
    #[serde(default = "default_agent_linux")]
    pub guest_agent_path_linux: String,
    #[serde(default = "default_agent_windows")]
    pub guest_agent_path_windows: String,
}

fn default_hibernate_timeout() -> u64 {
    300
}
fn default_hibernate_probe() -> u64 {
    15
}
fn default_agent_linux() -> String {
    "/usr/bin/horcrux-guest-agent".into()
}
fn default_agent_windows() -> String {
    r"C:\Program Files\Horcrux\Guest Tools\horcrux-guest-agent.exe".into()
}

fn default_save_fallback() -> String {
    "shutdown".into()
}
fn default_save_encryption() -> String {
    "require".into()
}
fn default_stop_margin() -> u64 {
    60
}

/// What a directory is stored on (saved memory needs encrypted storage).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct SaveTarget {
    pub kind: String,
    pub encrypted: bool,
    pub detail: String,
}

/// A guest's power settings and what the host shutdown will really do.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct GuestPolicyView {
    #[serde(rename = "override")]
    pub overrides: GuestPowerOverride,
    pub effective: GuestPowerEffective,
    #[serde(default)]
    pub host_stop_action: String,
    #[serde(default)]
    pub host_stop_reason: Option<String>,
}

pub async fn guest_power_policy(kind: &str, id: &str) -> Result<GuestPolicyView, ApiError> {
    fetch_json(&format!("/{}/{}/power-policy", guest_base(kind), id)).await
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Default)]
pub struct GuestPowerOverride {
    pub stop_action: Option<String>,
    pub start_action: Option<String>,
    pub start_delay_secs: Option<u32>,
    pub start_order: Option<i32>,
    pub save_dir: Option<String>,
    /// Hibernate through the guest tools when state cannot be saved
    /// (passthrough hardware); None = node default.
    #[serde(default)]
    pub guest_hibernate: Option<bool>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct GuestPowerEffective {
    pub stop_action: String,
    pub start_action: String,
    pub start_delay_secs: u32,
    pub start_order: i32,
    pub save_dir: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct SavedState {
    pub kind: String,
    pub id: String,
    pub name: String,
    pub runtime: String,
    pub saved_at: String,
    pub mechanism: String,
    pub size_bytes: Option<u64>,
    pub state_dir: String,
    #[serde(default)]
    pub note: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct PowerResult {
    pub at: String,
    pub phase: String,
    pub action: String,
    pub ok: bool,
    pub message: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct PowerGuest {
    pub kind: String,
    pub id: String,
    pub name: String,
    pub runtime: String,
    pub status: String,
    pub policy: GuestPowerEffective,
    #[serde(rename = "override")]
    pub overrides: GuestPowerOverride,
    pub saved: Option<SavedState>,
    pub can_save: bool,
    pub save_blocker: Option<String>,
    pub last_result: Option<PowerResult>,
    #[serde(default)]
    pub host_stop_action: String,
    #[serde(default)]
    pub host_stop_reason: Option<String>,
    /// Can the guest hibernate itself (passthrough VMs only; None = not asked).
    #[serde(default)]
    pub can_hibernate: Option<bool>,
    #[serde(default)]
    pub hibernate_detail: Option<String>,
    /// VMs with host devices: what the kernel says about saving their state.
    #[serde(default)]
    pub device_save: Option<DeviceSaveInfo>,
}

/// `possible | unverified | impossible | not_applicable`, per device.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct DeviceSaveInfo {
    pub verdict: String,
    #[serde(default)]
    pub code: Option<String>,
    #[serde(default)]
    pub reason: Option<String>,
    #[serde(default)]
    pub devices: Vec<DeviceSaveDevice>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct DeviceSaveDevice {
    pub device: String,
    pub kind: String,
    #[serde(default)]
    pub driver: Option<String>,
    pub migration: DeviceMigration,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct DeviceMigration {
    pub state: String,
    #[serde(default)]
    pub reason: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct CriuInfo {
    pub available: bool,
    pub version: Option<String>,
    pub error: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct RuntimeSupport {
    pub supported: bool,
    pub mechanism: String,
    pub reason: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct PowerCapabilities {
    pub kvm: bool,
    pub criu: CriuInfo,
    pub runtimes: std::collections::BTreeMap<String, RuntimeSupport>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct PowerOverview {
    pub node: NodePower,
    pub capabilities: PowerCapabilities,
    pub guests: Vec<PowerGuest>,
    #[serde(default)]
    pub last_stop: Option<serde_json::Value>,
    #[serde(default)]
    pub save_target: Option<SaveTarget>,
    /// The encrypted save location and its one-click fix.
    #[serde(default)]
    pub save_location: Option<SaveLocation>,
    #[serde(default)]
    pub stop_budget_secs: u64,
    #[serde(default)]
    pub stop_budget_warning: Option<String>,
}

/// The encrypted place saved memory goes to (`GET /nodes/guest-power/save-location`).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Default)]
pub struct SaveLocation {
    pub ready: bool,
    pub target: String,
    #[serde(default)]
    pub can_create: bool,
    #[serde(default)]
    pub method: Option<String>,
    #[serde(default)]
    pub plan: Option<String>,
    #[serde(default)]
    pub blocker: Option<String>,
    #[serde(default)]
    pub fix: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct CreateSaveLocationResult {
    pub location: SaveLocation,
    #[serde(default)]
    pub guests: Vec<PowerGuest>,
}

/// "Create encrypted save location" (or unlock the one that exists).
pub async fn create_save_location() -> Result<CreateSaveLocationResult, ApiError> {
    post_json("/nodes/guest-power/save-location", &serde_json::json!({})).await
}

fn guest_base(kind: &str) -> &'static str {
    if kind == "vm" {
        "vms"
    } else {
        "containers"
    }
}

pub async fn power_overview() -> Result<PowerOverview, ApiError> {
    fetch_json("/nodes/guest-power").await
}

pub async fn put_node_power(p: &NodePower) -> Result<NodePower, ApiError> {
    put_json("/nodes/guest-power", p).await
}

pub async fn put_guest_power(
    kind: &str,
    id: &str,
    o: &GuestPowerOverride,
) -> Result<serde_json::Value, ApiError> {
    put_json(&format!("/{}/{}/power-policy", guest_base(kind), id), o).await
}

pub async fn save_guest_state(kind: &str, id: &str) -> Result<SavedState, ApiError> {
    post_json(
        &format!("/{}/{}/save-state", guest_base(kind), id),
        &serde_json::json!({}),
    )
    .await
}

pub async fn resume_guest_state(kind: &str, id: &str) -> Result<PowerGuest, ApiError> {
    post_json(
        &format!("/{}/{}/resume-state", guest_base(kind), id),
        &serde_json::json!({}),
    )
    .await
}

pub async fn discard_guest_state(kind: &str, id: &str) -> Result<(), ApiError> {
    delete_json(&format!("/{}/{}/saved-state", guest_base(kind), id)).await
}

pub async fn hibernate_vm(id: &str) -> Result<serde_json::Value, ApiError> {
    post_json(&format!("/vms/{id}/hibernate"), &serde_json::json!({})).await
}

pub async fn boot_saved_guests() -> Result<serde_json::Value, ApiError> {
    post_json("/nodes/guest-power/boot-guests", &serde_json::json!({})).await
}

// ---------------------------------------------------------------------------
// Cluster maintenance (drain), rebalance and placement rules
// (`/api/nodes/maintenance`, `/api/cluster/rebalance`, `/api/cluster/moves`).
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Default)]
pub struct PlanMove {
    pub guest_id: String,
    pub name: String,
    pub from: String,
    pub to: String,
    pub reason: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Default)]
pub struct PlanUnplaced {
    pub guest_id: String,
    pub name: String,
    pub reason: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Default)]
pub struct MovePlan {
    #[serde(default)]
    pub moves: Vec<PlanMove>,
    #[serde(default)]
    pub unplaced: Vec<PlanUnplaced>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Default)]
pub struct MoveOutcome {
    pub guest_id: String,
    pub name: String,
    pub from: String,
    pub to: String,
    pub reason: String,
    pub status: String,
    pub job_id: Option<String>,
    pub progress: u32,
    pub error: Option<String>,
}

/// POST /api/containers/:id/migrate: move a container to another node
/// (runs in the background; the answer is the started move).
pub async fn migrate_container(id: &str, target_node: &str) -> Result<MoveOutcome, ApiError> {
    post_json(
        &format!("/containers/{}/migrate", urlencoding::encode(id)),
        &serde_json::json!({ "target_node": target_node }),
    )
    .await
}

/// GET /api/containers/:id/migrate: the current or last manual move.
pub async fn container_migration(id: &str) -> Result<Option<MoveOutcome>, ApiError> {
    fetch_json(&format!("/containers/{}/migrate", urlencoding::encode(id))).await
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Default)]
pub struct MoveRun {
    pub kind: String,
    pub started_at: String,
    pub finished_at: Option<String>,
    pub status: String,
    #[serde(default)]
    pub plan: MovePlan,
    #[serde(default)]
    pub results: Vec<MoveOutcome>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Default)]
pub struct MaintenanceState {
    pub enabled: bool,
    pub since: Option<String>,
    pub reason: Option<String>,
    pub drain: Option<MoveRun>,
    #[serde(default)]
    pub clustered: bool,
    /// The node this state belongs to.
    #[serde(default)]
    pub node: String,
    /// Guests the drain moved away (leaving with `origin` brings them back).
    #[serde(default)]
    pub origins: Vec<MaintenanceOrigin>,
    /// This node's own return policy (None = the cluster default).
    #[serde(default)]
    pub return_policy: Option<String>,
    /// The policy leaving maintenance would apply now.
    #[serde(default)]
    pub effective_return_policy: String,
    /// The last exit (guests brought back, or the rebalance it started).
    #[serde(default)]
    pub exit: Option<MoveRun>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Default)]
pub struct MaintenanceOrigin {
    pub guest_id: String,
    pub name: String,
    pub origin: String,
    pub moved_to: String,
    #[serde(default)]
    pub at: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Default)]
pub struct MaintenanceSettings {
    pub return_policy: String,
}

/// One member as `GET /cluster/maintenance` lists it.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Default)]
pub struct NodeMaintenanceRow {
    pub node: String,
    pub online: bool,
    #[serde(default)]
    pub local: bool,
    pub maintenance: Option<MaintenanceState>,
    pub error: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Default)]
pub struct ClusterMaintenance {
    pub settings: MaintenanceSettings,
    pub nodes: Vec<NodeMaintenanceRow>,
}

/// A run is still moving guests.
pub fn run_busy(r: &Option<MoveRun>) -> bool {
    r.as_ref()
        .is_some_and(|r| r.status == "planning" || r.status == "running")
}

/// The badge text of a member in the Nodes list.
pub fn maintenance_badge(row: &NodeMaintenanceRow) -> Option<&'static str> {
    let m = row.maintenance.as_ref()?;
    if m.enabled && run_busy(&m.drain) {
        Some("entering maintenance")
    } else if m.enabled {
        Some("maintenance")
    } else if run_busy(&m.exit) {
        Some("leaving maintenance")
    } else {
        None
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct RebalanceSettings {
    pub mode: String,
    pub max_moves: usize,
    pub threshold_pct: f64,
    pub min_interval_secs: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct RebalanceNode {
    pub name: String,
    pub online: bool,
    pub maintenance: bool,
    pub mem_total_mb: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct RebalanceState {
    pub settings: RebalanceSettings,
    pub plan: MovePlan,
    pub nodes: Vec<RebalanceNode>,
    pub last: Option<MoveRun>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Default)]
pub struct PlacementRules {
    #[serde(default)]
    pub pin: Option<String>,
    #[serde(default)]
    pub affinity_group: Option<String>,
    #[serde(default)]
    pub anti_affinity_group: Option<String>,
    #[serde(default)]
    pub no_migrate: bool,
    /// Node labels the guest needs (see Cluster > node role/labels).
    #[serde(default)]
    pub required_labels: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct MoveHistoryEntry {
    pub at: String,
    pub guest_id: String,
    pub name: String,
    pub from: String,
    pub to: String,
    pub reason: String,
    pub ok: bool,
    pub job_id: Option<String>,
    pub error: Option<String>,
}

pub async fn get_maintenance() -> Result<MaintenanceState, ApiError> {
    fetch_json("/nodes/maintenance").await
}

pub async fn set_maintenance(enabled: bool, drain: bool) -> Result<MaintenanceState, ApiError> {
    post_json(
        "/nodes/maintenance",
        &serde_json::json!({"enabled": enabled, "drain": drain}),
    )
    .await
}

pub async fn drain_plan() -> Result<MovePlan, ApiError> {
    fetch_json("/nodes/maintenance/plan").await
}

/// Every member's maintenance state and the cluster's return policy.
pub async fn get_cluster_maintenance() -> Result<ClusterMaintenance, ApiError> {
    fetch_json("/cluster/maintenance").await
}

pub async fn put_maintenance_settings(
    s: &MaintenanceSettings,
) -> Result<MaintenanceSettings, ApiError> {
    put_json("/cluster/maintenance", s).await
}

pub async fn get_node_maintenance(node: &str) -> Result<MaintenanceState, ApiError> {
    fetch_json(&format!("/nodes/{node}/maintenance")).await
}

/// The JSON body of `POST /nodes/<node>/maintenance`.
pub fn node_maintenance_body(
    enabled: bool,
    drain: bool,
    return_policy: Option<&str>,
    force: bool,
) -> serde_json::Value {
    let mut b = serde_json::json!({"enabled": enabled, "drain": drain, "force": force});
    if let Some(r) = return_policy.filter(|r| !r.is_empty()) {
        b["return"] = serde_json::json!(r);
    }
    b
}

/// Enter or leave maintenance on any member.
pub async fn set_node_maintenance(
    node: &str,
    enabled: bool,
    drain: bool,
    return_policy: Option<&str>,
    force: bool,
) -> Result<MaintenanceState, ApiError> {
    post_json(
        &format!("/nodes/{node}/maintenance"),
        &node_maintenance_body(enabled, drain, return_policy, force),
    )
    .await
}

/// What entering (`exit = None`) or leaving (`exit = Some(policy)`) would move.
pub async fn node_maintenance_plan(node: &str, exit: Option<&str>) -> Result<MovePlan, ApiError> {
    let q = match exit {
        Some(r) if !r.is_empty() => format!("?action=exit&return={r}"),
        Some(_) => "?action=exit".to_string(),
        None => String::new(),
    };
    fetch_json(&format!("/nodes/{node}/maintenance/plan{q}")).await
}

pub async fn get_rebalance() -> Result<RebalanceState, ApiError> {
    fetch_json("/cluster/rebalance").await
}

pub async fn put_rebalance(s: &RebalanceSettings) -> Result<RebalanceSettings, ApiError> {
    put_json("/cluster/rebalance", s).await
}

pub async fn run_rebalance(dry_run: bool) -> Result<MoveRun, ApiError> {
    post_json(
        "/cluster/rebalance/run",
        &serde_json::json!({ "dry_run": dry_run }),
    )
    .await
}

pub async fn list_moves() -> Result<Vec<MoveHistoryEntry>, ApiError> {
    fetch_json("/cluster/moves").await
}

pub async fn get_placement(vm: &str) -> Result<PlacementRules, ApiError> {
    fetch_json(&format!("/vms/{vm}/placement")).await
}

pub async fn put_placement(vm: &str, r: &PlacementRules) -> Result<PlacementRules, ApiError> {
    put_json(&format!("/vms/{vm}/placement"), r).await
}

// ============================================================================
// Task log
// ============================================================================

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct TaskRecord {
    pub upid: String,
    pub node: String,
    pub task_type: String,
    #[serde(default)]
    pub target: Option<String>,
    pub user: String,
    pub status: String,
    #[serde(default)]
    pub exit_code: Option<i32>,
    pub start_time: i64,
    #[serde(default)]
    pub end_time: Option<i64>,
    /// 0-100 when the task knows how far it is.
    #[serde(default)]
    pub progress: Option<u8>,
    /// One line: what came of it.
    #[serde(default)]
    pub result: Option<String>,
    #[serde(default)]
    pub duration_secs: Option<i64>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TaskLog {
    pub lines: Vec<String>,
    pub total: usize,
    pub running: bool,
}

/// Single-use ticket for the node shell WebSocket.
pub async fn get_node_shell_ticket() -> Result<WsTicketResponse, ApiError> {
    post_json("/nodes/shell/ticket", &()).await
}

/// Recent tasks, newest first; `status` empty = all.
pub async fn list_tasks(status: &str) -> Result<Vec<TaskRecord>, ApiError> {
    if status.is_empty() {
        fetch_json("/tasks?limit=200").await
    } else {
        fetch_json(&format!("/tasks?limit=200&status={}", status)).await
    }
}

pub async fn get_task_log(upid: &str) -> Result<TaskLog, ApiError> {
    fetch_json(&format!("/tasks/{}/log", upid)).await
}

/// Log lines from line `from` on (a running task's live log).
pub async fn get_task_log_from(upid: &str, from: usize) -> Result<TaskLog, ApiError> {
    fetch_json(&format!("/tasks/{}/log?from={}", upid, from)).await
}

pub async fn stop_task(upid: &str) -> Result<(), ApiError> {
    delete_json(&format!("/tasks/{}", upid)).await
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct RebootRequired {
    #[serde(default)]
    pub required: bool,
    #[serde(default)]
    pub reasons: Vec<String>,
}

pub async fn get_reboot_required() -> Result<RebootRequired, ApiError> {
    fetch_json("/system/reboot-required").await
}

// ---------------------------------------------------------------- Boot environments (ZFS)

#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct BootEnv {
    pub name: String,
    pub active: bool,
    pub running: bool,
    #[serde(default)]
    pub kernel: String,
    #[serde(default)]
    pub pinned: bool,
    pub created: i64,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct BootSnapshot {
    pub be: String,
    pub name: String,
    pub created: i64,
    #[serde(default)]
    pub kernel: String,
    #[serde(default)]
    pub pinned: bool,
    #[serde(default)]
    pub auto: bool,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct BootDataPath {
    pub path: String,
    pub dataset: Option<String>,
    pub safe: bool,
    pub why: String,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct BootEnvInfo {
    pub running: Option<String>,
    pub active: Option<String>,
    pub keep: u32,
    pub environments: Vec<BootEnv>,
    pub snapshots: Vec<BootSnapshot>,
    #[serde(default)]
    pub data: Vec<BootDataPath>,
    #[serde(default)]
    pub preserved: Vec<String>,
}

pub async fn get_boot_environments() -> Result<BootEnvInfo, ApiError> {
    fetch_json("/system/boot-environments").await
}

/// POST an action; the answer's `message` is shown to the user.
pub async fn boot_env_action(path: &str, body: serde_json::Value) -> Result<String, ApiError> {
    let v: serde_json::Value =
        post_json(&format!("/system/boot-environments{path}"), &body).await?;
    Ok(v.get("message")
        .and_then(|m| m.as_str())
        .unwrap_or("done")
        .to_string())
}

pub async fn delete_boot_environment(path: &str) -> Result<(), ApiError> {
    delete_json(&format!("/system/boot-environments{path}")).await
}

// ============================================================================
// Security: vulnerability scanning and the host hardening baseline
// ============================================================================

pub use horcrux_common::security::{
    EventSource, HardeningApplyRequest, HardeningApplyResult, HardeningReport, HardeningRuleResult,
    IdsStatus, RuleStatus, RuntimeEvent, RuntimeSettings, RuntimeStatus, ScanRequest, ScanResult,
    ScanStatus, ScanSummary, ScanTarget, ScanTargetKind, SecurityEvent, SecurityOverview,
    SecuritySettings, Severity, SeverityCounts, AUDIT_KINDS,
};
pub use horcrux_common::security::{HostAdvisory, HostAffectedPackage, HostCveReport};

pub async fn get_host_cve() -> Result<HostCveReport, ApiError> {
    fetch_json("/security/host").await
}

pub async fn check_host_cve() -> Result<HostCveReport, ApiError> {
    post_json("/security/host/check", &serde_json::json!({})).await
}

pub async fn get_runtime_status() -> Result<RuntimeStatus, ApiError> {
    fetch_json("/security/runtime").await
}

pub async fn list_runtime_events(
    min_priority: &str,
    rule: &str,
    container: &str,
) -> Result<Vec<RuntimeEvent>, ApiError> {
    let mut q = vec!["limit=500".to_string()];
    for (k, v) in [
        ("min_priority", min_priority),
        ("rule", rule),
        ("container", container),
    ] {
        if !v.is_empty() {
            q.push(format!("{k}={}", js_sys::encode_uri_component(v)));
        }
    }
    fetch_json(&format!("/security/runtime/events?{}", q.join("&"))).await
}

pub async fn clear_runtime_events() -> Result<(), ApiError> {
    delete_json("/security/runtime/events").await
}

pub use horcrux_common::guest_secrets::{
    GuestSecretAudit, GuestSecretMeta, GuestSecretPut, GuestSecretsSettings, SecretKind,
};

/// Secret metadata (a value is never returned).
pub async fn list_guest_secrets() -> Result<Vec<GuestSecretMeta>, ApiError> {
    fetch_json("/security/guest-secrets").await
}

/// Create (`exists` false) or rotate/edit a secret; the value is write-only.
pub async fn save_guest_secret(
    exists: bool,
    req: &GuestSecretPut,
) -> Result<GuestSecretMeta, ApiError> {
    let name = req.name.clone().unwrap_or_default();
    if exists {
        put_json(&format!("/security/guest-secrets/{name}"), req).await
    } else {
        post_json("/security/guest-secrets", req).await
    }
}

pub async fn delete_guest_secret(name: &str) -> Result<(), ApiError> {
    delete_json(&format!("/security/guest-secrets/{name}")).await
}

pub async fn list_guest_secret_audit(
    name: Option<&str>,
) -> Result<Vec<GuestSecretAudit>, ApiError> {
    match name {
        Some(n) => fetch_json(&format!("/security/guest-secrets-audit?limit=200&name={n}")).await,
        None => fetch_json("/security/guest-secrets-audit?limit=200").await,
    }
}

/// `GET /api/security/events` answer.
#[derive(Debug, Clone, Default, serde::Deserialize)]
pub struct SecurityEventPage {
    pub total: usize,
    pub events: Vec<SecurityEvent>,
}

pub async fn get_ids_status() -> Result<IdsStatus, ApiError> {
    fetch_json("/security/ids").await
}

/// `query` is the URL query string without `?` (`source=audit&severity=high`).
pub async fn list_security_events(query: &str) -> Result<SecurityEventPage, ApiError> {
    fetch_json(&format!("/security/events?{query}")).await
}

/// `what` = `init`, `check` or `accept`.
pub async fn integrity_action(what: &str) -> Result<(), ApiError> {
    post_json_no_response(
        &format!("/security/integrity/{what}"),
        &serde_json::json!({}),
    )
    .await
}

pub async fn audit_collect_now() -> Result<serde_json::Value, ApiError> {
    post_json("/security/audit/collect", &serde_json::json!({})).await
}

pub async fn get_security_overview() -> Result<SecurityOverview, ApiError> {
    fetch_json("/security/overview").await
}

pub async fn get_security_settings() -> Result<SecuritySettings, ApiError> {
    fetch_json("/security/settings").await
}

pub async fn put_security_settings(s: &SecuritySettings) -> Result<SecuritySettings, ApiError> {
    put_json("/security/settings", s).await
}

pub async fn get_scan_targets() -> Result<Vec<ScanTarget>, ApiError> {
    fetch_json("/security/targets").await
}

pub async fn list_security_scans() -> Result<Vec<ScanSummary>, ApiError> {
    fetch_json("/security/scans?limit=200").await
}

pub async fn start_security_scan(
    kind: ScanTargetKind,
    target: &str,
) -> Result<ScanSummary, ApiError> {
    post_json(
        "/security/scans",
        &ScanRequest {
            kind,
            target: target.to_string(),
        },
    )
    .await
}

pub async fn scan_all_targets() -> Result<Vec<ScanSummary>, ApiError> {
    post_json("/security/scans/all", &serde_json::json!({})).await
}

pub async fn get_security_scan(id: &str) -> Result<ScanResult, ApiError> {
    fetch_json(&format!("/security/scans/{id}")).await
}

pub async fn delete_security_scan(id: &str) -> Result<(), ApiError> {
    delete_json(&format!("/security/scans/{id}")).await
}

pub async fn get_hardening() -> Result<HardeningReport, ApiError> {
    fetch_json("/security/hardening").await
}

pub async fn hardening_apply(
    rules: Vec<String>,
    dry_run: bool,
) -> Result<HardeningApplyResult, ApiError> {
    post_json(
        "/security/hardening/apply",
        &HardeningApplyRequest { rules, dry_run },
    )
    .await
}

pub async fn hardening_revert(
    rules: Vec<String>,
    dry_run: bool,
) -> Result<HardeningApplyResult, ApiError> {
    post_json(
        "/security/hardening/revert",
        &HardeningApplyRequest { rules, dry_run },
    )
    .await
}

pub async fn hardening_report_text(format: &str) -> Result<String, ApiError> {
    fetch_text(&format!("/security/hardening/report?format={format}")).await
}

// Security events: dashboard, event list, temporary blocks
pub use horcrux_common::security_activity::{
    ActivityDashboard, BlockRequest, BlockedClient, BruteForceSettings, DetectionSettings,
    EventBucket, EventRule, TimelineEvent, TimelinePage, TopFailing, EVENT_KINDS,
};

pub async fn get_activity_dashboard(hours: u32) -> Result<ActivityDashboard, ApiError> {
    fetch_json(&format!("/security/activity?hours={hours}")).await
}

/// `query` is the already encoded query string (without `?`).
pub async fn list_activity_events(query: &str) -> Result<TimelinePage, ApiError> {
    fetch_json(&format!("/security/activity/events?{query}")).await
}

pub async fn list_blocked_clients() -> Result<Vec<BlockedClient>, ApiError> {
    fetch_json("/security/blocks").await
}

pub async fn block_client(ip: &str, minutes: u32, reason: &str) -> Result<BlockedClient, ApiError> {
    post_json(
        "/security/blocks",
        &BlockRequest {
            ip: ip.to_string(),
            minutes,
            reason: reason.to_string(),
        },
    )
    .await
}

pub async fn unblock_client(ip: &str) -> Result<(), ApiError> {
    delete_json(&format!(
        "/security/blocks?ip={}",
        js_sys::encode_uri_component(ip)
    ))
    .await
}
