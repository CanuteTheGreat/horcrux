//! uniffi bindings of the Horcrux Console client core for the mobile apps
//! (Kotlin on Android, Swift on iOS). The protocol lives in
//! horcrux-console-client only; the apps decode, draw and read their
//! devices, and call in here for everything that crosses the network.
//!
//! Calls that talk to the node block: apps call them off the UI thread.
//! Session events arrive on a thread of this library through
//! [`ConsoleListener`].
use horcrux_console_client::files::FileCmd;
use horcrux_console_client::session::{FromSession, ToSession};
use horcrux_console_client::touch::{Action, Mode, TouchModel, TouchSettings};
use horcrux_console_client::{addr, ask, frame, keys, link, net, pad, session, Options};
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};

uniffi::setup_scaffolding!();

#[derive(Debug, uniffi::Error)]
pub enum ConsoleError {
    /// The node's certificate is not trusted yet (or changed): show the
    /// fingerprint, let the user compare it with the node, and connect
    /// again with it in `cert_sha256`.
    Untrusted {
        fingerprint: String,
        reason: String,
    },
    Failed {
        reason: String,
    },
}

impl std::fmt::Display for ConsoleError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ConsoleError::Untrusted { reason, .. } | ConsoleError::Failed { reason } => {
                f.write_str(reason)
            }
        }
    }
}

impl std::error::Error for ConsoleError {}

fn failed(reason: impl Into<String>) -> ConsoleError {
    ConsoleError::Failed {
        reason: reason.into(),
    }
}

/// How to reach a node. Values come from the app's own settings.
#[derive(Debug, Clone, uniffi::Record)]
pub struct NodeConfig {
    /// The node's address, as typed or as returned by `normalize_node` /
    /// `resolve_node` (`https://host:port`). `Node.login` accepts what a
    /// person types ("10.0.0.5", "host:8006", "[fd00::1]") too.
    pub node: String,
    pub user: String,
    /// SHA-256 of the node's certificate the user trusted (empty: none yet).
    pub cert_sha256: String,
    /// The node's CA certificate (PEM), instead of a fingerprint.
    pub ca_pem: Vec<u8>,
    /// How long ICE/DTLS may take before a session gives up (ms).
    pub connect_timeout_ms: i64,
}

