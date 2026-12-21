//! LXD / Incus REST API client over the daemon's local Unix socket, for the
//! in-browser consoles of LXD/Incus instances:
//!
//! * `POST /1.0/instances/<name>/console` `{type: console}` - the serial /
//!   text console (VMs: the guest's ttyS0; containers: /dev/console).
//! * `POST /1.0/instances/<name>/console` `{type: vga}` - the VM's SPICE
//!   display as a raw byte stream (see `console::spice_relay`).
//! * `POST /1.0/instances/<name>/exec` `{interactive: true}` - a shell on a
//!   PTY inside a container.
//! * `GET /1.0/instances/<name>/console` - console log history.
//!
//! Each of the POSTs returns a websocket operation; its data (`0`) and
//! `control` websockets are opened over the same Unix socket. The daemon
//! only starts the session once every websocket of the operation is
//! connected, so both are always connected.
//!
//! LXD and Incus share this API (Incus is the LXD fork); only the socket
//! path differs.
use futures::{SinkExt, StreamExt};
use horcrux_common::{Error, Result};
use serde_json::{json, Value};
use std::path::PathBuf;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::UnixStream;
use tokio_tungstenite::tungstenite::Message as WsMessage;
use tokio_tungstenite::WebSocketStream;

/// Which daemon an instance belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Backend {
    Lxd,
    Incus,
}

impl Backend {
    pub fn label(self) -> &'static str {
        match self {
            Backend::Lxd => "LXD",
            Backend::Incus => "Incus",
        }
    }

    /// The daemon's local API socket. Overridable with
    /// HORCRUX_LXD_SOCKET / HORCRUX_INCUS_SOCKET; otherwise the first that
    /// exists of the daemon's own env (LXD_DIR / INCUS_SOCKET, INCUS_DIR)
    /// and the packaged defaults (Gentoo, Debian/Ubuntu, snap).
    pub fn socket_path(self) -> PathBuf {
        let env = |k: &str| std::env::var(k).ok().filter(|v| !v.is_empty());
        let mut candidates: Vec<PathBuf> = Vec::new();
        match self {
            Backend::Lxd => {
                if let Some(p) = env("HORCRUX_LXD_SOCKET") {
                    return PathBuf::from(p);
                }
                if let Some(d) = env("LXD_DIR") {
                    candidates.push(PathBuf::from(d).join("unix.socket"));
                }
                candidates.push("/var/lib/lxd/unix.socket".into());
                candidates.push("/var/snap/lxd/common/lxd/unix.socket".into());
            }
            Backend::Incus => {
                if let Some(p) = env("HORCRUX_INCUS_SOCKET") {
                    return PathBuf::from(p);
                }
                if let Some(p) = env("INCUS_SOCKET") {
                    candidates.push(PathBuf::from(p));
                }
                if let Some(d) = env("INCUS_DIR") {
                    candidates.push(PathBuf::from(d).join("unix.socket"));
                }
                candidates.push("/var/lib/incus/unix.socket".into());
                candidates.push("/run/incus/unix.socket".into());
            }
        }
        candidates
            .iter()
            .find(|p| p.exists())
            .cloned()
            .unwrap_or_else(|| candidates[0].clone())
    }
}

pub type Ws = WebSocketStream<UnixStream>;

/// A `vga` console operation shared by all SPICE channels of one VM.
pub struct VgaOp {
    pub id: String,
    secret: String,
    control: Ws,
}

/// A running console/exec session: the data stream and its control channel.
pub struct Session {
    pub data: Ws,
    pub control: Ws,
    /// The daemon operation behind the sockets; cancelled when the session
    /// ends so the daemon releases the console (a VM's serial console has a
    /// single attachment: until the operation is gone `lxc console` and the
    /// next browser session fail with "resource temporarily unavailable").
    pub op_id: String,
    pub backend: Backend,
}

/// Kind of console to open on an instance.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConsoleKind {
    /// Serial/text console.
    Text,
    /// SPICE display of a VM.
    Vga,
}

pub struct Client {
    backend: Backend,
    socket: PathBuf,
    timeout: std::time::Duration,
}

/// A system container as listed by the daemon.
#[derive(Debug, Clone)]
pub struct ContainerSummary {
    pub name: String,
    pub status: String,
    pub cpus: u32,
    pub memory_mb: u64,
    pub created_at: Option<String>,
}

/// Any instance (container or VM) as listed by the daemon, with the
/// settings Horcrux must keep when it takes the instance over.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstanceSummary {
    pub name: String,
    /// "container" or "virtual-machine"
    pub instance_type: String,
    /// "Running", "Stopped", "Frozen", ...
    pub status: String,
    pub cpus: u32,
    pub memory_mb: u64,
    /// Root disk size in GB (0 when the root device has no size).
    pub disk_gb: u64,
    pub created_at: Option<String>,
    /// `migration.stateful` (needed for a stateful stop = save).
    pub stateful: bool,
    /// `boot.host_shutdown_action` (what the daemon does at host shutdown).
    pub host_shutdown_action: Option<String>,
    /// `size.state` of the root device (room for a stateful stop's RAM).
    pub size_state: Option<String>,
}

impl InstanceSummary {
    pub fn is_vm(&self) -> bool {
        self.instance_type == "virtual-machine"
    }
}

