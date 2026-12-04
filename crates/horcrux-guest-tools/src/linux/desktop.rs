//! The Horcrux host's own desktop (Horcrux Console C6): picture and input
//! of the signed-in user's Wayland session.
//!
//! * A session the user is sitting at goes through the xdg-desktop-portal
//!   RemoteDesktop + ScreenCast portals: the desktop's own dialog asks the
//!   user (consent), the compositor shows its screen-sharing indicator while
//!   the session runs, and the portal's restore token (kept per viewer)
//!   lets later sessions of the same viewer start without the dialog until
//!   the user revokes it (`consent = always` asks every time).
//! * A headless session the node started for the viewer (nobody else is
//!   there to ask) uses Mutter's own remote-desktop API with a virtual
//!   monitor sized to the viewer's window.
//!
//! Both hand over a PipeWire stream ([`super::pwcap`]) and take input as
//! evdev key and button codes and absolute pointer positions in the
//! stream's pixels. Everything runs on one thread with a small tokio
//! runtime; the agent loop talks to it through [`Desktop`].
use crate::config::Config;
use futures::StreamExt;
use std::collections::HashMap;
use std::os::fd::OwnedFd;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc as smpsc, Arc};
use std::time::Duration;
use tokio::sync::mpsc;
use zbus::zvariant::{ObjectPath, OwnedObjectPath, OwnedValue, Value};

const PORTAL: &str = "org.freedesktop.portal.Desktop";
const PORTAL_PATH: &str = "/org/freedesktop/portal/desktop";
const RD: &str = "org.freedesktop.portal.RemoteDesktop";
const SC: &str = "org.freedesktop.portal.ScreenCast";
const MUTTER_RD: &str = "org.gnome.Mutter.RemoteDesktop";
const MUTTER_SC: &str = "org.gnome.Mutter.ScreenCast";

/// How the desktop is reached.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Backend {
    /// xdg-desktop-portal (a session someone sits at: consent dialog).
    Portal,
    /// Mutter's D-Bus API (a headless session the node started).
    Mutter,
}

/// Who views, for the consent question and the restore token.
#[derive(Debug, Clone, Default)]
pub struct Viewer {
    pub name: String,
    pub is_owner: bool,
}

/// The PipeWire stream the compositor gave us.
pub struct Stream {
    /// A PipeWire remote of the portal (None: the user's default daemon).
    pub fd: Option<OwnedFd>,
    pub node: u32,
    /// The stream's size in logical pixels (0 = not announced).
    pub size: (u32, u32),
}

enum Cmd {
    Key(i32, bool),
    Button(i32, bool),
    Motion(f64, f64),
    Axis(u32, i32),
}

/// A running remote-desktop session (input goes here; dropping it ends
/// the session in the compositor).
pub struct Desktop {
    cmd: Option<mpsc::UnboundedSender<Cmd>>,
    ended: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

/// What [`open`] found.
pub struct Opened {
    pub desktop: Desktop,
    pub stream: Stream,
    /// `granted`, `restored` or `headless`.
    pub consent: String,
}

/// Why [`open`] failed: the consent outcome (`denied`, `timeout`, or
/// empty when nobody was asked) and the message for the viewer.
#[derive(Debug, Clone)]
pub struct Refused {
    pub consent: String,
    pub error: String,
}

impl Refused {
    fn plain(e: impl std::fmt::Display) -> Self {
        Self {
            consent: String::new(),
            error: e.to_string(),
        }
    }
}

impl Desktop {
    /// The compositor or the user ended the session.
    pub fn ended(&self) -> bool {
        self.ended.load(Ordering::Relaxed)
    }

