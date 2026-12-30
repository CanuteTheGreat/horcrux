//! Move an installed machine's guests to domains, and back (docs/MIGRATE-TO-OCCLUMENCY.md). The owner chooses it here or with
//! `horcrux role migrate`; a normal update never does.
//!
//! * `GET  /api/system/role/migrate`            the plain-words check (changes nothing) and where a migration stands
//! * `POST /api/system/role/migrate/start`      `{labels:[{guest,class}], keep_server:[id]}` adopt the guests (refused on NO-GO)
//! * `POST /api/system/role/migrate/back`       the way back
//! * `GET  /api/system/role/migrate/progress`   the engine's stage list of the newest run
//!
//! The work itself is done by the same engine the CLI uses: this module validates, then starts `horcrux role migrate ...` detached
//! (own session), so a restart of the API in the middle of a run does not stop it and a power cut is handled by `resume`.
//! Privileges: GET = Sys.Audit, POST = Sys.Modify (RBAC maps every `/api/system/*`).
use crate::error::ApiError;
use crate::AppState;
use axum::{
    routing::{get, post},
    Json, Router,
};
use horcrux_convert::migrate::{check, gather, manifest};
use horcrux_convert::plan::Verdict;
use horcrux_convert::probe::Probe;
use horcrux_convert::role::{self, RoleConfig};
use horcrux_convert::state;
use serde::{Deserialize, Serialize};
use std::sync::Arc;

pub fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/system/role/migrate", get(get_check))
        .route("/api/system/role/migrate/start", post(start))
        .route("/api/system/role/migrate/back", post(back))
        .route("/api/system/role/migrate/progress", get(progress))
}

#[derive(Serialize)]
pub struct MigrateView {
    pub report: check::MigrateReport,
    /// `none`, `prepared`, `adopted` or `back`
    pub phase: String,
    pub guests: Vec<manifest::MGuest>,
    /// A run is in progress right now (start, back or a resume after a power cut is waiting).
    pub active: Option<String>,
}

fn build(p: &Probe) -> Result<MigrateView, ApiError> {
    let inv = gather::from_db(
        p,
        std::path::Path::new(gather::DB_PATH),
        &gather::Runtimes::Host,
    )
    .map_err(|e| ApiError::NotAvailable {
        reason: "node-database-unreadable",
        message: e,
        hint: "the check reads the node database read-only".into(),
    })?;
    let cfg = RoleConfig::occlumency("api");
    let report = check::run(p, &inv, &cfg);
    let (phase, guests) = match manifest::load(p) {
        Some(Ok(m)) => (m.phase, m.guests),
        _ => ("none".into(), vec![]),
    };
    let active = state::find_active(&p.path(role::STATE_DIR))
        .ok()
        .flatten()
        .map(|s| s.id);
    Ok(MigrateView {
        report,
        phase,
        guests,
        active,
    })
}

async fn get_check() -> Result<Json<MigrateView>, ApiError> {
    let v = tokio::task::spawn_blocking(|| build(&Probe::real()))
        .await
        .map_err(|e| ApiError::Internal(e.to_string()))??;
    Ok(Json(v))
}

#[derive(Deserialize)]
pub struct Label {
    pub guest: String,
    pub class: String,
}

#[derive(Deserialize, Default)]
pub struct StartBody {
    #[serde(default)]
    pub labels: Vec<Label>,
    #[serde(default)]
    pub keep_server: Vec<String>,
}

/// The argv of `horcrux role migrate start`, built only from validated pieces (a guest id is always an existing guest, a class always from the fixed list).
pub fn start_args(
    inv: &horcrux_convert::migrate::inventory::Inventory,
    b: &StartBody,
) -> Result<Vec<String>, String> {
    let labels: Vec<String> = b
        .labels
        .iter()
        .map(|l| format!("{}={}", l.guest, l.class))
        .collect();
    manifest::choices(inv, &labels, &b.keep_server)?;
    let mut a: Vec<String> = ["role", "migrate", "start"].map(String::from).to_vec();
    for l in labels {
        a.push("--label".into());
        a.push(l);
    }
    for k in &b.keep_server {
        a.push("--keep-server".into());
        a.push(k.clone());
    }
    Ok(a)
}

/// Start `horcrux role migrate ...` detached, through the helper's `role_migrate` operation (it converts the host: root's work; the
/// helper's policy must allow it with `allow_role_migrate = true`). Its output goes to `/var/log/horcrux/migrate.log`.
fn spawn_cli(verb: horcrux_helper::proto::RoleMigrateVerb) -> Result<(), ApiError> {
    horcrux_helper::client::backend()
        .call(horcrux_helper::proto::Op::RoleMigrate { verb })
        .map(|_| ())
        .map_err(|e| ApiError::Internal(format!("cannot start the migration: {e}")))
}

