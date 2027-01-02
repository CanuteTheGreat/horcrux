//! A taken-over horcrux-api talks to the helper: everything the helper must refuse, over a real Unix socket.
//!
//! Runs as any user (the refusals all come before anything needs root). The "API" is this test process; the policy treats a
//! made-up uid as the untrusted account where a test needs a directory that is *not* open to it, and this process's own uid where
//! it needs one that *is*.
use horcrux_helper::ops::Ctx;
use horcrux_helper::policy::Policy;
use horcrux_helper::proto::{Code, Reply, MAX_FRAME};
use horcrux_helper::server;
use std::io::{Read, Write};
use std::os::unix::fs::{symlink, PermissionsExt};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// `HORCRUX_VM_SIDECARS` is process-wide: tests that set it run one at a time.
static ENV: Mutex<()> = Mutex::new(());

struct Lab {
    _d: tempfile::TempDir,
    root: PathBuf,
    sock: PathBuf,
}

fn me() -> u32 {
    nix::unistd::geteuid().as_raw()
}

fn closed(p: &Path) {
    std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o755)).unwrap();
}

fn lab_with(untrusted: Vec<u32>, callers: Vec<u32>) -> Lab {
    let d = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(d.path()).unwrap();
    for s in ["", "vms", "iso", "run", "ctl"] {
        std::fs::create_dir_all(root.join(s)).unwrap();
        closed(&root.join(s));
    }
    std::fs::write(root.join("vms/a.qcow2"), b"x").unwrap();
    let mut p = Policy::builtin();
    p.rw_roots = vec![root.join("vms")];
    p.ro_roots = vec![root.join("iso")];
    p.socket_roots = vec![root.join("vms")];
    p.run_dir = root.join("run");
    p.socket = root.join("ctl/helper.sock");
    p.qemu_binaries = vec!["/usr/bin/qemu-system-x86_64".into()];
    p.callers = callers;
    p.untrusted = untrusted;
    let mut ctx = Ctx::new(p);
    ctx.frame_timeout = Duration::from_millis(400);
    let ctx = Arc::new(ctx);
    let l = server::bind(&ctx).unwrap();
    let sock = ctx.policy.socket.clone();
    std::thread::spawn(move || {
        let _ = server::serve(l, ctx);
    });
    Lab { _d: d, root, sock }
}

fn lab() -> Lab {
    lab_with(vec![4_242_424], vec![me()])
}

fn connect(l: &Lab) -> UnixStream {
    let s = UnixStream::connect(&l.sock).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    s
}

fn frame(body: &[u8]) -> Vec<u8> {
    let mut v = (body.len() as u32).to_be_bytes().to_vec();
    v.extend_from_slice(body);
    v
}

fn read_reply(s: &mut UnixStream) -> Option<Reply> {
    let mut h = [0u8; 4];
    s.read_exact(&mut h).ok()?;
    let n = u32::from_be_bytes(h) as usize;
    let mut b = vec![0u8; n];
    s.read_exact(&mut b).ok()?;
    serde_json::from_slice(&b).ok()
}

fn ask(l: &Lab, v: serde_json::Value) -> Reply {
    let mut s = connect(l);
    s.write_all(&frame(v.to_string().as_bytes())).unwrap();
    read_reply(&mut s).expect("an answer")
}

fn call(op: serde_json::Value) -> serde_json::Value {
    serde_json::json!({"v":1,"id":9,"call":op})
}

fn still_alive(l: &Lab) {
    let r = ask(l, call(serde_json::json!({"op":"ping"})));
    assert_eq!(r.code, Code::Ok, "the helper stopped answering");
}

fn launch(l: &Lab, vm: &str, bin: &str, args: Vec<String>) -> Reply {
    ask(
        l,
        call(serde_json::json!({"op":"vm_launch","vm_id":vm,"binary":bin,"args":args})),
    )
}

fn disk_args(l: &Lab, vm: &str, disk: &str) -> Vec<String> {
    let r = l.root.display();
    [
        "-m",
        "256",
        "-drive",
        &format!("file={disk},format=raw"),
        "-pidfile",
        &format!("{r}/run/horcrux-vm-{vm}.pid"),
    ]
    .iter()
    .map(|s| s.to_string())
    .collect()
}