    /// Inject one protocol input event; `pic` is the picture's size the
    /// client's absolute positions are in, `stream` the stream's size.
    pub fn input(&self, i: &horcrux_guest_proto::Input, pic: (u32, u32), stream: (u32, u32)) {
        let Some(tx) = &self.cmd else { return };
        for c in commands(i, pic, stream) {
            let _ = tx.send(c);
        }
    }
}

impl Drop for Desktop {
    fn drop(&mut self) {
        // closing the channel ends the session task (Session.Close / Stop)
        self.cmd = None;
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// evdev code of a protocol button (0 left, 1 middle, 2 right, 3 back,
/// 4 forward).
pub fn evdev_button(b: u8) -> Option<i32> {
    match b {
        0 => Some(0x110),
        1 => Some(0x112),
        2 => Some(0x111),
        3 => Some(0x113),
        4 => Some(0x114),
        _ => None,
    }
}

/// Position in the picture -> position in the stream's logical pixels.
pub fn scale(x: u32, y: u32, pic: (u32, u32), stream: (u32, u32)) -> (f64, f64) {
    let m = |v: u32, from: u32, to: u32| -> f64 {
        if from == 0 || to == 0 || from == to {
            v as f64
        } else {
            v as f64 * to as f64 / from as f64
        }
    };
    let (sx, sy) = (m(x, pic.0, stream.0), m(y, pic.1, stream.1));
    let clamp = |v: f64, max: u32| {
        if max == 0 {
            v
        } else {
            v.clamp(0.0, (max - 1) as f64)
        }
    };
    (clamp(sx, stream.0), clamp(sy, stream.1))
}

fn commands(i: &horcrux_guest_proto::Input, pic: (u32, u32), stream: (u32, u32)) -> Vec<Cmd> {
    use horcrux_guest_proto::Input;
    match *i {
        Input::Key { qnum, down } => horcrux_guest_proto::qnum_to_evdev(qnum)
            .map(|k| vec![Cmd::Key(k as i32, down)])
            .unwrap_or_default(),
        Input::Button { button, down } => evdev_button(button)
            .map(|b| vec![Cmd::Button(b, down)])
            .unwrap_or_default(),
        Input::Abs { x, y, .. } => {
            let (x, y) = scale(x, y, pic, stream);
            vec![Cmd::Motion(x, y)]
        }
        Input::Wheel { dx, dy } => {
            let mut v = Vec::new();
            if dy != 0 {
                v.push(Cmd::Axis(0, dy.signum()));
            }
            if dx != 0 {
                v.push(Cmd::Axis(1, dx.signum()));
            }
            v
        }
        // no relative pointer or gamepad on a host desktop
        Input::Rel { .. } | Input::Gamepad(_) => vec![],
    }
}

/// File name of a viewer's restore token (only letters, digits, `.-_`).
pub fn token_name(viewer: &str) -> String {
    let s: String = viewer
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect();
    format!("{}.token", if s.is_empty() { "_" } else { &s })
}

/// Where the portal's restore tokens live (per user, 0700).
pub fn token_dir(cfg: &Config) -> std::path::PathBuf {
    if cfg.consent_dir.starts_with('/') {
        return cfg.consent_dir.clone().into();
    }
    let base = std::env::var("XDG_STATE_HOME")
        .ok()
        .filter(|v| v.starts_with('/'))
        .unwrap_or_else(|| {
            format!(
                "{}/.local/state",
                std::env::var("HOME").unwrap_or_else(|_| "/tmp".into())
            )
        });
    std::path::Path::new(&base).join(&cfg.consent_dir)
}

fn read_token(cfg: &Config, viewer: &str) -> Option<String> {
    let t = std::fs::read_to_string(token_dir(cfg).join(token_name(viewer))).ok()?;
    let t = t.trim().to_string();
    (!t.is_empty() && t.len() < 512).then_some(t)
}

fn write_token(cfg: &Config, viewer: &str, token: &str) {
    use std::io::Write;
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
    let dir = token_dir(cfg);
    let _ = std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&dir);
    let p = dir.join(token_name(viewer));
    match std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&p)
    {
        Ok(mut f) => {
            let _ = f.write_all(token.as_bytes());
        }
        Err(e) => eprintln!("consent: {}: {e}", p.display()),
    }
}

/// Forget every remembered consent (`--forget-consent`).
pub fn forget(cfg: &Config) -> usize {
    let dir = token_dir(cfg);
    let mut n = 0;
    if let Ok(rd) = std::fs::read_dir(&dir) {
        for e in rd.flatten() {
            if e.file_name().to_string_lossy().ends_with(".token")
                && std::fs::remove_file(e.path()).is_ok()
            {
                n += 1;
            }
        }
    }
    n
}

/// Open the desktop: the portal (with the user's consent) or Mutter (a
/// headless session); `want` is the size a virtual monitor gets.
pub fn open(
    cfg: &Config,
    backend: Backend,
    viewer: &Viewer,
    want: (u32, u32),
) -> Result<Opened, Refused> {
    let (res_tx, res_rx) = smpsc::channel::<Result<(Stream, String), Refused>>();
    let (cmd_tx, cmd_rx) = mpsc::unbounded_channel::<Cmd>();
    let ended = Arc::new(AtomicBool::new(false));
    let (cfg2, viewer2, ended2) = (cfg.clone(), viewer.clone(), ended.clone());
    let thread = std::thread::Builder::new()
        .name("hx-desktop".into())
        .spawn(move || {
            let rt = match tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                Ok(rt) => rt,
                Err(e) => {
                    let _ = res_tx.send(Err(Refused::plain(e)));
                    return;
                }
            };
            rt.block_on(async move {
                let r = match backend {
                    Backend::Portal => portal(&cfg2, &viewer2, res_tx, cmd_rx).await,
                    Backend::Mutter => mutter(want, res_tx, cmd_rx).await,
                };
                if let Err(e) = r {
                    eprintln!("desktop session: {e}");
                }
                ended2.store(true, Ordering::Relaxed);
            });
        })
        .map_err(Refused::plain)?;
    // the portal's dialog waits for the user: bounded by the consent timeout
    let wait = Duration::from_secs(cfg.consent_timeout_secs.max(5) + 15);
    let r = match res_rx.recv_timeout(wait) {
        Ok(r) => r,
        Err(_) => Err(Refused {
            consent: "timeout".into(),
            error: "the desktop did not answer in time (nobody answered the consent question?)"
                .into(),
        }),
    };
    match r {
        Ok((stream, consent)) => Ok(Opened {
            desktop: Desktop {
                cmd: Some(cmd_tx),
                ended,
                thread: Some(thread),
            },
            stream,
            consent,
        }),
        Err(e) => {
            drop(cmd_tx);
            Err(e)
        }
    }
}

