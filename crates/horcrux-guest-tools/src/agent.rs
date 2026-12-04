//! Platform-neutral agent loop: one reader thread turns the node's
//! messages into [`Platform`] calls, one writer thread owns the port's
//! write side; capture/encode/audio/clipboard threads send through the
//! same [`Out`] channel.
use crate::config::Config;
use horcrux_guest_proto::{
    self as proto, Clipboard, Hello, HostHello, Input, Layout, Msg, StartAudio, StartVideo,
    VideoStatus,
};
use std::sync::mpsc;

/// Messages to the node. Bounded so a stalled port applies back-pressure
/// to the encoder (frames are dropped there, not queued without limit).
pub type Out = mpsc::SyncSender<Msg>;

/// What a guest OS implementation provides. Every method must return
/// quickly; long-running work (capture, encode) runs on its own threads
/// and sends through `out`.
pub trait Platform: Send {
    /// Capabilities found on this guest (probed, not assumed).
    fn hello(&self) -> Hello;
    /// Get the input devices ready before [`Platform::hello`] reports them,
    /// so the first key routed here is not lost while the guest OS picks a
    /// new device up.
    fn prepare_input(&mut self) {}
    /// What the node asked for in its `HostHello` (before anything else).
    fn host_hello(&mut self, _h: &HostHello) {}
    /// Start or restart capture + encode with these parameters.
    fn start_video(&mut self, cfg: &StartVideo, out: Out) -> VideoStatus;
    fn stop_video(&mut self);
    /// Next frame must be a keyframe.
    fn keyframe(&mut self);
    fn set_clipboard(&mut self, c: &Clipboard);
    /// Start watching the guest clipboard; changes go to `out`.
    fn watch_clipboard(&mut self, out: Out, max_bytes: usize);
    /// Size/arrange the displays; returns the layout now in effect.
    fn set_layout(&mut self, l: &Layout) -> Option<Layout>;
    fn input(&mut self, i: &Input);
    fn start_audio(&mut self, a: &StartAudio, out: Out) -> Result<(), String>;
    fn stop_audio(&mut self);
    /// The folder file redirection works in (C5), when this guest has one.
    fn files_root(&self) -> Option<crate::files::Root> {
        None
    }
    /// Where the Horcrux printer leaves finished jobs, when it is set up.
    fn print_spool(&self) -> Option<std::path::PathBuf> {
        None
    }
    /// May the node's clipboard and file requests reach this desktop now?
    /// (A host desktop: only once its user allowed the viewer.)
    fn allowed(&self) -> bool {
        true
    }
}

/// The platform's Hello with what the file module adds.
fn hello_of(p: &dyn Platform, files: &crate::files::Files) -> Hello {
    let mut h = p.hello();
    h.caps.files = files.has_root();
    h.caps.print = files.has_spool();
    h
}

/// Placeholder on operating systems without guest tools.
#[allow(dead_code)]
pub struct Unsupported;

impl Platform for Unsupported {
    fn hello(&self) -> Hello {
        Hello {
            v: proto::VERSION,
            os: std::env::consts::OS.into(),
            agent_version: env!("CARGO_PKG_VERSION").into(),
            ..Default::default()
        }
    }
    fn start_video(&mut self, _: &StartVideo, _: Out) -> VideoStatus {
        VideoStatus {
            error: Some("capture is not supported on this OS".into()),
            ..Default::default()
        }
    }
    fn stop_video(&mut self) {}
    fn keyframe(&mut self) {}
    fn set_clipboard(&mut self, _: &Clipboard) {}
    fn watch_clipboard(&mut self, _: Out, _: usize) {}
    fn set_layout(&mut self, _: &Layout) -> Option<Layout> {
        None
    }
    fn input(&mut self, _: &Input) {}
    fn start_audio(&mut self, _: &StartAudio, _: Out) -> Result<(), String> {
        Err("audio is not supported on this OS".into())
    }
    fn stop_audio(&mut self) {}
}

/// Open the transport: TCP (`--connect`), the next node connection on the
/// listening socket (`listen`, system containers) or the guest-tools port.
fn open(cfg: &Config) -> Result<crate::Port, String> {
    if let Some(addr) = &cfg.connect {
        let s = std::net::TcpStream::connect(addr).map_err(|e| format!("connect {addr}: {e}"))?;
        let _ = s.set_nodelay(true);
        let r = s.try_clone().map_err(|e| e.to_string())?;
        return Ok((Box::new(r), Box::new(s)));
    }
    #[cfg(unix)]
    if let Some(path) = cfg.listen_path() {
        return listen::accept(path);
    }
    crate::open_port(&cfg.port)
}

/// Listen mode (system containers): the node reaches the agent through a
/// proxy device that connects to this socket once per viewer session.
#[cfg(unix)]
pub mod listen {
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::net::UnixListener;
    use std::sync::{Mutex, OnceLock};

