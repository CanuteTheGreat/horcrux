//! A taken-over horcrux-api asks the helper's image operations for what it must refuse (real `qemu-img`; a stand-in ISO writer).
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
    // a stand-in ISO writer: records what was staged (the file names and sizes) into the output
    let iso = root.join("genisoimage");
    std::fs::write(
        &iso,
        "#!/bin/sh\nout=; while [ $# -gt 1 ]; do [ \"$1\" = -output ] && out=$2; shift; done\ndir=$1\nfor f in \"$dir\"/*; do s=$(wc -c < \"$f\"); [ -n \"$s\" ] || { echo 'fake genisoimage: wc could not be started' >&2; exit 99; }; echo \"${f##*/} $s\"; done > \"$out\"\n",
    )
    .unwrap();
    std::fs::set_permissions(&iso, std::fs::Permissions::from_mode(0o755)).unwrap();
    ctx.store.iso_tools = vec![iso.display().to_string()];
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

#[test]
fn images_are_created_grown_converted_and_deleted_below_the_write_roots_only() {
    let l = lab();
    let a = l.p("vms/a.qcow2");
    let r = l.ask(json!({"op":"image_create","path":a,"format":"qcow2","size_bytes":16777216,"backing":null,"backing_format":null,"vm_id":"vm-3"}));
    assert_eq!(r.code, Code::Ok, "{r:?}");
    assert!(Path::new(&a).is_file());
    let r = l.ask(json!({"op":"image_info","path":a}));
    assert_eq!(r.code, Code::Ok, "{r:?}");
    assert!(r.data["text"]
        .as_str()
        .unwrap()
        .contains("\"virtual-size\": 16777216"));
    // grown, never shrunk
    let r = l.ask(json!({"op":"image_resize","path":a,"format":"qcow2","size_bytes":33554432}));
    assert_eq!(r.code, Code::Ok, "{r:?}");
    let r = l.refused(json!({"op":"image_resize","path":a,"format":"qcow2","size_bytes":8388608}));
    assert!(r.message.contains("only grown"), "{}", r.message);
    // a linked clone and a converted copy
    let b = l.p("vms/b.qcow2");
    let r = l.ask(json!({"op":"image_create","path":b,"format":"qcow2","size_bytes":33554432,"backing":a,"backing_format":"qcow2","vm_id":null}));
    assert_eq!(r.code, Code::Ok, "{r:?}");
    let c = l.p("vms/c.qcow2");
    let r = l.ask(json!({"op":"image_convert","src":a,"dst":c,"format":"qcow2","vm_id":"vm-4"}));
    assert_eq!(r.code, Code::Ok, "{r:?}");
    let d = l.p("vms/d.qcow2");
    let r = l.ask(json!({"op":"image_copy","src":a,"dst":d,"vm_id":null}));
    assert_eq!(r.code, Code::Ok, "{r:?}");
    assert_eq!(
        std::fs::metadata(&d).unwrap().permissions().mode() & 0o777,
        0o600
    );
    // the owner records say who each was made for
    let own = l.root.join("sidecars/.isolation/disk-owners");
    let mut who: Vec<String> = std::fs::read_dir(&own)
        .unwrap()
        .map(|e| std::fs::read_to_string(e.unwrap().path()).unwrap())
        .collect();
    who.sort();
    assert_eq!(who, ["vm-3", "vm-4"]);
    // delete (and the owner record goes with it)
    for f in [&a, &b, &c, &d] {
        let r = l.ask(json!({"op":"image_delete","path":f}));
        assert_eq!(r.code, Code::Ok, "{f}: {r:?}");
        assert!(!Path::new(f).exists());
    }
    assert!(std::fs::read_dir(&own).unwrap().next().is_none());
}

