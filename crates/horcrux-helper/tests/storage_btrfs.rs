//! A taken-over horcrux-api asks the helper's btrfs operations for what it must refuse (a fake btrfs that logs every call).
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
    p.ro_roots = vec![root.join("iso")];
    p.sidecar_dir = root.join("sidecars");
    p.socket = root.join("ctl/helper.sock");
    p.callers = vec![me()];
    p.untrusted = vec![4_242_424];
    let mut ctx = Ctx::new(p);
    let log = root.join("tool.log");
    let bt = root.join("fake-btrfs");
    // logs the call; subvolume create/snapshot make the directory, delete removes it
    std::fs::write(
        &bt,
        format!(
            "#!/bin/sh\necho \"$*\" >> {l}\ncase \"$1 $2\" in\n\"subvolume create\") mkdir \"$4\";;\n\"subvolume snapshot\") for last; do :; done; mkdir \"$last\";;\n\"subvolume delete\") rmdir \"$4\";;\nesac\n",
            l = log.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&bt, std::fs::Permissions::from_mode(0o755)).unwrap();
    ctx.store.btrfs_tool = vec![bt.display().to_string()];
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
}

#[test]
fn subvolumes_are_made_snapshotted_and_deleted_below_the_write_roots_only_when_the_helper_made_them(
) {
    let l = lab();
    let a = l.p("vms/sv1");
    let r = l.ask(json!({"op":"btrfs_subvol_create","path":a}));
    assert_eq!(r.code, Code::Ok, "{r:?}");
    assert!(Path::new(&a).is_dir());
    assert_eq!(
        l.log().lines().next().unwrap(),
        format!("subvolume create -- {a}")
    );
    // exists already
    l.refused(json!({"op":"btrfs_subvol_create","path":a}));
    // a snapshot (read-only) is made and is the helper's own too
    let s = l.p("vms/sv1-snap");
    let r = l.ask(json!({"op":"btrfs_snapshot","source":a,"dest":s,"readonly":true}));
    assert_eq!(r.code, Code::Ok, "{r:?}");
    assert!(l
        .log()
        .contains(&format!("subvolume snapshot -r -- {a} {s}")));
    let r = l.ask(json!({"op":"btrfs_set_compression","path":a,"algo":"zstd"}));
    assert_eq!(r.code, Code::Ok, "{r:?}");
    assert!(l
        .log()
        .contains(&format!("property set {a} compression zstd")));
    for p in [&s, &a] {
        let r = l.ask(json!({"op":"btrfs_subvol_delete","path":p}));
        assert_eq!(r.code, Code::Ok, "{r:?}");
        assert!(!Path::new(p).exists());
    }
}

#[test]
fn nothing_outside_the_roots_or_not_made_by_the_helper_reaches_the_tool() {
    let l = lab();
    // outside the roots, the root itself, relative, links, a directory the API could rename in
    std::fs::create_dir_all(l.root.join("vms/open")).unwrap();
    std::fs::set_permissions(
        l.root.join("vms/open"),
        std::fs::Permissions::from_mode(0o777),
    )
    .unwrap();
    symlink(l.root.join("outside"), l.root.join("vms/ln")).unwrap();
    for p in [
        l.p("outside/x"),
        l.p("vms"),
        "vms/x".into(),
        "/".into(),
        "/etc".into(),
        l.p("vms/ln/x"),
        l.p("vms/open/x"),
        l.p("vms/../outside/x"),
    ] {
        l.refused(json!({"op":"btrfs_subvol_create","path":p}));
        l.refused(json!({"op":"btrfs_snapshot","source":p,"dest":l.p("vms/d"),"readonly":false}));
        l.refused(json!({"op":"btrfs_subvol_delete","path":p}));
        l.refused(json!({"op":"btrfs_defrag","path":p}));
        l.refused(json!({"op":"btrfs_set_compression","path":p,"algo":"lzo"}));
        if p != l.p("vms") {
            // the pool directory itself may be asked about; nothing else outside the roots
            l.refused(json!({"op":"btrfs_query","what":{"q":"usage","path":p}}));
            l.refused(json!({"op":"btrfs_query","what":{"q":"snapshots","path":p}}));
        }
    }
    // a directory the API itself made below the root (not a subvolume of the helper's): not deleted
    std::fs::create_dir_all(l.root.join("vms/theirs")).unwrap();
    let r = l.refused(json!({"op":"btrfs_subvol_delete","path":l.p("vms/theirs")}));
    assert!(r.message.contains("helper made"), "{}", r.message);
    assert!(l.root.join("vms/theirs").is_dir());
    // snapshot over an existing path
    l.refused(json!({"op":"btrfs_snapshot","source":l.p("vms/theirs"),"dest":l.p("vms/theirs"),"readonly":false}));
    // options and unknown values
    l.refused(
        json!({"op":"btrfs_set_compression","path":l.p("vms/theirs"),"algo":"zstd:15 --force"}),
    );
    l.refused(json!({"op":"btrfs_subvol_create","path":l.p("vms/n"),"flags":["-i","1/1"]}));
    l.refused(json!({"op":"btrfs_query","what":{"q":"device_stats","path":l.p("vms/theirs")}}));
    assert_eq!(l.log(), "", "the tool must not have run");
}

#[test]
fn a_subvolume_a_running_vm_holds_is_not_deleted_or_defragmented() {
    let l = lab();
    let a = l.p("vms/held");
    assert_eq!(
        l.ask(json!({"op":"btrfs_subvol_create","path":a})).code,
        Code::Ok
    );
    l.ledger("vm-4", &format!("{a}/disk.qcow2"));
    let r = l.refused(json!({"op":"btrfs_subvol_delete","path":a}));
    assert!(r.message.contains("running VM"), "{}", r.message);
    l.refused(json!({"op":"btrfs_defrag","path":a}));
    assert!(Path::new(&a).is_dir());
    assert!(!l.log().contains("delete") && !l.log().contains("defragment"));
}
