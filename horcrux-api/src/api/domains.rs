//! Occlumency domains: VMs cloned from read-only templates with a host-signed trust label.
//! Design: docs/design/occlumency-and-patronus-vm.md section 4; user docs: docs/DOMAINS.md.
use crate::db::config_store::ConfigStore;
use crate::domain::{self, guard, Key, Service};
use crate::error::ApiError;
use crate::AppState;
use axum::{
    extract::{Path, Request, State},
    http::Method,
    middleware::Next,
    response::{IntoResponse, Response},
    routing::{get, post},
    Extension, Json, Router,
};
use horcrux_common::domain::*;
use std::path::PathBuf;
use std::sync::Arc;

/// The optional body of start and disable-encryption: empty is fine, a malformed one is refused (it used to be dropped silently,
/// which would then ask for a passphrase the caller had in fact sent).
fn start_body(body: &[u8]) -> Result<Option<String>, ApiError> {
    if body.iter().all(u8::is_ascii_whitespace) {
        return Ok(None);
    }
    serde_json::from_slice::<StartDomain>(body)
        .map(|b| b.passphrase)
        .map_err(|e| ApiError::ValidationError(format!("body: {e}")))
}

fn dir(state: &AppState) -> PathBuf {
    state.config.paths.vm_storage.join("domains")
}

fn store(state: &AppState) -> ConfigStore {
    ConfigStore::new(&state.database)
}

/// A service for a changing call. Creates the label key on first use.
fn writer<'a>(state: &'a AppState) -> Result<Service<'a>, ApiError> {
    let d = dir(state);
    let key = Key::load_or_create(&d.join("label.key"))?;
    Ok(Service::new(&state.vm_manager, store(state), d, key))
}

/// A service for reading; `None` on a host with no domain (nothing is created for a read).
async fn reader<'a>(state: &'a AppState) -> Result<Option<Service<'a>>, ApiError> {
    if domain::list(&store(state)).await?.is_empty() {
        return Ok(None);
    }
    Ok(Some(writer(state)?))
}

pub fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/domains", get(list).post(create))
        .route("/api/domains/settings", get(get_settings).put(put_settings))
        .route(
            "/api/domains/templates",
            get(list_templates).post(add_template),
        )
        .route("/api/domains/templates/:name/update", post(update_template))
        .route("/api/domains/:id", get(show).delete(remove))
        .route("/api/domains/:id/start", post(start))
        .route("/api/domains/:id/stop", post(stop))
        .route(
            "/api/domains/:id/home-encryption",
            get(home_info).post(home_enable),
        )
        .route(
            "/api/domains/:id/home-encryption/disable",
            post(home_disable),
        )
        .route("/api/domains/:id/home-encryption/key", get(home_key))
        .route("/api/domains/:id/label", get(get_label).put(put_label))
}

async fn list(State(state): State<Arc<AppState>>) -> Result<Json<Vec<DomainView>>, ApiError> {
    Ok(Json(match reader(&state).await? {
        Some(s) => s.views().await?,
        None => vec![],
    }))
}

