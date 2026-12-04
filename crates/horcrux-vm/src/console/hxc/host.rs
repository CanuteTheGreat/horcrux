//! This computer's own desktop (Horcrux Console C6).
//!
//! * Whose desktop: a signed-in user views their own graphical session
//!   (Horcrux account `<name>@pam` = the system account `<name>`); viewing
//!   another user's session needs `Sys.Console.Desktop` and that user's
//!   consent. The broker key is `host/<system user>`.
//! * Which session: logind (systemd-logind, or elogind on OpenRC) lists
//!   the user's sessions; a graphical one (Type `wayland`/`x11`, class
//!   `user`, not closing) is served by the desktop agent the session runs
//!   (`horcrux-guest-agent --host-desktop=auto`, systemd user unit / XDG
//!   autostart) on `<runtime dir>/<agent_socket>`. The node connects as
//!   root and accepts only a socket owned by, and served by a process of,
//!   that user.
//! * No graphical session: a headless login session for the requesting
//!   user's own account ([`start_headless`]): `horcrux-api desktop-session`
//!   opens a PAM session (`headless_pam_service`, so logind/elogind
//!   registers it like any login) and runs `headless_command` as the user,
//!   which starts the desktop's compositor headless and an agent on
//!   `<runtime dir>/<headless_socket>`. It is logged out when no one has
//!   viewed it for `headless_idle_secs`.
use horcrux_common::console::HostDesktopSettings;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};
use zbus::zvariant::OwnedObjectPath;

/// Broker key of a host desktop session: `host/<system user>`.
pub fn host_key(user: &str) -> String {
    format!("host/{user}")
}

/// The system user of a broker key (`host/<user>`), None otherwise.
pub fn host_of(key: &str) -> Option<&str> {
    key.strip_prefix("host/").filter(|u| valid_user(u))
}

/// A system account name we accept (POSIX portable, no path tricks).
pub use horcrux_common::console::valid_system_user as valid_user;

/// The computer account behind a Horcrux account: `alice@pam` -> `alice`
/// (host accounts signed in through the PAM realm). Other realms (local
/// Horcrux accounts, LDAP, OpenID) have no session on this computer.
pub fn system_user_of(horcrux_user: &str) -> Option<&str> {
    horcrux_user.strip_suffix("@pam").filter(|u| valid_user(u))
}

/// One logind session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoginSession {
    pub id: String,
    pub uid: u32,
    pub user: String,
    /// `wayland`, `x11`, `tty`, `unspecified`, ...
    pub kind: String,
    /// `user`, `greeter`, `lock-screen`, `background`, ...
    pub class: String,
    /// `active`, `online`, `closing`.
    pub state: String,
    pub active: bool,
    pub remote: bool,
    /// The PAM service that opened it (`gdm-password`, `horcrux-desktop`).
    pub service: String,
}

impl LoginSession {
    pub fn graphical(&self) -> bool {
        matches!(self.kind.as_str(), "wayland" | "x11")
            && self.class == "user"
            && self.state != "closing"
    }
}

/// The graphical session to show for `uid` among `all`: the active one
/// first, else any online one (None: no graphical session).
pub fn pick(all: &[LoginSession], uid: u32) -> Option<&LoginSession> {
    let mut v: Vec<&LoginSession> = all
        .iter()
        .filter(|s| s.uid == uid && s.graphical())
        .collect();
    v.sort_by_key(|s| (!s.active, s.state != "active", s.id.clone()));
    v.into_iter().next()
}

const LOGIN1: &str = "org.freedesktop.login1";

/// Every logind session (systemd-logind or elogind: same D-Bus API).
pub async fn sessions() -> Result<Vec<LoginSession>, String> {
    let conn = zbus::Connection::system()
        .await
        .map_err(|e| format!("system bus: {e}"))?;
    let mgr = zbus::Proxy::new(
        &conn,
        LOGIN1,
        "/org/freedesktop/login1",
        "org.freedesktop.login1.Manager",
    )
    .await
    .map_err(|e| e.to_string())?;
    let list: Vec<(String, u32, String, String, OwnedObjectPath)> = mgr
        .call("ListSessions", &())
        .await
        .map_err(|e| format!("logind ListSessions: {e} (is systemd-logind or elogind running?)"))?;
    let mut out = Vec::new();
    for (id, uid, user, _seat, path) in list {
        let p = match zbus::Proxy::new(&conn, LOGIN1, path, "org.freedesktop.login1.Session").await
        {
            Ok(p) => p,
            Err(_) => continue,
        };
        let s = |k: &'static str| {
            let p = p.clone();
            async move { p.get_property::<String>(k).await.unwrap_or_default() }
        };
        let b = |k: &'static str| {
            let p = p.clone();
            async move { p.get_property::<bool>(k).await.unwrap_or(false) }
        };
        out.push(LoginSession {
            id,
            uid,
            user,
            kind: s("Type").await,
            class: s("Class").await,
            state: s("State").await,
            active: b("Active").await,
            remote: b("Remote").await,
            service: s("Service").await,
        });
    }
    Ok(out)
}

