//! "What changes": the preview shown before an apply.
use crate::compile::Compiled;
use crate::model::*;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Change {
    pub what: String,
    pub from: String,
    pub to: String,
    pub detail: String,
    /// Allows more than before.
    pub loosens: bool,
    /// One side is a `red` (untrusted) domain: a loosening needs the confirmation flag (host console or second factor).
    pub involves_red: bool,
}

fn rank(d: Option<Decision>) -> u8 {
    match d {
        None | Some(Decision::Deny) => 0,
        Some(Decision::Ask) => 1,
        Some(Decision::Allow) => 2,
    }
}

pub fn diff(old: &Compiled, new: &Compiled) -> Vec<Change> {
    let is_red = |id: &str| {
        old.domains
            .iter()
            .chain(&new.domains)
            .any(|d| d.id == id && d.label == "red")
    };
    let out = std::cell::RefCell::new(Vec::new());
    let push = |what: &str, from: &str, to: &str, detail: String, loosens: bool| {
        out.borrow_mut().push(Change {
            what: what.into(),
            from: from.into(),
            to: to.into(),
            detail,
            loosens,
            involves_red: is_red(from) || is_red(to),
        })
    };
    let key = |n: &crate::compile::NetAllow| (n.from.clone(), n.to.clone(), n.service);
    let o: BTreeSet<_> = old.net.iter().map(key).collect();
    let n: BTreeSet<_> = new.net.iter().map(key).collect();
    for (f, t, s) in n.difference(&o) {
        push("network", f, t, format!("now allowed: {s}"), true);
    }
    for (f, t, s) in o.difference(&n) {
        push("network", f, t, format!("no longer allowed: {s}"), false);
    }
    let keys: BTreeSet<&String> = old.services.keys().chain(new.services.keys()).collect();
    for k in keys {
        let (a, b) = (
            old.services.get(k).map(|e| e.decision),
            new.services.get(k).map(|e| e.decision),
        );
        if a == b {
            continue;
        }
        let (pair, kind) = k.rsplit_once(':').unwrap_or((k, ""));
        let (f, t) = pair.split_once('>').unwrap_or((pair, ""));
        let show = |x: Option<Decision>| x.unwrap_or(Decision::Deny).to_string();
        push(
            kind,
            f,
            t,
            format!("{} -> {}", show(a), show(b)),
            rank(b) > rank(a),
        );
    }
    // device rules: a rule that is new or gives a better answer loosens; one that is gone or stricter does not
    type DevKey = (String, &'static str, String, String);
    let dev_rules = |c: &Compiled| -> BTreeMap<DevKey, Decision> {
        let mut m = BTreeMap::new();
        for r in &c.usb {
            m.insert(
                (
                    r.domain.to_string(),
                    "usb",
                    r.class.clone().unwrap_or_else(|| "any class".into()),
                    r.device
                        .as_ref()
                        .map_or("any device".into(), |x| x.to_string()),
                ),
                r.decision,
            );
        }
        for r in &c.mic {
            m.insert(
                (r.domain.to_string(), "mic", "recording".into(), "-".into()),
                r.decision,
            );
        }
        m
    };
    let reddish = |sel: &str| sel == "*" || sel == "label:red" || is_red(sel);
    let (od, nd) = (dev_rules(old), dev_rules(new));
    let all_keys: BTreeSet<&DevKey> = od.keys().chain(nd.keys()).collect();
    for k in all_keys {
        let (a, b) = (od.get(k).copied(), nd.get(k).copied());
        if a == b {
            continue;
        }
        let show = |x: Option<Decision>| x.unwrap_or(Decision::Deny).to_string();
        let what = if k.1 == "usb" { "usb" } else { "microphone" };
        out.borrow_mut().push(Change {
            what: what.into(),
            from: if k.1 == "usb" {
                "usb-vm".into()
            } else {
                k.0.clone()
            },
            to: if k.1 == "usb" {
                k.0.clone()
            } else {
                "microphone".into()
            },
            detail: format!("{} {}: {} -> {}", k.2, k.3, show(a), show(b)).replace(" -:", ":"),
            loosens: rank(b) > rank(a),
            involves_red: reddish(&k.0),
        });
    }
    if old.ipv6 != new.ipv6 {
        push(
            "ipv6",
            "*",
            "*",
            format!("{:?} -> {:?}", old.ipv6, new.ipv6).to_lowercase(),
            new.ipv6 == Ipv6Mode::Eui64,
        );
    }
    if old.audit != new.audit {
        push(
            "audit",
            "*",
            "*",
            format!("{:?} -> {:?}", old.audit, new.audit).to_lowercase(),
            false,
        );
    }
    let ports = |c: &Compiled| {
        c.vsock
            .iter()
            .map(|v| (v.domain.clone(), v.cid, v.ports.clone()))
            .collect::<BTreeSet<_>>()
    };
    for (d, cid, p) in ports(new).difference(&ports(old)) {
        push(
            "vsock",
            d,
            "host",
            format!("CID {cid} may connect to ports {p:?}"),
            true,
        );
    }
    for (d, cid, p) in ports(old).difference(&ports(new)) {
        push(
            "vsock",
            d,
            "host",
            format!("CID {cid} no longer allowed ports {p:?}"),
            false,
        );
    }
    // the ruleset itself changes when ports or domains change even if no rule did
    let strip = |c: &Compiled| {
        c.nft
            .lines()
            .filter(|l| !l.trim_start().starts_with('#'))
            .collect::<Vec<_>>()
            .join("\n")
    };
    if out.borrow().is_empty() && strip(old) != strip(new) {
        push(
            "ruleset",
            "*",
            "*",
            "enforcement rules regenerated (domain ports changed)".into(),
            false,
        );
    }
    out.into_inner()
}

/// A change set that must be confirmed by the host console / second factor.
pub fn needs_confirmation(changes: &[Change]) -> bool {
    changes.iter().any(|c| c.loosens && c.involves_red)
}
