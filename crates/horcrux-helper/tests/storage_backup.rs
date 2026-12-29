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
    for s in ["", "vms", "iso", "sidecars", "ctl", "outside", "backups"] {
        std::fs::create_dir_all(root.join(s)).unwrap();
        closed(&root.join(s));
    }
    std::env::set_var("HORCRUX_VM_SIDECARS", root.join("sidecars"));
    let mut p = Policy::builtin();
    p.rw_roots = vec![root.join("vms")];
    p.backup_roots = vec![root.join("backups")];
    p.ro_roots = vec![root.join("iso")];
    p.sidecar_dir = root.join("sidecars");
    p.socket = root.join("ctl/helper.sock");
    p.callers = vec![me()];
    p.untrusted = vec![4_242_424];
    let mut ctx = Ctx::new(p);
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
    fn ok(&self, op: serde_json::Value) {
        let r = self.ask(op.clone());
        assert_eq!(r.code, Code::Ok, "{op}: {r:?}");
    }
    fn names(&self, rel: &str) -> Vec<String> {
        let mut v: Vec<String> = std::fs::read_dir(self.root.join(rel))
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().to_string())
            .collect();
        v.sort();
        v
    }
}

fn py_archive(path: &Path, members: &str) {
    let code = format!(
        "import tarfile,io\nt=tarfile.open({:?},'w')\n{members}\nt.close()\n",
        path.display().to_string()
    );
    let s = std::process::Command::new("python3")
        .arg("-I")
        .arg("-c")
        .arg(code)
        .status()
        .unwrap();
    assert!(s.success());
}

#[test]
fn archives_are_packed_and_unpacked_below_the_backup_roots_through_scratch_directories() {
    let l = lab();
    for (comp, ext) in [("none", "tar"), ("gzip", "tar.gz")] {
        let st = l.p(&format!("backups/.stage-{comp}"));
        l.ok(json!({"op":"backup_scratch","path":st}));
        std::fs::write(Path::new(&st).join("horcrux-backup.json"), "{}").unwrap();
        std::fs::write(Path::new(&st).join("disk-0.qcow2"), vec![9u8; 100_000]).unwrap();
        let out = l.p(&format!("backups/vm-1.{ext}"));
        l.ok(json!({"op":"backup_pack","staging":st,"names":["horcrux-backup.json","disk-0.qcow2"],"out":out,"compression":comp,"token":"job-1"}));
        assert!(Path::new(&out).is_file());
        assert!(!Path::new(&format!("{out}.partial")).exists());
        // never over an existing archive
        l.refused(json!({"op":"backup_pack","staging":st,"names":["disk-0.qcow2"],"out":out,"compression":comp,"token":null}));
        let un = l.p(&format!("backups/.unpack-{comp}"));
        l.ok(json!({"op":"backup_scratch","path":un}));
        l.ok(
            json!({"op":"backup_unpack","archive":out,"target":un,"compression":comp,"token":null}),
        );
        assert_eq!(
            std::fs::read(Path::new(&un).join("disk-0.qcow2")).unwrap(),
            vec![9u8; 100_000]
        );
        // a second unpack into the now-full directory is refused
        l.refused(
            json!({"op":"backup_unpack","archive":out,"target":un,"compression":comp,"token":null}),
        );
        l.ok(json!({"op":"backup_scratch_remove","path":un}));
        l.ok(json!({"op":"backup_scratch_remove","path":st}));
        assert!(!Path::new(&un).exists());
        l.ok(json!({"op":"backup_delete","path":out}));
        assert!(!Path::new(&out).exists());
    }
    assert!(l.names("backups").is_empty());
}

