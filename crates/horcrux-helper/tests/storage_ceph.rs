//! A taken-over horcrux-api asks the helper's Ceph RBD operations for what it must refuse (a fake `rbd` that logs every call and keeps state).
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
    for s in ["", "vms", "iso", "sidecars", "ctl", "outside", "sys", "dev"] {
        std::fs::create_dir_all(root.join(s)).unwrap();
        closed(&root.join(s));
    }
    std::env::set_var("HORCRUX_VM_SIDECARS", root.join("sidecars"));
    let mut p = Policy::builtin();
    p.rw_roots = vec![root.join("vms")];
    p.ceph_pools = vec!["vmpool".into()];
    p.ro_roots = vec![root.join("iso")];
    p.sidecar_dir = root.join("sidecars");
    p.socket = root.join("ctl/helper.sock");
    p.callers = vec![me()];
    p.untrusted = vec![4_242_424];
    let mut ctx = Ctx::new(p);
    let log = root.join("tool.log");
    let st = root.join("state");
    std::fs::create_dir_all(&st).unwrap();
    let rbd = root.join("fake-rbd");
    let script = r#"#!/bin/sh
echo "$*" >> LOG
while [ "$1" = --conf ] || [ "$1" = --id ] || [ "$1" = --keyring ]; do shift 2; done
f() { echo "ST/$(echo "$1" | tr '/@' '__')"; }
case "$1" in
 create) [ -e "$(f $4)" ] && { echo "rbd: image already exists" >&2; exit 17; }; echo "$3" > "$(f $4)";;
 info) [ -e "$(f $4)" ] || exit 2; echo '{"size": 1073741824}';;
 image-meta) case "$2" in
   set) echo "$5" > "$(f $3).meta";;
   get) cat "$(f $3).meta" 2>/dev/null || exit 2;; esac;;
 rm) rm -f "$(f $2)" "$(f $2).meta";;
 snap) echo "$2 $3" >> ST/snaps;;
 clone) echo x > "$(f $3)";;
 resize) :;;
 map) echo /dev/rbd0;;
 unmap) :;;
 export) echo data;;
 import) cat > "$(f $3)";;
 ls) ls ST | grep -v '[.]meta$' | grep -v snaps;;
esac
"#.replace("LOG", &log.display().to_string()).replace("ST", &st.display().to_string());
    std::fs::write(&rbd, script).unwrap();
    std::fs::set_permissions(&rbd, std::fs::Permissions::from_mode(0o755)).unwrap();
    ctx.store.rbd_tool = vec![rbd.display().to_string()];
    ctx.store.sys_rbd = root.join("sys");
    ctx.store.dev_dir = root.join("dev");
    ctx.store.proc_mounts = root.join("mounts");
    ctx.store.proc_swaps = root.join("swaps");
    std::fs::write(root.join("mounts"), "").unwrap();
    std::fs::write(root.join("swaps"), "").unwrap();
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
    fn mapped(&self, n: u32, pool: &str, img: &str) {
        let d = self.root.join(format!("sys/{n}"));
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("pool"), format!("{pool}\n")).unwrap();
        std::fs::write(d.join("name"), format!("{img}\n")).unwrap();
        std::fs::write(d.join("pool_ns"), "\n").unwrap();
    }
}

fn create(pool: &str, image: &str) -> serde_json::Value {
    json!({"op":"rbd_create","pool":pool,"image":image,"size_bytes":1073741824u64})
}

