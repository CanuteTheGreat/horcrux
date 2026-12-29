//! A taken-over horcrux-api asks the helper's SAN operations (iSCSI, NVMe-oF, multipath, shared LVM) for what it must refuse. Every tool
//! is a fake that logs its call, so each test proves the refusal AND that the tool never ran.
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
const IQN: &str = "iqn.2024-01.com.example:store";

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
    p.iscsi_portals = vec!["10.0.0.5".into()];
    p.iscsi_iqns = vec!["iqn.2024-01.com.example:*".into()];
    p.iscsi_targets = vec![IQN.into()];
    p.iscsi_target_roots = vec!["/var/lib/iscsi".into()];
    p.nvme_hosts = vec!["10.0.0.9".into()];
    p.nvme_subsystems = vec!["nqn.2014-08.org.example:hx".into()];
    p.san_vgs = vec!["vgsan".into()];
    p.san_devices = vec![root.join("dev/sd*").display().to_string()];
    let mut ctx = Ctx::new(p);
    let log = root.join("tool.log");
    let b = root.join("bin");
    // every tool logs its call; a few answer as the real ones do
    for n in [
        "iscsiadm",
        "nvme",
        "multipath",
        "multipathd",
        "udevadm",
        "modprobe",
        "vgs",
        "vgcreate",
        "vgchange",
        "pvscan",
        "lvchange",
        "blkdiscard",
    ] {
        script(&b.join(n), &format!("echo \"{n} $*\" >> {}", log.display()));
    }
    script(
        &b.join("targetcli"),
        &format!(
            "echo \"targetcli $*\" >> {l}\n[ \"$1\" = /backstores/fileio ] && : > \"$4\"\nexit 0",
            l = log.display()
        ),
    );
    script(
        &b.join("lvs"),
        &format!(
            "echo \"lvs $*\" >> {l}\ncat {r}/lvattr 2>/dev/null || echo '  -wi-a-----'",
            l = log.display(),
            r = root.display()
        ),
    );
    // clean device unless a `sig` file says otherwise
    script(
        &b.join("blkid"),
        &format!(
            "echo \"blkid $*\" >> {l}\nif [ -e {r}/sig ]; then echo TYPE=ext4; exit 0; fi\nexit 2",
            l = log.display(),
            r = root.display()
        ),
    );
    script(
        &b.join("zpool"),
        &format!(
            "echo \"zpool $*\" >> {l}\ncat {r}/zpool.out 2>/dev/null; exit 0",
            l = log.display(),
            r = root.display()
        ),
    );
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
    /// a fake disk `sdb` with the sysfs entries a guard reads
    fn disk(&self, name: &str) -> String {
        std::fs::write(self.root.join("dev").join(name), "").unwrap();
        std::fs::create_dir_all(self.root.join("sys").join(name).join("holders")).unwrap();
        self.p(&format!("dev/{name}"))
    }
}

fn session(iqn: &str, portal: &str) -> serde_json::Value {
    json!({"iqn":iqn,"portal":portal,"timeout_secs":10})
}

fn chap_op(portal: &str, secret: &str) -> serde_json::Value {
    json!({"op":"iscsi_ensure_path","iqn":IQN,"portal":portal,"startup_automatic":true,"replacement_timeout_secs":120,
        "login_timeout_secs":15,"chap":{"user":"svc","secret":secret},"timeout_secs":10})
}

