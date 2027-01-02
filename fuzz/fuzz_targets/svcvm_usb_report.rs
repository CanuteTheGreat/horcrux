#![no_main]
//! What the USB VM says about its devices is untrusted. Any bytes as a report: the parser must not panic; a report it accepts, fed to the host's
//! forwarding state machine together with requests for every device it names, must keep the invariants: a device with an input interface is never
//! exported, nothing is exported without a request, and no more than the fixed limits are ever held.
use horcrux_svcvm::forward::*;
use horcrux_svcvm::proto::parse_list;
use libfuzzer_sys::fuzz_target;

struct AllowAll;
impl Gate for AllowAll {
    fn usb(&self, _d: &str, class: &str, _v: &str, _p: &str, _s: &str, has_input: bool) -> GateAnswer {
        let kind = if has_input || class != "storage" { GateKind::Deny } else { GateKind::Allow };
        GateAnswer { kind, line: None, reason: String::new() }
    }
}

fuzz_target!(|data: &[u8]| {
    let Ok(text) = std::str::from_utf8(data) else { return };
    let Ok(devs) = parse_list(text, 32) else { return };
    let doms = vec!["work".to_string()];
    let mut f = Forwarder::new();
    let mut out = vec![];
    f.on_report(&devs, 1, &mut out);
    assert!(out.is_empty(), "a report alone exports nothing");
    for (i, d) in devs.iter().enumerate() {
        let before = out.len();
        let r = f.request(d, "work", false, false, &doms, &AllowAll, &format!("{i:032x}"), 2, &mut out);
        let (_, has_input) = device_class(d);
        if has_input {
            assert!(r.is_err() && out.len() == before, "input device exported: {}", d.key());
        }
        assert!(f.sessions.len() <= MAX_SESSIONS && f.asks.len() <= MAX_ASKS);
    }
    f.on_report(&[], 3, &mut out);
    assert!(f.sessions.is_empty());
});
