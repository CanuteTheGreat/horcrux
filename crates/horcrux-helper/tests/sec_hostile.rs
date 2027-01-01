//! Hostile requests against the host security and system tool operations. Every refusal asserts that the fake tool's log is empty:
//! the policy and the types decide before any program starts.
use horcrux_helper::ops::{execute, Ctx};
use horcrux_helper::policy::Policy;
use horcrux_helper::proto::{Code, Op, Request, VERSION};
use serde_json::{json, Value};
#[path = "support/script.rs"]
mod script;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

struct Lab {
    dir: tempfile::TempDir,
    log: PathBuf,
    ctx: Ctx,
}

const TOOLS: &[&str] = &[
    "auditctl",
    "horcrux-be",
    "horcrux",
    "smartctl",
    "horcrux-update-policy",
    "sshd",
    "journalctl",
    "nft",
    "losetup",
    "lsblk",
    "mount",
    "umount",
    "qemu-nbd",
    "qemu-img",
    "modprobe",
    "aide",
    "ausearch",
];

impl Lab {
    fn new() -> Lab {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("log");
        for name in TOOLS {
            // every fake records its name, its arguments and what came on stdin; `$FAKE_EXIT_<NAME>` is not used: tests overwrite the file
            let body = format!(
                "#!/bin/sh\necho \"{name} $@\" >> '{log}'\n[ \"{name}\" = nft ] && cat >> '{log}'\n[ \"{name}\" = horcrux-update-policy ] && echo \"json=$HX_UP_POLICY_JSON\" >> '{log}'\nexit 0\n",
                log = log.display()
            );
            let f = dir.path().join(name);
            script::install(&f, body);
        }
        let mut ctx = Ctx::new(Policy::builtin());
        ctx.store.root = dir.path().to_owned();
        ctx.store.san_tool_dir = Some(dir.path().to_owned());
        ctx.store.dev_root = dir.path().join("dev");
        ctx.store.sys_block = dir.path().join("sys");
        ctx.store.allow_nonblock = true;
        ctx.store.qemu_img = vec![dir.path().join("qemu-img").display().to_string()];
        ctx.net.nft = vec![dir.path().join("nft").display().to_string()];
        std::fs::create_dir_all(&ctx.store.dev_root).unwrap();
        std::fs::create_dir_all(&ctx.store.sys_block).unwrap();
        Lab { dir, log, ctx }
    }
    fn run(&self, v: Value) -> horcrux_helper::proto::Reply {
        execute(
            &self.ctx,
            Request {
                v: VERSION,
                id: 1,
                call: serde_json::from_value(v).unwrap(),
            },
        )
    }
    fn code(&self, v: Value) -> Code {
        self.run(v).code
    }
    fn calls(&self) -> String {
        std::fs::read_to_string(&self.log).unwrap_or_default()
    }
    fn clear(&self) {
        let _ = std::fs::remove_file(&self.log);
    }
    fn fake(&self, name: &str, body: &str) {
        let f = self.dir.path().join(name);
        script::install(
            &f,
            format!(
                "#!/bin/sh\necho \"{name} $@\" >> '{}'\n{body}\n",
                self.log.display()
            ),
        );
    }
    fn path(&self, p: &str) -> PathBuf {
        self.dir.path().join(p)
    }
}

fn parse_fails(v: Value) -> bool {
    serde_json::from_value::<Op>(v).is_err()
}