/// The user's runtime directory (logind's `RuntimePath`, else
/// `/run/user/<uid>`).
pub async fn runtime_dir(uid: u32) -> PathBuf {
    let fallback = PathBuf::from(format!("/run/user/{uid}"));
    let Ok(conn) = zbus::Connection::system().await else {
        return fallback;
    };
    let Ok(mgr) = zbus::Proxy::new(
        &conn,
        LOGIN1,
        "/org/freedesktop/login1",
        "org.freedesktop.login1.Manager",
    )
    .await
    else {
        return fallback;
    };
    let path: zbus::Result<OwnedObjectPath> = mgr.call("GetUser", &(uid,)).await;
    let Ok(path) = path else { return fallback };
    let Ok(u) = zbus::Proxy::new(&conn, LOGIN1, path, "org.freedesktop.login1.User").await else {
        return fallback;
    };
    u.get_property::<String>("RuntimePath")
        .await
        .ok()
        .filter(|p| p.starts_with('/'))
        .map(PathBuf::from)
        .unwrap_or(fallback)
}

/// The system account `name`: (uid, gid, home).
pub fn account(name: &str) -> Option<(u32, u32, String)> {
    let text = std::fs::read_to_string("/etc/passwd").ok()?;
    passwd_entry(&text, name).or_else(|| nss_account(name))
}

fn passwd_entry(text: &str, name: &str) -> Option<(u32, u32, String)> {
    text.lines().find_map(|l| {
        let f: Vec<&str> = l.split(':').collect();
        (f.first() == Some(&name) && f.len() >= 6)
            .then(|| Some((f[2].parse().ok()?, f[3].parse().ok()?, f[5].to_string())))
            .flatten()
    })
}

/// Directory users (SSSD, LDAP): through NSS.
fn nss_account(name: &str) -> Option<(u32, u32, String)> {
    let c = std::ffi::CString::new(name).ok()?;
    let mut pw: libc::passwd = unsafe { std::mem::zeroed() };
    let mut buf = vec![0 as libc::c_char; 16384];
    let mut res: *mut libc::passwd = std::ptr::null_mut();
    let r = unsafe { libc::getpwnam_r(c.as_ptr(), &mut pw, buf.as_mut_ptr(), buf.len(), &mut res) };
    if r != 0 || res.is_null() {
        return None;
    }
    let home = unsafe { std::ffi::CStr::from_ptr(pw.pw_dir) }
        .to_string_lossy()
        .into_owned();
    Some((pw.pw_uid, pw.pw_gid, home))
}

/// The agent's socket must be a socket owned by the session's user.
pub fn socket_ok(path: &Path, uid: u32) -> Result<(), String> {
    use std::os::unix::fs::{FileTypeExt, MetadataExt};
    let m = std::fs::symlink_metadata(path).map_err(|e| format!("{}: {e}", path.display()))?;
    if !m.file_type().is_socket() {
        return Err(format!("{} is not a socket", path.display()));
    }
    if m.uid() != uid {
        return Err(format!(
            "{} belongs to uid {}, not the session's user ({uid})",
            path.display(),
            m.uid()
        ));
    }
    Ok(())
}

/// A headless login session the node started.
struct Headless {
    pid: u32,
    socket: PathBuf,
    viewers: usize,
    since: Instant,
}

fn headless() -> &'static Mutex<HashMap<String, Headless>> {
    static M: std::sync::OnceLock<Mutex<HashMap<String, Headless>>> = std::sync::OnceLock::new();
    M.get_or_init(Default::default)
}

/// The agent socket of the user's headless session, when one runs.
pub fn headless_socket(user: &str) -> Option<PathBuf> {
    headless().lock().ok()?.get(user).map(|h| h.socket.clone())
}

/// A viewer of the user's headless session started / ended (the idle
/// clock runs while nobody views it).
pub fn headless_viewer(user: &str, started: bool) {
    if let Ok(mut m) = headless().lock() {
        if let Some(h) = m.get_mut(user) {
            if started {
                h.viewers += 1;
            } else {
                h.viewers = h.viewers.saturating_sub(1);
            }
            h.since = Instant::now();
        }
    }
}

