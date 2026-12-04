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
use horcrux_console_client::{keys, link, net, pad, session, Options};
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
    /// `https://host:port`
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
            node: self.node.trim().trim_end_matches('/').to_string(),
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
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct VmList {
    pub vms: Vec<Vm>,
    /// VMs of the node the console cannot show now (stopped, not QEMU).
    pub hidden: i32,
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
        Ok(Arc::new(Node {
            rt,
            api: Arc::new(api),
            opts,
        }))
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
                })
                .collect(),
            hidden: hidden as i32,
        })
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
        let opts = Options {
            vm,
            profile,
            audio,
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
        std::thread::Builder::new()
            .name("horcrux-console-events".into())
            .spawn(move || {
                while let Ok(m) = from.recv() {
                    match m {
                        FromSession::Frame(au, _) => listener.on_video(au),
                        FromSession::Audio(p, _) => listener.on_audio(p),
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
                        FromSession::Usb(e) => {
                            listener.on_usb(serde_json::to_string(&e).unwrap_or_default())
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
    /// A USB redirection event (JSON, `t` = `attaching`, `attached`,
    /// `connected`, `detached` or `refused`; C5).
    fn on_usb(&self, json: String);
    /// The session ended (reason for the user).
    fn on_closed(&self, reason: String);
}

/// The libusb side of USB redirection; iOS has no USB API for apps, the
/// feature is off there and every call says so.
#[cfg(not(target_os = "ios"))]
mod usb_native {
    use super::{failed, ConsoleError};
    use horcrux_console_client::{usb::Probe, usbdev};

    pub fn list() -> Result<String, ConsoleError> {
        let l = usbdev::list().map_err(failed)?;
        serde_json::to_string(&l).map_err(|e| failed(e.to_string()))
    }
    pub fn open(vid: u16, pid: u16, bus: u8, addr: u8) -> Result<Probe, ConsoleError> {
        usbdev::open(vid, pid, bus, addr).map_err(failed)
    }
    #[cfg(unix)]
    pub fn open_fd(fd: i32, name: &str) -> Result<Probe, ConsoleError> {
        // SAFETY: the Android binding transfers an owned USB descriptor.
        unsafe { usbdev::open_fd(fd, name) }.map_err(failed)
    }

    #[cfg(not(unix))]
    pub fn open_fd(_: i32, _: &str) -> Result<Probe, ConsoleError> {
        Err(failed(
            "USB file descriptors are unavailable on this system",
        ))
    }
}

#[cfg(target_os = "ios")]
mod usb_native {
    use super::{failed, ConsoleError};
    use horcrux_console_client::usb::Probe;

    const NO: &str = "USB redirection is not available on iOS (no USB access for apps)";
    pub fn list() -> Result<String, ConsoleError> {
        Err(failed(NO))
    }
    pub fn open(_: u16, _: u16, _: u8, _: u8) -> Result<Probe, ConsoleError> {
        Err(failed(NO))
    }
    pub fn open_fd(_: i32, _: &str) -> Result<Probe, ConsoleError> {
        Err(failed(NO))
    }
}

/// A running console session: input towards the guest.
#[derive(uniffi::Object)]
pub struct Session {
    to: tokio::sync::mpsc::UnboundedSender<ToSession>,
    id: String,
    path: String,
}

impl Session {
    fn send(&self, m: ToSession) {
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

    /// USB devices of this machine as JSON (`[{"vid","pid","bus","addr",
    /// "class","name"}]`); Linux, Windows and macOS builds (Android lists
    /// devices with `UsbManager`, iOS has no USB access).
    pub fn usb_list(&self) -> Result<String, ConsoleError> {
        usb_native::list()
    }

    /// Redirect a device of this machine into the guest (desktop systems).
    /// Blocks while the device's descriptors are read: not on the UI
    /// thread. Progress comes as `on_usb` events.
    pub fn usb_attach(&self, vid: u16, pid: u16, bus: u8, addr: u8) -> Result<(), ConsoleError> {
        let p = usb_native::open(vid, pid, bus, addr)?;
        self.send(ToSession::Usb(horcrux_console_client::usb::UsbCmd::Attach(
            p,
        )));
        Ok(())
    }

    /// Android: redirect the device behind `fd` (from
    /// a detached `ParcelFileDescriptor` duplicate of an authorized
    /// `UsbDeviceConnection`); the library takes ownership even on error. Blocks
    /// while the descriptors are read: not on the UI thread.
    pub fn usb_attach_fd(&self, fd: i32, name: String) -> Result<(), ConsoleError> {
        let p = usb_native::open_fd(fd, &name)?;
        self.to
            .send(ToSession::Usb(horcrux_console_client::usb::UsbCmd::Attach(
                p,
            )))
            .map_err(|_| failed("The console session has ended"))
    }

    /// Take a redirected device out of the guest (`dev` from the
    /// `attaching` event).
    pub fn usb_detach(&self, dev: u8) {
        self.send(ToSession::Usb(
            horcrux_console_client::usb::UsbCmd::Detach { dev },
        ));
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
