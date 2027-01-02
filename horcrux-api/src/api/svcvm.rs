//! `/api/occlumency/svcvm`: the USB and audio service VMs (docs/OCCLUMENCY-USB-AUDIO.md). What is plugged in, the prompts waiting for the owner,
//! allow / deny, storage to ONE chosen domain, and who may play sound.
//!
//! Gated like the net VM: a host with no `/etc/horcrux/occlumency/svcvm.toml` answers 424 `svcvm_not_configured` and changes nothing. The decisions are the
//! HOST's (state store with an audit log); the API never talks to either VM.
//! RBAC: `occlumency` is an area rule in privileges.rs (read: Sys.Audit, change: Sys.Modify on `/`).
use crate::error::ApiError;
use crate::AppState;
use axum::{
    extract::Path as UrlPath,
    routing::{delete, get, post, put},
    Json, Router,
};
use horcrux_netvm::status::RUN_DIR;
use horcrux_svcvm::config::{Config, CONFIG_PATH};
use horcrux_svcvm::{ops, store::Store};
use serde::Deserialize;
use serde_json::{json, Value};
use std::path::Path;
use std::sync::Arc;

pub fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/occlumency/svcvm", get(show))
        .route("/api/occlumency/svcvm/restart", post(restart))
        .route("/api/occlumency/svcvm/usb/pending/:id/allow", post(allow))
        .route("/api/occlumency/svcvm/usb/pending/:id/deny", post(deny))
        .route("/api/occlumency/svcvm/usb/devices/:key", delete(forget))
        .route(
            "/api/occlumency/svcvm/usb/devices/:key/revoke",
            post(revoke),
        )
        .route("/api/occlumency/svcvm/audio/:domain", put(set_audio))
        .route("/api/occlumency/svcvm/usb/forward", post(forward))
        .route(
            "/api/occlumency/svcvm/usb/forwards/:ask/answer",
            post(forward_answer),
        )
        .route(
            "/api/occlumency/svcvm/usb/forwards/:key",
            delete(forward_stop),
        )
        .route("/api/occlumency/svcvm/mic/:domain/stop", post(mic_stop))
}

fn config() -> Result<Config, ApiError> {
    match Config::load(CONFIG_PATH) {
        Ok(Some(c)) if c.any_enabled() => Ok(c),
        Ok(_) => Err(ApiError::NotAvailable {
            reason: "svcvm_not_configured",
            message:
                "this host has no USB or audio VM configured (the Occlumency device VMs are opt-in)"
                    .into(),
            hint: "horcrux svcvm setup --usb <claimed controller> --audio <claimed sound function>"
                .into(),
        }),
        Err(e) => Err(ApiError::Internal(format!("svcvm.toml: {e}"))),
    }
}
fn bad(e: String) -> ApiError {
    ApiError::BadRequest(e)
}
fn who() -> &'static str {
    "api"
}

async fn show() -> Result<Json<Value>, ApiError> {
    let c = config()?;
    let v = ops::overview(&Store::system(), Path::new(RUN_DIR), Some(&c))
        .map_err(ApiError::Internal)?;
    Ok(Json(v))
}

#[derive(Deserialize, Default)]
struct AllowBody {
    #[serde(default)]
    domain: Option<String>,
    #[serde(default)]
    read_only: bool,
}
async fn allow(
    UrlPath(id): UrlPath<String>,
    body: Option<Json<AllowBody>>,
) -> Result<Json<Value>, ApiError> {
    config()?;
    let b = body.map(|j| j.0).unwrap_or_default();
    let key = ops::approve(
        &Store::system(),
        Path::new(RUN_DIR),
        who(),
        &id,
        b.domain.as_deref(),
        b.read_only,
    )
    .map_err(bad)?;
    Ok(Json(json!({"allowed": key})))
}
async fn deny(UrlPath(id): UrlPath<String>) -> Result<Json<Value>, ApiError> {
    config()?;
    let key = ops::deny(&Store::system(), who(), &id).map_err(bad)?;
    Ok(Json(json!({"denied": key})))
}
async fn forget(UrlPath(key): UrlPath<String>) -> Result<Json<Value>, ApiError> {
    config()?;
    ops::forget(&Store::system(), who(), &key).map_err(ApiError::NotFound)?;
    Ok(Json(json!({"forgotten": key})))
}
async fn revoke(UrlPath(key): UrlPath<String>) -> Result<Json<Value>, ApiError> {
    config()?;
    ops::revoke(&Store::system(), who(), &key).map_err(ApiError::NotFound)?;
    Ok(Json(json!({"revoked": key})))
}

#[derive(Deserialize)]
struct AudioBody {
    #[serde(default)]
    play: Option<bool>,
    #[serde(default)]
    capture: bool,
}
async fn set_audio(
    UrlPath(domain): UrlPath<String>,
    Json(b): Json<AudioBody>,
) -> Result<Json<Value>, ApiError> {
    config()?;
    let store = Store::system();
    let cur = ops::overview(&store, Path::new(RUN_DIR), None).map_err(ApiError::Internal)?;
    let was = cur["audio"]["domains"]
        .as_array()
        .and_then(|a| a.iter().find(|r| r["domain"] == domain.as_str()))
        .map(|r| r["play"] == true)
        .unwrap_or(false);
    ops::set_audio(
        &store,
        Path::new(RUN_DIR),
        who(),
        &domain,
        b.play.unwrap_or(was),
        b.capture,
    )
    .map_err(bad)?;
    Ok(Json(
        json!({"domain": domain, "play": b.play.unwrap_or(was), "capture": false}),
    ))
}