/// `limits.cpu` is a count ("4") or a pin list ("0-3,6"): the number of CPUs.
fn parse_cpu_count(v: &str) -> u32 {
    let v = v.trim();
    if let Ok(n) = v.parse::<u32>() {
        return n;
    }
    v.split(',')
        .filter_map(|part| match part.trim().split_once('-') {
            Some((a, b)) => {
                let (a, b) = (a.parse::<u32>().ok()?, b.parse::<u32>().ok()?);
                (b >= a).then(|| b - a + 1)
            }
            None => part.trim().parse::<u32>().ok().map(|_| 1),
        })
        .sum()
}

/// Root disk size ("20GiB", "256GB") in whole GB, rounded up.
fn parse_size_gb(v: &str) -> u64 {
    let mb = parse_memory_mb(v);
    mb.div_ceil(1024)
}

/// The instances in a `GET /1.0/instances?recursion=1` reply (`metadata`).
/// Uses the expanded config/devices (profiles applied) and falls back to
/// the instance's own.
pub fn summarize_instances(metadata: &Value) -> Vec<InstanceSummary> {
    let list = metadata.as_array().cloned().unwrap_or_default();
    list.iter()
        .filter_map(|i| {
            let cfg = |k: &str| {
                i["expanded_config"][k]
                    .as_str()
                    .or_else(|| i["config"][k].as_str())
                    .map(str::to_string)
            };
            let root = |k: &str| {
                i["expanded_devices"]["root"][k]
                    .as_str()
                    .or_else(|| i["devices"]["root"][k].as_str())
                    .map(str::to_string)
            };
            Some(InstanceSummary {
                name: i["name"].as_str()?.to_string(),
                instance_type: i["type"].as_str().unwrap_or("container").to_string(),
                status: i["status"].as_str().unwrap_or("Unknown").to_string(),
                cpus: cfg("limits.cpu").map(|c| parse_cpu_count(&c)).unwrap_or(0),
                memory_mb: cfg("limits.memory")
                    .map(|m| parse_memory_mb(&m))
                    .unwrap_or(0),
                disk_gb: root("size").map(|s| parse_size_gb(&s)).unwrap_or(0),
                created_at: i["created_at"].as_str().map(str::to_string),
                stateful: cfg("migration.stateful").as_deref() == Some("true"),
                host_shutdown_action: cfg("boot.host_shutdown_action"),
                size_state: root("size.state"),
            })
        })
        .collect()
}

/// `limits.memory` ("512MB", "1GiB", "268435456") in MB.
fn parse_memory_mb(v: &str) -> u64 {
    let v = v.trim();
    let split = v.find(|c: char| !c.is_ascii_digit()).unwrap_or(v.len());
    let (num, unit) = v.split_at(split);
    let n: u64 = num.parse().unwrap_or(0);
    match unit.trim().to_ascii_lowercase().as_str() {
        "" | "b" => n / (1024 * 1024),
        "kb" | "kib" => n / 1024,
        "mb" | "mib" => n,
        "gb" | "gib" => n * 1024,
        "tb" | "tib" => n * 1024 * 1024,
        _ => 0,
    }
}

/// Instance state as reported by the daemon.
#[derive(Debug, Clone)]
pub struct InstanceState {
    /// "container" or "virtual-machine"
    pub instance_type: String,
    /// "Running", "Stopped", "Frozen", ...
    pub status: String,
}

impl InstanceState {
    pub fn is_running(&self) -> bool {
        self.status.eq_ignore_ascii_case("running")
    }
    pub fn is_vm(&self) -> bool {
        self.instance_type == "virtual-machine"
    }
}

fn sys(msg: impl Into<String>) -> Error {
    Error::System(msg.into())
}

fn enc(name: &str) -> String {
    urlencoding::encode(name).into_owned()
}

impl Client {
    pub fn new(backend: Backend) -> Self {
        Self {
            backend,
            socket: backend.socket_path(),
            timeout: std::time::Duration::from_secs(60),
        }
    }

    /// Same client with a shorter request timeout (list refreshes).
    pub fn quick(backend: Backend) -> Self {
        Self {
            timeout: std::time::Duration::from_secs(5),
            ..Self::new(backend)
        }
    }

    /// Whether the daemon's socket exists at all (not installed / not
    /// running otherwise).
    pub fn available(&self) -> bool {
        self.socket.exists()
    }

    /// System containers known to the daemon.
    pub async fn containers(&self) -> Result<Vec<ContainerSummary>> {
        let v = self.call("GET", "/1.0/instances?recursion=1", None).await?;
        let list = v["metadata"].as_array().cloned().unwrap_or_default();
        Ok(list
            .iter()
            .filter(|i| i["type"].as_str() == Some("container"))
            .filter_map(|i| {
                Some(ContainerSummary {
                    name: i["name"].as_str()?.to_string(),
                    status: i["status"].as_str().unwrap_or("Unknown").to_string(),
                    cpus: i["config"]["limits.cpu"]
                        .as_str()
                        .and_then(|c| c.parse().ok())
                        .unwrap_or(0),
                    memory_mb: i["config"]["limits.memory"]
                        .as_str()
                        .map(parse_memory_mb)
                        .unwrap_or(0),
                    created_at: i["created_at"].as_str().map(str::to_string),
                })
            })
            .collect())
    }