#[test]
fn an_image_is_made_marked_and_only_then_changed() {
    let l = lab();
    let r = l.ask(create("vmpool", "vm-1-disk0"));
    assert_eq!(r.code, Code::Ok, "{r:?}");
    assert!(l.log().contains("create --size 1G vmpool/vm-1-disk0"));
    assert!(l
        .log()
        .contains("image-meta set vmpool/vm-1-disk0 horcrux.managed 1"));
    // the same name again is a conflict the API can name
    let r = l.ask(create("vmpool", "vm-1-disk0"));
    assert_ne!(r.code, Code::Ok);
    assert!(r.message.contains("already exists"), "{}", r.message);
    for op in [
        json!({"op":"rbd_snap_create","pool":"vmpool","image":"vm-1-disk0","snap":"s1"}),
        json!({"op":"rbd_snap_protect","pool":"vmpool","image":"vm-1-disk0","snap":"s1"}),
        json!({"op":"rbd_clone","pool":"vmpool","image":"vm-1-disk0","snap":"s1","clone":"c1"}),
        json!({"op":"rbd_copy","pool":"vmpool","image":"vm-1-disk0","snap":"s1","target":"c2"}),
        json!({"op":"rbd_resize","pool":"vmpool","image":"vm-1-disk0","size_bytes":2147483648u64}),
        json!({"op":"rbd_snap_rollback","pool":"vmpool","image":"vm-1-disk0","snap":"s1"}),
    ] {
        let r = l.ask(op.clone());
        assert_eq!(r.code, Code::Ok, "{op}: {r:?}");
    }
    // clone and copy are marked too, so they can be removed
    assert!(l
        .log()
        .contains("image-meta set vmpool/c1 horcrux.managed 1"));
    assert!(l
        .log()
        .contains("image-meta set vmpool/c2 horcrux.managed 1"));
    assert!(
        l.ask(json!({"op":"rbd_remove","pool":"vmpool","image":"c2"}))
            .code
            == Code::Ok
    );
    // copy and clone never go over an existing image
    l.refused(
        json!({"op":"rbd_copy","pool":"vmpool","image":"vm-1-disk0","snap":"s1","target":"c1"}),
    );
    l.refused(
        json!({"op":"rbd_clone","pool":"vmpool","image":"vm-1-disk0","snap":"s1","clone":"c1"}),
    );
}

#[test]
fn a_pool_the_policy_does_not_name_and_an_image_not_made_here_are_never_touched() {
    let l = lab();
    // another product's image in an allowed pool: no mark
    std::fs::write(l.root.join("state/vmpool_other"), "1").unwrap();
    for op in [
        json!({"op":"rbd_remove","pool":"vmpool","image":"other"}),
        json!({"op":"rbd_resize","pool":"vmpool","image":"other","size_bytes":2147483648u64}),
        json!({"op":"rbd_snap_rollback","pool":"vmpool","image":"other","snap":"s"}),
        json!({"op":"rbd_snap_create","pool":"vmpool","image":"other","snap":"s"}),
        json!({"op":"rbd_copy","pool":"vmpool","image":"other","snap":"s","target":"n"}),
        json!({"op":"rbd_map","pool":"vmpool","image":"other"}),
        // a pool the policy does not list, for every verb
        create("rbd", "x"),
        json!({"op":"rbd_remove","pool":"rbd","image":"x"}),
        json!({"op":"rbd_resize","pool":"rbd","image":"x","size_bytes":2147483648u64}),
        json!({"op":"ceph_query","query":{"what":"images","pool":"rbd"}}),
    ] {
        l.refused(op);
    }
    for bad in ["a b", "../x", "-x", "a/b/c", "a;b", ""] {
        l.refused(create(bad, "x"));
        l.refused(create("vmpool", bad));
    }
    l.refused(json!({"op":"rbd_snap_create","pool":"vmpool","image":"i","snap":"-r"}));
    l.refused(json!({"op":"rbd_unmap","device":"/dev/sda"}));
    l.refused(json!({"op":"rbd_unmap","device":"/dev/rbd0 /dev/sda"}));
    l.refused(json!({"op":"rbd_remove","pool":"vmpool","image":"x","force":true}));
    for sz in [0u64, 1000, 1048577, 1 << 61] {
        l.refused(json!({"op":"rbd_create","pool":"vmpool","image":"x","size_bytes":sz}));
    }
    let log = l.log();
    for verb in [
        "rm ",
        "resize",
        "rollback",
        "map",
        "export",
        "import",
        "snap create",
        "create --size",
    ] {
        assert!(!log.contains(verb), "{verb} reached rbd: {log}");
    }
}

