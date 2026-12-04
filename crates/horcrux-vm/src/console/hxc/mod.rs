//! Horcrux Console (docs/design/horcrux-console.md): one remote display
//! for every guest, phase C1 = the shared core.
//!
//! * [`settings`]: the node's `[console]` settings (config.toml defaults,
//!   API/declarative changes in `<data_dir>/console.json`).
//! * [`Broker`]: short-lived console tickets bound to a user and the
//!   client's signalling connection, and the live sessions.
//! * [`qemu_dbus`]: QEMU's D-Bus display as the frame/input source (no guest
//!   tools, works pre-OS).
//! * [`encode`]: host encoding through the node's FFmpeg (VA-API/NVENC when
//!   they work, libx264/libvpx otherwise).
//! * [`session`]: the WebRTC transport (str0m) and the data channels.
//! * [`page`]: the browser client served by the node.
pub mod abr;
pub mod audio;
#[cfg(any(feature = "lxd", feature = "incus"))]
pub mod container;
pub mod deliver;
pub mod encode;
pub mod fec;
pub mod files;
pub mod guest;
pub mod host;
pub mod input_route;
pub mod keymap;
pub mod local;
pub mod pace;
pub mod page;
pub mod portmap;
pub mod probe;
pub mod qemu_dbus;
pub mod record;
pub mod relay;
pub mod session;
pub mod usb;
pub use super::hxc_settings as settings;

/// Broker key of a system container's console sessions (C6): `ct/<id>`
/// (VM ids never contain '/').
pub fn container_key(id: &str) -> String {
    format!("ct/{id}")
}

/// The container of a broker key (`ct/<id>`), None for a VM.
pub fn container_of(key: &str) -> Option<&str> {
    key.strip_prefix("ct/").filter(|id| !id.is_empty())
}

use horcrux_common::console::{ConsoleProfile, ConsoleSettings};
use serde::Serialize;
use std::collections::HashMap;
use std::net::IpAddr;
use std::path::PathBuf;
use std::sync::Arc;
use tokio::sync::Mutex;

/// A console ticket: one guest, one session, short lifetime, bound to the
/// user who asked for it and to their signalling (API WebSocket)
/// connection. Redeemed once.
#[derive(Debug, Clone)]
pub struct HxcTicket {
    pub ticket: String,
    pub vm_id: String,
    pub user_id: String,
    pub username: String,
    pub conn_id: String,
    pub profile: ConsoleProfile,
    pub allow_input: bool,
    pub allow_clipboard: bool,
    pub allow_mic: bool,
    /// File/drive transfer and print jobs (VM.Console.Files, C5).
    pub allow_files: bool,
    /// The client's USB devices in the guest (VM.Console.USB, C5).
    pub allow_usb: bool,
    /// ICE host candidates for this client (from the address it used to
    /// reach the node when the ticket was issued).
    pub candidate_ips: Vec<IpAddr>,
    /// Names this ticket's relay credentials (revoked when the session
    /// ends); empty when the relay is off.
    pub relay_tag: String,
    pub expires_at: i64,
    /// Resume grant id of the session this ticket buys (C4): kept across
    /// resumes; empty = the session cannot be resumed (local viewer).
    pub grant_id: String,
    /// Node that authenticated the user.
    pub origin: String,
    /// Bought with a resume grant by a client that lost its session.
    pub resumed: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct SessionInfo {
    pub id: String,
    pub vm_id: String,
    pub user: String,
    pub profile: ConsoleProfile,
    pub started: String,
    pub stats: session::SessionStats,
}

/// Why a ticket could not be redeemed.
#[derive(Debug, PartialEq, Eq)]
pub enum RedeemError {
    Unknown,
    Expired,
    WrongUser,
    WrongConnection,
}

impl std::fmt::Display for RedeemError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            RedeemError::Unknown => "unknown or already used console ticket",
            RedeemError::Expired => "console ticket expired",
            RedeemError::WrongUser => "console ticket belongs to another user",
            RedeemError::WrongConnection => {
                "console ticket was issued for another signalling connection"
            }
        })
    }
}

#[derive(Default)]
pub struct Broker {
    tickets: Mutex<HashMap<String, HxcTicket>>,
    sessions: Mutex<HashMap<String, Arc<session::SessionHandle>>>,
    /// Resume grants that may no longer be used (session stopped by an
    /// administrator, closed by its user), until they expire.
    revoked: std::sync::Mutex<HashMap<String, i64>>,
}