    /// Every instance (containers and VMs) known to the daemon.
    pub async fn instances(&self) -> Result<Vec<InstanceSummary>> {
        let v = self.call("GET", "/1.0/instances?recursion=1", None).await?;
        Ok(summarize_instances(&v["metadata"]))
    }

    async fn connect(&self) -> Result<UnixStream> {
        UnixStream::connect(&self.socket).await.map_err(|e| {
            sys(format!(
                "cannot reach the {} daemon at {}: {e} (is it installed and running?)",
                self.backend.label(),
                self.socket.display()
            ))
        })
    }

    /// One HTTP/1.1 request (Connection: close) -> (status, body).
    async fn request(
        &self,
        method: &str,
        path: &str,
        body: Option<&Value>,
    ) -> Result<(u16, Vec<u8>)> {
        let mut s = self.connect().await?;
        let payload = body.map(|b| b.to_string()).unwrap_or_default();
        let mut req = format!(
            "{method} {path} HTTP/1.1\r\nHost: localhost\r\nUser-Agent: horcrux\r\nConnection: close\r\n"
        );
        if body.is_some() {
            req.push_str(&format!(
                "Content-Type: application/json\r\nContent-Length: {}\r\n",
                payload.len()
            ));
        }
        req.push_str("\r\n");
        req.push_str(&payload);
        s.write_all(req.as_bytes())
            .await
            .map_err(|e| sys(format!("{} API write: {e}", self.backend.label())))?;
        let mut raw = Vec::new();
        tokio::time::timeout(self.timeout, s.read_to_end(&mut raw))
            .await
            .map_err(|_| sys(format!("{} API timed out", self.backend.label())))?
            .map_err(|e| sys(format!("{} API read: {e}", self.backend.label())))?;
        parse_http_response(&raw)
    }

    /// Request expecting a JSON envelope; returns its `metadata` (sync) or
    /// the whole envelope (async). Daemon errors become clear messages.
    async fn call(&self, method: &str, path: &str, body: Option<&Value>) -> Result<Value> {
        let (status, raw) = self.request(method, path, body).await?;
        let v: Value = serde_json::from_slice(&raw).map_err(|e| {
            sys(format!(
                "{} API {method} {path}: HTTP {status}, unexpected body ({e})",
                self.backend.label()
            ))
        })?;
        if v.get("type").and_then(Value::as_str) == Some("error") || status >= 400 {
            let msg = v
                .get("error")
                .and_then(Value::as_str)
                .unwrap_or("unknown error")
                .to_string();
            let code = v
                .get("error_code")
                .and_then(Value::as_u64)
                .unwrap_or(status as u64);
            return Err(if code == 404 {
                Error::NotFound(format!("{} instance: {msg}", self.backend.label()))
            } else {
                sys(format!("{}: {msg}", self.backend.label()))
            });
        }
        Ok(v)
    }

    pub async fn instance_state(&self, name: &str) -> Result<InstanceState> {
        let v = self
            .call("GET", &format!("/1.0/instances/{}", enc(name)), None)
            .await?;
        let m = &v["metadata"];
        Ok(InstanceState {
            instance_type: m["type"].as_str().unwrap_or("container").to_string(),
            status: m["status"].as_str().unwrap_or("Unknown").to_string(),
        })
    }

    /// Console log history (what the console printed so far). VMs on older
    /// daemons don't keep one; that is not an error for the caller.
    pub async fn console_log(&self, name: &str) -> Result<Vec<u8>> {
        let (status, body) = self
            .request(
                "GET",
                &format!("/1.0/instances/{}/console", enc(name)),
                None,
            )
            .await?;
        if status >= 400 {
            let msg = serde_json::from_slice::<Value>(&body)
                .ok()
                .and_then(|v| v["error"].as_str().map(str::to_string))
                .unwrap_or_else(|| format!("HTTP {status}"));
            return Err(sys(format!("{} console log: {msg}", self.backend.label())));
        }
        Ok(body)
    }

    /// Start a websocket operation and connect all its websockets.
    async fn websocket_op(&self, path: &str, body: Value) -> Result<Session> {
        let v = self.call("POST", path, Some(&body)).await?;
        let op = &v["metadata"];
        let id = op["id"]
            .as_str()
            .ok_or_else(|| {
                sys(format!(
                    "{}: operation without id: {v}",
                    self.backend.label()
                ))
            })?
            .to_string();
        let fds = &op["metadata"]["fds"];
        let secret = |k: &str| {
            fds[k].as_str().map(str::to_string).ok_or_else(|| {
                sys(format!(
                    "{}: operation has no '{k}' websocket",
                    self.backend.label()
                ))
            })
        };
        let (data_secret, control_secret) = (secret("0")?, secret("control")?);
        // Control first: the daemon waits for every websocket before it
        // starts the session, so the order does not matter beyond that.
        let control = self.ws(&id, &control_secret).await?;
        let data = self.ws(&id, &data_secret).await?;
        Ok(Session {
            data,
            control,
            op_id: id,
            backend: self.backend,
        })
    }

    /// Cancel a daemon operation (best effort: a finished one is a 404).
    /// For a console/exec operation this ends the session and frees the
    /// console for the next attach.
    pub async fn cancel_operation(&self, id: &str) {
        let _ = self.request("DELETE", &operation_path(id), None).await;
    }

