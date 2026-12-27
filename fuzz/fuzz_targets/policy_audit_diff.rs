#![no_main]
//! Two arbitrary policy files compiled against the same domains, then diffed: no panic, and a diff of a policy with itself is empty.
use horcrux_policy::diff::diff;
use horcrux_policy::{compile, parse, DomainView, TapView};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let Ok(text) = std::str::from_utf8(data) else {
        return;
    };
    let (a, b) = text.split_once("\n#----\n").unwrap_or((text, ""));
    let tap = |i: &str, m: &str| TapView {
        ifname: i.into(),
        mac: m.into(),
        ipv4: None,
        bridge: "hxz-w".into(),
    };
    let doms = vec![
        DomainView {
            id: "work".into(),
            label: "red".into(),
            taps: vec![tap("t1", "52:54:00:00:00:01")],
            vsock_cid: Some(10),
            is_netvm: false,
            vm_id: None,
        },
        DomainView {
            id: "home".into(),
            label: "green".into(),
            taps: vec![tap("t2", "52:54:00:00:00:02")],
            vsock_cid: Some(11),
            is_netvm: false,
            vm_id: None,
        },
    ];
    let ca = parse(a).ok().and_then(|p| compile(&p, &doms).ok());
    let cb = parse(b).ok().and_then(|p| compile(&p, &doms).ok());
    if let (Some(x), Some(y)) = (&ca, &cb) {
        let _ = diff(x, y);
    }
    if let Some(x) = &ca {
        assert!(diff(x, x).is_empty());
    }
});
