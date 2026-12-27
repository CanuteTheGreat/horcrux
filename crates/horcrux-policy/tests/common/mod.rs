#![allow(dead_code)]
use horcrux_policy::*;

pub fn tap(i: &str, mac: &str, ip: Option<&str>, br: &str) -> TapView {
    TapView {
        ifname: i.into(),
        mac: mac.into(),
        ipv4: ip.map(String::from),
        bridge: br.into(),
    }
}

pub fn dom(id: &str, label: &str, taps: Vec<TapView>, cid: Option<u32>) -> DomainView {
    DomainView {
        id: id.into(),
        label: label.into(),
        taps,
        vsock_cid: cid,
        is_netvm: false,
        vm_id: None,
    }
}

/// work (blue), personal (green), web (red), vault (black), net (the network VM)
pub fn domains() -> Vec<DomainView> {
    let mut net = dom(
        "net",
        "black",
        vec![
            tap("tapnet0", "52:54:00:00:00:01", None, "hxwork"),
            tap("tapnet1", "52:54:00:00:00:02", None, "hxweb"),
        ],
        Some(3),
    );
    net.label = "net".into();
    net.is_netvm = true;
    vec![
        dom(
            "work",
            "blue",
            vec![tap(
                "tapwork",
                "52:54:00:00:01:01",
                Some("10.1.0.2"),
                "hxwork",
            )],
            Some(10),
        ),
        dom(
            "personal",
            "green",
            vec![tap(
                "tappers",
                "52:54:00:00:02:01",
                Some("10.1.0.3"),
                "hxwork",
            )],
            Some(11),
        ),
        dom(
            "web",
            "red",
            vec![tap(
                "tapweb",
                "52:54:00:00:03:01",
                Some("10.2.0.2"),
                "hxweb",
            )],
            Some(12),
        ),
        dom("vault", "black", vec![], Some(13)),
        net,
    ]
}

pub const SAMPLE: &str = r#"
version = 1
[defaults]
audit = "all"

[[rule]]
from = "work"
to = "net"
allow = ["dns", "https"]

[[rule]]
from = "web"
to = "net"
allow = ["dns", "http", "https"]

[[rule]]
from = "work"
to = "personal"
clipboard = "ask"
file = "deny"
url = "allow"

[[rule]]
from = "vault"
to = "work"
clipboard = "ask"
"#;

pub fn compiled() -> Compiled {
    compile(&parse(SAMPLE).unwrap(), &domains()).unwrap()
}
