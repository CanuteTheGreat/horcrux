//! The link edits of the node's network page (`link_mtu`, `addr_flush`): only bridges, VLAN and VXLAN links, and a flush only on a
//! device the policy names; every refusal leaves the log of the fake `ip` empty.
use horcrux_helper::ops::{execute, Ctx};
use horcrux_helper::policy::Policy;
use horcrux_helper::proto::{Code, Op, Request, VERSION};
use serde_json::json;
use std::os::unix::fs::PermissionsExt;

fn lab() -> (tempfile::TempDir, Ctx) {
    let d = tempfile::tempdir().unwrap();
    let root = d.path();
    let sys = root.join("sys");
    // br0: a bridge; vl5: a VLAN; eth0: a physical NIC; lo: the loopback
    std::fs::create_dir_all(sys.join("br0/bridge")).unwrap();
    for (n, ty) in [("vl5", "vlan"), ("eth0", ""), ("lo", "")] {
        std::fs::create_dir_all(sys.join(n)).unwrap();
        std::fs::write(sys.join(n).join("uevent"), format!("DEVTYPE={ty}\n")).unwrap();
    }
    let ip = root.join("ip");
    std::fs::write(
        &ip,
        format!(
            "#!/bin/sh\necho \"$*\" >> '{}'\n",
            root.join("log").display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&ip, std::fs::Permissions::from_mode(0o755)).unwrap();
    let mut ctx = Ctx::new(Policy::builtin());
    ctx.net.sys_class_net = sys;
    ctx.net.ip = vec![ip.display().to_string()];
    (d, ctx)
}

fn run(ctx: &Ctx, v: serde_json::Value) -> (Code, String) {
    let r = execute(
        ctx,
        Request {
            v: VERSION,
            id: 1,
            call: serde_json::from_value::<Op>(v).unwrap(),
        },
    );
    (r.code, r.message)
}

fn log(d: &tempfile::TempDir) -> String {
    std::fs::read_to_string(d.path().join("log")).unwrap_or_default()
}

#[test]
fn only_managed_links_change_mtu() {
    let (d, ctx) = lab();
    for (dev, mtu) in [
        ("eth0", 1500),
        ("lo", 1500),
        ("nope", 1500),
        ("br0", 575),
        ("br0", 9217),
        ("br0", 0),
    ] {
        let (code, msg) = run(&ctx, json!({"op":"link_mtu","name":dev,"mtu":mtu}));
        assert!(
            matches!(code, Code::Refused | Code::Failed),
            "{dev} {mtu}: {msg}"
        );
    }
    assert_eq!(log(&d), "");
    for bad in [
        json!({"op":"link_mtu","name":"br0;x","mtu":1500}),
        json!({"op":"link_mtu","name":"br0","mtu":70000}),
        json!({"op":"link_mtu","name":"br0","mtu":1500,"x":1}),
    ] {
        assert!(serde_json::from_value::<Op>(bad.clone()).is_err(), "{bad}");
    }
    assert_eq!(
        run(&ctx, json!({"op":"link_mtu","name":"vl5","mtu":9000})).0,
        Code::Ok
    );
    assert_eq!(log(&d), "link set dev vl5 mtu 9000\n");
}

#[test]
fn a_flush_needs_a_managed_link_the_policy_names() {
    let (d, mut ctx) = lab();
    ctx.policy.interface_addresses = vec![
        "br0 192.0.2.5/24".into(),
        "eth0 192.0.2.6/24".into(),
        "br00 10.0.0.1/8".into(),
    ];
    for dev in ["eth0", "lo", "vl5", "nope"] {
        let (code, msg) = run(&ctx, json!({"op":"addr_flush","dev":dev}));
        assert!(matches!(code, Code::Refused | Code::Failed), "{dev}: {msg}");
    }
    assert_eq!(
        log(&d),
        "",
        "eth0 is named by the policy but is a physical NIC; vl5 is not named"
    );
    assert!(serde_json::from_value::<Op>(json!({"op":"addr_flush","dev":"br0 -6"})).is_err());
    assert_eq!(
        run(&ctx, json!({"op":"addr_flush","dev":"br0"})).0,
        Code::Ok
    );
    assert_eq!(log(&d), "-4 addr flush dev br0\n");
    // the switch off has no policy list
    ctx.enforce = false;
    assert_eq!(
        run(&ctx, json!({"op":"addr_flush","dev":"vl5"})).0,
        Code::Ok
    );
}

#[test]
fn an_empty_policy_flushes_nothing() {
    let (d, ctx) = lab();
    let (code, _) = run(&ctx, json!({"op":"addr_flush","dev":"br0"}));
    assert_eq!(code, Code::Refused);
    assert_eq!(log(&d), "");
}
