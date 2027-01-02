//! The forwarding state machine and the relay rules, without any VM: every promise of `forward.rs` and `relay.rs` as a test.
use horcrux_svcvm::forward::*;
use horcrux_svcvm::relay::*;
use horcrux_svcvm::usb::{Device, Iface};
use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

struct Rules(BTreeMap<String, GateKind>);
impl Rules {
    fn of(pairs: &[(&str, GateKind)]) -> Rules {
        Rules(pairs.iter().map(|(d, k)| (d.to_string(), *k)).collect())
    }
}
impl Gate for Rules {
    fn usb(
        &self,
        domain: &str,
        class: &str,
        _v: &str,
        _p: &str,
        _s: &str,
        has_input: bool,
    ) -> GateAnswer {
        if has_input || class != "storage" {
            return GateAnswer {
                kind: GateKind::Deny,
                line: None,
                reason: format!("class {class}"),
            };
        }
        let kind = self.0.get(domain).copied().unwrap_or(GateKind::Deny);
        GateAnswer {
            kind,
            line: Some(7),
            reason: "rule".into(),
        }
    }
}

fn stick(path: &str, serial: &str) -> Device {
    Device {
        path: path.into(),
        vid: "0781".into(),
        pid: "5567".into(),
        serial: serial.into(),
        product: "Cruzer".into(),
        ifaces: vec![Iface {
            class: 8,
            sub: 6,
            proto: 80,
        }],
    }
}
fn doms() -> Vec<String> {
    vec!["work".into(), "personal".into()]
}

#[test]
fn default_deny_and_a_clear_reason() {
    let mut f = Forwarder::new();
    let g = Rules::of(&[]);
    let mut out = vec![];
    let e = f
        .request(
            &stick("1-1", "A"),
            "work",
            false,
            false,
            &doms(),
            &g,
            100,
            &mut out,
        )
        .unwrap_err();
    assert!(e.contains("not allowed"), "{e}");
    assert!(out.is_empty() && f.sessions.is_empty());
}

#[test]
fn allow_starts_only_on_the_owners_request_and_only_for_a_running_domain() {
    let mut f = Forwarder::new();
    let g = Rules::of(&[("work", GateKind::Allow)]);
    let mut out = vec![];
    assert!(f
        .request(
            &stick("1-1", "A"),
            "ghost",
            false,
            false,
            &doms(),
            &g,
            100,
            &mut out
        )
        .is_err());
    assert!(f
        .request(
            &stick("1-1", "A"),
            "host",
            false,
            false,
            &doms(),
            &g,
            100,
            &mut out
        )
        .is_err());
    assert!(out.is_empty());
    assert_eq!(
        f.request(
            &stick("1-1", "A"),
            "work",
            true,
            false,
            &doms(),
            &g,
            100,
            &mut out
        ),
        Ok(Requested::Started)
    );
    assert_eq!(out.len(), 1);
    assert!(
        matches!(&out[0], Effect::Export { read_only: true, domain, .. } if domain == "work")
    );
    // on its own nothing changes: a report that still shows the device does not start or stop anything
    let mut o2 = vec![];
    f.on_report(&[stick("1-1", "A")], 101, &mut o2);
    assert!(o2.is_empty());
    assert!(f.attached(&stick("1-1", "A").key()));
    assert!(!f.attached(&stick("1-1", "A").key()), "attached once");
}

#[test]
fn one_device_never_goes_to_two_domains() {
    let mut f = Forwarder::new();
    let g = Rules::of(&[("work", GateKind::Allow), ("personal", GateKind::Allow)]);
    let mut out = vec![];
    f.request(
        &stick("1-1", "A"),
        "work",
        false,
        false,
        &doms(),
        &g,
        1,
        &mut out,
    )
    .unwrap();
    let e = f
        .request(
            &stick("1-1", "A"),
            "personal",
            false,
            false,
            &doms(),
            &g,
            2,
            &mut out,
        )
        .unwrap_err();
    assert!(e.contains("never goes to two domains"), "{e}");
    assert_eq!(out.len(), 1);
}