#[test]
fn paths_outside_the_roots_links_and_open_directories_are_refused() {
    let l = lab();
    let new = |p: &str| json!({"op":"image_create","path":p,"format":"qcow2","size_bytes":1048576,"backing":null,"backing_format":null,"vm_id":null});
    for p in [
        "/etc/horcrux-evil.qcow2".to_string(),
        "/tmp/x.qcow2".to_string(),
        l.p("outside/x.qcow2"),
        l.p("iso/x.qcow2"), // a read root is not a write root
        l.p("vms/../outside/x.qcow2"),
        l.p("vms/sub/../x"),
        "relative.qcow2".to_string(),
    ] {
        l.refused(new(&p));
    }
    // an existing file is never overwritten
    std::fs::write(l.root.join("vms/keep"), b"keep").unwrap();
    l.refused(new(&l.p("vms/keep")));
    assert_eq!(std::fs::read(l.root.join("vms/keep")).unwrap(), b"keep");
    // a link, inside or out
    symlink("/etc/passwd", l.root.join("vms/link")).unwrap();
    l.refused(new(&l.p("vms/link")));
    l.refused(json!({"op":"image_delete","path":l.p("vms/link")}));
    l.refused(
        json!({"op":"image_resize","path":l.p("vms/link"),"format":"raw","size_bytes":1048576}),
    );
    // a directory the API could swap things in
    std::fs::create_dir(l.root.join("vms/open")).unwrap();
    std::fs::set_permissions(
        l.root.join("vms/open"),
        std::fs::Permissions::from_mode(0o777),
    )
    .unwrap();
    l.refused(new(&l.p("vms/open/x.qcow2")));
    // reads and deletes of what is not an image of Horcrux's
    for p in ["/etc/passwd", "/var/lib", "/dev/sda"] {
        l.refused(json!({"op":"image_delete","path":p}));
        l.refused(json!({"op":"image_info","path":p}));
        l.refused(json!({"op":"image_resize","path":p,"format":"raw","size_bytes":1048576}));
    }
    l.refused(json!({"op":"image_convert","src":"/etc/passwd","dst":l.p("vms/p.qcow2"),"format":"raw","vm_id":null}));
    l.refused(json!({"op":"image_copy","src":"/etc/shadow","dst":l.p("vms/p"),"vm_id":null}));
    // a backing file outside the roots (it would be read by qemu as the VM's account)
    l.refused(json!({"op":"image_create","path":l.p("vms/bk.qcow2"),"format":"qcow2","size_bytes":1048576,"backing":"/etc/passwd","backing_format":"raw","vm_id":null}));
    assert!(!l.root.join("vms/bk.qcow2").exists());
    // sizes and fields
    for sz in [0u64, 100, 1000, 1 << 61] {
        l.refused(new_sized(&l.p("vms/s.qcow2"), sz));
    }
    l.refused(json!({"op":"image_create","path":l.p("vms/e.qcow2"),"format":"vmdk","size_bytes":1048576,"backing":null,"backing_format":null,"vm_id":null}));
    l.refused(json!({"op":"image_create","path":l.p("vms/e.qcow2"),"format":"raw","size_bytes":1048576,"backing":null,"backing_format":null,"vm_id":null,"args":["-o","backing_file=/etc/passwd"]}));
    assert!(!l.root.join("vms/e.qcow2").exists());
}

fn new_sized(p: &str, sz: u64) -> serde_json::Value {
    json!({"op":"image_create","path":p,"format":"raw","size_bytes":sz,"backing":null,"backing_format":null,"vm_id":null})
}

#[test]
fn an_image_a_running_vm_holds_is_not_resized_or_deleted() {
    let l = lab();
    let a = l.p("vms/held.qcow2");
    let r = l.ask(json!({"op":"image_create","path":a,"format":"qcow2","size_bytes":1048576,"backing":null,"backing_format":null,"vm_id":"vm-8"}));
    assert_eq!(r.code, Code::Ok, "{r:?}");
    l.ledger("vm-8", &a);
    let r = l.refused(json!({"op":"image_delete","path":a}));
    assert!(r.message.contains("running VM"), "{}", r.message);
    l.refused(json!({"op":"image_resize","path":a,"format":"qcow2","size_bytes":2097152}));
    assert!(Path::new(&a).exists());
}

#[test]
fn the_cloud_init_seed_is_built_from_files_the_helper_stages_and_removes() {
    let l = lab();
    let iso = l.p("vms/seed.iso");
    let r = l.ask(json!({"op":"cloud_init_iso","path":iso,"user_data":"#cloud-config\nhostname: x\n","meta_data":"{}\n","network_config":"version: 2\n","vm_id":"vm-5"}));
    assert_eq!(r.code, Code::Ok, "{r:?}");
    let seed = std::fs::read_to_string(&iso).unwrap();
    assert_eq!(
        seed.lines().collect::<Vec<_>>(),
        ["meta-data 3", "network-config 11", "user-data 26"]
    );
    // the staging directory is gone
    let left: Vec<_> = std::fs::read_dir(l.root.join("vms"))
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().to_string())
        .collect();
    assert_eq!(left, ["seed.iso"], "{left:?}");
    // outside the roots, over an existing file, too long, NUL
    l.refused(json!({"op":"cloud_init_iso","path":"/etc/seed.iso","user_data":"a","meta_data":"b","network_config":null,"vm_id":null}));
    l.refused(json!({"op":"cloud_init_iso","path":iso,"user_data":"a","meta_data":"b","network_config":null,"vm_id":null}));
    let big = "x".repeat(24 * 1024 + 1);
    l.refused(json!({"op":"cloud_init_iso","path":l.p("vms/big.iso"),"user_data":big,"meta_data":"b","network_config":null,"vm_id":null}));
    l.refused(json!({"op":"cloud_init_iso","path":l.p("vms/nul.iso"),"user_data":"a\u{0}b","meta_data":"b","network_config":null,"vm_id":null}));
    let big = "y".repeat(24 * 1024);
    l.refused(json!({"op":"cloud_init_iso","path":l.p("vms/big2.iso"),"user_data":big,"meta_data":big,"network_config":big,"vm_id":null}));
}