#[test]
fn iscsi_only_for_listed_portals_and_targets_and_never_with_option_like_names() {
    let l = lab();
    for (iqn, portal) in [
        (IQN, "10.9.9.9"),
        ("iqn.2099-01.evil:x", "10.0.0.5"),
        (IQN, "-o"),
        (IQN, "10.0.0.5,3260;x"),
        ("store", "10.0.0.5"),
        ("iqn.2024-01.com.example:a b", "10.0.0.5"),
    ] {
        let mut s = session(iqn, portal);
        s["op"] = json!("iscsi_login");
        l.refused(s.clone());
        s["op"] = json!("iscsi_logout");
        l.refused(s.clone());
        s["op"] = json!("iscsi_remove_path");
        l.refused(s);
    }
    l.refused(json!({"op":"iscsi_discover","portal":"10.9.9.9","timeout_secs":10}));
    l.refused(json!({"op":"iscsi_discover","portal":"--help","timeout_secs":10}));
    l.refused(chap_op("10.9.9.9", "x"));
    // a free-form argument, a timeout out of range
    l.refused(json!({"op":"iscsi_login","iqn":IQN,"portal":"10.0.0.5","timeout_secs":10,"args":["-o","delete"]}));
    l.refused(json!({"op":"iscsi_login","iqn":IQN,"portal":"10.0.0.5","timeout_secs":0}));
    l.refused(json!({"op":"iscsi_login","iqn":IQN,"portal":"10.0.0.5","timeout_secs":100000}));
    assert_eq!(l.log(), "", "no tool may have run");
    // the listed pair works, with a fixed layout
    l.ok(json!({"op":"iscsi_login","iqn":IQN,"portal":"10.0.0.5:3260","timeout_secs":10}));
    assert_eq!(
        l.log().trim(),
        format!("iscsiadm -m node -T {IQN} -p 10.0.0.5:3260 --login")
    );
}

