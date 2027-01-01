//! The NAS storage operations: the disk guard of `zpool_create` and `disk_wipe` (a taken-over horcrux-api names disks it must not get
//! written), and the dataset operations (`zfs_fs_create`, `zfs_set_prop`, `zfs_set_quota`, `zfs_hold`, `zfs_nas_read`, `zpool_destroy`). Every tool is a fake
//! that logs its call, so each test proves the refusal AND that nothing wrote (no `zpool create`, no `wipefs --all`).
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

fn script(p: &Path, body: &str) {
    std::fs::write(p, format!("#!/bin/sh\n{body}\n")).unwrap();
    std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o755)).unwrap();
}

fn lab() -> Lab {
    let g = ENV.lock().unwrap_or_else(|e| e.into_inner());
    let d = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(d.path()).unwrap();
    for s in [
        "",
        "sidecars",
        "ctl",
        "bin",
        "dev",
        "sys",
        "etc",
        "var/lib/iscsi",
        "var/lib/iscsi/nodes",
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
    p.pool_devices = vec![root.join("dev/sd*").display().to_string()];
    let mut ctx = Ctx::new(p);
    let log = root.join("tool.log");
    let b = root.join("bin");
    let r = root.display();
    let l = log.display();
    // wipefs: `--no-act` prints the rows of the `sig` file (as the real one prints what is on the disk); `--all` clears it
    script(
        &b.join("wipefs"),
        &format!(
            "echo \"wipefs $*\" >> {l}\ncase \"$*\" in *--all*) rm -f {r}/sig; exit 0;; esac\nif [ -e {r}/sig ]; then echo '# offset,uuid,label,type'; cat {r}/sig; fi\nexit 0"
        ),
    );
    // zpool: `status` prints zpool.out; `create` puts a ZFS label on the disks
    script(
        &b.join("zpool"),
        &format!(
            "echo \"zpool $*\" >> {l}\ncase \"$1\" in create) echo '0x4000,6543210,,zfs_member' > {r}/sig;; status) cat {r}/zpool.out 2>/dev/null;; esac\nexit 0"
        ),
    );
    // zfs: the mark query answers `1 local` for the names in the `marked` file; `list` prints the `table` file
    script(
        &b.join("zfs"),
        &format!(
            "echo \"zfs $*\" >> {l}\ncase \"$1\" in\nget) case \"$*\" in *horcrux:managed*) for a; do n=$a; done; if grep -qx \"$n\" {r}/marked 2>/dev/null; then printf '%s\\t1\\tlocal\\n' \"$n\"; else printf '%s\\t-\\t-\\n' \"$n\"; fi;; *) echo '7\\n9';; esac;;\nlist) cat {r}/table 2>/dev/null;;\nesac\nexit 0"
        ),
    );
    script(
        &b.join("pvs"),
        &format!("echo \"pvs $*\" >> {l}\ncat {r}/pvs.out 2>/dev/null\nexit 0"),
    );
    ctx.store.zfs = vec![b.join("zfs").display().to_string()];
    ctx.store.zpool = vec![b.join("zpool").display().to_string()];
    ctx.store.san_tool_dir = Some(b);
    ctx.store.root = root.clone();
    ctx.store.sys_block = root.join("sys");
    ctx.store.proc_mounts = root.join("mounts");
    ctx.store.proc_swaps = root.join("swaps");
    ctx.store.allow_nonblock = true;
    std::fs::write(root.join("mounts"), "").unwrap();
    std::fs::write(root.join("swaps"), "Filename Type Size Used Priority\n").unwrap();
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
    fn ledger(&self, vm: &str, path: &str) {
        let g = self.root.join("sidecars/.isolation/grants");
        std::fs::create_dir_all(&g).unwrap();
        std::fs::write(
            g.join(format!("{vm}.json")),
            json!({"uid":70001,"grants":[{"path":path,"perm":"rw"}],"sockets":[]}).to_string(),
        )
        .unwrap();
    }
    /// a partition `sdb1` of a fake disk (sysfs directory with its holders)
    fn part(&self, disk: &str, part: &str) {
        std::fs::create_dir_all(self.root.join("sys").join(disk).join(part).join("holders"))
            .unwrap();
    }
    /// a fake disk `sdb` with the sysfs entries a guard reads
    fn disk(&self, name: &str) -> String {
        std::fs::write(self.root.join("dev").join(name), "").unwrap();
        std::fs::create_dir_all(self.root.join("sys").join(name).join("holders")).unwrap();
        self.p(&format!("dev/{name}"))
    }
}

fn create(layout: &str, devs: &[&str]) -> serde_json::Value {
    json!({"op":"zpool_create","pool":"tank","layout":layout,"devices":devs})
}
fn wipe(dev: &str) -> serde_json::Value {
    json!({"op":"disk_wipe","device":dev})
}

impl Lab {
    /// nothing was written: no pool was created and no signature erased
    fn nothing_written(&self) {
        let log = self.log();
        assert!(
            !log.lines()
                .any(|l| l.starts_with("zpool create") || l.starts_with("wipefs --all")),
            "a write happened:\n{log}"
        );
    }
    /// the disk must be refused for `why` (a word of the refusal), with no write
    fn refused_why(&self, op: serde_json::Value, why: &str) {
        let r = self.refused(op);
        assert!(r.message.contains(why), "{why:?} not in {:?}", r.message);
        self.nothing_written();
    }
}

#[test]
fn a_blank_listed_disk_becomes_a_pool_and_is_recorded() {
    let l = lab();
    let a = l.disk("sdb");
    let b = l.disk("sdc");
    let r = l.ok(create("mirror", &[&a, &b]));
    assert_eq!(r.data["recorded"], true, "{r:?}");
    let log = l.log();
    assert!(
        log.contains(&format!(
            "zpool create -o ashift=12 -O compression=lz4 -O atime=off -O xattr=sa tank mirror {a} {b}"
        )),
        "{log}"
    );
    // the label the pool put there is the helper's own: the disk passes the guard while it prints exactly that, and can be wiped
    assert!(l.root.join("sidecars/.isolation/disk-guard").is_dir());
    l.ok(wipe(&a));
    assert!(l.log().contains(&format!("wipefs --all --force {a}")));
    assert!(!l.root.join("sig").exists());
}

#[test]
fn a_signature_the_helper_did_not_make_is_never_wiped() {
    let l = lab();
    let a = l.disk("sdb");
    l.ok(create("stripe", &[&a]));
    // the pool was destroyed elsewhere and the disk got another label: same disk, other signature
    std::fs::write(l.root.join("sig"), "0x4000,999999,,zfs_member\n").unwrap();
    std::fs::write(l.root.join("tool.log"), "").unwrap();
    l.refused_why(wipe(&a), "signature");
    l.refused_why(create("stripe", &[&a]), "signature");
}

#[test]
fn a_disk_of_the_system_pool_is_refused() {
    let l = lab();
    let a = l.disk("sdb");
    l.part("sdb", "sdb3");
    // the root pool lives on a partition of the disk (`zpool status -P` prints partition paths)
    std::fs::write(
        l.root.join("zpool.out"),
        "  pool: rpool\n config:\n\tNAME  STATE\n\trpool  ONLINE\n\t  /dev/sdb3  ONLINE\n",
    )
    .unwrap();
    l.refused_why(create("stripe", &[&a]), "ZFS pool");
    l.refused_why(wipe(&a), "ZFS pool");
}

#[test]
fn a_disk_with_a_mounted_partition_is_refused() {
    let l = lab();
    let a = l.disk("sdb");
    l.part("sdb", "sdb1");
    for (at, word) in [
        ("/", "behind /"),
        ("/boot", "behind /boot"),
        ("/boot/efi", "behind /boot/efi"),
        ("/srv/data", "mounted at /srv/data"),
    ] {
        std::fs::write(
            l.root.join("mounts"),
            format!("/dev/sdb1 {at} ext4 rw 0 0\n"),
        )
        .unwrap();
        l.refused_why(create("stripe", &[&a]), word);
        l.refused_why(wipe(&a), word);
    }
    // the whole disk mounted
    std::fs::write(l.root.join("mounts"), "/dev/sdb /mnt ext4 rw 0 0\n").unwrap();
    l.refused_why(create("stripe", &[&a]), "mounted");
}

#[test]
fn a_disk_another_product_uses_is_refused() {
    let l = lab();
    let a = l.disk("sdb");
    l.part("sdb", "sdb2");
    // LVM physical volume of something else
    std::fs::write(l.root.join("pvs.out"), "  /dev/sdb2\n").unwrap();
    l.refused_why(create("stripe", &[&a]), "LVM physical volume");
    std::fs::remove_file(l.root.join("pvs.out")).unwrap();
    // an active pool of another product
    std::fs::write(l.root.join("zpool.out"), "\t  /dev/sdb  ONLINE\n").unwrap();
    l.refused_why(create("stripe", &[&a]), "ZFS pool");
    std::fs::remove_file(l.root.join("zpool.out")).unwrap();
    // an md array
    std::fs::write(
        l.root.join("mdstat"),
        "md0 : active raid1 sdb2[1] sdc2[0]\n",
    )
    .unwrap();
    l.refused_why(create("stripe", &[&a]), "md array");
}

#[test]
fn a_disk_with_an_unknown_filesystem_is_refused() {
    let l = lab();
    let a = l.disk("sdb");
    for row in [
        "0x438,1111-2222,,ext4",
        "0x0,,,crypto_LUKS",
        "0x200,,,gpt",
        "0x0,,,mystery-fs",
    ] {
        std::fs::write(l.root.join("sig"), format!("{row}\n")).unwrap();
        l.refused_why(create("stripe", &[&a]), "signature");
        l.refused_why(wipe(&a), "signature");
    }
}

#[test]
fn holders_swap_and_running_vms_refuse() {
    let l = lab();
    let a = l.disk("sdb");
    std::fs::create_dir_all(l.root.join("sys/sdb/holders/dm-0")).unwrap();
    l.refused_why(create("stripe", &[&a]), "holders");
    std::fs::remove_dir_all(l.root.join("sys/sdb/holders/dm-0")).unwrap();
    l.part("sdb", "sdb1");
    std::fs::create_dir_all(l.root.join("sys/sdb/sdb1/holders/md0")).unwrap();
    l.refused_why(create("stripe", &[&a]), "holders");
    std::fs::remove_dir_all(l.root.join("sys/sdb/sdb1/holders/md0")).unwrap();
    std::fs::write(
        l.root.join("swaps"),
        "Filename Type Size Used Priority\n/dev/sdb1 partition 100 0 -2\n",
    )
    .unwrap();
    l.refused_why(create("stripe", &[&a]), "swap");
    std::fs::write(l.root.join("swaps"), "Filename Type Size Used Priority\n").unwrap();
    l.ledger("vm7", &a);
    l.refused_why(create("stripe", &[&a]), "running VM");
}

#[test]
fn a_disk_the_policy_does_not_list_or_that_is_no_block_device_is_refused() {
    let l = lab();
    // listed by the glob, but no sysfs entry
    std::fs::write(l.root.join("dev/sdz"), "").unwrap();
    l.refused_why(create("stripe", &[&l.p("dev/sdz")]), "sysfs");
    // not listed
    std::fs::write(l.root.join("dev/vda"), "").unwrap();
    std::fs::create_dir_all(l.root.join("sys/vda/holders")).unwrap();
    l.refused_why(create("stripe", &[&l.p("dev/vda")]), "policy");
    // a link from a listed name to an unlisted disk
    let a = l.disk("sdb");
    std::os::unix::fs::symlink(l.p("dev/vda"), l.root.join("dev/sdlink")).unwrap();
    l.refused_why(create("stripe", &[&l.p("dev/sdlink")]), "policy");
    // not a block device (the lab's stand-in files are allowed; a real policy refuses plain files)
    drop(a);
    assert!(l.log().is_empty(), "a tool ran:\n{}", l.log());
}

#[test]
fn request_shape_is_checked_before_any_tool_runs() {
    let l = lab();
    let a = l.disk("sdb");
    let b = l.disk("sdc");
    // a pool name that holds no zfs_root of the policy
    l.refused(json!({"op":"zpool_create","pool":"other","layout":"stripe","devices":[&a]}));
    // too few disks for the layout, none, twice the same, an option instead of a layout, a relative path
    l.refused(create("mirror", &[&a]));
    l.refused(create("raidz2", &[&a, &b]));
    l.refused(create("stripe", &[]));
    l.refused(create("stripe", &[&a, &a]));
    l.refused(json!({"op":"zpool_create","pool":"tank","layout":"-f","devices":[&a]}));
    l.refused(json!({"op":"zpool_create","pool":"tank","layout":"stripe","devices":["sdb"]}));
    l.refused(json!({"op":"zpool_create","pool":"-f","layout":"stripe","devices":[&a]}));
    l.refused(
        json!({"op":"zpool_create","pool":"tank","layout":"stripe","devices":[&a],"force":true}),
    );
    l.refused(json!({"op":"disk_wipe","device":"sdb"}));
    l.refused(json!({"op":"disk_wipe","device":"/dev/sdb/../sda"}));
    l.nothing_written();
    // one bad disk among good ones: nothing is created
    std::fs::write(l.root.join("mounts"), format!("{b} /data ext4 rw 0 0\n")).unwrap();
    l.refused_why(create("mirror", &[&a, &b]), "mounted");
}

/// The same refusals against a real loop device and the real `wipefs`, where the lab has them (root, `losetup`): a disk with a file
/// system on it is refused, a blank one passes.
#[test]
fn a_real_loop_device_with_a_filesystem_is_refused() {
    use std::process::Command;
    if nix::unistd::geteuid().as_raw() != 0
        || Command::new("losetup").arg("--version").output().is_err()
        || Command::new("wipefs").arg("--version").output().is_err()
        || Command::new("mkfs.ext4").arg("-V").output().is_err()
    {
        eprintln!("skipped: needs root, losetup, wipefs and mkfs.ext4");
        return;
    }
    let d = tempfile::tempdir().unwrap();
    let img = d.path().join("d.img");
    let f = std::fs::File::create(&img).unwrap();
    f.set_len(64 << 20).unwrap();
    let out = Command::new("losetup")
        .args(["-f", "--show"])
        .arg(&img)
        .output()
        .unwrap();
    if !out.status.success() {
        eprintln!("skipped: no loop device");
        return;
    }
    let dev = String::from_utf8_lossy(&out.stdout).trim().to_string();
    let _detach = scopeguard_detach(dev.clone());
    let g = ENV.lock().unwrap_or_else(|e| e.into_inner());
    let mut p = Policy::builtin();
    p.sidecar_dir = d.path().join("sidecars");
    p.pool_devices = vec!["/dev/loop*".into()];
    let mut ctx = Ctx::new(p);
    ctx.store.zpool = vec!["true".into()];
    let dev_abs = horcrux_helper::proto::AbsPath::new(&dev).unwrap();
    // blank: the guard passes
    let real = horcrux_helper::ops::own::disk_guard(&ctx, &dev_abs);
    assert!(real.is_ok(), "{real:?}");
    let mk = Command::new("mkfs.ext4")
        .args(["-q", "-F", &dev])
        .status()
        .unwrap();
    assert!(mk.success());
    let e = horcrux_helper::ops::own::disk_guard(&ctx, &dev_abs).unwrap_err();
    assert!(e.msg.contains("signature"), "{}", e.msg);
    drop(g);
}

struct Detach(String);
impl Drop for Detach {
    fn drop(&mut self) {
        let _ = std::process::Command::new("losetup")
            .args(["-d", &self.0])
            .status();
    }
}
fn scopeguard_detach(d: String) -> Detach {
    Detach(d)
}

// ------------------------------------------------------------------------------------------------ datasets

fn mark(l: &Lab, names: &[&str]) {
    std::fs::write(l.root.join("marked"), names.join("\n") + "\n").unwrap();
}
fn reset_log(l: &Lab) {
    std::fs::write(l.root.join("tool.log"), "").unwrap();
}

#[test]
fn a_share_is_created_marked_and_only_below_a_root() {
    let l = lab();
    l.ok(json!({"op":"zfs_fs_create","dataset":"tank/horcrux/share1"}));
    assert!(
        l.log()
            .contains("zfs create -o horcrux:managed=1 -- tank/horcrux/share1"),
        "{}",
        l.log()
    );
    reset_log(&l);
    for bad in [
        "tank",
        "tank/other",
        "tank/horcrux",
        "rpool/ROOT/x",
        "tank/horcrux/../x",
        "-tank/horcrux/x",
    ] {
        l.refused(json!({"op":"zfs_fs_create","dataset":bad}));
    }
    assert!(l.log().is_empty(), "{}", l.log());
}

#[test]
fn properties_come_from_a_list_and_only_on_marked_datasets() {
    let l = lab();
    let ds = "tank/horcrux/s";
    let set = |p: &str, v: &str| json!({"op":"zfs_set_prop","dataset":ds,"prop":p,"value":v});
    // not marked: refused, nothing set
    l.refused(set("atime", "off"));
    assert!(!l.log().contains("zfs set"), "{}", l.log());
    mark(&l, &[ds]);
    l.ok(set("atime", "off"));
    l.ok(set("recordsize", "128K"));
    l.ok(set("compression", "zstd-3"));
    l.ok(set("reservation", "10G"));
    assert!(
        l.log().contains("zfs set atime=off -- tank/horcrux/s"),
        "{}",
        l.log()
    );
    reset_log(&l);
    // properties that reach outside the dataset, and values that do not fit the property
    for (p, v) in [
        ("mountpoint", "/etc"),
        ("sharenfs", "on"),
        ("canmount", "off"),
        ("exec", "on"),
        ("setuid", "on"),
        ("quota", "5G"),
        ("atime", "maybe"),
        ("recordsize", "100K"),
        ("recordsize", "32M"),
        ("copies", "9"),
        ("sync", "on"),
        ("compression", "rot13"),
        ("reservation", "0"),
        ("reservation", "5x"),
        ("atime", "off -r"),
        ("atime", "-r"),
        ("atime", ""),
    ] {
        l.refused(set(p, v));
    }
    l.refused(json!({"op":"zfs_set_prop","dataset":ds,"prop":"atime","value":"off","extra":1}));
    assert!(!l.log().contains("zfs set"), "{}", l.log());
}

#[test]
fn quotas_are_numbers_on_marked_datasets() {
    let l = lab();
    let ds = "tank/horcrux/s";
    let q = |kind: serde_json::Value, limit: serde_json::Value| json!({"op":"zfs_set_quota","dataset":ds,"kind":kind,"limit":limit});
    l.refused(q(json!({"on":"quota"}), json!({"bytes": 1000})));
    assert!(!l.log().contains("zfs set"), "{}", l.log());
    mark(&l, &[ds]);
    l.ok(q(json!({"on":"quota"}), json!({"bytes": 10737418240u64})));
    l.ok(q(json!({"on":"refquota"}), json!("none")));
    l.ok(q(
        json!({"on":"userquota","user":"alice"}),
        json!({"bytes": 5368709120u64}),
    ));
    l.ok(q(json!({"on":"groupquota","group":"staff"}), json!("none")));
    let log = l.log();
    for want in [
        "zfs set quota=10737418240 -- tank/horcrux/s",
        "zfs set refquota=none -- tank/horcrux/s",
        "zfs set userquota@alice=5368709120 -- tank/horcrux/s",
        "zfs set groupquota@staff=none -- tank/horcrux/s",
    ] {
        assert!(log.contains(want), "{want} not in\n{log}");
    }
    reset_log(&l);
    // 0 means "none" to ZFS, too big, and names that carry more than a name
    l.refused(q(json!({"on":"quota"}), json!({"bytes": 0})));
    l.refused(q(json!({"on":"quota"}), json!({"bytes": u64::MAX})));
    for bad in ["a b", "-x", "a=b", "a;b", "", "a/b", "a,b"] {
        l.refused(q(json!({"on":"userquota","user":bad}), json!({"bytes": 1})));
    }
    l.refused(q(json!({"on":"mountpoint"}), json!({"bytes": 1})));
    l.refused(
        json!({"op":"zfs_set_quota","dataset":"tank/other/s","kind":{"on":"quota"},"limit":"none"}),
    );
    assert!(l.log().is_empty(), "{}", l.log());
}

#[test]
fn holds_need_a_marked_dataset_and_a_plain_tag() {
    let l = lab();
    let ds = "tank/horcrux/s";
    let h = |tag: &str, release: bool| json!({"op":"zfs_hold","dataset":ds,"snap":"daily","tag":tag,"release":release});
    l.refused(h("keep", false));
    mark(&l, &[ds]);
    l.ok(h("keep", false));
    l.ok(h("keep", true));
    let log = l.log();
    assert!(
        log.contains("zfs hold -- keep tank/horcrux/s@daily"),
        "{log}"
    );
    assert!(
        log.contains("zfs release -- keep tank/horcrux/s@daily"),
        "{log}"
    );
    reset_log(&l);
    for bad in ["-r", "a b", "", "a;b"] {
        l.refused(h(bad, false));
    }
    assert!(l.log().is_empty(), "{}", l.log());
}

#[test]
fn reads_only_show_what_the_policy_names() {
    let l = lab();
    std::fs::write(
        l.root.join("table"),
        "tank\t1\t1\t1\tnone\tnone\toff\t128K\ton\tstandard\t/tank\ntank/horcrux/a\t1\t1\t1\tnone\tnone\tlz4\t128K\ton\tstandard\t/tank/horcrux/a\ntank/other/b\t1\t1\t1\tnone\tnone\toff\t128K\ton\tstandard\t/tank/other/b\n",
    )
    .unwrap();
    let r = l.ok(json!({"op":"zfs_nas_read","read":{"what":"table","dataset":"tank"}}));
    let text = r.data["text"].as_str().unwrap();
    assert!(text.contains("tank/horcrux/a"), "{text}");
    assert!(!text.contains("tank/other/b"), "{text}");
    // a dataset that is not the policy's is not even asked about
    reset_log(&l);
    l.refused(json!({"op":"zfs_nas_read","read":{"what":"table","dataset":"rpool"}}));
    l.refused(
        json!({"op":"zfs_nas_read","read":{"what":"space","dataset":"tank/other","by":"user"}}),
    );
    l.refused(json!({"op":"zfs_nas_read","read":{"what":"pool_paths","pool":"rpool"}}));
    l.refused(json!({"op":"zfs_nas_read","read":{"what":"account_quota","dataset":"tank/horcrux/a","by":"user","name":"a,b"}}));
    assert!(l.log().is_empty(), "{}", l.log());
    l.ok(json!({"op":"zfs_nas_read","read":{"what":"account_quota","dataset":"tank/horcrux/a","by":"group","name":"staff"}}));
    assert!(
        l.log()
            .contains("zfs get -H -o value groupused@staff,groupquota@staff -- tank/horcrux/a"),
        "{}",
        l.log()
    );
}

#[test]
fn a_pool_is_destroyed_only_when_this_helper_made_it() {
    let l = lab();
    let a = l.disk("sdb");
    // someone else's pool on sda, listed in the status
    std::fs::write(l.root.join("zpool.out"), "\t  /dev/sda2  ONLINE\n").unwrap();
    l.refused(json!({"op":"zpool_destroy","pool":"tank"}));
    l.refused(json!({"op":"zpool_destroy","pool":"rpool"}));
    assert!(!l.log().contains("zpool destroy"), "{}", l.log());
    // made here: `zpool_create` wrote a record for sdb; the pool shows its partition
    l.ok(create("stripe", &[&a]));
    std::fs::write(l.root.join("zpool.out"), "\t  /dev/sdb1  ONLINE\n").unwrap();
    l.ok(json!({"op":"zpool_destroy","pool":"tank"}));
    let log = l.log();
    assert!(log.contains("zpool destroy -- tank"), "{log}");
    assert!(!log.contains("destroy -f"), "{log}");
    // a pool that lists one foreign disk next to its own is refused
    reset_log(&l);
    std::fs::write(
        l.root.join("zpool.out"),
        "\t  /dev/sdb1  ONLINE\n\t  /dev/sdq1  ONLINE\n",
    )
    .unwrap();
    l.refused(json!({"op":"zpool_destroy","pool":"tank"}));
    assert!(!l.log().contains("zpool destroy"), "{}", l.log());
}
