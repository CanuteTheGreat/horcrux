//! Run-time settings API (`horcrux_core::settings`).
//!
//! * `GET  /api/system/settings`            every key: value, default, source, who/when
//! * `PUT  /api/system/settings/:key`       `{"value": ...}` validate and store
//! * `DELETE /api/system/settings/:key`     back to the default
//! * `GET  /api/system/settings/history`    changes, newest first (`?key=`, `?limit=`)
//! * `POST /api/system/settings/:key/revert` `{"id": N}` undo history entry N
//!
//! Sys.Audit / Sys.Modify on `/system` (RBAC maps every `/api/system/*`).
use crate::error::ApiError;
use crate::AppState;
use axum::{
    extract::{Path, Query, State},
    routing::{get, post},
    Extension, Json, Router,
};
use serde::Deserialize;
use serde_json::{json, Value};
use std::sync::Arc;

pub fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/system/settings", get(list))
        .route("/api/system/settings/history", get(history))
        .route(
            "/api/system/settings/:key",
            get(one).put(put_one).delete(reset_one),
        )
        .route("/api/system/settings/:key/revert", post(revert))
}

type Who = Option<Extension<crate::middleware::auth::AuthUser>>;

fn who(u: Who) -> String {
    u.map(|Extension(u)| u.username)
        .unwrap_or_else(|| "unknown".into())
}

async fn list(State(s): State<Arc<AppState>>) -> Json<Value> {
    Json(json!({ "settings": s.settings.list(s.database.pool()).await }))
}

async fn one(
    State(s): State<Arc<AppState>>,
    Path(key): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let all = s.settings.list(s.database.pool()).await;
    all.into_iter()
        .find(|e| e.key == key)
        .map(|e| Json(json!(e)))
        .ok_or_else(|| ApiError::NotFound(format!("setting {key}")))
}

#[derive(Deserialize)]
struct PutBody {
    value: Value,
}

async fn put_one(
    State(s): State<Arc<AppState>>,
    user: Who,
    Path(key): Path<String>,
    Json(b): Json<PutBody>,
) -> Result<Json<Value>, ApiError> {
    s.settings
        .set(s.database.pool(), &key, Some(&b.value), &who(user), "set")
        .await
        .map_err(ApiError::ValidationError)?;
    one(State(s), Path(key)).await
}

async fn reset_one(
    State(s): State<Arc<AppState>>,
    user: Who,
    Path(key): Path<String>,
) -> Result<Json<Value>, ApiError> {
    s.settings
        .set(
            s.database.pool(),
            &key,
            None,
            &who(user),
            "reset to default",
        )
        .await
        .map_err(ApiError::ValidationError)?;
    one(State(s), Path(key)).await
}

#[derive(Deserialize)]
struct HistQuery {
    key: Option<String>,
    limit: Option<i64>,
}

async fn history(
    State(s): State<Arc<AppState>>,
    Query(q): Query<HistQuery>,
) -> Result<Json<Value>, ApiError> {
    let rows = s
        .settings
        .history(s.database.pool(), q.key.as_deref(), q.limit.unwrap_or(100))
        .await
        .map_err(ApiError::Internal)?;
    Ok(Json(json!({ "history": rows })))
}

#[derive(Deserialize)]
struct RevertBody {
    id: i64,
}

async fn revert(
    State(s): State<Arc<AppState>>,
    user: Who,
    Path(key): Path<String>,
    Json(b): Json<RevertBody>,
) -> Result<Json<Value>, ApiError> {
    s.settings
        .revert(s.database.pool(), &key, b.id, &who(user))
        .await
        .map_err(ApiError::ValidationError)?;
    one(State(s), Path(key)).await
}