type Dict<'a> = HashMap<&'a str, Value<'a>>;

async fn proxy<'a>(
    conn: &zbus::Connection,
    dest: &'a str,
    path: &'a str,
    iface: &'a str,
) -> zbus::Result<zbus::Proxy<'a>> {
    zbus::Proxy::new(conn, dest, path.to_string(), iface).await
}

/// A portal request: subscribe to its Response before the call, then wait
/// for (code, results). Code 0 = success, 1 = the user cancelled, 2 = other.
async fn request<'a, B>(
    conn: &zbus::Connection,
    p: &zbus::Proxy<'a>,
    method: &str,
    token: &str,
    body: &B,
    wait: Duration,
) -> Result<(u32, HashMap<String, OwnedValue>), String>
where
    B: serde::Serialize + zbus::zvariant::DynamicType,
{
    let sender = conn
        .unique_name()
        .map(|n| n.trim_start_matches(':').replace('.', "_"))
        .ok_or("no unique name on the session bus")?;
    let path = format!("/org/freedesktop/portal/desktop/request/{sender}/{token}");
    let req = zbus::Proxy::new(conn, PORTAL, path.clone(), "org.freedesktop.portal.Request")
        .await
        .map_err(|e| e.to_string())?;
    let mut responses = req
        .receive_signal("Response")
        .await
        .map_err(|e| e.to_string())?;
    let _: OwnedObjectPath = p
        .call(method, body)
        .await
        .map_err(|e| format!("{method}: {e}"))?;
    let m = tokio::time::timeout(wait, responses.next())
        .await
        .map_err(|_| format!("{method}: no answer"))?
        .ok_or_else(|| format!("{method}: the portal went away"))?;
    m.body()
        .deserialize::<(u32, HashMap<String, OwnedValue>)>()
        .map_err(|e| format!("{method}: {e}"))
}

fn token(n: &str) -> String {
    format!("hxc_{}_{n}", std::process::id())
}

/// Tell the portal who we are (xdg-desktop-portal 1.19+: unsandboxed apps
/// register an application id, so the dialog and the permission store
/// name "Horcrux Console"). Older portals lack it: ignored.
async fn register_app(conn: &zbus::Connection, app_id: &str) {
    if app_id.is_empty() {
        return;
    }
    if let Ok(p) = proxy(
        conn,
        PORTAL,
        PORTAL_PATH,
        "org.freedesktop.host.portal.Registry",
    )
    .await
    {
        let opts: Dict = HashMap::new();
        let r: zbus::Result<()> = p.call("Register", &(app_id, opts)).await;
        if let Err(e) = r {
            eprintln!("portal: no host app registration ({e})");
        }
    }
}

