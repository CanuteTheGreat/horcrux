//! Linux guest tools: FFmpeg capture (kmsgrab on the console/any KMS
//! desktop, x11grab in an X session) and encode (VA-API, NVENC, libx264),
//! uinput keyboard/mouse/gamepad, clipboard and display layout through the
//! active graphical session (wl-clipboard / xclip, xrandr), PulseAudio /
//! PipeWire audio to Opus.
mod consent;
pub mod desktop;
mod print;
mod pwcap;
mod rawenc;
mod session;
pub mod shm;
mod uinput;
mod video;
mod xtest;

use crate::agent::{Out, Platform};
use crate::config::Config;
use horcrux_guest_proto::{
    self as proto, Caps, Clipboard, Hello, HostHello, Input, Layout, Monitor, Msg, StartAudio,
    StartVideo, VideoStatus,
};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

/// How a host desktop (C6) is captured.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostKind {
    /// Wayland through the portals (consent dialog).
    Portal,
    /// A headless GNOME session the node started (Mutter's API).
    Mutter,
    /// X11: x11grab + XTEST after the agent's own consent question.
    X11,
}

/// A host desktop being viewed (exists only after consent).
enum HostRun {
    Wayland {
        desktop: desktop::Desktop,
        // field order = drop order: the stream before the session
        capture: pwcap::Capture,
        enc: rawenc::Encoder,
        stream: (u32, u32),
    },
    X11 {
        video: video::Running,
    },
}

impl HostRun {
    fn ended(&self) -> bool {
        match self {
            HostRun::Wayland {
                desktop, capture, ..
            } => desktop.ended() || capture.ended(),
            HostRun::X11 { .. } => false,
        }
    }
    fn stop(self) {
        match self {
            HostRun::Wayland {
                desktop,
                capture,
                enc,
                ..
            } => {
                drop(enc);
                drop(capture);
                drop(desktop);
            }
            HostRun::X11 { video } => video.stop(),
        }
    }
}

/// The host desktop state shared with the start and watch threads.
#[derive(Default)]
struct Host {
    run: Mutex<Option<HostRun>>,
    /// Bumped by every start/stop: a start that finishes for an older
    /// generation is thrown away.
    gen: AtomicU64,
    /// The user allowed this viewer (clipboard, files and input flow only
    /// while set).
    consented: AtomicBool,
}

/// Does the agent run in a container (system container, OCI container)?
/// `systemd-detect-virt -c`, else the markers container managers leave:
/// `/run/.containerenv`, `/.dockerenv`, `container=` in init's environment.
pub fn in_container() -> bool {
    if let Ok(o) = Command::new("systemd-detect-virt")
        .arg("-c")
        .stderr(Stdio::null())
        .output()
    {
        let v = String::from_utf8_lossy(&o.stdout).trim().to_string();
        if o.status.success() && !v.is_empty() && v != "none" {
            return true;
        }
    }
    std::path::Path::new("/run/.containerenv").exists()
        || std::path::Path::new("/.dockerenv").exists()
        || std::fs::read("/proc/1/environ")
            .map(|e| environ_says_container(&e))
            .unwrap_or(false)
}

/// `container=<something>` in a NUL-separated environment block.
pub fn environ_says_container(env: &[u8]) -> bool {
    env.split(|b| *b == 0)
        .any(|kv| kv.starts_with(b"container=") && kv.len() > b"container=".len())
}

pub struct Linux {
    cfg: Config,
    video: Option<video::Running>,
    input: Option<uinput::Devices>,
    input_failed: bool,
    /// XTEST input (system containers, no /dev/uinput): opened lazily,
    /// re-opened when the display goes away or changes.
    xtest: Option<xtest::Xtest>,
    xtest_error: Option<String>,
    /// Input goes through XTEST (decided when the platform is created).
    use_xtest: bool,
    /// Last XTEST connection attempt (failures are retried once a second).
    xtest_tried: Option<std::time::Instant>,
    clip_last: Arc<Mutex<String>>,
    clip_stop: Arc<AtomicBool>,
    audio: Option<Child>,
    /// Host desktop (C6): who views, the running capture, the last
    /// StartVideo and its channel (a new virtual monitor size restarts it).
    viewer: desktop::Viewer,
    host: Arc<Host>,
    host_last: Option<(StartVideo, Out)>,
    /// Size of the headless session's virtual monitor.
    host_size: (u32, u32),
}

