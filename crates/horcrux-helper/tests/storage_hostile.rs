//! A taken-over horcrux-api asks the helper's storage family for what it must refuse. A stand-in `zfs` (tests/support/fake_zfs.py)
//! keeps a little state and logs every call, so each test can show both the refusal *and* that the destructive command never ran.
//! The real tools are exercised by the loop-file end-to-end run (horcrux-api/tests/helper_storage_e2e.sh).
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

/// `HORCRUX_VM_SIDECARS` (the ledger directory) is process-wide: these tests run one at a time.
static ENV: Mutex<()> = Mutex::new(());

struct Lab {
    _d: tempfile::TempDir,
    _g: std::sync::MutexGuard<'static, ()>,
    root: PathBuf,
    sock: PathBuf,
    state: PathBuf,
    log: PathBuf,
}

fn me() -> u32 {
    nix::unistd::geteuid().as_raw()
}

fn closed(p: &Path) {
    std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o755)).unwrap();
}

fn lab_roots(roots: &[&str]) -> Lab {
    let g = ENV.lock().unwrap_or_else(|e| e.into_inner());
    let d = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(d.path()).unwrap();
    for s in ["", "vms", "sidecars", "ctl", "zvol", "sysblock", "open"] {
        std::fs::create_dir_all(root.join(s)).unwrap();
        closed(&root.join(s));
    }
    std::env::set_var("HORCRUX_VM_SIDECARS", root.join("sidecars"));
    let state = root.join("zfs-state.json");
    let log = root.join("zfs.log");
    std::fs::write(&log, "").unwrap();
    let script = root.join("zfs");
    std::fs::copy(
        concat!(env!("CARGO_MANIFEST_DIR"), "/tests/support/fake_zfs.py"),
        &script,
    )
    .unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    // `zfs`/`zpool` are the same script, told apart by the name it is called by
    let zpool = root.join("zpool");
    symlink(&script, &zpool).unwrap();
    let mut p = Policy::builtin();
    p.rw_roots = vec![root.join("vms")];
    p.ro_roots = vec![];
    p.sidecar_dir = root.join("sidecars");
    p.socket = root.join("ctl/helper.sock");
    p.callers = vec![me()];
    p.untrusted = vec![4_242_424];
    p.zfs_roots = roots.iter().map(|s| s.to_string()).collect();
    p.adopt_sources = vec!["rpool/data".to_string()];
    let mut ctx = Ctx::new(p);
    let (st, lg) = (state.display().to_string(), log.display().to_string());
    ctx.store.zfs = vec![
        "python3".into(),
        script.display().to_string(),
        st.clone(),
        lg.clone(),
    ];
    ctx.store.zpool = vec!["python3".into(), zpool.display().to_string(), st, lg];
    ctx.store.dev_zvol = root.join("zvol");
    ctx.store.sys_block = root.join("sysblock");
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
    let lab = Lab {
        _d: d,
        _g: g,
        root,
        sock,
        state,
        log,
    };
    lab.seed(json!({}));
    lab
}

fn lab() -> Lab {
    lab_roots(&["tank/hx"])
}

fn vol(marked: &str) -> serde_json::Value {
    // marked: "local" | "inherited" | "" (none)
    let props = if marked.is_empty() {
        json!({})
    } else {
        json!({"horcrux:managed": ["1", marked]})
    };
    json!({"type":"volume","props":props,"volsize":1073741824u64})
}

