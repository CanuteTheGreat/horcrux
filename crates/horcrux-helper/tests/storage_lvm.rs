//! A taken-over horcrux-api asks the helper's mount operations for what it must refuse (fake mount/umount that log every call).
use horcrux_helper::ops::Ctx;
use horcrux_helper::policy::Policy;
use horcrux_helper::proto::{Code, Reply};
use horcrux_helper::server;
use serde_json::json;
use std::io::{Read, Write};
use std::os::unix::fs::{symlink, PermissionsExt};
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
    p.lvm_vgs = vec!["hxvg".into()];
    p.ro_roots = vec![root.join("iso")];
    p.sidecar_dir = root.join("sidecars");
    p.socket = root.join("ctl/helper.sock");
    p.callers = vec![me()];
    p.untrusted = vec![4_242_424];
    let mut ctx = Ctx::new(p);
    let log = root.join("tool.log");
    let state = root.join("lvm.json");
    std::fs::write(&log, "").unwrap();
    std::fs::write(
        &state,
        json!({"vgs": {
            "hxvg": {"lvs": {
                "mine": {"tags": ["horcrux"], "size": 8388608},
                "theirs": {"tags": [], "size": 8388608},
                "busy": {"tags": ["horcrux"], "attr": "-wi-ao----", "size": 8388608},
                "ran": {"tags": ["horcrux"], "size": 8388608},
                "origin": {"tags": ["horcrux"], "size": 8388608},
                "osnap": {"tags": ["horcrux"], "attr": "swi-a-s---", "origin": "origin", "size": 8388608},
                "foreign-snap": {"tags": [], "attr": "swi-a-s---", "origin": "theirs", "size": 8388608}
            }},
            "othervg": {"lvs": {"x": {"tags": ["horcrux"], "size": 1048576}}}
        }})
        .to_string(),
    )
    .unwrap();
    let fake = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/support/fake_lvm.py");
    ctx.store.lvm_prefix = vec![
        fake.display().to_string(),
        state.display().to_string(),
        log.display().to_string(),
    ];
    ctx.store.dev_root = root.join("dev");
    std::fs::create_dir_all(root.join("dev/hxvg")).unwrap();
    for n in [
        "mine",
        "theirs",
        "busy",
        "ran",
        "origin",
        "osnap",
        "foreign-snap",
    ] {
        std::fs::write(root.join("dev/hxvg").join(n), vec![7u8; 1 << 20]).unwrap();
    }
    std::fs::write(root.join("dev/hxvg/dst"), vec![0u8; 2 << 20]).unwrap();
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
    fn lvs(&self) -> serde_json::Value {
        serde_json::from_str(&std::fs::read_to_string(self.root.join("lvm.json")).unwrap()).unwrap()
    }
    fn has(&self, vg: &str, lv: &str) -> bool {
        self.lvs()["vgs"][vg]["lvs"].get(lv).is_some()
    }
}

fn ok(l: &Lab, op: serde_json::Value) {
    let r = l.ask(op.clone());
    assert_eq!(r.code, Code::Ok, "{op}: {r:?}");
}

#[test]
fn a_volume_the_helper_made_is_created_snapshotted_merged_grown_and_removed() {
    let l = lab();
    ok(
        &l,
        json!({"op":"lv_create","vg":"hxvg","lv":"new","size_bytes":4194304,"vm_id":"vm-3"}),
    );
    assert_eq!(
        l.lvs()["vgs"]["hxvg"]["lvs"]["new"]["tags"],
        json!(["horcrux"])
    );
    assert!(
        l.log()
            .contains("lvcreate -y -W y --addtag horcrux -L 4194304b -n new hxvg"),
        "{}",
        l.log()
    );
    ok(
        &l,
        json!({"op":"lv_extend","vg":"hxvg","lv":"new","size_bytes":8388608}),
    );
    ok(
        &l,
        json!({"op":"lv_snapshot","vg":"hxvg","origin":"new","name":"new-s1","size_bytes":4194304}),
    );
    assert!(l.has("hxvg", "new-s1"));
    // the origin has a snapshot now: it stays until the snapshot is gone
    l.refused(json!({"op":"lv_remove","vg":"hxvg","lv":"new"}));
    ok(&l, json!({"op":"lv_merge","vg":"hxvg","snap":"new-s1"}));
    assert!(!l.has("hxvg", "new-s1"));
    ok(
        &l,
        json!({"op":"lv_rename","vg":"hxvg","from":"new","to":"newer"}),
    );
    ok(
        &l,
        json!({"op":"lv_activate","vg":"hxvg","lv":"newer","mode":"exclusive"}),
    );
    ok(&l, json!({"op":"lv_remove","vg":"hxvg","lv":"newer"}));
    assert!(!l.has("hxvg", "newer"));
    // a copy onto a volume of the helper's
    ok(
        &l,
        json!({"op":"lv_create","vg":"hxvg","lv":"dst","size_bytes":4194304,"vm_id":null}),
    );
    ok(
        &l,
        json!({"op":"lv_copy","vg":"hxvg","src":"mine","dst":"dst"}),
    );
    assert_eq!(
        &std::fs::read(l.root.join("dev/hxvg/dst")).unwrap()[..4],
        &[7, 7, 7, 7]
    );
}

