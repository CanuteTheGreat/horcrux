#![no_main]
//! Any bytes as a policy file: parse and compile must not panic or allocate without bound, and a file that parses and
//! compiles must produce an nft ruleset that contains the default-deny rule and no text the file could have injected.
use horcrux_policy::{compile, parse, DomainView, TapView};
use libfuzzer_sys::fuzz_target;

fn domains() -> Vec<DomainView> {
    let tap = |i: &str, m: &str, b: &str| TapView {
        ifname: i.into(),
        mac: m.into(),
        ipv4: Some("10.0.0.2".into()),
        bridge: b.into(),
    };
    let d = |id: &str, label: &str, taps: Vec<TapView>, cid: u32| DomainView {
        id: id.into(),
        label: label.into(),
        taps,
        vsock_cid: Some(cid),
        is_netvm: false,
        vm_id: None,
    };
    vec![
        d(
            "work",
            "blue",
            vec![tap("tapwork", "52:54:00:00:01:01", "hxz-work")],
            1010,
        ),
        d(
            "personal",
            "green",
            vec![tap("tappers", "52:54:00:00:02:01", "hxz-work")],
            1011,
        ),
        d("vault", "black", vec![], 1013),
        DomainView {
            id: "net".into(),
            label: "net".into(),
            taps: vec![tap("hxn-work", "52:54:00:48:58:01", "hxz-work")],
            vsock_cid: Some(1003),
            is_netvm: true,
            vm_id: None,
        },
    ]
}

fuzz_target!(|data: &[u8]| {
    let Ok(text) = std::str::from_utf8(data) else {
        return;
    };
    if let Ok(p) = parse(text) {
        if let Ok(c) = compile(&p, &domains()) {
            assert!(c.nft.contains("default deny between domains"));
            // every line of the ruleset is one we generate: no user text reaches it except through validated fields
            for l in c.nft.lines() {
                assert!(
                    !l.contains("flush ruleset") && !l.contains("include "),
                    "injected: {l}"
                );
            }
        }
    }
});