    static LISTENER: OnceLock<Mutex<Option<(String, UnixListener)>>> = OnceLock::new();
    /// Only these peers are served (host desktop: root = the node); None
    /// = whoever can reach the socket (its directory is 0700).
    static PEERS: OnceLock<Vec<u32>> = OnceLock::new();

    /// Serve only connections from these uids.
    pub fn only_peers(uids: Vec<u32>) {
        let _ = PEERS.set(uids);
    }

    /// The uid of the process on the other end of `s` (SO_PEERCRED).
    pub fn peer_uid(s: &std::os::unix::net::UnixStream) -> Option<u32> {
        use std::os::fd::AsRawFd;
        let mut cred = libc::ucred {
            pid: 0,
            uid: u32::MAX,
            gid: u32::MAX,
        };
        let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
        let r = unsafe {
            libc::getsockopt(
                s.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_PEERCRED,
                &mut cred as *mut libc::ucred as *mut libc::c_void,
                &mut len,
            )
        };
        (r == 0).then_some(cred.uid)
    }

    /// Another agent already answers on `path` (a second autostart).
    pub fn in_use(path: &str) -> bool {
        std::os::unix::net::UnixStream::connect(path).is_ok()
    }

    /// Bind `path` (root only: the directory 0700, the socket 0600; a stale
    /// socket file from an earlier run is replaced).
    pub fn bind(path: &str) -> Result<UnixListener, String> {
        let p = std::path::Path::new(path);
        if let Some(dir) = p.parent() {
            std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
            let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
        }
        match std::fs::symlink_metadata(p) {
            Ok(m) if m.file_type().is_dir() => {
                return Err(format!("{path} is a directory, not a socket"));
            }
            Ok(_) => std::fs::remove_file(p).map_err(|e| format!("{path}: {e}"))?,
            Err(_) => {}
        }
        let l = UnixListener::bind(p).map_err(|e| format!("listen on {path}: {e}"))?;
        std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o600))
            .map_err(|e| format!("{path}: {e}"))?;
        Ok(l)
    }

    /// Wait for the next node connection (one session at a time: the
    /// next is accepted when this one ends).
    pub fn accept(path: &str) -> Result<crate::Port, String> {
        let cell = LISTENER.get_or_init(|| Mutex::new(None));
        let mut g = cell.lock().map_err(|_| "listener lock".to_string())?;
        if g.as_ref().map(|(p, _)| p != path).unwrap_or(true) {
            *g = Some((path.to_string(), bind(path)?));
            eprintln!("horcrux-guest-agent: listening on {path} for the Horcrux node");
        }
        let (_, l) = g.as_ref().ok_or("no listener")?;
        let s = loop {
            let (s, _) = l.accept().map_err(|e| format!("accept on {path}: {e}"))?;
            match PEERS.get() {
                Some(ok) => match peer_uid(&s) {
                    Some(u) if ok.contains(&u) => break s,
                    u => eprintln!(
                        "horcrux-guest-agent: refused a connection from uid {}",
                        u.map(|u| u.to_string()).unwrap_or_else(|| "?".into())
                    ),
                },
                None => break s,
            }
        };
        let r = s.try_clone().map_err(|e| e.to_string())?;
        Ok((Box::new(r), Box::new(s)))
    }
}