#[test]
fn nothing_is_written_or_removed_outside_the_backup_roots_or_through_links() {
    let l = lab();
    std::fs::write(l.root.join("outside/precious"), "keep").unwrap();
    std::fs::write(l.root.join("vms/disk.qcow2"), "vm").unwrap();
    for p in [
        "backups/.evil",
        "backups/x/.stage-1",
        "outside/.stage-1",
        "backups/.stage-1/../.stage-2",
        ".stage-1",
        "backups",
    ] {
        let path = if p.starts_with('.') {
            p.to_string()
        } else {
            l.p(p)
        };
        l.refused(json!({"op":"backup_scratch","path":path}));
    }
    // scratch removal and archive removal: only what is theirs
    l.refused(json!({"op":"backup_scratch_remove","path":l.p("outside")}));
    l.refused(json!({"op":"backup_delete","path":l.p("outside/precious")}));
    l.refused(json!({"op":"backup_delete","path":l.p("vms/disk.qcow2")}));
    l.refused(json!({"op":"backup_delete","path":l.p("backups")}));
    std::fs::create_dir(l.root.join("backups/dir")).unwrap();
    l.refused(json!({"op":"backup_delete","path":l.p("backups/dir")}));
    symlink(
        l.root.join("outside/precious"),
        l.root.join("backups/ln.tar"),
    )
    .unwrap();
    l.refused(json!({"op":"backup_delete","path":l.p("backups/ln.tar")}));
    assert!(l.root.join("outside/precious").exists());
    // a pack: staging that is not a scratch directory, links in the staging directory, outputs outside the roots
    let st = l.p("backups/.stage-9");
    l.ok(json!({"op":"backup_scratch","path":st}));
    std::fs::write(Path::new(&st).join("a"), "x").unwrap();
    symlink("/etc/passwd", Path::new(&st).join("pw")).unwrap();
    for (staging, names, out) in [
        (l.p("outside"), json!(["precious"]), l.p("backups/o1.tar")),
        (st.clone(), json!(["pw"]), l.p("backups/o2.tar")),
        (st.clone(), json!(["a"]), l.p("outside/o3.tar")),
        (st.clone(), json!(["a"]), l.p("vms/o4.tar")),
        (st.clone(), json!(["a"]), l.p("backups/nodir/o5.tar")),
        (
            st.clone(),
            json!(["../outside/precious"]),
            l.p("backups/o6.tar"),
        ),
        (st.clone(), json!(["-T"]), l.p("backups/o7.tar")),
        (st.clone(), json!([]), l.p("backups/o8.tar")),
    ] {
        l.refused(json!({"op":"backup_pack","staging":staging,"names":names,"out":out,"compression":"none","token":null}));
    }
    assert_eq!(l.names("backups"), [".stage-9", "dir", "ln.tar"]);
    assert_eq!(l.names("outside"), ["precious"]);
    // a free-form compressor or extra field
    l.refused(json!({"op":"backup_pack","staging":st,"names":["a"],"out":l.p("backups/o9.tar"),"compression":"xz -9 --evil","token":null}));
    l.refused(json!({"op":"backup_pack","staging":st,"names":["a"],"out":l.p("backups/o9.tar"),"compression":"none","token":null,"tar_args":["--to-command=sh"]}));
    // an archive that is a link, or outside the roots
    let un = l.p("backups/.unpack-9");
    l.ok(json!({"op":"backup_scratch","path":un}));
    for a in [
        l.p("backups/ln.tar"),
        l.p("outside/precious"),
        l.p("backups/dir"),
    ] {
        l.refused(
            json!({"op":"backup_unpack","archive":a,"target":un,"compression":"none","token":null}),
        );
    }
    assert!(l.names("backups/.unpack-9").is_empty());
}

