//! `/api/occlumency/netvm`: state of the net service VM, a restart, and the update proxy (docs/NETVM.md).
//!
//! Gated: a host with no `/etc/horcrux/occlumency/netvm.toml` answers 424 `not available` with the reason (the UI shows an empty state). The API never
//! starts, stops or configures the net VM by itself: it reads what the supervisor published under /run, and `restart` signals the supervisor.
//! RBAC: `occlumency` is an area rule in privileges.rs (read: Sys.Audit, change: Sys.Modify on `/`).
use crate::error::ApiError;
use crate::AppState;
use axum::{
    routing::{get, post},
    Json, Router,
};
use horcrux_netvm::config::{Config, CONFIG_PATH};
use horcrux_netvm::status;
use serde_json::{json, Value};
use std::path::Path;
use std::sync::Arc;

pub fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/occlumency/netvm", get(show))
        .route("/api/occlumency/netvm/restart", post(restart))
        .route("/api/occlumency/netvm/update", get(update_list))
        .route("/api/occlumency/netvm/update/check", post(update_check))
}

fn na(reason: &'static str, message: &str, hint: &str) -> ApiError {
    ApiError::NotAvailable {
        reason,
        message: message.into(),
        hint: hint.into(),
    }
}

fn config() -> Result<Config, ApiError> {
    match Config::load(CONFIG_PATH) {
        Ok(Some(c)) if c.netvm.enabled => Ok(c),
        Ok(_) => Err(na(
            "netvm_not_configured",
            "this host has no net VM configured (the Occlumency net role is opt-in)",
            "horcrux netvm setup --nic <claimed card>",
        )),
        Err(e) => Err(ApiError::Internal(format!("netvm.toml: {e}"))),
    }
}

async fn show() -> Result<Json<Value>, ApiError> {
    let c = config()?;
    let st = status::read_status(Path::new(status::RUN_DIR));
    let zones: Vec<Value> = c
        .netvm
        .zones
        .iter()
        .enumerate()
        .map(|(i, z)| {
            json!({"zone": z, "bridge": horcrux_netvm::zones::zone_bridge(z).ok(), "netvm_port": horcrux_netvm::zones::netvm_port(z).ok(),
                   "mac": horcrux_netvm::zones::netvm_mac(i + 1),
                   "ports": horcrux_netvm::zones::bridge_ports(&format!("hxz-{z}"))})
        })
        .collect();
    let spool = if c.update_proxy.enabled {
        json!({"enabled": true, "latest_verified": horcrux_netvm::bundle::latest_verified(&c.update_proxy.spool)})
    } else {
        json!({"enabled": false})
    };
    Ok(Json(
        json!({"status": st, "nics": c.netvm.nics, "zones": zones, "update_proxy": spool,
                   "isolation": "the net VM runs as an unprivileged account under seccomp (vm::isolation); it has no disk, no login and no secret"}),
    ))
}

async fn restart() -> Result<Json<Value>, ApiError> {
    config()?;
    let pid: i32 = std::fs::read_to_string(Path::new(status::RUN_DIR).join("netvmd.pid"))
        .ok()
        .and_then(|s| s.trim().parse().ok())
        .ok_or_else(|| {
            na(
                "netvm_supervisor_down",
                "the net VM supervisor (horcrux-netvm) is not running",
                "start the horcrux-netvm service",
            )
        })?;
    // SAFETY: kill(2) on the supervisor's pid from its own pidfile
    if unsafe { libc::kill(pid, libc::SIGUSR1) } != 0 {
        return Err(ApiError::Internal(format!(
            "cannot signal the supervisor: {}",
            std::io::Error::last_os_error()
        )));
    }
    Ok(Json(
        json!({"restart": "requested", "domains": "untouched"}),
    ))
}

async fn update_list() -> Result<Json<Value>, ApiError> {
    let c = config()?;
    if !c.update_proxy.enabled {
        return Err(na(
            "update_proxy_off",
            "the update proxy is not enabled in netvm.toml",
            "set [update_proxy] enabled = true",
        ));
    }
    let dir = c.update_proxy.spool.join("verified");
    let mut v: Vec<String> = std::fs::read_dir(&dir)
        .map(|d| {
            d.flatten()
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .collect()
        })
        .unwrap_or_default();
    v.sort();
    Ok(Json(
        json!({"verified": v, "note": "signature and every file hash were checked on the host before a bundle appears here"}),
    ))
}

async fn update_check() -> Result<Json<Value>, ApiError> {
    let c = config()?;
    if !c.update_proxy.enabled {
        return Err(na(
            "update_proxy_off",
            "the update proxy is not enabled in netvm.toml",
            "set [update_proxy] enabled = true",
        ));
    }
    let url = format!(
        "{}/bundle.hxub",
        c.update_proxy.upstream.trim_end_matches('/')
    );
    let before = horcrux_netvm::bundle::latest_verified(&c.update_proxy.spool);
    let spool = c.update_proxy.spool.clone();
    let ans = tokio::task::spawn_blocking(move || {
        horcrux_netvm::vsock::request_fetch(&url, std::time::Duration::from_secs(3600))
    })
    .await
    .map_err(|e| ApiError::Internal(e.to_string()))?
    .map_err(|e| ApiError::Internal(format!("the net VM did not answer: {e}")))?;
    let after = horcrux_netvm::bundle::latest_verified(&spool);
    Ok(Json(
        json!({"net_vm_answer": ans, "new_verified_bundle": (after != before).then_some(after)}),
    ))
}
