//! `horcrux-api desktop-session --service <pam service> --user <account>
//! [--type wayland|x11] -- <command> [args]`: a headless desktop login
//! session for the Horcrux Console (C6, `console::hxc::host`).
//!
//! Run by the node as root. It opens a real PAM session for the account
//! (account checks, then `pam_open_session`: pam_systemd / pam_elogind
//! register it with logind like any other login, with its runtime
//! directory and session bus), runs the command as that user with the
//! session's environment, and when the command ends or the node asks
//! (SIGTERM: idle, or the node stops) ends the command's process group and
//! closes the PAM session. No password is involved: the node already
//! signed the user in, and the PAM service's auth stack is `pam_deny`.

/// Parsed command line.
#[derive(Debug, PartialEq, Eq)]
pub struct Args {
    pub service: String,
    pub user: String,
    pub session_type: String,
    pub command: Vec<String>,
}

pub fn parse(args: &[String]) -> Result<Args, String> {
    let mut a = Args {
        service: String::new(),
        user: String::new(),
        session_type: "wayland".into(),
        command: Vec::new(),
    };
    let mut it = args.iter();
    while let Some(x) = it.next() {
        match x.as_str() {
            "--service" => a.service = it.next().cloned().unwrap_or_default(),
            "--user" => a.user = it.next().cloned().unwrap_or_default(),
            "--type" => a.session_type = it.next().cloned().unwrap_or_default(),
            "--" => {
                a.command = it.cloned().collect();
                break;
            }
            other => return Err(format!("unknown argument {other:?}")),
        }
    }
    if a.service.is_empty() || a.user.is_empty() || a.command.is_empty() {
        return Err(
            "usage: horcrux-api desktop-session --service S --user U [--type wayland|x11] -- CMD [ARGS]"
                .into(),
        );
    }
    if !a
        .service
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    {
        return Err(format!("bad PAM service name {:?}", a.service));
    }
    if !horcrux_common::console::valid_system_user(&a.user) {
        return Err(format!("bad account name {:?}", a.user));
    }
    if !matches!(a.session_type.as_str(), "wayland" | "x11") {
        return Err(format!("bad session type {:?}", a.session_type));
    }
    Ok(a)
}

/// The environment the command starts with: a login's basics, then the
/// PAM session's (XDG_RUNTIME_DIR, XDG_SESSION_ID, ...), then the node's
/// `HORCRUX_*` values.
pub fn environment(
    user: &str,
    home: &str,
    shell: &str,
    session_type: &str,
    pam_env: &[String],
    horcrux: &[(String, String)],
) -> Vec<(String, String)> {
    let mut env: Vec<(String, String)> = vec![
        ("HOME".into(), home.into()),
        ("USER".into(), user.into()),
        ("LOGNAME".into(), user.into()),
        ("SHELL".into(), shell.into()),
        (
            "PATH".into(),
            "/usr/local/bin:/usr/bin:/bin:/opt/bin:/usr/local/sbin:/usr/sbin:/sbin".into(),
        ),
        ("XDG_SESSION_TYPE".into(), session_type.into()),
        ("XDG_SESSION_CLASS".into(), "user".into()),
    ];
    let mut set = |k: &str, v: &str| {
        env.retain(|(x, _)| x != k);
        env.push((k.to_string(), v.to_string()));
    };
    for kv in pam_env {
        if let Some((k, v)) = kv.split_once('=') {
            if !k.is_empty() {
                set(k, v);
            }
        }
    }
    for (k, v) in horcrux {
        if k.starts_with("HORCRUX_") {
            set(k, v);
        }
    }
    env
}

#[cfg(all(target_os = "linux", feature = "pam"))]
mod pam {
    use std::ffi::{CStr, CString};
    use std::os::raw::{c_char, c_int, c_void};

    pub const PAM_SUCCESS: c_int = 0;
    const PAM_BUF_ERR: c_int = 5;
    const PAM_CONV_ERR: c_int = 19;

    #[repr(C)]
    struct PamMessage {
        msg_style: c_int,
        msg: *const c_char,
    }

    #[repr(C)]
    struct PamResponse {
        resp: *mut c_char,
        resp_retcode: c_int,
    }

    #[repr(C)]
    struct PamConv {
        conv: extern "C" fn(
            c_int,
            *mut *const PamMessage,
            *mut *mut PamResponse,
            *mut c_void,
        ) -> c_int,
        appdata_ptr: *mut c_void,
    }

