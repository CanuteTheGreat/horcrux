//! GPU pool types shared by the cluster, the API and the UI
//! (docs/design/gaming-vm.md section 11, "Phase 5 as built").
//!
//! * [`GpuAdvert`]: one GPU as a node advertises it to the cluster (vendor,
//!   model, VRAM, outputs, free or held).
//! * [`GpuPoolSettings`]: node/cluster settings with defaults (`GET/PUT
//!   /api/gaming/pool/settings`, declarative section `gaming_pool`).
//! * Templates, per-user VMs, sessions and quotas of the gaming pool.
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// How different a replacement GPU may be from the one a VM was set up for.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum GpuCompat {
    /// Only the same vendor:device model (the guest's driver stays valid).
    Exact,
    /// Same model preferred; another model of the same vendor is accepted
    /// with a warning (Windows loads that card's driver on first start).
    #[default]
    SameVendor,
    /// Same model preferred, then same vendor, then any vendor (a warning
    /// says the guest needs the other vendor's driver).
    Any,
}

impl GpuCompat {
    /// Does the policy allow a GPU of `have` to stand in for `want`
    /// (vendor ids, case-insensitive)? The same model is always fine.
    pub fn allows(self, want_vendor: &str, have_vendor: &str) -> bool {
        match self {
            GpuCompat::Exact => false,
            GpuCompat::SameVendor => want_vendor.eq_ignore_ascii_case(have_vendor),
            GpuCompat::Any => true,
        }
    }
}

/// One GPU, as the node it sits in advertises it.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct GpuAdvert {
    /// `0000:01:00.0`
    pub address: String,
    pub vendor_id: String,
    pub device_id: String,
    pub vendor_name: String,
    /// Marketing name from the PCI id database when installed, else
    /// `vendor:device`.
    pub model: String,
    /// Video memory in MiB when the kernel tells (amdgpu) or the biggest
    /// prefetchable BAR suggests it; `None` = unknown.
    #[serde(default)]
    pub vram_mb: Option<u64>,
    /// Does the card have display outputs? `None` = unknown.
    #[serde(default)]
    pub has_outputs: Option<bool>,
    /// Display connectors (`HDMI-A-1`, ...).
    #[serde(default)]
    pub outputs: Vec<String>,
    #[serde(default)]
    pub driver: Option<String>,
    #[serde(default)]
    pub iommu_group: Option<String>,
    /// Functions that move with the card (its IOMMU group: the HDMI audio,
    /// a USB-C controller, ...). A VM holding any of them holds the card.
    #[serde(default)]
    pub functions: Vec<String>,
    /// `ready`, `ready-with-warnings`, `single-gpu` or `blocked`
    /// (`GET /api/gpu/pci/gaming-check`).
    pub verdict: String,
    #[serde(default)]
    pub reasons: Vec<String>,
    /// The card drives the node's only display: handing it to a VM turns
    /// the node's screen off.
    #[serde(default)]
    pub single_gpu: bool,
    /// The card cannot be passed through at all (no IOMMU group, a quirk
    /// marked it unusable).
    #[serde(default)]
    pub blocked: bool,
    /// The running VM that holds the card (or its IOMMU group).
    #[serde(default)]
    pub used_by: Option<String>,
}

impl GpuAdvert {
    /// Can a VM take this card right now? A card that drives the node's only
    /// display is free only for a VM that allows display loss.
    pub fn is_free(&self, allow_single_gpu: bool) -> bool {
        !self.blocked && self.used_by.is_none() && (!self.single_gpu || allow_single_gpu)
    }

    /// `nvidia`, `amd`, `intel` or `other`.
    pub fn vendor_family(&self) -> &'static str {
        vendor_family(&self.vendor_id)
    }

    /// Same vendor:device model (case-insensitive).
    pub fn same_model(&self, vendor_id: &str, device_id: &str) -> bool {
        self.vendor_id.eq_ignore_ascii_case(vendor_id)
            && self.device_id.eq_ignore_ascii_case(device_id)
    }
}

/// `nvidia`, `amd`, `intel` or `other` for a PCI vendor id (`10de`, ...).
pub fn vendor_family(vendor_id: &str) -> &'static str {
    match vendor_id
        .trim()
        .trim_start_matches("0x")
        .to_ascii_lowercase()
        .as_str()
    {
        "10de" => "nvidia",
        "1002" | "1022" => "amd",
        "8086" => "intel",
        _ => "other",
    }
}

