//! API calls this lane needs beyond the shared client (`crate::api`): staged bridge edits with a revert timer, the
//! management link with its roll-back timer, host firewall rules, container-network policies. Paths are under /api.

use crate::api::{self, ApiError};
use serde::{Deserialize, Serialize};
use serde_json::json;

/// A bridge change the node undoes by itself unless it is kept (`GET /api/network/pending`).
#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct BridgePending {
    pub bridge: String,
    /// Unix seconds when the node reverts it.
    pub revert_at: i64,
}

pub async fn pending_bridges() -> Result<Vec<BridgePending>, ApiError> {
    api::fetch_json("/network/pending").await
}

/// What to change on a managed bridge. `None` = leave as it is. An empty address removes the address.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct BridgeEdit {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub address: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ports: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub trunk_vlans: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub comment: Option<String>,
}

/// Change a bridge on the live host. With `revert_after` seconds the node puts the old values back unless
/// `api::confirm_bridge_change` is called first.
pub async fn edit_bridge(
    name: &str,
    e: &BridgeEdit,
    revert_after: Option<u64>,
) -> Result<(), ApiError> {
    let q = revert_after
        .map(|s| format!("?revert_after={s}"))
        .unwrap_or_default();
    api::put_json::<serde_json::Value, _>(
        &format!("/network/bridges/{}{q}", urlencoding::encode(name)),
        e,
    )
    .await
    .map(|_| ())
}

// ---- management address --------------------------------------------------------------------------------------------

#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct MgmtPending {
    #[serde(default)]
    pub deadline: Option<i64>,
    #[serde(default)]
    pub confirm: Option<String>,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct MgmtViewX {
    pub record: api::MgmtRecord,
    #[serde(default)]
    pub live: api::MgmtLive,
    #[serde(default)]
    pub bond_modes: Vec<String>,
    #[serde(default)]
    pub hash_policies: Vec<String>,
    #[serde(default)]
    pub pending_confirm: Option<serde_json::Value>,
}

pub async fn mgmt_view() -> Result<MgmtViewX, ApiError> {
    api::fetch_json("/network/management").await
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct MgmtResult {
    #[serde(default)]
    pub applied: bool,
    #[serde(default)]
    pub log: Vec<String>,
    #[serde(default)]
    pub pending_confirm: bool,
    #[serde(default)]
    pub rollback_deadline: Option<u64>,
}

/// Write the management layout. `apply_now`: change the running link with a roll-back timer that needs a manual Keep.
pub async fn mgmt_save(
    record: &api::MgmtRecord,
    apply_now: bool,
    rollback_secs: u64,
) -> Result<MgmtResult, ApiError> {
    api::put_json(
        "/network/management",
        &json!({ "record": record, "apply_now": apply_now, "confirm": "manual", "rollback_secs": rollback_secs }),
    )
    .await
}

pub async fn mgmt_answer(keep: bool) -> Result<(), ApiError> {
    api::post_json_no_response(
        if keep {
            "/network/management/confirm"
        } else {
            "/network/management/rollback"
        },
        &json!({}),
    )
    .await
}

// ---- host firewall rules --------------------------------------------------------------------------------------------

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct HostRule {
    #[serde(default)]
    pub id: String,
    pub enabled: bool,
    pub action: String,
    pub direction: String,
    #[serde(default)]
    pub protocol: Option<String>,
    #[serde(default)]
    pub source: Option<String>,
    #[serde(default)]
    pub dest: Option<String>,
    #[serde(default)]
    pub sport: Option<String>,
    #[serde(default)]
    pub dport: Option<String>,
    #[serde(default)]
    pub comment: Option<String>,
    #[serde(default)]
    pub log: bool,
    #[serde(default)]
    pub position: i32,
}

pub async fn host_rules() -> Result<Vec<HostRule>, ApiError> {
    api::fetch_json("/firewall/rules").await
}
pub async fn add_host_rule(r: &HostRule) -> Result<(), ApiError> {
    api::post_json_no_response("/firewall/rules", r).await
}
pub async fn delete_host_rule(id: &str) -> Result<(), ApiError> {
    api::delete_json(&format!("/firewall/rules/{}", urlencoding::encode(id))).await
}

// ---- network policies --------------------------------------------------------------------------------------------

#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct Policy {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub namespace: String,
    #[serde(default)]
    pub policy_types: Vec<String>,
    #[serde(default)]
    pub enabled: bool,
}

pub async fn policies() -> Result<Vec<Policy>, ApiError> {
    api::fetch_json("/network-policies").await
}
pub async fn delete_policy(id: &str) -> Result<(), ApiError> {
    api::delete_json(&format!("/network-policies/{}", urlencoding::encode(id))).await
}