async fn show(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<Json<DomainView>, ApiError> {
    let s = reader(&state)
        .await?
        .ok_or_else(|| ApiError::NotFound(format!("domain {id}")))?;
    s.views()
        .await?
        .into_iter()
        .find(|v| v.domain.id == id)
        .map(Json)
        .ok_or_else(|| ApiError::NotFound(format!("domain {id}")))
}

type Who = Option<Extension<crate::middleware::auth::AuthUser>>;

/// The audit trail of domains: WHO did WHAT to WHICH domain, by its random id and class. The name the user chose is never
/// written here (for a disposable domain it is not even stored; docs/DOMAINS.md says what else remains in the logs).
async fn audit(
    state: &AppState,
    who: &Who,
    kind: crate::audit::AuditEventType,
    id: &str,
    action: &str,
    class: Option<Class>,
    ok: bool,
) {
    state
        .audit_logger
        .log(crate::audit::AuditEvent {
            timestamp: chrono::Utc::now(),
            event_type: kind,
            severity: crate::audit::AuditSeverity::Info,
            user: who.as_ref().map(|Extension(u)| u.username.clone()),
            source_ip: None,
            resource: Some(id.to_string()),
            action: action.to_string(),
            result: if ok {
                crate::audit::AuditResult::Success
            } else {
                crate::audit::AuditResult::Failure
            },
            details: class.map(|c| format!("class {}", c.as_str())),
            session_id: None,
        })
        .await;
}

async fn class_of(state: &AppState, id: &str) -> Option<Class> {
    domain::load(&store(state), id)
        .await
        .ok()
        .flatten()
        .map(|d| d.class)
}

async fn create(
    State(state): State<Arc<AppState>>,
    who: Who,
    Json(req): Json<CreateDomain>,
) -> Result<Json<Domain>, ApiError> {
    let d = writer(&state)?.create(req).await?;
    audit(
        &state,
        &who,
        crate::audit::AuditEventType::VmCreated,
        &d.id,
        "domain created",
        Some(d.class),
        true,
    )
    .await;
    Ok(Json(d))
}

async fn remove(
    State(state): State<Arc<AppState>>,
    who: Who,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let class = class_of(&state, &id).await;
    let r = writer(&state)?.delete(&id).await;
    audit(
        &state,
        &who,
        crate::audit::AuditEventType::VmDeleted,
        &id,
        "domain deleted",
        class,
        r.is_ok(),
    )
    .await;
    r?;
    Ok(Json(serde_json::json!({ "deleted": id })))
}

async fn start(
    State(state): State<Arc<AppState>>,
    who: Who,
    Path(id): Path<String>,
    body: axum::body::Bytes,
) -> Result<Json<Domain>, ApiError> {
    let passphrase = start_body(&body)?;
    // Finish even when the browser gives up while QEMU starts.
    tokio::spawn(async move {
        let r = writer(&state)?
            .start_with(&id, passphrase.as_deref())
            .await
            .map_err(ApiError::from);
        let class = r.as_ref().ok().map(|d| d.class);
        audit(
            &state,
            &who,
            crate::audit::AuditEventType::VmStarted,
            &id,
            "domain started",
            class,
            r.is_ok(),
        )
        .await;
        r
    })
    .await
    .map_err(|e| ApiError::Internal(e.to_string()))?
    .map(Json)
}

async fn stop(
    State(state): State<Arc<AppState>>,
    who: Who,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    tokio::spawn(async move {
        let class = class_of(&state, &id).await;
        let r = writer(&state)?.stop(&id).await;
        audit(
            &state,
            &who,
            crate::audit::AuditEventType::VmStopped,
            &id,
            "domain stopped",
            class,
            r.is_ok(),
        )
        .await;
        r?;
        Ok::<_, ApiError>(Json(serde_json::json!({ "stopped": id })))
    })
    .await
    .map_err(|e| ApiError::Internal(e.to_string()))?
}

async fn get_label(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<Json<SignedLabel>, ApiError> {
    domain::label_for_viewer(&store(&state), &id)
        .await?
        .map(Json)
        .ok_or_else(|| ApiError::NotFound(format!("domain {id}")))
}

async fn put_label(
    State(state): State<Arc<AppState>>,
    who: Who,
    Path(id): Path<String>,
    Json(req): Json<SetLabel>,
) -> Result<Json<Domain>, ApiError> {
    let d = writer(&state)?.set_label(&id, req).await?;
    audit(
        &state,
        &who,
        crate::audit::AuditEventType::VmConfigChanged,
        &id,
        "domain label changed",
        Some(d.class),
        true,
    )
    .await;
    Ok(Json(d))
}

async fn get_settings(State(state): State<Arc<AppState>>) -> Result<Json<Settings>, ApiError> {
    Ok(Json(domain::settings(&store(&state)).await?))
}

async fn put_settings(
    State(state): State<Arc<AppState>>,
    Json(cfg): Json<Settings>,
) -> Result<Json<Settings>, ApiError> {
    if cfg.backend == Backend::Zfs {
        match cfg.dataset.as_deref() {
            Some(d) if domain::backend::valid_dataset(d) => {}
            _ => {
                return Err(ApiError::ValidationError(
                    "the ZFS backend needs a valid parent `dataset`, e.g. rpool/horcrux".into(),
                ))
            }
        }
    } else if cfg.dataset.is_some() {
        return Err(ApiError::ValidationError(
            "`dataset` only applies to the zfs backend".into(),
        ));
    }
    store(&state).put(SETTINGS_KIND, "node", &cfg).await?;
    Ok(Json(cfg))
}

async fn list_templates(
    State(state): State<Arc<AppState>>,
) -> Result<Json<Vec<Template>>, ApiError> {
    Ok(Json(domain::templates(&store(&state)).await?))
}

async fn add_template(
    State(state): State<Arc<AppState>>,
    Json(req): Json<TemplateSource>,
) -> Result<Json<Template>, ApiError> {
    Ok(Json(writer(&state)?.add_template(req).await?))
}

async fn update_template(
    State(state): State<Arc<AppState>>,
    Path(name): Path<String>,
    Json(req): Json<TemplateUpdate>,
) -> Result<Json<Template>, ApiError> {
    Ok(Json(writer(&state)?.update_template(&name, req).await?))
}

/// Startup: nothing happens on a host without domains.
pub async fn startup(state: &AppState) {
    match domain::init(&state.vm_manager, store(state), dir(state)).await {
        Ok(gone) if !gone.is_empty() => {
            tracing::info!(
                "domains: removed {} leftover item(s) at startup: {}",
                gone.len(),
                gone.join(", ")
            )
        }
        Ok(_) => {}
        Err(e) => tracing::warn!("domains startup: {e}"),
    }
}

/// VM routes must not bypass the domain lifecycle: no start (the root would
/// not be rebuilt), no delete, no hardware or disk edit of a domain's VM.
/// Stop, reboot and the console stay.
pub async fn protect(
    State(state): State<Arc<AppState>>,
    params: Option<Path<std::collections::HashMap<String, String>>>,
    request: Request,
    next: Next,
) -> Response {
    if !guard::any() {
        return next.run(request).await;
    }
    let uri = request.uri().path().to_owned();
    let method = request.method().clone();
    let Some(Path(params)) = params else {
        return next.run(request).await;
    };
    let Some(id) = params.get("id").or_else(|| params.get("vm_id")) else {
        return next.run(request).await;
    };
    if !id.starts_with("dom") || method == Method::GET || method == Method::HEAD {
        return next.run(request).await;
    }
    let action = uri
        .strip_prefix("/api/vms/")
        .and_then(|r| r.split('/').nth(1))
        .unwrap_or("");
    let allowed = uri.starts_with("/api/console/")
        || uri.starts_with("/api/domains/")
        || ["stop", "shutdown", "reboot", "reset", "pause", "resume"].contains(&action);
    if allowed {
        return next.run(request).await;
    }
    match domain::load(&store(&state), id).await {
        Ok(Some(_)) => ApiError::Conflict(format!(
            "VM {id} belongs to a domain: change it through /api/domains/{id}"
        ))
        .into_response(),
        _ => next.run(request).await,
    }
}

async fn home_info(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<Json<HomeEncryptionInfo>, ApiError> {
    Ok(Json(writer(&state)?.home_encryption_info(&id).await?))
}

async fn home_enable(
    State(state): State<Arc<AppState>>,
    who: Who,
    Path(id): Path<String>,
    Json(req): Json<EnableHomeEncryption>,
) -> Result<Json<Domain>, ApiError> {
    // a conversion copies the whole volume: it finishes even when the browser gives up
    tokio::spawn(async move {
        let r = writer(&state)?.enable_home_encryption(&id, req).await;
        let class = r.as_ref().ok().map(|d| d.class);
        audit(
            &state,
            &who,
            crate::audit::AuditEventType::VmConfigChanged,
            &id,
            "domain home volume encrypted",
            class,
            r.is_ok(),
        )
        .await;
        r.map(Json).map_err(ApiError::from)
    })
    .await
    .map_err(|e| ApiError::Internal(e.to_string()))?
}

async fn home_disable(
    State(state): State<Arc<AppState>>,
    who: Who,
    Path(id): Path<String>,
    body: axum::body::Bytes,
) -> Result<Json<Domain>, ApiError> {
    let passphrase = start_body(&body)?;
    tokio::spawn(async move {
        let r = writer(&state)?
            .disable_home_encryption(&id, passphrase.as_deref())
            .await;
        let class = r.as_ref().ok().map(|d| d.class);
        audit(
            &state,
            &who,
            crate::audit::AuditEventType::VmConfigChanged,
            &id,
            "domain home volume decrypted",
            class,
            r.is_ok(),
        )
        .await;
        r.map(Json).map_err(ApiError::from)
    })
    .await
    .map_err(|e| ApiError::Internal(e.to_string()))?
}

/// The host key of a `host-key` volume, for the owner's own copy. Audited; a `passphrase` volume has none to show.
async fn home_key(
    State(state): State<Arc<AppState>>,
    who: Who,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let key = writer(&state)?.home_key(&id).await;
    let class = class_of(&state, &id).await;
    audit(
        &state,
        &who,
        crate::audit::AuditEventType::VmConfigChanged,
        &id,
        "domain home key shown",
        class,
        key.is_ok(),
    )
    .await;
    Ok(Json(serde_json::json!({ "key": key? })))
}
