//! The operations of the SDN zones (`vxlan_link`, `fdb_flood`, `link_ipv6_off`, `ip_forward_on`, 802.1ad VLANs, addresses on zone
//! bridges, `image_ingest`, `lxc_init_pid`): what a taken-over API must not get, and the exact command lines of what it may. Every
//! refusal leaves the log of the fake tools empty.
use horcrux_helper::ops::{execute, Ctx};
use horcrux_helper::policy::Policy;
use horcrux_helper::proto::{Code, Op, Request, VERSION};
use serde_json::json;
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::{Path, PathBuf};

struct Lab {
    d: tempfile::TempDir,
    ctx: Ctx,
}

fn tool(path: &Path, body: &str) {
    std::fs::write(path, format!("#!/bin/sh\n{body}\n")).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

fn lab() -> Lab {
    let d = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(d.path()).unwrap();
    for s in [
        "",
        "sys",
        "proc_sys/net/ipv6/conf/vn1",
        "proc_sys/net/ipv4",
        "vms",
        "ingest",
        "tools",
    ] {
        std::fs::create_dir_all(root.join(s)).unwrap();
        std::fs::set_permissions(root.join(s), std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let sys = root.join("sys");
    // vn1: a zone bridge; other: a bridge that is not a zone's; vx5: a VXLAN link; eth0: a physical NIC; tap0: a tap
    std::fs::create_dir_all(sys.join("vn1/bridge")).unwrap();
    std::fs::create_dir_all(sys.join("other/bridge")).unwrap();
    for (n, ty) in [("vx5", "vxlan"), ("eth0", ""), ("qs100", "vlan")] {
        std::fs::create_dir_all(sys.join(n)).unwrap();
        std::fs::write(sys.join(n).join("uevent"), format!("DEVTYPE={ty}\n")).unwrap();
    }
    std::fs::create_dir_all(sys.join("tap0")).unwrap();
    std::fs::write(sys.join("tap0/tun_flags"), "0x1002\n").unwrap();
    let log = root.join("log");
    for n in ["ip", "bridge", "lxc-info"] {
        tool(
            &root.join("tools").join(n),
            &format!(
                "echo \"{n} $*\" >> '{}'\n[ \"{n}\" = lxc-info ] && echo 4242\nexit 0",
                log.display()
            ),
        );
    }
    // qemu-img: logs, answers `info` from info.json, makes the last argument of `convert`
    tool(
        &root.join("tools/qemu-img"),
        &format!(
            "echo \"qemu-img $*\" >> '{log}'\ncase \"$1\" in info) cat '{info}';; convert) for a; do last=$a; done; echo converted > \"$last\";; esac\nexit 0",
            log = log.display(),
            info = root.join("info.json").display()
        ),
    );
    std::fs::write(
        root.join("info.json"),
        r#"{"format":"qcow2","virtual-size":1073741824}"#,
    )
    .unwrap();
    let mut p = Policy::builtin();
    p.sdn_bridges = vec!["vn*".into()];
    p.rw_roots = vec![root.join("vms")];
    p.ro_roots = vec![];
    p.ingest_roots = vec![root.join("ingest")];
    p.lxc_paths = vec!["/var/lib/lxc".into()];
    p.untrusted = vec![4_242_424];
    let mut ctx = Ctx::new(p);
    ctx.net.sys_class_net = sys;
    ctx.net.ip = vec![root.join("tools/ip").display().to_string()];
    ctx.net.bridge = vec![root.join("tools/bridge").display().to_string()];
    ctx.net.proc_sys = root.join("proc_sys");
    ctx.store.qemu_img = vec![root.join("tools/qemu-img").display().to_string()];
    ctx.store.san_tool_dir = Some(root.join("tools"));
    Lab { d, ctx }
}

impl Lab {
    fn root(&self) -> PathBuf {
        std::fs::canonicalize(self.d.path()).unwrap()
    }
    fn run(&self, v: serde_json::Value) -> (Code, String) {
        // a value the types refuse never reaches an operation (the daemon answers `malformed`)
        let call = match serde_json::from_value::<Op>(v) {
            Ok(c) => c,
            Err(e) => return (Code::Malformed, e.to_string()),
        };
        let r = execute(
            &self.ctx,
            Request {
                v: VERSION,
                id: 1,
                call,
            },
        );
        (r.code, r.message)
    }
    fn log(&self) -> String {
        std::fs::read_to_string(self.root().join("log")).unwrap_or_default()
    }
    fn refused(&self, v: serde_json::Value) {
        let (c, m) = self.run(v.clone());
        assert!(
            matches!(c, Code::Refused | Code::Malformed),
            "{v}: {c:?} {m}"
        );
    }
}

#[test]
fn a_vxlan_carrier_only_for_a_zone_bridge_with_its_own_name() {
    let l = lab();
    for v in [
        json!({"op":"vxlan_link","name":"vx6","vni":5,"port":4789,"local":null,"bridge":"vn1"}),
        json!({"op":"vxlan_link","name":"vx5","vni":5,"port":4789,"local":null,"bridge":"other"}),
        json!({"op":"vxlan_link","name":"vx5","vni":5,"port":4789,"local":null,"bridge":"eth0"}),
        json!({"op":"vxlan_link","name":"vx5","vni":5,"port":4789,"local":null,"bridge":"nope"}),
        json!({"op":"vxlan_link","name":"vx5","vni":5,"port":4789,"local":"224.0.0.1","bridge":"vn1"}),
        json!({"op":"vxlan_link","name":"vx5","vni":5,"port":4789,"local":"0.0.0.0","bridge":"vn1"}),
        json!({"op":"vxlan_link","name":"eth0","vni":0,"port":4789,"local":null,"bridge":"vn1"}),
        json!({"op":"vxlan_link","name":"vx0","vni":0,"port":4789,"local":null,"bridge":"vn1"}),
        json!({"op":"vxlan_link","name":"vx16777216","vni":16777216,"port":4789,"local":null,"bridge":"vn1"}),
        json!({"op":"vxlan_link","name":"vx5","vni":5,"port":0,"local":null,"bridge":"vn1"}),
    ] {
        l.refused(v);
    }
    // a name that is there and is not a VXLAN link
    std::fs::create_dir_all(l.root().join("sys/vx9")).unwrap();
    l.refused(
        json!({"op":"vxlan_link","name":"vx9","vni":9,"port":4789,"local":null,"bridge":"vn1"}),
    );
    assert_eq!(l.log(), "", "a refusal started a tool");
}

#[test]
fn an_empty_sdn_policy_creates_no_carrier() {
    let mut l = lab();
    l.ctx.policy.sdn_bridges = vec![];
    l.refused(
        json!({"op":"vxlan_link","name":"vx5","vni":5,"port":4789,"local":null,"bridge":"vn1"}),
    );
    l.refused(json!({"op":"link_ipv6_off","dev":"vn1"}));
    l.refused(json!({"op":"ip_forward_on"}));
    assert_eq!(l.log(), "");
    assert!(!l.root().join("proc_sys/net/ipv4/ip_forward").exists());
}

#[test]
fn a_vxlan_carrier_command_lines() {
    let l = lab();
    let (c, m) = l.run(json!({"op":"vxlan_link","name":"vx7","vni":7,"port":4789,"local":"192.0.2.1","bridge":"vn1"}));
    assert_eq!(c, Code::Ok, "{m}");
    let (c, m) = l.run(
        json!({"op":"vxlan_link","name":"vx8","vni":8,"port":4790,"local":null,"bridge":"vn1"}),
    );
    assert_eq!(c, Code::Ok, "{m}");
    assert_eq!(
        l.log(),
        "ip link add vx7 type vxlan id 7 dstport 4789 local 192.0.2.1\n\
         ip link set dev vx7 master vn1\n\
         ip link add vx8 type vxlan id 8 dstport 4790\n\
         ip link set dev vx8 master vn1\n"
    );
}

#[test]
fn flood_entries_only_on_vxlan_links_to_unicast_peers() {
    let l = lab();
    for (dev, dst) in [
        ("eth0", "192.0.2.9"),
        ("vn1", "192.0.2.9"),
        ("tap0", "192.0.2.9"),
        ("nope", "192.0.2.9"),
        ("vx5", "224.0.0.1"),
        ("vx5", "0.0.0.0"),
    ] {
        l.refused(json!({"op":"fdb_flood","dev":dev,"dst":dst,"add":true}));
    }
    assert_eq!(l.log(), "");
    assert_eq!(
        l.run(json!({"op":"fdb_flood","dev":"vx5","dst":"192.0.2.9","add":true}))
            .0,
        Code::Ok
    );
    assert_eq!(
        l.run(json!({"op":"fdb_flood","dev":"vx5","dst":"192.0.2.9","add":false}))
            .0,
        Code::Ok
    );
    assert_eq!(
        l.log(),
        "bridge fdb append 00:00:00:00:00:00 dev vx5 dst 192.0.2.9\nbridge fdb del 00:00:00:00:00:00 dev vx5 dst 192.0.2.9\n"
    );
    for bad in [
        json!({"op":"fdb_flood","dev":"vx5","dst":"192.0.2.9; reboot","add":true}),
        json!({"op":"fdb_flood","dev":"vx5","dst":"192.0.2.9","add":true,"mac":"aa:bb:cc:dd:ee:ff"}),
        json!({"op":"fdb_flood","dev":"vx 5","dst":"192.0.2.9","add":true}),
    ] {
        assert!(serde_json::from_value::<Op>(bad).is_err());
    }
}

#[test]
fn the_sysctl_edits_touch_one_file_each() {
    let l = lab();
    for dev in ["other", "eth0", "vx5", "nope"] {
        l.refused(json!({"op":"link_ipv6_off","dev":dev}));
    }
    assert!(
        std::fs::read_dir(l.root().join("proc_sys/net/ipv6/conf/vn1"))
            .unwrap()
            .next()
            .is_none()
    );
    assert_eq!(l.run(json!({"op":"link_ipv6_off","dev":"vn1"})).0, Code::Ok);
    assert_eq!(
        std::fs::read_to_string(l.root().join("proc_sys/net/ipv6/conf/vn1/disable_ipv6")).unwrap(),
        "1"
    );
    // a kernel without IPv6 has no such file: nothing to switch off
    std::fs::remove_dir_all(l.root().join("proc_sys/net/ipv6")).unwrap();
    assert_eq!(l.run(json!({"op":"link_ipv6_off","dev":"vn1"})).0, Code::Ok);
    assert_eq!(l.run(json!({"op":"ip_forward_on"})).0, Code::Ok);
    assert_eq!(
        std::fs::read_to_string(l.root().join("proc_sys/net/ipv4/ip_forward")).unwrap(),
        "1"
    );
    assert_eq!(l.log(), "");
}

#[test]
fn qinq_service_links_ride_on_a_real_device_only() {
    let l = lab();
    l.refused(
        json!({"op":"vlan_create","parent":"vx5","id":200,"name":"qs200","protocol":"dot1ad"}),
    );
    l.refused(
        json!({"op":"vlan_create","parent":"tap0","id":200,"name":"qs200","protocol":"dot1ad"}),
    );
    l.refused(
        json!({"op":"vlan_create","parent":"eth0","id":200,"name":"vn1","protocol":"dot1ad"}),
    );
    assert_eq!(l.log(), "");
    assert_eq!(
        l.run(
            json!({"op":"vlan_create","parent":"eth0","id":200,"name":"qs200","protocol":"dot1ad"})
        )
        .0,
        Code::Ok
    );
    assert_eq!(
        l.run(json!({"op":"vlan_create","parent":"qs100","id":7,"name":"cv7"}))
            .0,
        Code::Ok
    );
    assert_eq!(
        l.log(),
        "ip link add link eth0 name qs200 type vlan protocol 802.1ad id 200\nip link set dev qs200 up\n\
         ip link add link qs100 name cv7 type vlan id 7\nip link set dev cv7 up\n"
    );
    assert!(serde_json::from_value::<Op>(
        json!({"op":"vlan_create","parent":"eth0","id":200,"name":"q","protocol":"dot1x"})
    )
    .is_err());
}

#[test]
fn a_bridge_made_down_stays_down() {
    let l = lab();
    assert_eq!(
        l.run(json!({"op":"bridge_create","name":"vn2","vlan_filtering":true,"up":false}))
            .0,
        Code::Ok
    );
    assert_eq!(
        l.log(),
        "ip link add name vn2 type bridge\nip link set dev vn2 type bridge vlan_filtering 1\n"
    );
    assert_eq!(
        l.run(json!({"op":"bridge_create","name":"vn3","vlan_filtering":false}))
            .0,
        Code::Ok
    );
    assert!(l
        .log()
        .ends_with("ip link add name vn3 type bridge\nip link set dev vn3 up\n"));
}

#[test]
fn zone_bridges_take_addresses_other_devices_need_the_policy_list() {
    let l = lab();
    for dev in ["other", "eth0", "vx5", "nope"] {
        l.refused(json!({"op":"interface_address","dev":dev,"addr":"10.9.0.1","prefix":24,"add":true,"nodad":false}));
    }
    assert_eq!(l.log(), "");
    assert_eq!(l.run(json!({"op":"interface_address","dev":"vn1","addr":"10.9.0.1","prefix":24,"add":true,"nodad":false})).0, Code::Ok);
    assert_eq!(l.log(), "ip addr add 10.9.0.1/24 dev vn1\n");
    let mut l2 = lab();
    l2.ctx.policy.sdn_bridges = vec![];
    l2.refused(json!({"op":"interface_address","dev":"vn1","addr":"10.9.0.1","prefix":24,"add":true,"nodad":false}));
    assert_eq!(l2.log(), "");
}

#[test]
fn the_sdn_table_is_an_ordinary_ruleset_of_a_listed_table() {
    let l = lab();
    let script = "table inet horcrux_sdn\ndelete table inet horcrux_sdn\ntable inet horcrux_sdn {\n  chain postrouting {\n    type nat hook postrouting priority srcnat; policy accept;\n    ip saddr 10.9.0.0/24 oifname != \"vn1\" masquerade\n  }\n}\n";
    assert!(serde_json::from_value::<Op>(
        json!({"op":"nft_ruleset","script":script,"check_only":true})
    )
    .is_ok());
    // a table that is not on the list is refused, and so is a script that names a second one
    let mut l2 = lab();
    l2.ctx.policy.nft_tables = vec!["horcrux".into()];
    l2.refused(json!({"op":"nft_ruleset","script":script,"check_only":false}));
    assert_eq!(l.log(), "");
}

#[test]
fn an_ingest_reads_only_below_its_directory_and_only_a_flat_qcow2() {
    let l = lab();
    let r = l.root();
    let dst = |n: &str| r.join("vms").join(n).display().to_string();
    std::fs::write(r.join("ingest/ok.qcow2"), "qcow").unwrap();
    std::fs::write(r.join("outside.qcow2"), "qcow").unwrap();
    symlink(r.join("outside.qcow2"), r.join("ingest/link.qcow2")).unwrap();
    std::fs::create_dir_all(r.join("outside_dir")).unwrap();
    std::fs::write(r.join("outside_dir/x.qcow2"), "qcow").unwrap();
    symlink(r.join("outside_dir"), r.join("ingest/dirlink")).unwrap();
    for (src, d) in [
        (r.join("outside.qcow2"), "a"),
        (r.join("ingest/link.qcow2"), "b"),
        (r.join("ingest/dirlink/x.qcow2"), "c"),
        (r.join("ingest/missing.qcow2"), "d"),
        (r.join("ingest"), "e"),
        (r.join("vms/../outside.qcow2"), "f"),
    ] {
        let (c, m) = l.run(json!({"op":"image_ingest","src":src.display().to_string(),"dst":dst(d),"size_bytes":null,"vm_id":null}));
        assert!(
            matches!(c, Code::Refused | Code::Malformed | Code::Failed),
            "{src:?}: {c:?} {m}"
        );
        assert!(!Path::new(&dst(d)).exists());
    }
    // the destination must be new, and below a write root
    std::fs::write(r.join("vms/there"), "x").unwrap();
    l.refused(json!({"op":"image_ingest","src":r.join("ingest/ok.qcow2").display().to_string(),"dst":dst("there"),"size_bytes":null,"vm_id":null}));
    l.refused(json!({"op":"image_ingest","src":r.join("ingest/ok.qcow2").display().to_string(),"dst":r.join("elsewhere").display().to_string(),"size_bytes":null,"vm_id":null}));
    l.refused(json!({"op":"image_ingest","src":r.join("ingest/ok.qcow2").display().to_string(),"dst":dst("sz"),"size_bytes":1000,"vm_id":null}));
    assert_eq!(l.log(), "", "a refusal started qemu-img");
    // a backing file, an external data file
    for info in [
        r#"{"format":"qcow2","virtual-size":1073741824,"backing-filename":"/etc/shadow"}"#,
        r#"{"format":"qcow2","virtual-size":1073741824,"format-specific":{"type":"qcow2","data":{"data-file":"/dev/sda"}}}"#,
        r#"{"format":"raw","virtual-size":1073741824}"#,
    ] {
        std::fs::write(r.join("info.json"), info).unwrap();
        l.refused(json!({"op":"image_ingest","src":r.join("ingest/ok.qcow2").display().to_string(),"dst":dst("bk"),"size_bytes":null,"vm_id":null}));
        assert!(
            !Path::new(&dst("bk")).exists(),
            "the destination of a refused image stays"
        );
        assert!(!r.join("vms/.bk.ingest").exists(), "the private copy stays");
    }
    // the plain case: a private copy is converted, the copy goes, and the disk is grown only when it is bigger
    std::fs::write(
        r.join("info.json"),
        r#"{"format":"qcow2","virtual-size":1073741824}"#,
    )
    .unwrap();
    std::fs::write(r.join("log"), "").unwrap();
    let (c, m) = l.run(json!({"op":"image_ingest","src":r.join("ingest/ok.qcow2").display().to_string(),"dst":dst("disk"),"size_bytes":2147483648u64,"vm_id":null}));
    assert_eq!(c, Code::Ok, "{m}");
    assert!(Path::new(&dst("disk")).exists());
    assert!(!r.join("vms/.disk.ingest").exists());
    let log = l.log();
    let snap = r.join("vms/.disk.ingest").display().to_string();
    assert!(
        log.contains(&format!("qemu-img info --output=json -f qcow2 {snap}\n")),
        "{log}"
    );
    assert!(
        log.contains(&format!(
            "qemu-img convert -f qcow2 -O qcow2 {snap} {}\n",
            dst("disk")
        )),
        "{log}"
    );
    assert!(
        log.contains(&format!(
            "qemu-img resize -f qcow2 {} 2147483648\n",
            dst("disk")
        )),
        "{log}"
    );
    let (c, _) = l.run(json!({"op":"image_ingest","src":r.join("ingest/ok.qcow2").display().to_string(),"dst":dst("disk2"),"size_bytes":536870912u64,"vm_id":null}));
    assert_eq!(c, Code::Ok);
    assert!(
        !l.log()
            .contains(&format!("resize -f qcow2 {}", dst("disk2"))),
        "a disk is only grown"
    );
}

#[test]
fn lxc_init_pid_asks_only_the_listed_store() {
    let l = lab();
    for v in [
        json!({"op":"lxc_init_pid","name":"web","lxc_path":"/etc"}),
        json!({"op":"lxc_init_pid","name":"web","lxc_path":"/var/lib/lxc/.."}),
    ] {
        let (c, _) = l.run(v);
        assert!(matches!(c, Code::Refused | Code::Malformed));
    }
    for bad in ["-n", "a b", "a;b", "", "../x", "x/y"] {
        assert!(
            serde_json::from_value::<Op>(json!({"op":"lxc_init_pid","name":bad,"lxc_path":null}))
                .is_err(),
            "{bad}"
        );
    }
    assert_eq!(l.log(), "");
    let r = l.run(json!({"op":"lxc_init_pid","name":"web","lxc_path":null}));
    assert_eq!(r.0, Code::Ok, "{}", r.1);
    assert_eq!(
        l.run(json!({"op":"lxc_init_pid","name":"web-1.a_b","lxc_path":"/var/lib/lxc"}))
            .0,
        Code::Ok
    );
    assert_eq!(
        l.log(),
        "lxc-info -n web -p -H\nlxc-info -P /var/lib/lxc -n web-1.a_b -p -H\n"
    );
}

#[test]
fn the_switch_off_checks_nothing_by_policy() {
    // a root API runs the same code in its own process: no policy lists, no kind checks by name (the kernel is the judge)
    let mut l = lab();
    l.ctx.enforce = false;
    l.ctx.policy.sdn_bridges = vec![];
    for v in [
        json!({"op":"vxlan_link","name":"vx5","vni":5,"port":4789,"local":null,"bridge":"other"}),
        json!({"op":"fdb_flood","dev":"vx5","dst":"192.0.2.9","add":true}),
        json!({"op":"interface_address","dev":"other","addr":"10.9.0.1","prefix":24,"add":true,"nodad":false}),
        json!({"op":"ip_forward_on"}),
    ] {
        let (c, m) = l.run(v.clone());
        assert_eq!(c, Code::Ok, "{v}: {m}");
    }
    assert!(l
        .log()
        .contains("ip link add vx5 type vxlan id 5 dstport 4789\n"));
}
