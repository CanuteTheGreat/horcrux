//! The DHCP/DNS server, the management link tool and the rollback timer: what a taken-over API asks for, and that each refusal leaves
//! the fake tool's log empty.
use horcrux_helper::ops::{execute, Ctx};
use horcrux_helper::policy::Policy;
use horcrux_helper::proto::{parse_frame_body, Code, Request, VERSION};
use serde_json::{json, Value};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

struct Lab {
    dir: tempfile::TempDir,
    ctx: Ctx,
}

fn fake(path: &Path, log: &Path) {
    std::fs::write(
        path,
        format!(
            "#!/bin/sh\necho \"$0 $*\" >> '{log}'\ncat >> '{log}.stdin'\nprintf '{{\"ok\":true}}\\n'\n",
            log = log.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

/// A fake `dnsmasq` that behaves like one: logs its arguments, forks a process called dnsmasq with the same arguments and writes
/// the pid file named in the configuration.
fn fake_dnsmasq(path: &Path, log: &Path) {
    std::fs::write(
        path,
        format!(
            r#"#!/bin/bash
echo "$@" >> '{log}'
conf="${{1#--conf-file=}}"
pidfile=$(sed -n 's/^pid-file=//p' "$conf")
cp "$conf" '{log}.conf'
( exec -a dnsmasq sh -c 'echo $$ > "$0"; sleep 600; exit 0' "$pidfile" "$@" ) >/dev/null 2>&1 &
for i in 1 2 3 4 5 6 7 8 9 10; do [ -s "$pidfile" ] && exit 0; sleep 0.1; done
exit 1
"#,
            log = log.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

impl Lab {
    fn new() -> Lab {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path();
        let mut ctx = Ctx::new(Policy::builtin());
        for sub in ["tools", "sys/br0/bridge", "sys/eth0", "dhcp", "elsewhere"] {
            std::fs::create_dir_all(p.join(sub)).unwrap();
        }
        std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::set_permissions(p.join("dhcp"), std::fs::Permissions::from_mode(0o755)).unwrap();
        ctx.net.sys_class_net = p.join("sys");
        ctx.policy.dhcp_roots = vec![p.join("dhcp")];
        ctx.policy.interface_addresses = vec!["br0 192.0.2.1/24".into()];
        ctx.store.san_tool_dir = Some(p.join("tools"));
        ctx.policy.mgmt_tool = p.join("tools/console-menu");
        ctx.policy.netguard_tool = p.join("tools/horcrux-netguard");
        fake_dnsmasq(&p.join("tools/dnsmasq"), &p.join("dnsmasq.log"));
        fake(&p.join("tools/console-menu"), &p.join("mgmt.log"));
        fake(&p.join("tools/horcrux-netguard"), &p.join("guard.log"));
        Lab { dir, ctx }
    }
    fn path(&self, n: &str) -> PathBuf {
        self.dir.path().join(n)
    }
    fn run(&self, call: Value) -> (Code, String) {
        let r = execute(
            &self.ctx,
            Request {
                v: VERSION,
                id: 1,
                call: serde_json::from_value(call).expect("parses"),
            },
        );
        (r.code, r.message)
    }
    /// The way a frame from the socket is read: parse and the bounds that follow.
    fn wire_refuses(&self, call: Value) -> bool {
        let body = json!({"v": VERSION, "id": 1, "call": call}).to_string();
        parse_frame_body(body.as_bytes()).is_err()
    }
    fn logs_empty(&self) -> bool {
        [
            "dnsmasq.log",
            "mgmt.log",
            "guard.log",
            "mgmt.log.stdin",
            "guard.log.stdin",
        ]
        .iter()
        .all(|f| !self.path(f).exists())
    }
}

fn net(lab: &Lab) -> Value {
    json!({
        "op": "dnsmasq_run",
        "dir": lab.path("dhcp").to_str().unwrap(),
        "net": {
            "id": "br0", "iface": "br0", "address": "192.0.2.1", "prefix": 24,
            "range_start": "192.0.2.100", "range_end": "192.0.2.150",
            "gateway": "192.0.2.1", "lease_time": "12h", "dns_enabled": true,
            "domain": "lab.example",
            "static_leases": [{"mac": "52:54:00:aa:bb:cc", "ip": "192.0.2.10", "hostname": "web1"}],
        }
    })
}

fn record() -> Value {
    json!({
        "version": 1, "interfaces": ["eth0", "eth1"],
        "bond": {"name": "bond0", "mode": "802.3ad", "miimon": 100, "xmit_hash_policy": "layer2+3", "lacp_rate": "fast"},
        "vlan": 42, "address_interface": "bond0.42", "mode": "static", "address": "192.0.2.10/24",
        "gateway": "192.0.2.1", "dns": ["192.0.2.1"], "stack": "dhcpcd",
    })
}

#[test]
fn dnsmasq_refusals_leave_the_fake_log_empty() {
    let lab = Lab::new();
    // option injection cannot be expressed: every text field is a character class, unknown fields do not parse
    for (field, value) in [
        ("domain", json!("lab.example\nconf-dir=/etc/dnsmasq.d")),
        ("domain", json!("conf-dir=/tmp")),
        ("domain", json!("a/b")),
        ("lease_time", json!("12h\nuser=root")),
        ("lease_time", json!("12h,dhcp-script=/bin/sh")),
        ("iface", json!("br0\ninterface=eth0")),
        ("id", json!("../../etc/x")),
        ("conf_dir", json!("/etc/dnsmasq.d")),
        ("dhcp_script", json!("/bin/sh")),
        ("user", json!("root")),
        (
            "static_leases",
            json!([{"mac": "52:54:00:aa:bb:cc", "ip": "192.0.2.10", "hostname": "x\ndhcp-script=/bin/sh"}]),
        ),
        (
            "static_leases",
            json!([{"mac": "52:54:00:aa:bb:cc\ndhcp-script=/x", "ip": "192.0.2.10"}]),
        ),
        ("dns_records", json!([{"name": "a,b", "ip": "192.0.2.5"}])),
        ("dns_servers", json!(["192.0.2.1\nconf-dir=/x"])),
        ("gateway", json!("192.0.2.1,conf-dir=/x")),
    ] {
        let mut call = net(&lab);
        call["net"][field] = value;
        assert!(
            serde_json::from_value::<horcrux_helper::proto::Op>(call).is_err(),
            "{field} was accepted"
        );
    }
    // an option as an extra field of the request itself
    let mut call = net(&lab);
    call["conf_dir"] = json!("/etc");
    assert!(serde_json::from_value::<horcrux_helper::proto::Op>(call).is_err());
    // relations between fields
    for (field, value) in [
        ("range_end", json!("198.51.100.9")),
        ("range_start", json!("192.0.2.200")),
        ("prefix", json!(31)),
        ("gateway", json!("203.0.113.1")),
        ("address", json!("192.0.2.120")),
    ] {
        let mut call = net(&lab);
        call["net"][field] = value;
        assert_eq!(lab.run(call).0, Code::Refused, "{field}");
        assert!(lab.logs_empty());
    }
    // oversized: too many static leases do not fit a frame, nor the bound
    let mut call = net(&lab);
    call["net"]["static_leases"] = json!((0..3000)
        .map(|i| json!({"mac": format!("52:54:00:00:{:02x}:{:02x}", i / 256, i % 256), "ip": "192.0.2.11"}))
        .collect::<Vec<_>>());
    assert!(lab.wire_refuses(call.clone()));
    assert_eq!(lab.run(call).0, Code::Refused);
    // interface not on the policy: absent, not a bridge, address pair not listed
    for (iface, addr) in [
        ("br9", "192.0.2.1"),
        ("eth0", "192.0.2.1"),
        ("br0", "192.0.2.77"),
    ] {
        let mut call = net(&lab);
        call["net"]["iface"] = json!(iface);
        call["net"]["address"] = json!(addr);
        call["net"]["range_start"] = json!("192.0.2.100");
        let (code, msg) = lab.run(call);
        assert!(
            matches!(code, Code::Refused | Code::Failed),
            "{iface} {addr}: {msg}"
        );
        assert!(lab.logs_empty(), "{iface} {addr}");
    }
    let mut call = net(&lab);
    call["net"]["iface"] = json!("eth0");
    assert_eq!(lab.run(call).0, Code::Refused);
    // a directory outside the policy root, a link inside it, a root the API could write
    for dir in [
        "/etc".to_string(),
        lab.path("elsewhere").display().to_string(),
        lab.path("dhcp/../elsewhere").display().to_string(),
    ] {
        let mut call = net(&lab);
        call["dir"] = json!(dir);
        assert!(
            serde_json::from_value::<horcrux_helper::proto::Op>(call.clone()).is_err()
                || lab.run(call).0 == Code::Refused,
            "{dir}"
        );
        assert!(lab.logs_empty());
    }
    std::os::unix::fs::symlink(lab.path("elsewhere"), lab.path("dhcp/link")).unwrap();
    let mut call = net(&lab);
    call["dir"] = json!(lab.path("dhcp/link").display().to_string());
    assert_eq!(lab.run(call).0, Code::Refused);
    std::fs::set_permissions(lab.path("dhcp"), std::fs::Permissions::from_mode(0o777)).unwrap();
    assert_eq!(lab.run(net(&lab)).0, Code::Refused);
    assert!(lab.logs_empty());
    assert!(!lab.path("dhcp/br0.conf").exists());
    std::fs::set_permissions(lab.path("dhcp"), std::fs::Permissions::from_mode(0o755)).unwrap();
    // an unlisted address pair is the policy's decision: with it listed the same request runs
    let (code, msg) = lab.run(net(&lab));
    assert_eq!(code, Code::Ok, "{msg}");
    let stop = json!({"op":"dnsmasq_stop","dir":lab.path("dhcp").to_str().unwrap(),"id":"br0","purge":true});
    assert_eq!(lab.run(stop).0, Code::Ok);
}

#[test]
fn dnsmasq_runs_only_what_the_helper_wrote_and_stops_only_its_own() {
    let lab = Lab::new();
    let (code, msg) = lab.run(net(&lab));
    assert_eq!(code, Code::Ok, "{msg}");
    let conf = lab.path("dhcp/br0.conf");
    let args = std::fs::read_to_string(lab.path("dnsmasq.log")).unwrap();
    assert_eq!(args.trim(), format!("--conf-file={}", conf.display()));
    let text = std::fs::read_to_string(&conf).unwrap();
    let allowed = [
        "# Managed",
        "interface=",
        "bind-interfaces",
        "except-interface=",
        "listen-address=",
        "no-hosts",
        "pid-file=",
        "dhcp-leasefile=",
        "dhcp-authoritative",
        "dhcp-range=",
        "dhcp-option=",
        "port=0",
        "no-resolv",
        "server=",
        "domain=",
        "local=",
        "expand-hosts",
        "host-record=",
        "dhcp-host=",
    ];
    for l in text.lines() {
        assert!(
            allowed.iter().any(|a| l.starts_with(a)),
            "unexpected line {l:?}"
        );
    }
    for bad in [
        "conf-dir",
        "conf-file",
        "dhcp-script",
        "user=",
        "group=",
        "addn-hosts",
        "dhcp-luascript",
    ] {
        assert!(!text.contains(bad), "{bad}");
    }
    assert!(text.contains(&format!("pid-file={}/br0.pid", lab.path("dhcp").display())));
    let pid: i32 = std::fs::read_to_string(lab.path("dhcp/br0.pid"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    assert!(std::path::Path::new(&format!("/proc/{pid}")).exists());
    // a pid record that names another process is not signalled, only removed
    let me = std::process::id();
    std::fs::write(lab.path("dhcp/other.pid"), format!("{me}\n")).unwrap();
    std::fs::write(lab.path("dhcp/other.conf"), "x").unwrap();
    let stop = |id: &str, purge: bool| {
        lab.run(json!({"op":"dnsmasq_stop","dir":lab.path("dhcp").to_str().unwrap(),"id":id,"purge":purge}))
    };
    assert_eq!(stop("other", true).0, Code::Ok);
    assert!(!lab.path("dhcp/other.pid").exists() && !lab.path("dhcp/other.conf").exists());
    // an id that is not an interface name does not parse, so no file outside the directory can be named
    assert!(serde_json::from_value::<horcrux_helper::proto::Op>(
        json!({"op":"dnsmasq_stop","dir":lab.path("dhcp").to_str().unwrap(),"id":"../../etc","purge":true})
    )
    .is_err());
    assert_eq!(stop("br0", true).0, Code::Ok);
    for _ in 0..30 {
        if !Path::new(&format!("/proc/{pid}")).exists() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    assert!(!lab.path("dhcp/br0.conf").exists() && !lab.path("dhcp/br0.pid").exists());
}

#[test]
fn management_tools_come_from_the_policy_with_enum_verbs() {
    let lab = Lab::new();
    // a tool path, a verb that is not in the enum, a confirm mode that is not one, extra fields
    for call in [
        json!({"op":"mgmt_apply","record":record(),"live":true,"timeout_secs":30,"tool_path":"/bin/sh"}),
        json!({"op":"mgmt_apply","record":record(),"live":true,"timeout_secs":30,"tool":"/bin/sh"}),
        json!({"op":"netguard_answer","verb":"pending"}),
        json!({"op":"netguard_answer","verb":"guard"}),
        json!({"op":"netguard_answer","verb":"confirm; id"}),
        json!({"op":"netguard_try_apply","record":record(),"confirm":"never","rollback_secs":60,"timeout_secs":60}),
        json!({"op":"netguard_try_apply","record":record(),"confirm":"auto","rollback_secs":60,"timeout_secs":60,"args":["--help"]}),
    ] {
        assert!(
            serde_json::from_value::<horcrux_helper::proto::Op>(call.clone()).is_err(),
            "{call}"
        );
    }
    // the record: a name that is not an interface, an address that is not one, a mode outside the list
    for (k, v) in [
        ("interfaces", json!(["eth0\n--live"])),
        ("interfaces", json!(["eth0", "eth0"])),
        ("address", json!("192.0.2.10/24; reboot")),
        ("dns", json!(["192.0.2.1 --live"])),
        ("gateway", json!("gw")),
        ("stack", json!("shell")),
        ("mode", json!("static; x")),
        ("address_interface", json!("bond0 x")),
        ("extra", json!(1)),
    ] {
        let mut r = record();
        r[k] = v;
        let call = json!({"op":"mgmt_apply","record":r,"live":false,"timeout_secs":30});
        let parsed = serde_json::from_value::<horcrux_helper::proto::Op>(call);
        match parsed {
            Err(_) => {}
            Ok(op) => {
                let rep = execute(
                    &lab.ctx,
                    Request {
                        v: VERSION,
                        id: 1,
                        call: op,
                    },
                );
                assert_eq!(rep.code, Code::Refused, "{k}");
            }
        }
    }
    let mut bond = record();
    bond["bond"]["mode"] = json!("mode-9");
    assert!(serde_json::from_value::<horcrux_helper::proto::Op>(
        json!({"op":"mgmt_apply","record":bond,"live":false,"timeout_secs":30})
    )
    .is_err());
    // oversized: too many NICs, a payload above the frame, time limits
    let mut big = record();
    big["interfaces"] = json!((0..40).map(|i| format!("nic{i}")).collect::<Vec<_>>());
    let call = json!({"op":"mgmt_apply","record":big,"live":false,"timeout_secs":30});
    assert!(lab.wire_refuses(call.clone()));
    assert_eq!(lab.run(call).0, Code::Refused);
    let mut big = record();
    big["dns"] = json!(vec!["192.0.2.1"; 20000]);
    assert!(
        lab.wire_refuses(json!({"op":"mgmt_apply","record":big,"live":false,"timeout_secs":30}))
    );
    for (op, secs) in [("mgmt_apply", 0), ("mgmt_apply", 601)] {
        let call = json!({"op":op,"record":record(),"live":false,"timeout_secs":secs});
        assert!(lab.wire_refuses(call.clone()));
        assert_eq!(lab.run(call).0, Code::Refused);
    }
    for (rollback, secs) in [(9, 60), (901, 60), (60, 0), (60, 1801)] {
        let call = json!({"op":"netguard_try_apply","record":record(),"confirm":"auto","rollback_secs":rollback,"timeout_secs":secs});
        assert!(lab.wire_refuses(call.clone()));
        assert_eq!(lab.run(call).0, Code::Refused);
    }
    assert!(lab.logs_empty());
}

#[test]
fn management_tools_run_with_fixed_arguments_and_the_helpers_own_stdin() {
    let lab = Lab::new();
    let (code, msg) =
        lab.run(json!({"op":"mgmt_apply","record":record(),"live":true,"timeout_secs":30}));
    assert_eq!(code, Code::Ok, "{msg}");
    let log = std::fs::read_to_string(lab.path("mgmt.log")).unwrap();
    assert_eq!(
        log.trim(),
        format!(
            "{} --mgmt-apply - --live",
            lab.path("tools/console-menu").display()
        )
    );
    let stdin: Value =
        serde_json::from_str(&std::fs::read_to_string(lab.path("mgmt.log.stdin")).unwrap())
            .unwrap();
    assert_eq!(stdin, record());
    let (code, msg) = lab.run(json!({"op":"netguard_try_apply","record":record(),"confirm":"manual","rollback_secs":90,"timeout_secs":30}));
    assert_eq!(code, Code::Ok, "{msg}");
    let (code, _) = lab.run(json!({"op":"netguard_answer","verb":"confirm"}));
    assert_eq!(code, Code::Ok);
    let log = std::fs::read_to_string(lab.path("guard.log")).unwrap();
    let t = lab.path("tools/horcrux-netguard").display().to_string();
    assert_eq!(
        log.lines().collect::<Vec<_>>(),
        [
            format!("{t} try-apply /dev/stdin --timeout 90 --confirm manual"),
            format!("{t} confirm"),
        ]
    );
}

#[test]
fn bonds_are_created_only_by_a_root_api_that_runs_the_operation_itself() {
    let mut lab = Lab::new();
    let log = lab.path("ip.log");
    fake(&lab.path("tools/ip"), &log);
    lab.ctx.net.ip = vec![lab.path("tools/ip").display().to_string()];
    let bond = |mode: &str, miimon: u32| json!({"op":"bond_create","name":"bond0","mode":mode,"miimon":miimon,"xmit_hash_policy":"layer2+3"});
    // a mode outside the list does not parse; a bad miimon is refused by the bounds; the daemon refuses the operation altogether
    assert!(
        serde_json::from_value::<horcrux_helper::proto::Op>(bond("mode-9; reboot", 100)).is_err()
    );
    assert!(lab.wire_refuses(bond("802.3ad", 0)));
    assert_eq!(lab.run(bond("802.3ad", 0)).0, Code::Refused);
    assert_eq!(lab.run(bond("802.3ad", 100)).0, Code::Refused);
    assert!(!log.exists());
    lab.ctx.enforce = false;
    assert_eq!(lab.run(bond("802.3ad", 0)).0, Code::Refused);
    assert!(!log.exists());
    let (code, msg) = lab.run(bond("802.3ad", 100));
    assert_eq!(code, Code::Ok, "{msg}");
    assert!(std::fs::read_to_string(&log).unwrap().trim().ends_with(
        "link add name bond0 type bond mode 802.3ad miimon 100 xmit_hash_policy layer2+3"
    ));
}