/// All GPUs of one node (`GET /api/gaming/pool/gpus`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct NodeGpus {
    pub node: String,
    pub online: bool,
    pub gpus: Vec<GpuAdvert>,
}

/// What a VM needs from a GPU.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct GpuWant {
    pub vendor_id: String,
    pub device_id: String,
    /// Display name for messages only.
    #[serde(default)]
    pub model: String,
    /// The card the VM runs with now has this much memory (a replacement
    /// should not have less than this and `min_vram_mb`).
    #[serde(default)]
    pub vram_mb: Option<u64>,
    /// The VM allows single-GPU passthrough (`allow_display_loss`).
    #[serde(default)]
    pub allow_single_gpu: bool,
    /// Index of the card in the VM's `hostpci` list (the pool writes the
    /// card it picked there).
    #[serde(default)]
    pub slot: usize,
}

/// What a session on a user's VM may use, per user.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct PoolQuota {
    /// Sessions a user may run at once (0 = none: the user is blocked).
    pub max_concurrent: u32,
    /// Waiting requests a user may have in the queue.
    pub max_queued: u32,
    /// Longest single session, seconds (0 = the pool's `max_session_secs`).
    pub max_session_secs: u64,
    /// Play time per UTC day, seconds (0 = unlimited).
    pub max_secs_per_day: u64,
    /// Play time per UTC month, seconds (0 = unlimited).
    pub max_secs_per_month: u64,
    /// VMs the pool may create for the user.
    pub max_vms: u32,
}

impl Default for PoolQuota {
    fn default() -> Self {
        Self {
            max_concurrent: 1,
            max_queued: 1,
            max_session_secs: 0,
            max_secs_per_day: 0,
            max_secs_per_month: 0,
            max_vms: 2,
        }
    }
}

/// How a session's VM is stopped when the session ends.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum SessionStop {
    /// ACPI shutdown, forced after `stop_grace_secs`.
    #[default]
    Shutdown,
    /// Save the VM's state (needs encrypted storage; falls back to
    /// shutdown, like a host reboot).
    Save,
    /// Power off at once.
    Poweroff,
}

/// Pool settings. Every value has a default; nothing is fixed in code.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct GpuPoolSettings {
    /// How different a replacement GPU may be (HA restarts and pool
    /// placement): see [`GpuCompat`].
    pub compat: GpuCompat,
    /// Never place a VM on a GPU with less video memory than this (MiB).
    /// Cards with unknown memory pass.
    pub min_vram_mb: u64,
    /// Offer a GPU that drives its node's only screen to VMs that did not
    /// allow display loss themselves.
    pub offer_single_gpu_nodes: bool,
    /// Stable name or virtual IP clients connect to (cluster DNS name,
    /// keepalived VIP, load balancer). Empty = the address of the node the
    /// client reached.
    pub endpoint_name: String,
    /// `https` or `http` scheme and port of that name.
    pub endpoint_scheme: String,
    pub endpoint_port: u16,
    /// How long the web client keeps trying to reach the VM again after the
    /// connection broke (a failover takes this long), seconds.
    pub client_retry_secs: u64,
    /// Pause between those tries, seconds.
    pub client_retry_interval_secs: u64,
    /// Pool scheduler period (queue, idle checks, start/stop), seconds.
    pub tick_secs: u64,
    /// A session whose VM got no keyboard, pointer or pad input for this
    /// long is ended (0 = never).
    pub idle_timeout_secs: u64,
    /// The user is told this many seconds before an idle or time-limit end.
    pub idle_warning_secs: u64,
    /// Longest single session (0 = unlimited); a quota may lower it.
    pub max_session_secs: u64,
    /// Longest queue (requests waiting for a GPU).
    pub queue_max: u32,
    /// A queued request that waited this long is dropped, seconds.
    pub queue_wait_secs: u64,
    /// Seconds a session may take from start to running.
    pub start_timeout_secs: u64,
    pub stop: SessionStop,
    /// Seconds an ACPI shutdown may take before the VM is powered off.
    pub stop_grace_secs: u64,
    /// HA group the pool's VMs live in (created automatically, one member
    /// per node with a usable GPU).
    pub ha_group: String,
    pub ha_max_restart: u32,
    pub ha_max_relocate: u32,
    /// Quota of every user without an entry in `user_quotas`.
    pub default_quota: PoolQuota,
    /// Per-user quotas.
    pub user_quotas: BTreeMap<String, PoolQuota>,
    /// Finished sessions are kept (and counted toward quotas) this many days.
    pub history_days: u32,
    /// User VMs are linked clones of the template's disk (fast, small; the
    /// template disk must stay where every node can read it). Off = full
    /// copies.
    pub clone_linked: bool,
    /// Seconds a started VM may take to show up as running on its node.
    pub vm_report_grace_secs: u64,
}