#[test]
fn ask_is_drawn_answered_and_re_checked() {
    let mut f = Forwarder::new();
    let g = Rules::of(&[("work", GateKind::Ask)]);
    let mut out = vec![];
    let r = f
        .request(
            &stick("1-1", "A"),
            "work",
            false,
            false,
            &doms(),
            &g,
            10,
            &mut out,
        )
        .unwrap();
    let Requested::Asking { ask } = r else {
        panic!("{r:?}")
    };
    assert!(out.is_empty(), "no export before the answer");
    let a = &f.asks[&ask];
    assert_eq!(
        (a.domain.as_str(), a.class.as_str(), a.rule_line),
        ("work", "storage", Some(7))
    );
    // yes, but the policy turned to deny meanwhile
    let mut o = vec![];
    let deny = Rules::of(&[]);
    assert!(f
        .answer(
            &ask,
            true,
            &[stick("1-1", "A")],
            &doms(),
            &deny,
            11,
            &mut o
        )
        .is_err());
    assert!(o.is_empty() && f.sessions.is_empty());
    // a fresh question, yes
    let Requested::Asking { ask } = f
        .request(
            &stick("1-1", "A"),
            "work",
            false,
            false,
            &doms(),
            &g,
            12,
            &mut out,
        )
        .unwrap()
    else {
        panic!()
    };
    f.answer(
        &ask,
        true,
        &[stick("1-1", "A")],
        &doms(),
        &g,
        13,
        &mut o,
    )
    .unwrap();
    assert_eq!(o.len(), 1);
    // an answer is used once
    assert!(f
        .answer(
            &ask,
            true,
            &[stick("1-1", "A")],
            &doms(),
            &g,
            14,
            &mut o
        )
        .is_err());
}

#[test]
fn no_answer_is_no_and_no_is_no() {
    let mut f = Forwarder::new();
    let g = Rules::of(&[("work", GateKind::Ask)]);
    let mut out = vec![];
    f.request(
        &stick("1-1", "A"),
        "work",
        false,
        false,
        &doms(),
        &g,
        10,
        &mut out,
    )
    .unwrap();
    f.expire(10 + ASK_TTL, &mut out);
    assert!(f.asks.is_empty() && f.sessions.is_empty() && out.is_empty());
    assert!(f.notices.back().unwrap().text.contains("nobody answered"));
    let Requested::Asking { ask } = f
        .request(
            &stick("1-1", "A"),
            "work",
            false,
            false,
            &doms(),
            &g,
            500,
            &mut out,
        )
        .unwrap()
    else {
        panic!()
    };
    f.answer(
        &ask,
        false,
        &[stick("1-1", "A")],
        &doms(),
        &g,
        501,
        &mut out,
    )
    .unwrap();
    assert!(out.is_empty() && f.sessions.is_empty());
}

#[test]
fn identity_change_or_an_added_interface_cuts_the_forwarding_and_asks_again() {
    for change in 0..3 {
        let mut f = Forwarder::new();
        let g = Rules::of(&[("work", GateKind::Allow)]);
        let mut out = vec![];
        f.request(
            &stick("1-1", "A"),
            "work",
            false,
            false,
            &doms(),
            &g,
            1,
            &mut out,
        )
        .unwrap();
        f.attached(&stick("1-1", "A").key());
        let mut d = stick("1-1", "A");
        match change {
            0 => d.ifaces.push(Iface {
                class: 3,
                sub: 1,
                proto: 1,
            }), // a keyboard appears in the stick
            1 => {
                d.ifaces = vec![
                    Iface {
                        class: 8,
                        sub: 6,
                        proto: 80,
                    },
                    Iface {
                        class: 8,
                        sub: 6,
                        proto: 80,
                    },
                ]
            }
            _ => d.ifaces[0].proto = 0x50 + 1,
        }
        let mut o = vec![];
        f.on_report(&[d], 5, &mut o);
        assert_eq!(o.len(), 1, "case {change}");
        assert!(matches!(&o[0], Effect::Cut { domain, .. } if domain == "work"));
        assert!(f.sessions.is_empty(), "no stale permission");
        assert!(f
            .notices
            .back()
            .unwrap()
            .text
            .contains("another identity or more interfaces"));
        // and it is not simply let in again: a new request is judged on the new shape (the keyboard case is denied outright)
        let mut o2 = vec![];
        let mut d2 = stick("1-1", "A");
        d2.ifaces.push(Iface {
            class: 3,
            sub: 1,
            proto: 1,
        });
        if change == 0 {
            assert!(f
                .request(&d2, "work", false, false, &doms(), &g, 6, &mut o2)
                .is_err());
        }
    }
}

