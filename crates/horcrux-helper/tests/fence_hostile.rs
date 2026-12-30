//! Fencing: every refusal leaves the fake tools' log empty; the accepted calls use fixed argument layouts and
//! keep every secret off the command line.
use horcrux_helper::ops::{execute, Ctx};
use horcrux_helper::policy::Policy;
use horcrux_helper::proto::{Code, Op, Request, VERSION};
use serde_json::{json, Value};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

fn mode(p: &Path, m: u32) {
    std::fs::set_permissions(p, std::fs::Permissions::from_mode(m)).unwrap();
}

struct Lab {
    dir: tempfile::TempDir,
    ctx: Ctx,
}

impl Lab {
    fn new() -> Lab {
        let dir = tempfile::tempdir().unwrap();
        for name in ["virsh", "ipmitool", "snmpget", "snmpset", "reboot"] {
            let file = dir.path().join(name);
            std::fs::write(
                &file,
                format!(
                    "#!/bin/sh\necho \"{name} $@ conf=$SNMPCONFPATH\" >> '{}'\n[ \"{name}\" = ipmitool ] && echo 'Chassis Power is on'\nexit 0\n",
                    dir.path().join("log").display()
                ),
            )
            .unwrap();
            mode(&file, 0o755);
        }
        let mut ctx = Ctx::new(Policy::builtin());
        ctx.store.root = dir.path().to_owned();
        ctx.store.san_tool_dir = Some(dir.path().to_owned());
        let lab = Lab { dir, ctx };
        let root = lab.root();
        std::fs::create_dir_all(root.join("pdu")).unwrap();
        std::fs::create_dir_all(root.join("bmc")).unwrap();
        lab.inventory(
            "[lab]\nagent='libvirt'\naddress='lab-vm'\n\
             [bmc]\nagent='ipmi'\naddress='10.0.0.5'\nuser='admin'\n\
             [pdu]\nagent='snmp'\naddress='10.0.0.6'\noid='1.3.6.1.4.1.318.1.1.4.4.2.1.3.1'\nreboot_value=3\n\
             [uri]\nagent='libvirt'\naddress='qemu+ssh://evil/system'\n",
        );
        lab.write(&root.join("bmc/password"), "hunter2\n", 0o600);
        lab.write(&root.join("pdu/snmp.conf"), "defCommunity s3cret\n", 0o600);
        lab
    }
    fn root(&self) -> std::path::PathBuf {
        self.dir.path().join("etc/horcrux/helper")
    }
    fn write(&self, p: &Path, text: &str, m: u32) {
        std::fs::write(p, text).unwrap();
        mode(p, m);
    }
    fn inventory(&self, text: &str) {
        self.write(&self.root().join("fence.toml"), text, 0o600);
    }
    fn log(&self) -> String {
        std::fs::read_to_string(self.dir.path().join("log")).unwrap_or_default()
    }
    fn clear(&self) {
        let _ = std::fs::remove_file(self.dir.path().join("log"));
    }
    fn run(&self, value: Value) -> Code {
        let call: Op = match serde_json::from_value(value) {
            Ok(c) => c,
            Err(_) => return Code::Refused,
        };
        execute(
            &self.ctx,
            Request {
                v: VERSION,
                id: 1,
                call,
            },
        )
        .code
    }
    fn fence(&self, agent: &str, target: &str, verb: &str, dry: bool) -> Code {
        self.run(
            json!({"op":"fence_action","agent":agent,"target":target,"verb":verb,"dry_run":dry}),
        )
    }
}

#[test]
fn refusals_never_start_a_tool() {
    let lab = Lab::new();
    // node not in the file, wrong agent for the node, hostile node names
    for (agent, target) in [
        ("libvirt", "outside"),
        ("ipmi", "lab"),
        ("snmp", "bmc"),
        ("libvirt", "bmc"),
        ("libvirt", "../lab"),
        ("libvirt", "lab;reboot"),
        ("libvirt", "qemu+ssh://evil/system"),
        ("ipmi", ""),
        ("libvirt", "-c"),
    ] {
        for dry in [false, true] {
            assert_eq!(
                lab.fence(agent, target, "off", dry),
                Code::Refused,
                "{agent} {target}"
            );
        }
    }
    // an inventory address that is a URI is not an address
    assert_eq!(lab.fence("libvirt", "uri", "off", false), Code::Refused);
    // agent outside the enum, verb outside the enum, API-supplied address, URI, OID, command, credential
    for value in [
        json!({"op":"fence_action","agent":"ssh","target":"lab","verb":"off","dry_run":false}),
        json!({"op":"fence_action","agent":"redfish","target":"lab","verb":"off","dry_run":false}),
        json!({"op":"fence_action","agent":"libvirt","target":"lab","verb":"destroy --graceful","dry_run":false}),
        json!({"op":"fence_action","agent":"libvirt","target":"lab","verb":"off","dry_run":false,"address":"10.9.9.9"}),
        json!({"op":"fence_action","agent":"libvirt","target":"lab","verb":"off","dry_run":false,"uri":"qemu+ssh://evil/system"}),
        json!({"op":"fence_action","agent":"snmp","target":"pdu","verb":"off","dry_run":false,"oid":"1.2.3"}),
        json!({"op":"fence_action","agent":"ipmi","target":"bmc","verb":"off","dry_run":false,"password":"x"}),
        json!({"op":"fence_action","agent":"ipmi","target":"bmc","verb":"off","dry_run":false,"command":"id"}),
    ] {
        assert!(
            serde_json::from_value::<Op>(value.clone()).is_err(),
            "{value}"
        );
    }
    // the reboot op is refused while allow_reboot is off
    assert!(!lab.ctx.policy.allow_reboot);
    assert_eq!(
        lab.run(json!({"op":"host_power","action":"reboot"})),
        Code::Refused
    );
    assert_eq!(lab.log(), "");
}