async fn portal(
    cfg: &Config,
    viewer: &Viewer,
    res: smpsc::Sender<Result<(Stream, String), Refused>>,
    mut cmds: mpsc::UnboundedReceiver<Cmd>,
) -> Result<(), String> {
    let fail = |e: String| Refused::plain(e);
    let conn = match zbus::Connection::session().await {
        Ok(c) => c,
        Err(e) => {
            let _ = res.send(Err(fail(format!("session bus: {e}"))));
            return Err(e.to_string());
        }
    };
    register_app(&conn, &cfg.portal_app_id).await;
    let step = Duration::from_secs(30);
    let ask = Duration::from_secs(cfg.consent_timeout_secs.max(5));
    let setup = async {
        let rd = proxy(&conn, PORTAL, PORTAL_PATH, RD)
            .await
            .map_err(|e| e.to_string())?;
        let sc = proxy(&conn, PORTAL, PORTAL_PATH, SC)
            .await
            .map_err(|e| e.to_string())?;
        let t = token("create");
        let mut o: Dict = HashMap::new();
        o.insert("handle_token", Value::from(t.as_str()));
        let st = token("session");
        o.insert("session_handle_token", Value::from(st.as_str()));
        let (code, r) = request(&conn, &rd, "CreateSession", &t, &(o,), step).await?;
        if code != 0 {
            return Err(format!(
                "the remote desktop portal refused a session ({code})"
            ));
        }
        let session: String = r
            .get("session_handle")
            .and_then(|v| String::try_from(v.clone()).ok())
            .ok_or("no session handle")?;
        let session_path =
            ObjectPath::try_from(session.clone()).map_err(|e| format!("session: {e}"))?;
        // keyboard + pointer; remembered consent per viewer
        let remember = cfg.consent == "remember";
        let restore = if remember {
            read_token(cfg, &viewer.name)
        } else {
            None
        };
        let t = token("devices");
        let mut o: Dict = HashMap::new();
        o.insert("handle_token", Value::from(t.as_str()));
        o.insert("types", Value::from(3u32));
        o.insert(
            "persist_mode",
            Value::from(if remember { 2u32 } else { 0u32 }),
        );
        if let Some(tok) = restore.as_deref() {
            o.insert("restore_token", Value::from(tok));
        }
        let (code, _) = request(&conn, &rd, "SelectDevices", &t, &(&session_path, o), step).await?;
        if code != 0 {
            return Err(format!(
                "the remote desktop portal refused the devices ({code})"
            ));
        }
        let t = token("sources");
        let mut o: Dict = HashMap::new();
        o.insert("handle_token", Value::from(t.as_str()));
        o.insert("types", Value::from(1u32)); // monitor
        o.insert("multiple", Value::from(false));
        o.insert("cursor_mode", Value::from(2u32)); // embedded
        let (code, _) = request(&conn, &sc, "SelectSources", &t, &(&session_path, o), step).await?;
        if code != 0 {
            return Err(format!(
                "the screen cast portal refused the sources ({code})"
            ));
        }
        // the dialog (unless the restore token still holds)
        let t = token("start");
        let mut o: Dict = HashMap::new();
        o.insert("handle_token", Value::from(t.as_str()));
        let asked_at = std::time::Instant::now();
        let (code, r) = request(&conn, &rd, "Start", &t, &(&session_path, "", o), ask).await?;
        let took = asked_at.elapsed();
        Ok::<_, String>((rd, sc, session, session_path.into(), restore, code, r, took))
    };
    #[allow(clippy::type_complexity)]
    let started: Result<
        (
            zbus::Proxy,
            zbus::Proxy,
            String,
            OwnedObjectPath,
            Option<String>,
            u32,
            HashMap<String, OwnedValue>,
            Duration,
        ),
        String,
    > = setup.await;
    let (rd, sc, session, session_path, restore, code, r, took) = match started {
        Ok(v) => v,
        Err(e) => {
            let consent = if e.starts_with("Start: no answer") {
                "timeout"
            } else {
                ""
            };
            let _ = res.send(Err(Refused {
                consent: consent.into(),
                error: if consent.is_empty() {
                    e.clone()
                } else {
                    "nobody answered the consent question on the desktop in time".into()
                },
            }));
            return Err(e);
        }
    };
    if code != 0 {
        let msg = if code == 1 {
            "the desktop's user did not allow the remote session"
        } else {
            "the desktop refused the remote session"
        };
        let _ = res.send(Err(Refused {
            consent: "denied".into(),
            error: msg.into(),
        }));
        close(&conn, &session).await;
        return Ok(());
    }
    let streams: Vec<(u32, HashMap<String, OwnedValue>)> = r
        .get("streams")
        .and_then(|v| <Vec<(u32, HashMap<String, OwnedValue>)>>::try_from(v.clone()).ok())
        .unwrap_or_default();
    let Some((node, props)) = streams.into_iter().next() else {
        let _ = res.send(Err(fail("the portal gave no screen stream".into())));
        close(&conn, &session).await;
        return Ok(());
    };
    let size = props
        .get("size")
        .and_then(|v| <(i32, i32)>::try_from(v.clone()).ok())
        .map(|(w, h)| (w.max(0) as u32, h.max(0) as u32))
        .unwrap_or((0, 0));
    let new_token = r
        .get("restore_token")
        .and_then(|v| String::try_from(v.clone()).ok());
    // Portals do not say whether they showed the dialog: with a restore
    // token handed in, an answer faster than a person can read and click
    // means the earlier consent held.
    let consent = if restore.is_some() && took < Duration::from_millis(cfg.consent_restored_ms) {
        "restored"
    } else {
        "granted"
    };
    if let Some(t) = new_token.filter(|_| cfg.consent == "remember") {
        write_token(cfg, &viewer.name, &t);
    }
    let fd = {
        let o: Dict = HashMap::new();
        let r: zbus::Result<zbus::zvariant::OwnedFd> =
            sc.call("OpenPipeWireRemote", &(&session_path, o)).await;
        match r {
            Ok(fd) => OwnedFd::from(fd),
            Err(e) => {
                let _ = res.send(Err(fail(format!("OpenPipeWireRemote: {e}"))));
                close(&conn, &session).await;
                return Ok(());
            }
        }
    };
    let _ = res.send(Ok((
        Stream {
            fd: Some(fd),
            node,
            size,
        },
        consent.to_string(),
    )));
    if cfg.notify_viewers {
        notify_on(
            &conn,
            "Horcrux Console",
            &format!(
                "{} is viewing and can control this desktop.",
                if viewer.name.is_empty() {
                    "Someone"
                } else {
                    &viewer.name
                }
            ),
        )
        .await;
    }
    // the session's Closed signal: the user stopped sharing
    let sess = zbus::Proxy::new(
        &conn,
        PORTAL,
        session.clone(),
        "org.freedesktop.portal.Session",
    )
    .await
    .map_err(|e| e.to_string())?;
    let mut closed = sess
        .receive_signal("Closed")
        .await
        .map_err(|e| e.to_string())?;
    let empty = || -> Dict { HashMap::new() };
    loop {
        tokio::select! {
            c = cmds.recv() => {
                let Some(c) = c else { break };
                let r: zbus::Result<()> = match c {
                    Cmd::Key(k, d) => rd.call("NotifyKeyboardKeycode", &(&session_path, empty(), k, d as u32)).await,
                    Cmd::Button(b, d) => rd.call("NotifyPointerButton", &(&session_path, empty(), b, d as u32)).await,
                    Cmd::Motion(x, y) => rd.call("NotifyPointerMotionAbsolute", &(&session_path, empty(), node, x, y)).await,
                    Cmd::Axis(a, s) => rd.call("NotifyPointerAxisDiscrete", &(&session_path, empty(), a, s)).await,
                };
                if let Err(e) = r {
                    eprintln!("desktop input: {e}");
                }
            }
            _ = closed.next() => {
                eprintln!("desktop: the user ended the remote session");
                return Ok(());
            }
        }
    }
    close(&conn, &session).await;
    Ok(())
}