#[test]
fn unplug_and_replug_leave_no_permission_behind() {
    let mut f = Forwarder::new();
    let g = Rules::of(&[("work", GateKind::Ask)]);
    let mut out = vec![];
    let Requested::Asking { ask } = f
        .request(
            &stick("1-1", "A"),
            "work",
            false,
            false,
            &doms(),
            &g,
            1,
            &mut out,
        )
        .unwrap()
    else {
        panic!()
    };
    f.answer(
        &ask,
        true,
        &[stick("1-1", "A")],
        &doms(),
        &g,
        2,
        &mut out,
    )
    .unwrap();
    f.attached(&stick("1-1", "A").key());
    let mut o = vec![];
    f.on_report(&[], 3, &mut o); // unplugged
    assert_eq!(o.len(), 1);
    assert!(f.notices.back().unwrap().text.contains("unplugged"));
    // replugged, same port: nothing is forwarded by itself, it has to be asked again
    f.on_report(&[stick("1-1", "A")], 4, &mut o);
    assert!(f.sessions.is_empty());
    assert!(matches!(
        f.request(
            &stick("1-1", "A"),
            "work",
            false,
            false,
            &doms(),
            &g,
            5,
            &mut o
        ),
        Ok(Requested::Asking { .. })
    ));
}

#[test]
fn a_question_about_a_device_that_changed_is_void() {
    let mut f = Forwarder::new();
    let g = Rules::of(&[("work", GateKind::Ask)]);
    let mut out = vec![];
    let Requested::Asking { ask } = f
        .request(
            &stick("1-1", "A"),
            "work",
            false,
            false,
            &doms(),
            &g,
            1,
            &mut out,
        )
        .unwrap()
    else {
        panic!()
    };
    let mut d = stick("1-1", "A");
    d.ifaces.push(Iface {
        class: 3,
        sub: 1,
        proto: 1,
    });
    let e = f
        .answer(&ask, true, &[d], &doms(), &g, 2, &mut out)
        .unwrap_err();
    assert!(e.contains("changed"), "{e}");
    assert!(out.is_empty());
}

#[test]
fn input_devices_and_hubs_never_get_a_question_or_a_forwarding() {
    let g = Rules::of(&[("work", GateKind::Allow)]);
    let mut kb = stick("1-2", "K");
    kb.ifaces = vec![Iface {
        class: 3,
        sub: 1,
        proto: 1,
    }];
    let mut mouse = stick("1-3", "M");
    mouse.ifaces = vec![Iface {
        class: 3,
        sub: 1,
        proto: 2,
    }];
    let mut hidstick = stick("1-4", "H");
    hidstick.ifaces.push(Iface {
        class: 3,
        sub: 1,
        proto: 1,
    });
    let mut hub = stick("1-5", "U");
    hub.ifaces = vec![Iface {
        class: 9,
        sub: 0,
        proto: 0,
    }];
    for d in [kb, mouse, hidstick, hub] {
        let mut f = Forwarder::new();
        let mut out = vec![];
        assert!(
            f.request(&d, "work", false, false, &doms(), &g, 1, &mut out)
                .is_err(),
            "{}",
            d.key()
        );
        assert!(out.is_empty() && f.sessions.is_empty() && f.asks.is_empty());
    }
}

