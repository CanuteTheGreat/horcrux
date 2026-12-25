//! `GET /api/vms/:id/isolation`: whether the VM's QEMU runs as an account of
//! its own under seccomp, and if not, why not.
//!
//! The answer describes the VM's last start. A VM that has not been fully
//! started since the node was upgraded still runs as before and says so.
//! Read access is the VM's audit right (any `/api/vms/:id/<other>` read).
use crate::error::ApiError;
use crate::AppState;
use axum::{
    extract::{Path, State},
    routing::get,
    Json, Router,
};
use serde_json::{json, Value};
use std::sync::Arc;

pub fn routes() -> Router<Arc<AppState>> {
    Router::new().route("/api/vms/:id/isolation", get(isolation))
}

async fn isolation(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    state.vm_manager.get_vm(&id).await?;
    Ok(Json(report(&id)))
}

#[cfg(feature = "qemu")]
fn report(id: &str) -> Value {
    use horcrux_vm::vm::isolation;
    match isolation::status(id) {
        Some(s) => json!({"isolated": s.isolated, "reason": s.reason, "uid": s.uid,
                          "sandbox": s.isolated.then_some(isolation::SANDBOX),
                          "vhost_net": vhost(id)}),
        None => json!({"isolated": false,
                       "reason": "not started since the node was upgraded: it keeps running as before until its next full start",
                       "vhost_net": vhost(id)}),
    }
}

/// CVE-2026-137688: null = the last start used no vhost-net; otherwise the
/// warning (the VM's network uses vhost-net on a QEMU without the fix).
#[cfg(feature = "qemu")]
fn vhost(id: &str) -> Value {
    match horcrux_vm::vm::vhost_guard::status(id) {
        Some(w) => json!({"warning": w.message, "options": w.options, "qemu": w.qemu_version}),
        None => Value::Null,
    }
}

#[cfg(not(feature = "qemu"))]
fn report(_id: &str) -> Value {
    json!({"isolated": false, "reason": "not a QEMU build"})
}

/// The manager's own secrets (database, TLS key) are closed to every account
/// but root's, so the unprivileged account of a VM cannot read them even if
/// its QEMU is taken over. Best effort: a failure is logged, never fatal.
pub fn harden_manager_files(cfg: &horcrux_core::config::HorcruxConfig) {
    use std::os::unix::fs::PermissionsExt;
    let mut files: Vec<std::path::PathBuf> = vec![cfg.tls.key_path.clone()];
    if let Some(p) = cfg
        .database
        .url
        .strip_prefix("sqlite://")
        .or_else(|| cfg.database.url.strip_prefix("sqlite:"))
    {
        let p = p.split('?').next().unwrap_or("");
        for suffix in ["", "-wal", "-shm", "-journal"] {
            files.push(std::path::PathBuf::from(format!("{p}{suffix}")));
        }
    }
    for f in files {
        let Ok(m) = std::fs::metadata(&f) else {
            continue;
        };
        let mode = m.permissions().mode() & 0o7777;
        if m.is_file() && mode & 0o007 != 0 {
            if let Err(e) =
                std::fs::set_permissions(&f, std::fs::Permissions::from_mode(mode & !0o007))
            {
                tracing::warn!("cannot restrict {}: {e}", f.display());
            }
        }
    }
}
