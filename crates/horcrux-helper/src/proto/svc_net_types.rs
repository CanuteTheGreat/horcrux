//! Values for the DHCP/DNS server, the management link tool and the rollback timer. A DHCP network is not text: it is typed fields,
//! and the helper writes the `dnsmasq` configuration itself, so no option the API did not name can appear in it (no `conf-dir`, no
//! `dhcp-script`, no `user`). The management link record is typed the same way and written to the tool's stdin by the helper.
use super::{clip, IfName, ProtoError};
use serde::{Deserialize, Serialize};
use std::net::{IpAddr, Ipv4Addr};

pub const MAX_DHCP_ENTRIES: usize = 1024;
pub const MAX_DNS_SERVERS: usize = 8;
pub const MAX_MGMT_NICS: usize = 16;

fn label(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 63
        && !s.starts_with('-')
        && !s.ends_with('-')
        && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
}

checked_string!(
    /// A DNS name: labels of letters, digits and `-` (no leading or trailing `-`), at most 253 characters. No `/`, `,`, `=`,
    /// whitespace or newline: it cannot end a configuration line or start another option.
    DnsName,
    |s| !s.is_empty() && s.len() <= 253 && s.split('.').all(label),
    "a DNS name"
);
checked_string!(
    /// One DNS label (a host name).
    DnsLabel,
    label,
    "a host name"
);
checked_string!(
    /// `12h`, `30m`, `3600`, `45s`, `2d` or `infinite`.
    LeaseTime,
    |s| s == "infinite"
        || (s.len() <= 10
            && s.is_ascii()
            && s.chars().next().is_some_and(|c| c.is_ascii_digit())
            && s[..s.len() - 1].chars().all(|c| c.is_ascii_digit())
            && s.chars()
                .last()
                .is_some_and(|c| c.is_ascii_digit() || "smhd".contains(c))),
    "a lease time"
);
checked_string!(
    /// A unicast MAC address in lower case, `aa:bb:cc:dd:ee:ff`.
    MacAddr,
    |s| {
        let p: Vec<&str> = s.split(':').collect();
        p.len() == 6
            && p.iter()
                .all(|x| x.len() == 2 && x.chars().all(|c| matches!(c, '0'..='9' | 'a'..='f')))
            && u8::from_str_radix(p[0], 16).is_ok_and(|b| b & 1 == 0)
    },
    "a MAC address"
);
checked_string!(
    /// An IP address with a prefix length (`192.0.2.10/24`, `2001:db8::1/64`).
    CidrAddr,
    |s| s.split_once('/').is_some_and(|(ip, len)| {
        ip.parse::<IpAddr>().is_ok_and(|ip| {
            len.parse::<u8>()
                .is_ok_and(|l| l <= if ip.is_ipv4() { 32 } else { 128 })
        })
    }),
    "an address with a prefix length"
);
checked_string!(
    /// An interface name, or empty (none).
    OptIfName,
    |s| s.is_empty() || horcrux_common::valid_ifname(s),
    "an interface name or empty"
);

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StaticLeaseWire {
    pub mac: MacAddr,
    pub ip: Ipv4Addr,
    #[serde(default)]
    pub hostname: Option<DnsLabel>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DnsRecordWire {
    pub name: DnsName,
    pub ip: IpAddr,
}

/// What one `dnsmasq` serves: a bridge or VLAN interface of this node, the server's own address, the dynamic range, what is handed
/// out to the clients.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DnsmasqNet {
    /// Names the files (`<id>.conf`, `<id>.pid`, `<id>.leases`).
    pub id: IfName,
    pub iface: IfName,
    pub address: Ipv4Addr,
    pub prefix: u8,
    pub range_start: Ipv4Addr,
    pub range_end: Ipv4Addr,
    #[serde(default)]
    pub gateway: Option<Ipv4Addr>,
    #[serde(default)]
    pub dns_servers: Vec<IpAddr>,
    #[serde(default)]
    pub upstream_dns: Vec<IpAddr>,
    #[serde(default)]
    pub domain: Option<DnsName>,
    pub lease_time: LeaseTime,
    pub dns_enabled: bool,
    #[serde(default)]
    pub static_leases: Vec<StaticLeaseWire>,
    #[serde(default)]
    pub dns_records: Vec<DnsRecordWire>,
}

fn mask(len: u8) -> u32 {
    u32::MAX << (32 - u32::from(len))
}
fn within(ip: Ipv4Addr, net: Ipv4Addr, len: u8) -> bool {
    u32::from(ip) & mask(len) == u32::from(net) & mask(len)
}