#[test]
fn domain_stop_usbvm_restart_and_policy_deny_cut_everything() {
    let g = Rules::of(&[("work", GateKind::Allow), ("personal", GateKind::Allow)]);
    let setup = || {
        let mut f = Forwarder::new();
        let mut out = vec![];
        f.request(
            &stick("1-1", "A"),
            "work",
            false,
            false,
            &doms(),
            &g,
            1,
            &mut out,
        )
        .unwrap();
        f.request(
            &stick("1-2", "B"),
            "personal",
            false,
            false,
            &doms(),
            &g,
            1,
            &mut out,
        )
        .unwrap();
        f
    };
    let (d1, d2) = (stick("1-1", "A"), stick("1-2", "B"));
    let mut f = setup();
    let mut o = vec![];
    f.domain_stopped("work", 9, &mut o);
    assert_eq!(o.len(), 1, "only the stopped domain's device");
    assert!(f.sessions.contains_key(&d2.key()) && !f.sessions.contains_key(&d1.key()));
    let mut f = setup();
    let mut o = vec![];
    f.usbvm_gone(9, &mut o);
    assert_eq!(o.len(), 2);
    assert!(f.sessions.is_empty() && f.asks.is_empty());
    assert!(f
        .notices
        .iter()
        .all(|n| n.text.contains("USB VM restarted")));
    let mut f = setup();
    let mut o = vec![];
    f.on_policy(
        &[d1.clone(), d2.clone()],
        &Rules::of(&[("personal", GateKind::Allow)]),
        9,
        &mut o,
    );
    assert_eq!(o.len(), 1);
    assert!(f.sessions.contains_key(&d2.key()));
    // allow turned into ask: cut, the question comes again; an ask that the owner answered yes stays
    let mut f = setup();
    let mut o = vec![];
    f.on_policy(
        &[d1, d2],
        &Rules::of(&[("work", GateKind::Ask), ("personal", GateKind::Ask)]),
        9,
        &mut o,
    );
    assert_eq!(o.len(), 2);
}

#[test]
fn a_start_nobody_connects_to_is_cut() {
    let mut f = Forwarder::new();
    let g = Rules::of(&[("work", GateKind::Allow)]);
    let mut out = vec![];
    f.request(
        &stick("1-1", "A"),
        "work",
        false,
        false,
        &doms(),
        &g,
        100,
        &mut out,
    )
    .unwrap();
    let mut o = vec![];
    f.expire(100 + START_TTL, &mut o);
    assert_eq!(o.len(), 1);
    assert!(f.sessions.is_empty());
}

#[test]
fn thousands_of_plug_events_stay_bounded() {
    let mut f = Forwarder::new();
    let g = Rules::of(&[("work", GateKind::Ask)]);
    let mut out = vec![];
    let mut asked = 0;
    for i in 0..5000u32 {
        let d = stick(&format!("1-{}", 1 + i % 30), &format!("S{i}"));
        if f.request(
            &d,
            "work",
            false,
            false,
            &doms(),
            &g,
            1000 + u64::from(i),
            &mut out,
        )
        .is_ok()
        {
            asked += 1;
        }
        f.on_report(&[], 1000 + u64::from(i), &mut out);
        assert!(
            f.asks.len() <= MAX_ASKS
                && f.sessions.len() <= MAX_SESSIONS
                && f.notices.len() <= MAX_NOTICES
        );
    }
    assert!(asked > 0);
    assert!(out.is_empty(), "no question ever exported anything");
}

// ---- the relay

