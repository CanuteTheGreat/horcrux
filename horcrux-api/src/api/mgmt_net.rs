//! Management link of the node (Infrastructure > Network > Management link):
//! the NICs, bond (link aggregation, incl. 802.3ad LACP) and VLAN tag that
//! carry the node's own address, web UI and SSH. The installer writes the
//! layout for the init system's network stack (netifrc on OpenRC,
//! systemd-networkd on systemd, NetworkManager on desktop installs; dhcpcd
//! keeps the address) and records it in `[management_network] record_path`.
//!
//! - `GET /api/network/management`  the recorded layout plus the live state
//!   (bond mode, each member's link, LACP partner, addresses)
//! - `PUT /api/network/management`  `{ "record": {...}, "apply_now": false }`:
//!   validate, then the node tool (`tool_path --mgmt-apply`) rewrites the
//!   config for the running init. Without `apply_now` the change takes effect
//!   at the next boot, so a wrong layout never cuts the node off mid-request.
//!
//! - `POST /api/network/management/confirm` and `/rollback`: answer the
//!   rollback timer of a change applied with `apply_now`.
//!
//! An `apply_now` change goes through `horcrux-netguard try-apply` (package
//! sys-apps/horcrux-netguard) when it is installed: the old files are
//! remembered, a guard puts them back unless the node proves itself
//! reachable with the new settings (`confirm: auto`, the default: address,
//! default route, gateway, web UI) or an operator confirms (`confirm:
//! manual`, within `rollback_secs`, default 120). So a wrong VLAN or address
//! never leaves the node cut off for good.
//!
//! A node installed before the record existed answers 424
//! (`management-link-not-recorded`) with what to do.
use crate::error::ApiError;
use crate::AppState;
use axum::{
    extract::State,
    routing::{get, post},
    Json, Router,
};
use serde::{Deserialize, Serialize};
use std::sync::Arc;

pub const BOND_MODES: &[&str] = &[
    "active-backup",
    "802.3ad",
    "balance-alb",
    "balance-tlb",
    "balance-xor",
    "balance-rr",
    "broadcast",
];
pub const HASH_POLICIES: &[&str] = &[
    "layer2",
    "layer2+3",
    "layer3+4",
    "encap2+3",
    "encap3+4",
    "vlan+srcmac",
];
const HASH_MODES: &[&str] = &["802.3ad", "balance-xor", "balance-tlb"];

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct BondSpec {
    pub name: String,
    pub mode: String,
    pub miimon: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub xmit_hash_policy: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lacp_rate: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub primary: Option<String>,
}

/// The layout as the installer / console menu records it.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct MgmtRecord {
    #[serde(default = "one")]
    pub version: u32,
    pub interfaces: Vec<String>,
    #[serde(default)]
    pub bond: Option<BondSpec>,
    /// 802.1Q VLAN id on top of the NIC/bond; none = untagged.
    #[serde(default)]
    pub vlan: Option<u16>,
    /// The interface that carries the address (bond0.42, bond0, eth0 ...).
    #[serde(default)]
    pub address_interface: String,
    /// dhcp | static
    #[serde(default = "dhcp")]
    pub mode: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub address: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gateway: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dns: Vec<String>,
    /// Who configures the address: dhcpcd (with netifrc / networkd for
    /// layer 2) or networkmanager.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stack: Option<String>,
}