    #[link(name = "pam")]
    extern "C" {
        fn pam_start(
            service: *const c_char,
            user: *const c_char,
            conv: *const PamConv,
            pamh: *mut *mut c_void,
        ) -> c_int;
        fn pam_acct_mgmt(pamh: *mut c_void, flags: c_int) -> c_int;
        fn pam_open_session(pamh: *mut c_void, flags: c_int) -> c_int;
        fn pam_close_session(pamh: *mut c_void, flags: c_int) -> c_int;
        fn pam_putenv(pamh: *mut c_void, name_value: *const c_char) -> c_int;
        fn pam_getenvlist(pamh: *mut c_void) -> *mut *mut c_char;
        fn pam_strerror(pamh: *mut c_void, errnum: c_int) -> *const c_char;
        fn pam_end(pamh: *mut c_void, status: c_int) -> c_int;
    }

    extern "C" {
        fn calloc(n: usize, size: usize) -> *mut c_void;
        fn free(p: *mut c_void);
    }

    /// Nobody answers prompts (no password here): every message gets an
    /// empty answer; modules that need one fail, as they should.
    extern "C" fn converse(
        num_msg: c_int,
        msg: *mut *const PamMessage,
        resp: *mut *mut PamResponse,
        _appdata: *mut c_void,
    ) -> c_int {
        if num_msg <= 0 || msg.is_null() || resp.is_null() {
            return PAM_CONV_ERR;
        }
        unsafe {
            let out =
                calloc(num_msg as usize, std::mem::size_of::<PamResponse>()) as *mut PamResponse;
            if out.is_null() {
                return PAM_BUF_ERR;
            }
            for i in 0..num_msg as usize {
                let m = *msg.add(i);
                if !m.is_null() && !(*m).msg.is_null() {
                    eprintln!(
                        "desktop-session: PAM: {}",
                        CStr::from_ptr((*m).msg).to_string_lossy()
                    );
                }
            }
            *resp = out;
        }
        0
    }

    pub struct Handle {
        h: *mut c_void,
        // the conversation must outlive the handle
        _conv: Box<PamConv>,
        open: bool,
        last: c_int,
    }

    impl Handle {
        pub fn start(service: &str, user: &str) -> Result<Handle, String> {
            let s = CString::new(service).map_err(|e| e.to_string())?;
            let u = CString::new(user).map_err(|e| e.to_string())?;
            let conv = Box::new(PamConv {
                conv: converse,
                appdata_ptr: std::ptr::null_mut(),
            });
            let mut h: *mut c_void = std::ptr::null_mut();
            let rc = unsafe { pam_start(s.as_ptr(), u.as_ptr(), &*conv, &mut h) };
            if rc != PAM_SUCCESS || h.is_null() {
                return Err(format!("pam_start({service}) failed ({rc})"));
            }
            Ok(Handle {
                h,
                _conv: conv,
                open: false,
                last: PAM_SUCCESS,
            })
        }

        fn err(&self, what: &str, rc: c_int) -> String {
            let m = unsafe {
                let p = pam_strerror(self.h, rc);
                if p.is_null() {
                    String::new()
                } else {
                    CStr::from_ptr(p).to_string_lossy().into_owned()
                }
            };
            format!("{what}: {m} ({rc})")
        }

        pub fn putenv(&mut self, kv: &str) -> Result<(), String> {
            let c = CString::new(kv).map_err(|e| e.to_string())?;
            let rc = unsafe { pam_putenv(self.h, c.as_ptr()) };
            if rc != PAM_SUCCESS {
                return Err(self.err("pam_putenv", rc));
            }
            Ok(())
        }

        pub fn account(&mut self) -> Result<(), String> {
            let rc = unsafe { pam_acct_mgmt(self.h, 0) };
            self.last = rc;
            if rc != PAM_SUCCESS {
                return Err(self.err("account check", rc));
            }
            Ok(())
        }

        pub fn open_session(&mut self) -> Result<(), String> {
            let rc = unsafe { pam_open_session(self.h, 0) };
            self.last = rc;
            if rc != PAM_SUCCESS {
                return Err(self.err("pam_open_session", rc));
            }
            self.open = true;
            Ok(())
        }