impl Default for GpuPoolSettings {
    fn default() -> Self {
        Self {
            compat: GpuCompat::SameVendor,
            min_vram_mb: 0,
            offer_single_gpu_nodes: false,
            endpoint_name: String::new(),
            endpoint_scheme: "https".into(),
            endpoint_port: 8006,
            client_retry_secs: 180,
            client_retry_interval_secs: 3,
            tick_secs: 5,
            idle_timeout_secs: 1800,
            idle_warning_secs: 120,
            max_session_secs: 0,
            queue_max: 32,
            queue_wait_secs: 3600,
            start_timeout_secs: 300,
            stop: SessionStop::Shutdown,
            stop_grace_secs: 120,
            ha_group: "gaming-pool".into(),
            ha_max_restart: 2,
            ha_max_relocate: 3,
            default_quota: PoolQuota::default(),
            user_quotas: BTreeMap::new(),
            history_days: 90,
            clone_linked: true,
            vm_report_grace_secs: 60,
        }
    }
}

impl GpuPoolSettings {
    pub fn quota_for(&self, user: &str) -> &PoolQuota {
        self.user_quotas.get(user).unwrap_or(&self.default_quota)
    }

    pub fn validate(&self) -> Result<(), String> {
        let name_ok = |s: &str| {
            !s.is_empty()
                && s.len() <= 64
                && s.chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        };
        if !name_ok(&self.ha_group) {
            return Err("gaming_pool.ha_group: 1-64 letters, digits, - or _".into());
        }
        if !matches!(self.endpoint_scheme.as_str(), "https" | "http") {
            return Err("gaming_pool.endpoint_scheme: https or http".into());
        }
        if self.endpoint_port == 0 {
            return Err("gaming_pool.endpoint_port: 1-65535".into());
        }
        let host = self.endpoint_name.trim();
        if !host.is_empty()
            && (host.len() > 253
                || !host
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '.' | ':' | '[' | ']')))
        {
            return Err("gaming_pool.endpoint_name: a host name or address".into());
        }
        if self.tick_secs == 0 || self.tick_secs > 3600 {
            return Err("gaming_pool.tick_secs: 1-3600".into());
        }
        if self.client_retry_interval_secs == 0 {
            return Err("gaming_pool.client_retry_interval_secs: at least 1".into());
        }
        if self.start_timeout_secs < 10 {
            return Err("gaming_pool.start_timeout_secs: at least 10".into());
        }
        if self.queue_max > 10_000 {
            return Err("gaming_pool.queue_max: at most 10000".into());
        }
        if self.history_days == 0 || self.history_days > 3650 {
            return Err("gaming_pool.history_days: 1-3650".into());
        }
        if self.idle_timeout_secs > 0 && self.idle_warning_secs >= self.idle_timeout_secs {
            return Err(
                "gaming_pool.idle_warning_secs must be shorter than idle_timeout_secs".into(),
            );
        }
        for (u, q) in self
            .user_quotas
            .iter()
            .map(|(u, q)| (u.as_str(), q))
            .chain(std::iter::once(("default", &self.default_quota)))
        {
            if u.is_empty() || u.len() > 128 {
                return Err("gaming_pool.user_quotas: user names are 1-128 characters".into());
            }
            if q.max_secs_per_month > 0
                && q.max_secs_per_day > 0
                && q.max_secs_per_day > q.max_secs_per_month
            {
                return Err(format!(
                    "gaming_pool quota for {u}: a day cannot be longer than the month"
                ));
            }
        }
        Ok(())
    }
}

