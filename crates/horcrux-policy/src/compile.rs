//! Policy + the host's domain list -> enforcement: an nftables ruleset (bridge family, one table), the service table
//! and the vsock allow-list. Pure; nothing is installed here (see `store`).
use crate::model::*;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write;

pub const TABLE: &str = "hx_policy";
/// Zone bridges are named `hxz-<zone>` (domains lane, docs: occlumency-shared/domains.md). Ports on them that we do not know are dropped.
pub const ZONE_BRIDGE_GLOB: &str = "hxz-*";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VsockAllow {
    pub domain: String,
    pub cid: u32,
    /// Broker ports this CID may connect to (a subset of 4100..=4102). Everything else is refused.
    pub ports: Vec<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NetAllow {
    pub from: String,
    pub to: String,
    pub service: NetService,
    pub rule_line: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SvcEntry {
    pub decision: Decision,
    pub rule_line: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DomainSnap {
    pub id: String,
    pub label: String,
    pub has_nic: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Compiled {
    pub nft: String,
    pub net: Vec<NetAllow>,
    /// Only `ask` and `allow` entries; a missing entry is a deny.
    pub services: BTreeMap<String, SvcEntry>,
    pub vsock: Vec<VsockAllow>,
    pub domains: Vec<DomainSnap>,
    pub ipv6: Ipv6Mode,
    pub audit: AuditMode,
    pub warnings: Vec<String>,
    /// The device rules, checked against the domain list. Absent in a state file written before they existed = none = deny.
    #[serde(default)]
    pub usb: Vec<UsbRule>,
    #[serde(default)]
    pub mic: Vec<MicRule>,
}

pub fn svc_key(from: &str, to: &str, k: ServiceKind) -> String {
    format!("{from}>{to}:{k}")
}

impl Compiled {
    pub fn decide(&self, from: &str, to: &str, k: ServiceKind) -> (Decision, Option<usize>) {
        match self.services.get(&svc_key(from, to, k)) {
            Some(e) => (e.decision, Some(e.rule_line)),
            None => (Decision::Deny, None),
        }
    }
    fn label_of(&self, id: &str) -> Option<&str> {
        self.domains
            .iter()
            .find(|x| x.id == id)
            .map(|x| x.label.as_str())
    }
    /// May this device be handed to this domain? A domain the policy does not know, and a vault, get nothing.
    pub fn decide_usb(
        &self,
        domain: &str,
        q: &crate::devices::UsbQuery,
    ) -> crate::devices::Verdict {
        match self.label_of(domain) {
            None => crate::devices::Verdict {
                decision: Decision::Deny,
                line: None,
                reason: format!("{domain:?} is not a known domain"),
            },
            Some("black") => crate::devices::Verdict {
                decision: Decision::Deny,
                line: None,
                reason: "a vault accepts no device".into(),
            },
            Some(label) => crate::devices::usb_verdict(
                &self.usb,
                &crate::devices::UsbQuery {
                    domain,
                    label,
                    ..*q
                },
            ),
        }
    }
    /// May this domain record from the microphone?
    pub fn decide_mic(&self, domain: &str) -> crate::devices::Verdict {
        match self.label_of(domain) {
            None => crate::devices::Verdict {
                decision: Decision::Deny,
                line: None,
                reason: format!("{domain:?} is not a known domain"),
            },
            Some("black") => crate::devices::Verdict {
                decision: Decision::Deny,
                line: None,
                reason: "a vault never records".into(),
            },
            Some(label) => crate::devices::mic_verdict(&self.mic, domain, label),
        }
    }
    pub fn vsock_for_cid(&self, cid: u32) -> Option<&VsockAllow> {
        self.vsock.iter().find(|v| v.cid == cid)
    }
}

fn is_vault(d: &DomainView) -> bool {
    d.label == "black" && !d.is_netvm
}

/// The owner's screen as a party of a rule (no ports, no CID, never in the domain list).
fn desktop_view() -> DomainView {
    DomainView {
        id: DESKTOP.into(),
        label: DESKTOP.into(),
        taps: vec![],
        vsock_cid: None,
        is_netvm: false,
        vm_id: None,
    }
}

fn sel_matches(s: &Selector, d: &DomainView) -> bool {
    match s {
        Selector::Any => !d.is_netvm,
        Selector::Label(l) => &d.label == l && !d.is_netvm,
        Selector::Domain(i) => &d.id == i,
    }
}

fn valid_ifname(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 15
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}

fn norm_mac(s: &str) -> Option<String> {
    let p: Vec<&str> = s.split(':').collect();
    if p.len() != 6
        || p.iter()
            .any(|x| x.len() != 2 || !x.bytes().all(|b| b.is_ascii_hexdigit()))
    {
        return None;
    }
    Some(s.to_ascii_lowercase())
}

/// fe80::/64 address derived from a MAC (EUI-64), as nft accepts it.
pub fn eui64_link_local(mac: &str) -> Option<String> {
    let b: Vec<u8> = norm_mac(mac)?
        .split(':')
        .map(|x| u8::from_str_radix(x, 16).unwrap())
        .collect();
    let (b0, b1, b2, b3, b4, b5) = (b[0] ^ 2, b[1], b[2], b[3], b[4], b[5]);
    Some(format!(
        "fe80::{:x}:{:x}:{:x}:{:x}",
        (u16::from(b0) << 8) | u16::from(b1),
        (u16::from(b2) << 8) | 0xff,
        (0xfeu16 << 8) | u16::from(b3),
        (u16::from(b4) << 8) | u16::from(b5)
    ))
}

fn d(line: usize, m: impl Into<String>) -> Diagnostic {
    Diagnostic {
        line,
        message: m.into(),
    }
}

/// Check the domain list itself (it comes from another lane, so it is not trusted to be well formed).
fn check_domains(domains: &[DomainView], errs: &mut Vec<Diagnostic>) {
    let mut ids = BTreeSet::new();
    let mut ifs = BTreeSet::new();
    let mut macs = BTreeSet::new();
    let mut cids = BTreeSet::new();
    for dv in domains {
        if dv.id == DESKTOP {
            errs.push(d(0, "the id `desktop` is reserved for the owner's screen"));
        }
        if !(valid_id(&dv.id) || dv.id == NET) {
            errs.push(d(0, format!("domain id {:?} is not valid", dv.id)));
        }
        if !ids.insert(dv.id.clone()) {
            errs.push(d(0, format!("domain {} is listed twice", dv.id)));
        }
        if dv.is_netvm != (dv.id == NET) {
            errs.push(d(
                0,
                format!(
                    "domain {}: only the network VM may use the id `net` (and it must)",
                    dv.id
                ),
            ));
        }
        if !LABELS.contains(&dv.label.as_str()) && !dv.is_netvm {
            errs.push(d(
                0,
                format!("domain {} has unknown label {:?}", dv.id, dv.label),
            ));
        }
        if is_vault(dv) && !dv.taps.is_empty() {
            errs.push(d(
                0,
                format!(
                    "domain {} is a vault (black) but has a network port; refusing",
                    dv.id
                ),
            ));
        }
        if let Some(c) = dv.vsock_cid {
            if c < 3 || c == u32::MAX {
                errs.push(d(0, format!("domain {} has reserved vsock CID {c}", dv.id)));
            } else if !cids.insert(c) {
                errs.push(d(0, format!("vsock CID {c} is used by two domains")));
            }
        }
        for t in &dv.taps {
            if !valid_ifname(&t.ifname) || !valid_ifname(&t.bridge) {
                errs.push(d(
                    0,
                    format!(
                        "domain {}: bad interface name {:?}/{:?}",
                        dv.id, t.ifname, t.bridge
                    ),
                ));
            }
            if !ifs.insert(t.ifname.clone()) {
                errs.push(d(
                    0,
                    format!("interface {} belongs to two domains", t.ifname),
                ));
            }
            match norm_mac(&t.mac) {
                None => errs.push(d(0, format!("domain {}: bad MAC {:?}", dv.id, t.mac))),
                Some(m) => {
                    if !macs.insert(m) {
                        errs.push(d(0, format!("MAC {} is used by two ports", t.mac)));
                    }
                }
            }
            if let Some(ip) = &t.ipv4 {
                if ip.parse::<std::net::Ipv4Addr>().is_err() {
                    errs.push(d(0, format!("domain {}: bad IPv4 {:?}", dv.id, ip)));
                }
            }
        }
    }
}

type PairKey = (String, String);

pub fn compile(policy: &Policy, domains: &[DomainView]) -> Result<Compiled, Vec<Diagnostic>> {
    let mut errs = Vec::new();
    check_domains(domains, &mut errs);
    if !errs.is_empty() {
        return Err(errs);
    }
    let by_id: BTreeMap<&str, &DomainView> = domains.iter().map(|x| (x.id.as_str(), x)).collect();
    let mut warnings = Vec::new();

    // (from,to) -> network services (union) and per-kind decisions (most specific rule wins)
    let mut net: BTreeMap<PairKey, BTreeMap<NetService, usize>> = BTreeMap::new();
    let mut svc: BTreeMap<(PairKey, ServiceKind), (u8, Decision, usize)> = BTreeMap::new();

    for r in &policy.rules {
        // Selectors naming a domain that does not exist
        let mut bad = false;
        for (name, s) in [("from", &r.from), ("to", &r.to)] {
            if let Selector::Domain(i) = s {
                if !by_id.contains_key(i.as_str()) && i != DESKTOP {
                    errs.push(d(r.line, format!("{name} names unknown domain {i:?}")));
                    bad = true;
                }
            }
        }
        if bad {
            continue;
        }
        let explicit_to_vault = matches!(&r.to, Selector::Domain(i) if i != DESKTOP && is_vault(by_id[i.as_str()]))
            || matches!(&r.to, Selector::Label(l) if l == "black");
        let explicit_from_vault = matches!(&r.from, Selector::Domain(i) if i != DESKTOP && is_vault(by_id[i.as_str()]))
            || matches!(&r.from, Selector::Label(l) if l == "black");
        let grants_net = !r.allow.is_empty();
        let grant = |k: ServiceKind| matches!(r.service(k), Some(Decision::Allow | Decision::Ask));
        let grants_any_svc = ServiceKind::ALL.iter().any(|k| grant(*k));
        if matches!(&r.from, Selector::Domain(i) if i == NET) {
            if grants_net || grants_any_svc {
                errs.push(d(r.line, "the network VM `net` cannot start connections or services toward domains (replies to a domain's own connections are allowed automatically)"));
            }
            continue;
        }
        let to_net = matches!(&r.to, Selector::Domain(i) if i == NET);
        if to_net && grants_any_svc {
            errs.push(d(r.line, "clipboard, file and url cannot target `net`; only network services (allow = [...])"));
        }
        if explicit_to_vault && (grants_net || grants_any_svc) {
            errs.push(d(r.line, "a vault (black) accepts nothing: it has no network and no service may deliver into it; use allow = [] for an explicit \"nothing in\""));
        }
        if explicit_from_vault
            && (grants_net || grant(ServiceKind::File) || grant(ServiceKind::Url))
        {
            errs.push(d(r.line, "a vault (black) has no network and never sends files or links; only `clipboard` may leave it"));
        }
        let from_desk = matches!(&r.from, Selector::Domain(i) if i == DESKTOP);
        let to_desk = matches!(&r.to, Selector::Domain(i) if i == DESKTOP);
        if (from_desk || to_desk) && grants_net {
            errs.push(d(r.line, "`desktop` (the owner's screen) takes part in clipboard, file and url rules only, not network services"));
        }
        if from_desk && to_desk {
            errs.push(d(r.line, "from and to are both `desktop`"));
        }
        let explicit_from =
            !matches!(r.from, Selector::Any) && !matches!(r.from, Selector::Label(_));
        let explicit_to = !matches!(r.to, Selector::Any) && !matches!(r.to, Selector::Label(_));
        let desk = desktop_view();
        let pick = |s: &Selector| -> Vec<DomainView> {
            match s {
                Selector::Domain(i) if i == DESKTOP => vec![desk.clone()],
                _ => domains
                    .iter()
                    .filter(|x| sel_matches(s, x))
                    .cloned()
                    .collect(),
            }
        };
        let (froms, tos) = (pick(&r.from), pick(&r.to));
        for a in froms.iter() {
            for b in tos.iter() {
                if a.id == b.id {
                    if explicit_from && explicit_to && (grants_net || grants_any_svc) {
                        errs.push(d(r.line, format!("from and to are both {}", a.id)));
                    }
                    continue;
                }
                let pair = (a.id.clone(), b.id.clone());
                if grants_net && !from_desk && !to_desk {
                    if a.taps.is_empty() || b.taps.is_empty() {
                        if explicit_from
                            && explicit_to
                            && !explicit_to_vault
                            && !explicit_from_vault
                        {
                            errs.push(d(r.line, format!("{} -> {}: a domain without a network port cannot take part in network rules", a.id, b.id)));
                        }
                    } else if !(is_vault(a) || is_vault(b)) {
                        let e = net.entry(pair.clone()).or_default();
                        for s in &r.allow {
                            e.entry(*s).or_insert(r.line);
                        }
                    }
                }
                if b.is_netvm || a.is_netvm {
                    continue;
                }
                for k in ServiceKind::ALL {
                    let Some(dec) = r.service(k) else { continue };
                    if is_vault(b) && !explicit_to_vault {
                        continue; // wildcard rules skip the vault silently
                    }
                    if is_vault(a) && k != ServiceKind::Clipboard {
                        continue;
                    }
                    if is_vault(b) || (is_vault(a) && k != ServiceKind::Clipboard) {
                        continue;
                    }
                    let spec = r.from.specificity() + r.to.specificity();
                    match svc.get(&(pair.clone(), k)) {
                        Some((s0, d0, l0)) if *s0 == spec && *d0 != dec => errs.push(d(
                            r.line,
                            format!(
                                "{} -> {} {}: lines {} and {} disagree at the same specificity",
                                a.id, b.id, k, l0, r.line
                            ),
                        )),
                        Some((s0, _, _)) if *s0 > spec => {}
                        _ => {
                            svc.insert((pair.clone(), k), (spec, dec, r.line));
                        }
                    }
                }
            }
        }
    }
    if !errs.is_empty() {
        errs.sort_by_key(|e| e.line);
        errs.dedup();
        return Err(errs);
    }

    let mut services = BTreeMap::new();
    for (((a, b), k), (_, dec, line)) in &svc {
        if *dec != Decision::Deny {
            services.insert(
                svc_key(a, b, *k),
                SvcEntry {
                    decision: *dec,
                    rule_line: *line,
                },
            );
        }
    }
    let mut net_list = Vec::new();
    for ((a, b), m) in &net {
        for (s, line) in m {
            net_list.push(NetAllow {
                from: a.clone(),
                to: b.clone(),
                service: *s,
                rule_line: *line,
            });
        }
    }
    let mut vsock = Vec::new();
    for dv in domains {
        let Some(cid) = dv.vsock_cid else { continue };
        let mut ports = BTreeSet::new();
        for key in services.keys() {
            if let Some((from, rest)) = key.split_once('>') {
                if from == dv.id && !rest.starts_with(&format!("{DESKTOP}:")) {
                    if let Some((_, kind)) = rest.rsplit_once(':') {
                        let k = match kind {
                            "clipboard" => ServiceKind::Clipboard,
                            "file" => ServiceKind::File,
                            _ => ServiceKind::Url,
                        };
                        ports.insert(k.port());
                    }
                }
            }
        }
        if !ports.is_empty() {
            vsock.push(VsockAllow {
                domain: dv.id.clone(),
                cid,
                ports: ports.into_iter().collect(),
            });
        }
    }
    for dv in domains {
        if dv.vsock_cid.is_none()
            && !dv.is_netvm
            && services
                .keys()
                .any(|k| k.starts_with(&format!("{}>", dv.id)))
        {
            warnings.push(format!(
                "domain {} has services in the policy but no vsock CID; they cannot be used",
                dv.id
            ));
        }
        if !dv.is_netvm
            && policy.ipv6 == Ipv6Mode::Off
            && !dv.taps.is_empty()
            && dv.taps.iter().all(|t| t.ipv4.is_none())
        {
            warnings.push(format!(
                "domain {}: IPv4 address not pinned, only its MAC is enforced",
                dv.id
            ));
        }
    }
    for (what, sel, line) in policy
        .usb
        .iter()
        .map(|r| ("usb", &r.domain, r.line))
        .chain(policy.mic.iter().map(|r| ("mic", &r.domain, r.line)))
    {
        match sel {
            Selector::Domain(i) if !by_id.contains_key(i.as_str()) => {
                errs.push(d(line, format!("{what} rule names unknown domain {i:?}")))
            }
            Selector::Domain(i) if is_vault(by_id[i.as_str()]) => {
                errs.push(d(line, format!("a vault (black) accepts no device and never records: {what} rule for {i:?}")))
            }
            Selector::Domain(i) if by_id[i.as_str()].is_netvm => {
                errs.push(d(line, format!("the network VM cannot take part in {what} rules ({i:?})")))
            }
            Selector::Label(l) if l == "black" => {
                errs.push(d(line, format!("a vault (black) accepts no device and never records: {what} rule for label:black")))
            }
            _ => {}
        }
    }
    if !errs.is_empty() {
        return Err(errs);
    }
    let nft = render_nft(policy, domains, &net_list);
    Ok(Compiled {
        usb: policy.usb.clone(),
        mic: policy.mic.clone(),
        nft,
        net: net_list,
        services,
        vsock,
        domains: domains
            .iter()
            .map(|x| DomainSnap {
                id: x.id.clone(),
                label: x.label.clone(),
                has_nic: !x.taps.is_empty(),
            })
            .collect(),
        ipv6: policy.ipv6,
        audit: policy.audit,
        warnings,
    })
}

fn l4(s: NetService) -> Vec<(&'static str, String)> {
    // (family tag, match text) without the verdict
    match s {
        NetService::Dns => vec![
            ("tcp", "tcp dport 53".into()),
            ("udp", "udp dport 53".into()),
        ],
        NetService::Http => vec![("tcp", "tcp dport 80".into())],
        NetService::Https => vec![
            ("tcp", "tcp dport 443".into()),
            ("udp", "udp dport 443".into()),
        ],
        NetService::Ssh => vec![("tcp", "tcp dport 22".into())],
        NetService::Ntp => vec![("udp", "udp dport 123".into())],
        NetService::Icmp => vec![(
            "icmp",
            "icmp type { echo-request, echo-reply, destination-unreachable, time-exceeded }".into(),
        )],
        NetService::Tcp(p) => vec![("tcp", format!("tcp dport {p}"))],
        NetService::Udp(p) => vec![("udp", format!("udp dport {p}"))],
    }
}

fn render_nft(policy: &Policy, domains: &[DomainView], net: &[NetAllow]) -> String {
    stamp(render_body(policy, domains, net))
}

/// Name of the empty chain that marks which ruleset is in the kernel. Derived from the ruleset text itself, so "the table
/// in the kernel is the one we compiled" can be checked with one `nft list table` (see `Store::enforced`).
pub fn stamp_name(body: &str) -> String {
    use sha2::{Digest, Sha256};
    format!(
        "gen_{}",
        &hex::encode(Sha256::digest(body.as_bytes()))[..16]
    )
}

fn stamp(mut body: String) -> String {
    let name = stamp_name(&body);
    // the table's closing brace is the last `}` line
    let end = body.rfind("}\n").expect("table end");
    body.insert_str(end, &format!("  chain {name} {{ }}\n"));
    body
}

fn render_body(policy: &Policy, domains: &[DomainView], net: &[NetAllow]) -> String {
    let mut o = String::new();
    let v6 = policy.ipv6 == Ipv6Mode::Eui64;
    let taps: Vec<(&DomainView, &TapView)> = domains
        .iter()
        .flat_map(|x| x.taps.iter().map(move |t| (x, t)))
        .collect();
    let quoted = |it: &mut dyn Iterator<Item = &str>| {
        it.map(|s| format!("\"{s}\""))
            .collect::<Vec<_>>()
            .join(", ")
    };

    let _ = writeln!(
        o,
        "# generated by horcrux-policy; do not edit (atomic: one nft transaction)"
    );
    // "table X" first so the delete cannot fail on a missing table; the whole file is ONE transaction
    let _ = writeln!(o, "table bridge {TABLE}\ndelete table bridge {TABLE}");
    let _ = writeln!(o, "table bridge {TABLE} {{");
    // The sets always exist (empty when no domain has a port yet), so the fail-closed rule below always compiles.
    let elems = |names: Vec<&str>| {
        if names.is_empty() {
            String::new()
        } else {
            format!(" elements = {{ {} }}", quoted(&mut names.into_iter()))
        }
    };
    let _ = writeln!(
        o,
        "  set taps {{ type ifname;{} }}",
        elems(taps.iter().map(|(_, t)| t.ifname.as_str()).collect())
    );
    let _ = writeln!(
        o,
        "  set netvm_taps {{ type ifname;{} }}",
        elems(
            taps.iter()
                .filter(|(x, _)| x.is_netvm)
                .map(|(_, t)| t.ifname.as_str())
                .collect()
        )
    );
    // per-port anti-spoof chains
    let _ = writeln!(
        o,
        "  chain prerouting {{ type filter hook prerouting priority -200; policy accept;"
    );
    // FAIL CLOSED: a port on a zone bridge that this ruleset does not know (a domain that started after the last refresh)
    // gets nothing through until the next refresh adds its rules.
    let _ = writeln!(
        o,
        "    meta ibrname \"{ZONE_BRIDGE_GLOB}\" iifname != @taps counter drop comment \"unknown port on a zone bridge (fail closed)\""
    );
    for (i, (_, t)) in taps.iter().enumerate() {
        let _ = writeln!(o, "    iifname \"{}\" jump port_{i}", t.ifname);
    }
    let _ = writeln!(o, "  }}");
    for (i, (dv, t)) in taps.iter().enumerate() {
        let mac = norm_mac(&t.mac).unwrap();
        let _ = writeln!(o, "  chain port_{i} {{ # {} port {}", dv.id, t.ifname);
        let _ = writeln!(
            o,
            "    ether saddr != {mac} counter drop comment \"spoofed MAC\""
        );
        let _ = writeln!(
            o,
            "    limit rate over 20000/second burst 5000 packets counter drop comment \"flood\""
        );
        let allowed = if v6 {
            "{ arp, ip, ip6 }"
        } else {
            "{ arp, ip }"
        };
        let _ = writeln!(o, "    ether type != {allowed} counter drop comment \"VLAN tag, STP, LLDP or other non-IP frame\"");
        let _ = writeln!(o, "    ether daddr & 01:00:00:00:00:00 == 01:00:00:00:00:00 limit rate over 500/second burst 200 packets counter drop comment \"multicast/broadcast flood\"");
        let _ = writeln!(
            o,
            "    ether type arp arp saddr ether != {mac} counter drop comment \"ARP spoof (MAC)\""
        );
        if !dv.is_netvm {
            if let Some(ip) = &t.ipv4 {
                let _ = writeln!(o, "    ether type arp arp saddr ip != {{ {ip}, 0.0.0.0 }} counter drop comment \"ARP spoof (IP)\"");
                let _ = writeln!(o, "    ether type ip ip saddr != {{ {ip}, 0.0.0.0 }} counter drop comment \"IP spoof\"");
            }
            let _ = writeln!(o, "    ether type ip ip protocol udp udp sport 67 counter drop comment \"rogue DHCP server\"");
        }
        if v6 {
            let ll = eui64_link_local(&t.mac).unwrap();
            let ll_hex = format!(
                "0x{:032x}",
                u128::from(ll.parse::<std::net::Ipv6Addr>().unwrap())
            );
            let _ = writeln!(o, "    ether type ip6 ip6 saddr != {{ ::, {ll} }} counter drop comment \"IPv6 source not the EUI-64 link-local\"");
            let _ = writeln!(o, "    ether type ip6 icmpv6 type {{ nd-router-advert, nd-redirect }} counter drop comment \"router advertisement/redirect from a domain\"");
            let _ = writeln!(o, "    ether type ip6 icmpv6 type nd-neighbor-advert @th,64,128 != {ll_hex} counter drop comment \"ND spoof\"");
        }
        let _ = writeln!(o, "  }}");
    }
    // forward: default deny between ports
    let _ = writeln!(
        o,
        "  chain forward {{ type filter hook forward priority -200; policy accept;"
    );
    let _ = writeln!(
        o,
        "    meta ibrname \"{ZONE_BRIDGE_GLOB}\" oifname != @taps counter drop comment \"unknown egress port on a zone bridge (fail closed)\""
    );
    if !taps.is_empty() {
        let _ = writeln!(o, "    ct state invalid iifname @taps counter drop");
        let _ = writeln!(o, "    ct state established,related accept");
        let has_netvm = taps.iter().any(|(x, _)| x.is_netvm);
        if has_netvm {
            // infrastructure: ARP, DHCP, ND between a domain port and the network VM port
            let _ = writeln!(
                o,
                "    iifname @taps oifname @netvm_taps ether type arp accept"
            );
            let _ = writeln!(
                o,
                "    iifname @netvm_taps oifname @taps ether type arp accept"
            );
            let _ = writeln!(o, "    iifname @taps oifname @netvm_taps ether type ip ip protocol udp udp sport 68 udp dport 67 accept");
            let _ = writeln!(o, "    iifname @netvm_taps oifname @taps ether type ip ip protocol udp udp sport 67 udp dport 68 accept");
            if v6 {
                let _ = writeln!(o, "    iifname @taps oifname @netvm_taps ether type ip6 icmpv6 type {{ nd-neighbor-solicit, nd-neighbor-advert, nd-router-solicit }} ip6 hoplimit 255 accept");
                let _ = writeln!(o, "    iifname @netvm_taps oifname @taps ether type ip6 icmpv6 type {{ nd-neighbor-solicit, nd-neighbor-advert, nd-router-advert }} ip6 hoplimit 255 accept");
            }
        }
        for n in net {
            let (Some(a), Some(b)) = (
                domains.iter().find(|x| x.id == n.from),
                domains.iter().find(|x| x.id == n.to),
            ) else {
                continue;
            };
            for ta in &a.taps {
                for tb in &b.taps {
                    for (fam, m) in l4(n.service) {
                        let proto = match fam {
                            "icmp" => "icmp".to_string(),
                            f => format!("ip protocol {f}"),
                        };
                        let head = format!(
                            "    iifname \"{}\" oifname \"{}\" ether type ip",
                            ta.ifname, tb.ifname
                        );
                        if fam == "icmp" {
                            let _ = writeln!(
                                o,
                                "{head} {m} counter accept comment \"L{} {}\"",
                                n.rule_line, n.service
                            );
                            if v6 {
                                let _ = writeln!(o, "    iifname \"{}\" oifname \"{}\" ether type ip6 icmpv6 type {{ echo-request, echo-reply, destination-unreachable, time-exceeded, packet-too-big }} counter accept comment \"L{} {}\"", ta.ifname, tb.ifname, n.rule_line, n.service);
                            }
                        } else {
                            let _ = writeln!(
                                o,
                                "{head} {proto} {m} counter accept comment \"L{} {}\"",
                                n.rule_line, n.service
                            );
                            if v6 {
                                let _ = writeln!(o, "    iifname \"{}\" oifname \"{}\" ether type ip6 ip6 nexthdr {fam} {m} counter accept comment \"L{} {}\"", ta.ifname, tb.ifname, n.rule_line, n.service);
                            }
                        }
                    }
                }
            }
        }
        let _ = writeln!(
            o,
            "    iifname @taps counter drop comment \"default deny between domains\""
        );
        let _ = writeln!(
            o,
            "    oifname @taps counter drop comment \"default deny into domains\""
        );
    }
    let _ = writeln!(o, "  }}");
    let _ = writeln!(
        o,
        "  chain input {{ type filter hook input priority -200; policy accept;"
    );
    if !taps.is_empty() {
        let _ = writeln!(
            o,
            "    iifname @taps counter drop comment \"the host serves nothing to domains\""
        );
    }
    let _ = writeln!(o, "  }}");
    let _ = writeln!(
        o,
        "  chain output {{ type filter hook output priority -200; policy accept;"
    );
    if !taps.is_empty() {
        let _ = writeln!(
            o,
            "    oifname @taps counter drop comment \"the host sends nothing to domains\""
        );
    }
    let _ = writeln!(o, "  }}");
    let _ = writeln!(o, "}}");

    o
}