        pub fn env(&self) -> Vec<String> {
            let mut v = Vec::new();
            unsafe {
                let list = pam_getenvlist(self.h);
                if list.is_null() {
                    return v;
                }
                let mut i = 0;
                loop {
                    let p = *list.add(i);
                    if p.is_null() {
                        break;
                    }
                    v.push(CStr::from_ptr(p).to_string_lossy().into_owned());
                    free(p as *mut c_void);
                    i += 1;
                }
                free(list as *mut c_void);
            }
            v
        }
    }

    impl Drop for Handle {
        fn drop(&mut self) {
            unsafe {
                if self.open {
                    let rc = pam_close_session(self.h, 0);
                    if rc != PAM_SUCCESS {
                        eprintln!("desktop-session: {}", self.err("pam_close_session", rc));
                    }
                }
                pam_end(self.h, self.last);
            }
        }
    }
}

/// Entry point of `horcrux-api desktop-session` (before any runtime is
/// started). Returns the exit code.
#[cfg(all(target_os = "linux", feature = "pam"))]
pub fn main(args: &[String]) -> i32 {
    match run(args) {
        Ok(code) => code,
        Err(e) => {
            eprintln!("desktop-session: {e}");
            1
        }
    }
}

#[cfg(not(all(target_os = "linux", feature = "pam")))]
pub fn main(_args: &[String]) -> i32 {
    eprintln!(
        "desktop-session: this horcrux-api was built without PAM support (cargo feature `pam`)"
    );
    1
}

