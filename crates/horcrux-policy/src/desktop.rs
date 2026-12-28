//! The owner's screen as a party of the policy: what may move between the console viewer window and a domain.
//!
//! The same rules as between two domains (`[[rule]]` with `clipboard`, `file`, `url`), with the reserved party `desktop`:
//! `from = "work", to = "desktop"` is OUT of the domain (guest copies, owner downloads), `from = "desktop", to = "work"` is INTO it
//! (paste, upload). `compile` validates such rules when a policy is applied; this function answers one question at the time the
//! viewer has something to move, from the parsed active policy and the domain's own name and label. Not named = deny.
use crate::model::*;

/// Direction relative to the domain.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Way {
    /// Domain -> owner's screen.
    Out,
    /// Owner's screen -> domain.
    In,
}

fn matches(sel: &Selector, name: &str, label: &str) -> bool {
    match sel {
        Selector::Any => true,
        Selector::Label(l) => l == label,
        Selector::Domain(d) => d == name,
    }
}

/// The decision for `kind` between the owner's screen and the domain `name` (trust label colour `label`).
/// Most specific rule wins; two rules at the same specificity that disagree: the stricter one (the compiler refuses such a file).
pub fn decide(policy: &Policy, name: &str, label: &str, way: Way, kind: ServiceKind) -> Decision {
    // fixed by the design: a vault accepts nothing in, and only clipboard may leave it; `url` is not something a viewer moves
    if kind == ServiceKind::Url
        || (label == "black" && (way == Way::In || kind != ServiceKind::Clipboard))
    {
        return Decision::Deny;
    }
    let mut best: Option<(u8, Decision)> = None;
    for r in &policy.rules {
        let (dom_side, desk_side) = match way {
            Way::Out => (&r.from, &r.to),
            Way::In => (&r.to, &r.from),
        };
        if !matches!(desk_side, Selector::Domain(d) if d == DESKTOP)
            || !matches(dom_side, name, label)
        {
            continue;
        }
        let Some(dec) = r.service(kind) else { continue };
        let spec = dom_side.specificity();
        best = match best {
            Some((s, d)) if s > spec => Some((s, d)),
            Some((s, d)) if s == spec => Some((s, d.min(dec))), // Deny < Ask < Allow
            _ => Some((spec, dec)),
        };
    }
    best.map(|b| b.1).unwrap_or(Decision::Deny)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parse::parse;

    fn pol(t: &str) -> Policy {
        parse(&format!("version = 1\n{t}")).unwrap()
    }

    #[test]
    fn default_is_deny_and_directions_are_separate() {
        let p = pol("[[rule]]\nfrom = \"work\"\nto = \"desktop\"\nclipboard = \"ask\"\n");
        assert_eq!(
            decide(&p, "work", "blue", Way::Out, ServiceKind::Clipboard),
            Decision::Ask
        );
        assert_eq!(
            decide(&p, "work", "blue", Way::In, ServiceKind::Clipboard),
            Decision::Deny
        );
        assert_eq!(
            decide(&p, "work", "blue", Way::Out, ServiceKind::File),
            Decision::Deny
        );
        assert_eq!(
            decide(&p, "other", "blue", Way::Out, ServiceKind::Clipboard),
            Decision::Deny
        );
        assert_eq!(
            decide(
                &Policy::default(),
                "work",
                "blue",
                Way::Out,
                ServiceKind::Clipboard
            ),
            Decision::Deny
        );
    }

    #[test]
    fn specific_beats_general_and_labels_and_wildcards_work() {
        let p = pol(
            "[[rule]]\nfrom = \"*\"\nto = \"desktop\"\nclipboard = \"allow\"\n[[rule]]\nfrom = \"label:red\"\nto = \"desktop\"\nclipboard = \"ask\"\n[[rule]]\nfrom = \"bank\"\nto = \"desktop\"\nclipboard = \"deny\"\n",
        );
        assert_eq!(
            decide(&p, "work", "blue", Way::Out, ServiceKind::Clipboard),
            Decision::Allow
        );
        assert_eq!(
            decide(&p, "web", "red", Way::Out, ServiceKind::Clipboard),
            Decision::Ask
        );
        assert_eq!(
            decide(&p, "bank", "red", Way::Out, ServiceKind::Clipboard),
            Decision::Deny
        );
    }

    #[test]
    fn the_vault_takes_nothing_in_and_only_clipboard_out_whatever_the_file_says() {
        // the compiler refuses such files; the decision still never gives more
        let p = pol(
            "[[rule]]\nfrom = \"desktop\"\nto = \"label:black\"\nclipboard = \"allow\"\nfile = \"allow\"\n[[rule]]\nfrom = \"label:black\"\nto = \"desktop\"\nclipboard = \"ask\"\nfile = \"allow\"\n",
        );
        assert_eq!(
            decide(&p, "vault", "black", Way::In, ServiceKind::Clipboard),
            Decision::Deny
        );
        assert_eq!(
            decide(&p, "vault", "black", Way::Out, ServiceKind::File),
            Decision::Deny
        );
        assert_eq!(
            decide(&p, "vault", "black", Way::Out, ServiceKind::Clipboard),
            Decision::Ask
        );
    }

    #[test]
    fn a_rule_between_two_domains_is_not_a_desktop_rule() {
        let p = pol("[[rule]]\nfrom = \"work\"\nto = \"personal\"\nclipboard = \"allow\"\n");
        assert_eq!(
            decide(&p, "work", "blue", Way::Out, ServiceKind::Clipboard),
            Decision::Deny
        );
        assert_eq!(
            decide(&p, "personal", "green", Way::In, ServiceKind::Clipboard),
            Decision::Deny
        );
    }
}