    /// End a console/exec operation whose websockets were just closed.
    ///
    /// The daemon ends a console operation on its own once the control
    /// websocket closes (an exec operation once its command exits, e.g. after
    /// the hang-up signal). A DELETE that arrives while it does so races the
    /// daemon's own teardown: Incus 6.0.x drops the operation's cancel hook
    /// when the operation finishes, and a concurrent cancel then calls the
    /// cleared hook and the whole daemon panics (nil pointer in
    /// `Operation.Cancel`), taking every other console and API call down with
    /// it until it restarts. So wait for the operation to finish by itself and
    /// cancel only one that is still running after `grace`.
    pub async fn finish_operation(&self, id: &str, grace: std::time::Duration) {
        let secs = grace.as_secs().max(1);
        let waiter = Self {
            backend: self.backend,
            socket: self.socket.clone(),
            timeout: std::time::Duration::from_secs(secs + 5),
        };
        let path = format!("{}/wait?timeout={secs}", operation_path(id));
        if let Ok((status, body)) = waiter.request("GET", &path, None).await {
            if operation_finished(status, &body) {
                return;
            }
        }
        self.cancel_operation(id).await;
    }

    async fn ws(&self, op: &str, secret: &str) -> Result<Ws> {
        let stream = self.connect().await?;
        let url = format!(
            "ws://localhost/1.0/operations/{}/websocket?secret={}",
            enc(op),
            enc(secret)
        );
        let (ws, _) = tokio_tungstenite::client_async(url, stream)
            .await
            .map_err(|e| sys(format!("{} websocket: {e}", self.backend.label())))?;
        Ok(ws)
    }

    pub async fn open_console(&self, name: &str, kind: ConsoleKind) -> Result<Session> {
        let body = match kind {
            ConsoleKind::Text => json!({"type": "console", "width": 120, "height": 40}),
            ConsoleKind::Vga => json!({"type": "vga"}),
        };
        self.websocket_op(&format!("/1.0/instances/{}/console", enc(name)), body)
            .await
    }

    /// Start ONE `vga` console operation for a VM and connect its control
    /// websocket. Incus >= 6.0.4 allows a single `vga` operation per VM ("This
    /// console is already connected. Force is required"); the extra SPICE
    /// channels must join that operation as additional data websockets
    /// ([`Client::vga_channel`]), the way `incus console --type=vga` does.
    pub async fn open_vga_op(&self, name: &str) -> Result<VgaOp> {
        let path = format!("/1.0/instances/{}/console", enc(name));
        let v = self
            .call("POST", &path, Some(&json!({"type": "vga"})))
            .await?;
        let op = &v["metadata"];
        let (Some(id), Some(secret), Some(control_secret)) = (
            op["id"].as_str(),
            op["metadata"]["fds"]["0"].as_str(),
            op["metadata"]["fds"]["control"].as_str(),
        ) else {
            return Err(sys(format!(
                "{}: vga console operation without websockets: {v}",
                self.backend.label()
            )));
        };
        let control = self.ws(id, control_secret).await?;
        Ok(VgaOp {
            id: id.to_string(),
            secret: secret.to_string(),
            control,
        })
    }

    /// One more SPICE channel on an open vga operation.
    pub async fn vga_channel(&self, op: &VgaOp) -> Result<Ws> {
        self.ws(&op.id, &op.secret).await
    }

    /// End a vga operation (frees the VM's console for the next attach).
    pub async fn close_vga_op(&self, op: VgaOp) {
        let mut control = op.control;
        let _ = control.close(None).await;
        // Closing the control websocket ends the operation; cancel only one
        // the daemon did not end (see finish_operation).
        self.finish_operation(&op.id, op_end_grace()).await;
    }

    /// Interactive command on a PTY (containers; VMs need the guest agent).
    pub async fn exec_pty(&self, name: &str, command: &[String]) -> Result<Session> {
        let command: Vec<String> = if command.is_empty() {
            vec!["/bin/sh".into(), "-l".into()]
        } else {
            command.to_vec()
        };
        let body = json!({
            "command": command,
            "environment": {
                "TERM": "xterm-256color",
                "HOME": "/root",
                "PATH": "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin",
            },
            "interactive": true,
            "wait-for-websocket": true,
            "width": 120,
            "height": 40,
        });
        self.websocket_op(&format!("/1.0/instances/{}/exec", enc(name)), body)
            .await
    }
}

/// API path of an operation.
fn operation_path(id: &str) -> String {
    format!("/1.0/operations/{}", enc(id))
}

/// How long a console/exec operation gets to end by itself after its
/// websockets closed before it is cancelled (HORCRUX_CONSOLE_OP_END_GRACE_SECS,
/// default 5).
pub fn op_end_grace() -> std::time::Duration {
    std::time::Duration::from_secs(env_secs("HORCRUX_CONSOLE_OP_END_GRACE_SECS", 5))
}

/// A whole number of seconds from the environment, `default` when unset or
/// not a positive number.
pub fn env_secs(name: &str, default: u64) -> u64 {
    std::env::var(name)
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .filter(|v| *v > 0)
        .unwrap_or(default)
}

