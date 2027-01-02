//! `[[usb]]` and `[[mic]]`: default deny, most specific rule wins, input never forwarded, refusals with line numbers.
mod common;
use common::*;
use horcrux_policy::devices::*;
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

fn q<'a>(class: &'a str, vid: &'a str, pid: &'a str, serial: &'a str) -> UsbQuery<'a> {
    UsbQuery {
        domain: "",
        label: "",
        class,
        vid,
        pid,
        serial,
        has_input_iface: false,
    }
}

#[test]
fn no_rule_means_deny_for_usb_and_mic() {
    let c = comp("version = 1\n").unwrap();
    let v = c.decide_usb("work", &q("storage", "0781", "5567", "A1"));
    assert_eq!((v.decision, v.line), (Decision::Deny, None));
    assert_eq!(c.decide_mic("work").decision, Decision::Deny);
}

#[test]
fn class_rule_per_domain_and_the_most_specific_wins() {
    let c = comp(
        r#"version = 1
[[usb]]
domain = "*"
class = "storage"
decision = "deny"

[[usb]]
domain = "label:blue"
class = "storage"
decision = "ask"

[[usb]]
domain = "work"
class = "storage"
decision = "allow"

[[usb]]
domain = "work"
device = "0781:5567"
decision = "ask"

[[usb]]
domain = "work"
device = "0781:5567:SER1"
decision = "deny"
"#,
    )
    .unwrap();
    let st = |d: &str, v: &str, p: &str, s: &str| c.decide_usb(d, &q("storage", v, p, s));
    assert_eq!(
        st("work", "1234", "abcd", "x").decision,
        Decision::Allow,
        "domain beats label beats *"
    );
    assert_eq!(
        st("work", "0781", "5567", "other").decision,
        Decision::Ask,
        "vendor:product beats the class rule"
    );
    assert_eq!(
        st("work", "0781", "5567", "SER1").decision,
        Decision::Deny,
        "with serial beats without"
    );
    assert_eq!(
        st("personal", "1234", "abcd", "x").decision,
        Decision::Deny,
        "* applies to the others"
    );
    assert_eq!(st("work", "0781", "5567", "SER1").line, Some(22));
}

#[test]
fn label_rule_covers_every_domain_of_the_label_and_nothing_else() {
    let c = comp("version = 1\n[[usb]]\ndomain = \"label:green\"\nclass = \"storage\"\ndecision = \"allow\"\n").unwrap();
    assert_eq!(
        c.decide_usb("personal", &q("storage", "0781", "5567", "s"))
            .decision,
        Decision::Allow
    );
    assert_eq!(
        c.decide_usb("work", &q("storage", "0781", "5567", "s"))
            .decision,
        Decision::Deny
    );
    assert_eq!(
        c.decide_usb("web", &q("storage", "0781", "5567", "s"))
            .decision,
        Decision::Deny
    );
}

#[test]
fn input_hub_audio_never_forwarded_whatever_the_file_says() {
    // the file cannot even name them
    for bad in [
        "keyboard", "pointer", "mouse", "hid", "input", "hub", "audio",
    ] {
        let t = format!(
            "version = 1\n[[usb]]\ndomain = \"work\"\nclass = \"{bad}\"\ndecision = \"allow\"\n"
        );
        let e = parse(&t).unwrap_err();
        assert!(e.iter().any(|d| d.line == 2), "{bad}: {e:?}");
    }
    // and a blanket allow does not pass them either
    let c = comp("version = 1\n[[usb]]\ndomain = \"*\"\ndecision = \"allow\"\n").unwrap();
    for cl in ["keyboard", "pointer", "hub", "audio", "wireless"] {
        let v = c.decide_usb("work", &q(cl, "046d", "c31c", "k"));
        assert_eq!(v.decision, Decision::Deny, "{cl}");
    }
    assert_eq!(
        c.decide_usb("work", &q("storage", "0781", "5567", "s"))
            .decision,
        Decision::Allow
    );
}