async fn close(conn: &zbus::Connection, session: &str) {
    if let Ok(p) = zbus::Proxy::new(
        conn,
        PORTAL,
        session.to_string(),
        "org.freedesktop.portal.Session",
    )
    .await
    {
        let _: zbus::Result<()> = p.call("Close", &()).await;
    }
}

/// A desktop notification (org.freedesktop.Notifications) on `conn`.
async fn notify_on(conn: &zbus::Connection, summary: &str, body: &str) {
    let Ok(p) = proxy(
        conn,
        "org.freedesktop.Notifications",
        "/org/freedesktop/Notifications",
        "org.freedesktop.Notifications",
    )
    .await
    else {
        return;
    };
    let hints: Dict = HashMap::new();
    let actions: Vec<&str> = vec![];
    let r: zbus::Result<u32> = p
        .call(
            "Notify",
            &(
                "Horcrux Console",
                0u32,
                "video-display",
                summary,
                body,
                actions,
                hints,
                -1i32,
            ),
        )
        .await;
    if let Err(e) = r {
        eprintln!("notification: {e}");
    }
}

/// Show a desktop notification (X11 sessions; blocking, short).
pub fn notify(summary: &str, body: &str) {
    let Ok(rt) = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    else {
        return;
    };
    rt.block_on(async {
        if let Ok(conn) = zbus::Connection::session().await {
            let _ =
                tokio::time::timeout(Duration::from_secs(5), notify_on(&conn, summary, body)).await;
        }
    });
}