#[cfg(all(target_os = "linux", feature = "pam"))]
fn run(args: &[String]) -> Result<i32, String> {
    use nix::sys::signal::{self, SigHandler, Signal};
    use nix::sys::wait::{waitpid, WaitPidFlag, WaitStatus};
    use nix::unistd::{Gid, Pid, Uid, User};
    use std::os::unix::process::CommandExt;
    use std::sync::atomic::{AtomicI32, Ordering};
    use std::time::{Duration, Instant};

    static STOP: AtomicI32 = AtomicI32::new(0);
    extern "C" fn on_signal(sig: i32) {
        STOP.store(sig, Ordering::SeqCst);
    }

    let a = parse(args)?;
    if !Uid::effective().is_root() {
        return Err("must run as root (the node starts it)".into());
    }
    let u = User::from_name(&a.user)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| format!("no account {:?}", a.user))?;
    if u.uid.is_root() {
        return Err("no headless desktop sessions for root".into());
    }
    let cname = std::ffi::CString::new(a.user.clone()).map_err(|e| e.to_string())?;
    let groups: Vec<Gid> = nix::unistd::getgrouplist(&cname, u.gid).map_err(|e| e.to_string())?;

    let mut pam = pam::Handle::start(&a.service, &a.user)?;
    for kv in [
        format!("XDG_SESSION_TYPE={}", a.session_type),
        "XDG_SESSION_CLASS=user".to_string(),
    ] {
        pam.putenv(&kv)?;
    }
    if let Ok(d) = std::env::var("HORCRUX_SESSION_DESKTOP") {
        pam.putenv(&format!("XDG_SESSION_DESKTOP={d}"))?;
    }
    pam.account()?;
    // pam_systemd/pam_elogind read these from the process environment too
    std::env::set_var("XDG_SESSION_TYPE", &a.session_type);
    std::env::set_var("XDG_SESSION_CLASS", "user");
    pam.open_session()?;
    let pam_env = pam.env();
    let horcrux: Vec<(String, String)> = std::env::vars()
        .filter(|(k, _)| k.starts_with("HORCRUX_"))
        .collect();
    let home = u.dir.display().to_string();
    let shell = u.shell.display().to_string();
    let env = environment(&a.user, &home, &shell, &a.session_type, &pam_env, &horcrux);

    for s in [Signal::SIGTERM, Signal::SIGINT, Signal::SIGHUP] {
        unsafe {
            signal::signal(s, SigHandler::Handler(on_signal)).map_err(|e| e.to_string())?;
        }
    }
    let (uid, gid) = (u.uid, u.gid);
    let mut cmd = std::process::Command::new(&a.command[0]);
    cmd.args(&a.command[1..])
        .env_clear()
        .envs(env)
        .current_dir(&u.dir)
        .stdin(std::process::Stdio::null())
        .process_group(0);
    unsafe {
        cmd.pre_exec(move || {
            nix::unistd::setgroups(&groups).map_err(std::io::Error::from)?;
            nix::unistd::setgid(gid).map_err(std::io::Error::from)?;
            nix::unistd::setuid(uid).map_err(std::io::Error::from)?;
            // the handlers above must not survive into the desktop
            for s in [Signal::SIGTERM, Signal::SIGINT, Signal::SIGHUP] {
                let _ = signal::signal(s, SigHandler::SigDfl);
            }
            Ok(())
        });
    }
    let child = cmd.spawn().map_err(|e| format!("{}: {e}", a.command[0]))?;
    let pid = Pid::from_raw(child.id() as i32);
    eprintln!(
        "desktop-session: {} session of {} started (pid {pid})",
        a.session_type, a.user
    );
    let mut asked: Option<Instant> = None;
    let code = loop {
        match waitpid(pid, Some(WaitPidFlag::WNOHANG)) {
            Ok(WaitStatus::Exited(_, c)) => break c,
            Ok(WaitStatus::Signaled(_, s, _)) => break 128 + s as i32,
            Ok(_) => {}
            Err(nix::errno::Errno::EINTR) => {}
            Err(e) => {
                eprintln!("desktop-session: wait: {e}");
                break 1;
            }
        }
        if STOP.load(Ordering::SeqCst) != 0 {
            match asked {
                None => {
                    let _ = signal::killpg(pid, Signal::SIGTERM);
                    asked = Some(Instant::now());
                }
                Some(t) if t.elapsed() > Duration::from_secs(10) => {
                    let _ = signal::killpg(pid, Signal::SIGKILL);
                }
                _ => {}
            }
        }
        std::thread::sleep(Duration::from_millis(200));
    };
    // the rest of the session (a compositor's helpers) goes with it
    let _ = signal::killpg(pid, Signal::SIGTERM);
    eprintln!("desktop-session: session of {} ended ({code})", a.user);
    drop(pam);
    Ok(code)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(s: &[&str]) -> Vec<String> {
        s.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn arguments() {
        let a = parse(&v(&[
            "--service",
            "horcrux-desktop",
            "--user",
            "alice",
            "--",
            "/usr/libexec/horcrux/horcrux-desktop-headless",
            "-x",
        ]))
        .unwrap();
        assert_eq!(a.service, "horcrux-desktop");
        assert_eq!(a.user, "alice");
        assert_eq!(a.session_type, "wayland");
        assert_eq!(
            a.command,
            v(&["/usr/libexec/horcrux/horcrux-desktop-headless", "-x"])
        );
        assert!(parse(&v(&["--service", "s", "--user", "alice"])).is_err());
        assert!(parse(&v(&["--service", "../x", "--user", "a", "--", "c"])).is_err());
        assert!(parse(&v(&["--service", "s", "--user", "../root", "--", "c"])).is_err());
        assert!(parse(&v(&[
            "--service",
            "s",
            "--user",
            "a",
            "--type",
            "tty",
            "--",
            "c"
        ]))
        .is_err());
        assert!(parse(&v(&["--bogus"])).is_err());
    }

    #[test]
    fn session_environment() {
        let env = environment(
            "alice",
            "/home/alice",
            "/bin/bash",
            "wayland",
            &v(&[
                "XDG_RUNTIME_DIR=/run/user/1000",
                "XDG_SESSION_ID=c3",
                "PATH=/x",
            ]),
            &[
                ("HORCRUX_AGENT_SOCKET".into(), "/run/user/1000/s".into()),
                ("LD_PRELOAD".into(), "/evil.so".into()),
            ],
        );
        let get = |k: &str| env.iter().find(|(x, _)| x == k).map(|(_, v)| v.as_str());
        assert_eq!(get("HOME"), Some("/home/alice"));
        assert_eq!(get("XDG_RUNTIME_DIR"), Some("/run/user/1000"));
        assert_eq!(get("XDG_SESSION_TYPE"), Some("wayland"));
        assert_eq!(get("PATH"), Some("/x"));
        assert_eq!(get("HORCRUX_AGENT_SOCKET"), Some("/run/user/1000/s"));
        assert_eq!(get("LD_PRELOAD"), None);
        assert_eq!(env.iter().filter(|(k, _)| k == "PATH").count(), 1);
    }
}