/// A template users get their own VM from.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct GamingTemplate {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub description: String,
    /// The prepared gaming VM (installed Windows, drivers, guest tools) the
    /// user VMs are cloned from. It is never started by the pool.
    pub source_vm: String,
    /// Only these users or groups (`@group`) may use it; empty = everybody
    /// with the pool privilege.
    #[serde(default)]
    pub allowed: Vec<String>,
    /// GPU memory a card must have for this template (MiB, 0 = any).
    #[serde(default)]
    pub min_vram_mb: u64,
    /// Restrict the template to one vendor (`nvidia`, `amd`, `intel`);
    /// empty = any.
    #[serde(default)]
    pub vendor: String,
    /// The cards a VM of this template needs, read from the source VM when
    /// the template was saved.
    #[serde(default)]
    pub gpus: Vec<GpuWant>,
}

/// A VM the pool created for one user from a template.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct UserVm {
    pub user: String,
    pub template: String,
    pub vm_id: String,
    pub created: i64,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum SessionState {
    /// Waiting for a free GPU.
    #[default]
    Queued,
    /// A GPU is reserved and the VM is starting.
    Starting,
    /// The VM runs; the user plays.
    Active,
    /// The VM is being stopped.
    Ending,
    Ended,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct GamingSession {
    pub id: String,
    pub user: String,
    pub template: String,
    /// The user's VM (created at the first request).
    pub vm_id: String,
    pub state: SessionState,
    pub queued_at: i64,
    #[serde(default)]
    pub started_at: Option<i64>,
    #[serde(default)]
    pub ended_at: Option<i64>,
    /// The node and GPU the session runs on.
    #[serde(default)]
    pub node: Option<String>,
    #[serde(default)]
    pub gpu: Option<String>,
    /// Last time the VM saw keyboard/pointer/pad input (unix seconds).
    #[serde(default)]
    pub last_active: Option<i64>,
    /// Why it ended: `user`, `idle`, `time_limit`, `quota`, `admin`,
    /// `queue_timeout`, `vm_stopped`, `failed: ...`.
    #[serde(default)]
    pub end_reason: Option<String>,
    /// Warnings shown to the user (different GPU model, ...).
    #[serde(default)]
    pub warnings: Vec<String>,
    /// The user was told the session ends soon.
    #[serde(default)]
    pub warned: bool,
}

impl GamingSession {
    pub fn is_open(&self) -> bool {
        !matches!(self.state, SessionState::Ended)
    }
    pub fn holds_gpu(&self) -> bool {
        matches!(self.state, SessionState::Starting | SessionState::Active)
    }
    /// Seconds this session counts toward quotas between `from` and `to`.
    pub fn played_between(&self, from: i64, to: i64, now: i64) -> u64 {
        let Some(s) = self.started_at else { return 0 };
        let e = self.ended_at.unwrap_or(now);
        let (a, b) = (s.max(from), e.min(to));
        b.saturating_sub(a).max(0) as u64
    }
}

/// Play time of one user.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Usage {
    pub day_secs: u64,
    pub month_secs: u64,
}

/// A session as the API shows it.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SessionView {
    #[serde(flatten)]
    pub session: GamingSession,
    /// 1-based place in the queue.
    #[serde(default)]
    pub queue_position: Option<usize>,
    /// When the session ends if the user does nothing, and why
    /// (`idle`, `time_limit`, `day_quota`, `month_quota`).
    #[serde(default)]
    pub ends_at: Option<i64>,
    #[serde(default)]
    pub ends_why: Option<String>,
    /// Console URL on the node the VM runs on now (or the cluster name).
    #[serde(default)]
    pub endpoint: Option<String>,
}

/// `GET /api/gaming/pool/me`
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct MeView {
    pub user: String,
    pub quota: PoolQuota,
    pub usage: Usage,
    pub day_resets_at: i64,
    pub month_resets_at: i64,
    pub sessions: Vec<SessionView>,
    pub templates: Vec<GamingTemplate>,
}

/// One GPU row of the admin view.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct GpuRow {
    pub node: String,
    pub online: bool,
    #[serde(flatten)]
    pub gpu: GpuAdvert,
    /// The user whose session holds the card.
    #[serde(default)]
    pub user: Option<String>,
    #[serde(default)]
    pub session: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct UserRow {
    pub user: String,
    pub usage: Usage,
    pub quota: PoolQuota,
    pub vms: usize,
    pub open_sessions: usize,
}