#[test]
fn the_answers_disc_holds_one_named_file_below_a_write_root_and_nothing_else() {
    let l = lab();
    let iso = l.p("vms/answers.iso");
    let r = l.ask(json!({"op":"answers_iso","path":iso,"file_name":"autounattend.xml","content":"<xml/>\n","vm_id":"vm-6"}));
    assert_eq!(r.code, Code::Ok, "{r:?}");
    let disc = std::fs::read_to_string(&iso).unwrap();
    assert_eq!(disc.lines().collect::<Vec<_>>(), ["autounattend.xml 7"]);
    let left: Vec<_> = std::fs::read_dir(l.root.join("vms"))
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().to_string())
        .collect();
    assert_eq!(
        left,
        ["answers.iso"],
        "the staging directory is gone: {left:?}"
    );
    // outside the roots, over an existing file
    l.refused(json!({"op":"answers_iso","path":"/etc/answers.iso","file_name":"a.xml","content":"x","vm_id":null}));
    l.refused(
        json!({"op":"answers_iso","path":iso,"file_name":"a.xml","content":"x","vm_id":null}),
    );
    // a file name that is a path or an option, a NUL, too long
    for name in [
        "../x",
        ".hidden",
        "a/b",
        "-o",
        "",
        "a b",
        "a\u{0}b",
        &"n".repeat(65),
    ] {
        let v = json!({"op":"answers_iso","path":l.p("vms/bad.iso"),"file_name":name,"content":"x","vm_id":null});
        assert!(
            serde_json::from_value::<horcrux_helper::proto::Op>(v).is_err(),
            "{name:?}"
        );
    }
    l.refused(json!({"op":"answers_iso","path":l.p("vms/nul.iso"),"file_name":"a.xml","content":"a\u{0}b","vm_id":null}));
    l.refused(json!({"op":"answers_iso","path":l.p("vms/big.iso"),"file_name":"a.xml","content":"x".repeat(24 * 1024 + 1),"vm_id":null}));
    assert!(!l.root.join("vms/bad.iso").exists() && !l.root.join("vms/big.iso").exists());
}

#[test]
fn a_snapshot_is_made_converted_out_deleted_and_never_applied_and_deleted_at_once() {
    let l = lab();
    let a = l.p("vms/s.qcow2");
    let r = l.ask(json!({"op":"image_create","path":a,"format":"qcow2","size_bytes":4194304,"backing":null,"backing_format":null,"vm_id":null}));
    assert_eq!(r.code, Code::Ok, "{r:?}");
    let r = l.ask(json!({"op":"image_snapshot","path":a,"snap":"s1","apply":false}));
    assert_eq!(r.code, Code::Ok, "{r:?}");
    // a flat copy of the snapshot, not of the live image
    let c = l.p("vms/s-copy.qcow2");
    let r = l.ask(json!({"op":"image_convert","src":a,"dst":c,"format":"qcow2","vm_id":"vm-9","src_format":"qcow2","from_snapshot":"s1"}));
    assert_eq!(r.code, Code::Ok, "{r:?}");
    assert!(Path::new(&c).is_file());
    // apply and delete in one call is meaningless: refused
    let r =
        l.refused(json!({"op":"image_snapshot","path":a,"snap":"s1","apply":true,"delete":true}));
    assert!(!r.message.is_empty());
    let r = l.ask(json!({"op":"image_snapshot","path":a,"snap":"s1","apply":false,"delete":true}));
    assert_eq!(r.code, Code::Ok, "{r:?}");
    // gone now
    let r = l.ask(json!({"op":"image_snapshot","path":a,"snap":"s1","apply":false,"delete":true}));
    assert_ne!(r.code, Code::Ok, "{r:?}");
}