/// Users whose headless session nobody viewed for `idle`: their sessions
/// are ended (SIGTERM to the session helper: it ends the desktop and
/// closes the PAM session). Returns them (audit).
pub fn sweep_headless(idle: Duration) -> Vec<String> {
    let mut gone = Vec::new();
    if let Ok(mut m) = headless().lock() {
        m.retain(|user, h| {
            let alive = std::path::Path::new(&format!("/proc/{}", h.pid)).exists();
            let idle_out = h.viewers == 0 && h.since.elapsed() >= idle;
            if alive && idle_out {
                unsafe {
                    libc::kill(h.pid as i32, libc::SIGTERM);
                }
                gone.push(user.clone());
                return false;
            }
            alive
        });
    }
    gone
}

/// End a user's headless session now (logout from the viewer).
pub fn end_headless(user: &str) -> bool {
    let h = headless().lock().ok().and_then(|mut m| m.remove(user));
    match h {
        Some(h) => {
            unsafe {
                libc::kill(h.pid as i32, libc::SIGTERM);
            }
            true
        }
        None => false,
    }
}

/// `systemd-run` when systemd is the init system (None: start the helper
/// directly, as on OpenRC).
fn systemd_run() -> Option<&'static str> {
    if !Path::new("/run/systemd/system").is_dir() {
        return None;
    }
    ["/usr/bin/systemd-run", "/bin/systemd-run"]
        .into_iter()
        .find(|p| Path::new(p).exists())
}

fn remember(user: &str, pid: u32, sock: &Path) {
    if let Ok(mut m) = headless().lock() {
        m.insert(
            user.to_string(),
            Headless {
                pid,
                socket: sock.to_path_buf(),
                viewers: 0,
                since: Instant::now(),
            },
        );
    }
}

fn forget(user: &str, pid: u32) {
    if let Ok(mut m) = headless().lock() {
        if m.get(user).map(|h| h.pid == pid).unwrap_or(false) {
            m.remove(user);
        }
    }
}

/// The command line of the session helper for `user`.
pub fn helper_args(s: &HostDesktopSettings, user: &str) -> Vec<String> {
    vec![
        "desktop-session".into(),
        "--service".into(),
        s.headless_pam_service.clone(),
        "--user".into(),
        user.into(),
        "--type".into(),
        s.headless_session_type.clone(),
        "--".into(),
        s.headless_command.clone(),
    ]
}