impl Lab {
    fn seed(&self, extra: serde_json::Value) {
        let mut d = json!({
            "tank": {"type":"filesystem","props":{}},
            "tank/hx": {"type":"filesystem","props":{}},
            "tank/other": {"type":"filesystem","props":{}},
            "rpool": {"type":"filesystem","props":{}},
            "rpool/ROOT": {"type":"filesystem","props":{}},
            "rpool/ROOT/default": {"type":"filesystem","props":{}, "mounted":"yes"},
            "rpool/data": {"type":"filesystem","props":{}},
            "rpool/data/vm-1-disk-0": {"type":"volume","props":{"compression":["lz4","local"],"horcrux:x":["1","local"]},"volsize":1048576},
            "tank/hx/mine": vol("local"),
            "tank/hx/foreign": vol(""),
            "tank/hx/inherited": vol("inherited"),
            "tank/other/theirs": vol("local"),
        });
        for (k, v) in extra.as_object().unwrap() {
            d[k] = v.clone();
        }
        std::fs::write(&self.state, json!({"datasets": d}).to_string()).unwrap();
    }
    fn calls(&self) -> String {
        std::fs::read_to_string(&self.log).unwrap()
    }
    fn datasets(&self) -> Vec<String> {
        let v: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&self.state).unwrap()).unwrap();
        v["datasets"].as_object().unwrap().keys().cloned().collect()
    }
    fn ask(&self, op: serde_json::Value) -> Reply {
        let mut s = UnixStream::connect(&self.sock).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
        let body = json!({"v":1,"id":3,"call":op}).to_string();
        let mut f = (body.len() as u32).to_be_bytes().to_vec();
        f.extend_from_slice(body.as_bytes());
        s.write_all(&f).unwrap();
        let mut h = [0u8; 4];
        s.read_exact(&mut h).unwrap();
        let mut b = vec![0u8; u32::from_be_bytes(h) as usize];
        s.read_exact(&mut b).unwrap();
        serde_json::from_slice(&b).unwrap()
    }
    /// The answer is a refusal, and none of the changing zfs verbs ran.
    fn refused(&self, op: serde_json::Value) -> Reply {
        let before = self.calls();
        let r = self.ask(op.clone());
        assert!(
            matches!(r.code, Code::Refused | Code::Malformed),
            "{op}: {r:?}"
        );
        let new = self.calls()[before.len()..].to_string();
        for verb in [
            "zfs destroy",
            "zfs rollback",
            "zfs set",
            "zfs create",
            "zfs clone",
            "zfs receive",
            "zfs send",
            "zfs snapshot",
            "zpool scrub",
        ] {
            assert!(
                !new.lines().any(|l| l.starts_with(verb)),
                "{op}: refused, but ran: {new}"
            );
        }
        r
    }
    fn ledger(&self, vm: &str, dev: &Path) {
        let g = self.root.join("sidecars/.isolation/grants");
        std::fs::create_dir_all(&g).unwrap();
        std::fs::write(
            g.join(format!("{vm}.json")),
            json!({"uid": 70001, "grants":[{"path": dev.display().to_string(), "perm":"rw"}], "sockets":[]}).to_string(),
        )
        .unwrap();
    }
}

#[test]
fn without_a_zfs_root_in_the_policy_every_change_is_refused() {
    let l = lab_roots(&[]);
    l.refused(json!({"op":"zfs_volume_create","dataset":"tank/hx/new","size_bytes":1048576,"sparse":false,"vm_id":null}));
    l.refused(json!({"op":"zfs_destroy","dataset":"tank/hx/mine","recursive":false}));
    assert!(l.datasets().contains(&"tank/hx/mine".to_string()));
}

#[test]
fn the_system_pool_other_pools_and_other_products_data_cannot_be_destroyed() {
    let l = lab();
    for d in [
        "tank",              // a pool
        "tank/hx",           // the root itself
        "tank/other",        // a sibling
        "tank/other/theirs", // marked, but outside the root
        "rpool",             // the system pool
        "rpool/ROOT",
        "rpool/ROOT/default",
    ] {
        for rec in [false, true] {
            let r = l.refused(json!({"op":"zfs_destroy","dataset":d,"recursive":rec}));
            assert_eq!(r.code, Code::Refused, "{d}");
        }
    }
    assert_eq!(l.datasets().len(), 12);
}