/// Whether a `GET /1.0/operations/<id>/wait` answer says the operation is
/// over: gone (404) or in a final state (status codes 200 success,
/// 400 failure, 401 cancelled).
fn operation_finished(status: u16, body: &[u8]) -> bool {
    if status == 404 {
        return true;
    }
    let Ok(v) = serde_json::from_slice::<Value>(body) else {
        return false;
    };
    matches!(
        v["metadata"]["status_code"].as_u64(),
        Some(200) | Some(400) | Some(401)
    )
}

/// Send a control message (exec: signal / window-resize).
pub async fn send_control(ws: &mut Ws, msg: Value) {
    let _ = ws.send(WsMessage::Text(msg.to_string())).await;
}

/// Why a bridged session ended, and how much moved each way. Written to the
/// log when the session closes: with `up_bytes == 0` after a long session the
/// browser's keystrokes never reached the daemon, `down_bytes == 0` means the
/// daemon never answered, and `reason` says which side hung up.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BridgeEnd {
    /// Bytes forwarded browser -> daemon (stdin).
    pub up_bytes: u64,
    /// Bytes forwarded daemon -> browser (terminal output).
    pub down_bytes: u64,
    /// Which side ended the session.
    pub reason: &'static str,
}

impl std::fmt::Display for BridgeEnd {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{} (browser->daemon {} B, daemon->browser {} B)",
            self.reason, self.up_bytes, self.down_bytes
        )
    }
}

/// What the control websocket of a session said (daemon -> client): `true`
/// when it means the session is over. Control carries no data towards the
/// client, but it still has to be read: pings are answered and a close frame
/// noticed only while the socket is polled, and a daemon that ends an
/// operation closes this socket first.
fn control_ended(
    msg: Option<std::result::Result<WsMessage, tokio_tungstenite::tungstenite::Error>>,
) -> bool {
    matches!(msg, None | Some(Err(_)) | Some(Ok(WsMessage::Close(_))))
}

/// Bridge a browser websocket to a daemon console/exec session, both ways,
/// until either side closes. `history` is sent to the browser first.
/// `hangup_exec` makes the shell get SIGHUP when the browser leaves.
pub async fn bridge(
    browser: axum::extract::ws::WebSocket,
    session: Session,
    history: Vec<u8>,
    hangup_exec: bool,
) -> BridgeEnd {
    use axum::extract::ws::Message as AxMsg;
    use std::sync::atomic::{AtomicU64, Ordering};
    let (mut b_tx, mut b_rx) = browser.split();
    let Session {
        data,
        mut control,
        op_id,
        backend,
    } = session;
    let (mut d_tx, mut d_rx) = data.split();
    let up_bytes = AtomicU64::new(0);
    let down_bytes = AtomicU64::new(0);

    if !history.is_empty() && b_tx.send(AxMsg::Binary(history)).await.is_err() {
        return BridgeEnd {
            up_bytes: 0,
            down_bytes: 0,
            reason: "browser gone before the first output",
        };
    }

    let up = async {
        while let Some(msg) = b_rx.next().await {
            let bytes = match msg {
                Ok(AxMsg::Binary(d)) => d,
                Ok(AxMsg::Text(t)) => t.into_bytes(),
                Ok(AxMsg::Close(_)) | Err(_) => return "browser closed",
                Ok(_) => continue,
            };
            let n = bytes.len() as u64;
            if d_tx.send(WsMessage::Binary(bytes)).await.is_err() {
                return "daemon data websocket refused input";
            }
            up_bytes.fetch_add(n, Ordering::Relaxed);
        }
        "browser closed"
    };
    let down = async {
        while let Some(msg) = d_rx.next().await {
            let bytes = match msg {
                Ok(WsMessage::Binary(d)) => d,
                Ok(WsMessage::Text(t)) => t.into_bytes(),
                Ok(WsMessage::Close(_)) | Err(_) => break,
                Ok(_) => continue,
            };
            // An empty message marks end-of-stream on exec sessions.
            if bytes.is_empty() {
                continue;
            }
            let n = bytes.len() as u64;
            if b_tx.send(AxMsg::Binary(bytes)).await.is_err() {
                return "browser gone while output was pending";
            }
            down_bytes.fetch_add(n, Ordering::Relaxed);
        }
        let _ = b_tx.close().await;
        "daemon closed the data websocket"
    };
    let ctl = async {
        loop {
            if control_ended(control.next().await) {
                return "daemon closed the control websocket";
            }
        }
    };
    let reason = tokio::select! {
        r = up => r,
        r = down => r,
        r = ctl => r,
    };
    if hangup_exec {
        // The shell gets SIGHUP like a closed terminal; otherwise it would
        // keep running inside the container after the tab is closed.
        send_control(&mut control, json!({"command": "signal", "signal": 1})).await;
    }
    let _ = control.close(None).await;
    // Close the data websocket too (the sink half was only dropped, which
    // leaves the daemon's side waiting), then make sure the operation ends so
    // the console is released for the next session: wait for the daemon to
    // end it, cancel only if it does not (a cancel racing the daemon's own
    // teardown crashes Incus 6.0.x, see Client::finish_operation).
    let _ = d_tx.close().await;
    Client::quick(backend)
        .finish_operation(&op_id, op_end_grace())
        .await;
    BridgeEnd {
        up_bytes: up_bytes.load(Ordering::Relaxed),
        down_bytes: down_bytes.load(Ordering::Relaxed),
        reason,
    }
}

