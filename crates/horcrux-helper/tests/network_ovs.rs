//! A taken-over horcrux-api asks the helper's mount operations for what it must refuse (fake mount/umount that log every call).
use horcrux_helper::ops::Ctx;
use horcrux_helper::policy::Policy;
use horcrux_helper::proto::{Code, Reply};
use horcrux_helper::server;
use serde_json::json;
use std::io::{Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

static ENV: Mutex<()> = Mutex::new(());

struct Lab {
    _d: tempfile::TempDir,
    _g: std::sync::MutexGuard<'static, ()>,
    root: PathBuf,
    sock: PathBuf,
}

fn me() -> u32 {
    nix::unistd::geteuid().as_raw()
}

fn closed(p: &Path) {
    std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o755)).unwrap();
}

fn lab() -> Lab {
    let g = ENV.lock().unwrap_or_else(|e| e.into_inner());
    let d = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(d.path()).unwrap();
    for s in ["", "vms", "iso", "sidecars", "ctl", "outside"] {
        std::fs::create_dir_all(root.join(s)).unwrap();
        closed(&root.join(s));
    }
    std::env::set_var("HORCRUX_VM_SIDECARS", root.join("sidecars"));
    let mut p = Policy::builtin();
    p.rw_roots = vec![root.join("vms")];
    p.ovs_bridges = vec!["br-*".into()];
    p.vxlan_devices = vec!["eth*".into()];
    p.ro_roots = vec![root.join("iso")];
    p.sidecar_dir = root.join("sidecars");
    p.socket = root.join("ctl/helper.sock");
    p.callers = vec![me()];
    p.untrusted = vec![4_242_424];
    let mut ctx = Ctx::new(p);
    let log = root.join("tool.log");
    let state = root.join("ovs.json");
    std::fs::write(&log, "").unwrap();
    std::fs::write(
        &state,
        json!({"bridges": {"br-mine": {"marked": true}, "br-foreign": {"marked": false}, "other": {"marked": true}},
               "ports": {"mine-p": {"bridge": "br-mine", "marked": true}, "foreign-p": {"bridge": "br-mine", "marked": false},
                         "fp": {"bridge": "br-foreign", "marked": true}}})
        .to_string(),
    )
    .unwrap();
    let fake = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/support/fake_ovs.py");
    let pre = |prog: &str| {
        vec![
            fake.display().to_string(),
            state.display().to_string(),
            log.display().to_string(),
            prog.to_string(),
        ]
    };
    ctx.store.ovs_vsctl = pre("ovs-vsctl");
    ctx.store.ovs_ofctl = pre("ovs-ofctl");
    // links: a bridge, a NIC, a VXLAN link, a tap; the ip and bridge tools only log
    let net = root.join("net");
    for (n, files) in [
        ("br0", vec!["bridge/x"]),
        ("eth0", vec!["uevent"]),
        ("wlan0", vec!["uevent"]),
        ("vxlan100", vec!["uevent"]),
        ("tap0", vec!["tun_flags"]),
    ] {
        for f in files {
            let p = net.join(n).join(f);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(
                &p,
                if n == "vxlan100" {
                    "DEVTYPE=vxlan\n"
                } else {
                    ""
                },
            )
            .unwrap();
        }
    }
    let tool = root.join("fake-ip");
    std::fs::write(
        &tool,
        format!("#!/bin/sh\necho \"$@\" >> {}\n", log.display()),
    )
    .unwrap();
    std::fs::set_permissions(&tool, std::fs::Permissions::from_mode(0o755)).unwrap();
    ctx.net.sys_class_net = net;
    ctx.net.ip = vec![tool.display().to_string(), "ip".into()];
    ctx.net.bridge = vec![tool.display().to_string(), "bridge".into()];
    ctx.frame_timeout = Duration::from_millis(1500);
    let ctx = Arc::new(ctx);
    let l = server::bind(&ctx).unwrap();
    let sock = ctx.policy.socket.clone();
    std::thread::spawn(move || {
        let _ = server::serve(l, ctx);
    });
    Lab {
        _d: d,
        _g: g,
        root,
        sock,
    }
}