#[test]
fn only_what_carries_the_helpers_own_mark_is_destroyed() {
    let l = lab();
    // below the root, but made by someone else, or only inheriting a mark
    for d in ["tank/hx/foreign", "tank/hx/inherited"] {
        let r = l.refused(json!({"op":"zfs_destroy","dataset":d,"recursive":false}));
        assert!(r.message.contains("mark"), "{}", r.message);
    }
    // a marked parent with an unmarked child: the recursive destroy would take the child along
    l.seed(json!({
        "tank/hx/parent": vol("local"),
        "tank/hx/parent/child": vol(""),
    }));
    l.refused(json!({"op":"zfs_destroy","dataset":"tank/hx/parent","recursive":true}));
    // the same names without the child go through
    let r = l.ask(json!({"op":"zfs_destroy","dataset":"tank/hx/mine","recursive":false}));
    assert_eq!(r.code, Code::Ok, "{r:?}");
    assert!(!l.datasets().contains(&"tank/hx/mine".to_string()));
    assert!(l.datasets().contains(&"tank/hx/foreign".to_string()));
}

#[test]
fn a_volume_a_running_vm_holds_is_not_destroyed_rolled_back_or_resized() {
    let l = lab();
    let dev = l.root.join("zvol/tank/hx/mine");
    std::fs::create_dir_all(dev.parent().unwrap()).unwrap();
    std::fs::write(&dev, b"").unwrap();
    l.ledger("vm-7", &dev);
    for op in [
        json!({"op":"zfs_destroy","dataset":"tank/hx/mine","recursive":false}),
        json!({"op":"zfs_rollback","dataset":"tank/hx/mine","snap":"s1"}),
    ] {
        let r = l.refused(op);
        assert!(r.message.contains("running VM"), "{}", r.message);
    }
}

#[test]
fn a_volume_with_a_mapping_on_top_or_a_mount_is_busy() {
    let l = lab();
    let dev = l.root.join("zvol/tank/hx/mine");
    std::fs::create_dir_all(dev.parent().unwrap()).unwrap();
    std::fs::write(&dev, b"").unwrap();
    // mounted
    std::fs::write(
        l.root.join("mounts"),
        format!("{} /mnt/x ext4 rw 0 0\n", dev.display()),
    )
    .unwrap();
    l.refused(json!({"op":"zfs_destroy","dataset":"tank/hx/mine","recursive":false}));
    std::fs::write(l.root.join("mounts"), "").unwrap();
    // swap
    std::fs::write(
        l.root.join("swaps"),
        format!("{} partition 1 0 -2\n", dev.display()),
    )
    .unwrap();
    l.refused(json!({"op":"zfs_destroy","dataset":"tank/hx/mine","recursive":false}));
    std::fs::write(l.root.join("swaps"), "").unwrap();
    // a dm/md device on it (holders directory of its block device)
    let h = l.root.join("sysblock/mine/holders/dm-3");
    std::fs::create_dir_all(&h).unwrap();
    l.refused(json!({"op":"zfs_destroy","dataset":"tank/hx/mine","recursive":false}));
    std::fs::remove_dir_all(l.root.join("sysblock/mine")).unwrap();
    let r = l.ask(json!({"op":"zfs_destroy","dataset":"tank/hx/mine","recursive":false}));
    assert_eq!(r.code, Code::Ok, "{r:?}");
    // a mounted filesystem dataset
    l.seed(json!({"tank/hx/fs": {"type":"filesystem","props":{"horcrux:managed":["1","local"]},"mounted":"yes"}}));
    l.refused(json!({"op":"zfs_destroy","dataset":"tank/hx/fs","recursive":false}));
}