fn wait_for(path: &Path, needle: &str) -> bool {
    for _ in 0..100 {
        if std::fs::read_to_string(path).is_ok_and(|t| t.contains(needle)) {
            return true;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    false
}

#[test]
fn sec_block_only_changes_a_policy_table_in_one_layout() {
    let lab = Lab::new();
    // what is not a table name, an address, a time or a field of the operation never parses
    for v in [
        json!({"op":"sec_block","table":"x; flush ruleset","change":{"change":"remove","addr":"203.0.113.9"}}),
        json!({"op":"sec_block","table":"1abc","change":{"change":"remove","addr":"203.0.113.9"}}),
        json!({"op":"sec_block","table":"horcrux_secblock","change":{"change":"remove","addr":"203.0.113.9; drop"}}),
        json!({"op":"sec_block","table":"horcrux_secblock","change":{"change":"add","adds":[{"addr":"203.0.113.9","secs":60,"rule":"accept"}]}}),
        json!({"op":"sec_block","table":"horcrux_secblock","change":{"change":"script","text":"flush ruleset"}}),
    ] {
        assert!(parse_fails(v));
    }
    // a table that is not on the policy list
    for table in ["filter", "inet", "ip", "hx_other"] {
        assert_eq!(
            lab.code(json!({"op":"sec_block","table":table,"change":{"change":"remove","addr":"203.0.113.9"}})),
            Code::Refused
        );
    }
    // time and count bounds
    for adds in [
        json!([]),
        json!([{"addr":"203.0.113.9","secs":0}]),
        json!([{"addr":"203.0.113.9","secs":604801}]),
    ] {
        assert_eq!(
            lab.code(json!({"op":"sec_block","table":"horcrux_secblock","change":{"change":"add","adds":adds}})),
            Code::Refused
        );
    }
    assert!(
        !lab.log.exists(),
        "a tool ran for a refused request: {}",
        lab.calls()
    );
    assert_eq!(
        lab.code(
            json!({"op":"sec_block","table":"horcrux_secblock","change":{"change":"add","adds":[
            {"addr":"203.0.113.9","secs":1800},{"addr":"2001:db8::7","secs":60}]}})
        ),
        Code::Ok
    );
    let c = lab.calls();
    assert!(c.contains("-f -"));
    assert!(c.contains("add table inet horcrux_secblock\n"));
    assert!(c.contains("add rule inet horcrux_secblock input ip saddr @blocked4 drop"));
    assert!(c.contains("add element inet horcrux_secblock blocked4 { 203.0.113.9 timeout 1800s }"));
    assert!(c.contains("add element inet horcrux_secblock blocked6 { 2001:db8::7 timeout 60s }"));
    lab.clear();
    assert_eq!(
        lab.code(json!({"op":"sec_block","table":"horcrux_secblock","change":{"change":"remove","addr":"2001:db8::7"}})),
        Code::Ok
    );
    assert!(lab
        .calls()
        .contains("delete element inet horcrux_secblock blocked6 { 2001:db8::7 }"));
}

fn good_rules() -> Value {
    json!({"backlog":8192,"immutable":false,"rules":[
        {"rule":"watch","path":"/etc/passwd","perms":"wa","kind":"identity"},
        {"rule":"watch","path":"/etc/horcrux/","perms":"wa","kind":"horcrux"},
        {"rule":"syscalls","arch":"b64","group":"modules"}]})
}

#[test]
fn audit_rules_have_a_fixed_layout_and_a_fixed_file() {
    let mut lab = Lab::new();
    let file = "/etc/audit/rules.d/50-horcrux.rules";
    let load = |rules: Value, file: &str| json!({"op":"audit_load","rules":rules,"file":file});
    // types: path, perms, kind, syscall group, file
    for path in [
        "etc/passwd",
        "/etc/pass wd",
        "/etc/x\"y",
        "/etc/../shadow",
        "/etc/x\ny",
        "/etc//x",
        "",
        "/etc/x -F uid=0",
    ] {
        let mut r = good_rules();
        r["rules"][0]["path"] = json!(path);
        assert!(parse_fails(load(r, file)), "{path:?}");
    }
    for (field, value) in [
        ("perms", "rwxa"),
        ("kind", "root"),
        ("kind", "hx-sshd -k x"),
    ] {
        let mut r = good_rules();
        r["rules"][0][field] = json!(value);
        assert!(parse_fails(load(r, file)), "{field} {value}");
    }
    let mut r = good_rules();
    r["rules"][2]["group"] = json!("execve");
    assert!(parse_fails(load(r, file)));
    let mut r = good_rules();
    r["rules"][2]["arch"] = json!("b64 -S all");
    assert!(parse_fails(load(r, file)));
    let mut r = good_rules();
    r["rules"][0]["extra"] = json!("-e 2");
    assert!(parse_fails(load(r, file)));
    for f in [
        "/etc/passwd",
        "/etc/audit/rules.d/../audit.rules",
        "/etc/audit/rules.d/sub/x.rules",
        "/etc/audit/rules.d/x.conf",
        "/etc/audit/rules.d/.rules",
        "/etc/audit/rules.d/.hidden.rules",
        "/etc/audit/rules.d/a b.rules",
        "/etc/audit/rules.d/x.rules/../../../../tmp/y.rules",
    ] {
        assert!(parse_fails(load(good_rules(), f)), "{f}");
        assert!(
            parse_fails(json!({"op":"audit_remove_file","file":f})),
            "{f}"
        );
    }
    assert!(parse_fails(json!({"op":"audit_delete","kind":"login -D"})));
    assert!(parse_fails(json!({"op":"audit_delete","kind":"../x"})));
    assert!(parse_fails(json!({"op":"audit_query","verb":"-e 0"})));
    assert!(parse_fails(json!({"op":"audit_query","verb":"delete_all"})));
    // bounds
    let mut r = good_rules();
    r["backlog"] = json!(63);
    assert_eq!(lab.code(load(r, file)), Code::Refused);
    let many: Vec<Value> = (0..257)
        .map(|_| json!({"rule":"watch","path":"/etc/passwd","perms":"wa","kind":"identity"}))
        .collect();
    let mut r = good_rules();
    r["rules"] = json!(many);
    assert_eq!(lab.code(load(r, file)), Code::Refused);
    // the policy switch
    lab.ctx.policy.audit = false;
    assert_eq!(lab.code(load(good_rules(), file)), Code::Refused);
    assert_eq!(
        lab.code(json!({"op":"audit_delete","kind":"identity"})),
        Code::Refused
    );
    assert_eq!(
        lab.code(json!({"op":"audit_remove_file","file":file})),
        Code::Refused
    );
    assert!(
        !lab.log.exists(),
        "a tool ran for a refused request: {}",
        lab.calls()
    );
    assert!(
        !lab.path("etc/audit").exists(),
        "a refused request wrote a file"
    );
    // queries stay open
    assert_eq!(
        lab.code(json!({"op":"audit_query","verb":"status"})),
        Code::Ok
    );
    assert_eq!(
        lab.code(json!({"op":"audit_query","verb":"list"})),
        Code::Ok
    );
    lab.ctx.policy.audit = true;
    lab.clear();
    assert_eq!(lab.code(load(good_rules(), file)), Code::Ok);
    let calls = lab.calls();
    assert!(calls.contains("auditctl -R "), "{calls}");
    let text = std::fs::read_to_string(lab.path("etc/audit/rules.d/50-horcrux.rules")).unwrap();
    assert!(text.contains(
        "-b 8192\n-w /etc/passwd -p wa -k hx-identity\n-w /etc/horcrux/ -p wa -k hx-horcrux\n"
    ));
    assert!(text.contains(
        "-a always,exit -F arch=b64 -S init_module,finit_module,delete_module -k hx-modules\n"
    ));
    assert!(!text.contains("-e 2"));
    // the file the helper loads from is gone again and was never readable by others
    assert!(!lab.path("run/horcrux-audit/horcrux.rules").exists());
    assert_eq!(
        lab.code(json!({"op":"audit_delete","kind":"identity"})),
        Code::Ok
    );
    assert!(lab.calls().contains("auditctl -D -k hx-identity"));
    assert_eq!(
        lab.code(json!({"op":"audit_remove_file","file":file})),
        Code::Ok
    );
    assert!(!lab.path("etc/audit/rules.d/50-horcrux.rules").exists());
    // a failed load leaves no drop-in behind
    lab.fake(
        "auditctl",
        "echo 'Error sending add rule data request' ; exit 1",
    );
    let r = lab.run(load(good_rules(), file));
    assert_eq!(r.code, Code::Failed);
    assert!(r.message.contains("Error sending"), "{}", r.message);
    assert!(!lab.path("etc/audit/rules.d/50-horcrux.rules").exists());
}

#[test]
fn boot_environment_verbs_take_names_not_options() {
    let mut lab = Lab::new();
    let long = "x".repeat(42);
    for name in [
        "-x",
        "--force",
        ".x",
        "a b",
        "a/b",
        "a@b",
        "a;rm",
        "",
        long.as_str(),
    ] {
        for v in [
            json!({"op":"boot_env","verb":{"verb":"snapshot","name":name}}),
            json!({"op":"boot_env","verb":{"verb":"activate","name":name}}),
            json!({"op":"boot_env","verb":{"verb":"destroy","name":name}}),
            json!({"op":"boot_env","verb":{"verb":"rollback","snapshot":null,"name":name}}),
        ] {
            assert!(parse_fails(v), "{name:?}");
        }
    }
    for target in ["a@", "@a", "a@b@c", "a/b@c", "--all", "a@-b"] {
        assert!(
            parse_fails(
                json!({"op":"boot_env","verb":{"verb":"pin","target":target,"pinned":true}})
            ),
            "{target}"
        );
        assert!(
            parse_fails(
                json!({"op":"boot_env","verb":{"verb":"destroy_snapshot","snapshot":target}})
            ),
            "{target}"
        );
    }
    assert!(parse_fails(
        json!({"op":"boot_env","verb":{"verb":"list","extra":"--json"}})
    ));
    assert!(parse_fails(
        json!({"op":"boot_env","verb":{"verb":"exec","cmd":"sh"}})
    ));
    // the policy switch refuses every write, never the list
    lab.ctx.policy.boot_environments = false;
    for v in [
        json!({"verb":"snapshot","name":null}),
        json!({"verb":"rollback","snapshot":null,"name":null}),
        json!({"verb":"activate","name":"horcrux"}),
        json!({"verb":"pin","target":"horcrux","pinned":false}),
        json!({"verb":"destroy","name":"old"}),
        json!({"verb":"destroy_snapshot","snapshot":"old@s"}),
    ] {
        assert_eq!(lab.code(json!({"op":"boot_env","verb":v})), Code::Refused);
    }
    assert!(
        !lab.log.exists(),
        "a tool ran for a refused request: {}",
        lab.calls()
    );
    assert_eq!(
        lab.code(json!({"op":"boot_env","verb":{"verb":"list"}})),
        Code::Ok
    );
    assert_eq!(lab.calls().trim(), "horcrux-be list --json");
    lab.ctx.policy.boot_environments = true;
    lab.clear();
    for (v, argv) in [
        (json!({"verb":"snapshot","name":"s1"}), "snapshot s1"),
        (json!({"verb":"snapshot","name":null}), "snapshot"),
        (
            json!({"verb":"rollback","snapshot":"horcrux@pre","name":"back"}),
            "rollback horcrux@pre --name back",
        ),
        (
            json!({"verb":"activate","name":"horcrux"}),
            "activate horcrux",
        ),
        (
            json!({"verb":"pin","target":"horcrux@pre","pinned":true}),
            "pin horcrux@pre",
        ),
        (
            json!({"verb":"pin","target":"horcrux","pinned":false}),
            "unpin horcrux",
        ),
        (json!({"verb":"destroy","name":"old"}), "destroy old"),
        (
            json!({"verb":"destroy_snapshot","snapshot":"old@s"}),
            "destroy-snapshot old@s",
        ),
    ] {
        lab.clear();
        assert_eq!(lab.code(json!({"op":"boot_env","verb":v})), Code::Ok);
        assert_eq!(lab.calls().trim(), format!("horcrux-be {argv}"));
    }
    // the tool's own words come back
    lab.fake(
        "horcrux-be",
        "echo 'cannot destroy the running boot environment' >&2; exit 1",
    );
    let r = lab.run(json!({"op":"boot_env","verb":{"verb":"destroy","name":"horcrux"}}));
    assert_eq!(r.code, Code::Failed);
    assert!(
        r.message
            .contains("horcrux-be destroy horcrux: cannot destroy the running"),
        "{}",
        r.message
    );
}

#[test]
fn role_migration_needs_the_policy_and_known_pieces() {
    let mut lab = Lab::new();
    let start = |labels: Value, keep: Value| json!({"op":"role_migrate","verb":{"verb":"start","labels":labels,"keep_server":keep}});
    let long = "g".repeat(65);
    for guest in ["-rf", "a=b", "x\ny", "", long.as_str()] {
        assert!(
            parse_fails(start(json!([{"guest":guest,"class":"work"}]), json!([]))),
            "{guest:?}"
        );
        assert!(parse_fails(start(json!([]), json!([guest]))), "{guest:?}");
    }
    for class in ["root", "server", "work --force", ""] {
        assert!(
            parse_fails(start(json!([{"guest":"100","class":class}]), json!([]))),
            "{class:?}"
        );
    }
    assert!(parse_fails(
        json!({"op":"role_migrate","verb":{"verb":"exec","argv":["sh"]}})
    ));
    assert!(parse_fails(
        json!({"op":"role_migrate","verb":{"verb":"back","extra":1}})
    ));
    let many: Vec<Value> = (0..257)
        .map(|i| json!({"guest":format!("{i}"),"class":"work"}))
        .collect();
    assert_eq!(lab.code(start(json!(many), json!([]))), Code::Refused);
    // off by default
    assert!(!lab.ctx.policy.allow_role_migrate);
    assert_eq!(lab.code(start(json!([]), json!([]))), Code::Refused);
    assert_eq!(
        lab.code(json!({"op":"role_migrate","verb":{"verb":"back"}})),
        Code::Refused
    );
    assert!(
        !lab.log.exists(),
        "a tool ran for a refused request: {}",
        lab.calls()
    );
    assert!(!lab.path("var/log/horcrux/migrate.log").exists());
    lab.ctx.policy.allow_role_migrate = true;
    assert_eq!(
        lab.code(start(
            json!([{"guest":"web 1","class":"vault"}]),
            json!(["db"])
        )),
        Code::Ok
    );
    assert!(
        wait_for(
            &lab.log,
            "horcrux role migrate start --label web 1=vault --keep-server db"
        ),
        "{}",
        lab.calls()
    );
    assert_eq!(
        lab.code(json!({"op":"role_migrate","verb":{"verb":"back"}})),
        Code::Ok
    );
    assert!(wait_for(&lab.log, "horcrux role migrate back"));
}

#[test]
fn smart_works_on_whole_disks_only() {
    let mut lab = Lab::new();
    let info = |dev: &str| json!({"op":"disk_smart","device":dev,"verb":{"verb":"info"}});
    for dev in [
        "sda",
        "/dev/../etc/shadow",
        "/etc/shadow",
        "/dev/sda/../sdb",
        "/dev/disk/by-id/x",
        "/dev/sda -x",
    ] {
        let bad = serde_json::from_value::<Op>(info(dev));
        if let Ok(op) = bad {
            let r = execute(
                &lab.ctx,
                Request {
                    v: VERSION,
                    id: 1,
                    call: op,
                },
            );
            assert_eq!(r.code, Code::Refused, "{dev}");
        }
    }
    // sysfs knows sda (a disk), sda1 (a partition), loop0, dm-0, zram0; /dev has a node for each
    for (name, partition) in [
        ("sda", false),
        ("sda1", true),
        ("loop0", false),
        ("dm-0", false),
        ("zram0", false),
        ("nvme0n1", false),
    ] {
        std::fs::create_dir_all(lab.path(&format!("sys/{name}"))).unwrap();
        if partition {
            std::fs::write(lab.path(&format!("sys/{name}/partition")), "1").unwrap();
        }
        std::fs::write(lab.path(&format!("dev/{name}")), "").unwrap();
    }
    lab.ctx.store.allow_nonblock = false; // a plain file is not a block device
    for dev in ["/dev/sda", "/dev/nvme0n1"] {
        assert_eq!(
            lab.code(info(dev)),
            Code::Refused,
            "{dev} is not a block device here"
        );
    }
    lab.ctx.store.allow_nonblock = true;
    for dev in [
        "/dev/sda1",
        "/dev/loop0",
        "/dev/dm-0",
        "/dev/zram0",
        "/dev/missing",
    ] {
        assert_eq!(lab.code(info(dev)), Code::Refused, "{dev}");
    }
    assert!(parse_fails(
        json!({"op":"disk_smart","device":"/dev/sda","verb":{"verb":"start_test","test":"format"}})
    ));
    assert!(parse_fails(
        json!({"op":"disk_smart","device":"/dev/sda","verb":{"verb":"start_test","test":"short -C"}})
    ));
    assert!(parse_fails(
        json!({"op":"disk_smart","device":"/dev/sda","verb":{"verb":"enable","on":"yes"}})
    ));
    assert!(parse_fails(
        json!({"op":"disk_smart","device":"/dev/sda","verb":{"verb":"set","attr":"0"}})
    ));
    // writes need the switch; reads do not
    lab.ctx.policy.smart_control = false;
    assert_eq!(lab.code(json!({"op":"disk_smart","device":"/dev/sda","verb":{"verb":"start_test","test":"short"}})), Code::Refused);
    assert_eq!(
        lab.code(
            json!({"op":"disk_smart","device":"/dev/sda","verb":{"verb":"enable","on":false}})
        ),
        Code::Refused
    );
    assert!(
        !lab.log.exists(),
        "a tool ran for a refused request: {}",
        lab.calls()
    );
    assert_eq!(lab.code(info("/dev/sda")), Code::Ok);
    lab.ctx.policy.smart_control = true;
    // the exit code is a bit mask and comes back with the text
    lab.fake("smartctl", "echo '{\"x\":1}'; exit 4");
    let r = lab.run(info("/dev/nvme0n1"));
    assert_eq!(r.code, Code::Ok);
    assert_eq!(r.data["code"], 4);
    assert!(r.data["stdout"].as_str().unwrap().contains("\"x\""));
    lab.clear();
    for (v, argv) in [
        (json!({"verb":"info"}), "smartctl -j -a /dev/sda"),
        (
            json!({"verb":"test_status"}),
            "smartctl -j -c -l selftest /dev/sda",
        ),
        (
            json!({"verb":"start_test","test":"long"}),
            "smartctl -t long /dev/sda",
        ),
        (
            json!({"verb":"enable","on":true}),
            "smartctl -s on /dev/sda",
        ),
    ] {
        lab.clear();
        lab.fake("smartctl", "exit 0");
        assert_eq!(
            lab.code(json!({"op":"disk_smart","device":"/dev/sda","verb":v})),
            Code::Ok
        );
        assert_eq!(lab.calls().trim(), argv);
    }
}

#[test]
fn update_engine_runs_one_fixed_tool_with_a_typed_setting() {
    let lab = Lab::new();
    let setting = json!({"track":"stable","updates":"in-series","source":"user","updated_at":5,"updated_by":"admin"});
    for v in [
        json!({"op":"update_engine","verb":"shell","setting":null}),
        json!({"op":"update_engine","verb":"status","setting":{"track":"../x","updates":"all","source":"u","updated_at":1,"updated_by":"a"}}),
        json!({"op":"update_engine","verb":"status","setting":{"track":"stable","updates":"all; rm","source":"u","updated_at":1,"updated_by":"a"}}),
        json!({"op":"update_engine","verb":"status","setting":{"track":"stable","updates":"all","source":"u","updated_at":1,"updated_by":"a","env":"X=1"}}),
    ] {
        assert!(parse_fails(v));
    }
    let mut s = setting.clone();
    s["updated_by"] = json!("a\nb");
    assert_eq!(
        lab.code(json!({"op":"update_engine","verb":"apply","setting":s})),
        Code::Refused
    );
    let mut s = setting.clone();
    s["source"] = json!("x".repeat(200));
    assert_eq!(
        lab.code(json!({"op":"update_engine","verb":"apply","setting":s})),
        Code::Refused
    );
    assert!(
        !lab.log.exists(),
        "a tool ran for a refused request: {}",
        lab.calls()
    );
    // the daemon never takes a tool name from its environment
    let other = lab.path("other-tool");
    script::install(
        &other,
        format!("#!/bin/sh\necho other >> '{}'\n", lab.log.display()),
    );
    std::env::set_var("HX_UP_TOOL", &other);
    std::env::set_var("HX_UP_ROOT", "/nonexistent");
    let r = lab.run(json!({"op":"update_engine","verb":"apply","setting":setting}));
    std::env::remove_var("HX_UP_TOOL");
    std::env::remove_var("HX_UP_ROOT");
    assert_eq!(r.code, Code::Ok);
    let calls = lab.calls();
    assert!(calls.contains("horcrux-update-policy apply"), "{calls}");
    assert!(!calls.contains("other"), "{calls}");
    let json_line = calls.lines().find(|l| l.starts_with("json=")).unwrap();
    let j: Value = serde_json::from_str(&json_line[5..]).unwrap();
    assert_eq!(j["track"], "stable");
    assert_eq!(j["updates"], "in-series");
    assert_eq!(j["updated_by"], "admin");
    lab.clear();
    assert_eq!(
        lab.code(json!({"op":"update_engine","verb":"tracks","setting":null})),
        Code::Ok
    );
    assert_eq!(
        lab.calls().lines().next().unwrap(),
        "horcrux-update-policy tracks --json"
    );
    assert!(lab.calls().contains("json=\n") || lab.calls().trim_end().ends_with("json="));
}

#[test]
fn host_reads_and_the_journal() {
    let mut lab = Lab::new();
    for verb in [
        "sshd -T",
        "journal_vacuum",
        "--rotate",
        "nft_flush",
        "sshd_config -f /dev/null",
    ] {
        assert!(
            parse_fails(json!({"op":"host_admin","verb":verb})),
            "{verb}"
        );
    }
    assert!(parse_fails(
        json!({"op":"host_admin","verb":"sshd_config","args":["-f","x"]})
    ));
    lab.ctx.policy.log_maintenance = false;
    for verb in ["journal_rotate", "journal_vacuum_all"] {
        assert_eq!(
            lab.code(json!({"op":"host_admin","verb":verb})),
            Code::Refused
        );
    }
    assert!(
        !lab.log.exists(),
        "a tool ran for a refused request: {}",
        lab.calls()
    );
    for (verb, argv) in [
        ("sshd_config", "sshd -T"),
        ("nft_tables", "list tables"),
        ("nft_ruleset", "list ruleset"),
    ] {
        lab.clear();
        assert_eq!(lab.code(json!({"op":"host_admin","verb":verb})), Code::Ok);
        assert!(lab.calls().contains(argv), "{verb}: {}", lab.calls());
    }
    lab.ctx.policy.log_maintenance = true;
    lab.clear();
    assert_eq!(
        lab.code(json!({"op":"host_admin","verb":"journal_rotate"})),
        Code::Ok
    );
    assert_eq!(
        lab.code(json!({"op":"host_admin","verb":"journal_vacuum_all"})),
        Code::Ok
    );
    assert_eq!(
        lab.calls().trim(),
        "journalctl --rotate\njournalctl --vacuum-time=1s"
    );
}

#[test]
fn scan_mount_attaches_virtual_disks_read_only_and_gives_them_back() {
    let mut lab = Lab::new();
    let images = lab.path("images");
    std::fs::create_dir_all(&images).unwrap();
    std::fs::create_dir_all(lab.path("run")).unwrap();
    lab.ctx.policy.scan_roots = vec![images.clone()];
    std::fs::create_dir_all(lab.path("sys/nbd0")).unwrap();
    std::fs::write(lab.path("sys/nbd0/size"), "0\n").unwrap();
    let disk = images.join("vm.qcow2");
    std::fs::write(&disk, [0u8; 4096]).unwrap();
    let req = |p: &Path| json!({"op":"scan_mount","image":p,"ro":true});
    // a disk of another name or kind, a device, a writable request: refused before any tool
    let plain = images.join("vm.vmdk");
    std::fs::write(&plain, [0u8; 4096]).unwrap();
    assert_eq!(lab.code(req(&plain)), Code::Refused);
    assert_eq!(lab.code(req(Path::new("/dev/nbd0"))), Code::Refused);
    assert_eq!(lab.code(req(Path::new("/dev/sda"))), Code::Refused);
    assert_eq!(
        lab.code(json!({"op":"scan_mount","image":disk,"ro":false})),
        Code::Refused
    );
    assert!(
        !lab.log.exists(),
        "a tool ran for a refused request: {}",
        lab.calls()
    );
    // an encrypted guest volume is skipped with its reason, and the export is disconnected again
    lab.fake("lsblk", "printf '/dev/nbd0 \\n/dev/nbd0p1 crypto_LUKS\\n'");
    let r = lab.run(req(&disk));
    assert_eq!(r.code, Code::Failed);
    assert!(r.message.contains("encrypted (LUKS)"), "{}", r.message);
    let c = lab.calls();
    assert!(
        c.contains("qemu-nbd --read-only --format qcow2 --connect /dev/nbd0 "),
        "{c}"
    );
    assert!(c.contains("qemu-nbd --disconnect /dev/nbd0"), "{c}");
    assert!(!c.contains("mount "), "{c}");
    assert!(!lab.path("run/horcrux-scan").exists());
    // two volumes: the boot partition is not the guest root; the one with /etc/os-release stays mounted
    lab.clear();
    lab.fake(
        "lsblk",
        "printf '/dev/nbd0 \\n/dev/nbd0p1 vfat\\n/dev/nbd0p2 ext4\\n'",
    );
    lab.fake(
        "mount",
        "mp=$(eval echo \\${$#}); case \"$*\" in */dev/nbd0p2\\ *) mkdir -p \"$mp/etc\"; : > \"$mp/etc/os-release\";; esac",
    );
    // (the stand-in unmount removes what the stand-in mount made; the case names the device, not 'p2': the random temp dir name can contain it and then the boot partition looks like the root)
    lab.fake("umount", "rm -rf \"$(eval echo \\${$#})/etc\"");
    let r = lab.run(req(&disk));
    assert_eq!(r.code, Code::Ok, "{} {}", r.message, lab.calls());
    assert_eq!(
        r.data["mountpoint"],
        lab.path("run/horcrux-scan").to_str().unwrap()
    );
    let c = lab.calls();
    assert!(
        c.contains("-i -t vfat -o ro,nosuid,nodev,noexec /dev/nbd0p1 "),
        "{c}"
    );
    assert!(c.contains("umount "), "{c}");
    assert!(
        c.contains("-i -t ext4 -o ro,nosuid,nodev,noexec,noload /dev/nbd0p2 "),
        "{c}"
    );
    // a second scan gets a mount directory of its own; with two held, an unmount has to name one
    let r2 = lab.run(req(&disk));
    assert_eq!(r2.code, Code::Ok, "{}", r2.message);
    let second = lab.path("run/horcrux-scan-1");
    assert_eq!(r2.data["mountpoint"], second.to_str().unwrap());
    assert_eq!(lab.code(json!({"op":"scan_unmount"})), Code::Refused);
    // a mount point that is not one the helper holds is refused
    assert_eq!(
        lab.code(json!({"op":"scan_unmount","mountpoint":lab.path("run/horcrux-scan-3")})),
        Code::Refused
    );
    // all slots taken: the answer is immediate and says why
    for i in 2..4 {
        let r = lab.run(req(&disk));
        assert_eq!(r.code, Code::Ok, "{}", r.message);
        assert_eq!(
            r.data["mountpoint"],
            lab.path(&format!("run/horcrux-scan-{i}")).to_str().unwrap()
        );
    }
    let full = lab.run(req(&disk));
    assert_eq!(full.code, Code::Refused);
    assert!(
        full.message.starts_with("waiting for another scan"),
        "{}",
        full.message
    );
    for i in 1..4 {
        assert_eq!(
            lab.code(
                json!({"op":"scan_unmount","mountpoint":lab.path(&format!("run/horcrux-scan-{i}"))})
            ),
            Code::Ok
        );
    }
    // the unmount gives the export back
    lab.clear();
    assert_eq!(lab.code(json!({"op":"scan_unmount"})), Code::Ok);
    let c = lab.calls();
    assert!(
        c.contains("umount ") && c.contains("qemu-nbd --disconnect /dev/nbd0"),
        "{c}"
    );
    assert_eq!(lab.code(json!({"op":"scan_unmount"})), Code::Refused);
}

#[test]
fn a_root_api_may_scan_an_image_it_names_but_the_daemon_may_not() {
    let mut lab = Lab::new();
    let images = lab.path("elsewhere");
    std::fs::create_dir_all(&images).unwrap();
    std::fs::create_dir_all(lab.path("run")).unwrap();
    let disk = images.join("rootfs-100");
    std::fs::write(&disk, [0u8; 4096]).unwrap();
    lab.fake("qemu-img", "echo '{\"format\":\"raw\"}'");
    lab.fake("losetup", "echo /dev/loop7");
    lab.fake("lsblk", "echo '/dev/loop7 ext4'");
    let req = json!({"op":"scan_mount","image":disk,"ro":true});
    // daemon: outside every scan root, and a name that tells no format
    assert_eq!(lab.code(req.clone()), Code::Refused);
    assert!(
        !lab.log.exists(),
        "a tool ran for a refused request: {}",
        lab.calls()
    );
    // in-process in a root API: today's behaviour, the format is asked from qemu-img
    lab.ctx.enforce = false;
    let r = lab.run(req);
    assert_eq!(r.code, Code::Ok, "{}", r.message);
    let c = lab.calls();
    assert!(c.contains("qemu-img info --output=json -U "), "{c}");
    assert!(
        c.contains("losetup --find --show --read-only --partscan -- "),
        "{c}"
    );
    assert_eq!(lab.code(json!({"op":"scan_unmount"})), Code::Ok);
    assert!(lab.calls().contains("losetup --detach /dev/loop7"));
}

fn params(db: &Path) -> Value {
    json!({"paths":["/usr","/etc"],"exclude":["/usr/src"],"db_dir":db,"nice":10,"timeout_secs":60})
}

#[test]
fn integrity_runs_one_tool_with_a_configuration_the_helper_writes() {
    let mut lab = Lab::new();
    let db = lab.path("aide-db");
    let run =
        |verb: &str, p: Value| json!({"op":"integrity_run","verb":verb,"params":p,"program":null});
    // types and bounds
    for (field, value) in [
        ("paths", json!(["/usr /etc"])),
        ("paths", json!(["/usr\n!/"])),
        ("paths", json!(["usr"])),
        ("exclude", json!(["/a\tb"])),
        ("nice", json!(-1)),
        ("timeout_secs", json!(-5)),
        ("extra", json!("database_out=file:/etc/shadow")),
    ] {
        let mut p = params(&db);
        p[field] = value;
        assert!(parse_fails(run("check", p)), "{field}");
    }
    assert!(parse_fails(run("shell", params(&db))));
    for (field, value) in [
        ("paths", json!([])),
        ("nice", json!(20)),
        ("timeout_secs", json!(9)),
        ("timeout_secs", json!(86401)),
    ] {
        let mut p = params(&db);
        p[field] = value;
        assert_eq!(lab.code(run("check", p)), Code::Refused, "{field}");
    }
    // the daemon keeps the baseline in the policy's directory, closed to others
    lab.ctx.policy.integrity_dir = db.clone();
    assert_eq!(
        lab.code(run("check", params(&lab.path("elsewhere")))),
        Code::Refused
    );
    std::fs::create_dir_all(&db).unwrap();
    std::fs::set_permissions(&db, std::fs::Permissions::from_mode(0o777)).unwrap();
    assert_eq!(lab.code(run("init", params(&db))), Code::Refused);
    assert!(
        !lab.log.exists(),
        "a tool ran for a refused request: {}",
        lab.calls()
    );
    assert!(
        !db.join("aide.conf").exists(),
        "a refused request wrote a configuration"
    );
    // a root API that calls the operation itself: the same code, its own directory
    lab.ctx.enforce = false;
    std::fs::set_permissions(&db, std::fs::Permissions::from_mode(0o755)).unwrap();
    lab.fake("aide", "case \"$*\" in *--init*|*--update*) f=\"${1#--config=}\"; : > \"${f%/*}/aide.db.new\";; *--check*) echo '{\"number_of_entries\":{\"total\":1}}';; esac; exit 0");
    let r = lab.run(run("init", params(&db)));
    assert_eq!(r.code, Code::Ok, "{}", r.message);
    let conf = std::fs::read_to_string(db.join("aide.conf")).unwrap();
    assert!(conf.contains(&format!("database_in=file:{}/aide.db\n", db.display())));
    assert!(conf.contains("\n/usr(/|$) HXRULE\n") && conf.contains("\n!/usr/src(/|$)\n"));
    assert!(
        db.join("aide.db").exists() && !db.join("aide.db.new").exists(),
        "the baseline did not move into place"
    );
    assert!(lab.calls().contains("aide --config="));
    assert!(lab.calls().contains("--init"));
    let r = lab.run(run("check", params(&db)));
    assert_eq!(r.code, Code::Ok, "{}", r.message);
    let report = std::fs::read_to_string(r.data["file"].as_str().unwrap()).unwrap();
    assert!(report.contains("number_of_entries"));
    assert_eq!(r.data["code"], 0);
    // a failed init leaves the old baseline alone
    std::fs::write(db.join("aide.db"), "old").unwrap();
    lab.fake("aide", "exit 17");
    let r = lab.run(run("init", params(&db)));
    assert_eq!(r.data["code"], 17);
    assert_eq!(std::fs::read_to_string(db.join("aide.db")).unwrap(), "old");
    lab.clear();
    lab.fake("aide", "echo 'AIDE 0.18'");
    let r = lab.run(run("version", params(&db)));
    assert!(r.data["stdout"].as_str().unwrap().contains("AIDE 0.18"));
    assert_eq!(lab.calls().trim(), "aide --version");
}

#[test]
fn audit_search_uses_its_own_checkpoint_and_starts_over_when_it_is_stale() {
    let lab = Lab::new();
    assert!(parse_fails(
        json!({"op":"audit_search","reset":true,"args":["-i"]})
    ));
    assert!(parse_fails(json!({"op":"audit_search"})));
    lab.fake(
        "ausearch",
        "c=0; read -r c < \"$0.count\" 2>/dev/null; echo $((c+1)) > \"$0.count\"; if [ \"$c\" = 0 ]; then echo stale >&2; exit 10; fi; echo 'type=SYSCALL msg=audit(1.0:1): x=y'",
    );
    let r = lab.run(json!({"op":"audit_search","reset":false}));
    assert_eq!(r.code, Code::Ok, "{}", r.message);
    assert_eq!(r.data["code"], 0);
    let calls = lab.calls();
    assert_eq!(
        calls.matches("ausearch --checkpoint ").count(),
        2,
        "{calls}"
    );
    assert!(
        calls.contains(
            "var/lib/horcrux-helper/audit/ausearch.checkpoint --start checkpoint --format raw"
        ),
        "{calls}"
    );
    let raw = std::fs::read_to_string(r.data["file"].as_str().unwrap()).unwrap();
    assert!(raw.starts_with("type=SYSCALL"));
    let mode = std::fs::metadata(lab.path("var/lib/horcrux-helper/audit"))
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o700);
}