#[test]
fn an_image_is_only_grown_and_never_while_a_vm_or_mount_holds_it() {
    let l = lab();
    assert_eq!(l.ask(create("vmpool", "d")).code, Code::Ok);
    // fake `info` says 1 GiB: smaller is a shrink
    l.refused(json!({"op":"rbd_resize","pool":"vmpool","image":"d","size_bytes":536870912u64}));
    assert!(!l.log().contains("resize --size"));
    // mapped to /dev/rbd0, which a running VM has open
    l.mapped(0, "vmpool", "d");
    l.ledger("vm-4", &l.p("dev/rbd0"));
    // the ledger path and the device path must resolve to the same file
    std::fs::write(l.root.join("dev/rbd0"), "").unwrap();
    for op in [
        json!({"op":"rbd_remove","pool":"vmpool","image":"d"}),
        json!({"op":"rbd_snap_rollback","pool":"vmpool","image":"d","snap":"s"}),
        json!({"op":"rbd_unmap","device":"/dev/rbd0"}),
    ] {
        let r = l.refused(op.clone());
        assert!(
            r.message.contains("running VM") || r.message.contains("not a mapped"),
            "{op}: {}",
            r.message
        );
    }
    assert!(!l.log().contains("rm vmpool/d"));
    assert!(!l.log().contains("rollback"));
    // mounted from the mapped device
    std::fs::remove_file(l.root.join("sidecars/.isolation/grants/vm-4.json")).unwrap();
    std::fs::write(
        l.root.join("mounts"),
        format!("{} /mnt ext4 rw 0 0\n", l.p("dev/rbd0")),
    )
    .unwrap();
    l.refused(json!({"op":"rbd_remove","pool":"vmpool","image":"d"}));
    assert!(!l.log().contains("rm vmpool/d"));
    // idle: removed
    std::fs::write(l.root.join("mounts"), "").unwrap();
    assert_eq!(
        l.ask(json!({"op":"rbd_remove","pool":"vmpool","image":"d"}))
            .code,
        Code::Ok
    );
}

#[test]
fn the_cephx_identity_comes_from_root_owned_policy_files_never_the_request() {
    let l = lab();
    // a request that names a keyring or a user is not a request
    l.refused(json!({"op":"rbd_create","pool":"vmpool","image":"k","size_bytes":1048576,"keyring":"/etc/shadow"}));
    l.refused(json!({"op":"ceph_query","query":{"what":"df","id":"admin"}}));
    assert_eq!(l.log(), "");
    // reading is allowed for what the policy lists
    assert_eq!(l.ask(create("vmpool", "q")).code, Code::Ok);
    let r = l.ask(json!({"op":"ceph_query","query":{"what":"images","pool":"vmpool"}}));
    assert_eq!(r.code, Code::Ok, "{r:?}");
    assert!(r.data["text"].as_str().unwrap().contains("vmpool_q"));
}

#[test]
fn a_policy_with_a_bad_pool_or_relative_keyring_is_not_loaded() {
    let d = tempfile::tempdir().unwrap();
    for (extra, ok) in [
        ("ceph_pools = [\"a/b\"]", false),
        ("ceph_pools = [\"-r\"]", false),
        ("ceph_keyring = \"relative\"", false),
        ("ceph_conf = \"/etc/../x\"", false),
        ("ceph_id = \"a b\"", false),
        (
            "ceph_pools = [\"vmpool\"]\nceph_id = \"horcrux\"\nceph_keyring = \"/etc/ceph/k\"",
            true,
        ),
    ] {
        let f = d.path().join("p.toml");
        std::fs::write(&f, format!("api_user = \"root\"\n{extra}\n")).unwrap();
        assert_eq!(Policy::load(&f, 0).is_ok(), ok, "{extra}");
    }
}
