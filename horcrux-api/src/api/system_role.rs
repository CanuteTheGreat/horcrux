//! Host role (Occlumency) status and preflight, read only (docs/design/occlumency-and-patronus-vm.md, section 2).
//!
//! * `GET /api/system/role`: the configured role and its state, the devices claimed by vfio-pci, and the preflight
//!   checks with a go/no-go verdict. On a `server` host the checks are a *preview* ("what would the Occlumency role do on
//!   this machine"); `preview: true` says so.
//!
//! Nothing here changes the host: the role is applied at install time or with `horcrux role` on the console.
//! Sys.Audit on `/system` (RBAC maps every `/api/system/*`).
use crate::error::ApiError;
use crate::AppState;
use axum::{routing::get, Json, Router};
use horcrux_convert::plan::{self, Verdict};
use horcrux_convert::preflight::Check;
use horcrux_convert::probe::Probe;
use horcrux_convert::role::{self, Role, RoleConfig, RoleStatus};
use serde::Serialize;
use std::sync::Arc;

pub fn routes() -> Router<Arc<AppState>> {
    Router::new().route("/api/system/role", get(get_role))
}

#[derive(Serialize)]
pub struct RoleView {
    pub status: RoleStatus,
    pub verdict: Verdict,
    pub checks: Vec<Check>,
    /// The checks describe a role that is not configured (server host).
    pub preview: bool,
}

pub fn view_for(p: &Probe) -> Result<RoleView, String> {
    let status = role::status(p);
    let (cfg, preview) = match role::load_config(p) {
        Some(Ok(c)) if c.role == Role::Occlumency => (c, false),
        Some(Err(e)) => return Err(e),
        _ => (RoleConfig::occlumency("preview"), true),
    };
    let checks = role::preflight_checks(p, &cfg);
    Ok(RoleView {
        verdict: plan::verdict_of(&checks),
        status,
        checks,
        preview,
    })
}

async fn get_role() -> Result<Json<RoleView>, ApiError> {
    let v = tokio::task::spawn_blocking(|| view_for(&Probe::real()))
        .await
        .map_err(|e| ApiError::Internal(e.to_string()))?
        .map_err(|msg| ApiError::NotAvailable {
            reason: "role-config-invalid",
            message: msg,
            hint: "fix or remove /etc/horcrux/role.toml".into(),
        })?;
    Ok(Json(v))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn server_host_gets_a_preview() {
        let d = tempfile::tempdir().unwrap();
        let v = view_for(&Probe::new(d.path())).unwrap();
        assert!(v.preview);
        assert_eq!(v.status.state, "server");
        assert!(v.checks.iter().any(|c| c.id == "iommu.enabled"));
        assert_eq!(
            v.verdict,
            Verdict::NoGo,
            "an empty synthetic root has no IOMMU"
        );
    }

    #[test]
    fn configured_role_is_not_a_preview_and_bad_config_is_an_error() {
        let d = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(d.path().join("etc/horcrux")).unwrap();
        std::fs::write(
            d.path().join("etc/horcrux/role.toml"),
            "role = \"occlumency\"\n",
        )
        .unwrap();
        let v = view_for(&Probe::new(d.path())).unwrap();
        assert!(!v.preview);
        assert_eq!(v.status.state, "pending-apply");
        assert_eq!(v.status.isolation, "isolation: KVM, host kernel in TCB");
        std::fs::write(d.path().join("etc/horcrux/role.toml"), "role = 5\n").unwrap();
        assert!(view_for(&Probe::new(d.path())).is_err());
    }
}