const QEMU: &str = "/usr/bin/qemu-system-x86_64";

#[test]
fn a_caller_that_is_not_the_api_is_denied() {
    let l = lab_with(vec![], vec![me() + 1]);
    let mut s = connect(&l);
    // Credentials alone suffice. A denied socket can already be closed before a write.
    let r = read_reply(&mut s).expect("a refusal");
    assert_eq!(r.code, Code::Denied);
}

#[test]
fn nothing_but_the_named_operations_exists() {
    let l = lab();
    for op in [
        serde_json::json!({"op":"run","argv":["id"]}),
        serde_json::json!({"op":"exec","cmd":"id"}),
        serde_json::json!({"op":"shell","script":"id"}),
        serde_json::json!({"op":"vm_launch_raw","argv":["/bin/sh"]}),
        serde_json::json!({"op":"ping","argv":["id"]}),
        serde_json::json!({"op":"vm_stop","vm_id":"a","term_grace_ms":1,"kill_grace_ms":1,"signal":9}),
        serde_json::json!({"op":"vm_release","vm_id":"../../etc/passwd"}),
        serde_json::json!({"op":"vm_release","vm_id":"a b"}),
        serde_json::json!({"op":"vm_release","vm_id":7}),
        serde_json::json!({"op":"vm_release"}),
        serde_json::json!({"op":null}),
        serde_json::json!({}),
        serde_json::json!("vm_release"),
    ] {
        let r = ask(&l, call(op.clone()));
        assert!(
            matches!(r.code, Code::Malformed | Code::Refused),
            "{op}: {r:?}"
        );
    }
    still_alive(&l);
}

#[test]
fn huge_cut_off_and_garbage_messages_do_not_hurt_it() {
    let l = lab();
    // announces more than allowed: refused from the header alone, the body is never read
    for n in [MAX_FRAME as u32 + 1, 1 << 24, u32::MAX, 0] {
        let mut s = connect(&l);
        s.write_all(&n.to_be_bytes()).unwrap();
        let r = read_reply(&mut s).expect("refusal");
        assert_eq!(r.code, Code::Malformed, "{n}");
    }
    // a megabyte of data right behind a small header
    let mut s = connect(&l);
    let mut big = (10u32).to_be_bytes().to_vec();
    big.extend(std::iter::repeat_n(b'A', 1_000_000));
    let _ = s.write_all(&big);
    let _ = read_reply(&mut s);
    // cut off inside the header, inside the body, and a peer that sends one byte and then waits
    for part in [
        vec![0u8, 0],
        frame(b"{\"v\":1,\"id\":1,\"call\":{\"op\":\"pi")[..12].to_vec(),
        vec![0u8],
    ] {
        let mut s = connect(&l);
        s.write_all(&part).unwrap();
        std::thread::sleep(Duration::from_millis(700));
        // the helper gave up on it: the connection is closed, no answer is owed
        let mut b = [0u8; 1];
        assert!(matches!(s.read(&mut b), Ok(0) | Err(_)));
    }
    // binary noise, valid length
    for body in [
        &b"\xff\xfe\x00\x01"[..],
        b"[]",
        b"null",
        b"{",
        &[0u8; 100][..],
        b"{\"v\":1}",
    ] {
        let mut s = connect(&l);
        s.write_all(&frame(body)).unwrap();
        let r = read_reply(&mut s).expect("refusal");
        assert_eq!(r.code, Code::Malformed);
    }
    still_alive(&l);
}

#[test]
fn a_flood_of_connections_does_not_stop_service() {
    let l = lab();
    let limit = server::MAX_CONNECTIONS - usize::from(me() != 0);
    let ping = frame(
        call(serde_json::json!({"op":"ping"}))
            .to_string()
            .as_bytes(),
    );
    let mut idle = Vec::new();
    for _ in 0..limit {
        let mut s = connect(&l);
        s.write_all(&ping).unwrap();
        assert_eq!(read_reply(&mut s).unwrap().code, Code::Ok);
        idle.push(s);
    }
    // Every worker is occupied. Observe rejection of the excess connections,
    // then free exactly one slot while the rest of the flood stays connected.
    for _ in 0..20 {
        assert_eq!(connect(&l).read(&mut [0]).unwrap(), 0);
    }
    let mut released = idle.pop().unwrap();
    released.shutdown(std::net::Shutdown::Write).unwrap();
    assert_eq!(released.read(&mut [0]).unwrap(), 0);
    still_alive(&l);
}