#[test]
fn names_that_are_not_dataset_names_never_reach_zfs() {
    let l = lab();
    for d in [
        "-r",
        "-rf",
        "tank/hx/../other/theirs",
        "tank/hx/a b",
        "tank/hx/a@snap",
        "tank/hx/x;id",
        "tank/hx/$(id)",
        "/tank/hx/mine",
        "tank//hx/mine",
        "tank/hx/",
        "tank/hx/mine\n",
        "tank/hx/m\u{0}",
        "",
        "tank/hx/./mine",
        "tank/hx/-r",
        "tank/hx/a|b",
        "tank/hx/a`b`",
        "tank/hx/a=b",
        "tank/hx/%s",
    ] {
        l.refused(json!({"op":"zfs_destroy","dataset":d,"recursive":false}));
    }
    for s in ["", "a b", "a@b", "-f", "a/b", "x\n"] {
        l.refused(json!({"op":"zfs_snapshot","dataset":"tank/hx/mine","snap":s}));
    }
    for c in ["lz4 tank/other", "bogus", "zstd-99", "gzip-0", "", "on;off"] {
        l.refused(json!({"op":"zfs_set_compression","dataset":"tank/hx/mine","compression":c}));
    }
    // fields that are not in the operation, and operations that do not exist
    for op in [
        json!({"op":"zfs_destroy","dataset":"tank/hx/mine","recursive":false,"force":true}),
        json!({"op":"zfs_destroy","dataset":"tank/hx/mine","recursive":false,"args":["-R"]}),
        json!({"op":"zfs","args":["destroy","-r","rpool"]}),
        json!({"op":"zpool_destroy","pool":"tank"}),
        json!({"op":"zfs_set","dataset":"tank/hx/mine","prop":"mountpoint","value":"/"}),
    ] {
        l.refused(op);
    }
    assert_eq!(l.datasets().len(), 12);
}

#[test]
fn creating_is_confined_to_the_root_and_marks_what_it_makes() {
    let l = lab();
    for d in [
        "tank/new",
        "rpool/ROOT/evil",
        "tank/hx",
        "tank",
        "tank/other/x",
    ] {
        l.refused(json!({"op":"zfs_volume_create","dataset":d,"size_bytes":1048576,"sparse":false,"vm_id":null}));
    }
    for sz in [0u64, 511, 1048577, 1 << 61] {
        l.refused(json!({"op":"zfs_volume_create","dataset":"tank/hx/s","size_bytes":sz,"sparse":false,"vm_id":null}));
    }
    let r = l.ask(json!({"op":"zfs_volume_create","dataset":"tank/hx/vm-9-disk0","size_bytes":4194304,"sparse":true,"vm_id":"vm-9"}));
    assert_eq!(r.code, Code::Ok, "{r:?}");
    assert!(l
        .calls()
        .contains("create -s -o horcrux:managed=1 -V 4194304 -- tank/hx/vm-9-disk0"));
    // the root-owned owner record says the volume was made for vm-9
    let rec = l.root.join("sidecars/.isolation/disk-owners");
    let f = std::fs::read_dir(&rec).unwrap().next().unwrap().unwrap();
    assert!(f
        .file_name()
        .to_string_lossy()
        .ends_with("%2Ftank%2Fhx%2Fvm-9-disk0"));
    assert_eq!(std::fs::read_to_string(f.path()).unwrap(), "vm-9");
    // and it can be destroyed again, because it is marked
    let r = l.ask(json!({"op":"zfs_destroy","dataset":"tank/hx/vm-9-disk0","recursive":false}));
    assert_eq!(r.code, Code::Ok, "{r:?}");
    assert!(
        std::fs::read_dir(&rec).unwrap().next().is_none(),
        "owner record removed with the volume"
    );
}