fn one() -> u32 {
    1
}
fn dhcp() -> String {
    "dhcp".into()
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct MemberState {
    pub name: String,
    /// MII status from the bond (up/down), or the NIC's operstate.
    pub link: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub aggregator_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct LiveState {
    /// Bonding driver's mode text (e.g. "IEEE 802.3ad Dynamic link aggregation").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bond_mode: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_member: Option<String>,
    /// LACP partner system MAC (802.3ad; all zero = no partner answered).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lacp_partner: Option<String>,
    pub members: Vec<MemberState>,
    pub addresses: Vec<String>,
    pub address_interface_up: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct MgmtView {
    pub record: MgmtRecord,
    pub live: LiveState,
    pub bond_modes: Vec<String>,
    pub hash_policies: Vec<String>,
    /// A change that waits for confirmation (id, deadline, confirm), if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_confirm: Option<serde_json::Value>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct MgmtUpdate {
    pub record: MgmtRecord,
    /// Apply on the running system now (the session may drop if the new
    /// link does not come up); default: written for the next boot.
    #[serde(default)]
    pub apply_now: bool,
    /// Rollback timer of an `apply_now` change: `auto` (default) keeps it
    /// once the node checks itself reachable, `manual` waits for
    /// `POST /api/network/management/confirm`. Ignored without netguard.
    #[serde(default)]
    pub confirm: Option<String>,
    /// Seconds before an unconfirmed change is undone (10-900, default 120).
    #[serde(default)]
    pub rollback_secs: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct MgmtUpdateResult {
    pub record: MgmtRecord,
    pub applied: bool,
    /// What the node tool reported (files written per init system).
    pub log: Vec<String>,
    /// The change is applied but not kept yet: it is undone at
    /// `rollback_deadline` (unix seconds) unless confirmed (`confirm` says how).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub pending_confirm: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rollback_deadline: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confirm: Option<String>,
}

pub fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/network/management", get(show).put(update))
        .route("/api/network/management/confirm", post(confirm_change))
        .route("/api/network/management/rollback", post(rollback_change))
}

const NETGUARD: &str = "/usr/sbin/horcrux-netguard";
const PENDING_FILE: &str = "/var/lib/horcrux/netguard/pending/current.json";

/// The rollback-timer tool (`HORCRUX_NETGUARD_TOOL` points the tests elsewhere).
pub fn netguard_tool() -> std::path::PathBuf {
    std::env::var_os("HORCRUX_NETGUARD_TOOL")
        .map(Into::into)
        .unwrap_or_else(|| NETGUARD.into())
}

fn pending_change() -> Option<serde_json::Value> {
    let p = std::env::var_os("HORCRUX_NETGUARD_PENDING").unwrap_or_else(|| PENDING_FILE.into());
    serde_json::from_str(&std::fs::read_to_string(p).ok()?).ok()
}

/// Host-independent checks (the node tool re-checks against the real NICs).
pub fn validate(r: &MgmtRecord) -> Result<(), String> {
    if r.interfaces.is_empty() {
        return Err("interfaces: at least one NIC".into());
    }
    for i in &r.interfaces {
        if !horcrux_common::valid_ifname(i) {
            return Err(format!("{i:?} is not a valid interface name"));
        }
    }
    let mut seen = std::collections::BTreeSet::new();
    if !r.interfaces.iter().all(|i| seen.insert(i)) {
        return Err("interfaces: the same NIC is listed twice".into());
    }
    if let Some(v) = r.vlan {
        if !(1..=4094).contains(&v) {
            return Err(format!("vlan {v}: a VLAN id is 1-4094 (none = untagged)"));
        }
    }
    match (&r.bond, r.interfaces.len() > 1) {
        (None, true) => return Err("more than one NIC needs a bond (mode, miimon)".into()),
        (Some(b), true) => {
            if !horcrux_common::valid_ifname(&b.name) || r.interfaces.contains(&b.name) {
                return Err(format!("bond name {:?} is not usable", b.name));
            }
            if !BOND_MODES.contains(&b.mode.as_str()) {
                return Err(format!(
                    "bond mode {:?}: use one of {}",
                    b.mode,
                    BOND_MODES.join(", ")
                ));
            }
            if !(1..=60000).contains(&b.miimon) {
                return Err(format!("bond miimon {}: 1-60000 ms", b.miimon));
            }
            if let Some(h) = &b.xmit_hash_policy {
                if HASH_MODES.contains(&b.mode.as_str()) && !HASH_POLICIES.contains(&h.as_str()) {
                    return Err(format!("bond xmit_hash_policy {h:?}"));
                }
            }
            if let Some(l) = &b.lacp_rate {
                if b.mode == "802.3ad" && l != "slow" && l != "fast" {
                    return Err(format!("bond lacp_rate {l:?}: slow or fast"));
                }
            }
            if let Some(p) = &b.primary {
                if !r.interfaces.contains(p) {
                    return Err(format!("bond primary {p:?} is not a member"));
                }
            }
        }
        _ => {}
    }
    match r.mode.as_str() {
        "dhcp" => {}
        "static" => {
            let a = r.address.as_deref().unwrap_or("");
            let ok = a
                .split_once('/')
                .map(|(ip, len)| {
                    ip.parse::<std::net::IpAddr>().is_ok() && len.parse::<u8>().is_ok()
                })
                .unwrap_or(false);
            if !ok {
                return Err(format!(
                    "address {a:?}: an IP with a prefix length, e.g. 192.0.2.10/24"
                ));
            }
        }
        m => return Err(format!("mode {m:?}: dhcp or static")),
    }
    Ok(())
}

/// Parse `/proc/net/bonding/<bond>`.
pub fn parse_bonding(text: &str) -> LiveState {
    let mut st = LiveState::default();
    let mut cur: Option<MemberState> = None;
    let mut in_partner_block = false;
    for line in text.lines() {
        let line = line.trim();
        if let Some(v) = line.strip_prefix("Bonding Mode: ") {
            st.bond_mode = Some(v.to_string());
        } else if let Some(v) = line.strip_prefix("Currently Active Slave: ") {
            st.active_member = Some(v.to_string());
        } else if let Some(v) = line.strip_prefix("Slave Interface: ") {
            if let Some(m) = cur.take() {
                st.members.push(m);
            }
            cur = Some(MemberState {
                name: v.to_string(),
                ..Default::default()
            });
            in_partner_block = false;
        } else if let Some(v) = line.strip_prefix("MII Status: ") {
            if let Some(m) = cur.as_mut() {
                m.link = v.to_string();
            }
        } else if let Some(v) = line.strip_prefix("Aggregator ID: ") {
            if let Some(m) = cur.as_mut() {
                m.aggregator_id = Some(v.to_string());
            }
        } else if line.starts_with("802.3ad info") {
            in_partner_block = true;
        } else if let Some(v) = line.strip_prefix("Partner Mac Address: ") {
            if in_partner_block && st.lacp_partner.is_none() {
                st.lacp_partner = Some(v.to_string());
            }
        }
    }
    if let Some(m) = cur.take() {
        st.members.push(m);
    }
    st
}

fn not_recorded() -> ApiError {
    ApiError::NotAvailable {
        reason: "management-link-not-recorded",
        message: "This node has no recorded management link (installed before bonds and VLANs could be set up by the installer)".into(),
        hint: "Set it once with the console menu (option 15, Management link: bond / VLAN); the page then shows and edits it".into(),
    }
}

async fn read_record(state: &AppState) -> Result<MgmtRecord, ApiError> {
    let p = &state.config.management_network.record_path;
    match tokio::fs::read_to_string(p).await {
        Ok(t) => serde_json::from_str(&t)
            .map_err(|e| ApiError::Internal(format!("{}: {e}", p.display()))),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Err(not_recorded()),
        Err(e) => Err(ApiError::Internal(format!("{}: {e}", p.display()))),
    }
}

async fn live(r: &MgmtRecord) -> LiveState {
    let mut st = match &r.bond {
        Some(b) if r.interfaces.len() > 1 => parse_bonding(
            &tokio::fs::read_to_string(format!("/proc/net/bonding/{}", b.name))
                .await
                .unwrap_or_default(),
        ),
        _ => LiveState::default(),
    };
    if st.members.is_empty() {
        for i in &r.interfaces {
            let link = std::fs::read_to_string(format!("/sys/class/net/{i}/operstate"))
                .map(|s| s.trim().to_string())
                .unwrap_or_else(|_| "missing".into());
            st.members.push(MemberState {
                name: i.clone(),
                link,
                aggregator_id: None,
            });
        }
    }
    st.address_interface_up =
        std::fs::read_to_string(format!("/sys/class/net/{}/operstate", r.address_interface))
            .map(|s| s.trim() == "up")
            .unwrap_or(false);
    st.addresses = super::host_net::addresses(&r.address_interface).await;
    st
}

async fn show(State(state): State<Arc<AppState>>) -> Result<Json<MgmtView>, ApiError> {
    let record = read_record(&state).await?;
    let live = live(&record).await;
    Ok(Json(MgmtView {
        record,
        live,
        bond_modes: BOND_MODES.iter().map(|s| s.to_string()).collect(),
        hash_policies: HASH_POLICIES.iter().map(|s| s.to_string()).collect(),
        pending_confirm: pending_change(),
    }))
}

/// The record as the helper's typed description (a name or an address that is not one is refused here, as validation).
fn wire_record(r: &MgmtRecord) -> Result<horcrux_helper::proto::MgmtRecordWire, ApiError> {
    let mut v = serde_json::to_value(r).map_err(|e| ApiError::Internal(e.to_string()))?;
    // an empty text means "not set" for these
    for k in ["address", "gateway", "stack"] {
        if v[k].as_str().is_some_and(|s| s.trim().is_empty()) {
            v.as_object_mut().map(|o| o.remove(k));
        }
    }
    serde_json::from_value(v)
        .map_err(|e| ApiError::ValidationError(format!("management record: {e}")))
}

/// One typed call to the helper (or, with the switch off, to the same code in this process, with the tool paths of this node's own
/// configuration). The answer of a tool is `{code, stdout, stderr}`.
async fn tool_call(
    op: horcrux_helper::proto::Op,
    mgmt: Option<std::path::PathBuf>,
    guard: Option<std::path::PathBuf>,
    limit_secs: u64,
) -> Result<serde_json::Value, ApiError> {
    use horcrux_helper::{client, proto::Code};
    tokio::task::spawn_blocking(move || {
        let call =
            || client::backend().call_within(op, std::time::Duration::from_secs(limit_secs + 30));
        if client::is_remote() {
            call()
        } else {
            horcrux_helper::ops::mgmt::with_direct_tools(mgmt, guard, call)
        }
    })
    .await
    .map_err(|e| ApiError::Internal(e.to_string()))?
    .map_err(|e| match e.code {
        Code::Refused => ApiError::ValidationError(e.message),
        _ => ApiError::Internal(e.message),
    })
}

fn last_json(text: &str) -> Option<serde_json::Value> {
    text.lines()
        .rev()
        .find_map(|l| serde_json::from_str(l).ok())
}

/// Run the node tool with `record` on stdin; Ok(result json) or the refusal.
pub async fn run_tool(
    cfg: &crate::config::ManagementNetworkConfig,
    record: &MgmtRecord,
    apply_now: bool,
) -> Result<serde_json::Value, ApiError> {
    if !cfg.tool_path.exists() {
        return Err(ApiError::NotAvailable {
            reason: "management-link-tool-missing",
            message: format!("The management link tool {} is not on this node", cfg.tool_path.display()),
            hint: "It ships with the Horcrux installer image (console-menu); set [management_network] tool_path if it lives elsewhere".into(),
        });
    }
    let secs = u32::try_from(cfg.tool_timeout_secs.clamp(1, 600)).unwrap_or(120);
    let r = tool_call(
        horcrux_helper::proto::Op::MgmtApply {
            record: wire_record(record)?,
            live: apply_now,
            timeout_secs: secs,
        },
        Some(cfg.tool_path.clone()),
        None,
        u64::from(secs),
    )
    .await
    .map_err(|e| match e {
        ApiError::Internal(m) if m.contains("took longer than") => ApiError::Internal(format!(
            "management link tool took longer than {} s",
            cfg.tool_timeout_secs
        )),
        e => e,
    })?;
    let stdout = r["stdout"].as_str().unwrap_or("");
    let stderr = r["stderr"].as_str().unwrap_or("");
    let v = last_json(stdout).unwrap_or(serde_json::Value::Null);
    if r["code"].as_i64() == Some(2) {
        let errs: Vec<String> = v["errors"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|x| x.as_str().map(String::from))
                    .collect()
            })
            .unwrap_or_default();
        return Err(ApiError::ValidationError(errs.join("; ")));
    }
    if r["code"].as_i64() != Some(0) {
        return Err(ApiError::Internal(format!(
            "management link tool failed: {}",
            stderr
                .trim()
                .chars()
                .rev()
                .take(300)
                .collect::<String>()
                .chars()
                .rev()
                .collect::<String>()
        )));
    }
    let mut v = v;
    v["log"] = serde_json::Value::Array(
        stderr
            .lines()
            .map(|l| serde_json::Value::String(l.trim().to_string()))
            .filter(|l| !l.as_str().unwrap_or("").is_empty())
            .collect(),
    );
    Ok(v)
}

/// Apply `record` now behind the rollback timer (`horcrux-netguard try-apply`).
pub async fn run_guarded(
    tool: &std::path::Path,
    record: &MgmtRecord,
    confirm: &str,
    secs: u64,
    tool_timeout_secs: u64,
) -> Result<serde_json::Value, ApiError> {
    use horcrux_helper::proto::{GuardConfirm, Op};
    let confirm = match confirm {
        "auto" => GuardConfirm::Auto,
        "manual" => GuardConfirm::Manual,
        _ => return Err(ApiError::ValidationError("confirm: auto or manual".into())),
    };
    let limit = (tool_timeout_secs + secs).clamp(1, 1800);
    let out = tool_call(
        Op::NetguardTryApply {
            record: wire_record(record)?,
            confirm,
            rollback_secs: u32::try_from(secs).unwrap_or(0),
            timeout_secs: u32::try_from(limit).unwrap_or(1800),
        },
        None,
        Some(tool.to_path_buf()),
        limit,
    )
    .await
    .map_err(|e| match e {
        ApiError::Internal(m) if m.contains("took longer than") => {
            ApiError::Internal("the network change took too long".into())
        }
        e => e,
    })?;
    let text = out["stdout"].as_str().unwrap_or("").to_string();
    let json = last_json(&text);
    if out["code"].as_i64() != Some(0) {
        let tail: String = text
            .trim()
            .chars()
            .rev()
            .take(300)
            .collect::<String>()
            .chars()
            .rev()
            .collect();
        return Err(ApiError::Internal(format!(
            "the new management settings did not work and the old ones were put back: {tail}"
        )));
    }
    let mut v = json.unwrap_or(serde_json::Value::Null);
    v["log"] = serde_json::Value::Array(
        text.lines()
            .filter(|l| !l.starts_with('{') && !l.trim().is_empty())
            .map(|l| serde_json::Value::String(l.trim().to_string()))
            .collect(),
    );
    Ok(v)
}

async fn answer_change(verb: &'static str) -> Result<Json<serde_json::Value>, ApiError> {
    let tool = netguard_tool();
    if !tool.exists() {
        return Err(ApiError::NotAvailable {
            reason: "netguard-missing",
            message: "The rollback timer tool is not on this node".into(),
            hint: "Install it with: emerge --ask sys-apps/horcrux-netguard".into(),
        });
    }
    use horcrux_helper::proto::{GuardVerb, Op};
    let out = tool_call(
        Op::NetguardAnswer {
            verb: if verb == "confirm" {
                GuardVerb::Confirm
            } else {
                GuardVerb::Rollback
            },
        },
        None,
        Some(tool),
        60,
    )
    .await?;
    Ok(Json(serde_json::json!({
        "ok": out["code"].as_i64() == Some(0),
        "message": out["stdout"].as_str().unwrap_or("").trim(),
    })))
}

async fn confirm_change() -> Result<Json<serde_json::Value>, ApiError> {
    answer_change("confirm").await
}

async fn rollback_change() -> Result<Json<serde_json::Value>, ApiError> {
    answer_change("rollback").await
}

async fn update(
    State(state): State<Arc<AppState>>,
    Json(req): Json<MgmtUpdate>,
) -> Result<Json<MgmtUpdateResult>, ApiError> {
    validate(&req.record).map_err(ApiError::ValidationError)?;
    let guard_tool = netguard_tool();
    if req.apply_now && guard_tool.exists() {
        let confirm = req.confirm.as_deref().unwrap_or("auto");
        if !["auto", "manual"].contains(&confirm) {
            return Err(ApiError::ValidationError("confirm: auto or manual".into()));
        }
        let secs = req.rollback_secs.unwrap_or(120);
        if !(10..=900).contains(&secs) {
            return Err(ApiError::ValidationError("rollback_secs: 10-900".into()));
        }
        let cfg = &state.config.management_network;
        let v = run_guarded(
            &guard_tool,
            &req.record,
            confirm,
            secs,
            cfg.tool_timeout_secs,
        )
        .await?;
        let log = v["log"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|x| x.as_str().map(String::from))
                    .collect()
            })
            .unwrap_or_default();
        return Ok(Json(MgmtUpdateResult {
            record: req.record,
            applied: true,
            log,
            pending_confirm: v["pending"].as_bool().unwrap_or(false),
            rollback_deadline: v["deadline"].as_u64(),
            confirm: Some(confirm.to_string()),
        }));
    }
    let v = run_tool(&state.config.management_network, &req.record, req.apply_now).await?;
    let record = serde_json::from_value(v["record"].clone()).unwrap_or(req.record);
    let log = v["log"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|x| x.as_str().map(String::from))
                .collect()
        })
        .unwrap_or_default();
    Ok(Json(MgmtUpdateResult {
        record,
        applied: v["applied"].as_bool().unwrap_or(false),
        log,
        pending_confirm: false,
        rollback_deadline: None,
        confirm: None,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lacp42() -> MgmtRecord {
        serde_json::from_str(
            r#"{"version":1,"interfaces":["eth0","eth1"],"vlan":42,"address_interface":"bond0.42","mode":"dhcp",
                "bond":{"name":"bond0","mode":"802.3ad","miimon":100,"xmit_hash_policy":"layer3+4","lacp_rate":"fast"},"stack":"dhcpcd"}"#,
        )
        .unwrap()
    }

    #[test]
    fn installer_record_parses_and_validates() {
        let r = lacp42();
        assert_eq!(r.bond.as_ref().unwrap().mode, "802.3ad");
        assert_eq!(validate(&r), Ok(()));
    }

    #[test]
    fn validation_errors_are_specific() {
        let mut r = lacp42();
        r.vlan = Some(4095);
        assert!(validate(&r).unwrap_err().contains("1-4094"));
        let mut r = lacp42();
        r.bond.as_mut().unwrap().mode = "lacp".into();
        assert!(validate(&r).unwrap_err().contains("bond mode"));
        let mut r = lacp42();
        r.bond = None;
        assert!(validate(&r).unwrap_err().contains("needs a bond"));
        let mut r = lacp42();
        r.interfaces = vec!["eth0".into(), "eth0".into()];
        assert!(validate(&r).unwrap_err().contains("twice"));
        let mut r = lacp42();
        r.mode = "static".into();
        r.address = Some("nope".into());
        assert!(validate(&r).unwrap_err().contains("prefix length"));
        let mut r = lacp42();
        r.bond.as_mut().unwrap().lacp_rate = Some("medium".into());
        assert!(validate(&r).unwrap_err().contains("lacp_rate"));
    }

    #[test]
    fn parses_proc_bonding_lacp() {
        let t = "Ethernet Channel Bonding Driver: v6.12\n\nBonding Mode: IEEE 802.3ad Dynamic link aggregation\n\
                 Transmit Hash Policy: layer3+4 (1)\nMII Status: up\n\n802.3ad info\nLACP active: on\nLACP rate: fast\n\
                 System MAC address: 52:54:00:02:00:00\nActive Aggregator Info:\n\tAggregator ID: 1\n\tPartner Mac Address: 52:54:00:01:00:01\n\n\
                 Slave Interface: enp0s2\nMII Status: up\nAggregator ID: 1\n\nSlave Interface: enp0s3\nMII Status: down\nAggregator ID: 2\n";
        let st = parse_bonding(t);
        assert_eq!(
            st.bond_mode.as_deref(),
            Some("IEEE 802.3ad Dynamic link aggregation")
        );
        assert_eq!(st.lacp_partner.as_deref(), Some("52:54:00:01:00:01"));
        assert_eq!(st.members.len(), 2);
        assert_eq!(st.members[0].link, "up");
        assert_eq!(st.members[1].link, "down");
        assert_eq!(st.members[1].aggregator_id.as_deref(), Some("2"));
    }

    #[tokio::test]
    async fn guarded_apply_reports_the_rollback_deadline() {
        let dir = std::env::temp_dir().join(format!("hx-mgmt-guard-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let ok = dir.join("ng-ok.sh");
        std::fs::write(&ok, "#!/bin/sh\ncat >/dev/null\necho 'applied the layout'\necho \"{\\\"ok\\\": true, \\\"pending\\\": true, \\\"deadline\\\": 1800000120, \\\"args\\\": \\\"$*\\\"}\"\n").unwrap();
        let bad = dir.join("ng-bad.sh");
        std::fs::write(&bad, "#!/bin/sh\ncat >/dev/null\necho 'rolled back: the node was not reachable with the new settings'\nexit 1\n").unwrap();
        for f in [&ok, &bad] {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(f, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let v = run_guarded(&ok, &lacp42(), "manual", 90, 5).await.unwrap();
        assert_eq!(v["pending"], true);
        assert_eq!(v["deadline"], 1800000120u64);
        assert_eq!(
            v["args"],
            "try-apply /dev/stdin --timeout 90 --confirm manual"
        );
        assert_eq!(v["log"][0], "applied the layout");
        match run_guarded(&bad, &lacp42(), "auto", 90, 5).await {
            Err(ApiError::Internal(m)) => {
                assert!(m.contains("old ones were put back") && m.contains("rolled back"))
            }
            other => panic!("expected the rollback message, got {other:?}"),
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn update_body_defaults_keep_old_clients_working() {
        let u: MgmtUpdate = serde_json::from_str(
            r#"{"record":{"interfaces":["eth0"],"address_interface":"eth0"},"apply_now":true}"#,
        )
        .unwrap();
        assert!(u.apply_now && u.confirm.is_none() && u.rollback_secs.is_none());
    }

    #[tokio::test]
    async fn missing_tool_is_not_available() {
        let cfg = crate::config::ManagementNetworkConfig {
            tool_path: "/nonexistent/console-menu".into(),
            ..Default::default()
        };
        match run_tool(&cfg, &lacp42(), false).await {
            Err(ApiError::NotAvailable { reason, .. }) => {
                assert_eq!(reason, "management-link-tool-missing")
            }
            other => panic!("expected NotAvailable, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn tool_refusal_and_success() {
        let dir = std::env::temp_dir().join(format!("hx-mgmt-tool-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let bad = dir.join("bad.sh");
        std::fs::write(&bad, "#!/bin/sh\ncat >/dev/null\necho '{\"ok\": false, \"errors\": [\"eth9 does not exist\"]}'\nexit 2\n").unwrap();
        let good = dir.join("good.sh");
        std::fs::write(&good, "#!/bin/sh\nr=$(cat)\necho 'systemd-networkd: 10-mgmt-bond0.netdev' >&2\necho \"{\\\"ok\\\": true, \\\"applied\\\": false, \\\"record\\\": $r}\"\n").unwrap();
        for f in [&bad, &good] {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(f, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let mut cfg = crate::config::ManagementNetworkConfig {
            tool_path: bad,
            ..Default::default()
        };
        match run_tool(&cfg, &lacp42(), false).await {
            Err(ApiError::ValidationError(m)) => assert!(m.contains("eth9")),
            other => panic!("expected a refusal, got {other:?}"),
        }
        cfg.tool_path = good;
        let v = run_tool(&cfg, &lacp42(), false).await.unwrap();
        assert_eq!(v["record"]["address_interface"], "bond0.42");
        assert_eq!(v["log"][0], "systemd-networkd: 10-mgmt-bond0.netdev");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