#[test]
fn a_disk_outside_the_allowed_roots_is_never_granted() {
    let l = lab();
    for disk in [
        "/etc/shadow",
        "/root/.ssh/id_ed25519",
        "/dev/sda",
        "/proc/self/mem",
        "/var/lib/horcrux/horcrux.db",
    ] {
        let r = launch(&l, "vm-1", QEMU, disk_args(&l, "vm-1", disk));
        assert!(matches!(r.code, Code::Refused), "{disk}: {r:?}");
    }
    // the allowed file itself passes the checks (and then fails later, as not root: never as 'refused')
    let ok = launch(
        &l,
        "vm-1",
        QEMU,
        disk_args(&l, "vm-1", &format!("{}/vms/a.qcow2", l.root.display())),
    );
    assert_ne!(ok.code, Code::Refused, "{ok:?}");
}

#[test]
fn symbolic_links_and_dotdot_are_refused() {
    let l = lab();
    symlink("/etc/shadow", l.root.join("vms/evil.img")).unwrap();
    symlink(&l.root, l.root.join("vms/loop")).unwrap();
    for disk in [
        format!("{}/vms/evil.img", l.root.display()),
        format!("{}/vms/loop/vms/a.qcow2", l.root.display()),
        format!("{}/vms/../../../../etc/shadow", l.root.display()),
        format!("{}/vms/./a.qcow2", l.root.display()),
    ] {
        let r = launch(&l, "vm-1", QEMU, disk_args(&l, "vm-1", &disk));
        assert_eq!(r.code, Code::Refused, "{disk}: {r:?}");
    }
}

#[test]
fn another_vms_runtime_files_and_disks_are_refused() {
    let _g = ENV.lock().unwrap_or_else(|e| e.into_inner());
    let l = lab();
    let state = tempfile::tempdir().unwrap();
    std::env::set_var("HORCRUX_VM_SIDECARS", state.path());
    // vm-2 is "running": a ledger that says it may write a.qcow2
    let gdir = state.path().join(".isolation/grants");
    std::fs::create_dir_all(&gdir).unwrap();
    let disk = format!("{}/vms/a.qcow2", l.root.display());
    std::fs::write(
        gdir.join("vm-2.json"),
        serde_json::json!({"uid":300001,"grants":[{"path":disk,"perm":"rw"}],"sockets":[]})
            .to_string(),
    )
    .unwrap();
    // vm-1 asks for vm-2's disk
    let r = launch(&l, "vm-1", QEMU, disk_args(&l, "vm-1", &disk));
    assert_eq!(r.code, Code::Refused, "{r:?}");
    assert!(r.message.contains("another VM"), "{}", r.message);
    // vm-1 asks for vm-2's pidfile
    let r = launch(&l, "vm-1", QEMU, disk_args(&l, "vm-2", &disk));
    assert_eq!(r.code, Code::Refused, "{r:?}");
    // stop, release, grant for VMs the helper never started
    for op in [
        serde_json::json!({"op":"vm_stop","vm_id":"vm-9","term_grace_ms":10,"kill_grace_ms":10}),
        serde_json::json!({"op":"vm_grant","vm_id":"vm-9","path":disk,"access":"rw"}),
        serde_json::json!({"op":"vm_grant_usb","vm_id":"vm-9","vendor":1,"product":2}),
    ] {
        let r = ask(&l, call(op.clone()));
        assert_eq!(r.code, Code::Refused, "{op}: {r:?}");
    }
    std::env::remove_var("HORCRUX_VM_SIDECARS");
}

