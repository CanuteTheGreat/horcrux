//! The device rules of the policy (`[[usb]]` and `[[mic]]`): pure decisions, default deny, same three answers as the service rules.
//!
//! * A USB device is asked about per domain, per class and per identity. The MOST SPECIFIC rule wins: a rule that names the device
//!   (`vendor:product:serial` beats `vendor:product`) beats a rule that names a class, which beats a rule for any device; at equal
//!   device and class, a rule for a domain beats a rule for a `label:` beats `*`.
//! * A class that is not on `USB_FORWARD_CLASSES` (keyboard, pointer, any input, hub, audio, wireless) is denied here whatever the file
//!   says: input reaches the host only through the existing input rule, never by this path.
//! * Nothing here touches a device; the caller (the supervisor) acts on the answer and must ask again when the identity or the
//!   interfaces change (`identity_of` is what it compares).
use crate::model::*;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Verdict {
    pub decision: Decision,
    /// 1-based line of the rule that decided; `None` = no rule (default deny) or a refusal that no rule can change
    pub line: Option<usize>,
    pub reason: String,
}

impl Verdict {
    fn deny(reason: impl Into<String>) -> Verdict {
        Verdict {
            decision: Decision::Deny,
            line: None,
            reason: reason.into(),
        }
    }
}

/// What a caller knows about one device, all of it taken from the (untrusted) USB VM and already sanitized.
#[derive(Debug, Clone, Copy)]
pub struct UsbQuery<'a> {
    pub domain: &'a str,
    pub label: &'a str,
    /// `storage`, `video`, `other` ... the svcvm class name of the WHOLE device
    pub class: &'a str,
    pub vid: &'a str,
    pub pid: &'a str,
    pub serial: &'a str,
    /// the device also shows an input interface (a keyboard hidden in a stick)
    pub has_input_iface: bool,
}

fn sel_matches(s: &Selector, id: &str, label: &str) -> bool {
    match s {
        Selector::Any => id != NET && id != DESKTOP,
        Selector::Label(l) => l == label,
        Selector::Domain(d) => d == id,
    }
}

/// The identity a permission is tied to. A permission given for one identity is void for any other: the caller keeps this string next
/// to the grant and cuts the device off (and asks again) when it no longer matches what the USB VM reports.
/// `interfaces` are the (class, subclass, protocol) triples in descriptor order.
pub fn identity_of(vid: &str, pid: &str, serial: &str, interfaces: &[(u8, u8, u8)]) -> String {
    let mut s = format!("{vid}:{pid}:{serial}");
    for (c, sub, p) in interfaces {
        s.push_str(&format!("/{c:02x}{sub:02x}{p:02x}"));
    }
    s
}

pub fn usb_verdict(rules: &[UsbRule], q: &UsbQuery) -> Verdict {
    if q.has_input_iface {
        return Verdict::deny(
            "the device also shows a keyboard or mouse interface: it is never handed to a domain (input reaches the host only through the input rule)",
        );
    }
    if !USB_FORWARD_CLASSES.contains(&q.class) {
        return Verdict::deny(format!(
            "class {:?} is never forwarded to a domain (keyboards and pointers use the input rule, sound uses the audio VM, hubs stay in the USB VM)",
            q.class
        ));
    }
    let mut best: Option<((u8, u8, u8), &UsbRule)> = None;
    for r in rules {
        if !sel_matches(&r.domain, q.domain, q.label) {
            continue;
        }
        if let Some(c) = &r.class {
            if c != q.class {
                continue;
            }
        }
        if let Some(d) = &r.device {
            if d.vid != q.vid || d.pid != q.pid {
                continue;
            }
            if let Some(s) = &d.serial {
                if s != q.serial {
                    continue;
                }
            }
        }
        let key = (
            r.device.as_ref().map_or(0, |d| d.specificity()),
            u8::from(r.class.is_some()),
            r.domain.specificity(),
        );
        if best.as_ref().is_none_or(|(k, _)| key > *k) {
            best = Some((key, r));
        }
    }
    match best {
        Some((_, r)) => Verdict {
            decision: r.decision,
            line: Some(r.line),
            reason: format!("usb rule on line {}", r.line),
        },
        None => Verdict::deny(
            "no usb rule names this device for this domain (everything not named is denied)",
        ),
    }
}

pub fn mic_verdict(rules: &[MicRule], domain: &str, label: &str) -> Verdict {
    let mut best: Option<&MicRule> = None;
    for r in rules {
        if sel_matches(&r.domain, domain, label)
            && best.is_none_or(|b| r.domain.specificity() > b.domain.specificity())
        {
            best = Some(r);
        }
    }
    match best {
        Some(r) => Verdict {
            decision: r.decision,
            line: Some(r.line),
            reason: format!("mic rule on line {}", r.line),
        },
        None => Verdict::deny(
            "no mic rule for this domain (recording is denied unless a rule allows or asks)",
        ),
    }
}

/// The device rules together with the labels of the domains that exist: all a caller that only decides USB and microphone questions needs (the service VM daemon
/// reads `policy.toml` and `domains.json`; it does not need the network ruleset). A rule that names a domain that does not exist never matches.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DeviceRules {
    pub usb: Vec<UsbRule>,
    pub mic: Vec<MicRule>,
    /// domain id -> label
    pub labels: std::collections::BTreeMap<String, String>,
}

impl DeviceRules {
    pub fn from_policy(policy: &Policy, domains: &[(String, String)]) -> DeviceRules {
        DeviceRules {
            usb: policy.usb.clone(),
            mic: policy.mic.clone(),
            labels: domains.iter().cloned().collect(),
        }
    }
    /// Parse the text of a policy file. A file that does not parse gives rules that deny everything, and the reason.
    pub fn from_text(text: &str, domains: &[(String, String)]) -> (DeviceRules, Option<String>) {
        match crate::parse::parse(text) {
            Ok(p) => (Self::from_policy(&p, domains), None),
            Err(e) => (
                DeviceRules {
                    usb: vec![],
                    mic: vec![],
                    labels: domains.iter().cloned().collect(),
                },
                Some(
                    e.iter()
                        .map(|d| d.to_string())
                        .collect::<Vec<_>>()
                        .join("; "),
                ),
            ),
        }
    }
    fn refusal(&self, domain: &str, what: &str) -> Option<Verdict> {
        match self.labels.get(domain).map(String::as_str) {
            None => Some(Verdict::deny(format!("{domain:?} is not a known domain"))),
            Some("black") => Some(Verdict::deny(format!(
                "a vault accepts no device and never records ({what})"
            ))),
            Some(_) => None,
        }
    }
    pub fn decide_usb(&self, domain: &str, q: &UsbQuery) -> Verdict {
        if let Some(v) = self.refusal(domain, "usb") {
            return v;
        }
        let label = &self.labels[domain];
        usb_verdict(
            &self.usb,
            &UsbQuery {
                domain,
                label,
                ..*q
            },
        )
    }
    pub fn decide_mic(&self, domain: &str) -> Verdict {
        if let Some(v) = self.refusal(domain, "mic") {
            return v;
        }
        mic_verdict(&self.mic, domain, &self.labels[domain])
    }
}
