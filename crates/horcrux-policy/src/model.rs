//! Data types of the policy engine. No I/O here.
use serde::{Deserialize, Serialize};
use std::fmt;

/// Reserved id of the network service VM (netvm lane).
pub const NET: &str = "net";
/// Reserved party: the owner's own screen (the console viewer window). `from = "work", to = "desktop"` is copy/file/link OUT of a domain
/// onto the owner's desktop, `from = "desktop", to = "work"` is paste/upload INTO it. Never matched by `*` or `label:`.
pub const DESKTOP: &str = "desktop";
/// The six trust labels (design section 4), lowest trust first.
pub const LABELS: [&str; 6] = ["red", "orange", "yellow", "green", "blue", "black"];

/// vsock ports the host broker listens on. A domain may connect to one only when policy gives it a rule of that kind.
pub const PORT_COPY: u32 = 4100;
pub const PORT_FILE: u32 = 4101;
pub const PORT_URL: u32 = 4102;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Decision {
    Deny,
    Ask,
    Allow,
}

impl fmt::Display for Decision {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Decision::Deny => "deny",
            Decision::Ask => "ask",
            Decision::Allow => "allow",
        })
    }
}

/// The three services between domains (design section 6).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ServiceKind {
    Clipboard,
    File,
    Url,
}

impl ServiceKind {
    pub const ALL: [ServiceKind; 3] = [ServiceKind::Clipboard, ServiceKind::File, ServiceKind::Url];
    pub fn port(self) -> u32 {
        match self {
            ServiceKind::Clipboard => PORT_COPY,
            ServiceKind::File => PORT_FILE,
            ServiceKind::Url => PORT_URL,
        }
    }
    pub fn from_port(p: u32) -> Option<ServiceKind> {
        Self::ALL.into_iter().find(|k| k.port() == p)
    }
    pub fn as_str(self) -> &'static str {
        match self {
            ServiceKind::Clipboard => "clipboard",
            ServiceKind::File => "file",
            ServiceKind::Url => "url",
        }
    }
}

impl fmt::Display for ServiceKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A network service a rule can allow.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum NetService {
    Dns,
    Http,
    Https,
    Ssh,
    Ntp,
    Icmp,
    Tcp(u16),
    Udp(u16),
}

impl NetService {
    pub fn parse(s: &str) -> Option<NetService> {
        Some(match s {
            "dns" => NetService::Dns,
            "http" => NetService::Http,
            "https" => NetService::Https,
            "ssh" => NetService::Ssh,
            "ntp" => NetService::Ntp,
            "icmp" => NetService::Icmp,
            _ => {
                let (proto, port) = s.split_once(':')?;
                let port: u16 = port.parse().ok().filter(|p| *p != 0)?;
                if port.to_string() != s.split_once(':')?.1 {
                    return None; // "0080", "+80"
                }
                match proto {
                    "tcp" => NetService::Tcp(port),
                    "udp" => NetService::Udp(port),
                    _ => return None,
                }
            }
        })
    }
}

impl fmt::Display for NetService {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            NetService::Dns => f.write_str("dns"),
            NetService::Http => f.write_str("http"),
            NetService::Https => f.write_str("https"),
            NetService::Ssh => f.write_str("ssh"),
            NetService::Ntp => f.write_str("ntp"),
            NetService::Icmp => f.write_str("icmp"),
            NetService::Tcp(p) => write!(f, "tcp:{p}"),
            NetService::Udp(p) => write!(f, "udp:{p}"),
        }
    }
}

/// One side of a rule.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum Selector {
    Any,
    Label(String),
    Domain(String),
}

impl Selector {
    pub fn parse(s: &str) -> Result<Selector, String> {
        if s == "*" {
            return Ok(Selector::Any);
        }
        if let Some(l) = s.strip_prefix("label:") {
            return if LABELS.contains(&l) {
                Ok(Selector::Label(l.to_string()))
            } else {
                Err(format!(
                    "unknown label {l:?} (one of {})",
                    LABELS.join(", ")
                ))
            };
        }
        if valid_id(s) {
            Ok(Selector::Domain(s.to_string()))
        } else {
            Err(format!(
                "{s:?} is not a domain id (a-z, 0-9 and '-', 1 to 32 characters), `label:<color>` or `*`"
            ))
        }
    }
    /// Higher is more specific.
    pub fn specificity(&self) -> u8 {
        match self {
            Selector::Any => 0,
            Selector::Label(_) => 1,
            Selector::Domain(_) => 2,
        }
    }
}

impl fmt::Display for Selector {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Selector::Any => f.write_str("*"),
            Selector::Label(l) => write!(f, "label:{l}"),
            Selector::Domain(d) => f.write_str(d),
        }
    }
}