#[test]
fn qemu_binary_and_options_are_not_the_apis_to_choose() {
    let l = lab();
    let disk = format!("{}/vms/a.qcow2", l.root.display());
    for bin in [
        "/bin/sh",
        "/usr/bin/id",
        "/tmp/qemu-system-x86_64",
        "/usr/bin/qemu-system-x86_64/../../../bin/sh",
    ] {
        let r = launch(&l, "vm-1", bin, disk_args(&l, "vm-1", &disk));
        assert!(
            matches!(r.code, Code::Refused | Code::Malformed),
            "{bin}: {r:?}"
        );
    }
    for extra in [
        vec!["-readconfig", "/etc/x"],
        vec!["-plugin", "file=/tmp/x.so"],
        vec!["-runas", "root"],
        vec!["-incoming", "exec:id"],
    ] {
        let mut a = disk_args(&l, "vm-1", &disk);
        a.extend(extra.iter().map(|s| s.to_string()));
        let r = launch(&l, "vm-1", QEMU, a);
        assert_eq!(r.code, Code::Refused, "{extra:?}: {r:?}");
    }
}

#[test]
fn a_swapped_path_between_check_and_use_never_gets_through() {
    // The directory is one the API account can write (here: this process's uid is the "untrusted" one). An attacker flips a
    // component between a plain file and a link to a secret while requests go in. Every request is refused up front: the
    // helper does not rely on winning the race, it refuses paths a racing party could touch.
    let l = lab_with(vec![me()], vec![me()]);
    let hot = l.root.join("vms/hot");
    std::fs::create_dir(&hot).unwrap();
    std::fs::write(hot.join("disk"), b"x").unwrap();
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let s2 = stop.clone();
    let hot2 = hot.clone();
    let flipper = std::thread::spawn(move || {
        while !s2.load(std::sync::atomic::Ordering::Relaxed) {
            let _ = std::fs::remove_file(hot2.join("disk"));
            let _ = symlink("/etc/shadow", hot2.join("disk"));
            let _ = std::fs::remove_file(hot2.join("disk"));
            let _ = std::fs::write(hot2.join("disk"), b"x");
        }
    });
    for _ in 0..300 {
        let r = launch(
            &l,
            "vm-1",
            QEMU,
            disk_args(&l, "vm-1", &format!("{}/disk", hot.display())),
        );
        assert_eq!(r.code, Code::Refused, "{r:?}");
    }
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    flipper.join().unwrap();
}

#[test]
fn taps_only_for_bridges_that_exist_and_names_it_derives() {
    let l = lab();
    let r = ask(
        &l,
        call(
            serde_json::json!({"op":"tap_create","vm_id":"vm-1","index":0,"bridge":"no-such-br0"}),
        ),
    );
    assert_eq!(r.code, Code::Failed, "{r:?}");
    for bad in [
        serde_json::json!({"op":"tap_create","vm_id":"vm-1","index":0,"bridge":"a/b"}),
        serde_json::json!({"op":"tap_create","vm_id":"vm-1","index":8,"bridge":"vmbr0"}),
        serde_json::json!({"op":"tap_create","vm_id":"vm-1","index":0,"bridge":"vmbr0","vlan":5000}),
        serde_json::json!({"op":"tap_create","vm_id":"vm-1","index":0,"bridge":"vmbr0","name":"eth0"}),
        serde_json::json!({"op":"tap_create","vm_id":"vm-1","index":0,"bridge":"vmbr0","rate_mbps":0}),
    ] {
        let r = ask(&l, call(bad.clone()));
        assert!(
            matches!(r.code, Code::Malformed | Code::Refused),
            "{bad}: {r:?}"
        );
    }
    still_alive(&l);
}

#[test]
fn many_requests_in_parallel_are_all_answered() {
    let l = Arc::new(lab());
    let hs: Vec<_> = (0..16)
        .map(|_| {
            let l = l.clone();
            std::thread::spawn(move || {
                for _ in 0..20 {
                    let r = ask(&l, call(serde_json::json!({"op":"ping"})));
                    assert_eq!(r.code, Code::Ok);
                }
            })
        })
        .collect();
    for h in hs {
        h.join().unwrap();
    }
}

