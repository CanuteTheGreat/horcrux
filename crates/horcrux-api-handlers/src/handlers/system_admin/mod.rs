//! System administration (Proxmox "Node > System"): host name / time zone /
//! locale, network interfaces, DNS, NTP, health, services, logs, packages
//! (Portage on Gentoo, apt elsewhere) and diagnostics. Every route changes
//! or reads the real host; nothing is held in memory only.
//!
//! * `GET|POST /api/system/config`            hostname, domain, time zone, locale
//! * `GET /api/system/network/interfaces`, `POST .../interfaces/:name`
//! * `GET|POST /api/system/network/dns`       `/etc/resolv.conf`
//! * `GET|POST /api/system/time/ntp`          chrony / systemd-timesyncd / ntpd
//! * `GET /api/system/health`                 `/proc` + statvfs
//! * `GET /api/system/services`, `POST .../services/:name/:action`
//! * `GET|DELETE /api/system/logs`, `GET .../logs/export`
//! * `GET /api/system/packages`, `.../packages/search?q=`, install / remove /
//!   upgrade / upgrade-all / bulk-install / update (long ones run as tasks)
//! * `GET /api/system/reboot-required`       newer kernel installed than running, or updater-recorded reasons
//! * `GET|PUT /api/system/kernel-line`, `POST .../kernel-line/apply` (default | newest kernel line)
//! * `GET|PUT /api/system/updates/policy`, `GET .../updates/status` (track + updates policy: None / In-series / All)
//! * `GET /api/system/versions`               kernel, QEMU, Incus, LXC, OpenZFS, Ceph on this node
//! * `GET /api/system/boot-environments`, snapshot / pin / rollback / activate / destroy (ZFS boot environments)
//! * `GET /api/system/diagnostics`, `POST .../tests/:name`, `.../tests/run-all`,
//!   `GET .../report`
//!
//! Tests point `HORCRUX_SYSROOT` at a scratch tree to exercise the file
//! editing; the CI node e2e (tests/ha_failover_e2e.py) drives the commands
//! on real hosts.
use crate::AppState;
use axum::Router;
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub mod boot_environments;
pub mod diagnostics;
pub mod host;
pub mod kernel_line;
pub mod logs;
pub mod packages;
pub mod portage_tree;
pub mod reboot_required;
pub mod services;
pub mod update_policy;
pub mod versions;

pub fn routes(state: &Arc<AppState>) -> Router<Arc<AppState>> {
    Router::new()
        .merge(host::routes(state))
        .merge(services::routes())
        .merge(logs::routes())
        .merge(packages::routes())
        .merge(kernel_line::routes())
        .merge(update_policy::routes())
        .merge(versions::routes())
        .merge(boot_environments::routes())
        .merge(reboot_required::routes())
        .merge(diagnostics::routes())
}

/// Root the system files live under (`/` unless a test overrides it).
pub fn sysroot() -> PathBuf {
    std::env::var_os("HORCRUX_SYSROOT")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/"))
}

pub fn rooted(p: &str) -> PathBuf {
    sysroot().join(p.trim_start_matches('/'))
}

pub fn data_dir() -> PathBuf {
    PathBuf::from(std::env::var("HORCRUX_DATA_DIR").unwrap_or_else(|_| "/var/lib/horcrux".into()))
}

/// First `bin` found on PATH or in the sbin directories a service user's
/// PATH often lacks.
pub fn which(bin: &str) -> Option<PathBuf> {
    let path = std::env::var("PATH").unwrap_or_default();
    let extra = "/usr/local/sbin:/usr/sbin:/sbin:/usr/local/bin:/usr/bin:/bin";
    for dir in path.split(':').chain(extra.split(':')) {
        if dir.is_empty() {
            continue;
        }
        let p = Path::new(dir).join(bin);
        if p.is_file() {
            return Some(p);
        }
    }
    None
}

/// One typed operation of the privileged helper (in this process for a root API, over the socket for an unprivileged one), off the
/// async threads. The message is the helper's own text.
pub(crate) async fn helper(op: horcrux_helper::proto::Op) -> Result<serde_json::Value, String> {
    tokio::task::spawn_blocking(move || horcrux_helper::client::backend().call(op))
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())
}

/// The `stdout` text of a helper answer.
pub(crate) fn helper_text(v: &serde_json::Value) -> String {
    v["stdout"].as_str().unwrap_or_default().to_string()
}

/// Run a command to completion (60 s cap). Ok = stdout; Err = a message that
/// carries stderr.
pub async fn run(program: &str, args: &[&str]) -> Result<String, String> {
    run_secs(program, args, 60).await
}

pub async fn run_secs(program: &str, args: &[&str], secs: u64) -> Result<String, String> {
    let bin = which(program).ok_or_else(|| format!("{program} is not installed"))?;
    let child = tokio::process::Command::new(&bin)
        .args(args)
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true)
        .output();
    let out = tokio::time::timeout(std::time::Duration::from_secs(secs), child)
        .await
        .map_err(|_| format!("{program} timed out after {secs}s"))?
        .map_err(|e| format!("{program}: {e}"))?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).to_string())
    } else {
        let err = String::from_utf8_lossy(&out.stderr);
        let err = if err.trim().is_empty() {
            String::from_utf8_lossy(&out.stdout)
        } else {
            err
        };
        Err(format!("{program} {}: {}", args.join(" "), err.trim()))
    }
}

pub fn user_of(u: &Option<axum::Extension<crate::middleware::auth::AuthUser>>) -> String {
    u.as_ref()
        .map(|e| e.0.username.clone())
        .unwrap_or_else(|| "system".into())
}

/// Which init system runs this host.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Init {
    OpenRc,
    Systemd,
    None,
}

pub fn init_system() -> Init {
    if Path::new("/run/systemd/system").is_dir() && which("systemctl").is_some() {
        Init::Systemd
    } else if which("rc-service").is_some() && which("rc-status").is_some() {
        Init::OpenRc
    } else {
        Init::None
    }
}

/// Tests that point `HORCRUX_SYSROOT` somewhere share one process-wide env (also used by the tests of horcrux-api, in another crate:
/// not cfg(test), because this crate is compiled without it there).
pub static SYSROOT_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
