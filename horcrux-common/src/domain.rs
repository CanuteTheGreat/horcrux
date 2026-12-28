//! Occlumency domains: shared types.
//!
//! A domain is a VM cloned from a read-only template, with a trust label the
//! guest cannot change. The label is stored and signed on the host (see
//! `horcrux_vm::domain`); this module holds the data types, the fixed colour
//! palette and the canonical byte string that is signed.
use serde::{Deserialize, Serialize};

pub const DOMAIN_KIND: &str = "domain";
pub const TEMPLATE_KIND: &str = "domain_template";
pub const SETTINGS_KIND: &str = "domain_settings";
/// Zone name that means "no network device at all".
pub const ZONE_NONE: &str = "none";
/// First vsock CID handed out to a domain (0..=2 are reserved, the rest is for other users).
pub const FIRST_CID: u32 = 1000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Class {
    Work,
    Personal,
    Vault,
    Untrusted,
    Disposable,
    Custom,
}

impl Class {
    pub fn as_str(self) -> &'static str {
        match self {
            Class::Work => "work",
            Class::Personal => "personal",
            Class::Vault => "vault",
            Class::Untrusted => "untrusted",
            Class::Disposable => "disposable",
            Class::Custom => "custom",
        }
    }
    /// Label a new domain of this class gets when the caller names none.
    pub fn default_label(self) -> Label {
        let (trust, text) = match self {
            Class::Work => (Trust::Blue, "WORK"),
            Class::Personal => (Trust::Green, "PERSONAL"),
            Class::Vault => (Trust::Black, "VAULT"),
            Class::Untrusted => (Trust::Red, "UNTRUSTED"),
            Class::Disposable => (Trust::Orange, "DISPOSABLE"),
            Class::Custom => (Trust::Yellow, "CUSTOM"),
        };
        Label {
            trust,
            text: text.into(),
        }
    }
    /// Zone a new domain of this class gets when the caller names none.
    pub fn default_zone(self) -> &'static str {
        match self {
            Class::Vault => ZONE_NONE,
            Class::Untrusted | Class::Disposable => "untrust",
            Class::Work => "work",
            Class::Personal => "personal",
            Class::Custom => "untrust",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Trust {
    Red,
    Orange,
    Yellow,
    Green,
    Blue,
    Black,
}

impl Trust {
    pub fn as_str(self) -> &'static str {
        match self {
            Trust::Red => "red",
            Trust::Orange => "orange",
            Trust::Yellow => "yellow",
            Trust::Green => "green",
            Trust::Blue => "blue",
            Trust::Black => "black",
        }
    }
    /// Frame colour. A fixed palette: a label never carries a free-form colour.
    pub fn colour(self) -> &'static str {
        match self {
            Trust::Red => "#c62828",
            Trust::Orange => "#e65100",
            Trust::Yellow => "#f9a825",
            Trust::Green => "#2e7d32",
            Trust::Blue => "#1565c0",
            Trust::Black => "#212121",
        }
    }
    /// Text colour that reads on `colour()` (WCAG AA for every entry).
    pub fn on_colour(self) -> &'static str {
        match self {
            Trust::Yellow => "#000000",
            _ => "#ffffff",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Label {
    pub trust: Trust,
    /// Text shown next to the colour; colour is never the only signal.
    pub text: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Domain {
    pub id: String,
    pub name: String,
    pub class: Class,
    pub label: Label,
    pub zone: String,
    pub template: String,
    pub template_version: u32,
    pub disposable: bool,
    pub vm_id: String,
    pub memory_mb: u64,
    pub cpus: u32,
    pub vsock_cid: u32,
    pub created_at: i64,
    pub sig: String,
}

impl Domain {
    /// Bytes covered by the signature. Anything a viewer draws is in here.
    pub fn signed_bytes(&self) -> Vec<u8> {
        format!(
            "hx-domain-v1\nid={}\nname={}\nclass={}\ntrust={}\ntext={}\nzone={}\ndisposable={}\ncid={}\n",
            self.id,
            self.name,
            self.class.as_str(),
            self.label.trust.as_str(),
            self.label.text,
            self.zone,
            self.disposable,
            self.vsock_cid,
        )
        .into_bytes()
    }
    /// A domain with no network device at all.
    pub fn no_network(&self) -> bool {
        self.class == Class::Vault || self.zone == ZONE_NONE
    }
    pub fn bridge(&self) -> Option<String> {
        (!self.no_network()).then(|| bridge_for_zone(&self.zone))
    }
}

pub fn bridge_for_zone(zone: &str) -> String {
    format!("hxz-{zone}")
}

/// What a viewer may draw. Produced by the host from the signed record only.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SignedLabel {
    pub domain_id: String,
    pub name: String,
    pub class: Class,
    pub trust: Trust,
    pub colour: String,
    pub on_colour: String,
    pub text: String,
    pub sig: String,
    /// False when the stored record does not match its signature: the viewer must show a warning, not the colour.
    pub verified: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DomainView {
    #[serde(flatten)]
    pub domain: Domain,
    pub colour: String,
    pub on_colour: String,
    pub verified: bool,
    pub state: String,
    /// Bridge the single NIC is on; `None` = no network device.
    pub bridge: Option<String>,
    pub template_current: Option<u32>,
    /// The template changed since the root was cloned: applies at the next start.
    pub update_pending: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct CreateDomain {
    pub name: String,
    pub class: Option<Class>,
    pub template: String,
    pub label: Option<Label>,
    pub zone: Option<String>,
    pub memory_mb: Option<u64>,
    pub cpus: Option<u32>,
    pub home_gb: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SetLabel {
    pub trust: Trust,
    pub text: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TemplateSource {
    pub name: String,
    /// Absolute path of a disk image on this node, copied into the store.
    pub source_path: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TemplateUpdate {
    pub source_path: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Backend {
    #[default]
    Qcow2,
    Zfs,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TemplateVersion {
    pub n: u32,
    pub created_at: i64,
    pub size_bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Template {
    pub name: String,
    pub backend: Backend,
    pub current: u32,
    pub versions: Vec<TemplateVersion>,
    /// ZFS only: parent dataset the template zvol lives under.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dataset: Option<String>,
}

/// Node settings of the domain store (`PUT /api/domains/settings`).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Settings {
    pub backend: Backend,
    /// ZFS parent dataset, e.g. `rpool/horcrux`; templates go to `<it>/templates`, domains to `<it>/domains`.
    pub dataset: Option<String>,
}

pub fn valid_name(s: &str) -> bool {
    let b = s.as_bytes();
    // `net` is the policy's name for the network VM
    s != "net"
        && !b.is_empty()
        && b.len() <= 31
        && b[0].is_ascii_alphanumeric()
        && b.iter()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'-')
}

pub fn valid_template_name(s: &str) -> bool {
    valid_name(s)
}

/// A zone is `none` or 1..=8 lower-case letters and digits. Why 8: the bridge is `hxz-<zone>` and the net VM's port
/// `hxn-<zone>`, and a Linux interface name holds 15 bytes; 8 leaves room and is the netvm lane's contract. Every
/// class default must satisfy this (a unit test checks it).
pub fn valid_zone(s: &str) -> bool {
    let b = s.as_bytes();
    s == ZONE_NONE
        || (!b.is_empty()
            && b.len() <= 8
            && b.iter()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit()))
}

/// Label text: 1..=24 of letters, digits, space, `_`, `-`. No control or markup characters.
pub fn valid_label_text(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 24
        && s.trim() == s
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || c == ' ' || c == '_' || c == '-')
}

#[cfg(test)]
mod tests {
    #[test]
    fn every_class_default_zone_is_valid() {
        for c in [
            Class::Work,
            Class::Personal,
            Class::Vault,
            Class::Untrusted,
            Class::Disposable,
            Class::Custom,
        ] {
            assert!(valid_zone(c.default_zone()), "{c:?}");
        }
    }

    use super::*;

    #[test]
    fn names_zones_and_text_are_restricted() {
        assert!(
            valid_name("work-1") && !valid_name("Work") && !valid_name("a/b") && !valid_name("")
        );
        assert!(
            valid_zone("none")
                && valid_zone("work")
                && !valid_zone("a-b")
                && !valid_zone("waytoolongzone")
                && valid_zone("1x")
        );
        assert!(
            valid_label_text("WORK 2")
                && !valid_label_text("<b>")
                && !valid_label_text(" x")
                && !valid_label_text("")
        );
        assert!(!valid_label_text(&"x".repeat(25)));
    }

    #[test]
    fn vault_has_no_bridge() {
        let mut d = sample();
        d.class = Class::Vault;
        d.zone = "work".into();
        assert!(d.no_network() && d.bridge().is_none());
        d.class = Class::Work;
        assert_eq!(d.bridge().as_deref(), Some("hxz-work"));
        d.zone = ZONE_NONE.into();
        assert!(d.bridge().is_none());
    }

    #[test]
    fn signed_bytes_cover_name_colour_and_text() {
        let a = sample();
        let mut b = a.clone();
        b.name = "other".into();
        assert_ne!(a.signed_bytes(), b.signed_bytes());
        let mut c = a.clone();
        c.label.trust = Trust::Green;
        assert_ne!(a.signed_bytes(), c.signed_bytes());
        let mut d = a.clone();
        d.label.text = "X".into();
        assert_ne!(a.signed_bytes(), d.signed_bytes());
        let mut e = a.clone();
        e.zone = "lan".into();
        assert_ne!(a.signed_bytes(), e.signed_bytes());
    }

    #[test]
    fn every_trust_colour_is_distinct_and_has_text_colour() {
        use Trust::*;
        let all = [Red, Orange, Yellow, Green, Blue, Black];
        let set: std::collections::HashSet<_> = all.iter().map(|t| t.colour()).collect();
        assert_eq!(set.len(), 6);
        assert!(all.iter().all(|t| t.on_colour().starts_with('#')));
    }

    fn sample() -> Domain {
        Domain {
            id: "dom0123456789".into(),
            name: "work".into(),
            class: Class::Work,
            label: Class::Work.default_label(),
            zone: "work".into(),
            template: "debian".into(),
            template_version: 1,
            disposable: false,
            vm_id: "dom0123456789".into(),
            memory_mb: 1024,
            cpus: 1,
            vsock_cid: 1000,
            created_at: 0,
            sig: String::new(),
        }
    }
}
