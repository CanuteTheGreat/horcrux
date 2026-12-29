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
    for s in ["", "vms", "iso", "sidecars", "ctl", "outside", "mnt"] {
        std::fs::create_dir_all(root.join(s)).unwrap();
        closed(&root.join(s));
    }
    std::env::set_var("HORCRUX_VM_SIDECARS", root.join("sidecars"));
    let mut p = Policy::builtin();
    p.rw_roots = vec![root.join("vms")];
    p.mount_roots = vec![root.join("mnt")];
    p.mount_servers = vec!["nas.lan".into(), "10.0.0.5".into()];
    p.ro_roots = vec![root.join("iso")];
    p.sidecar_dir = root.join("sidecars");
    p.socket = root.join("ctl/helper.sock");
    p.callers = vec![me()];
    p.untrusted = vec![4_242_424];
    let mut ctx = Ctx::new(p);
    let log = root.join("tool.log");
    let mounts = root.join("mounts");
    std::fs::write(&mounts, "").unwrap();
    let m = root.join("fake-mount");
    std::fs::write(
        &m,
        format!("#!/bin/sh\necho \"mount $* PASSWD=${{PASSWD:+set}}\" >> {l}\necho \"$6 $7 $2 rw 0 0\" >> {p}\n", l = log.display(), p = mounts.display()),
    )
    .unwrap();
    let u = root.join("fake-umount");
    std::fs::write(
        &u,
        format!(
            "#!/bin/sh\necho \"umount $*\" >> {l}\ngrep -v \" $2 \" {p} > {p}.n; mv {p}.n {p}\n",
            l = log.display(),
            p = mounts.display()
        ),
    )
    .unwrap();
    for f in [&m, &u] {
        std::fs::set_permissions(f, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    ctx.store.mount_tool = vec![m.display().to_string()];
    ctx.store.umount_tool = vec![u.display().to_string()];
    ctx.store.proc_mounts = mounts;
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

fn nfs(server: &str, export: &str) -> serde_json::Value {
    json!({"fs":"nfs","server":server,"export":export,"version":"4.1"})
}

#[test]
fn a_listed_server_is_mounted_on_a_new_directory_with_a_fixed_layout() {
    let l = lab();
    let t = l.p("mnt/nfs/p1");
    let r = l.ask(json!({"op":"mount","spec":nfs("nas.lan","/export/vm"),"target":t}));
    assert_eq!(r.code, Code::Ok, "{r:?}");
    assert!(Path::new(&t).is_dir());
    let log = l.log();
    assert!(
        log.contains(&format!(
            "mount -t nfs -o nosuid,nodev,vers=4.1 -- nas.lan:/export/vm {t} PASSWD="
        )),
        "{log}"
    );
    // a mount point is mounted once
    l.refused(json!({"op":"mount","spec":nfs("nas.lan","/export/vm"),"target":t}));
    assert_eq!(l.log().lines().count(), 1);
    // CIFS: the password is in the environment, not on the command line
    let c = l.p("mnt/cifs/c1");
    let r = l.ask(json!({"op":"mount","spec":{"fs":"cifs","server":"10.0.0.5","share":"vm","username":"svc","password":"s3cret","domain":"LAN","version":"3.0","read_only":true},"target":c}));
    assert_eq!(r.code, Code::Ok, "{r:?}");
    let log = l.log();
    let line = log.lines().last().unwrap();
    assert!(
        !line.contains("s3cret") && line.ends_with("PASSWD=set"),
        "{line}"
    );
    assert!(
        line.contains(
            "-t cifs -o nosuid,nodev,vers=3.0,ro,username=svc,domain=LAN -- //10.0.0.5/vm"
        ),
        "{line}"
    );
    // GlusterFS with a backup server
    let g = l.p("mnt/gl/g1");
    let r = l.ask(json!({"op":"mount","spec":{"fs":"glusterfs","server":"nas.lan","volume":"gv0","rdma":false,"backup_servers":["10.0.0.5"]},"target":g}));
    assert_eq!(r.code, Code::Ok, "{r:?}");
    // unmounted again; the directory goes
    let r = l.ask(json!({"op":"umount","target":t}));
    assert_eq!(r.code, Code::Ok, "{r:?}");
    assert!(!Path::new(&t).exists());
    l.refused(json!({"op":"umount","target":t}));
}

#[test]
fn mounts_the_policy_does_not_name_never_reach_the_mount_tool() {
    let l = lab();
    let ok = l.p("mnt/x");
    // a server that is not listed, in every spelling an option or a second source could hide in
    for srv in [
        "evil.example",
        "nas.lan,ro",
        "-o",
        "nas.lan:/x",
        "nas.lan/../x",
        "",
        "NAS.LAN.evil",
        " nas.lan",
    ] {
        l.refused(json!({"op":"mount","spec":nfs(srv,"/e"),"target":ok}));
    }
    // exports and shares with option or traversal characters
    for ex in ["/e,suid", "/e/../../etc", "-o", "", "/e x", "/e\nx", "/e;x"] {
        l.refused(json!({"op":"mount","spec":nfs("nas.lan",ex),"target":ok}));
    }
    // CIFS account names that end an option; secrets with a NUL or a line break
    for u in ["a,uid=0", "a b", "a\u{0}b"] {
        l.refused(json!({"op":"mount","spec":{"fs":"cifs","server":"nas.lan","share":"s","username":u,"password":null,"domain":null,"version":"3.0","read_only":false},"target":ok}));
    }
    for pw in ["a\u{0}b", "a\nb"] {
        l.refused(json!({"op":"mount","spec":{"fs":"cifs","server":"nas.lan","share":"s","username":"u","password":pw,"domain":null,"version":"3.0","read_only":false},"target":ok}));
    }
    // a free-form option, an unknown file system
    l.refused(json!({"op":"mount","spec":{"fs":"nfs","server":"nas.lan","export":"/e","version":null,"options":"suid"},"target":ok}));
    l.refused(
        json!({"op":"mount","spec":{"fs":"ext4","server":"nas.lan","export":"/e"},"target":ok}),
    );
    // a backup server that is not listed
    l.refused(json!({"op":"mount","spec":{"fs":"glusterfs","server":"nas.lan","volume":"v","rdma":false,"backup_servers":["evil.example"]},"target":ok}));
    assert_eq!(l.log(), "", "the mount tool must not have run");
    assert!(!Path::new(&ok).exists());
}

#[test]
fn a_mount_goes_only_where_the_policy_and_the_directories_allow() {
    let l = lab();
    let sp = nfs("nas.lan", "/e");
    // outside the roots, the root itself, relative, dot-dot, the system
    for t in [
        l.p("outside/m"),
        l.p("mnt"),
        "mnt/x".into(),
        l.p("mnt/../outside/m"),
        "/etc".into(),
        "/".into(),
        "/var/lib/horcrux/vms/x".into(),
    ] {
        l.refused(json!({"op":"mount","spec":sp,"target":t}));
    }
    // over a directory with something in it (the mount would hide it), over a link, below a link
    std::fs::create_dir_all(l.root.join("mnt/full")).unwrap();
    std::fs::write(l.root.join("mnt/full/f"), "x").unwrap();
    l.refused(json!({"op":"mount","spec":sp,"target":l.p("mnt/full")}));
    symlink(l.root.join("outside"), l.root.join("mnt/ln")).unwrap();
    l.refused(json!({"op":"mount","spec":sp,"target":l.p("mnt/ln")}));
    l.refused(json!({"op":"mount","spec":sp,"target":l.p("mnt/ln/m")}));
    // below a directory the API could rename things in
    std::fs::create_dir_all(l.root.join("mnt/open")).unwrap();
    std::fs::set_permissions(
        l.root.join("mnt/open"),
        std::fs::Permissions::from_mode(0o777),
    )
    .unwrap();
    l.refused(json!({"op":"mount","spec":sp,"target":l.p("mnt/open/m")}));
    assert_eq!(l.log(), "");
    assert!(!l.root.join("outside/m").exists());
}

#[test]
fn only_network_mounts_below_the_roots_that_no_vm_uses_are_unmounted() {
    let l = lab();
    let t = l.p("mnt/n/a");
    assert_eq!(
        l.ask(json!({"op":"mount","spec":nfs("nas.lan","/e"),"target":t}))
            .code,
        Code::Ok
    );
    // something else mounted below the root (not a network file system) and the system's mounts
    std::fs::create_dir_all(l.root.join("mnt/other")).unwrap();
    let mut m = std::fs::read_to_string(l.root.join("mounts")).unwrap();
    m.push_str(&format!("/dev/sdz1 {} ext4 rw 0 0\n", l.p("mnt/other")));
    m.push_str("/dev/sda1 /var rw ext4 0 0\n");
    std::fs::write(l.root.join("mounts"), m).unwrap();
    l.refused(json!({"op":"umount","target":l.p("mnt/other")}));
    l.refused(json!({"op":"umount","target":"/var"}));
    l.refused(json!({"op":"umount","target":l.p("mnt")}));
    l.refused(json!({"op":"umount","target":l.p("mnt/n")}));
    // a running VM holds a disk below it
    l.ledger("vm-9", &format!("{t}/disk.qcow2"));
    let r = l.refused(json!({"op":"umount","target":t}));
    assert!(r.message.contains("running VM"), "{}", r.message);
    assert!(!l.log().contains("umount"));
}