#[test]
fn a_volume_that_is_not_the_helpers_or_is_in_use_is_never_changed() {
    let l = lab();
    let before = l.lvs();
    // another product's volume in a listed group
    for op in [
        json!({"op":"lv_remove","vg":"hxvg","lv":"theirs"}),
        json!({"op":"lv_rename","vg":"hxvg","from":"theirs","to":"mine2"}),
        json!({"op":"lv_snapshot","vg":"hxvg","origin":"theirs","name":"s","size_bytes":4194304}),
        json!({"op":"lv_merge","vg":"hxvg","snap":"foreign-snap"}),
        json!({"op":"lv_extend","vg":"hxvg","lv":"theirs","size_bytes":16777216}),
        json!({"op":"lv_activate","vg":"hxvg","lv":"theirs","mode":"off"}),
        json!({"op":"lv_image","vg":"hxvg","lv":"theirs","virtual_bytes":1048576,"backing":null}),
        json!({"op":"lv_rebase","vg":"hxvg","lv":"theirs","parent":null}),
        json!({"op":"lv_copy","vg":"hxvg","src":"mine","dst":"theirs"}),
    ] {
        l.refused(op);
    }
    // a group the policy does not list, even with the helper's tag on the volume
    for op in [
        json!({"op":"lv_remove","vg":"othervg","lv":"x"}),
        json!({"op":"lv_create","vg":"othervg","lv":"y","size_bytes":4194304,"vm_id":null}),
        json!({"op":"lvm_query","query":{"what":"vg_capacity","vg":"othervg"}}),
    ] {
        l.refused(op);
    }
    // open, or held by a running VM
    l.refused(json!({"op":"lv_remove","vg":"hxvg","lv":"busy"}));
    l.refused(json!({"op":"lv_activate","vg":"hxvg","lv":"busy","mode":"off"}));
    l.ledger("vm-4", &l.p("dev/hxvg/ran"));
    for op in [
        json!({"op":"lv_remove","vg":"hxvg","lv":"ran"}),
        json!({"op":"lv_rename","vg":"hxvg","from":"ran","to":"r2"}),
        json!({"op":"lv_activate","vg":"hxvg","lv":"ran","mode":"off"}),
        json!({"op":"lv_copy","vg":"hxvg","src":"mine","dst":"ran"}),
    ] {
        let r = l.refused(op);
        assert!(r.message.contains("running VM"), "{}", r.message);
    }
    // an origin with a snapshot; a snapshot's own origin is not a free target for a merge while it is in use
    l.refused(json!({"op":"lv_remove","vg":"hxvg","lv":"origin"}));
    // names and sizes that are not names and sizes
    for name in ["-a", "../x", "a/b", "a b", "", ".hidden", "x;y", "a\nb"] {
        l.refused(json!({"op":"lv_remove","vg":"hxvg","lv":name}));
        l.refused(json!({"op":"lv_remove","vg":name,"lv":"mine"}));
    }
    for sz in [0u64, 1000, 512, 1 << 61] {
        l.refused(json!({"op":"lv_create","vg":"hxvg","lv":"z","size_bytes":sz,"vm_id":null}));
    }
    l.refused(json!({"op":"lv_create","vg":"hxvg","lv":"z","size_bytes":4194304,"vm_id":null,"args":["--config","x"]}));
    // an existing name is not made again
    l.refused(
        json!({"op":"lv_create","vg":"hxvg","lv":"theirs","size_bytes":4194304,"vm_id":null}),
    );
    assert_eq!(l.lvs(), before, "no volume changed");
    let log = l.log();
    for verb in [
        "lvremove",
        "lvrename",
        "lvconvert",
        "lvextend",
        "lvchange",
        "lvcreate",
    ] {
        assert!(!log.contains(&format!("{verb} ")), "{verb} ran: {log}");
    }
}