#[test]
fn a_chap_secret_goes_to_the_root_owned_record_never_to_a_command_line() {
    use std::os::unix::fs::PermissionsExt;
    let l = lab();
    let nd = l
        .root
        .join(format!("var/lib/iscsi/nodes/{IQN}/10.0.0.5,3260,1"));
    std::fs::create_dir_all(&nd).unwrap();
    std::fs::write(
        nd.join("default"),
        "node.startup = manual\nnode.session.auth.password = old\n",
    )
    .unwrap();
    l.ok(chap_op("10.0.0.5:3260", "s3cr3t-value"));
    let log = l.log();
    assert!(!log.contains("s3cr3t-value"), "{log}");
    assert!(
        log.contains("node.session.auth.authmethod -v CHAP")
            && log.contains("node.session.auth.username -v svc"),
        "{log}"
    );
    let rec = std::fs::read_to_string(nd.join("default")).unwrap();
    assert!(
        rec.contains("node.session.auth.password = s3cr3t-value") && !rec.contains("= old"),
        "{rec}"
    );
    assert_eq!(
        std::fs::metadata(nd.join("default"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o600
    );
    // secrets that could end the line
    for s in ["a\nnode.startup = automatic", "a\rb", "a\u{0}b", ""] {
        l.refused(chap_op("10.0.0.5:3260", s));
    }
}

#[test]
fn a_session_with_a_disk_a_running_vm_holds_is_not_logged_out() {
    let l = lab();
    let bp = l.root.join("dev/disk/by-path");
    std::fs::create_dir_all(&bp).unwrap();
    let disk = l.disk("sdq");
    std::os::unix::fs::symlink(
        &disk,
        bp.join(format!("ip-10.0.0.5:3260-iscsi-{IQN}-lun-0")),
    )
    .unwrap();
    l.ledger("vm-4", &disk);
    for op in ["iscsi_logout", "iscsi_remove_path"] {
        let mut s = session(IQN, "10.0.0.5:3260");
        s["op"] = json!(op);
        let r = l.refused(s);
        assert!(r.message.contains("running VM"), "{}", r.message);
    }
    assert_eq!(l.log(), "");
}

#[test]
fn local_target_luns_are_new_files_below_the_target_root_and_only_marked_ones_are_deleted() {
    let l = lab();
    let mk = |iqn: &str, lun: u64, size: u64| json!({"op":"target_lun_create","iqn":iqn,"lun_id":lun,"size_bytes":size});
    l.refused(mk("iqn.2024-01.com.example:other", 0, 1 << 30));
    for size in [0u64, 100, 1000, 1 << 61] {
        l.refused(mk(IQN, 0, size));
    }
    l.refused(json!({"op":"target_lun_create","iqn":IQN,"lun_id":70000,"size_bytes":1048576}));
    l.refused(json!({"op":"target_lun_create","iqn":IQN,"lun_id":0,"size_bytes":1048576,"path":"/etc/passwd"}));
    assert_eq!(l.log(), "");
    l.ok(mk(IQN, 3, 1 << 30));
    assert!(l.root.join("var/lib/iscsi/disk3.img").exists());
    assert!(l
        .root
        .join(format!("var/lib/iscsi/.horcrux-lun-{IQN}-3"))
        .exists());
    // the same LUN again would reuse the image: refused before targetcli
    let n = l.log().lines().count();
    l.refused(mk(IQN, 3, 1 << 30));
    assert_eq!(l.log().lines().count(), n);
    // a LUN Horcrux did not make
    l.refused(json!({"op":"target_lun_delete","iqn":IQN,"lun_id":9}));
    assert_eq!(l.log().lines().count(), n);
    l.ok(json!({"op":"target_lun_delete","iqn":IQN,"lun_id":3}));
    assert!(l
        .log()
        .contains(&format!("targetcli /iscsi/{IQN}/tpg1/luns/lun3 delete")));
    assert!(!l
        .root
        .join(format!("var/lib/iscsi/.horcrux-lun-{IQN}-3"))
        .exists());
    // a target root the API could rename things in
    std::fs::set_permissions(
        l.root.join("var/lib/iscsi"),
        std::fs::Permissions::from_mode(0o777),
    )
    .unwrap();
    let n = l.log().lines().count();
    l.refused(mk(IQN, 5, 1 << 30));
    assert_eq!(l.log().lines().count(), n);
}

#[test]
fn nvme_connects_only_listed_hosts_and_subsystems() {
    let l = lab();
    let nqn = "nqn.2014-08.org.example:hx";
    let con = |h: &str, n: &str| json!({"op":"nvme_connect","transport":"tcp","host":h,"port":4420,"subnqn":n,"ctrl_loss_tmo_secs":600,"reconnect_delay_secs":10,"timeout_secs":10});
    l.refused(con("10.9.9.9", nqn));
    l.refused(con("10.0.0.9", "nqn.2014-08.org.evil:x"));
    l.refused(con("-o", nqn));
    l.refused(con("10.0.0.9", "not-a-nqn"));
    l.refused(json!({"op":"nvme_discover","transport":"tcp","host":"10.9.9.9","port":4420,"timeout_secs":10}));
    l.refused(json!({"op":"nvme_disconnect","ctrl":"nvme0; reboot","timeout_secs":10}));
    l.refused(json!({"op":"nvme_disconnect","ctrl":"nvme0","timeout_secs":10})); // no such controller here
                                                                                 // a controller of an unlisted subsystem
    std::fs::create_dir_all(l.root.join("sys/class/nvme/nvme1")).unwrap();
    std::fs::write(
        l.root.join("sys/class/nvme/nvme1/subsysnqn"),
        "nqn.2014-08.org.evil:x\n",
    )
    .unwrap();
    l.refused(json!({"op":"nvme_disconnect","ctrl":"nvme1","timeout_secs":10}));
    assert_eq!(l.log(), "");
    l.ok(con("10.0.0.9", nqn));
    assert_eq!(l.log().trim(), format!("nvme connect -t tcp -a 10.0.0.9 -s 4420 -n {nqn} --ctrl-loss-tmo=600 --reconnect-delay=10"));
}

#[test]
fn multipath_changes_need_the_policy_and_a_real_device() {
    let l = lab();
    let mp = |w: serde_json::Value| json!({"op":"multipath_tool","what":w,"timeout_secs":10});
    l.refused(mp(json!({"q":"add_wwid","wwid":"3600a0b80"})));
    l.refused(mp(json!({"q":"reconfigure"})));
    l.refused(mp(json!({"q":"add_path","dev":"sda"})));
    for w in ["a;b", "a b", "../x", ""] {
        l.refused(mp(json!({"q":"add_wwid","wwid":w})));
    }
    l.refused(mp(json!({"q":"wwid_of","dev":"../../etc/passwd"})));
    l.refused(mp(json!({"q":"wwid_of","dev":"sdz"}))); // not here
    l.refused(mp(json!({"q":"settle","secs":0})));
    l.refused(mp(json!({"q":"show_maps","extra":1})));
    assert_eq!(l.log(), "");
    // reads are free
    l.ok(mp(json!({"q":"show_maps"})));
    assert_eq!(l.log().trim(), "multipathd show maps json");
}

#[test]
fn shared_lvm_verbs_stay_in_the_listed_groups_and_never_touch_an_open_or_vm_volume() {
    let l = lab();
    let lv = |op: &str, vg: &str, lv: &str| {
        if op == "lvm_scrub" {
            json!({"op":op,"vg":vg,"lv":lv,"wipe":true,"discard":true,"timeout_secs":10})
        } else {
            json!({"op":op,"vg":vg,"lv":lv,"active":true,"timeout_secs":10})
        }
    };
    for op in ["lvm_activate", "lvm_scrub"] {
        l.refused(lv(op, "vgsys", "root"));
    }
    l.refused(json!({"op":"lvm_lock","vg":"vgsys","start":false,"timeout_secs":10}));
    for bad in ["-vgsan", "vg san", "vg/san", "..", ".x"] {
        l.refused(lv("lvm_scrub", bad, "x"));
        l.refused(lv("lvm_scrub", "vgsan", bad));
    }
    assert_eq!(l.log(), "");
    // an LV that is open
    std::fs::write(l.root.join("lvattr"), "  -wi-ao----\n").unwrap();
    let r = l.refused(lv("lvm_scrub", "vgsan", "disk1"));
    assert!(r.message.contains("open"), "{}", r.message);
    assert!(!l.log().contains("blkdiscard"));
    std::fs::remove_file(l.root.join("lvattr")).unwrap();
    // an LV a running VM holds
    std::fs::create_dir_all(l.root.join("dev/vgsan")).unwrap();
    std::fs::write(l.root.join("dev/vgsan/disk2"), "").unwrap();
    l.ledger("vm-2", &l.p("dev/vgsan/disk2"));
    l.refused(lv("lvm_scrub", "vgsan", "disk2"));
    let mut d = lv("lvm_activate", "vgsan", "disk2");
    d["active"] = json!(false);
    l.refused(d);
    assert!(!l.log().contains("blkdiscard") && !l.log().contains("lvchange"));
    // the allowed case: a fixed command line
    l.ok(lv("lvm_scrub", "vgsan", "disk1"));
    let log = l.log();
    assert!(
        log.contains(&format!("blkdiscard --zeroout {}", l.p("dev/vgsan/disk1"))),
        "{log}"
    );
    l.ok(lv("lvm_activate", "vgsan", "disk1"));
    assert!(l.log().contains("lvchange -aey vgsan/disk1"));
}

fn create(_l: &Lab, dev: &str) -> serde_json::Value {
    json!({"op":"lvm_vg_create_shared","vg":"vgsan","device":dev,"timeout_secs":10})
}

#[test]
fn a_shared_vg_is_never_made_on_a_disk_that_is_in_use_or_not_listed() {
    let l = lab();
    let sdb = l.disk("sdb");
    // not listed (name, and a link from a listed name to an unlisted file)
    let other = l.disk("other");
    l.refused(create(&l, &other));
    std::os::unix::fs::symlink(&other, l.root.join("dev/sdl")).unwrap();
    l.refused(create(&l, &l.p("dev/sdl")));
    l.refused(create(&l, "/etc/passwd"));
    l.refused(create(&l, "/dev/sda"));
    l.refused(json!({"op":"lvm_vg_create_shared","vg":"vgother","device":sdb,"timeout_secs":10}));
    // not known to the kernel
    std::fs::write(l.root.join("dev/sdx"), "").unwrap();
    l.refused(create(&l, &l.p("dev/sdx")));
    // a holder on the disk, on a partition
    std::fs::write(l.root.join("sys/sdb/holders/dm-0"), "").unwrap();
    let r = l.refused(create(&l, &sdb));
    assert!(r.message.contains("holders"), "{}", r.message);
    std::fs::remove_file(l.root.join("sys/sdb/holders/dm-0")).unwrap();
    std::fs::create_dir_all(l.root.join("sys/sdb/sdb1/holders")).unwrap();
    std::fs::write(l.root.join("sys/sdb/sdb1/holders/md0"), "").unwrap();
    l.refused(create(&l, &sdb));
    std::fs::remove_file(l.root.join("sys/sdb/sdb1/holders/md0")).unwrap();
    // a partition is mounted (the boot disk looks like this)
    std::fs::write(l.root.join("dev/sdb1"), "").unwrap();
    std::fs::write(
        l.root.join("mounts"),
        format!("{} / ext4 rw 0 0\n", l.p("dev/sdb1")),
    )
    .unwrap();
    let r = l.refused(create(&l, &sdb));
    assert!(r.message.contains("mounted"), "{}", r.message);
    std::fs::write(l.root.join("mounts"), "").unwrap();
    // swap
    std::fs::write(
        l.root.join("swaps"),
        format!("Filename Type Size\n{} partition 1 0 -2\n", l.p("dev/sdb1")),
    )
    .unwrap();
    l.refused(create(&l, &sdb));
    std::fs::write(l.root.join("swaps"), "Filename Type Size\n").unwrap();
    // a running VM's disk
    l.ledger("vm-1", &sdb);
    let r = l.refused(create(&l, &sdb));
    assert!(r.message.contains("running VM"), "{}", r.message);
    std::fs::remove_dir_all(l.root.join("sidecars/.isolation")).unwrap();
    // a ZFS pool member
    std::fs::write(l.root.join("zpool.out"), format!("tank\t1\n\t{}\t1\n", sdb)).unwrap();
    let r = l.refused(create(&l, &sdb));
    assert!(r.message.contains("ZFS"), "{}", r.message);
    std::fs::remove_file(l.root.join("zpool.out")).unwrap();
    // an existing signature
    std::fs::write(l.root.join("sig"), "").unwrap();
    let r = l.refused(create(&l, &sdb));
    assert!(r.message.contains("signature"), "{}", r.message);
    std::fs::remove_file(l.root.join("sig")).unwrap();
    // no blkid: no answer is a no
    std::fs::remove_file(l.root.join("bin/blkid")).unwrap();
    l.refused(create(&l, &sdb));
    assert!(!l.log().contains("vgcreate"), "vgcreate ran: {}", l.log());
    // all clear: the one allowed case, and the fixed command line
    script(&l.root.join("bin/blkid"), "exit 2");
    l.ok(create(&l, &sdb));
    assert!(
        l.log()
            .contains(&format!("vgcreate --shared --locktype sanlock vgsan {sdb}")),
        "{}",
        l.log()
    );
}

#[test]
fn the_owned_config_files_are_written_by_the_helper_and_never_replace_admin_settings() {
    let l = lab();
    l.refused(json!({"op":"san_conf_write","conf":{"file":"lvmlocal","host_id":0}}));
    l.refused(json!({"op":"san_conf_write","conf":{"file":"lvmlocal","host_id":2001}}));
    l.refused(json!({"op":"san_conf_write","conf":{"file":"shadow","host_id":1}}));
    l.refused(
        json!({"op":"san_conf_write","conf":{"file":"lvmlocal","host_id":1,"path":"/etc/passwd"}}),
    );
    let p = l.root.join("etc/lvm/lvmlocal.conf");
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(&p, "local {\n\thost_id = 9\n}\n").unwrap();
    l.refused(json!({"op":"san_conf_write","conf":{"file":"lvmlocal","host_id":1}}));
    assert_eq!(
        std::fs::read_to_string(&p).unwrap(),
        "local {\n\thost_id = 9\n}\n"
    );
    std::fs::write(&p, "# packaged\n#local {\n#}\n").unwrap();
    let r = l.ok(json!({"op":"san_conf_write","conf":{"file":"lvmlocal","host_id":7}}));
    assert_eq!(r.data["changed"], json!(true));
    let t = std::fs::read_to_string(&p).unwrap();
    assert!(
        t.contains("use_lvmlockd = 1") && t.contains("host_id = 7"),
        "{t}"
    );
    let r = l.ok(json!({"op":"san_conf_write","conf":{"file":"lvmlocal","host_id":7}}));
    assert_eq!(r.data["changed"], json!(false));
    l.ok(json!({"op":"san_conf_remove","conf":{"file":"lvmlocal","host_id":7}}));
    assert_eq!(
        std::fs::read_to_string(&p).unwrap(),
        "# packaged\n#local {\n#}\n"
    );
}