#[test]
fn unsafe_credential_and_inventory_files_never_start_a_tool() {
    let lab = Lab::new();
    let root = lab.root();
    for m in [0o640, 0o604, 0o644, 0o660, 0o666, 0o602] {
        mode(&root.join("bmc/password"), m);
        assert_eq!(
            lab.fence("ipmi", "bmc", "status", false),
            Code::Refused,
            "{m:o}"
        );
        assert_eq!(
            lab.fence("ipmi", "bmc", "status", true),
            Code::Refused,
            "{m:o}"
        );
        mode(&root.join("bmc/password"), 0o600);
        mode(&root.join("pdu/snmp.conf"), m);
        assert_eq!(
            lab.fence("snmp", "pdu", "off", false),
            Code::Refused,
            "{m:o}"
        );
        mode(&root.join("pdu/snmp.conf"), 0o600);
        mode(&root.join("fence.toml"), m);
        assert_eq!(
            lab.fence("libvirt", "lab", "off", false),
            Code::Refused,
            "{m:o}"
        );
        mode(&root.join("fence.toml"), 0o600);
    }
    // a credential directory other users can write to
    mode(&root.join("bmc"), 0o777);
    assert_eq!(lab.fence("ipmi", "bmc", "off", false), Code::Refused);
    mode(&root.join("bmc"), 0o755);
    // a symlinked or hard-linked credential file, a missing one
    let real = root.join("bmc/real");
    std::fs::rename(root.join("bmc/password"), &real).unwrap();
    std::os::unix::fs::symlink(&real, root.join("bmc/password")).unwrap();
    assert_eq!(lab.fence("ipmi", "bmc", "off", false), Code::Refused);
    std::fs::remove_file(root.join("bmc/password")).unwrap();
    std::fs::hard_link(&real, root.join("bmc/password")).unwrap();
    assert_eq!(lab.fence("ipmi", "bmc", "off", false), Code::Refused);
    std::fs::remove_file(root.join("bmc/password")).unwrap();
    std::fs::remove_file(&real).unwrap();
    assert_eq!(lab.fence("ipmi", "bmc", "off", false), Code::Refused);
    // a missing inventory
    std::fs::remove_file(root.join("fence.toml")).unwrap();
    assert_eq!(lab.fence("libvirt", "lab", "off", false), Code::Refused);
    // an inventory with a field of its own that the helper does not know
    lab.inventory("[lab]\nagent='libvirt'\naddress='lab-vm'\nuri='qemu+ssh://evil/system'\n");
    assert_eq!(lab.fence("libvirt", "lab", "off", false), Code::Refused);
    assert_eq!(lab.log(), "");
}

#[test]
fn accepted_calls_use_fixed_layouts_and_no_secret_in_argv() {
    let lab = Lab::new();
    let root = lab.root();
    for dry in [true] {
        for (a, t) in [("libvirt", "lab"), ("ipmi", "bmc"), ("snmp", "pdu")] {
            assert_eq!(lab.fence(a, t, "off", dry), Code::Ok);
        }
    }
    assert_eq!(lab.log(), "", "a dry run starts nothing");
    assert_eq!(lab.fence("libvirt", "lab", "off", false), Code::Ok);
    assert_eq!(lab.fence("libvirt", "lab", "status", false), Code::Ok);
    assert_eq!(lab.fence("ipmi", "bmc", "reboot", false), Code::Ok);
    assert_eq!(lab.fence("ipmi", "bmc", "status", false), Code::Ok);
    assert_eq!(lab.fence("snmp", "pdu", "off", false), Code::Ok);
    assert_eq!(lab.fence("snmp", "pdu", "reboot", false), Code::Ok);
    assert_eq!(lab.fence("snmp", "pdu", "status", false), Code::Ok);
    let pass = root.join("bmc/password").display().to_string();
    let conf = root.join("pdu").display().to_string();
    let want = [
        "virsh -c qemu:///system destroy lab-vm conf=".to_string(),
        "virsh -c qemu:///system domstate lab-vm conf=".to_string(),
        format!("ipmitool -I lanplus -H 10.0.0.5 -U admin -f {pass} power reset conf="),
        format!("ipmitool -I lanplus -H 10.0.0.5 -U admin -f {pass} power status conf="),
        format!("snmpset -v2c 10.0.0.6 1.3.6.1.4.1.318.1.1.4.4.2.1.3.1 i 2 conf={conf}"),
        format!("snmpset -v2c 10.0.0.6 1.3.6.1.4.1.318.1.1.4.4.2.1.3.1 i 3 conf={conf}"),
        format!("snmpget -v2c 10.0.0.6 1.3.6.1.4.1.318.1.1.4.4.2.1.3.1 conf={conf}"),
    ];
    let log = lab.log();
    assert_eq!(
        log.lines().collect::<Vec<_>>(),
        want.iter().map(|s| s.as_str()).collect::<Vec<_>>()
    );
    assert!(!log.contains("hunter2") && !log.contains("s3cret"));
    // an SNMP reboot needs the inventory's own value
    lab.inventory("[pdu]\nagent='snmp'\naddress='10.0.0.6'\noid='1.3.6'\n");
    lab.clear();
    assert_eq!(lab.fence("snmp", "pdu", "reboot", false), Code::Refused);
    assert_eq!(lab.fence("snmp", "pdu", "off", false), Code::Ok);
    // an outlet OID that is not dotted digits
    lab.inventory("[pdu]\nagent='snmp'\naddress='10.0.0.6'\noid='1.3 -x'\n");
    lab.clear();
    assert_eq!(lab.fence("snmp", "pdu", "off", false), Code::Refused);
    assert_eq!(lab.log(), "");
}