#[test]
fn a_stick_with_a_hidden_keyboard_is_denied_even_with_an_allow_rule() {
    let c = comp(
        "version = 1\n[[usb]]\ndomain = \"work\"\nclass = \"storage\"\ndecision = \"allow\"\n",
    )
    .unwrap();
    let mut x = q("storage", "0781", "5567", "s");
    x.has_input_iface = true;
    let v = c.decide_usb("work", &x);
    assert_eq!(v.decision, Decision::Deny);
    assert!(v.reason.contains("keyboard"));
}

#[test]
fn vault_net_unknown_and_desktop_get_no_device_and_no_microphone() {
    let all = "version = 1\n[[usb]]\ndomain = \"*\"\ndecision = \"allow\"\n[[mic]]\ndomain = \"*\"\ndecision = \"allow\"\n";
    let c = comp(all).unwrap();
    assert_eq!(
        c.decide_usb("vault", &q("storage", "0781", "5567", "s"))
            .decision,
        Decision::Deny
    );
    assert_eq!(c.decide_mic("vault").decision, Decision::Deny);
    assert_eq!(
        c.decide_usb("nosuch", &q("storage", "0781", "5567", "s"))
            .decision,
        Decision::Deny
    );
    assert_eq!(
        c.decide_usb("net", &q("storage", "0781", "5567", "s"))
            .decision,
        Decision::Deny
    );
    assert_eq!(c.decide_mic("work").decision, Decision::Allow);
    for (t, frag) in [
        (
            "[[usb]]\ndomain = \"vault\"\ndecision = \"allow\"\n",
            "vault",
        ),
        (
            "[[usb]]\ndomain = \"label:black\"\ndecision = \"ask\"\n",
            "vault",
        ),
        ("[[mic]]\ndomain = \"vault\"\ndecision = \"ask\"\n", "vault"),
        ("[[usb]]\ndomain = \"net\"\ndecision = \"allow\"\n", "`net`"),
        (
            "[[usb]]\ndomain = \"ghost\"\ndecision = \"allow\"\n",
            "unknown domain",
        ),
        (
            "[[mic]]\ndomain = \"ghost\"\ndecision = \"allow\"\n",
            "unknown domain",
        ),
    ] {
        let e = comp(&format!("version = 1\n{t}")).unwrap_err();
        assert!(
            e.contains(frag) && (e.contains("line 2") || e.contains("line: 2")),
            "{t}: {e}"
        );
    }
    assert!(parse("version = 1\n[[usb]]\ndomain = \"desktop\"\ndecision = \"allow\"\n").is_err());
}

#[test]
fn mic_rule_specificity_and_default_deny_for_everyone_else() {
    let c = comp(
        "version = 1\n[[mic]]\ndomain = \"*\"\ndecision = \"deny\"\n[[mic]]\ndomain = \"label:blue\"\ndecision = \"ask\"\n[[mic]]\ndomain = \"personal\"\ndecision = \"allow\"\n",
    )
    .unwrap();
    assert_eq!(c.decide_mic("work").decision, Decision::Ask);
    assert_eq!(c.decide_mic("personal").decision, Decision::Allow);
    assert_eq!(c.decide_mic("web").decision, Decision::Deny);
}