impl Broker {
    pub fn new() -> Self {
        Self::default()
    }

    pub async fn issue(&self, mut t: HxcTicket, lifetime_secs: u32) -> HxcTicket {
        let now = chrono::Utc::now().timestamp();
        t.ticket = format!(
            "hxc-{}{}",
            uuid::Uuid::new_v4().simple(),
            uuid::Uuid::new_v4().simple()
        );
        t.expires_at = now + lifetime_secs as i64;
        let mut map = self.tickets.lock().await;
        map.retain(|_, v| v.expires_at >= now);
        map.insert(t.ticket.clone(), t.clone());
        t
    }

    /// Take the ticket out (single use) if it belongs to `user_id` on
    /// `conn_id` and is still valid.
    pub async fn redeem(
        &self,
        ticket: &str,
        user_id: &str,
        conn_id: &str,
    ) -> Result<HxcTicket, RedeemError> {
        let now = chrono::Utc::now().timestamp();
        let mut map = self.tickets.lock().await;
        let t = map.get(ticket).ok_or(RedeemError::Unknown)?;
        if t.user_id != user_id {
            // Not removed: a stolen ticket id must not let anyone burn it.
            return Err(RedeemError::WrongUser);
        }
        if t.conn_id != conn_id {
            return Err(RedeemError::WrongConnection);
        }
        let t = map.remove(ticket).ok_or(RedeemError::Unknown)?;
        if t.expires_at < now {
            return Err(RedeemError::Expired);
        }
        Ok(t)
    }

    /// Redeem a ticket bought with a resume grant (`conn_id =
    /// "grant:<gid>"`): the grant authenticated the client, the ticket
    /// string (single use, short-lived) is the only binding left.
    pub async fn redeem_grant(&self, ticket: &str) -> Result<HxcTicket, RedeemError> {
        let now = chrono::Utc::now().timestamp();
        let mut map = self.tickets.lock().await;
        let t = map.get(ticket).ok_or(RedeemError::Unknown)?;
        if !t.conn_id.starts_with("grant:") {
            return Err(RedeemError::WrongConnection);
        }
        let t = map.remove(ticket).ok_or(RedeemError::Unknown)?;
        if t.expires_at < now {
            return Err(RedeemError::Expired);
        }
        Ok(t)
    }

    /// Redeem a local (same-host viewer) ticket: issued with
    /// `conn_id = "local:<uid>"`, redeemable only over the local socket by
    /// a peer with that Unix uid.
    pub async fn redeem_local(
        &self,
        ticket: &str,
        peer_uid: u32,
    ) -> Result<HxcTicket, RedeemError> {
        let now = chrono::Utc::now().timestamp();
        let mut map = self.tickets.lock().await;
        let t = map.get(ticket).ok_or(RedeemError::Unknown)?;
        if t.conn_id != format!("local:{peer_uid}") {
            return Err(if t.conn_id.starts_with("local:") {
                RedeemError::WrongUser
            } else {
                RedeemError::WrongConnection
            });
        }
        let t = map.remove(ticket).ok_or(RedeemError::Unknown)?;
        if t.expires_at < now {
            return Err(RedeemError::Expired);
        }
        Ok(t)
    }

    /// Refuse the resume grant `gid` from now until `until` (unix s).
    pub fn revoke_grant(&self, gid: &str, until: i64) {
        if gid.is_empty() {
            return;
        }
        let now = chrono::Utc::now().timestamp();
        if let Ok(mut m) = self.revoked.lock() {
            m.retain(|_, exp| *exp >= now);
            m.insert(gid.to_string(), until);
        }
    }

    pub fn grant_revoked(&self, gid: &str) -> bool {
        let now = chrono::Utc::now().timestamp();
        self.revoked
            .lock()
            .map(|m| m.get(gid).map(|exp| *exp >= now).unwrap_or(false))
            .unwrap_or(true)
    }

    pub async fn add_session(&self, h: session::SessionHandle) -> Arc<session::SessionHandle> {
        let h = Arc::new(h);
        let mut map = self.sessions.lock().await;
        map.retain(|_, s| !s.finished());
        map.insert(h.id.clone(), h.clone());
        h
    }

    pub async fn live_sessions_for(&self, vm_id: &str) -> usize {
        let mut map = self.sessions.lock().await;
        map.retain(|_, s| !s.finished());
        map.values().filter(|s| s.vm_id == vm_id).count()
    }