#[derive(Deserialize)]
struct ForwardBody {
    key: String,
    domain: String,
}
/// Send one plugged-in device to ONE domain. The policy decides (allow, deny, or a question the page shows). The daemon answers within 15 s.
async fn forward(Json(b): Json<ForwardBody>) -> Result<Json<Value>, ApiError> {
    config()?;
    let msg = tokio::task::spawn_blocking(move || {
        ops::forward(
            &Store::system(),
            Path::new(RUN_DIR),
            who(),
            &b.key,
            &b.domain,
            false,
        )
    })
    .await
    .map_err(|e| ApiError::Internal(e.to_string()))?
    .map_err(bad)?;
    Ok(Json(json!({"message": msg})))
}
#[derive(Deserialize)]
struct AnswerBody {
    yes: bool,
}
async fn forward_answer(
    UrlPath(ask): UrlPath<String>,
    Json(b): Json<AnswerBody>,
) -> Result<Json<Value>, ApiError> {
    config()?;
    let msg = tokio::task::spawn_blocking(move || {
        ops::forward_answer(&Store::system(), Path::new(RUN_DIR), who(), &ask, b.yes)
    })
    .await
    .map_err(|e| ApiError::Internal(e.to_string()))?
    .map_err(bad)?;
    Ok(Json(json!({"message": msg})))
}
async fn forward_stop(UrlPath(key): UrlPath<String>) -> Result<Json<Value>, ApiError> {
    config()?;
    let msg = tokio::task::spawn_blocking(move || {
        ops::forward_stop(&Store::system(), Path::new(RUN_DIR), who(), &key)
    })
    .await
    .map_err(|e| ApiError::Internal(e.to_string()))?
    .map_err(ApiError::NotFound)?;
    Ok(Json(json!({"message": msg})))
}

async fn mic_stop(UrlPath(domain): UrlPath<String>) -> Result<Json<Value>, ApiError> {
    config()?;
    let msg = tokio::task::spawn_blocking(move || {
        ops::mic_stop(&Store::system(), Path::new(RUN_DIR), who(), &domain)
    })
    .await
    .map_err(|e| ApiError::Internal(e.to_string()))?
    .map_err(ApiError::NotFound)?;
    Ok(Json(json!({"message": msg})))
}

async fn restart() -> Result<Json<Value>, ApiError> {
    config()?;
    let pid: i32 =
        std::fs::read_to_string(Path::new(RUN_DIR).join(horcrux_svcvm::config::SUPERVISOR_PID))
            .ok()
            .and_then(|s| s.trim().parse().ok())
            .ok_or_else(|| ApiError::NotAvailable {
                reason: "svcvm_supervisor_down",
                message: "the USB/audio VM supervisor (horcrux-svcvm) is not running".into(),
                hint: "start the horcrux-svcvm service".into(),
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

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_host_without_svcvm_toml_answers_424_everywhere_and_changes_nothing() {
        // CI hosts have no /etc/horcrux/occlumency/svcvm.toml
        if std::path::Path::new(CONFIG_PATH).exists() {
            return;
        }
        assert!(matches!(
            show().await,
            Err(ApiError::NotAvailable {
                reason: "svcvm_not_configured",
                ..
            })
        ));
        assert!(matches!(
            deny(UrlPath("p1".into())).await,
            Err(ApiError::NotAvailable { .. })
        ));
        assert!(matches!(
            allow(UrlPath("p1".into()), None).await,
            Err(ApiError::NotAvailable { .. })
        ));
        assert!(matches!(
            set_audio(
                UrlPath("d".into()),
                Json(AudioBody {
                    play: Some(true),
                    capture: false
                })
            )
            .await,
            Err(ApiError::NotAvailable { .. })
        ));
        assert!(matches!(
            forward(Json(ForwardBody {
                key: "a".into(),
                domain: "work".into()
            }))
            .await,
            Err(ApiError::NotAvailable { .. })
        ));
        assert!(matches!(
            forward_answer(UrlPath("u1".into()), Json(AnswerBody { yes: true })).await,
            Err(ApiError::NotAvailable { .. })
        ));
        assert!(matches!(
            forward_stop(UrlPath("k".into())).await,
            Err(ApiError::NotAvailable { .. })
        ));
        assert!(matches!(
            mic_stop(UrlPath("work".into())).await,
            Err(ApiError::NotAvailable { .. })
        ));
        assert!(matches!(
            restart().await,
            Err(ApiError::NotAvailable { .. })
        ));
        assert!(
            !std::path::Path::new(horcrux_svcvm::store::DIR).exists(),
            "nothing was written"
        );
    }
}