impl NodeConfig {
    fn options(&self) -> Options {
        Options {
            node: addr::normalize(&self.node).unwrap_or_else(|_| self.node.trim().to_string()),
            user: self.user.trim().to_string(),
            cert_sha256: self.cert_sha256.clone(),
            ca_pem: self.ca_pem.clone(),
            connect_timeout_ms: self.connect_timeout_ms.max(0) as u64,
            ..Default::default()
        }
    }
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct Vm {
    pub id: String,
    pub name: String,
    /// The console profile that fits the VM: "gaming" (a passed-through
    /// device), "console" (no video card) or "desktop".
    pub suggested_profile: String,
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct VmList {
    pub vms: Vec<Vm>,
    /// VMs of the node the console cannot show now (stopped, not QEMU).
    pub hidden: i32,
}

/// One console session of a VM (who is connected).
#[derive(Debug, Clone, uniffi::Record)]
pub struct SessionRow {
    pub id: String,
    pub user: String,
    pub profile: String,
    /// RFC 3339 start time.
    pub started: String,
    pub connected: bool,
    pub video_source: String,
    pub input_denied: u64,
}

/// A `horcrux-console://` link.
#[derive(Debug, Clone, uniffi::Record)]
pub struct ConsoleLink {
    pub node: String,
    pub vm: String,
    pub profile: Option<String>,
    pub user: Option<String>,
}

#[uniffi::export]
pub fn parse_console_link(url: String) -> Result<ConsoleLink, ConsoleError> {
    let l = link::parse_link(&url).map_err(failed)?;
    Ok(ConsoleLink {
        node: l.node,
        vm: l.vm,
        profile: l.profile,
        user: l.user,
    })
}

/// What the user typed for the node ("10.0.0.5", "host:8006", "[fd00::1]",
/// "HTTP://Host/") as the one stored form `https://host[:port]`: https unless
/// `http://` was typed, lower-case host, IPv6 in brackets, path dropped. No
/// network access; a missing port stays missing (see `resolve_node`). Fails
/// with a sentence for the user.
#[uniffi::export]
pub fn normalize_node(input: String) -> Result<String, ConsoleError> {
    addr::normalize(&input).map_err(failed)
}

/// Like `normalize_node`, and when no port was typed finds it: 8006 first,
/// then 443 (80 for `http://`), whichever answers a connection (an
/// untrusted certificate counts as an answer). Blocks for at most one
/// `connect_timeout_ms` (1 to 5 s); call it off the UI thread. An explicit
/// port is used as typed, without any network access.
#[uniffi::export]
pub fn resolve_node(input: String, connect_timeout_ms: i64) -> Result<String, ConsoleError> {
    let rt = runtime()?;
    rt.block_on(addr::resolve(&input, connect_timeout_ms.max(0) as u64))
        .map_err(failed)
}

/// A Horcrux node found by `probe_node`.
#[derive(Debug, Clone, uniffi::Record)]
pub struct FoundNode {
    /// The address to store (`https://host:port`).
    pub address: String,
    /// The node's Horcrux version.
    pub version: String,
}

/// Asks `address` (a bare host or host:port, typed as for `normalize_node`)
/// whether a Horcrux node answers there: a TLS connection that accepts any
/// certificate and a read-only GET of the public `/api/version` (no
/// credentials are sent). Without a port, 8006 and then 443 are tried.
/// Returns None unless the answer looks like a Horcrux node, and on any
/// failure. Bounded by `connect_timeout_ms` (clamped to 100..3000); call it
/// off the UI thread.
#[uniffi::export]
pub fn probe_node(address: String, connect_timeout_ms: i64) -> Option<FoundNode> {
    std::panic::catch_unwind(|| {
        let rt = runtime().ok()?;
        let ms = connect_timeout_ms.clamp(100, 3000) as u64;
        let f = rt.block_on(horcrux_console_client::probe::probe(&address, ms))?;
        Some(FoundNode {
            address: f.address,
            version: f.version,
        })
    })
    .ok()
    .flatten()
}

/// The `pad` channel state (W3C standard mapping: buttons bit i = button i,
/// axes -32768..32767, triggers 0..255).
#[derive(Debug, Clone, Copy, uniffi::Record)]
pub struct PadState {
    pub index: i32,
    pub buttons: i32,
    pub lx: i16,
    pub ly: i16,
    pub rx: i16,
    pub ry: i16,
    pub lt: i32,
    pub rt: i32,
}

impl From<PadState> for pad::Pad {
    fn from(p: PadState) -> pad::Pad {
        pad::Pad {
            index: p.index.clamp(0, 3) as u8,
            buttons: p.buttons as u32,
            lx: p.lx,
            ly: p.ly,
            rx: p.rx,
            ry: p.ry,
            lt: p.lt.clamp(0, 255) as u8,
            rt: p.rt.clamp(0, 255) as u8,
        }
    }
}

fn runtime() -> Result<Arc<tokio::runtime::Runtime>, ConsoleError> {
    static RT: Mutex<Option<Arc<tokio::runtime::Runtime>>> = Mutex::new(None);
    let mut g = RT.lock().map_err(|_| failed("runtime lock"))?;
    if let Some(rt) = g.as_ref() {
        return Ok(rt.clone());
    }
    let rt = Arc::new(
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("horcrux-console")
            .enable_all()
            .build()
            .map_err(|e| failed(e.to_string()))?,
    );
    *g = Some(rt.clone());
    Ok(rt)
}

/// A logged-in node.
#[derive(uniffi::Object)]
pub struct Node {
    rt: Arc<tokio::runtime::Runtime>,
    api: Arc<net::Api>,
    opts: Options,
}

#[uniffi::export]
impl Node {
    /// Log in with a password. An untrusted certificate fails with
    /// [`ConsoleError::Untrusted`] and the fingerprint the node presented.
    #[uniffi::constructor]
    pub fn login(config: NodeConfig, password: String) -> Result<Arc<Node>, ConsoleError> {
        let opts = config.options();
        if opts.user.is_empty() {
            return Err(failed("Enter a user name"));
        }
        let rt = runtime()?;
        let t = net::tls(&opts).map_err(failed)?;
        let pinned = !opts.cert_sha256.is_empty() || !opts.ca_pem.is_empty();
        let want = opts.cert_sha256.replace(':', "").to_ascii_lowercase();
        let api = rt
            .block_on(net::Api::login(&opts, &t, &password))
            .map_err(|message| match t.seen().filter(|fp| *fp != want) {
                Some(fingerprint) => ConsoleError::Untrusted {
                    reason: if pinned {
                        format!("The node's certificate changed since you trusted it ({message})")
                    } else {
                        "The node's certificate is not trusted yet. Compare its SHA-256 with the node (System > Certificates) before trusting it.".into()
                    },
                    fingerprint,
                },
                None => failed(message),
            })?;
        // later calls use the address login settled on (port found)
        let opts = Options {
            node: api.base.clone(),
            ..opts
        };
        Ok(Arc::new(Node {
            rt,
            api: Arc::new(api),
            opts,
        }))
    }

    /// Use an API token instead of a password.
    #[uniffi::constructor]
    pub fn with_token(config: NodeConfig, token: String) -> Result<Arc<Node>, ConsoleError> {
        let opts = config.options();
        let rt = runtime()?;
        let t = net::tls(&opts).map_err(failed)?;
        let api = net::Api::with_token(&opts, &t, &token).map_err(failed)?;
        let opts = Options {
            node: api.base.clone(),
            ..opts
        };
        Ok(Arc::new(Node {
            rt,
            api: Arc::new(api),
            opts,
        }))
    }

    /// The address this node is reached at (`https://host:port`), the form
    /// to store and to key the trusted certificate by.
    pub fn node(&self) -> String {
        self.api.base.clone()
    }

    /// The login ticket (to resume without the password while it is valid).
    pub fn token(&self) -> String {
        self.api.token.clone()
    }

    /// VMs the Horcrux Console can show now.
    pub fn console_vms(&self) -> Result<VmList, ConsoleError> {
        let (vms, hidden) = self.rt.block_on(self.api.console_vms()).map_err(failed)?;
        Ok(VmList {
            vms: vms
                .into_iter()
                .map(|v| Vm {
                    id: v.id,
                    name: v.name,
                    suggested_profile: v.suggested,
                })
                .collect(),
            hidden: hidden as i32,
        })
    }

    /// The console sessions of `vm` this user may see: their own, and every
    /// user's with VM.PowerMgmt on the VM.
    pub fn sessions(&self, vm: String) -> Result<Vec<SessionRow>, ConsoleError> {
        let rows = self
            .rt
            .block_on(horcrux_console_client::sessions::list(&self.api, &vm))
            .map_err(failed)?;
        Ok(rows
            .into_iter()
            .map(|r| SessionRow {
                id: r.id,
                user: r.user,
                profile: r.profile,
                started: r.started,
                connected: r.connected,
                video_source: r.video_source,
                input_denied: r.input_denied,
            })
            .collect())
    }

    /// End console session `id` of `vm` (your own; others need VM.PowerMgmt).
    pub fn end_session(&self, vm: String, id: String) -> Result<(), ConsoleError> {
        self.rt
            .block_on(horcrux_console_client::sessions::end(&self.api, &vm, &id))
            .map_err(failed)
    }

    /// The user's click on a question of the node: `sent:<result>`, `only-owner` (403: only the owner of the domain may answer; the
    /// request stays a no) or `failed:<why>`.
    pub fn answer_ask(&self, vm: String, id: String, allow: bool) -> String {
        match self.rt.block_on(ask::answer(&self.api, &vm, &id, allow)) {
            ask::Answer::Sent(r) => format!("sent:{r}"),
            ask::Answer::OnlyOwner => "only-owner".into(),
            ask::Answer::Failed(e) => format!("failed:{e}"),
        }
    }

    /// The text the app shows after `only-owner`.
    pub fn only_owner_text(&self) -> String {
        ask::ONLY_OWNER.into()
    }

    /// Open a console session that only watches (no input, microphone or
    /// USB), even when the user may send input; otherwise like [`Node::open`].
    pub fn open_view_only(
        &self,
        vm: String,
        profile: String,
        audio: bool,
        listener: Arc<dyn ConsoleListener>,
    ) -> Result<Arc<Session>, ConsoleError> {
        self.open_with(vm, profile, audio, true, listener)
    }

    /// Open a console session; events go to `listener` until
    /// [`ConsoleListener::on_closed`].
    pub fn open(
        &self,
        vm: String,
        profile: String,
        audio: bool,
        listener: Arc<dyn ConsoleListener>,
    ) -> Result<Arc<Session>, ConsoleError> {
        self.open_with(vm, profile, audio, false, listener)
    }
}

impl Node {
    fn open_with(
        &self,
        vm: String,
        profile: String,
        audio: bool,
        view_only: bool,
        listener: Arc<dyn ConsoleListener>,
    ) -> Result<Arc<Session>, ConsoleError> {
        let opts = Options {
            vm,
            profile,
            audio,
            view_only,
            ..self.opts.clone()
        };
        // opening is a chain of calls (status, signalling socket, ticket, offer/answer, ICE):
        // each has its own limit, and the whole chain has one, so the app never waits on
        // a node that does not answer without an error to show
        let total = std::time::Duration::from_millis(opts.connect_timeout_ms.saturating_mul(3))
            .max(std::time::Duration::from_secs(45));
        let st = self
            .rt
            .block_on(async {
                tokio::time::timeout(total, session::start(&opts, &self.api))
                    .await
                    .unwrap_or_else(|_| {
                        Err(format!(
                            "timed out after {} s: the node did not answer while opening the console",
                            total.as_secs()
                        ))
                    })
            })
            .map_err(failed)?;
        let from = st.from;
        let frame = st.frame;
        let asks: Arc<Mutex<ask::AskQueue>> = Arc::default();
        let asks_in = asks.clone();
        std::thread::Builder::new()
            .name("horcrux-console-events".into())
            .spawn(move || {
                while let Ok(m) = from.recv() {
                    match m {
                        FromSession::Frame(au, _) => listener.on_video(au),
                        FromSession::Audio(p, _) => listener.on_audio(p),
                        // The node's questions are validated and kept by the core's queue (never by the app); the app is told
                        // `{"t":"asks"}` and reads them with `Session.asks_json()`. A malformed or surplus question is not shown.
                        FromSession::Ctl(v) if v["t"] == "ask" => {
                            let kept = asks_in
                                .lock()
                                .map(|mut q| q.push(&v, std::time::Instant::now()))
                                .unwrap_or(false);
                            if kept {
                                listener.on_ctl(json!({"t": "asks"}).to_string());
                            }
                        }
                        FromSession::Ctl(v) => listener.on_ctl(v.to_string()),
                        FromSession::Cursor(v) => listener.on_cursor(v.to_string()),
                        FromSession::Clip(v) => {
                            if let Some(t) = v["text"].as_str() {
                                listener.on_clip(t.to_string())
                            }
                        }
                        FromSession::File(e) => {
                            listener.on_files(serde_json::to_string(&e).unwrap_or_default())
                        }
                        FromSession::Connected => listener.on_connected(),
                        FromSession::Closed(r) => {
                            listener.on_closed(r);
                            return;
                        }
                    }
                }
                listener.on_closed("closed".into());
            })
            .map_err(|e| failed(e.to_string()))?;
        Ok(Arc::new(Session {
            to: st.to,
            id: st.session,
            path: st.path.to_string(),
            frame,
            asks,
        }))
    }
}

/// Session events, called on a library thread (not the UI thread).
#[uniffi::export(with_foreign)]
pub trait ConsoleListener: Send + Sync {
    /// ICE and DTLS are up.
    fn on_connected(&self);
    /// One H.264 access unit (Annex B).
    fn on_video(&self, access_unit: Vec<u8>);
    /// One Opus packet (48 kHz).
    fn on_audio(&self, packet: Vec<u8>);
    /// A `ctl` message (JSON: hello, layout, stats, pong, ...).
    fn on_ctl(&self, json: String);
    /// A `cursor` message (JSON: shape or position).
    fn on_cursor(&self, json: String);
    /// Text the guest put on its clipboard.
    fn on_clip(&self, text: String);
    /// A file transfer or print job event (JSON, `t` = `listing`,
    /// `progress`, `done`, `failed` or `print`; C5).
    fn on_files(&self, json: String);
    /// The session ended (reason for the user).
    fn on_closed(&self, reason: String);
}

/// A running console session: input towards the guest.
#[derive(uniffi::Object)]
pub struct Session {
    to: tokio::sync::mpsc::UnboundedSender<ToSession>,
    id: String,
    path: String,
    frame: frame::Frame,
    asks: Arc<Mutex<ask::AskQueue>>,
}

/// The queue as the app shows it. The sentence is built by the core from the node's own fields; the preview is plain text for its own box.
fn asks_to_json(q: &ask::AskQueue, who: &str, now: std::time::Instant) -> Value {
    Value::Array(
        q.items()
            .iter()
            .map(|a| {
                json!({
                    "id": a.id,
                    "sentence": a.sentence(who),
                    "dir": if a.dir == ask::Dir::In { "in" } else { "out" },
                    "kind": if a.kind == ask::Kind::File { "file" } else { "clipboard" },
                    "summary": a.summary,
                    "preview": a.preview,
                    "remaining_secs": ask::TTL.saturating_sub(now.saturating_duration_since(a.at)).as_secs(),
                })
            })
            .collect(),
    )
}

/// While the picture is hidden (the node's record is missing or wrong) nothing that acts on the guest is sent: the user cannot see it.
fn allowed_when_hidden(m: &ToSession) -> bool {
    matches!(m, ToSession::Bye | ToSession::Keyframe)
        || matches!(m, ToSession::Ctl(v) if matches!(v["t"].as_str(), Some("display" | "quality" | "limits" | "bye")))
}

impl Session {
    fn send(&self, m: ToSession) {
        if self.frame.hides_picture() && !allowed_when_hidden(&m) {
            return;
        }
        let _ = self.to.send(m);
    }
}

/// One step of the touch model, as input or a redraw.
#[derive(Debug, Clone, uniffi::Enum)]
pub enum TouchAction {
    Motion { kind: i32, x: i32, y: i32 },
    Button { button: i32, down: bool },
    Wheel { dx: i32, dy: i32 },
    View,
    Gesture { name: String },
}

impl From<Action> for TouchAction {
    fn from(a: Action) -> TouchAction {
        match a {
            Action::Motion { kind, x, y } => TouchAction::Motion {
                kind: kind as i32,
                x,
                y,
            },
            Action::Button { b, down } => TouchAction::Button {
                button: b as i32,
                down,
            },
            Action::Wheel { dx, dy } => TouchAction::Wheel { dx, dy },
            Action::View => TouchAction::View,
            Action::Gesture(g) => TouchAction::Gesture { name: g.into() },
        }
    }
}

#[uniffi::export]
impl Session {
    pub fn id(&self) -> String {
        self.id.clone()
    }

    /// `direct`, `direct+relay` or `relay`.
    pub fn path(&self) -> String {
        self.path.clone()
    }

    /// What to draw around the picture (JSON from the core's `Frame::to_json`): `draws`, `text`, `colour` (the colour's name), `name`,
    /// `bg`/`fg` (`#rrggbb` from the fixed palette), `hide_picture`, `line`. The app draws the bar and the border; the guest cannot.
    pub fn frame_json(&self) -> String {
        self.frame.to_json().to_string()
    }

    /// The node's open questions (JSON array of `{id, sentence_who_less, dir, kind, summary, preview, remaining_secs}`), oldest first;
    /// expired ones are gone. `who` is the label the app shows ("WORK (work)"), put in the sentence by the core.
    pub fn asks_json(&self, who: String) -> String {
        let now = std::time::Instant::now();
        let Ok(mut q) = self.asks.lock() else {
            return "[]".into();
        };
        q.expire(now);
        asks_to_json(&q, &who, now).to_string()
    }

    /// The user answered the first question with this id (it leaves the queue). Returns false for an unknown id.
    pub fn ask_done(&self, id: String) -> bool {
        self.asks.lock().map(|mut q| q.remove(&id)).unwrap_or(false)
    }

    /// A key by W3C code (`KeyA`, `Enter`, `ShiftLeft`, ...).
    pub fn key(&self, code: String, down: bool) {
        self.send(ToSession::Key(code, down));
    }

    /// Type text from an on-screen keyboard (US layout codes); returns how
    /// many characters could not be typed.
    pub fn type_text(&self, text: String) -> i32 {
        let (k, skipped) = keys::soft_keys(&text);
        for (code, shift) in k {
            if shift {
                self.send(ToSession::Key("ShiftLeft".into(), true));
            }
            self.send(ToSession::Key(code.clone(), true));
            self.send(ToSession::Key(code, false));
            if shift {
                self.send(ToSession::Key("ShiftLeft".into(), false));
            }
        }
        skipped as i32
    }

    /// Pointer to a guest pixel.
    pub fn motion_abs(&self, x: i32, y: i32) {
        self.send(ToSession::Motion(1, x, y));
    }

    /// Raw relative motion (gaming profile).
    pub fn motion_rel(&self, dx: i32, dy: i32) {
        self.send(ToSession::Motion(2, dx, dy));
    }

    /// Mouse button: 0 left, 1 middle, 2 right, 3 back, 4 forward.
    pub fn button(&self, button: i32, down: bool) {
        self.send(ToSession::Button(button.max(0) as u32, down));
    }

    pub fn wheel(&self, dx: i32, dy: i32) {
        self.send(ToSession::Wheel(dx, dy));
    }

    pub fn pad(&self, state: PadState) {
        self.send(ToSession::Pad(pad::Pad::from(state).bytes()));
    }

    pub fn clipboard(&self, text: String) {
        self.send(ToSession::Clip(text));
    }

    /// List a folder of the guest (relative to its file root; "" = the
    /// root); the answer is an `on_files` `listing` with the same `req`.
    pub fn files_list(&self, req: u32, path: String) {
        self.send(ToSession::Files(FileCmd::List { req, path }));
    }

    /// Upload a local file into a guest folder; `id` (below 2^31) names
    /// the transfer in `on_files` events.
    pub fn files_upload(&self, id: u32, local_path: String, guest_dir: String) {
        self.send(ToSession::Files(FileCmd::Upload {
            id,
            local: local_path.into(),
            dir: guest_dir,
        }));
    }

    /// Download a guest file into a local folder.
    pub fn files_download(&self, id: u32, guest_path: String, local_dir: String) {
        self.send(ToSession::Files(FileCmd::Download {
            id,
            path: guest_path,
            dest: local_dir.into(),
        }));
    }

    pub fn files_cancel(&self, id: u32) {
        self.send(ToSession::Files(FileCmd::Cancel { id }));
    }

    /// Where the guest's print jobs are saved (an app folder); `on_files`
    /// `print` names the file.
    pub fn files_print_dir(&self, dir: String) {
        self.send(ToSession::Files(FileCmd::PrintDir { dir: dir.into() }));
    }

    /// Ask the guest for a screen size (guest tools).
    pub fn resize(&self, width: i32, height: i32, refresh_hz: i32) {
        self.send(ToSession::Ctl(
            json!({"t": "resize", "width": width, "height": height, "refresh_hz": refresh_hz}),
        ));
    }

    /// The data saver: cap the session's video (0, 0 = no cap).
    pub fn limits(&self, max_kbps: i32, max_fps: i32) {
        self.send(ToSession::Ctl(
            json!({"t": "limits", "max_kbps": max_kbps, "max_fps": max_fps}),
        ));
    }

    /// Any other `ctl` message (JSON object).
    pub fn ctl(&self, json: String) -> Result<(), ConsoleError> {
        let v: Value = serde_json::from_str(&json).map_err(|e| failed(e.to_string()))?;
        if !v.is_object() {
            return Err(failed("ctl message must be a JSON object"));
        }
        self.send(ToSession::Ctl(v));
        Ok(())
    }

    /// Ask for a keyframe (after a decoder error).
    pub fn keyframe(&self) {
        self.send(ToSession::Keyframe);
    }

    /// Send what the touch model produced.
    pub fn apply(&self, actions: Vec<TouchAction>) {
        for a in actions {
            match a {
                TouchAction::Motion { kind, x, y } => {
                    self.send(ToSession::Motion(kind.clamp(1, 2) as u8, x, y))
                }
                TouchAction::Button { button, down } => {
                    self.send(ToSession::Button(button.max(0) as u32, down))
                }
                TouchAction::Wheel { dx, dy } => self.send(ToSession::Wheel(dx, dy)),
                TouchAction::View | TouchAction::Gesture { .. } => {}
            }
        }
    }

    /// End the session (tells the node, releases the relay). Not `close`:
    /// that name is the bindings' own (it frees the handle).
    pub fn end(&self) {
        self.send(ToSession::Bye);
    }
}

#[derive(Debug, Clone, Copy, uniffi::Record)]
pub struct TouchView {
    pub zoom: f64,
    pub tx: f64,
    pub ty: f64,
    pub cursor_visible: bool,
    pub cursor_x: f64,
    pub cursor_y: f64,
}

/// The touch values the node sent, for the app's own controls.
#[derive(Debug, Clone, uniffi::Record)]
pub struct MobileSettings {
    pub touch_mode: String,
    pub trackpad_speed_pct: i32,
    pub tap_max_ms: i32,
    pub tap_slop_px: i32,
    pub double_tap_ms: i32,
    pub scroll_step_px: i32,
    pub max_zoom_pct: i32,
    pub virtual_gamepad: String,
    pub key_bar: bool,
    pub data_saver: String,
    pub data_saver_max_kbps: i32,
    pub data_saver_max_fps: i32,
}

/// The web client's touch gesture model (see horcrux-console-client
/// `touch`). Coordinates in view pixels, times in ms (monotonic).
#[derive(uniffi::Object)]
pub struct Touch {
    m: Mutex<TouchModel>,
}

fn acts(v: Vec<Action>) -> Vec<TouchAction> {
    v.into_iter().map(TouchAction::from).collect()
}

#[uniffi::export]
impl Touch {
    /// From the session hello (`ctl` JSON with `"t":"hello"`).
    #[uniffi::constructor]
    pub fn from_hello(hello_json: String) -> Result<Arc<Touch>, ConsoleError> {
        let h: Value = serde_json::from_str(&hello_json).map_err(|e| failed(e.to_string()))?;
        let s = TouchSettings::from_hello(&h).map_err(failed)?;
        let mut m = TouchModel::new(s);
        m.set_hello(&h);
        Ok(Arc::new(Touch { m: Mutex::new(m) }))
    }

    pub fn settings(&self) -> MobileSettings {
        let m = self.m.lock().unwrap_or_else(|e| e.into_inner());
        let s = m.settings().clone();
        MobileSettings {
            touch_mode: s.touch_mode,
            trackpad_speed_pct: s.trackpad_speed_pct as i32,
            tap_max_ms: s.tap_max_ms as i32,
            tap_slop_px: s.tap_slop_px as i32,
            double_tap_ms: s.double_tap_ms as i32,
            scroll_step_px: s.scroll_step_px as i32,
            max_zoom_pct: s.max_zoom_pct as i32,
            virtual_gamepad: s.virtual_gamepad,
            key_bar: s.key_bar,
            data_saver: s.data_saver,
            data_saver_max_kbps: s.data_saver_max_kbps as i32,
            data_saver_max_fps: s.data_saver_max_fps as i32,
        }
    }

    pub fn trackpad(&self) -> bool {
        self.lock().mode() == Mode::Trackpad
    }

    pub fn set_trackpad(&self, on: bool) -> Vec<TouchAction> {
        acts(
            self.lock()
                .set_mode(if on { Mode::Trackpad } else { Mode::Touch }),
        )
    }

    pub fn set_view(&self, width: f64, height: f64) -> Vec<TouchAction> {
        acts(self.lock().set_view(width, height))
    }

    pub fn set_guest(&self, width: f64, height: f64) -> Vec<TouchAction> {
        acts(self.lock().set_guest(width, height))
    }

    pub fn set_guest_cursor(&self, x: f64, y: f64) {
        self.lock().set_guest_cursor(x, y)
    }

    pub fn set_zoom(&self, zoom: f64, tx: f64, ty: f64) -> Vec<TouchAction> {
        acts(self.lock().set_zoom(zoom, tx, ty))
    }

    pub fn view(&self) -> TouchView {
        let v = self.lock().view();
        TouchView {
            zoom: v.zoom,
            tx: v.tx,
            ty: v.ty,
            cursor_visible: v.cursor.is_some(),
            cursor_x: v.cursor.map(|c| c.0).unwrap_or(0.0),
            cursor_y: v.cursor.map(|c| c.1).unwrap_or(0.0),
        }
    }

    /// Guest pixel under a view point (None before the first picture).
    pub fn guest_of_view(&self, x: f64, y: f64) -> Option<Vec<i32>> {
        self.lock().guest_of_view(x, y).map(|(a, b)| vec![a, b])
    }

    pub fn next_deadline(&self) -> Option<f64> {
        self.lock().next_deadline()
    }

    pub fn tick(&self, now_ms: f64) -> Vec<TouchAction> {
        acts(self.lock().tick(now_ms))
    }

    pub fn down(&self, id: i64, x: f64, y: f64, now_ms: f64) -> Vec<TouchAction> {
        acts(self.lock().down(id, x, y, now_ms))
    }

    pub fn moved(&self, id: i64, x: f64, y: f64, now_ms: f64) -> Vec<TouchAction> {
        acts(self.lock().move_to(id, x, y, now_ms))
    }

    pub fn up(&self, id: i64, x: f64, y: f64, now_ms: f64, cancelled: bool) -> Vec<TouchAction> {
        acts(self.lock().up(id, x, y, now_ms, cancelled))
    }
}

impl Touch {
    fn lock(&self) -> std::sync::MutexGuard<'_, TouchModel> {
        self.m.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// The library's version (shown in the app's About line).
#[uniffi::export]
pub fn core_version() -> String {
    env!("CARGO_PKG_VERSION").to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_app_sees_only_well_formed_questions_and_nothing_acts_on_a_hidden_picture() {
        let mut q = ask::AskQueue::default();
        let now = std::time::Instant::now();
        assert!(q.push(&json!({"t":"ask","id":"0123456789abcdef","dir":"in","kind":"clipboard","summary":"text, 3 characters","preview":"abc"}), now));
        assert!(!q.push(&json!({"t":"ask","id":"../x","dir":"in"}), now));
        let v = asks_to_json(&q, "WORK (work)", now);
        assert_eq!(v.as_array().unwrap().len(), 1);
        assert_eq!(
            v[0]["sentence"],
            "WORK (work) would like to paste text from your clipboard? text, 3 characters"
        );
        assert!(q.remove("0123456789abcdef") && !q.remove("0123456789abcdef"));
        for m in [
            ToSession::Key("KeyA".into(), true),
            ToSession::Motion(1, 1, 1),
            ToSession::Button(0, true),
            ToSession::Clip("x".into()),
            ToSession::Ctl(json!({"t":"resize"})),
        ] {
            assert!(!allowed_when_hidden(&m));
        }
        assert!(allowed_when_hidden(&ToSession::Bye));
    }

    #[test]
    fn frame_json_has_the_text_the_colour_name_and_the_hide_rule() {
        let f = frame::Frame::parse(
            &json!({"mode":"domain","trust":"blue","text":"WORK","name":"work","verified":true}),
        );
        let j = f.to_json();
        assert_eq!(
            (
                j["text"].as_str(),
                j["colour"].as_str(),
                j["bg"].as_str(),
                j["hide_picture"].as_bool()
            ),
            (Some("WORK"), Some("blue"), Some("#1565c0"), Some(false))
        );
        assert_eq!(frame::Frame::NoDomain.to_json()["text"], "NO DOMAIN LABEL");
        assert_eq!(
            frame::Frame::Missing("x".into()).to_json()["hide_picture"],
            true
        );
    }

    #[test]
    fn links_and_pads_cross_the_boundary() {
        let l = parse_console_link("horcrux-console://n.example:8006/vm-1?profile=gaming".into())
            .unwrap();
        assert_eq!(l.node, "https://n.example:8006");
        assert_eq!(l.profile.as_deref(), Some("gaming"));
        assert!(parse_console_link("https://x/y".into()).is_err());
        let b = pad::Pad::from(PadState {
            index: 1,
            buttons: 1,
            lx: -1,
            ly: 0,
            rx: 0,
            ry: 0,
            lt: 255,
            rt: 0,
        })
        .bytes();
        assert_eq!(b[0], 1);
        assert_eq!(b[13], 255);
    }

    #[test]
    fn node_addresses_cross_the_boundary() {
        assert_eq!(
            normalize_node("Host:8006/".into()).unwrap(),
            "https://host:8006"
        );
        assert_eq!(
            normalize_node("fd00::1".into()).unwrap(),
            "https://[fd00::1]"
        );
        assert_eq!(
            resolve_node("[fd00::1]:8006".into(), 1000).unwrap(),
            "https://[fd00::1]:8006"
        );
        assert!(matches!(
            normalize_node("".into()),
            Err(ConsoleError::Failed { .. })
        ));
    }

    #[test]
    fn touch_needs_the_nodes_values() {
        assert!(Touch::from_hello(r#"{"t":"hello"}"#.into()).is_err());
    }

    #[test]
    fn login_refuses_an_empty_user() {
        let cfg = NodeConfig {
            node: "https://127.0.0.1:1".into(),
            user: " ".into(),
            cert_sha256: String::new(),
            ca_pem: Vec::new(),
            connect_timeout_ms: 1000,
        };
        assert!(matches!(
            Node::login(cfg, "x".into()),
            Err(ConsoleError::Failed { .. })
        ));
    }
}