impl Linux {
    fn xtest_mode(&self) -> bool {
        self.use_xtest
    }

    /// Connect XTEST to the session's display (again when it changed).
    fn ensure_xtest(&mut self) {
        self.xtest_tried = Some(std::time::Instant::now());
        let Some(s) = session::find() else {
            self.xtest = None;
            self.xtest_error = Some("no X display found".into());
            return;
        };
        let Some(display) = s.display.clone() else {
            self.xtest = None;
            self.xtest_error = Some("the graphical session has no X display (Wayland)".into());
            return;
        };
        if self
            .xtest
            .as_ref()
            .map(|x| x.display == display)
            .unwrap_or(false)
        {
            return;
        }
        let auth = s
            .env
            .iter()
            .find(|(k, _)| k == "XAUTHORITY")
            .map(|(_, v)| v.clone());
        match xtest::Xtest::open(&display, auth.as_deref()) {
            Ok(x) => {
                self.xtest = Some(x);
                self.xtest_error = None;
            }
            Err(e) => {
                if self.xtest_error.as_deref() != Some(e.as_str()) {
                    eprintln!("xtest: {e}");
                }
                self.xtest = None;
                self.xtest_error = Some(e);
            }
        }
    }

    /// Create the uinput keyboard/mouse/tablet once (a failure is not
    /// retried: no /dev/uinput or no permission). Never in XTEST mode.
    fn ensure_input(&mut self) {
        if self.xtest_mode() {
            self.ensure_xtest();
            return;
        }
        if self.input.is_none() && !self.input_failed {
            match uinput::Devices::create(&self.cfg.input_device_name) {
                Ok(d) => self.input = Some(d),
                Err(e) => {
                    self.input_failed = true;
                    eprintln!("uinput: {e}");
                }
            }
        }
    }

    pub fn new(cfg: Config) -> Self {
        session::configure(&cfg.x_display, &cfg.x_authority);
        Self {
            video: None,
            input: None,
            input_failed: false,
            xtest: None,
            xtest_error: None,
            use_xtest: cfg.use_xtest(std::path::Path::new("/dev/uinput").exists()),
            xtest_tried: None,
            cfg,
            clip_last: Arc::new(Mutex::new(String::new())),
            clip_stop: Arc::new(AtomicBool::new(false)),
            audio: None,
            viewer: desktop::Viewer::default(),
            host: Arc::new(Host::default()),
            host_last: None,
            host_size: (0, 0),
        }
    }

    /// How this host desktop is captured (None: not in host desktop mode).
    pub fn host_kind(&self) -> Option<HostKind> {
        if !self.cfg.host_mode() {
            return None;
        }
        let wayland = std::env::var("WAYLAND_DISPLAY").is_ok();
        let x11 = std::env::var("DISPLAY").is_ok();
        match self.cfg.host_capture.as_str() {
            "portal" => Some(HostKind::Portal),
            "mutter" => Some(HostKind::Mutter),
            "x11grab" => Some(HostKind::X11),
            _ if self.cfg.headless => Some(HostKind::Mutter),
            _ if wayland => Some(HostKind::Portal),
            _ if x11 => Some(HostKind::X11),
            _ => Some(HostKind::Portal),
        }
    }

    fn host_allowed(&self) -> bool {
        self.host_kind().is_none() || self.host.consented.load(Ordering::Relaxed)
    }

    fn stop_host(&mut self) {
        self.host.gen.fetch_add(1, Ordering::Relaxed);
        self.host.consented.store(false, Ordering::Relaxed);
        let old = self.host.run.lock().ok().and_then(|mut g| g.take());
        if let Some(r) = old {
            r.stop();
        }
    }

