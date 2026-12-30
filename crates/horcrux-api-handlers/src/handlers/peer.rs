//! Calls to another node's peer API as this node (moved out of api/drain.rs so that the handler crate can use them without depending on it).

use crate::cluster::node::Node;
use crate::AppState;
use serde::Serialize;
use std::sync::Arc;
use std::time::Duration;

pub fn client() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .danger_accept_invalid_certs(true)
        .connect_timeout(Duration::from_secs(5))
        .timeout(Duration::from_secs(3600))
        .build()
        .map_err(|e| e.to_string())
}

pub async fn peer_post<B: Serialize, T: serde::de::DeserializeOwned>(
    state: &AppState,
    local: &str,
    node: &Node,
    path: &str,
    body: &B,
) -> Result<T, String> {
    let token = crate::middleware::auth::generate_cluster_ha_token(local)?;
    let r = client()
        .map_err(|e| e.to_string())?
        .post(format!("{}{path}", node.api_url(state.config.server.port)))
        .bearer_auth(token)
        .json(body)
        .send()
        .await
        .map_err(|e| e.to_string())?;
    let status = r.status();
    let text = r.text().await.unwrap_or_default();
    if !status.is_success() {
        return Err(format!("{status}: {text}"));
    }
    serde_json::from_str(&text).map_err(|e| e.to_string())
}

/// POST `path` (a `/api/ha/peer/...` route) on another node as this node.
pub async fn call_peer<B: Serialize, T: serde::de::DeserializeOwned>(
    state: &Arc<AppState>,
    node: &Node,
    path: &str,
    body: &B,
) -> Result<T, String> {
    let local = state
        .cluster_manager
        .get_local_node_name()
        .await
        .map_err(|e| e.to_string())?;
    peer_post(state, &local, node, path, body).await
}
