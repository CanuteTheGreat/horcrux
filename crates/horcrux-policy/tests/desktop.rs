//! The owner's screen (`desktop`) as a party of the policy: clipboard / file / link between the console viewer and a domain.
mod common;
use common::*;
use horcrux_policy::parse::parse;
use horcrux_policy::*;

fn comp(text: &str) -> Result<Compiled, String> {
    compile(&parse(text).map_err(|e| format!("{e:?}"))?, &domains()).map_err(|e| {
        e.iter()
            .map(|d| d.to_string())
            .collect::<Vec<_>>()
            .join("\n")
    })
}

#[test]
fn desktop_rules_decide_both_directions_and_default_is_deny() {
    let c = comp(
        "version = 1\n[[rule]]\nfrom = \"work\"\nto = \"desktop\"\nclipboard = \"ask\"\nfile = \"deny\"\n\n[[rule]]\nfrom = \"desktop\"\nto = \"work\"\nclipboard = \"allow\"\n",
    )
    .unwrap();
    assert_eq!(
        c.decide("work", DESKTOP, ServiceKind::Clipboard).0,
        Decision::Ask
    );
    assert_eq!(
        c.decide(DESKTOP, "work", ServiceKind::Clipboard).0,
        Decision::Allow
    );
    // not named: denied
    assert_eq!(
        c.decide("work", DESKTOP, ServiceKind::File).0,
        Decision::Deny
    );
    assert_eq!(
        c.decide(DESKTOP, "work", ServiceKind::File).0,
        Decision::Deny
    );
    assert_eq!(
        c.decide("personal", DESKTOP, ServiceKind::Clipboard).0,
        Decision::Deny
    );
    // the viewer path never opens a vsock port of the guest and never touches nftables
    assert!(c
        .vsock
        .iter()
        .all(|v| v.domain != "work" || !v.ports.contains(&PORT_COPY)));
    assert!(!c.nft.contains("desktop"));
}

#[test]
fn wildcards_and_labels_never_include_the_desktop_but_may_name_it() {
    // `*` as the source: every domain -> desktop (the vault only may send clipboard)
    let c = comp("version = 1\n[[rule]]\nfrom = \"*\"\nto = \"desktop\"\nclipboard = \"ask\"\n")
        .unwrap();
    assert_eq!(
        c.decide("work", DESKTOP, ServiceKind::Clipboard).0,
        Decision::Ask
    );
    // `*` -> `*` never creates desktop pairs
    let c =
        comp("version = 1\n[[rule]]\nfrom = \"*\"\nto = \"*\"\nclipboard = \"allow\"\n").unwrap();
    assert_eq!(
        c.decide("work", DESKTOP, ServiceKind::Clipboard).0,
        Decision::Deny
    );
    assert_eq!(
        c.decide(DESKTOP, "work", ServiceKind::Clipboard).0,
        Decision::Deny
    );
    let c = comp("version = 1\n[[rule]]\nfrom = \"label:blue\"\nto = \"label:green\"\nclipboard = \"allow\"\n").unwrap();
    assert!(c.services.keys().all(|k| !k.contains(DESKTOP)));
}

#[test]
fn refusals() {
    for (t, want) in [
        (
            "from = \"work\"\nto = \"desktop\"\nallow = [\"dns\"]",
            "not network services",
        ),
        (
            "from = \"desktop\"\nto = \"desktop\"\nclipboard = \"ask\"",
            "both `desktop`",
        ),
        // a vault accepts nothing in: no paste, no upload into it
        (
            "from = \"desktop\"\nto = \"vault\"\nclipboard = \"allow\"",
            "vault",
        ),
        // a vault never sends files or links
        (
            "from = \"vault\"\nto = \"desktop\"\nfile = \"allow\"",
            "vault",
        ),
    ] {
        let e = comp(&format!("version = 1\n[[rule]]\n{t}\n")).unwrap_err();
        assert!(e.contains(want), "{t}: {e}");
    }
    // a vault may send clipboard to the owner's screen (copy a password out)
    let c =
        comp("version = 1\n[[rule]]\nfrom = \"vault\"\nto = \"desktop\"\nclipboard = \"ask\"\n")
            .unwrap();
    assert_eq!(
        c.decide("vault", DESKTOP, ServiceKind::Clipboard).0,
        Decision::Ask
    );
    // an unknown domain is still refused, and a domain cannot be called `desktop`
    assert!(comp(
        "version = 1\n[[rule]]\nfrom = \"nope\"\nto = \"desktop\"\nclipboard = \"ask\"\n"
    )
    .is_err());
    let mut ds = domains();
    ds.push(dom("desktop", "blue", vec![], None));
    assert!(compile(&Policy::default(), &ds).is_err());
}

/// `desktop::decide` (parsed policy, used by the viewer) and `compile` (what `apply` validates) must say the same.
#[test]
fn decide_agrees_with_the_compiler() {
    use horcrux_policy::desktop::{decide, Way};
    let texts = [
        "version = 1\n[[rule]]\nfrom = \"work\"\nto = \"desktop\"\nclipboard = \"ask\"\n[[rule]]\nfrom = \"desktop\"\nto = \"work\"\nclipboard = \"allow\"\nfile = \"ask\"\n",
        "version = 1\n[[rule]]\nfrom = \"*\"\nto = \"desktop\"\nclipboard = \"allow\"\n[[rule]]\nfrom = \"label:green\"\nto = \"desktop\"\nclipboard = \"ask\"\n[[rule]]\nfrom = \"web\"\nto = \"desktop\"\nclipboard = \"deny\"\n",
        "version = 1\n[[rule]]\nfrom = \"vault\"\nto = \"desktop\"\nclipboard = \"ask\"\n[[rule]]\nfrom = \"desktop\"\nto = \"label:blue\"\nfile = \"ask\"\nclipboard = \"ask\"\n",
        "version = 1\n",
    ];
    for t in texts {
        let pol = parse(t).unwrap();
        let c = compile(&pol, &domains()).unwrap();
        for d in domains().iter().filter(|d| !d.is_netvm) {
            for kind in [ServiceKind::Clipboard, ServiceKind::File] {
                let out = decide(&pol, &d.id, &d.label, Way::Out, kind);
                let inn = decide(&pol, &d.id, &d.label, Way::In, kind);
                assert_eq!(
                    out,
                    c.decide(&d.id, DESKTOP, kind).0,
                    "{t} out {} {kind}",
                    d.id
                );
                assert_eq!(
                    inn,
                    c.decide(DESKTOP, &d.id, kind).0,
                    "{t} in {} {kind}",
                    d.id
                );
            }
        }
    }
}