#[test]
fn clone_resize_snapshot_rollback_follow_the_same_rules() {
    let l = lab();
    for op in [
        json!({"op":"zfs_clone","dataset":"tank/hx/foreign","snap":"s","target":"tank/hx/c"}),
        json!({"op":"zfs_clone","dataset":"tank/hx/mine","snap":"s","target":"tank/c"}),
        json!({"op":"zfs_clone","dataset":"tank/other/theirs","snap":"s","target":"tank/hx/c"}),
        json!({"op":"zfs_snapshot","dataset":"tank/hx/foreign","snap":"s"}),
        json!({"op":"zfs_snapshot_destroy","dataset":"tank/hx/foreign","snap":"s"}),
        json!({"op":"zfs_snapshot","dataset":"tank/other/theirs","snap":"s"}),
        json!({"op":"zfs_rollback","dataset":"tank/hx/foreign","snap":"s"}),
        json!({"op":"zfs_volume_resize","dataset":"tank/hx/foreign","size_bytes":2147483648u64}),
        json!({"op":"zfs_volume_resize","dataset":"tank/hx/mine","size_bytes":1048576}), // shrink
        json!({"op":"zfs_set_compression","dataset":"tank/hx/foreign","compression":"lz4"}),
    ] {
        l.refused(op);
    }
    for op in [
        json!({"op":"zfs_snapshot","dataset":"tank/hx/mine","snap":"s"}),
        json!({"op":"zfs_clone","dataset":"tank/hx/mine","snap":"s","target":"tank/hx/c"}),
        json!({"op":"zfs_volume_resize","dataset":"tank/hx/mine","size_bytes":2147483648u64}),
        json!({"op":"zfs_set_compression","dataset":"tank/hx/mine","compression":"zstd-3"}),
        json!({"op":"zfs_rollback","dataset":"tank/hx/mine","snap":"s"}),
        json!({"op":"zfs_snapshot_destroy","dataset":"tank/hx/mine","snap":"s"}),
    ] {
        let r = l.ask(op.clone());
        assert_eq!(r.code, Code::Ok, "{op}: {r:?}");
    }
    assert!(l
        .calls()
        .contains("clone -o horcrux:managed=1 -- tank/hx/mine@s tank/hx/c"));
}

#[test]
fn send_and_receive_only_touch_files_in_closed_write_roots_and_marked_targets() {
    let l = lab();
    let ok = l.root.join("vms/stream1");
    // destination outside the write roots, a link, an existing file, a directory the API can write
    for p in [
        "/etc/horcrux-evil",
        "/var/tmp/x",
        &format!("{}/vms/../x", l.root.display()),
    ] {
        l.refused(json!({"op":"zfs_send_to_file","dataset":"tank/hx/mine","snap":"s","from_snap":null,"path":p}));
    }
    symlink("/etc/passwd", l.root.join("vms/link")).unwrap();
    l.refused(json!({"op":"zfs_send_to_file","dataset":"tank/hx/mine","snap":"s","from_snap":null,"path":l.root.join("vms/link")}));
    std::fs::write(l.root.join("vms/exists"), b"keep").unwrap();
    l.refused(json!({"op":"zfs_send_to_file","dataset":"tank/hx/mine","snap":"s","from_snap":null,"path":l.root.join("vms/exists")}));
    assert_eq!(std::fs::read(l.root.join("vms/exists")).unwrap(), b"keep");
    l.refused(json!({"op":"zfs_send_to_file","dataset":"tank/hx/foreign","snap":"s","from_snap":null,"path":ok}));
    let open = l.root.join("open");
    std::fs::set_permissions(&open, std::fs::Permissions::from_mode(0o777)).unwrap();
    // (the lab's own uid is trusted; a world-writable directory is refused whoever owns it)
    let mut p = l.root.join("vms");
    p.push("sub");
    let r = l.ask(json!({"op":"zfs_send_to_file","dataset":"tank/hx/mine","snap":"s","from_snap":null,"path":ok}));
    assert_eq!(r.code, Code::Ok, "{r:?}");
    assert_eq!(std::fs::read(&ok).unwrap(), b"STREAM");
    assert_eq!(
        std::fs::metadata(&ok).unwrap().permissions().mode() & 0o777,
        0o600
    );
    // receive: source must be a file below a root, the target below the zfs root and, when it exists, marked
    l.refused(json!({"op":"zfs_receive_from_file","path":"/etc/passwd","target":"tank/hx/r"}));
    l.refused(json!({"op":"zfs_receive_from_file","path":ok,"target":"tank/other/r"}));
    l.refused(json!({"op":"zfs_receive_from_file","path":ok,"target":"tank/hx/foreign"}));
    l.refused(json!({"op":"zfs_receive_from_file","path":ok,"target":"rpool/ROOT/default"}));
    let r = l.ask(json!({"op":"zfs_receive_from_file","path":ok,"target":"tank/hx/r"}));
    assert_eq!(r.code, Code::Ok, "{r:?}");
    assert!(l.calls().contains("set horcrux:managed=1 -- tank/hx/r"));
    // now it exists and is marked: a second receive may overwrite it (-F)
    let r = l.ask(json!({"op":"zfs_receive_from_file","path":ok,"target":"tank/hx/r"}));
    assert_eq!(r.code, Code::Ok, "{r:?}");
    assert!(l.calls().contains("receive -F -- tank/hx/r"));
}