/// Every host device a guest can need must be on the default policy list: a missing one only shows when a real VM of that kind
/// starts through the helper (the `/dev/net/tun` of every VM with a NIC once did). Each case is a command line as `qemu_command`
/// writes it; what `isolation::scan` asks the helper to grant must be listed, and the case must really ask for the device.
#[test]
fn every_device_a_guest_needs_is_on_the_default_policy_list() {
    use horcrux_helper::policy::Policy;
    use std::path::PathBuf;
    let a = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    let cases: Vec<(&str, Vec<String>, Vec<&str>)> = vec![
        ("kvm", a(&["-enable-kvm"]), vec![]), // /dev/kvm is granted by `prepare` itself, checked below
        (
            "tun (a NIC on a pre-made tap)",
            a(&[
                "-netdev",
                "tap,id=n0,ifname=tap1,script=no,downscript=no",
                "-device",
                "virtio-net-pci,netdev=n0",
            ]),
            vec!["/dev/net/tun"],
        ),
        (
            "vhost-net",
            a(&[
                "-netdev",
                "tap,id=n0,ifname=tap1,script=no,downscript=no,vhost=on",
            ]),
            vec!["/dev/net/tun", "/dev/vhost-net"],
        ),
        (
            "macvtap (the API opens it and passes the fd)",
            a(&[
                "-netdev",
                "tap,id=n0,fd=30",
                "-device",
                "virtio-net-pci,netdev=n0",
            ]),
            vec![],
        ),
        (
            "vhost-vsock",
            a(&["-device", "vhost-vsock-pci,guest-cid=1010"]),
            vec!["/dev/vhost-vsock"],
        ),
        (
            "vfio",
            a(&["-device", "vfio-pci,host=0000:01:00.0"]),
            vec!["/dev/vfio/vfio"],
        ),
        (
            "usb",
            a(&["-device", "usb-host,hostbus=1,hostaddr=7"]),
            vec!["/dev/bus/usb/001/007"],
        ),
        (
            "dri",
            a(&["-display", "egl-headless,rendernode=/dev/dri/renderD128"]),
            vec!["/dev/dri/renderD128"],
        ),
        (
            "zvol disk",
            a(&[
                "-drive",
                "file=/dev/zvol/tank/vm-1-disk0,if=none,format=raw",
            ]),
            vec!["/dev/zvol/tank/vm-1-disk0"],
        ),
        (
            "LVM mapper disk",
            a(&["-drive", "file=/dev/mapper/vg-vm1,if=none,format=raw"]),
            vec!["/dev/mapper/vg-vm1"],
        ),
        // swtpm is a socket in a policy socket root, not a device node; hugepages and ivshmem are files, not nodes
        (
            "tpm",
            a(&[
                "-chardev",
                "socket,id=c,path=/var/lib/horcrux/vms/x.tpm.sock",
                "-tpmdev",
                "emulator,id=t,chardev=c",
            ]),
            vec![],
        ),
    ];
    let p = Policy::builtin();
    let mut seen = Vec::new();
    for (what, args, want) in &cases {
        let n = horcrux_isolate::scan(args);
        let got: Vec<PathBuf> = n.devices.iter().map(|(d, _)| d.clone()).collect();
        for w in want {
            assert!(
                got.contains(&PathBuf::from(w)),
                "{what}: the scan no longer asks for {w}: {got:?}"
            );
        }
        for d in &got {
            assert!(
                horcrux_helper::paths::device_listed(&p, d),
                "{what}: {} is not on the default device list; a VM of this kind would be refused",
                d.display()
            );
            seen.push(d.clone());
        }
    }
    // what the helper grants without a scan result
    assert!(horcrux_helper::paths::device_listed(
        &p,
        std::path::Path::new("/dev/kvm")
    ));
    // and a node nobody needs stays refused
    for no in [
        "/dev/mem",
        "/dev/sda",
        "/dev/net/tap0",
        "/dev/tpm0",
        "/dev/ttyS0",
    ] {
        assert!(
            !horcrux_helper::paths::device_listed(&p, std::path::Path::new(no)),
            "{no}"
        );
    }
    assert!(seen.len() >= 8, "{seen:?}");
}