/// `GET /api/gaming/pool/admin`
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AdminView {
    pub leader: String,
    pub clustered: bool,
    pub gpus: Vec<GpuRow>,
    pub gpus_total: usize,
    pub gpus_free: usize,
    pub queue: Vec<SessionView>,
    pub active: Vec<SessionView>,
    pub recent: Vec<SessionView>,
    pub users: Vec<UserRow>,
    pub templates: Vec<GamingTemplate>,
    pub user_vms: Vec<UserVm>,
    pub settings: GpuPoolSettings,
    /// Why the first queued session still waits.
    #[serde(default)]
    pub queue_blocker: Option<String>,
}

/// `GET /api/gaming/endpoint/:vm` and `.../sessions/:id/endpoint`
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Endpoint {
    pub vm_id: String,
    /// Node the VM runs on now (`None`: not placed, restarting or stopped).
    pub node: Option<String>,
    pub node_address: Option<String>,
    /// Open this: the cluster name when configured (it forwards to the
    /// node), else the node's address.
    pub url: String,
    /// `running`, `restarting` (HA recovery in progress) or `stopped`.
    pub state: String,
    pub placement_seq: u64,
    /// Why the placement is not ideal (a different GPU stands in).
    pub warnings: Vec<String>,
    pub retry_secs: u64,
    pub retry_interval_secs: u64,
}

/// Body of `POST /api/gaming/pool/templates`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct TemplateBody {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub description: String,
    pub source_vm: String,
    #[serde(default)]
    pub allowed: Vec<String>,
    #[serde(default)]
    pub min_vram_mb: u64,
    #[serde(default)]
    pub vendor: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_validate() {
        GpuPoolSettings::default().validate().unwrap();
    }

    #[test]
    fn settings_reject_nonsense() {
        let mut s = GpuPoolSettings::default();
        s.tick_secs = 0;
        assert!(s.validate().is_err());
        let mut s = GpuPoolSettings::default();
        s.endpoint_scheme = "ftp".into();
        assert!(s.validate().is_err());
        let mut s = GpuPoolSettings::default();
        s.idle_warning_secs = s.idle_timeout_secs;
        assert!(s.validate().unwrap_err().contains("idle_warning"));
        let mut s = GpuPoolSettings::default();
        s.default_quota.max_secs_per_day = 100;
        s.default_quota.max_secs_per_month = 50;
        assert!(s.validate().is_err());
        let mut s = GpuPoolSettings::default();
        s.endpoint_name = "bad host!".into();
        assert!(s.validate().is_err());
    }

    #[test]
    fn partial_json_takes_defaults() {
        let s: GpuPoolSettings = serde_json::from_str(r#"{"compat":"exact"}"#).unwrap();
        assert_eq!(s.compat, GpuCompat::Exact);
        assert_eq!(s.idle_timeout_secs, 1800);
    }

    #[test]
    fn compat_policy() {
        assert!(!GpuCompat::Exact.allows("10de", "10de"));
        assert!(GpuCompat::SameVendor.allows("10DE", "10de"));
        assert!(!GpuCompat::SameVendor.allows("10de", "1002"));
        assert!(GpuCompat::Any.allows("10de", "1002"));
    }

    #[test]
    fn free_means_unheld_and_not_blocked() {
        let mut g = GpuAdvert {
            vendor_id: "10de".into(),
            ..Default::default()
        };
        assert!(g.is_free(false));
        g.single_gpu = true;
        assert!(!g.is_free(false));
        assert!(g.is_free(true));
        g.used_by = Some("vm1".into());
        assert!(!g.is_free(true));
        g.used_by = None;
        g.blocked = true;
        assert!(!g.is_free(true));
        assert_eq!(vendor_family("0x1002"), "amd");
    }

    #[test]
    fn played_time_is_clipped_to_the_window() {
        let s = GamingSession {
            started_at: Some(100),
            ended_at: Some(300),
            ..Default::default()
        };
        assert_eq!(s.played_between(0, 1000, 1000), 200);
        assert_eq!(s.played_between(150, 250, 1000), 100);
        assert_eq!(s.played_between(400, 500, 1000), 0);
        let open = GamingSession {
            started_at: Some(100),
            ..Default::default()
        };
        assert_eq!(open.played_between(0, 1000, 160), 60);
    }
}