/// Minimal HTTP/1.1 response parser (Content-Length, chunked, or EOF body).
fn parse_http_response(raw: &[u8]) -> Result<(u16, Vec<u8>)> {
    let head_end = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or_else(|| sys("malformed HTTP response from the daemon"))?;
    let head = String::from_utf8_lossy(&raw[..head_end]);
    let mut lines = head.split("\r\n");
    let status: u16 = lines
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| sys("malformed HTTP status line from the daemon"))?;
    let mut chunked = false;
    for l in lines {
        if let Some((k, v)) = l.split_once(':') {
            if k.trim().eq_ignore_ascii_case("transfer-encoding")
                && v.trim().eq_ignore_ascii_case("chunked")
            {
                chunked = true;
            }
        }
    }
    let body = &raw[head_end + 4..];
    if !chunked {
        return Ok((status, body.to_vec()));
    }
    let mut out = Vec::new();
    let mut rest = body;
    while let Some(nl) = rest.windows(2).position(|w| w == b"\r\n") {
        let size_str = String::from_utf8_lossy(&rest[..nl]);
        let size = usize::from_str_radix(size_str.split(';').next().unwrap_or("").trim(), 16)
            .map_err(|_| sys("malformed chunked body from the daemon"))?;
        rest = &rest[nl + 2..];
        if size == 0 || rest.len() < size {
            out.extend_from_slice(&rest[..size.min(rest.len())]);
            break;
        }
        out.extend_from_slice(&rest[..size]);
        rest = rest.get(size + 2..).unwrap_or_default();
    }
    Ok((status, out))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn instances_keep_the_stateful_settings_and_size() {
        let v: Value = serde_json::json!([
            {"name":"labvm","type":"virtual-machine","status":"Running",
             "config":{"limits.cpu":"6","limits.memory":"10GiB","migration.stateful":"true",
                       "boot.host_shutdown_action":"stateful-stop"},
             "expanded_devices":{"root":{"type":"disk","pool":"default","size":"40GiB","size.state":"12GiB"}}},
            {"name":"web","type":"container","status":"Stopped","config":{"limits.cpu":"0-3"},
             "devices":{}},
            {"type":"container"}
        ]);
        let l = summarize_instances(&v);
        assert_eq!(l.len(), 2);
        let a = &l[0];
        assert!(a.is_vm() && a.stateful);
        assert_eq!((a.cpus, a.memory_mb, a.disk_gb), (6, 10240, 40));
        assert_eq!(a.host_shutdown_action.as_deref(), Some("stateful-stop"));
        assert_eq!(a.size_state.as_deref(), Some("12GiB"));
        assert_eq!(l[1].cpus, 4);
        assert!(!l[1].stateful && l[1].size_state.is_none() && l[1].disk_gb == 0);
    }

    #[test]
    fn control_socket_end_is_recognised() {
        use tokio_tungstenite::tungstenite::Error as WsError;
        // The daemon hung up / the socket broke: the session is over.
        assert!(control_ended(None));
        assert!(control_ended(Some(Ok(WsMessage::Close(None)))));
        assert!(control_ended(Some(Err(WsError::ConnectionClosed))));
        // Anything else (the daemon never sends data on control, but pings
        // and stray frames must not end a live session).
        assert!(!control_ended(Some(Ok(WsMessage::Ping(vec![1])))));
        assert!(!control_ended(Some(Ok(WsMessage::Text("{}".into())))));
    }

    #[test]
    fn bridge_end_reads_in_the_log() {
        let e = BridgeEnd {
            up_bytes: 12,
            down_bytes: 3456,
            reason: "browser closed",
        };
        assert_eq!(
            e.to_string(),
            "browser closed (browser->daemon 12 B, daemon->browser 3456 B)"
        );
    }

    #[test]
    fn parses_plain_and_chunked_responses() {
        let (s, b) =
            parse_http_response(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}").unwrap();
        assert_eq!((s, b.as_slice()), (200, &b"{}"[..]));
        let (s, b) = parse_http_response(
            b"HTTP/1.1 202 Accepted\r\nTransfer-Encoding: chunked\r\n\r\n4\r\nabcd\r\n3\r\nefg\r\n0\r\n\r\n",
        )
        .unwrap();
        assert_eq!((s, b.as_slice()), (202, &b"abcdefg"[..]));
        assert!(parse_http_response(b"garbage").is_err());
    }

    #[test]
    fn memory_limits_in_mb() {
        assert_eq!(parse_memory_mb("256MB"), 256);
        assert_eq!(parse_memory_mb("1GiB"), 1024);
        assert_eq!(parse_memory_mb("268435456"), 256);
        assert_eq!(parse_memory_mb("bogus"), 0);
    }

    #[test]
    fn socket_override_wins() {
        std::env::set_var("HORCRUX_INCUS_SOCKET", "/tmp/hx-test-incus.sock");
        assert_eq!(
            Backend::Incus.socket_path(),
            PathBuf::from("/tmp/hx-test-incus.sock")
        );
        std::env::remove_var("HORCRUX_INCUS_SOCKET");
        // Without an override some default is always returned.
        assert!(Backend::Lxd.socket_path().ends_with("unix.socket"));
    }
}