#[allow(dead_code)]
impl Lab {
    fn ask(&self, op: serde_json::Value) -> Reply {
        let mut s = UnixStream::connect(&self.sock).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(30))).unwrap();
        let body = json!({"v":1,"id":5,"call":op}).to_string();
        let mut f = (body.len() as u32).to_be_bytes().to_vec();
        f.extend_from_slice(body.as_bytes());
        s.write_all(&f).unwrap();
        let mut h = [0u8; 4];
        s.read_exact(&mut h).unwrap();
        let mut b = vec![0u8; u32::from_be_bytes(h) as usize];
        s.read_exact(&mut b).unwrap();
        serde_json::from_slice(&b).unwrap()
    }
    fn refused(&self, op: serde_json::Value) -> Reply {
        let r = self.ask(op.clone());
        assert!(
            matches!(r.code, Code::Refused | Code::Malformed),
            "{op}: {r:?}"
        );
        r
    }
    fn p(&self, rel: &str) -> String {
        self.root.join(rel).display().to_string()
    }
    fn ledger(&self, vm: &str, path: &str) {
        let g = self.root.join("sidecars/.isolation/grants");
        std::fs::create_dir_all(&g).unwrap();
        std::fs::write(
            g.join(format!("{vm}.json")),
            json!({"uid":70001,"grants":[{"path":path,"perm":"rw"}],"sockets":[]}).to_string(),
        )
        .unwrap();
    }
}

impl Lab {
    fn log(&self) -> String {
        std::fs::read_to_string(self.root.join("tool.log")).unwrap_or_default()
    }
    fn state(&self) -> serde_json::Value {
        serde_json::from_str(&std::fs::read_to_string(self.root.join("ovs.json")).unwrap()).unwrap()
    }
    /// the calls that change something (reads are not counted)
    fn changes(&self) -> Vec<String> {
        self.log()
            .lines()
            .filter(|l| {
                ![
                    "list-br",
                    "list-ports",
                    "get ",
                    "port-to-br",
                    "--version",
                    "dump-flows",
                ]
                .iter()
                .any(|r| l.contains(r))
            })
            .map(str::to_string)
            .collect()
    }
}

fn ok(l: &Lab, op: serde_json::Value) {
    let r = l.ask(op.clone());
    assert_eq!(r.code, Code::Ok, "{op}: {r:?}");
}

#[test]
fn bridges_and_ports_are_made_marked_and_removed_by_name() {
    let l = lab();
    ok(
        &l,
        json!({"op":"ovs_bridge_create","name":"br-new","netdev":false,"fail_mode":"secure","protocols":["OpenFlow13"],"controller":"tcp:127.0.0.1:6633"}),
    );
    assert_eq!(l.state()["bridges"]["br-new"]["marked"], true);
    ok(
        &l,
        json!({"op":"ovs_port_add","bridge":"br-new","port":"p1","kind":{"type":"vxlan","remote_ip":"192.168.1.100","key":100},"tag":10,"trunks":[20,30]}),
    );
    assert_eq!(l.state()["ports"]["p1"]["marked"], true);
    let log = l.log();
    assert!(log.contains("add-port br-new p1 -- set interface p1 type=vxlan options:remote_ip=192.168.1.100 options:key=100 -- set port p1 external_ids:horcrux-managed=1"), "{log}");
    assert!(
        log.contains("set port p1 tag=10") && log.contains("set port p1 trunks=[20,30]"),
        "{log}"
    );
    ok(
        &l,
        json!({"op":"ovs_flow_add","bridge":"br-new","table":0,"priority":100,"matches":[["in_port","1"],["dl_vlan","10"]],"actions":["mod_vlan_vid:20","output:2"]}),
    );
    assert!(l.log().contains("add-flow br-new table=0,priority=100,in_port=1,dl_vlan=10,actions=mod_vlan_vid:20,output:2"));
    ok(&l, json!({"op":"ovs_port_set_tag","port":"p1","tag":11}));
    ok(&l, json!({"op":"ovs_flows_delete","bridge":"br-new"}));
    ok(
        &l,
        json!({"op":"ovs_port_delete","bridge":"br-new","port":"p1"}),
    );
    ok(&l, json!({"op":"ovs_bridge_delete","name":"br-new"}));
    assert!(l.state()["bridges"].get("br-new").is_none());
    let r = l.ask(json!({"op":"ovs_query","query":{"what":"list_bridges"}}));
    assert_eq!(r.code, Code::Ok);
}