#[test]
fn export_reply_is_strict() {
    assert_eq!(parse_export_reply(r#"{"ok":true,"devid":65538,"speed":3}"#), Ok(Export { devid: 65538, speed: 3 }));
    for bad in [
        r#"{"ok":false}"#,
        r#"{"ok":true,"devid":0,"speed":3}"#,
        r#"{"ok":true,"devid":65538,"speed":4}"#,
        r#"{"ok":true,"devid":65538,"speed":7}"#,
        r#"{"ok":true,"devid":-1,"speed":3}"#,
        r#"{"ok":true,"devid":065538,"speed":3}"#,
        r#"{"ok":true,"devid":4294967296,"speed":3}"#,
        r#"{"ok":true,"devid":2147483648,"speed":3}"#,
        r#"{"ok":true,"devid":1,"speed":3,"x":1}"#,
        r#"{"ok":true,"devid":1,"speed":3} "#,
        r#"{"ok":true,"speed":3,"devid":1}"#,
        "",
    ] {
        assert!(parse_export_reply(bad).is_err(), "{bad:?}");
    }
    assert!(parse_export_reply(&"x".repeat(1000)).is_err());
}

#[test]
fn domain_answer_and_header() {
    assert_eq!(parse_domain_answer("OK"), Ok(()));
    assert_eq!(parse_domain_answer("NO no free virtual USB port").unwrap_err(), "no free virtual USB port");
    assert!(parse_domain_answer("NO \u{1b}[31mred\u{7}").unwrap_err().chars().all(|c| c.is_ascii() && !c.is_control()));
    assert!(parse_domain_answer("whatever").is_err());
    assert_eq!(domain_header(&Export { devid: 65538, speed: 3 }), "HXD1 65538 3\n");
    assert_eq!(export_request("1-1.4").unwrap(), r#"{"op":"export","path":"1-1.4"}"#);
    assert!(export_request("../../x").is_err() && unexport_request("1-1\"").is_err());
}

#[test]
fn read_line_consumes_nothing_after_the_newline() {
    let mut c = std::io::Cursor::new(b"OK\nSTREAMBYTES".to_vec());
    assert_eq!(read_line_exact(&mut c, 160).unwrap(), "OK");
    let mut rest = vec![];
    c.read_to_end(&mut rest).unwrap();
    assert_eq!(rest, b"STREAMBYTES");
    assert!(read_line_exact(&mut std::io::Cursor::new(vec![b'a'; 500]), 160).is_err(), "endless line");
    assert!(read_line_exact(&mut std::io::Cursor::new(b"no newline".to_vec()), 160).is_err());
}

#[test]
fn pump_copies_both_ways_and_an_end_ends_both() {
    let (mut usb_host, mut usb_vm) = UnixStream::pair().unwrap();
    let (mut dom_host, mut dom_guest) = UnixStream::pair().unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let s2 = stop.clone();
    let t = std::thread::spawn(move || pump(&mut usb_host, &mut dom_host, &s2));
    usb_vm.write_all(b"hello domain").unwrap();
    let mut b = [0u8; 12];
    dom_guest.read_exact(&mut b).unwrap();
    assert_eq!(&b, b"hello domain");
    dom_guest.write_all(b"and back").unwrap();
    let mut b = [0u8; 8];
    usb_vm.read_exact(&mut b).unwrap();
    assert_eq!(&b, b"and back");
    // a big block passes whole
    let big = vec![7u8; 1 << 20];
    let w = std::thread::spawn({
        let mut u = usb_vm.try_clone().unwrap();
        let big = big.clone();
        move || u.write_all(&big).unwrap()
    });
    let mut got = vec![0u8; big.len()];
    dom_guest.read_exact(&mut got).unwrap();
    assert_eq!(got, big);
    w.join().unwrap();
    // the domain goes away: the USB VM's end is shut down too
    drop(dom_guest);
    let end = t.join().unwrap();
    assert_eq!(end, PumpEnd::DomainSide);
    let mut rest = vec![];
    assert_eq!(usb_vm.read_to_end(&mut rest).unwrap_or(0), 0);
}

#[test]
fn garbage_from_either_end_is_only_bytes_for_the_other_end_and_the_host_stays_up() {
    let (mut uh, mut uv) = UnixStream::pair().unwrap();
    let (mut dh, mut dg) = UnixStream::pair().unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let s2 = stop.clone();
    let t = std::thread::spawn(move || pump(&mut uh, &mut dh, &s2));
    let junk: Vec<u8> = (0..200_000u32)
        .map(|i| (i.wrapping_mul(2654435761) >> 13) as u8)
        .collect();
    uv.write_all(&junk).unwrap();
    let mut got = vec![0u8; junk.len()];
    dg.read_exact(&mut got).unwrap();
    assert_eq!(got, junk, "opaque: not parsed, not changed");
    stop.store(true, Ordering::SeqCst);
    assert_eq!(t.join().unwrap(), PumpEnd::Cut);
}