async fn mutter(
    want: (u32, u32),
    res: smpsc::Sender<Result<(Stream, String), Refused>>,
    mut cmds: mpsc::UnboundedReceiver<Cmd>,
) -> Result<(), String> {
    let conn = match zbus::Connection::session().await {
        Ok(c) => c,
        Err(e) => {
            let _ = res.send(Err(Refused::plain(format!("session bus: {e}"))));
            return Err(e.to_string());
        }
    };
    let setup = async {
        let rd = proxy(
            &conn,
            MUTTER_RD,
            "/org/gnome/Mutter/RemoteDesktop",
            MUTTER_RD,
        )
        .await
        .map_err(|e| e.to_string())?;
        let rd_path: OwnedObjectPath = rd
            .call("CreateSession", &())
            .await
            .map_err(|e| format!("Mutter RemoteDesktop.CreateSession: {e}"))?;
        let rds = zbus::Proxy::new(
            &conn,
            MUTTER_RD,
            rd_path.clone(),
            "org.gnome.Mutter.RemoteDesktop.Session",
        )
        .await
        .map_err(|e| e.to_string())?;
        let sid: String = rds
            .get_property("SessionId")
            .await
            .map_err(|e| format!("SessionId: {e}"))?;
        let sc = proxy(&conn, MUTTER_SC, "/org/gnome/Mutter/ScreenCast", MUTTER_SC)
            .await
            .map_err(|e| e.to_string())?;
        let mut o: Dict = HashMap::new();
        o.insert("remote-desktop-session-id", Value::from(sid.as_str()));
        let sc_path: OwnedObjectPath = sc
            .call("CreateSession", &(o,))
            .await
            .map_err(|e| format!("Mutter ScreenCast.CreateSession: {e}"))?;
        let scs = zbus::Proxy::new(
            &conn,
            MUTTER_SC,
            sc_path.clone(),
            "org.gnome.Mutter.ScreenCast.Session",
        )
        .await
        .map_err(|e| e.to_string())?;
        // a virtual monitor: its size follows the stream format we ask for
        let mut o: Dict = HashMap::new();
        o.insert("cursor-mode", Value::from(1u32)); // embedded
        o.insert("is-platform", Value::from(true));
        let stream_path: OwnedObjectPath = scs
            .call("RecordVirtual", &(o,))
            .await
            .map_err(|e| format!("Mutter ScreenCast.RecordVirtual: {e}"))?;
        let st = zbus::Proxy::new(
            &conn,
            MUTTER_SC,
            stream_path.clone(),
            "org.gnome.Mutter.ScreenCast.Stream",
        )
        .await
        .map_err(|e| e.to_string())?;
        let mut added = st
            .receive_signal("PipeWireStreamAdded")
            .await
            .map_err(|e| e.to_string())?;
        let _: () = rds
            .call("Start", &())
            .await
            .map_err(|e| format!("Mutter RemoteDesktop.Start: {e}"))?;
        let m = tokio::time::timeout(Duration::from_secs(20), added.next())
            .await
            .map_err(|_| "Mutter gave no PipeWire stream".to_string())?
            .ok_or("Mutter went away")?;
        let node: u32 = m.body().deserialize().map_err(|e| e.to_string())?;
        Ok::<_, String>((rds, stream_path, node))
    };
    let (rds, stream_path, node) = match setup.await {
        Ok(v) => v,
        Err(e) => {
            let _ = res.send(Err(Refused::plain(e.clone())));
            return Err(e);
        }
    };
    let _ = res.send(Ok((
        Stream {
            fd: None,
            node,
            size: want,
        },
        "headless".into(),
    )));
    let mut closed = rds
        .receive_signal("Closed")
        .await
        .map_err(|e| e.to_string())?;
    let stream = stream_path.as_str().to_string();
    loop {
        tokio::select! {
            c = cmds.recv() => {
                let Some(c) = c else { break };
                let r: zbus::Result<()> = match c {
                    Cmd::Key(k, d) => rds.call("NotifyKeyboardKeycode", &(k as u32, d)).await,
                    Cmd::Button(b, d) => rds.call("NotifyPointerButton", &(b, d)).await,
                    Cmd::Motion(x, y) => rds.call("NotifyPointerMotionAbsolute", &(stream.as_str(), x, y)).await,
                    Cmd::Axis(a, s) => rds.call("NotifyPointerAxisDiscrete", &(a, s)).await,
                };
                if let Err(e) = r {
                    eprintln!("desktop input: {e}");
                }
            }
            _ = closed.next() => return Ok(()),
        }
    }
    let _: zbus::Result<()> = rds.call("Stop", &()).await;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use horcrux_guest_proto::Input;

    #[test]
    fn buttons_are_evdev_codes() {
        assert_eq!(evdev_button(0), Some(0x110)); // BTN_LEFT
        assert_eq!(evdev_button(2), Some(0x111)); // BTN_RIGHT
        assert_eq!(evdev_button(1), Some(0x112)); // BTN_MIDDLE
        assert_eq!(evdev_button(9), None);
    }

    #[test]
    fn positions_follow_the_stream() {
        assert_eq!(scale(10, 20, (1280, 800), (1280, 800)), (10.0, 20.0));
        assert_eq!(scale(640, 400, (1280, 800), (2560, 1600)), (1280.0, 800.0));
        // never outside the stream
        assert_eq!(scale(5000, 5000, (1280, 800), (1280, 800)), (1279.0, 799.0));
    }

    #[test]
    fn input_maps_to_commands() {
        let k = commands(
            &Input::Key {
                qnum: 0x1e,
                down: true,
            },
            (0, 0),
            (0, 0),
        );
        assert!(matches!(k.as_slice(), [Cmd::Key(30, true)]));
        let w = commands(&Input::Wheel { dx: 0, dy: 3 }, (0, 0), (0, 0));
        assert!(matches!(w.as_slice(), [Cmd::Axis(0, 1)]));
        assert!(commands(&Input::Rel { dx: 1, dy: 1 }, (0, 0), (0, 0)).is_empty());
    }

    #[test]
    fn token_files_are_per_viewer_and_safe() {
        assert_eq!(token_name("alice@pam"), "alice_pam.token");
        assert_eq!(token_name("../../etc"), ".._.._etc.token");
        assert_ne!(token_name("alice@pam"), token_name("bob@pam"));
        let dir = std::env::temp_dir().join(format!("hxgt-consent-{}", std::process::id()));
        let cfg = Config {
            consent_dir: dir.display().to_string(),
            ..Config::default()
        };
        assert_eq!(read_token(&cfg, "alice@pam"), None);
        write_token(&cfg, "alice@pam", "tok-1");
        assert_eq!(read_token(&cfg, "alice@pam").as_deref(), Some("tok-1"));
        assert_eq!(read_token(&cfg, "bob@pam"), None);
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(dir.join("alice_pam.token"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
        assert_eq!(forget(&cfg), 1);
        assert_eq!(read_token(&cfg, "alice@pam"), None);
        std::fs::remove_dir_all(dir).ok();
    }
}
