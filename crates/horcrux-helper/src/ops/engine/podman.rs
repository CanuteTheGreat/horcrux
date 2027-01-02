//! Podman without a permanent service: the helper starts the API service when a call needs it.
//!
//! Before the helper owned the engine, the API ran the `podman` command line client, which needs no service. A host that never
//! enabled `podman.socket` must keep working after an update without a hand step. So, when no socket exists, the helper runs
//! `podman system service --time N unix://<dir>/podman.sock` itself:
//!
//! * `<run_dir>/horcrux-podman` is a directory of root (the helper's user), mode 0700, so nobody else reaches the socket;
//! * the service ends by itself after `podman_idle_secs` without a request; a later call starts it again;
//! * a stale socket file (service gone) is removed and replaced;
//! * one start at a time inside the process.
use super::{Ctx, OpError};
use std::os::unix::fs::{DirBuilderExt, FileTypeExt, MetadataExt, PermissionsExt};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

static START: Mutex<()> = Mutex::new(());

/// Socket of a running service of ours (started now if needed).
pub(super) fn service(ctx: &Ctx) -> Result<PathBuf, OpError> {
    let _g = START.lock().unwrap_or_else(|p| p.into_inner());
    let me = nix::unistd::geteuid().as_raw();
    let dir = ctx.policy.run_dir.join("horcrux-podman");
    match std::fs::symlink_metadata(&dir) {
        Ok(m) => {
            if !m.is_dir() || m.uid() != me {
                return Err(OpError::refused(format!(
                    "{} is not a directory of the helper's user; remove it",
                    dir.display()
                )));
            }
            if m.mode() & 0o077 != 0 {
                std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))
                    .map_err(|e| OpError::failed(format!("{}: {e}", dir.display())))?;
            }
        }
        Err(_) => std::fs::DirBuilder::new()
            .mode(0o700)
            .create(&dir)
            .map_err(|e| OpError::failed(format!("{}: {e}", dir.display())))?,
    }
    let sock = dir.join("podman.sock");
    if alive(&sock) {
        return Ok(sock);
    }
    if let Ok(m) = std::fs::symlink_metadata(&sock) {
        if m.file_type().is_socket() && m.uid() == me {
            let _ = std::fs::remove_file(&sock);
        } else {
            return Err(OpError::refused(format!(
                "{} is not the helper's socket; remove it",
                sock.display()
            )));
        }
    }
    let log = dir.join("service.log");
    let errf = std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .mode_0600()
        .open(&log)
        .map_err(|e| OpError::failed(format!("{}: {e}", log.display())))?;
    let idle = ctx.policy.engine.podman_idle_secs.to_string();
    let addr = format!("unix://{}", sock.display());
    // Under systemd the service is a transient unit of the system manager: the helper's own unit is sandboxed (capability bounding
    // set, read-only /usr and /etc, private /tmp) and containers must not inherit that. KillMode=process as podman.service has.
    let systemd = ctx.policy.engine.podman_program.is_none()
        && Path::new("/run/systemd/system").is_dir()
        && which("systemd-run").is_some();
    let mut child = if systemd {
        let prog = which("podman").ok_or_else(not_installed)?;
        let out = Command::new("systemd-run")
            .args([
                "--quiet",
                "--collect",
                "--unit=horcrux-podman-service",
                "--description=Horcrux on-demand Podman API service",
                "--property=KillMode=process",
                "--property=Delegate=yes",
            ])
            .arg(&prog)
            .args(["system", "service", "--time"])
            .arg(&idle)
            .arg(&addr)
            .env_remove("CONTAINER_HOST")
            .stdin(Stdio::null())
            .output()
            .map_err(|e| OpError::failed(format!("systemd-run: {e}")))?;
        let err = String::from_utf8_lossy(&out.stderr);
        // a unit that is already starting is fine: wait for its socket
        if !out.status.success() && !err.contains("already") {
            return Err(OpError::failed(format!(
                "no podman socket on this host and systemd-run could not start the service: {}",
                err.trim()
            )));
        }
        None
    } else {
        let prog = ctx
            .policy
            .engine
            .podman_program
            .clone()
            .or_else(|| which("podman"))
            .ok_or_else(not_installed)?;
        Some(
            Command::new(&prog)
                .args(["system", "service", "--time"])
                .arg(&idle)
                .arg(&addr)
                .env_remove("CONTAINER_HOST")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(errf)
                .process_group(0)
                .spawn()
                .map_err(|e| OpError::failed(format!("podman system service: {e}")))?,
        )
    };
    let t0 = Instant::now();
    loop {
        if alive(&sock) {
            // reap it when it ends by itself
            if let Some(mut c) = child {
                std::thread::spawn(move || {
                    let _ = c.wait();
                });
            }
            return Ok(sock);
        }
        let gone = child.as_mut().and_then(|c| c.try_wait().ok().flatten());
        if gone.is_some() || t0.elapsed() > Duration::from_secs(20) {
            if let (None, Some(c)) = (gone, child.as_mut()) {
                let _ = c.kill();
                let _ = c.wait();
            }
            let tail = std::fs::read_to_string(&log).unwrap_or_default();
            let tail: String = tail
                .chars()
                .rev()
                .take(300)
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect();
            return Err(OpError::failed(format!(
                "no podman socket on this host and `podman system service` did not come up: {}",
                tail.trim()
            )));
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn not_installed() -> OpError {
    OpError::failed(
        "no podman socket on this host and no `podman` program was found: install podman (or start a Podman service)",
    )
}

/// A program in the helper's PATH (absolute path).
fn which(name: &str) -> Option<PathBuf> {
    std::env::var_os("PATH")
        .into_iter()
        .flat_map(|p| std::env::split_paths(&p).collect::<Vec<_>>())
        .chain(["/usr/bin", "/bin", "/usr/sbin", "/sbin", "/usr/local/bin"].map(PathBuf::from))
        .map(|d| d.join(name))
        .find(|p| p.is_file() && std::fs::metadata(p).is_ok_and(|m| m.mode() & 0o111 != 0))
}

fn alive(sock: &Path) -> bool {
    std::fs::symlink_metadata(sock).is_ok_and(|m| m.file_type().is_socket())
        && horcrux_common::runtime_socket::request(
            sock,
            "GET",
            "/_ping",
            None,
            Duration::from_secs(3),
            4096,
        )
        .is_ok()
}

trait Mode0600 {
    fn mode_0600(&mut self) -> &mut Self;
}
impl Mode0600 for std::fs::OpenOptions {
    fn mode_0600(&mut self) -> &mut Self {
        std::os::unix::fs::OpenOptionsExt::mode(self, 0o600)
    }
}
