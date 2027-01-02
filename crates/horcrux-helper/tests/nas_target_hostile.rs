//! The NAS iSCSI target and file-system quota operations (`nas_target`, `nas_target_global`, `nas_fs_quota`). Every tool is a fake
//! that logs its call, so each test proves the refusal AND that the tool was not run (the log stays empty).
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

const T: &str = "iqn.2024-01.com.horcrux:disk1";
const OTHER: &str = "iqn.2024-01.org.example:other";

struct Lab {
    _d: tempfile::TempDir,
    _g: std::sync::MutexGuard<'static, ()>,
    root: PathBuf,
    sock: PathBuf,
}

fn me() -> u32 {
    nix::unistd::geteuid().as_raw()
}

fn script(p: &Path, body: &str) {
    std::fs::write(p, format!("#!/bin/sh\n{body}\n")).unwrap();
    std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o755)).unwrap();
}

fn lab_with(targets: &[&str]) -> Lab {
    let g = ENV.lock().unwrap_or_else(|e| e.into_inner());
    let d = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(d.path()).unwrap();
    for s in [
        "",
        "sidecars",
        "ctl",
        "bin",
        "dev",
        "srv/share",
        "var/lib/iscsi",
    ] {
        std::fs::create_dir_all(root.join(s)).unwrap();
        std::fs::set_permissions(root.join(s), std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    std::env::set_var("HORCRUX_VM_SIDECARS", root.join("sidecars"));
    let mut p = Policy::builtin();
    p.sidecar_dir = root.join("sidecars");
    p.socket = root.join("ctl/helper.sock");
    p.callers = vec![me()];
    p.untrusted = vec![4_242_424];
    p.zfs_roots = vec!["tank/horcrux".into()];
    p.iscsi_targets = targets.iter().map(|s| s.to_string()).collect();
    p.nas.roots = vec![root.join("srv")];
    let mut ctx = Ctx::new(p);
    let log = root.join("tool.log");
    let b = root.join("bin");
    let r = root.display();
    let l = log.display();
    // targetcli with no argument reads its commands from standard input: keep them in `stdin.txt`
    script(
        &b.join("targetcli"),
        &format!(
            "echo \"targetcli $*\" >> {l}\nif [ $# -eq 0 ]; then cat > {r}/stdin.txt; fi\nexit 0"
        ),
    );
    for t in ["setquota", "quota", "repquota", "quotaon", "quotacheck"] {
        script(&b.join(t), &format!("echo \"{t} $*\" >> {l}\nexit 0"));
    }
    script(
        &b.join("zfs"),
        &format!(
            "echo \"zfs $*\" >> {l}\ncase \"$1\" in\nget) for a; do n=$a; done; if grep -qx \"$n\" {r}/marked 2>/dev/null; then printf '%s\\t1\\tlocal\\n' \"$n\"; else printf '%s\\t-\\t-\\n' \"$n\"; fi;;\nesac\nexit 0"
        ),
    );
    ctx.store.zfs = vec![b.join("zfs").display().to_string()];
    ctx.store.san_tool_dir = Some(b);
    ctx.store.root = root.clone();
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

fn lab() -> Lab {
    lab_with(&["iqn.2024-01.com.horcrux:*"])
}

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
    fn ok(&self, op: serde_json::Value) -> Reply {
        let r = self.ask(op.clone());
        assert_eq!(r.code, Code::Ok, "{op}: {r:?}");
        r
    }
    fn p(&self, rel: &str) -> String {
        self.root.join(rel).display().to_string()
    }
    fn log(&self) -> String {
        std::fs::read_to_string(self.root.join("tool.log")).unwrap_or_default()
    }
    /// the tool was not run
    fn untouched(&self) {
        assert_eq!(self.log(), "", "a tool ran");
    }
    fn mark_lun(&self, lun: u16, body: &str) {
        std::fs::write(
            self.root
                .join(format!("var/lib/iscsi/.horcrux-lun-{T}-{lun}")),
            body,
        )
        .unwrap();
    }
}

fn target(iqn: &str, verb: serde_json::Value) -> serde_json::Value {
    json!({"op":"nas_target","iqn":iqn,"verb":verb})
}

#[test]
fn a_target_the_policy_does_not_manage_is_refused_for_every_verb() {
    let l = lab();
    for v in [
        json!({"do":"create"}),
        json!({"do":"delete"}),
        json!({"do":"enable","on":true}),
        json!({"do":"acl","initiator":"iqn.1993-08.org.debian:01:abc","add":true}),
        json!({"do":"acl_list"}),
        json!({"do":"chap","chap":{"user":"bob","secret":"hunter2hunter2"}}),
        json!({"do":"lun_remove","lun_id":0}),
        json!({"do":"backing_remove","lun_id":0}),
    ] {
        l.refused(target(OTHER, v));
    }
    l.untouched();
    drop(l);
    // and with an empty list nothing is managed at all
    let l = lab_with(&[]);
    l.refused(target(T, json!({"do":"create"})));
    l.refused(json!({"op":"nas_target_global","step":"list"}));
    l.untouched();
}

#[test]
fn a_managed_target_is_created_with_fixed_command_lines_and_saved() {
    let l = lab();
    l.ok(target(T, json!({"do":"create"})));
    let log = l.log();
    assert!(
        log.contains(&format!("targetcli /iscsi create {T}")),
        "{log}"
    );
    assert!(
        log.contains("authentication=0 generate_node_acls=1"),
        "{log}"
    );
    assert!(log.trim_end().ends_with("targetcli saveconfig"), "{log}");
}

#[test]
fn a_chap_secret_goes_to_targetcli_on_stdin_and_never_on_a_command_line() {
    let l = lab();
    l.ok(target(
        T,
        json!({"do":"chap","chap":{"user":"bob","secret":"s3cretpassw0rd"}}),
    ));
    let log = l.log();
    assert!(
        !log.contains("s3cretpassw0rd"),
        "the secret is on a command line: {log}"
    );
    assert!(!log.contains("bob"), "{log}");
    let sent = std::fs::read_to_string(l.root.join("stdin.txt")).unwrap();
    assert!(
        sent.contains("set auth userid=bob password=s3cretpassw0rd"),
        "{sent}"
    );
    assert!(sent.contains(&format!("cd /iscsi/{T}/tpg1")), "{sent}");
}

#[test]
fn a_chap_secret_that_could_carry_a_second_command_is_refused_before_targetcli_runs() {
    let l = lab();
    for s in [
        "a b",
        "a\tb",
        "x;saveconfig",
        "x\"y",
        "x'y",
        "x\\y",
        "x#y",
        "a\nb",
    ] {
        l.refused(target(
            T,
            json!({"do":"chap","chap":{"user":"bob","secret":s}}),
        ));
    }
    l.untouched();
}

#[test]
fn a_lun_the_helper_did_not_make_is_not_removed() {
    let l = lab();
    l.refused(target(T, json!({"do":"lun_remove","lun_id":3})));
    l.refused(target(T, json!({"do":"backing_remove","lun_id":3})));
    l.untouched();
    // with the mark the removal runs, in the order LUN then backstore
    l.mark_lun(3, "disk3");
    l.ok(target(T, json!({"do":"lun_remove","lun_id":3})));
    l.ok(target(T, json!({"do":"backing_remove","lun_id":3})));
    let log = l.log();
    assert!(
        log.contains(&format!("/iscsi/{T}/tpg1/luns/lun3 delete")),
        "{log}"
    );
    assert!(log.contains("/backstores/fileio delete disk3"), "{log}");
    assert!(!l
        .root
        .join(format!("var/lib/iscsi/.horcrux-lun-{T}-3"))
        .exists());
}

#[test]
fn a_mark_that_names_something_else_is_not_a_backstore_name() {
    let l = lab();
    l.mark_lun(4, "block:../../etc x");
    l.refused(target(T, json!({"do":"backing_remove","lun_id":4})));
    l.untouched();
}

#[test]
fn a_block_lun_needs_a_marked_zvol_below_a_policy_root() {
    let l = lab();
    // not below a root
    l.refused(target(
        T,
        json!({"do":"lun_block","lun_id":1,"zvol":"rpool/root"}),
    ));
    // below a root, but not the helper's
    l.refused(target(
        T,
        json!({"do":"lun_block","lun_id":1,"zvol":"tank/horcrux/vol1"}),
    ));
    assert!(!l.log().contains("targetcli"), "{}", l.log());
    // a name that is an option or a path
    l.refused(target(T, json!({"do":"lun_block","lun_id":1,"zvol":"-r"})));
    // marked: the backstore is on /dev/zvol/NAME and the LUN is made and saved
    std::fs::write(l.root.join("marked"), "tank/horcrux/vol1\n").unwrap();
    l.ok(target(
        T,
        json!({"do":"lun_block","lun_id":1,"zvol":"tank/horcrux/vol1"}),
    ));
    let log = l.log();
    assert!(
        log.contains("/backstores/block create blk-tank-horcrux-vol1 "),
        "{log}"
    );
    assert!(log.contains("dev/zvol/tank/horcrux/vol1"), "{log}");
    assert!(
        log.contains("luns create /backstores/block/blk-tank-horcrux-vol1 1"),
        "{log}"
    );
    // the same LUN number twice is refused
    let n = l
        .log()
        .lines()
        .filter(|x| x.starts_with("targetcli"))
        .count();
    l.refused(target(
        T,
        json!({"do":"lun_block","lun_id":1,"zvol":"tank/horcrux/vol1"}),
    ));
    assert_eq!(
        l.log()
            .lines()
            .filter(|x| x.starts_with("targetcli"))
            .count(),
        n,
        "a second backstore was made"
    );
}

#[test]
fn a_request_cannot_carry_a_tool_an_option_or_a_second_target_word() {
    let l = lab();
    for bad in [
        target("iqn.2024-01.com.horcrux:x y", json!({"do":"create"})),
        target("iqn.2024-01.com.horcrux:x;reboot", json!({"do":"create"})),
        target("/etc/passwd", json!({"do":"create"})),
        target(T, json!({"do":"acl","initiator":"-f x","add":true})),
        target(T, json!({"do":"shell","cmd":"id"})),
        json!({"op":"nas_target_global","step":"exec"}),
    ] {
        l.refused(bad);
    }
    l.untouched();
}

#[test]
fn the_acl_steps_are_single_fixed_commands() {
    let l = lab();
    l.ok(target(
        T,
        json!({"do":"acl","initiator":"iqn.1993-08.org.debian:01:abc","add":true}),
    ));
    l.ok(target(
        T,
        json!({"do":"acl","initiator":"iqn.1993-08.org.debian:01:abc","add":false}),
    ));
    let log = l.log();
    assert!(
        log.contains(&format!(
            "targetcli /iscsi/{T}/tpg1/acls create iqn.1993-08.org.debian:01:abc"
        )),
        "{log}"
    );
    assert!(
        log.contains(&format!(
            "targetcli /iscsi/{T}/tpg1/acls delete iqn.1993-08.org.debian:01:abc"
        )),
        "{log}"
    );
}

fn quota(path: &str, step: serde_json::Value) -> serde_json::Value {
    json!({"op":"nas_fs_quota","path":path,"step":step})
}

#[test]
fn a_quota_call_outside_the_nas_roots_is_refused_and_no_tool_runs() {
    let l = lab();
    for path in ["/etc", "/", "/var/lib/horcrux", "/tmp", "/srv/../etc"] {
        for step in [
            json!({"do":"set","kind":"user","name":"alice","soft_kb":0,"hard_kb":1024}),
            json!({"do":"get","kind":"group","name":"staff"}),
            json!({"do":"report","kind":"user"}),
            json!({"do":"on"}),
            json!({"do":"check"}),
        ] {
            l.refused(quota(path, step));
        }
    }
    // a path below the root of ANOTHER lab is not below this one
    l.refused(quota("/nonexistent/share", json!({"do":"on"})));
    l.untouched();
}

#[test]
fn a_quota_account_cannot_be_an_option_and_a_limit_has_a_ceiling() {
    let l = lab();
    let p = l.p("srv/share");
    for name in ["-a", "--help", "a b", "a;b", "$(id)", ""] {
        l.refused(quota(
            &p,
            json!({"do":"set","kind":"user","name":name,"soft_kb":0,"hard_kb":1}),
        ));
    }
    l.refused(quota(
        &p,
        json!({"do":"set","kind":"user","name":"alice","soft_kb":0,"hard_kb":u64::MAX}),
    ));
    l.refused(quota(
        &p,
        json!({"do":"set","kind":"all","name":"alice","soft_kb":0,"hard_kb":1}),
    ));
    l.untouched();
}

#[test]
fn a_quota_step_names_its_one_path_and_never_every_file_system() {
    let l = lab();
    let p = l.p("srv/share");
    l.ok(quota(
        &p,
        json!({"do":"set","kind":"user","name":"alice","soft_kb":0,"hard_kb":1048576}),
    ));
    l.ok(quota(&p, json!({"do":"get","kind":"group","name":"staff"})));
    l.ok(quota(&p, json!({"do":"report","kind":"user"})));
    l.ok(quota(&p, json!({"do":"on"})));
    l.ok(quota(&p, json!({"do":"check"})));
    let log = l.log();
    assert!(
        log.contains(&format!("setquota -u alice 0 1048576 0 0 {p}")),
        "{log}"
    );
    assert!(
        log.contains(&format!("quota -g staff -w -p -f {p}")),
        "{log}"
    );
    assert!(log.contains(&format!("repquota -u -n -p {p}")), "{log}");
    assert!(log.contains(&format!("quotaon -p {p}")), "{log}");
    assert!(log.contains(&format!("quotacheck -vugm {p}")), "{log}");
    for line in log.lines() {
        assert!(
            !line.contains(" -a") && !line.contains("avug"),
            "a host-wide call: {line}"
        );
    }
}