/// Serve one connection until the node closes it.
pub fn run(cfg: &Config, mut p: Box<dyn Platform>) -> Result<(), String> {
    let (mut r, mut w) = open(cfg)?;
    // The virtio-serial port stays open across viewers: when the node's
    // end disconnects, reads return end-of-file and writes fail until it
    // reconnects (reopening would discard what the node sends meanwhile).
    // A TCP connection (tests) and a listening socket's connection (one
    // per session, system containers) end with their peer.
    #[cfg(unix)]
    let persistent = cfg.connect.is_none() && cfg.listen_path().is_none();
    #[cfg(not(unix))]
    let persistent = cfg.connect.is_none();
    let (tx, rx) = mpsc::sync_channel::<Msg>(64);
    let writer = std::thread::spawn(move || {
        while let Ok(m) = rx.recv() {
            if proto::write_msg(&mut w, &m).is_err() && !persistent {
                break;
            }
        }
    });
    p.prepare_input();
    let root = if cfg.files { p.files_root() } else { None };
    let spool = if cfg.print { p.print_spool() } else { None };
    let mut files = crate::files::Files::new(root, spool, cfg.file_stall_ms, cfg.print_poll_ms);
    let hello = hello_of(p.as_ref(), &files);
    tx.send(Msg::Hello(hello)).map_err(|e| e.to_string())?;
    let mut clip_max = cfg.clipboard_max_bytes;
    let mut watching = false;
    let result = loop {
        let m = match proto::read_msg(&mut r) {
            Ok(m) => m,
            Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof && persistent => {
                // node not connected: stop sending, wait for its HostHello
                p.stop_video();
                p.stop_audio();
                files.reset();
                std::thread::sleep(std::time::Duration::from_millis(cfg.reconnect_ms.min(250)));
                continue;
            }
            Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => break Ok(()),
            Err(e) => break Err(format!("port: {e}")),
        };
        match m {
            Msg::HostHello(h) => {
                p.host_hello(&h);
                // The node connects to its end of the port whenever a viewer
                // opens; anything sent before that was dropped by QEMU, so
                // every HostHello is answered with a fresh Hello.
                p.prepare_input();
                if cfg.files {
                    files.set_root(p.files_root());
                }
                if cfg.print && !files.has_spool() {
                    files.set_spool(p.print_spool());
                }
                files.host_hello(&h, &tx);
                let _ = tx.send(Msg::Hello(hello_of(p.as_ref(), &files)));
                if h.clipboard_max_bytes > 0 {
                    clip_max = clip_max.min(h.clipboard_max_bytes as usize);
                }
                if !watching {
                    watching = true;
                    p.watch_clipboard(tx.clone(), clip_max);
                }
            }
            Msg::StartVideo(s) => {
                let st = p.start_video(&s, tx.clone());
                let _ = tx.send(Msg::VideoStatus(st));
            }
            Msg::StopVideo => p.stop_video(),
            Msg::Keyframe => p.keyframe(),
            Msg::Clipboard(c) => {
                if c.text.len() <= clip_max && p.allowed() {
                    p.set_clipboard(&c);
                }
            }
            Msg::SetLayout(l) => {
                if let Some(now) = p.set_layout(&l) {
                    let _ = tx.send(Msg::Layout(now));
                }
            }
            Msg::Input(i) => p.input(&i),
            Msg::StartAudio(a) => {
                if let Err(e) = p.start_audio(&a, tx.clone()) {
                    let _ = tx.send(Msg::Log(format!("audio: {e}")));
                }
            }
            Msg::StopAudio => p.stop_audio(),
            Msg::Ping(t) => {
                let _ = tx.send(Msg::Pong(t));
            }
            m @ (Msg::FileList(_)
            | Msg::FileOpen(_)
            | Msg::FileData(_)
            | Msg::FileStatus(_)
            | Msg::FileGet(_)
            | Msg::FileCancel(_)) => {
                if p.allowed() {
                    files.handle(m, &tx);
                } else if let Msg::FileList(l) = &m {
                    // not yet allowed by the desktop's user: an empty answer
                    let _ = tx.send(Msg::FileListing(proto::FileListing {
                        req: l.req,
                        error: Some("waiting for the desktop's user to allow the session".into()),
                        ..Default::default()
                    }));
                }
            }
            _ => {}
        }
    };
    p.stop_video();
    p.stop_audio();
    files.reset();
    drop(tx);
    drop(p);
    let _ = writer.join();
    result
}

/// Monotonic microseconds since the agent started (capture timestamps).
pub fn now_us() -> u64 {
    use std::sync::OnceLock;
    static T0: OnceLock<std::time::Instant> = OnceLock::new();
    T0.get_or_init(std::time::Instant::now)
        .elapsed()
        .as_micros() as u64
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    /// Listen mode: the node's connection is one session; the agent says
    /// Hello first, answers HostHello, and the session ends with the peer.
    #[test]
    fn listen_serves_one_session_per_connection() {
        let dir = std::env::temp_dir().join(format!("hxgt-listen-{}", std::process::id()));
        let sock = dir.join("sub").join("agent.sock");
        let path = sock.display().to_string();
        let mut cfg = Config::load(vec![
            "--config=/nonexistent".into(),
            format!("--listen={path}"),
        ])
        .unwrap();
        cfg.resolve_listen(true);
        assert_eq!(cfg.listen_path(), Some(path.as_str()));
        let node = |sock: std::path::PathBuf| {
            std::thread::spawn(move || {
                let mut s = loop {
                    match std::os::unix::net::UnixStream::connect(&sock) {
                        Ok(s) => break s,
                        Err(_) => std::thread::sleep(std::time::Duration::from_millis(20)),
                    }
                };
                let first = proto::read_msg(&mut s).unwrap();
                assert!(matches!(first, Msg::Hello(_)), "{first:?}");
                proto::write_msg(&mut s, &Msg::HostHello(HostHello::default())).unwrap();
                proto::write_msg(&mut s, &Msg::Ping(7)).unwrap();
                let mut pong = false;
                for _ in 0..4 {
                    if let Msg::Pong(7) = proto::read_msg(&mut s).unwrap() {
                        pong = true;
                        break;
                    }
                }
                assert!(pong);
                // node goes away: the agent's session ends
            })
        };
        for _ in 0..2 {
            let t = node(sock.clone());
            run(&cfg, Box::new(Unsupported)).unwrap();
            t.join().unwrap();
        }
        let mode = std::fs::metadata(&sock).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        let dmode = std::fs::metadata(sock.parent().unwrap())
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(dmode, 0o700);
        std::fs::remove_dir_all(dir).ok();
    }
}