/// Image source for an LXD/Incus container from the form's image field:
/// `remote:alias` as given, `distro/release` from the public `images:`
/// remote, anything else (a local alias or fingerprint) as given; empty
/// means Ubuntu 22.04.
pub fn instance_image(rootfs: &str) -> String {
    let r = rootfs.trim();
    if r.is_empty() {
        "images:ubuntu/22.04".to_string()
    } else if r.contains(':') || !r.contains('/') || r.starts_with('/') {
        r.to_string()
    } else {
        format!("images:{r}")
    }
}

/// Image source for an LXD/Incus *VM*: like `instance_image`, but an empty
/// field means Ubuntu 22.04 from the backend's VM-capable source - LXD's
/// `ubuntu:` remote (the bare `ubuntu/22.04` alias has no remote and is not
/// a fingerprint, so `lxc init` failed), Incus's `images:` remote.
pub fn vm_instance_image(backend: Backend, image: &str) -> String {
    if image.trim().is_empty() {
        match backend {
            Backend::Lxd => "ubuntu:22.04".to_string(),
            Backend::Incus => "images:ubuntu/22.04".to_string(),
        }
    } else {
        instance_image(image)
    }
}

/// Whether a VM from this (resolved) image must be created with
/// `security.secureboot=false`. LXD/Incus boot VMs with Secure Boot on, but
/// only Ubuntu images ship a signed shim: alpine, debian, ... fail to start
/// with "image ... incompatible with secureboot". Ubuntu stays signed;
/// everything else (and unknown local images) boots without it.
pub fn vm_needs_secureboot_off(resolved_image: &str) -> bool {
    let signed = resolved_image.starts_with("ubuntu:")
        || resolved_image.starts_with("ubuntu-daily:")
        || resolved_image.starts_with("images:ubuntu/");
    !signed
}

/// Refuse an instance name or image that `incus init` / `lxc init` would
/// read as something other than a positional argument. Both go on the
/// command line unquoted by a shell but still through the CLI's flag
/// parser, so an image of `-craw.lxc=lxc.mount.entry=/ host none bind`
/// or `-csecurity.privileged=true` (or a name starting with `-`) became
/// instance config instead of an image - a user allowed to create
/// containers/VMs could get a privileged instance or bind-mount the host.
/// Names: letters, digits and `-`, starting with a letter or digit (Incus
/// and LXD accept a subset of this). Images: no leading `-` or `/` (a host
/// path is not an instance image), no whitespace or control characters.
pub fn validate_instance_create(name: &str, image: &str) -> Result<()> {
    let mut chars = name.chars();
    let name_ok = matches!(chars.next(), Some(c) if c.is_ascii_alphanumeric())
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '-');
    if !name_ok {
        return Err(Error::Validation(format!(
            "Invalid instance name '{name}': use letters, digits and '-' \
             (starting with a letter or digit)"
        )));
    }
    let image = image.trim();
    if image.starts_with('-')
        || image.starts_with('/')
        || image.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return Err(Error::Validation(format!(
            "Invalid instance image '{image}': give `distro/release`, \
             `remote:alias` or a local alias/fingerprint"
        )));
    }
    Ok(())
}

#[cfg(test)]
mod instance_image_tests {
    #[test]
    fn image_sources() {
        assert_eq!(super::instance_image("alpine/3.20"), "images:alpine/3.20");
        assert_eq!(
            super::instance_image("images:debian/12"),
            "images:debian/12"
        );
        assert_eq!(super::instance_image("my-local"), "my-local");
        assert_eq!(super::instance_image(" "), "images:ubuntu/22.04");
    }

    #[test]
    fn vm_default_image_has_a_remote() {
        use super::{vm_instance_image, Backend};
        assert_eq!(vm_instance_image(Backend::Lxd, ""), "ubuntu:22.04");
        assert_eq!(vm_instance_image(Backend::Lxd, "  "), "ubuntu:22.04");
        assert_eq!(vm_instance_image(Backend::Incus, ""), "images:ubuntu/22.04");
        assert_eq!(
            vm_instance_image(Backend::Lxd, "alpine/3.22"),
            "images:alpine/3.22"
        );
    }

    #[test]
    fn secureboot_only_for_ubuntu_images() {
        use super::vm_needs_secureboot_off as off;
        assert!(!off("ubuntu:22.04"));
        assert!(!off("images:ubuntu/22.04"));
        assert!(off("images:alpine/3.22"));
        assert!(off("images:debian/12"));
        assert!(off("my-local-image"));
    }

    #[test]
    fn operation_path_is_encoded() {
        assert_eq!(super::operation_path("a-b"), "/1.0/operations/a-b");
        assert_eq!(super::operation_path("a/b"), "/1.0/operations/a%2Fb");
    }