    pub async fn sessions(&self, vm_id: Option<&str>) -> Vec<SessionInfo> {
        let mut map = self.sessions.lock().await;
        map.retain(|_, s| !s.finished());
        let mut v: Vec<SessionInfo> = map
            .values()
            .filter(|s| vm_id.map(|id| s.vm_id == id).unwrap_or(true))
            .map(|s| SessionInfo {
                id: s.id.clone(),
                vm_id: s.vm_id.clone(),
                user: s.user.clone(),
                profile: s.profile,
                started: s.started.to_rfc3339(),
                stats: s.stats.lock().map(|x| x.clone()).unwrap_or_default(),
            })
            .collect();
        v.sort_by(|a, b| a.started.cmp(&b.started));
        v
    }

    pub async fn get(&self, id: &str) -> Option<Arc<session::SessionHandle>> {
        self.sessions.lock().await.get(id).cloned()
    }

    /// Stop every session of `vm_id` (VM stopped) or one session.
    pub async fn stop(&self, vm_id: Option<&str>, session_id: Option<&str>) -> usize {
        let map = self.sessions.lock().await;
        let mut n = 0;
        for s in map.values() {
            if vm_id.map(|v| v == s.vm_id).unwrap_or(true)
                && session_id.map(|i| i == s.id).unwrap_or(true)
            {
                s.stop();
                n += 1;
            }
        }
        n
    }
}

/// Whether the console can show this VM right now, and why not.
#[derive(Debug, Clone, Serialize)]
pub struct Availability {
    pub available: bool,
    pub reason: Option<String>,
    pub enabled: bool,
    pub vm_has_dbus_display: bool,
    pub encoder: encode::EncoderCaps,
    pub profile: ConsoleProfile,
    pub prefer_classic: bool,
    /// The node that runs the guest (cluster console: it may be another
    /// member than the one answering).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub node: Option<String>,
    /// A system container's desktop (C6): what the check found.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub container: Option<ContainerProbe>,
    /// This computer's own desktop (C6): what the check found.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub host: Option<HostProbe>,
}

/// What the availability check of this computer's desktop found (C6).
#[derive(Debug, Clone, Default, Serialize, PartialEq)]
pub struct HostProbe {
    /// The system account whose desktop this is.
    pub user: String,
    /// The viewer is that account (else an administrator).
    pub own: bool,
    /// The user's graphical session (logind id), when there is one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    /// `wayland` or `x11`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_type: Option<String>,
    /// A headless login session would be started (no graphical session).
    pub headless: bool,
    /// The session's desktop agent answered: OS and agent version.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    /// The agent's capture: `portal`, `mutter`, `x11grab`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub capture: Option<String>,
    /// Who views it now.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub viewer: Option<String>,
    /// The user's answer is needed (a session someone is logged in to).
    pub consent: bool,
}

/// What a system container's availability check found (C6).
#[derive(Debug, Clone, Default, Serialize, PartialEq)]
pub struct ContainerProbe {
    /// `incus`, `lxd`, ... (the container's runtime).
    pub runtime: String,
    pub running: bool,
    /// The desktop agent answered: its OS version and agent version.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    /// The agent can capture (an X display and an H.264 encoder).
    pub capture: bool,
    /// Who views this desktop now (one viewer at a time).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub viewer: Option<String>,
}

impl Availability {
    /// The answer for a system container: no QEMU display, no node encode.
    pub fn container(
        settings: &ConsoleSettings,
        reason: Option<String>,
        probe: ContainerProbe,
    ) -> Self {
        Self {
            available: reason.is_none(),
            reason,
            enabled: settings.enabled,
            vm_has_dbus_display: false,
            encoder: encode::EncoderCaps::default(),
            profile: settings.default_profile,
            prefer_classic: settings.prefer_classic,
            node: None,
            container: Some(probe),
            host: None,
        }
    }

    /// The answer for this computer's desktop: no QEMU, no node encode.
    pub fn host(settings: &ConsoleSettings, reason: Option<String>, probe: HostProbe) -> Self {
        Self {
            available: reason.is_none(),
            reason,
            enabled: settings.enabled,
            vm_has_dbus_display: false,
            encoder: encode::EncoderCaps::default(),
            profile: settings.default_profile,
            prefer_classic: false,
            node: None,
            container: None,
            host: Some(probe),
        }
    }
}