/// The typed form of the choices of `start_args`.
fn start_verb(b: &StartBody) -> Result<horcrux_helper::proto::RoleMigrateVerb, ApiError> {
    use horcrux_helper::proto::{MigrateClass, MigrateGuest, MigrateLabel, RoleMigrateVerb};
    let bad = |e: horcrux_helper::proto::ProtoError| ApiError::ValidationError(e.to_string());
    let mut labels = Vec::new();
    for l in &b.labels {
        labels.push(MigrateLabel {
            guest: MigrateGuest::new(&l.guest).map_err(bad)?,
            class: MigrateClass::parse(&l.class).ok_or_else(|| {
                ApiError::ValidationError(format!(
                    "\"{}\" is not a class for an adopted guest (work, personal, vault, untrusted)",
                    l.class
                ))
            })?,
        });
    }
    let mut keep_server = Vec::new();
    for k in &b.keep_server {
        keep_server.push(MigrateGuest::new(k).map_err(bad)?);
    }
    Ok(RoleMigrateVerb::Start {
        labels,
        keep_server,
    })
}

async fn start(
    Json(b): Json<StartBody>,
) -> Result<(axum::http::StatusCode, Json<serde_json::Value>), ApiError> {
    let args = tokio::task::spawn_blocking(move || -> Result<Vec<String>, ApiError> {
        let p = Probe::real();
        let v = build(&p)?;
        if v.active.is_some() {
            return Err(ApiError::Conflict(
                "a migration run is already active; resume or roll it back first".into(),
            ));
        }
        if v.report.verdict == Verdict::NoGo {
            return Err(ApiError::Conflict(format!(
                "not possible: {}",
                v.report.headline
            )));
        }
        let inv = gather::from_db(
            &p,
            std::path::Path::new(gather::DB_PATH),
            &gather::Runtimes::Host,
        )
        .map_err(ApiError::Internal)?;
        let a = start_args(&inv, &b).map_err(ApiError::ValidationError)?;
        spawn_cli(start_verb(&b)?)?;
        Ok(a)
    })
    .await
    .map_err(|e| ApiError::Internal(e.to_string()))??;
    Ok((
        axum::http::StatusCode::ACCEPTED,
        Json(
            serde_json::json!({"started": true, "command": format!("horcrux {}", args.join(" "))}),
        ),
    ))
}

async fn back() -> Result<(axum::http::StatusCode, Json<serde_json::Value>), ApiError> {
    tokio::task::spawn_blocking(|| -> Result<(), ApiError> {
        let p = Probe::real();
        match manifest::load(&p) {
            Some(Ok(m)) if m.phase == "adopted" || m.phase == "prepared" => {}
            _ => {
                return Err(ApiError::Conflict(
                    "this machine is not migrated: there is nothing to go back from".into(),
                ))
            }
        }
        if state::find_active(&p.path(role::STATE_DIR))
            .ok()
            .flatten()
            .is_some()
        {
            return Err(ApiError::Conflict(
                "a migration run is already active; resume or roll it back first".into(),
            ));
        }
        spawn_cli(horcrux_helper::proto::RoleMigrateVerb::Back {})
    })
    .await
    .map_err(|e| ApiError::Internal(e.to_string()))??;
    Ok((
        axum::http::StatusCode::ACCEPTED,
        Json(serde_json::json!({"started": true})),
    ))
}

async fn progress() -> Result<Json<serde_json::Value>, ApiError> {
    let v = tokio::task::spawn_blocking(|| -> Result<serde_json::Value, ApiError> {
        let base = Probe::real().path(role::STATE_DIR);
        let mut newest: Option<state::State> = None;
        for e in std::fs::read_dir(&base).into_iter().flatten().flatten() {
            if let Ok(s) = state::load(&base, &e.file_name().to_string_lossy()) {
                if (s.from == "server" && s.to == "occlumency-adopt" || s.to == "server")
                    && newest.as_ref().is_none_or(|n| s.created >= n.created)
                {
                    newest = Some(s);
                }
            }
        }
        Ok(serde_json::to_value(newest).unwrap_or_default())
    })
    .await
    .map_err(|e| ApiError::Internal(e.to_string()))??;
    Ok(Json(v))
}

#[cfg(test)]
mod tests {
    use super::*;
    use horcrux_convert::migrate::inventory::*;

    fn inv() -> Inventory {
        Inventory {
            guests: vec![Guest {
                id: "100".into(),
                name: "web".into(),
                kind: GuestKind::Vm,
                runtime: "qemu".into(),
                running: false,
                nics: vec![],
                hostpci: vec![],
                usb: vec![],
                disks: vec![],
                snapshots: 0,
                host_ports: vec![],
                ha: false,
                memory_mb: 0,
            }],
            ..Inventory::default()
        }
    }

    #[test]
    fn start_args_only_from_validated_pieces() {
        let b = StartBody {
            labels: vec![Label {
                guest: "web".into(),
                class: "work".into(),
            }],
            keep_server: vec![],
        };
        assert_eq!(
            start_args(&inv(), &b).unwrap(),
            ["role", "migrate", "start", "--label", "web=work"]
        );
        for bad in [
            ("web", "trusted; rm -rf /"),
            ("nope", "work"),
            ("web", "disposable"),
        ] {
            let b = StartBody {
                labels: vec![Label {
                    guest: bad.0.into(),
                    class: bad.1.into(),
                }],
                keep_server: vec![],
            };
            assert!(start_args(&inv(), &b).is_err(), "{bad:?}");
        }
    }
}