#[test]
fn ovs_changes_outside_the_policy_or_on_what_the_helper_did_not_make_never_reach_the_tool() {
    let l = lab();
    let before = l.state();
    for op in [
        // a bridge the policy does not list, even one with the mark
        json!({"op":"ovs_bridge_delete","name":"other"}),
        json!({"op":"ovs_bridge_create","name":"evil","netdev":false,"fail_mode":null,"protocols":[],"controller":null}),
        json!({"op":"ovs_port_add","bridge":"other","port":"x","kind":{"type":"internal"},"tag":null,"trunks":[]}),
        // a listed bridge somebody else made
        json!({"op":"ovs_bridge_delete","name":"br-foreign"}),
        json!({"op":"ovs_bridge_create","name":"br-foreign","netdev":false,"fail_mode":null,"protocols":[],"controller":null}),
        json!({"op":"ovs_port_add","bridge":"br-foreign","port":"x","kind":{"type":"system"},"tag":null,"trunks":[]}),
        json!({"op":"ovs_flows_delete","bridge":"br-foreign"}),
        json!({"op":"ovs_flow_add","bridge":"br-foreign","table":0,"priority":1,"matches":[],"actions":["drop"]}),
        // a port the helper did not make, on a bridge it did
        json!({"op":"ovs_port_delete","bridge":"br-mine","port":"foreign-p"}),
        json!({"op":"ovs_port_set_tag","port":"foreign-p","tag":5}),
        json!({"op":"ovs_port_set_trunks","port":"foreign-p","trunks":[5]}),
        // a port on a bridge that is not the helper's
        json!({"op":"ovs_port_set_tag","port":"fp","tag":5}),
        json!({"op":"ovs_query","query":{"what":"dump_flows","bridge":"other"}}),
        // words that would become options or a second flow
        json!({"op":"ovs_flow_add","bridge":"br-mine","table":0,"priority":1,"matches":[["in_port","1,actions=drop"]],"actions":["drop"]}),
        json!({"op":"ovs_flow_add","bridge":"br-mine","table":0,"priority":1,"matches":[],"actions":["output:1,actions=drop"]}),
        json!({"op":"ovs_flow_add","bridge":"br-mine","table":0,"priority":1,"matches":[["in_port=1","1"]],"actions":["drop"]}),
        json!({"op":"ovs_flow_add","bridge":"br-mine","table":0,"priority":1,"matches":[],"actions":[]}),
        json!({"op":"ovs_flow_add","bridge":"br-mine","table":0,"priority":1,"matches":[],"actions":["a b"]}),
        // names, controllers, protocols, tags, addresses
        json!({"op":"ovs_bridge_delete","name":"-v"}),
        json!({"op":"ovs_bridge_delete","name":"br-0123456789abcdef"}),
        json!({"op":"ovs_bridge_delete","name":"br-x;y"}),
        json!({"op":"ovs_bridge_create","name":"br-new","netdev":false,"fail_mode":null,"protocols":[],"controller":"tcp:1.2.3.4:6633 --db=x"}),
        json!({"op":"ovs_bridge_create","name":"br-new","netdev":false,"fail_mode":null,"protocols":["OpenFlow99"],"controller":null}),
        json!({"op":"ovs_port_add","bridge":"br-mine","port":"y","kind":{"type":"gre","remote_ip":"1.2.3.4,options:x=y"},"tag":null,"trunks":[]}),
        json!({"op":"ovs_port_add","bridge":"br-mine","port":"y","kind":{"type":"internal"},"tag":5000,"trunks":[]}),
        json!({"op":"ovs_port_add","bridge":"br-mine","port":"y","kind":{"type":"internal"},"tag":null,"trunks":[0]}),
        json!({"op":"ovs_port_add","bridge":"br-mine","port":"y","kind":{"type":"internal","extra":"x"},"tag":null,"trunks":[]}),
        json!({"op":"ovs_port_add","bridge":"br-mine","port":"y","kind":{"type":"vxlan","remote_ip":"1.2.3.4","key":99999999},"tag":null,"trunks":[]}),
        json!({"op":"ovs_port_set_tag","port":"mine-p","tag":0}),
    ] {
        l.refused(op);
    }
    assert_eq!(l.state(), before);
    assert_eq!(
        l.changes(),
        Vec::<String>::new(),
        "a tool call changed something: {}",
        l.log()
    );
}