    /// Start viewing the host desktop: returns at once (the consent
    /// question may take a while); the outcome follows as a VideoStatus.
    fn start_host(&mut self, kind: HostKind, sv: &StartVideo, out: Out) -> VideoStatus {
        self.stop_host();
        self.host_last = Some((sv.clone(), out.clone()));
        let gen = self.host.gen.load(Ordering::Relaxed);
        let (cfg, sv, host, viewer) = (
            self.cfg.clone(),
            sv.clone(),
            self.host.clone(),
            self.viewer.clone(),
        );
        let want = if self.host_size.0 > 0 {
            self.host_size
        } else {
            (cfg.headless_width, cfg.headless_height)
        };
        let capture_name = match kind {
            HostKind::Portal => "portal",
            HostKind::Mutter => "mutter",
            HostKind::X11 => "x11grab",
        };
        std::thread::spawn(move || {
            let r = host_open(&cfg, kind, &viewer, &sv, want, out.clone());
            let current = host.gen.load(Ordering::Relaxed) == gen;
            match r {
                Ok((run, st)) if current => {
                    if let Ok(mut g) = host.run.lock() {
                        *g = Some(run);
                    }
                    host.consented.store(true, Ordering::Relaxed);
                    let _ = out.send(Msg::VideoStatus(st));
                    // the user may end it from the desktop (stop sharing)
                    while host.gen.load(Ordering::Relaxed) == gen {
                        std::thread::sleep(std::time::Duration::from_millis(500));
                        let ended = host
                            .run
                            .lock()
                            .map(|g| g.as_ref().map(|r| r.ended()).unwrap_or(false))
                            .unwrap_or(false);
                        if ended {
                            host.consented.store(false, Ordering::Relaxed);
                            let _ = out.send(Msg::VideoStatus(VideoStatus {
                                error: Some("the desktop's user ended the remote session".into()),
                                consent: "ended".into(),
                                ..Default::default()
                            }));
                            break;
                        }
                    }
                }
                Ok((run, _)) => run.stop(),
                Err(st) if current => {
                    let _ = out.send(Msg::VideoStatus(st));
                }
                Err(_) => {}
            }
        });
        VideoStatus {
            running: false,
            codec: "h264".into(),
            capture: capture_name.into(),
            consent: if kind == HostKind::Mutter {
                "headless".into()
            } else {
                "pending".into()
            },
            ..Default::default()
        }
    }
}

impl Linux {
    fn host_hello_caps(&self, kind: HostKind, enc: Vec<String>, clipboard: bool) -> Hello {
        let capture = match kind {
            HostKind::X11 => video::capture_methods(&self.cfg),
            _ if pwcap::available() => vec![if kind == HostKind::Mutter {
                "mutter".to_string()
            } else {
                "portal".to_string()
            }],
            _ => vec![],
        };
        let input = self.cfg.offer_input;
        Hello {
            v: proto::VERSION,
            os: "linux".into(),
            os_version: os_version(),
            agent_version: env!("CARGO_PKG_VERSION").into(),
            caps: Caps {
                codecs: if enc.is_empty() || capture.is_empty() {
                    vec![]
                } else {
                    vec!["h264".into()]
                },
                encoders: enc,
                capture,
                clipboard,
                // a headless session's virtual monitor follows the window
                resize: kind == HostKind::Mutter,
                multi_monitor: false,
                relative_mouse: false,
                gamepad: false,
                audio: false,
                virtual_display: kind == HostKind::Mutter,
                chroma444: true,
                hdr: false,
                shm_frames: false,
                keyboard: input,
                absolute_pointer: input,
                files: false,
                print: false,
            },
        }
    }
}