impl DnsmasqNet {
    /// The relations between the fields (the types already hold each field to its character class).
    pub fn check(&self) -> Result<(), String> {
        if !(8..=30).contains(&self.prefix) {
            return Err(format!("prefix length /{} is outside /8../30", self.prefix));
        }
        let (a, s, e) = (self.address, self.range_start, self.range_end);
        if !within(s, a, self.prefix) || !within(e, a, self.prefix) {
            return Err("the dynamic range lies outside the server's network".into());
        }
        if u32::from(s) > u32::from(e) {
            return Err("range_start is after range_end".into());
        }
        if (u32::from(s)..=u32::from(e)).contains(&u32::from(a)) {
            return Err("the server address is inside the dynamic range".into());
        }
        if let Some(g) = self.gateway {
            if !within(g, a, self.prefix) {
                return Err("the gateway lies outside the server's network".into());
            }
        }
        if self.dns_servers.len() > MAX_DNS_SERVERS || self.upstream_dns.len() > MAX_DNS_SERVERS {
            return Err("too many DNS servers".into());
        }
        if self.static_leases.len() > MAX_DHCP_ENTRIES || self.dns_records.len() > MAX_DHCP_ENTRIES
        {
            return Err("too many static leases or DNS records".into());
        }
        let (mut macs, mut ips, mut names) = (
            std::collections::HashSet::new(),
            std::collections::HashSet::new(),
            std::collections::HashSet::new(),
        );
        for l in &self.static_leases {
            if !within(l.ip, a, self.prefix) || l.ip == a {
                return Err(format!(
                    "static lease {} is outside the network or the server's own",
                    l.ip
                ));
            }
            if !macs.insert(l.mac.as_str()) || !ips.insert(l.ip) {
                return Err("two static leases share a MAC address or an address".into());
            }
            if let Some(h) = &l.hostname {
                if !names.insert(h.as_str()) {
                    return Err("two static leases share a host name".into());
                }
            }
        }
        Ok(())
    }
}

macro_rules! wire_names {
    ($name:ident, $($variant:ident => $wire:literal),+ $(,)?) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
        pub enum $name {
            $(#[serde(rename = $wire)] $variant),+
        }
        impl $name {
            pub fn as_str(self) -> &'static str {
                match self { $(Self::$variant => $wire),+ }
            }
        }
    };
}

wire_names!(BondMode,
    ActiveBackup => "active-backup", Lacp => "802.3ad", BalanceAlb => "balance-alb", BalanceTlb => "balance-tlb",
    BalanceXor => "balance-xor", BalanceRr => "balance-rr", Broadcast => "broadcast",
);
wire_names!(HashPolicy,
    Layer2 => "layer2", Layer23 => "layer2+3", Layer34 => "layer3+4", Encap23 => "encap2+3", Encap34 => "encap3+4",
    VlanSrcmac => "vlan+srcmac",
);
wire_names!(LacpRate, Slow => "slow", Fast => "fast");
wire_names!(AddrMode, Dhcp => "dhcp", Static => "static");
wire_names!(NetStack, Dhcpcd => "dhcpcd", NetworkManager => "networkmanager");
wire_names!(GuardConfirm, Auto => "auto", Manual => "manual");
wire_names!(GuardVerb, Confirm => "confirm", Rollback => "rollback");

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BondSpecWire {
    pub name: IfName,
    pub mode: BondMode,
    pub miimon: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub xmit_hash_policy: Option<HashPolicy>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lacp_rate: Option<LacpRate>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub primary: Option<IfName>,
}

/// The management link record: the JSON the tool reads on its stdin is this struct, serialised by the helper.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MgmtRecordWire {
    pub version: u32,
    pub interfaces: Vec<IfName>,
    #[serde(default)]
    pub bond: Option<BondSpecWire>,
    #[serde(default)]
    pub vlan: Option<u16>,
    pub address_interface: OptIfName,
    pub mode: AddrMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub address: Option<CidrAddr>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gateway: Option<IpAddr>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dns: Vec<IpAddr>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stack: Option<NetStack>,
}

impl MgmtRecordWire {
    pub fn check(&self) -> Result<(), ProtoError> {
        let bad = |m: &str| Err(ProtoError::Refused(clip(m)));
        if self.version != 1 {
            return bad("record version");
        }
        if self.interfaces.is_empty() || self.interfaces.len() > MAX_MGMT_NICS {
            return bad("number of NICs out of range");
        }
        let mut seen = std::collections::HashSet::new();
        if !self.interfaces.iter().all(|i| seen.insert(i.as_str())) {
            return bad("a NIC is listed twice");
        }
        if self.vlan.is_some_and(|v| !(1..=4094).contains(&v)) {
            return bad("VLAN id out of range");
        }
        if let Some(b) = self.bond.as_ref().filter(|_| self.interfaces.len() > 1) {
            if !(1..=60000).contains(&b.miimon) {
                return bad("bond miimon out of range");
            }
            if self.interfaces.iter().any(|i| i == &b.name) {
                return bad("bond named like a member");
            }
            if b.primary
                .as_ref()
                .is_some_and(|p| !self.interfaces.contains(p))
            {
                return bad("bond primary is not a member");
            }
        }
        if self.mode == AddrMode::Static && self.address.is_none() {
            return bad("static mode needs an address");
        }
        if self.dns.len() > MAX_DNS_SERVERS {
            return bad("too many DNS servers");
        }
        Ok(())
    }
}
