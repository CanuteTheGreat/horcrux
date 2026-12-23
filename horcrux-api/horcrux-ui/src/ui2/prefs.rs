//! Per-user preferences on the node (`GET/PUT /api/auth/me/prefs`): the `ui_v2` switch and later whatever a page wants to
//! remember per user. Shallow merge on the server, `null` deletes a key.

use crate::api;
use serde_json::{json, Value};

/// The stored preferences object (empty when nothing was stored).
pub async fn load() -> Result<Value, api::ApiError> {
    let v: Value = api::fetch_json("/auth/me/prefs").await?;
    Ok(v.get("prefs").cloned().unwrap_or_else(|| json!({})))
}

/// Merge `patch` into the stored preferences; returns the new object.
pub async fn save(patch: Value) -> Result<Value, api::ApiError> {
    let v: Value = api::put_json("/auth/me/prefs", &patch).await?;
    Ok(v.get("prefs").cloned().unwrap_or_else(|| json!({})))
}