/// Start a headless login session for `user` (their own account) with a
/// virtual monitor of `size`, and wait until its agent answers. Returns
/// the agent's socket.
pub async fn start_headless(
    s: &HostDesktopSettings,
    user: &str,
    uid: u32,
    size: (u32, u32),
) -> Result<PathBuf, String> {
    if let Some(sock) = headless_socket(user) {
        if sock.exists() {
            return Ok(sock);
        }
    }
    if !Path::new(&s.headless_command).exists() {
        return Err(format!(
            "the headless desktop program {} is not installed",
            s.headless_command
        ));
    }
    let rt = runtime_dir(uid).await;
    let sock = rt.join(&s.headless_socket);
    let exe = std::env::current_exe().map_err(|e| format!("horcrux-api: {e}"))?;
    let env = [
        ("HORCRUX_AGENT_SOCKET", sock.display().to_string()),
        ("HORCRUX_WIDTH", size.0.to_string()),
        ("HORCRUX_HEIGHT", size.1.to_string()),
    ];
    let _helper_pid = match systemd_run() {
        // under systemd the helper runs as its own transient service: the
        // node's unit may be sandboxed (ProtectHome, PrivateTmp), a login
        // session must not inherit that
        Some(run) => {
            let unit = format!("horcrux-desktop-{user}");
            let mut cmd = tokio::process::Command::new(run);
            cmd.args([
                "--quiet",
                "--collect",
                "--unit",
                &unit,
                "--service-type=exec",
            ])
            .arg(format!(
                "--description=Horcrux Console headless desktop of {user}"
            ));
            for (k, v) in &env {
                cmd.arg(format!("--setenv={k}={v}"));
            }
            let st = cmd
                .arg(&exe)
                .args(helper_args(s, user))
                .stdin(std::process::Stdio::null())
                .status()
                .await
                .map_err(|e| format!("systemd-run: {e}"))?;
            if !st.success() {
                return Err(format!("systemd-run {unit} failed ({st})"));
            }
            let mut pid = 0;
            for _ in 0..50 {
                let o = tokio::process::Command::new("systemctl")
                    .args(["show", "-p", "MainPID", "--value", &unit])
                    .output()
                    .await
                    .map_err(|e| format!("systemctl: {e}"))?;
                pid = String::from_utf8_lossy(&o.stdout)
                    .trim()
                    .parse()
                    .unwrap_or(0);
                if pid != 0 {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            if pid == 0 {
                return Err(format!("the headless desktop service {unit} did not start"));
            }
            remember(user, pid, &sock);
            // forget the session when the service's process is gone
            let u = user.to_string();
            tokio::spawn(async move {
                while Path::new(&format!("/proc/{pid}")).exists() {
                    tokio::time::sleep(Duration::from_secs(2)).await;
                }
                tracing::info!("console: headless desktop session of {u} ended");
                forget(&u, pid);
            });
            pid
        }
        None => {
            let mut cmd = tokio::process::Command::new(&exe);
            cmd.args(helper_args(s, user))
                .envs(env.iter().map(|(k, v)| (*k, v.as_str())))
                .stdin(std::process::Stdio::null())
                .kill_on_drop(false);
            let mut child = cmd
                .spawn()
                .map_err(|e| format!("headless session helper: {e}"))?;
            let pid = child.id().unwrap_or(0);
            remember(user, pid, &sock);
            // reap it when it ends, and forget the session
            let u = user.to_string();
            tokio::spawn(async move {
                let st = child.wait().await;
                tracing::info!("console: headless desktop session of {u} ended ({st:?})");
                forget(&u, pid);
            });
            pid
        }
    };
    let until = Instant::now() + Duration::from_millis(s.headless_start_ms as u64);
    loop {
        if socket_ok(&sock, uid).is_ok() && tokio::net::UnixStream::connect(&sock).await.is_ok() {
            return Ok(sock);
        }
        if headless_socket(user).is_none() {
            return Err("the headless desktop session ended at once (see the node's log)".into());
        }
        if Instant::now() >= until {
            end_headless(user);
            return Err(format!(
                "the headless desktop did not start within {} s",
                s.headless_start_ms / 1000
            ));
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sess(
        id: &str,
        uid: u32,
        kind: &str,
        class: &str,
        state: &str,
        active: bool,
    ) -> LoginSession {
        LoginSession {
            id: id.into(),
            uid,
            user: format!("u{uid}"),
            kind: kind.into(),
            class: class.into(),
            state: state.into(),
            active,
            remote: false,
            service: "gdm-password".into(),
        }
    }

    #[test]
    fn keys_and_accounts() {
        assert_eq!(host_key("alice"), "host/alice");
        assert_eq!(host_of("host/alice"), Some("alice"));
        assert_eq!(host_of("host/../etc"), None);
        assert_eq!(host_of("ct/x"), None);
        assert_eq!(system_user_of("alice@pam"), Some("alice"));
        assert_eq!(system_user_of("admin"), None);
        assert_eq!(system_user_of("bob@ldap"), None);
        assert_eq!(system_user_of("Root@pam"), None);
        assert!(valid_user("_gdm-1.x"));
        assert!(!valid_user("1abc") && !valid_user("a/b") && !valid_user(""));
        let pw = "root:x:0:0::/root:/bin/sh\nalice:x:1000:1000:A:/home/alice:/bin/bash\n";
        assert_eq!(
            passwd_entry(pw, "alice"),
            Some((1000, 1000, "/home/alice".into()))
        );
        assert_eq!(passwd_entry(pw, "ali"), None);
    }

    #[test]
    fn the_graphical_session_is_picked() {
        let all = vec![
            sess("c1", 1000, "tty", "user", "online", false),
            sess("c2", 1000, "wayland", "greeter", "active", true),
            sess("3", 1000, "x11", "user", "online", false),
            sess("4", 1000, "wayland", "user", "active", true),
            sess("5", 1001, "wayland", "user", "active", true),
            sess("6", 1000, "wayland", "user", "closing", false),
        ];
        assert_eq!(pick(&all, 1000).map(|s| s.id.as_str()), Some("4"));
        assert_eq!(pick(&all[..3], 1000).map(|s| s.id.as_str()), Some("3"));
        assert_eq!(pick(&all[..2], 1000), None);
        assert_eq!(pick(&all, 1002), None);
    }

    #[test]
    fn the_socket_must_be_the_users() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("agent.sock");
        let _l = std::os::unix::net::UnixListener::bind(&p).unwrap();
        let me = unsafe { libc::getuid() };
        assert!(socket_ok(&p, me).is_ok());
        assert!(socket_ok(&p, me + 1)
            .unwrap_err()
            .contains("belongs to uid"));
        let f = dir.path().join("plain");
        std::fs::write(&f, b"").unwrap();
        assert!(socket_ok(&f, me).unwrap_err().contains("not a socket"));
    }

    #[test]
    fn helper_runs_the_configured_service_and_command() {
        let s = HostDesktopSettings::default();
        let a = helper_args(&s, "alice").join(" ");
        assert_eq!(
            a,
            "desktop-session --service horcrux-desktop --user alice --type wayland -- /usr/libexec/horcrux/horcrux-desktop-headless"
        );
    }
}