/// Was this run of the VM started with the D-Bus display?
pub async fn vm_dbus_display(disk: &std::path::Path) -> bool {
    crate::vm::display::DisplayRuntime::load(disk)
        .await
        .map(|rt| rt.dbus_display)
        .unwrap_or(false)
}

pub async fn availability(settings: &ConsoleSettings, disk: Option<PathBuf>) -> Availability {
    let encoder = encode::caps(settings).await;
    let dbus = match &disk {
        Some(d) => vm_dbus_display(d).await,
        None => false,
    };
    let reason = if !settings.enabled {
        Some("The Horcrux Console is turned off on this node (Settings > Console)".to_string())
    } else if disk.is_none() {
        Some("Only QEMU VMs have the Horcrux Console in this release".to_string())
    } else if !dbus {
        Some(
            "This VM is not running with the D-Bus display: start (or restart) it with the \
             console enabled; QEMU needs its D-Bus display module"
                .to_string(),
        )
    } else if encoder.codecs().is_empty() {
        Some(format!(
            "No video encoder on this node: {}",
            encoder.error.clone().unwrap_or_default()
        ))
    } else {
        None
    };
    Availability {
        available: reason.is_none(),
        reason,
        enabled: settings.enabled,
        vm_has_dbus_display: dbus,
        encoder,
        profile: settings.default_profile,
        prefer_classic: settings.prefer_classic,
        node: None,
        container: None,
        host: None,
    }
}