/// Open the host desktop and its encoder (blocking: asks for consent).
#[allow(clippy::result_large_err)]
fn host_open(
    cfg: &Config,
    kind: HostKind,
    viewer: &desktop::Viewer,
    sv: &StartVideo,
    want: (u32, u32),
    out: Out,
) -> Result<(HostRun, VideoStatus), VideoStatus> {
    let refuse = |consent: &str, e: String| VideoStatus {
        error: Some(e),
        consent: consent.into(),
        ..Default::default()
    };
    if kind == HostKind::X11 {
        // a headless session (Xvfb) was started for this very viewer:
        // nobody sits at it to ask
        let answer = if cfg.headless {
            None
        } else {
            Some(consent::ask(cfg, &viewer.name, viewer.is_owner))
        };
        let consent = match answer {
            None => "headless",
            Some(consent::Answer::Granted) => "granted",
            Some(consent::Answer::Denied) => {
                return Err(refuse(
                    "denied",
                    "the desktop's user did not allow the remote session".into(),
                ))
            }
            Some(consent::Answer::Timeout) => {
                return Err(refuse(
                    "timeout",
                    "nobody answered the consent question on the desktop in time".into(),
                ))
            }
            Some(consent::Answer::NoTool(e)) => return Err(refuse("denied", e)),
        };
        let (r, mut st) = video::start(cfg, sv, out).map_err(|e| refuse(consent, e))?;
        st.consent = consent.into();
        if cfg.notify_viewers && !cfg.headless {
            desktop::notify(
                "Horcrux Console",
                &format!("{} is viewing and can control this desktop.", viewer.name),
            );
        }
        return Ok((HostRun::X11 { video: r }, st));
    }
    let backend = if kind == HostKind::Mutter {
        desktop::Backend::Mutter
    } else {
        desktop::Backend::Portal
    };
    if !pwcap::available() {
        return Err(refuse("", pwcap::MISSING.into()));
    }
    let opened =
        desktop::open(cfg, backend, viewer, want).map_err(|r| refuse(&r.consent, r.error))?;
    let (ftx, frx) = std::sync::mpsc::sync_channel(1);
    let stream_size = opened.stream.size;
    let capture = pwcap::start(opened.stream.fd, opened.stream.node, want, ftx)
        .map_err(|e| refuse(&opened.consent, e))?;
    let enc = rawenc::start(cfg, sv, out, frx).map_err(|e| refuse(&opened.consent, e))?;
    let st = VideoStatus {
        running: true,
        codec: "h264".into(),
        encoder: video::pick_backend(cfg)
            .map(|b| b.name().to_string())
            .unwrap_or_default(),
        capture: if kind == HostKind::Mutter {
            "mutter".into()
        } else {
            "portal".into()
        },
        width: stream_size.0,
        height: stream_size.1,
        fps: sv.fps.max(1),
        error: None,
        consent: opened.consent.clone(),
    };
    Ok((
        HostRun::Wayland {
            desktop: opened.desktop,
            capture,
            enc,
            stream: stream_size,
        },
        st,
    ))
}

impl Drop for Linux {
    fn drop(&mut self) {
        self.clip_stop.store(true, Ordering::Relaxed);
    }
}

fn os_version() -> String {
    std::fs::read_to_string("/etc/os-release")
        .ok()
        .and_then(|s| {
            s.lines().find_map(|l| {
                l.strip_prefix("PRETTY_NAME=")
                    .map(|v| v.trim_matches('"').to_string())
            })
        })
        .unwrap_or_default()
}

impl Platform for Linux {
    fn hello(&self) -> Hello {
        let enc = video::probe_encoders(&self.cfg);
        let capture = video::capture_methods(&self.cfg);
        let sess = session::find();
        let has = |p: &str| session::which(p);
        let clipboard = sess.as_ref().map(|s| {
            if s.wayland.is_some() {
                has("wl-copy") && has("wl-paste")
            } else {
                has("xclip")
            }
        });
        let resize = sess
            .as_ref()
            .map(|s| s.display.is_some() && has("xrandr"))
            .unwrap_or(false);
        // raw relative motion and gamepads are uinput devices: not in
        // XTEST mode (system containers)
        let xtest = self.xtest_mode();
        let uinput = !xtest && std::path::Path::new("/dev/uinput").exists();
        let input_ready = if xtest {
            self.xtest.is_some()
        } else {
            self.input.is_some()
        };
        if let Some(kind) = self.host_kind() {
            return self.host_hello_caps(kind, enc, clipboard.unwrap_or(false));
        }
        Hello {
            v: proto::VERSION,
            os: "linux".into(),
            os_version: os_version(),
            agent_version: env!("CARGO_PKG_VERSION").into(),
            caps: Caps {
                codecs: if enc.is_empty() || capture.is_empty() {
                    vec![]
                } else {
                    vec!["h264".into()]
                },
                encoders: enc,
                capture,
                clipboard: clipboard.unwrap_or(false),
                resize,
                multi_monitor: resize,
                relative_mouse: uinput,
                gamepad: uinput,
                audio: has(&self.cfg.ffmpeg) || std::path::Path::new(&self.cfg.ffmpeg).exists(),
                virtual_display: false,
                chroma444: true,
                hdr: false,
                shm_frames: shm::available(&self.cfg),
                // uinput keyboard/tablet or XTEST, readied by prepare_input
                keyboard: self.cfg.offer_input && input_ready,
                absolute_pointer: self.cfg.offer_input && input_ready,
                // set by the agent loop (files.rs)
                files: false,
                print: false,
            },
        }
    }