fn vx(vni: u32, bridge: &str, device: &str) -> serde_json::Value {
    json!({"op":"vxlan_create","vni":vni,"local":"192.0.2.1","group":null,"remotes":["192.0.2.2","192.0.2.3"],"port":4789,"bridge":bridge,"device":device})
}

#[test]
fn a_vxlan_link_is_made_on_a_listed_device_and_a_bridge() {
    let l = lab();
    ok(&l, vx(200, "br0", "eth0"));
    let log = l.log();
    assert!(
        log.contains("link add vxlan200 type vxlan id 200 dstport 4789 local 192.0.2.1 dev eth0"),
        "{log}"
    );
    assert!(
        log.contains("fdb append 00:00:00:00:00:00 dev vxlan200 dst 192.0.2.3"),
        "{log}"
    );
    assert!(
        log.contains("link set dev vxlan200 up")
            && log.contains("link set dev vxlan200 master br0"),
        "{log}"
    );
    ok(
        &l,
        json!({"op":"vxlan_remote","vni":100,"remote":"192.0.2.9","add":false}),
    );
    ok(&l, json!({"op":"vxlan_delete","vni":100}));
    assert!(l.log().contains("link delete vxlan100"));
    ok(&l, json!({"op":"vxlan_delete","vni":555})); // gone already
    ok(&l, json!({"op":"vxlan_query","query":{"what":"list"}}));
}

#[test]
fn vxlan_links_never_ride_unlisted_devices_or_touch_other_links() {
    let l = lab();
    for op in [
        vx(200, "br0", "wlan0"), // device the policy does not list
        vx(200, "eth0", "eth0"), // not a bridge
        vx(200, "br0", "nope0"), // missing
        vx(16_777_216, "br0", "eth0"),
        json!({"op":"vxlan_create","vni":200,"local":"224.0.0.1","group":null,"remotes":[],"port":4789,"bridge":"br0","device":"eth0"}),
        json!({"op":"vxlan_create","vni":200,"local":"192.0.2.1","group":"192.0.2.77","remotes":[],"port":4789,"bridge":"br0","device":"eth0"}),
        json!({"op":"vxlan_create","vni":200,"local":"192.0.2.1","group":null,"remotes":["224.0.0.5"],"port":4789,"bridge":"br0","device":"eth0"}),
        json!({"op":"vxlan_create","vni":200,"local":"192.0.2.1","group":null,"remotes":[],"port":4789,"bridge":"br0","device":"eth0 up"}),
        json!({"op":"vxlan_create","vni":200,"local":"192.0.2.1","group":null,"remotes":[],"port":4789,"bridge":"br0","device":"eth0","extra":1}),
        json!({"op":"vxlan_delete","vni":16_777_216}),
        json!({"op":"vxlan_remote","vni":100,"remote":"0.0.0.0","add":true}),
        json!({"op":"vxlan_remote","vni":7,"remote":"192.0.2.9","add":true}), // no such VXLAN link
        json!({"op":"vxlan_query","query":{"what":"info","vni":16_777_216}}),
    ] {
        l.refused(op);
    }
    assert_eq!(l.log(), "", "no tool ran");
}