/// ICE host candidate addresses for a client that reached the node as
/// `host` (the HTTP Host header): the configured list, else that address
/// plus the node's interface addresses (IPv4, no link-local).
pub async fn candidate_ips(settings: &ConsoleSettings, host: Option<&str>) -> Vec<IpAddr> {
    let mut v: Vec<IpAddr> = settings
        .candidate_addresses
        .iter()
        .filter_map(|a| a.parse().ok())
        .collect();
    if !v.is_empty() {
        return v;
    }
    if let Some(h) = host {
        let h = h.trim();
        // strip :port, keep IPv6 literals
        let name = if let Some(rest) = h.strip_prefix('[') {
            rest.split(']').next().unwrap_or(rest).to_string()
        } else {
            h.rsplit_once(':')
                .map(|(a, _)| a.to_string())
                .unwrap_or_else(|| h.to_string())
        };
        if let Ok(ip) = name.parse::<IpAddr>() {
            v.push(ip);
        } else if let Ok(addrs) = tokio::net::lookup_host((name.as_str(), 0)).await {
            v.extend(addrs.map(|a| a.ip()));
        }
    }
    let loopback_client = v.iter().any(|ip| ip.is_loopback());
    if let Ok(ifs) = nix::ifaddrs::getifaddrs() {
        for i in ifs {
            if let Some(sin) = i.address.as_ref().and_then(|a| a.as_sockaddr_in()) {
                let ip = IpAddr::V4(sin.ip());
                if ip.is_loopback() && !loopback_client {
                    continue;
                }
                v.push(ip);
            }
        }
    }
    // IPv4 only in C1 (one socket per address; IPv6 host candidates come
    // with the relay work in C3).
    v.retain(|ip| ip.is_ipv4());
    // Never the cluster's floating address: it moves to another node on a
    // failover, which would cut the media of a session that keeps running.
    if let Ok(Some((vip, _))) = settings.cluster.vip_parsed() {
        v.retain(|ip| *ip != vip);
    }
    let mut seen = std::collections::HashSet::new();
    v.retain(|ip| seen.insert(*ip));
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ticket(user: &str, conn: &str) -> HxcTicket {
        HxcTicket {
            ticket: String::new(),
            vm_id: "vm1".into(),
            user_id: user.into(),
            username: user.into(),
            conn_id: conn.into(),
            profile: ConsoleProfile::Desktop,
            allow_input: true,
            allow_clipboard: false,
            allow_mic: false,
            allow_files: false,
            allow_usb: false,
            candidate_ips: Vec::new(),
            relay_tag: String::new(),
            expires_at: 0,
            grant_id: String::new(),
            origin: String::new(),
            resumed: false,
        }
    }

    #[tokio::test]
    async fn local_tickets_are_bound_to_the_viewer_uid() {
        let b = Broker::new();
        let t = b.issue(ticket("u1", "local:1000"), 60).await;
        assert_eq!(
            b.redeem_local(&t.ticket, 1001).await.unwrap_err(),
            RedeemError::WrongUser
        );
        // not redeemable as a WebRTC ticket either
        assert!(b.redeem(&t.ticket, "u1", "c1").await.is_err());
        assert_eq!(b.redeem_local(&t.ticket, 1000).await.unwrap().vm_id, "vm1");
        assert_eq!(
            b.redeem_local(&t.ticket, 1000).await.unwrap_err(),
            RedeemError::Unknown
        );
        // a WebRTC ticket is not a local one
        let w = b.issue(ticket("u1", "c1"), 60).await;
        assert_eq!(
            b.redeem_local(&w.ticket, 1000).await.unwrap_err(),
            RedeemError::WrongConnection
        );
    }

    #[tokio::test]
    async fn tickets_are_single_use_and_bound() {
        let b = Broker::new();
        let t = b.issue(ticket("u1", "c1"), 60).await;
        assert!(t.ticket.starts_with("hxc-") && t.ticket.len() > 60);
        assert_eq!(
            b.redeem(&t.ticket, "u2", "c1").await.unwrap_err(),
            RedeemError::WrongUser
        );
        assert_eq!(
            b.redeem(&t.ticket, "u1", "c2").await.unwrap_err(),
            RedeemError::WrongConnection
        );
        // the wrong attempts did not burn it
        let ok = b.redeem(&t.ticket, "u1", "c1").await.unwrap();
        assert_eq!(ok.vm_id, "vm1");
        assert_eq!(
            b.redeem(&t.ticket, "u1", "c1").await.unwrap_err(),
            RedeemError::Unknown
        );
    }

    #[tokio::test]
    async fn grant_tickets_are_only_redeemed_as_such() {
        let b = Broker::new();
        let g = b.issue(ticket("u1", "grant:g1"), 60).await;
        let w = b.issue(ticket("u1", "c1"), 60).await;
        assert_eq!(
            b.redeem_grant(&w.ticket).await.unwrap_err(),
            RedeemError::WrongConnection
        );
        // a grant ticket is no WebRTC ticket for a signalling connection
        assert_eq!(
            b.redeem(&g.ticket, "u1", "c1").await.unwrap_err(),
            RedeemError::WrongConnection
        );
        assert_eq!(b.redeem_grant(&g.ticket).await.unwrap().vm_id, "vm1");
        assert_eq!(
            b.redeem_grant(&g.ticket).await.unwrap_err(),
            RedeemError::Unknown
        );
    }

    #[test]
    fn revoked_grants_are_refused_until_they_expire() {
        let b = Broker::new();
        let now = chrono::Utc::now().timestamp();
        assert!(!b.grant_revoked("g1"));
        b.revoke_grant("g1", now + 60);
        b.revoke_grant("g0", now - 1);
        assert!(b.grant_revoked("g1"));
        assert!(!b.grant_revoked("g0"), "expired revocations are forgotten");
        assert!(!b.grant_revoked("g2"));
    }

    #[tokio::test]
    async fn the_floating_address_is_never_a_candidate() {
        let mut s = ConsoleSettings::default();
        s.cluster.vip = "192.0.2.50/24".into();
        let v = candidate_ips(&s, Some("192.0.2.50:8006")).await;
        assert!(!v.contains(&"192.0.2.50".parse::<IpAddr>().unwrap()));
    }

    #[tokio::test]
    async fn expired_tickets_fail() {
        let b = Broker::new();
        let mut t = b.issue(ticket("u1", "c1"), 60).await;
        t.expires_at = chrono::Utc::now().timestamp() - 1;
        b.tickets.lock().await.insert(t.ticket.clone(), t.clone());
        assert_eq!(
            b.redeem(&t.ticket, "u1", "c1").await.unwrap_err(),
            RedeemError::Expired
        );
    }

    #[tokio::test]
    async fn candidates() {
        let mut s = ConsoleSettings {
            candidate_addresses: vec!["192.0.2.7".into()],
            ..Default::default()
        };
        assert_eq!(
            candidate_ips(&s, Some("10.1.1.1:8006")).await,
            vec!["192.0.2.7".parse::<IpAddr>().unwrap()]
        );
        s.candidate_addresses.clear();
        let v = candidate_ips(&s, Some("127.0.0.1:8006")).await;
        assert_eq!(v[0], "127.0.0.1".parse::<IpAddr>().unwrap());
        let v = candidate_ips(&s, Some("[::1]:8006")).await;
        assert!(v.iter().all(|ip| ip.is_ipv4()));
    }
}