    fn host_hello(&mut self, h: &HostHello) {
        self.viewer = desktop::Viewer {
            name: h.viewer.clone(),
            is_owner: h.viewer_is_owner,
        };
    }

    fn allowed(&self) -> bool {
        self.host_allowed()
    }

    fn start_video(&mut self, cfg: &StartVideo, out: Out) -> VideoStatus {
        if let Some(kind) = self.host_kind() {
            return self.start_host(kind, cfg, out);
        }
        self.stop_video();
        match video::start(&self.cfg, cfg, out) {
            Ok((r, st)) => {
                self.video = Some(r);
                st
            }
            Err(e) => VideoStatus {
                error: Some(e),
                ..Default::default()
            },
        }
    }

    fn stop_video(&mut self) {
        if self.host_kind().is_some() {
            self.stop_host();
            self.host_last = None;
        }
        if let Some(v) = self.video.take() {
            v.stop();
        }
    }

    fn keyframe(&mut self) {
        if let Ok(mut g) = self.host.run.lock() {
            match g.as_mut() {
                Some(HostRun::Wayland { enc, .. }) => enc.keyframe(),
                Some(HostRun::X11 { video }) => video.keyframe(),
                None => {}
            }
        }
        if let Some(v) = self.video.as_mut() {
            v.keyframe();
        }
    }

    fn set_clipboard(&mut self, c: &Clipboard) {
        if !self.host_allowed() {
            return;
        }
        if let Ok(mut l) = self.clip_last.lock() {
            *l = c.text.clone();
        }
        if let Some(s) = session::find() {
            if let Err(e) = s.set_clipboard(&c.text) {
                eprintln!("clipboard: {e}");
            }
        }
    }

    fn watch_clipboard(&mut self, out: Out, max_bytes: usize) {
        let last = self.clip_last.clone();
        let stop = self.clip_stop.clone();
        // a host desktop's clipboard flows only while its user allows it
        let gate = self.host_kind().map(|_| self.host.clone());
        let every = std::time::Duration::from_millis(self.cfg.clipboard_poll_ms);
        std::thread::spawn(move || {
            while !stop.load(Ordering::Relaxed) {
                std::thread::sleep(every);
                if let Some(h) = &gate {
                    if !h.consented.load(Ordering::Relaxed) {
                        continue;
                    }
                }
                let Some(s) = session::find() else { continue };
                let Ok(text) = s.get_clipboard() else {
                    continue;
                };
                if text.is_empty() || text.len() > max_bytes {
                    continue;
                }
                let changed = match last.lock() {
                    Ok(mut l) if *l != text => {
                        *l = text.clone();
                        true
                    }
                    _ => false,
                };
                if changed {
                    let m = Msg::Clipboard(Clipboard {
                        mime: "text/plain".into(),
                        text,
                    });
                    if out.send(m).is_err() {
                        break;
                    }
                }
            }
        });
    }

    fn set_layout(&mut self, l: &Layout) -> Option<Layout> {
        if self.host_kind() == Some(HostKind::Mutter) {
            // the headless session's virtual monitor follows the viewer's
            // window: a new stream of that size
            let m = l.monitors.first()?;
            let (w, h) = (
                m.width.clamp(320, self.cfg.headless_max_width) & !1,
                m.height.clamp(200, self.cfg.headless_max_height) & !1,
            );
            if (w, h) != self.host_size {
                self.host_size = (w, h);
                if let Some((sv, out)) = self.host_last.clone() {
                    let st = self.start_host(HostKind::Mutter, &sv, out.clone());
                    let _ = out.send(Msg::VideoStatus(st));
                }
            }
            return Some(Layout {
                monitors: vec![Monitor {
                    width: w,
                    height: h,
                    refresh_hz: m.refresh_hz,
                    primary: true,
                    virtual_display: true,
                    ..Default::default()
                }],
            });
        }
        if self.host_kind().is_some() {
            // a desktop someone sits at keeps its own monitors
            return None;
        }
        let s = session::find()?;
        if let Err(e) = s.apply_layout(l) {
            eprintln!("layout: {e}");
        }
        s.layout().ok()
    }