    #[test]
    fn operation_finished_reads_the_final_states() {
        use super::operation_finished as fin;
        let op = |code: u64| format!(r#"{{"metadata":{{"status_code":{code}}}}}"#).into_bytes();
        assert!(fin(404, b"{}"), "a gone operation is over");
        assert!(fin(200, &op(200)), "success");
        assert!(fin(200, &op(400)), "failure");
        assert!(fin(200, &op(401)), "cancelled");
        assert!(!fin(200, &op(103)), "running");
        assert!(!fin(200, &op(104)), "cancelling");
        assert!(!fin(504, b"not json"), "an unreadable answer is not proof");
    }

    /// Fake daemon on a Unix socket: answers each request with the next
    /// canned response and records the request lines.
    async fn fake_daemon(
        tag: &str,
        answers: Vec<&'static str>,
    ) -> (std::path::PathBuf, tokio::task::JoinHandle<Vec<String>>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let path = std::env::temp_dir().join(format!("hx-{tag}-{}.sock", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let listener = tokio::net::UnixListener::bind(&path).unwrap();
        let server = tokio::spawn(async move {
            let mut seen = Vec::new();
            for body in answers {
                let Ok(Ok((mut s, _))) =
                    tokio::time::timeout(std::time::Duration::from_secs(3), listener.accept())
                        .await
                else {
                    break;
                };
                let mut buf = vec![0u8; 2048];
                let n = s.read(&mut buf).await.unwrap();
                let req = String::from_utf8_lossy(&buf[..n]);
                seen.push(req.lines().next().unwrap_or("").to_string());
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}",
                    body.len()
                );
                s.write_all(resp.as_bytes()).await.unwrap();
            }
            seen
        });
        (path, server)
    }

    #[tokio::test]
    async fn finish_operation_does_not_cancel_an_operation_that_ended() {
        // The daemon ended the operation itself (control websocket closed):
        // a DELETE now would race its teardown, so none may be sent.
        let (path, server) = fake_daemon(
            "finish-ended",
            vec![r#"{"metadata":{"status_code":200}}"#, "{}"],
        )
        .await;
        let client = super::Client {
            backend: super::Backend::Incus,
            socket: path.clone(),
            timeout: std::time::Duration::from_secs(5),
        };
        client
            .finish_operation("op-1", std::time::Duration::from_secs(1))
            .await;
        let seen = server.await.unwrap();
        assert_eq!(
            seen,
            vec!["GET /1.0/operations/op-1/wait?timeout=1 HTTP/1.1".to_string()]
        );
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn finish_operation_cancels_one_still_running() {
        let (path, server) = fake_daemon(
            "finish-running",
            vec![r#"{"metadata":{"status_code":103}}"#, "{}"],
        )
        .await;
        let client = super::Client {
            backend: super::Backend::Incus,
            socket: path.clone(),
            timeout: std::time::Duration::from_secs(5),
        };
        client
            .finish_operation("op-2", std::time::Duration::from_secs(1))
            .await;
        let seen = server.await.unwrap();
        assert_eq!(
            seen,
            vec![
                "GET /1.0/operations/op-2/wait?timeout=1 HTTP/1.1".to_string(),
                "DELETE /1.0/operations/op-2 HTTP/1.1".to_string(),
            ]
        );
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn env_secs_falls_back_on_bad_values() {
        use super::env_secs;
        std::env::set_var("HX_TEST_ENV_SECS_A", "12");
        std::env::set_var("HX_TEST_ENV_SECS_B", "zero");
        std::env::set_var("HX_TEST_ENV_SECS_C", "0");
        assert_eq!(env_secs("HX_TEST_ENV_SECS_A", 5), 12);
        assert_eq!(env_secs("HX_TEST_ENV_SECS_B", 5), 5);
        assert_eq!(env_secs("HX_TEST_ENV_SECS_C", 5), 5);
        assert_eq!(env_secs("HX_TEST_ENV_SECS_UNSET", 7), 7);
    }

    #[tokio::test]
    async fn cancel_operation_sends_delete() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let path = std::env::temp_dir().join(format!("hx-cancel-{}.sock", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let listener = tokio::net::UnixListener::bind(&path).unwrap();
        let server = tokio::spawn(async move {
            let (mut s, _) = listener.accept().await.unwrap();
            let mut buf = vec![0u8; 1024];
            let n = s.read(&mut buf).await.unwrap();
            s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}")
                .await
                .unwrap();
            String::from_utf8_lossy(&buf[..n]).to_string()
        });
        let client = super::Client {
            backend: super::Backend::Lxd,
            socket: path.clone(),
            timeout: std::time::Duration::from_secs(5),
        };
        client.cancel_operation("op-1").await;
        let req = server.await.unwrap();
        assert!(
            req.starts_with("DELETE /1.0/operations/op-1 HTTP/1.1"),
            "{req}"
        );
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn create_refuses_flag_like_names_and_images() {
        let v = super::validate_instance_create;
        assert!(v("web-1", "alpine/3.20").is_ok());
        assert!(v("web1", "images:debian/12").is_ok());
        assert!(v("web1", "my-local").is_ok());
        assert!(v("web1", "").is_ok());
        assert!(v("web1", "-csecurity.privileged=true").is_err());
        assert!(v("web1", "--config=raw.lxc=x").is_err());
        assert!(v("web1", "/var/lib/horcrux/backups/x.tar").is_err());
        assert!(v("web1", "alpine/3.20 -c x").is_err());
        assert!(v("-csecurity.privileged=true", "alpine/3.20").is_err());
        assert!(v("--vm", "alpine/3.20").is_err());
        assert!(v("", "alpine/3.20").is_err());
        assert!(v("a b", "alpine/3.20").is_err());
    }
}