#[test]
fn a_seed_in_a_folder_that_does_not_exist_yet_makes_the_folder_even_for_requests_at_once() {
    let l = lab();
    // a fresh data directory: no cloudinit/ yet (run 70944 answered 500 "<folder>/.cidata-...: No such file or directory")
    let dir = l.p("vms/data/cloudinit");
    assert!(!std::path::Path::new(&dir).exists());
    let sock = l.sock.clone();
    let hs: Vec<_> = (0..8)
        .map(|i| {
            let (sock, dir) = (sock.clone(), dir.clone());
            std::thread::spawn(move || {
                let body = json!({"v":1,"id":i,"call":{"op":"cloud_init_iso","path":format!("{dir}/cloudinit-vm-{i}.iso"),"user_data":"#cloud-config\n","meta_data":"{}\n","network_config":null,"vm_id":null}}).to_string();
                let mut s = UnixStream::connect(&sock).unwrap();
                s.set_read_timeout(Some(Duration::from_secs(30))).unwrap();
                let mut f = (body.len() as u32).to_be_bytes().to_vec();
                f.extend_from_slice(body.as_bytes());
                s.write_all(&f).unwrap();
                let mut h = [0u8; 4];
                s.read_exact(&mut h).unwrap();
                let mut b = vec![0u8; u32::from_be_bytes(h) as usize];
                s.read_exact(&mut b).unwrap();
                serde_json::from_slice::<Reply>(&b).unwrap()
            })
        })
        .collect();
    for (i, h) in hs.into_iter().enumerate() {
        let r = h.join().unwrap();
        assert_eq!(r.code, Code::Ok, "request {i}: {r:?}");
        assert!(std::path::Path::new(&format!("{dir}/cloudinit-vm-{i}.iso")).is_file());
    }
    // no staging directory is left behind
    let left: Vec<_> = std::fs::read_dir(&dir)
        .unwrap()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with(".cidata-"))
        .collect();
    assert!(left.is_empty(), "{left:?}");
    // the folder is made only below a write root, and never through a link or a ".."
    let outside = l.p("outside/new/x.iso");
    l.refused(json!({"op":"cloud_init_iso","path":outside,"user_data":"a","meta_data":"b","network_config":null,"vm_id":null}));
    assert!(!std::path::Path::new(&l.p("outside/new")).exists());
    l.refused(json!({"op":"cloud_init_iso","path":l.p("vms/../outside/new2/x.iso"),"user_data":"a","meta_data":"b","network_config":null,"vm_id":null}));
    assert!(!std::path::Path::new(&l.p("outside/new2")).exists());
    std::os::unix::fs::symlink(l.p("outside"), l.p("vms/link")).unwrap();
    l.refused(json!({"op":"cloud_init_iso","path":l.p("vms/link/new3/x.iso"),"user_data":"a","meta_data":"b","network_config":null,"vm_id":null}));
    assert!(!std::path::Path::new(&l.p("outside/new3")).exists());
}

/// Every frame the daemon sends for one request, up to and including the answer.
fn frames(l: &Lab, op: serde_json::Value) -> Vec<Reply> {
    let mut s = UnixStream::connect(&l.sock).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(60))).unwrap();
    let body = json!({"v":1,"id":7,"call":op}).to_string();
    let mut f = (body.len() as u32).to_be_bytes().to_vec();
    f.extend_from_slice(body.as_bytes());
    s.write_all(&f).unwrap();
    let mut all = Vec::new();
    loop {
        let mut h = [0u8; 4];
        s.read_exact(&mut h).unwrap();
        let mut b = vec![0u8; u32::from_be_bytes(h) as usize];
        s.read_exact(&mut b).unwrap();
        let r: Reply = serde_json::from_slice(&b).unwrap();
        let last = r.code != Code::Progress;
        all.push(r);
        if last {
            return all;
        }
    }
}

#[test]
fn a_conversion_streams_its_percentage_only_to_a_client_that_asks() {
    let l = lab();
    let a = l.p("vms/p.qcow2");
    let r = l.ask(json!({"op":"image_create","path":a,"format":"qcow2","size_bytes":67108864,"backing":null,"backing_format":null,"vm_id":null}));
    assert_eq!(r.code, Code::Ok, "{r:?}");
    // asked: progress frames (0..=100, never backwards) and then the answer
    let got = frames(
        &l,
        json!({"op":"image_convert","src":a,"dst":l.p("vms/p1.qcow2"),"format":"qcow2","vm_id":null,"progress":true}),
    );
    let (answer, interim) = got.split_last().unwrap();
    assert_eq!(answer.code, Code::Ok, "{answer:?}");
    assert!(!interim.is_empty(), "no progress frame: {got:?}");
    let pct: Vec<f64> = interim
        .iter()
        .map(|r| {
            assert_eq!(r.id, 7);
            r.data["percent"].as_f64().unwrap()
        })
        .collect();
    assert!(pct.iter().all(|p| (0.0..=100.0).contains(p)), "{pct:?}");
    assert!(pct.windows(2).all(|w| w[0] <= w[1]), "{pct:?}");
    // not asked: the one answer, as before
    let got = frames(
        &l,
        json!({"op":"image_convert","src":a,"dst":l.p("vms/p2.qcow2"),"format":"qcow2","vm_id":null}),
    );
    assert_eq!(got.len(), 1, "{got:?}");
    assert_eq!(got[0].code, Code::Ok);
}