pub fn valid_id(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 32
        && !s.starts_with('-')
        && !s.ends_with('-')
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rule {
    pub from: Selector,
    pub to: Selector,
    pub allow: Vec<NetService>,
    pub clipboard: Option<Decision>,
    pub file: Option<Decision>,
    pub url: Option<Decision>,
    /// 1-based line of the `[[rule]]` header, for diagnostics.
    pub line: usize,
}

impl Rule {
    pub fn service(&self, k: ServiceKind) -> Option<Decision> {
        match k {
            ServiceKind::Clipboard => self.clipboard,
            ServiceKind::File => self.file,
            ServiceKind::Url => self.url,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Ipv6Mode {
    /// Every IPv6 frame from a domain is dropped (default: nothing to spoof).
    Off,
    /// Link-local source must be the EUI-64 address of the host-assigned MAC; ND/RA/redirect rules apply.
    Eui64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AuditMode {
    All,
    Denied,
}

/// USB classes a device may be forwarded as (the `[[usb]]` rules). Keyboards, pointers and every other input device, hubs and audio
/// devices are NOT on this list and no rule can put them there: input reaches the host only through the input rule, audio goes through
/// the audio VM. A composite device that also shows an input interface is not forwarded at all (the whole device would be handed over).
pub const USB_FORWARD_CLASSES: [&str; 3] = ["storage", "video", "other"];

/// A device identity in a `[[usb]]` rule: `vvvv:pppp` or `vvvv:pppp:serial` (vendor and product in 4 lowercase hex digits).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct DeviceId {
    pub vid: String,
    pub pid: String,
    pub serial: Option<String>,
}

impl DeviceId {
    pub fn parse(s: &str) -> Result<DeviceId, String> {
        let hex4 = |x: &str| {
            x.len() == 4
                && x.bytes()
                    .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
        };
        let mut it = s.splitn(3, ':');
        let (vid, pid, serial) = (it.next().unwrap_or(""), it.next(), it.next());
        let Some(pid) = pid else {
            return Err(format!("{s:?} is not a device: write vendor:product (4 lowercase hex digits each), optionally :serial"));
        };
        if !hex4(vid) || !hex4(pid) {
            return Err(format!(
                "{s:?}: vendor and product are 4 lowercase hex digits each, like 0781:5567"
            ));
        }
        let serial = match serial {
            None => None,
            Some(x) if valid_serial(x) => Some(x.to_string()),
            Some(_) => {
                return Err(format!(
                    "{s:?}: a serial is 1 to 64 of letters, digits, space and . _ - + / ( )"
                ))
            }
        };
        Ok(DeviceId {
            vid: vid.into(),
            pid: pid.into(),
            serial,
        })
    }
    /// 1 = vendor:product, 2 = with serial
    pub fn specificity(&self) -> u8 {
        if self.serial.is_some() {
            2
        } else {
            1
        }
    }
}

impl fmt::Display for DeviceId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.serial {
            Some(s) => write!(f, "{}:{}:{s}", self.vid, self.pid),
            None => write!(f, "{}:{}", self.vid, self.pid),
        }
    }
}

/// The alphabet the host keeps of a serial the (untrusted) USB VM reports: see `horcrux-svcvm` `proto::sanitize`.
pub fn valid_serial(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 64
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || " ._-+/()".contains(c))
}

/// `[[usb]]`: may a device (of this class, of this identity) be handed to this domain? Default deny.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UsbRule {
    pub domain: Selector,
    pub class: Option<String>,
    pub device: Option<DeviceId>,
    pub decision: Decision,
    pub line: usize,
}

/// `[[mic]]`: may this domain record from the microphone? Default deny. Playback is not governed here.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MicRule {
    pub domain: Selector,
    pub decision: Decision,
    pub line: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Policy {
    pub ipv6: Ipv6Mode,
    pub audit: AuditMode,
    pub rules: Vec<Rule>,
    #[serde(default)]
    pub usb: Vec<UsbRule>,
    #[serde(default)]
    pub mic: Vec<MicRule>,
}

impl Default for Policy {
    fn default() -> Self {
        Policy {
            ipv6: Ipv6Mode::Off,
            audit: AuditMode::All,
            rules: vec![],
            usb: vec![],
            mic: vec![],
        }
    }
}

/// A host-side network port of a domain (QEMU tap / vnet device).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TapView {
    pub ifname: String,
    /// The MAC the HOST assigned. Anything else from this port is spoofed.
    pub mac: String,
    pub ipv4: Option<String>,
    pub bridge: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DomainView {
    pub id: String,
    pub label: String,
    /// `None` for a domain without any NIC (vault).
    pub taps: Vec<TapView>,
    pub vsock_cid: Option<u32>,
    /// The network service VM. Subject to the same MAC pinning, but it serves DHCP and forwards other addresses.
    #[serde(default)]
    pub is_netvm: bool,
    /// The VM that backs the domain (host-side id, used to reach its guest tools port). Not needed by the compiler.
    #[serde(default)]
    pub vm_id: Option<String>,
}

pub trait DomainSource {
    fn domains(&self) -> Vec<DomainView>;
}

impl DomainSource for Vec<DomainView> {
    fn domains(&self) -> Vec<DomainView> {
        self.clone()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Diagnostic {
    /// 1-based line (0 = whole file).
    pub line: usize,
    pub message: String,
}

impl fmt::Display for Diagnostic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.line == 0 {
            write!(f, "{}", self.message)
        } else {
            write!(f, "line {}: {}", self.line, self.message)
        }
    }
}