#[test]
fn an_archive_cannot_write_outside_its_target_or_leave_anything_but_plain_files() {
    let l = lab();
    let abs_target = l.root.join("outside/abs-escape.txt");
    let evil = l.root.join("backups/evil.tar");
    py_archive(
        &evil,
        &format!(
            "def add(n,data=b'x'):\n i=tarfile.TarInfo(n); i.size=len(data); t.addfile(i,io.BytesIO(data))\nadd('ok.txt')\nadd('../escape.txt')\nadd({:?})\ni=tarfile.TarInfo('link'); i.type=tarfile.SYMTYPE; i.linkname={:?}; t.addfile(i)\nadd('link/pwned.txt')\nadd('sub/inner.txt')",
            abs_target.display().to_string(),
            l.root.join("outside").display().to_string()
        ),
    );
    let un = l.p("backups/.unpack-e");
    l.ok(json!({"op":"backup_scratch","path":un}));
    let r = l.refused(json!({"op":"backup_unpack","archive":evil.display().to_string(),"target":un,"compression":"none","token":null}));
    assert!(r.message.contains("not a plain file"), "{}", r.message);
    assert!(
        l.names("backups/.unpack-e").is_empty(),
        "the unpack left {:?}",
        l.names("backups/.unpack-e")
    );
    assert!(!l.root.join("backups/escape.txt").exists());
    assert!(!l.root.join("escape.txt").exists());
    assert!(!abs_target.exists());
    assert_eq!(l.names("outside"), Vec::<String>::new());
    // the tree restore reads the listing first and refuses `..`, absolute names and links that point out
    let dest = l.p("vms/restore");
    std::fs::create_dir(&dest).unwrap();
    closed(Path::new(&dest));
    let r = l.refused(json!({"op":"backup_restore_tree","archive":evil.display().to_string(),"target":dest,"compression":"none","token":null}));
    assert!(r.message.contains("leaves the target"), "{}", r.message);
    assert!(l.names("vms/restore").is_empty());
    assert!(!l.root.join("vms/escape.txt").exists());
    // a clean tree is restored; into a directory a running VM holds a disk in, it is not
    let good = l.root.join("backups/good.tar");
    py_archive(&good, "def add(n,data=b'x'):\n i=tarfile.TarInfo(n); i.size=len(data); t.addfile(i,io.BytesIO(data))\nadd('a/b.txt')\nadd('c.txt')");
    l.ledger("vm-7", &l.p("vms/restore/disk.qcow2"));
    let r = l.refused(json!({"op":"backup_restore_tree","archive":good.display().to_string(),"target":dest,"compression":"none","token":null}));
    assert!(r.message.contains("running VM"), "{}", r.message);
    std::fs::remove_dir_all(l.root.join("sidecars/.isolation")).unwrap();
    l.ok(json!({"op":"backup_restore_tree","archive":good.display().to_string(),"target":dest,"compression":"none","token":null}));
    assert!(l.root.join("vms/restore/a/b.txt").is_file());
    // outside the write roots, or over a directory open to the API
    l.refused(json!({"op":"backup_restore_tree","archive":good.display().to_string(),"target":l.p("outside"),"compression":"none","token":null}));
    std::fs::create_dir(l.root.join("vms/open")).unwrap();
    std::fs::set_permissions(
        l.root.join("vms/open"),
        std::fs::Permissions::from_mode(0o777),
    )
    .unwrap();
    l.refused(json!({"op":"backup_restore_tree","archive":good.display().to_string(),"target":l.p("vms/open"),"compression":"none","token":null}));
    assert!(l.names("vms/open").is_empty());
}

#[test]
fn a_vm_disk_is_copied_only_from_the_write_roots_into_a_scratch_directory() {
    let l = lab();
    let q = std::process::Command::new("qemu-img")
        .args(["create", "-q", "-f", "qcow2"])
        .arg(l.root.join("vms/d.qcow2"))
        .arg("1M")
        .status();
    if !q.map(|s| s.success()).unwrap_or(false) {
        eprintln!("qemu-img not installed: skipping");
        return;
    }
    let st = l.p("backups/.stage-d");
    l.ok(json!({"op":"backup_scratch","path":st}));
    let dst = format!("{st}/disk-0.qcow2");
    l.ok(json!({"op":"disk_export","src":l.p("vms/d.qcow2"),"dst":dst,"force_share":false}));
    l.ok(json!({"op":"disk_check","path":dst}));
    l.refused(json!({"op":"disk_export","src":l.p("vms/d.qcow2"),"dst":dst,"force_share":false}));
    std::fs::write(l.root.join("outside/secret"), "s").unwrap();
    for (src, d) in [
        (l.p("outside/secret"), format!("{st}/x.qcow2")),
        ("/etc/shadow".to_string(), format!("{st}/x.qcow2")),
        (l.p("vms/d.qcow2"), l.p("outside/x.qcow2")),
        (l.p("vms/d.qcow2"), l.p("vms/x.qcow2")),
        (l.p("vms/d.qcow2"), l.p("backups/x.qcow2")),
    ] {
        l.refused(json!({"op":"disk_export","src":src,"dst":d,"force_share":false}));
    }
    l.refused(json!({"op":"disk_check","path":l.p("outside/secret")}));
    assert_eq!(l.names("outside"), ["secret"]);
    assert_eq!(l.names("vms"), ["d.qcow2"]);
}