#[test]
fn bad_files_are_refused_whole_with_line_numbers() {
    for (t, frag) in [
        ("[[usb]]\nclass = \"storage\"\ndecision = \"allow\"\n", "needs `domain`"),
        ("[[usb]]\ndomain = \"work\"\nclass = \"storage\"\n", "needs `decision`"),
        ("[[usb]]\ndomain = \"work\"\ndecision = \"maybe\"\n", "\"allow\", \"deny\" or \"ask\""),
        ("[[usb]]\ndomain = \"work\"\ndecision = \"ask\"\ncolour = 1\n", "unknown key"),
        ("[[usb]]\ndomain = \"work\"\ndevice = \"0781\"\ndecision = \"ask\"\n", "vendor:product"),
        ("[[usb]]\ndomain = \"work\"\ndevice = \"0781:ZZZZ\"\ndecision = \"ask\"\n", "hex"),
        ("[[usb]]\ndomain = \"work\"\ndevice = \"0781:5567:\"\ndecision = \"ask\"\n", "serial"),
        ("[[usb]]\ndomain = \"work\"\ndecision = \"ask\"\n[[usb]]\ndomain = \"work\"\ndecision = \"deny\"\n", "already on line 2"),
        ("[[mic]]\ndomain = \"work\"\ndecision = \"ask\"\n[[mic]]\ndomain = \"work\"\ndecision = \"deny\"\n", "already on line 2"),
        ("[[mic]]\ndecision = \"ask\"\n", "needs `domain`"),
        ("[[mic]]\ndomain = \"work\"\ndecision = \"ask\"\nextra = true\n", "unknown key"),
    ] {
        let e = parse(&format!("version = 1\n{t}")).expect_err(t);
        let all = e.iter().map(|d| d.to_string()).collect::<Vec<_>>().join(";");
        assert!(all.contains(frag), "{t}: {all}");
        assert!(e.iter().all(|d| d.line >= 2), "{t}: {all}");
    }
    // a usb table written as a plain table is refused, not ignored
    assert!(parse("version = 1\n[usb]\ndomain = \"work\"\n").is_err());
    assert!(parse("version = 1\nusb = 3\n").is_err());
}

#[test]
fn a_state_file_from_before_the_device_rules_still_loads_and_denies() {
    let c = comp("version = 1\n").unwrap();
    let mut j: serde_json::Value = serde_json::to_value(&c).unwrap();
    j.as_object_mut().unwrap().remove("usb");
    j.as_object_mut().unwrap().remove("mic");
    let old: Compiled = serde_json::from_value(j).unwrap();
    assert_eq!(
        old.decide_usb("work", &q("storage", "0781", "5567", "s"))
            .decision,
        Decision::Deny
    );
}

#[test]
fn preview_marks_new_device_permissions_as_loosening_and_red_needs_confirmation() {
    let old = comp("version = 1\n").unwrap();
    let new = comp("version = 1\n[[usb]]\ndomain = \"web\"\nclass = \"storage\"\ndecision = \"allow\"\n[[mic]]\ndomain = \"work\"\ndecision = \"ask\"\n").unwrap();
    let ch = horcrux_policy::diff::diff(&old, &new);
    assert_eq!(ch.len(), 2, "{ch:?}");
    let u = ch.iter().find(|c| c.what == "usb").unwrap();
    assert!(u.loosens && u.involves_red, "{u:?}");
    let m = ch.iter().find(|c| c.what == "microphone").unwrap();
    assert!(m.loosens && !m.involves_red, "{m:?}");
    assert!(horcrux_policy::diff::needs_confirmation(&ch));
    let back = horcrux_policy::diff::diff(&new, &old);
    assert!(back.iter().all(|c| !c.loosens));
}

#[test]
fn identity_changes_with_any_descriptor_change() {
    let a = identity_of("0781", "5567", "A", &[(8, 6, 80)]);
    assert_ne!(
        a,
        identity_of("0781", "5567", "A", &[(8, 6, 80), (3, 1, 1)]),
        "an added interface"
    );
    assert_ne!(
        a,
        identity_of("0781", "5567", "B", &[(8, 6, 80)]),
        "another serial"
    );
    assert_ne!(a, identity_of("0781", "5568", "A", &[(8, 6, 80)]));
    assert_ne!(
        a,
        identity_of("0781", "5567", "A", &[(3, 1, 1)]),
        "another class"
    );
    assert_eq!(a, identity_of("0781", "5567", "A", &[(8, 6, 80)]));
}