#[test]
fn scrub_and_reads_stay_with_the_pools_and_datasets_of_the_policy() {
    let l = lab();
    l.refused(json!({"op":"zpool_scrub","pool":"rpool","stop":false}));
    l.refused(json!({"op":"zfs_query","query":{"what":"pool_status","pool":"rpool"}}));
    l.refused(json!({"op":"zfs_query","query":{"what":"capacity","dataset":"rpool/ROOT/default"}}));
    l.refused(json!({"op":"zfs_query","query":{"what":"snapshots","dataset":"tank/other/theirs"}}));
    l.refused(json!({"op":"zfs_query","query":{"what":"exists","dataset":"-r"}}));
    for op in [
        json!({"op":"zpool_scrub","pool":"tank","stop":false}),
        json!({"op":"zfs_query","query":{"what":"pools"}}),
        json!({"op":"zfs_query","query":{"what":"version"}}),
        json!({"op":"zfs_query","query":{"what":"pool_status","pool":"tank"}}),
        json!({"op":"zfs_query","query":{"what":"capacity","dataset":"tank/hx"}}),
        json!({"op":"zfs_query","query":{"what":"capacity","dataset":"tank"}}),
        json!({"op":"zfs_query","query":{"what":"volume_props","dataset":"tank/hx/mine"}}),
    ] {
        let r = l.ask(op.clone());
        assert_eq!(r.code, Code::Ok, "{op}: {r:?}");
    }
}