    fn prepare_input(&mut self) {
        // a Wayland host desktop takes input through its remote-desktop
        // session (XTEST would only reach Xwayland's windows)
        if matches!(self.host_kind(), Some(HostKind::Portal | HostKind::Mutter)) {
            return;
        }
        if self.cfg.offer_input {
            self.ensure_input();
        }
    }

    fn input(&mut self, i: &Input) {
        if self.host_kind().is_some() {
            let Ok(g) = self.host.run.lock() else { return };
            match g.as_ref() {
                Some(HostRun::Wayland {
                    desktop,
                    enc,
                    stream,
                    ..
                }) => {
                    let pic = enc.size();
                    let stream = if stream.0 > 0 { *stream } else { pic };
                    desktop.input(i, pic, stream);
                    return;
                }
                // X11: XTEST below, only after consent
                Some(HostRun::X11 { .. }) => {}
                None => return,
            }
        }
        if self.xtest_mode() {
            // (the display is looked up per session in prepare_input, not
            // per event; a lost connection is retried once a second)
            let due = self
                .xtest_tried
                .map(|t| t.elapsed() >= std::time::Duration::from_secs(1))
                .unwrap_or(true);
            if self.xtest.is_none() && due {
                self.ensure_xtest();
            }
            let size = video::current_size(&self.video);
            if let Some(x) = self.xtest.as_mut() {
                if let Err(e) = x.inject(i, size) {
                    // the display went away (X restarted): reconnect next time
                    eprintln!("xtest: {e}");
                    self.xtest = None;
                }
            }
            return;
        }
        self.ensure_input();
        if let Some(d) = self.input.as_mut() {
            // Absolute positions are in the guest display's pixels: the
            // captured size while the tools capture, else the display mode
            // (the node encodes QEMU's display, same size).
            let size = match video::current_size(&self.video) {
                (0, 0) => video::display_size(),
                s => s,
            };
            if let Err(e) = d.inject(i, size) {
                eprintln!("uinput: {e}");
            }
        }
    }

    fn start_audio(&mut self, a: &StartAudio, out: Out) -> Result<(), String> {
        if self.host_kind().is_some() {
            return Err("no audio from a host desktop yet".into());
        }
        self.stop_audio();
        let mut child = Command::new(&self.cfg.ffmpeg)
            .args(audio_args(&self.cfg, a))
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("{}: {e}", self.cfg.ffmpeg))?;
        let mut stdout = child.stdout.take().ok_or("no stdout")?;
        std::thread::spawn(move || {
            use std::io::Read;
            let mut ogg = proto::OggReader::default();
            let mut buf = vec![0u8; 16384];
            while let Ok(n) = stdout.read(&mut buf) {
                if n == 0 {
                    break;
                }
                for pkt in ogg.push(&buf[..n]) {
                    let m = Msg::Audio(proto::AudioPacket {
                        capture_us: crate::agent::now_us(),
                        data: pkt,
                    });
                    if out.send(m).is_err() {
                        return;
                    }
                }
            }
        });
        self.audio = Some(child);
        Ok(())
    }

    fn stop_audio(&mut self) {
        if let Some(mut c) = self.audio.take() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }

    fn files_root(&self) -> Option<crate::files::Root> {
        if self.host_kind().is_some() {
            // the user's own home (the agent runs as that user)
            return files_root(&self.cfg, Some(unsafe { libc::getuid() }));
        }
        files_root(&self.cfg, session::find().map(|s| s.uid))
    }

    fn print_spool(&self) -> Option<std::path::PathBuf> {
        if self.host_kind().is_some() {
            return None;
        }
        print::ensure(&self.cfg)
    }
}