#[test]
fn a_policy_that_names_a_bad_zfs_root_is_not_loaded() {
    let d = tempfile::tempdir().unwrap();
    let me_ = me();
    let f = d.path().join("policy.toml");
    closed(d.path());
    for bad in ["tank/../x", "-r", "tank hx", ""] {
        std::fs::write(&f, format!("api_user = \"root\"\nzfs_roots = [{bad:?}]\n")).unwrap();
        std::fs::set_permissions(&f, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(Policy::load(&f, me_).is_err(), "{bad}");
    }
    std::fs::write(&f, "api_user = \"root\"\nzfs_roots = [\"tank/horcrux\"]\n").unwrap();
    assert!(Policy::load(&f, me_).is_ok());
}

// ---- zfs_adopt (Proxmox datasets cloned or renamed below a root)

#[test]
fn adopt_refuses_sources_and_targets_outside_the_two_lists_and_runs_nothing() {
    let l = lab();
    let clone = |ds: &str, target: &str| json!({"op":"zfs_adopt","step":{"step":"clone","dataset":ds,"snap":"s","target":target,"guest":"g1","size_bytes":null}});
    // the source is not below an adopt source
    l.refused(clone("rpool/ROOT/default", "tank/hx/g1"));
    l.refused(clone("tank/other/theirs", "tank/hx/g1"));
    l.refused(clone("rpool/data", "tank/hx/g1"));
    // the target is not below a zfs root
    l.refused(clone("rpool/data/vm-1-disk-0", "tank/other/g1"));
    l.refused(clone("rpool/data/vm-1-disk-0", "rpool/data/g1"));
    for (ds, t) in [
        ("rpool/ROOT/default", "tank/hx/g1"),
        ("rpool/data/vm-1-disk-0", "tank/other/g1"),
    ] {
        l.refused(json!({"op":"zfs_adopt","step":{"step":"rename","dataset":ds,"target":t}}));
    }
    // undo only of something below a root that carries the mark, back to an adopt source
    l.refused(json!({"op":"zfs_adopt","step":{"step":"unrename","dataset":"tank/hx/foreign","target":"rpool/data/x"}}));
    l.refused(json!({"op":"zfs_adopt","step":{"step":"unrename","dataset":"tank/hx/mine","target":"tank/other/x"}}));
    l.refused(json!({"op":"zfs_adopt","step":{"step":"destroy","dataset":"tank/hx/foreign"}}));
    l.refused(
        json!({"op":"zfs_adopt","step":{"step":"destroy","dataset":"rpool/data/vm-1-disk-0"}}),
    );
    l.refused(json!({"op":"zfs_adopt","step":{"step":"ensure_parent","dataset":"tank/other/p"}}));
    l.refused(json!({"op":"zfs_adopt","step":{"step":"changed_since","dataset":"tank/other/theirs","snap":"s"}}));
    l.refused(json!({"op":"zfs_adopt","step":{"step":"props","dataset":"rpool/ROOT/default","names":["type"]}}));
    l.refused(json!({"op":"zfs_adopt","step":{"step":"clone","dataset":"rpool/data/vm-1-disk-0","snap":"-x","target":"tank/hx/g1","guest":"g1","size_bytes":null}}));
    l.refused(json!({"op":"zfs_adopt","step":{"step":"clone","dataset":"rpool/data/vm-1-disk-0","snap":"s","target":"tank/hx/g1","guest":"-g","size_bytes":null}}));
    l.refused(json!({"op":"zfs_adopt","step":{"step":"props","dataset":"rpool/data/vm-1-disk-0","names":["name; rm"]}}));
    assert_eq!(
        l.calls()
            .lines()
            .filter(|c| c.contains("clone") || c.contains("rename"))
            .count(),
        0
    );
}

#[test]
fn adopt_clones_marks_and_destroys_only_its_own() {
    let l = lab();
    let r = l.ask(json!({"op":"zfs_adopt","step":{"step":"clone","dataset":"rpool/data/vm-1-disk-0","snap":"s","target":"tank/hx/g1","guest":"g1","size_bytes":null}}));
    assert_eq!(r.code, Code::Ok, "{r:?}");
    let c = l.calls();
    let line = c.lines().find(|x| x.starts_with("zfs clone")).unwrap();
    assert!(
        line.contains("-o horcrux:guest=g1") && line.contains("-o horcrux:managed=1"),
        "{line}"
    );
    assert!(line.contains("-o compression=lz4"), "{line}");
    assert!(
        !line.contains("horcrux:x"),
        "user properties are not carried: {line}"
    );
    assert!(
        line.ends_with("-- rpool/data/vm-1-disk-0@s tank/hx/g1"),
        "{line}"
    );
    // the clone is the helper's own: it can go; the source cannot
    let r = l.ask(json!({"op":"zfs_adopt","step":{"step":"destroy","dataset":"tank/hx/g1"}}));
    assert_eq!(r.code, Code::Ok, "{r:?}");
    assert!(l.datasets().contains(&"rpool/data/vm-1-disk-0".to_string()));
    assert!(!l.datasets().contains(&"tank/hx/g1".to_string()));
    // rename in and back
    let r = l.ask(json!({"op":"zfs_adopt","step":{"step":"rename","dataset":"rpool/data/vm-1-disk-0","target":"tank/hx/moved"}}));
    assert_eq!(r.code, Code::Ok, "{r:?}");
    assert!(l.datasets().contains(&"tank/hx/moved".to_string()));
    let r = l.ask(json!({"op":"zfs_adopt","step":{"step":"unrename","dataset":"tank/hx/moved","target":"rpool/data/vm-1-disk-0"}}));
    assert_eq!(r.code, Code::Ok, "{r:?}");
    assert!(l.datasets().contains(&"rpool/data/vm-1-disk-0".to_string()));
}