/// `(uid, gid, home)` of every account in /etc/passwd.
fn passwd() -> Vec<(u32, u32, String)> {
    std::fs::read_to_string("/etc/passwd")
        .unwrap_or_default()
        .lines()
        .filter_map(|l| {
            let f: Vec<&str> = l.split(':').collect();
            Some((
                f.get(2)?.parse().ok()?,
                f.get(3)?.parse().ok()?,
                f.get(5)?.to_string(),
            ))
        })
        .collect()
}

/// The file root: `files_root` when set, else the home of the graphical
/// session's user, else the first regular user (uid 1000-59999) with a
/// home, else root's home. Uploads belong to that home's owner.
pub fn files_root(cfg: &Config, session_uid: Option<u32>) -> Option<crate::files::Root> {
    use std::os::unix::fs::MetadataExt;
    let pick = |dir: &str| -> Option<crate::files::Root> {
        let m = std::fs::metadata(dir).ok().filter(|m| m.is_dir())?;
        Some(crate::files::Root {
            dir: dir.into(),
            owner: Some((m.uid(), m.gid())),
        })
    };
    if cfg.files_root != "auto" {
        return pick(&cfg.files_root);
    }
    let users = passwd();
    session_uid
        .and_then(|u| users.iter().find(|(id, _, _)| *id == u))
        .and_then(|(_, _, h)| pick(h))
        .or_else(|| {
            users
                .iter()
                .filter(|(u, _, h)| (1000..60000).contains(u) && h.starts_with("/home/"))
                .find_map(|(_, _, h)| pick(h))
        })
        .or_else(|| {
            users
                .iter()
                .find(|(u, _, _)| *u == 0)
                .and_then(|(_, _, h)| pick(h))
        })
}

/// FFmpeg arguments for audio capture: PulseAudio/PipeWire source -> Opus
/// in Ogg on stdout (low-delay application, short frames, one packet per
/// page so nothing waits for a page to fill).
pub fn audio_args(cfg: &Config, a: &StartAudio) -> Vec<String> {
    let frame = if a.frame_ms == 0 { 10 } else { a.frame_ms };
    let rate = if a.sample_rate == 0 {
        48000
    } else {
        a.sample_rate
    };
    let ch = a.channels.max(1);
    let br = if a.bitrate_kbps == 0 {
        cfg.audio_bitrate_kbps
    } else {
        a.bitrate_kbps
    };
    [
        "-nostdin",
        "-hide_banner",
        "-loglevel",
        "error",
        "-fflags",
        "nobuffer",
        "-f",
        "pulse",
        "-fragment_size",
        "1920",
        "-i",
        &cfg.audio_source,
        "-ac",
        &ch.to_string(),
        "-ar",
        &rate.to_string(),
        "-c:a",
        "libopus",
        "-application",
        "lowdelay",
        "-frame_duration",
        &frame.to_string(),
        "-b:a",
        &format!("{br}k"),
        "-page_duration",
        &(frame * 1000).to_string(),
        "-flush_packets",
        "1",
        "-f",
        "ogg",
        "pipe:1",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn container_marker_in_init_environment() {
        assert!(environ_says_container(b"PATH=/bin\0container=lxc\0HOME=/"));
        assert!(environ_says_container(b"container=podman"));
        assert!(!environ_says_container(b"PATH=/bin\0container=\0"));
        assert!(!environ_says_container(b"notcontainer=lxc\0"));
        assert!(!environ_says_container(b""));
    }

    #[test]
    fn audio_is_low_delay_opus() {
        let a = audio_args(
            &Config::default(),
            &StartAudio {
                codec: "opus".into(),
                sample_rate: 48000,
                channels: 2,
                bitrate_kbps: 96,
                frame_ms: 10,
            },
        )
        .join(" ");
        assert!(a.contains("-f pulse") && a.contains("-i default"), "{a}");
        assert!(
            a.contains("-c:a libopus -application lowdelay -frame_duration 10 -b:a 96k"),
            "{a}"
        );
        assert!(a.ends_with("-f ogg pipe:1"), "{a}");
    }
}
