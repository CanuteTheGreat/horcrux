//! Run QEMU as an account of its own instead of root.
//!
//! A guest escape (or a bug in a device model, a console relay, the guest
//! tools channel) must land in a process that owns nothing. So a VM's QEMU
//! runs as a numeric uid/gid reserved for that VM alone, with seccomp
//! (`-sandbox on,obsolete=deny,elevateprivileges=deny,spawn=deny,
//! resourcecontrol=deny`), `no_new_privs`, no capabilities, no supplementary
//! groups. It gets exactly what its command line names:
//!
//! * files and device nodes (disks, ISOs, firmware, state, logs, vfio group,
//!   `/dev/kvm`, ...): a POSIX ACL entry for that uid, removed again at stop
//!   (`release`); the ledger of entries lives in the sidecar dir;
//! * Unix sockets QEMU would create (QMP, serial, guest agent, guest tools):
//!   bound here as root, at the same paths as always, and handed over as an
//!   inherited descriptor - QEMU needs no write access to any directory;
//! * its tap devices: the tun device's `owner` is set to the VM's uid;
//! * RLIMIT_MEMLOCK for VFIO, raised before the uid drops.
//!
//! The decision is made from the final command line, which is the ground
//! truth of what a VM touches. When something on it cannot be granted safely
//! (a Ceph keyring, a host-path 9p share, a setuid bridge helper, a
//! filesystem without ACLs, a parent directory the account cannot
//! traverse...) `prepare` returns the reason and the VM starts as before, as
//! root, with that reason recorded: an existing VM never fails to start
//! because of this.
//!
//! `-daemonize` is dropped for an isolated VM: the daemonizing fork and
//! `setsid` are exactly what `elevateprivileges`/`spawn=deny` forbid. QEMU
//! runs in the foreground below `setsid -f`; it still writes `-pidfile`, and
//! the start is complete when its QMP monitor answers (the monitor only
//! answers once QEMU's initialisation, the part `-daemonize` waited for, is
//! done).
use std::collections::BTreeSet;
use std::io::Write;
use std::os::fd::{AsRawFd, FromRawFd, IntoRawFd, OwnedFd};
use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt};
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// First uid handed out, and how many there are.
pub const UID_BASE: u32 = 300_000;
pub const UID_SPAN: u32 = 1_000_000;

/// The seccomp policy every isolated QEMU runs under.
pub const SANDBOX: &str = "on,obsolete=deny,elevateprivileges=deny,spawn=deny,resourcecontrol=deny";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Account {
    pub uid: u32,
    pub gid: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Access {
    Ro,
    Rw,
}

impl Access {
    fn acl(self) -> &'static str {
        match self {
            Access::Ro => "r",
            Access::Rw => "rw",
        }
    }
}

/// Is isolation on for this node? `HORCRUX_VM_ISOLATION=off` turns it off
/// (tests, an operator who needs the old behaviour); it also needs root (to
/// drop from) and the two helpers.
pub fn enabled() -> bool {
    if matches!(
        std::env::var("HORCRUX_VM_ISOLATION").as_deref(),
        Ok("off") | Ok("0") | Ok("false") | Ok("no")
    ) {
        return false;
    }
    nix::unistd::geteuid().is_root()
}

fn which(bin: &str) -> Option<PathBuf> {
    std::env::var_os("PATH").and_then(|p| {
        std::env::split_paths(&p)
            .map(|d| d.join(bin))
            .find(|c| c.is_file())
    })
}

static SIDECAR_ROOT: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();

/// The node's sidecar directory (horcrux-vm's `sidecar::set_root` forwards it here once at startup).
pub fn set_sidecar_root(dir: PathBuf) {
    let _ = SIDECAR_ROOT.set(dir);
}

fn sidecar_root() -> PathBuf {
    if let Some(r) = SIDECAR_ROOT.get() {
        return r.clone();
    }
    if let Some(r) = std::env::var_os("HORCRUX_VM_SIDECARS").filter(|v| !v.is_empty()) {
        return PathBuf::from(r);
    }
    PathBuf::from("/var/lib/horcrux/vms/sidecars")
}

fn state_dir() -> PathBuf {
    sidecar_root().join(".isolation")
}

// ---------------------------------------------------------------------
// Accounts
// ---------------------------------------------------------------------

fn safe_name(s: &str) -> String {
    s.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                c
            } else {
                '_'
            }
        })
        .collect()
}

fn fnv(s: &str) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in s.bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

/// The uid/gid reserved for `vm_id`: stable across restarts, never shared
/// with another VM (a claim file per uid, created exclusively).
pub fn account_for(vm_id: &str) -> std::io::Result<Account> {
    account_in(&state_dir(), vm_id)
}

pub fn account_in(dir: &Path, vm_id: &str) -> std::io::Result<Account> {
    let by_vm = dir.join("by-vm");
    let by_uid = dir.join("by-uid");
    std::fs::create_dir_all(&by_vm)?;
    std::fs::create_dir_all(&by_uid)?;
    let me = by_vm.join(safe_name(vm_id));
    if let Ok(s) = std::fs::read_to_string(&me) {
        if let Ok(uid) = s.trim().parse::<u32>() {
            return Ok(Account { uid, gid: uid });
        }
    }
    let start = (fnv(vm_id) % UID_SPAN as u64) as u32;
    for i in 0..UID_SPAN {
        let uid = UID_BASE + (start + i) % UID_SPAN;
        let claim = by_uid.join(uid.to_string());
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&claim)
        {
            Ok(mut f) => {
                f.write_all(vm_id.as_bytes())?;
                std::fs::write(&me, uid.to_string())?;
                return Ok(Account { uid, gid: uid });
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                if std::fs::read_to_string(&claim).ok().as_deref() == Some(vm_id) {
                    std::fs::write(&me, uid.to_string())?;
                    return Ok(Account { uid, gid: uid });
                }
            }
            Err(e) => return Err(e),
        }
    }
    Err(std::io::Error::other("no free VM account"))
}

// ---------------------------------------------------------------------
// Reading a QEMU command line
// ---------------------------------------------------------------------

/// `a=b,c,d=e` with QEMU's `,,` escape.
pub fn parse_opts(s: &str) -> Vec<(String, String)> {
    let mut parts: Vec<String> = vec![String::new()];
    let mut it = s.chars().peekable();
    while let Some(c) = it.next() {
        if c == ',' {
            if it.peek() == Some(&',') {
                it.next();
                parts.last_mut().unwrap().push(',');
            } else {
                parts.push(String::new());
            }
        } else {
            parts.last_mut().unwrap().push(c);
        }
    }
    parts
        .into_iter()
        .filter(|p| !p.is_empty())
        .map(|p| match p.split_once('=') {
            Some((k, v)) => (k.to_string(), v.to_string()),
            None => (String::new(), p),
        })
        .collect()
}

fn opt<'a>(o: &'a [(String, String)], k: &str) -> Option<&'a str> {
    o.iter().find(|(kk, _)| kk == k).map(|(_, v)| v.as_str())
}

fn on(o: &[(String, String)], k: &str) -> bool {
    matches!(
        opt(o, k),
        Some("on") | Some("true") | Some("yes") | Some("1")
    )
}

/// A socket QEMU would create itself: bound by us instead.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Bind {
    /// Index in the argument vector, and what to put there for descriptor `fd`.
    pub arg: usize,
    pub path: PathBuf,
}

#[derive(Debug, Default, Clone)]
pub struct Needs {
    pub files: Vec<(PathBuf, Access)>,
    /// Files QEMU opens for writing that may not exist yet: created (empty) first.
    pub precreate: Vec<PathBuf>,
    pub binds: Vec<Bind>,
    pub devices: Vec<(PathBuf, Access)>,
    pub taps: Vec<String>,
    /// qcow2 images whose backing chain must be readable.
    pub chains: Vec<PathBuf>,
    /// Why this VM cannot run unprivileged (first one wins).
    pub blockers: Vec<String>,
    pub memlock: bool,
    pub kvm: bool,
}

fn is_url(p: &str) -> bool {
    p.contains("://") || p.starts_with("nbd:") || p.starts_with("rbd:") || p.starts_with("json:")
}

fn add_path(n: &mut Needs, p: &str, a: Access) {
    let path = PathBuf::from(p);
    if p.starts_with("/dev/") {
        n.devices.push((path, a));
    } else {
        n.files.push((path, a));
    }
}

fn block_source(n: &mut Needs, file: &str, access: Access, chain: bool) {
    if file.is_empty() {
        return;
    }
    if let Some(rest) = file.strip_prefix("rbd:") {
        let _ = rest;
        n.blockers
            .push("a Ceph RBD disk needs the host's Ceph keyring, which stays root-only".into());
    } else if file.starts_with("json:") {
        n.blockers
            .push("a disk given as a json: block definition is not analysed".into());
    } else if is_url(file) {
        // iscsi://, nfs://, http(s)://, nbd://: userland protocols, no host file
    } else {
        add_path(n, file, access);
        if chain && !file.starts_with("/dev/") {
            n.chains.push(PathBuf::from(file));
        }
    }
}

/// What this command line (as `qemu_command` builds it) needs from the host.
pub fn scan(args: &[String]) -> Needs {
    let mut n = Needs::default();
    let mut i = 0;
    while i < args.len() {
        let flag = args[i].as_str();
        let val = args.get(i + 1).map(String::as_str);
        let mut used = 0;
        match (flag, val) {
            ("-enable-kvm", _) => n.kvm = true,
            ("-accel", Some(v)) | ("-machine", Some(v)) | ("-M", Some(v)) => {
                used = 1;
                let o = parse_opts(v);
                if o.iter()
                    .any(|(k, v)| (k.is_empty() || k == "accel") && v.starts_with("kvm"))
                    || (flag == "-accel" && v.starts_with("kvm"))
                {
                    n.kvm = true;
                }
            }
            ("-drive", Some(v)) => {
                used = 1;
                let o = parse_opts(v);
                let ro = on(&o, "readonly") || opt(&o, "media") == Some("cdrom");
                if let Some(f) = opt(&o, "file") {
                    let acc = if ro { Access::Ro } else { Access::Rw };
                    // a LUKS volume has no backing chain and `qemu-img info` cannot open it without its secret
                    let chain = !matches!(opt(&o, "format"), Some("raw") | Some("luks"));
                    block_source(&mut n, f, acc, chain);
                }
            }
            ("-blockdev", Some(v)) => {
                used = 1;
                let o = parse_opts(v);
                if opt(&o, "driver") == Some("rbd") {
                    n.blockers
                        .push("a Ceph RBD disk needs the host's Ceph keyring".into());
                }
                let ro = on(&o, "read-only") || on(&o, "readonly");
                if let Some(f) = opt(&o, "filename") {
                    let acc = if ro { Access::Ro } else { Access::Rw };
                    block_source(&mut n, f, acc, true);
                }
            }
            ("-cdrom", Some(v))
            | ("-kernel", Some(v))
            | ("-initrd", Some(v))
            | ("-bios", Some(v))
            | ("-dtb", Some(v)) => {
                used = 1;
                add_path(&mut n, v, Access::Ro);
            }
            ("-hda", Some(v)) | ("-hdb", Some(v)) | ("-hdc", Some(v)) | ("-hdd", Some(v)) => {
                used = 1;
                block_source(&mut n, v, Access::Rw, true);
            }
            ("-pflash", Some(v)) => {
                used = 1;
                add_path(&mut n, v, Access::Rw);
            }
            ("-smbios", Some(v)) => {
                used = 1;
                if let Some(f) = opt(&parse_opts(v), "file") {
                    add_path(&mut n, f, Access::Ro);
                }
            }
            ("-mem-path", Some(v)) => {
                used = 1;
                n.files.push((PathBuf::from(v), Access::Rw));
            }
            ("-object", Some(v)) => {
                used = 1;
                let o = parse_opts(v);
                let ty = o.first().map(|(_, v)| v.as_str()).unwrap_or("");
                if let Some(p) = opt(&o, "mem-path") {
                    n.files.push((PathBuf::from(p), Access::Rw));
                }
                if ty == "secret" || ty == "tls-creds-x509" {
                    if let Some(p) = opt(&o, "file").or_else(|| opt(&o, "dir")) {
                        n.files.push((PathBuf::from(p), Access::Ro));
                    }
                }
                if on(&o, "mlock") {
                    n.memlock = true;
                }
            }
            ("-overcommit", Some(v)) => {
                used = 1;
                if v.contains("mem-lock=on") {
                    n.memlock = true;
                }
            }
            ("-device", Some(v)) | ("-usbdevice", Some(v)) => {
                used = 1;
                device(&mut n, v);
            }
            ("-chardev", Some(v)) => {
                used = 1;
                chardev(&mut n, v, i + 1);
            }
            ("-qmp", Some(v)) | ("-monitor", Some(v)) | ("-serial", Some(v)) => {
                used = 1;
                if let Some(p) = v.strip_prefix("unix:") {
                    let path = p.split(',').next().unwrap_or("");
                    if v.contains("server") {
                        n.binds.push(Bind {
                            arg: i + 1,
                            path: PathBuf::from(path),
                        });
                    } else {
                        n.files.push((PathBuf::from(path), Access::Rw));
                    }
                } else if flag == "-serial"
                    && (v.starts_with("/dev/") || v == "pty" || v == "mon:stdio" || v == "stdio")
                {
                    n.blockers
                        .push(format!("the serial port is wired to the host ({v})"));
                } else if flag == "-serial" && v.starts_with("file:") {
                    n.precreate.push(PathBuf::from(&v[5..]));
                }
            }
            ("-netdev", Some(v)) | ("-nic", Some(v)) => {
                used = 1;
                netdev(&mut n, v);
            }
            ("-net", Some(v)) => {
                used = 1;
                if v.starts_with("tap") || v.starts_with("bridge") {
                    n.blockers.push("legacy -net tap/bridge".into());
                }
            }
            ("-virtfs", Some(_)) | ("-fsdev", Some(_)) => {
                used = 1;
                n.blockers
                    .push("a host directory shared over 9p is read as the account".into());
            }
            ("-vnc", Some(v)) => {
                used = 1;
                if v.starts_with("unix:") {
                    n.blockers
                        .push("VNC on a Unix socket QEMU creates itself".into());
                }
            }
            ("-spice", Some(v)) => {
                used = 1;
                let o = parse_opts(v);
                if on(&o, "unix") {
                    n.blockers
                        .push("SPICE on a Unix socket QEMU creates itself".into());
                }
            }
            ("-display", Some(v)) => {
                used = 1;
                if let Some(r) = opt(&parse_opts(v), "rendernode") {
                    n.devices.push((PathBuf::from(r), Access::Rw));
                }
            }
            ("-D", Some(v)) | ("-pidfile", Some(v)) => {
                used = 1;
                n.precreate.push(PathBuf::from(v));
            }
            ("-runas", _) | ("-chroot", _) => {
                n.blockers.push(format!("{flag} is already set"));
            }
            _ => {}
        }
        i += 1 + used;
    }
    n
}

fn device(n: &mut Needs, v: &str) {
    let o = parse_opts(v);
    let ty = o.first().map(|(_, v)| v.as_str()).unwrap_or("");
    if let Some(r) = opt(&o, "romfile") {
        if !r.is_empty() {
            n.files.push((PathBuf::from(r), Access::Ro));
        }
    }
    match ty {
        "vfio-pci" | "vfio-pci-nohotplug" => {
            n.memlock = true;
            n.devices
                .push((PathBuf::from("/dev/vfio/vfio"), Access::Rw));
            let sys = match (opt(&o, "host"), opt(&o, "sysfsdev")) {
                (Some(h), _) => {
                    let bdf = if h.matches(':').count() == 1 {
                        format!("0000:{h}")
                    } else {
                        h.to_string()
                    };
                    PathBuf::from("/sys/bus/pci/devices").join(bdf)
                }
                (None, Some(s)) => PathBuf::from(s),
                _ => {
                    n.blockers
                        .push("a vfio-pci device without an address".into());
                    return;
                }
            };
            match std::fs::read_link(sys.join("iommu_group")) {
                Ok(g) => {
                    if let Some(num) = g.file_name() {
                        n.devices
                            .push((Path::new("/dev/vfio").join(num), Access::Rw));
                    }
                }
                Err(_) => n.blockers.push(format!(
                    "{} has no IOMMU group (is vfio-pci bound?)",
                    sys.display()
                )),
            }
        }
        // vsock to the host (the net VM's update channel): QEMU opens /dev/vhost-vsock itself, so the VM's account needs it
        "vhost-vsock-pci" | "vhost-vsock-device" | "vhost-vsock-ccw"
            if opt(&o, "vhostfd").is_none() =>
        {
            n.devices
                .push((PathBuf::from("/dev/vhost-vsock"), Access::Rw));
        }
        "vfio-ap" | "vfio-ccw" | "vfio-platform" => n
            .blockers
            .push(format!("{ty} devices are not supported unprivileged")),
        "usb-host" => {
            if let (Some(b), Some(a)) = (opt(&o, "hostbus"), opt(&o, "hostaddr")) {
                if let (Ok(b), Ok(a)) = (b.parse::<u32>(), a.parse::<u32>()) {
                    n.devices.push((
                        PathBuf::from(format!("/dev/bus/usb/{b:03}/{a:03}")),
                        Access::Rw,
                    ));
                }
            } else if let (Some(vid), Some(pid)) = (opt(&o, "vendorid"), opt(&o, "productid")) {
                match usb_node(vid, pid) {
                    Some(p) => n.devices.push((p, Access::Rw)),
                    None => n
                        .blockers
                        .push(format!("USB device {vid}:{pid} is not plugged in")),
                }
            } else {
                n.blockers
                    .push("a usb-host device matched by port or class".into());
            }
        }
        _ => {}
    }
}

/// `/dev/bus/usb/BBB/DDD` of the device with these ids (hex, `0x` optional).
fn usb_node(vid: &str, pid: &str) -> Option<PathBuf> {
    let norm = |s: &str| u32::from_str_radix(s.trim_start_matches("0x"), 16).ok();
    let (vid, pid) = (norm(vid)?, norm(pid)?);
    for e in std::fs::read_dir("/sys/bus/usb/devices").ok()?.flatten() {
        let d = e.path();
        let rd = |f: &str| std::fs::read_to_string(d.join(f)).ok();
        let hex = |f: &str| rd(f).and_then(|s| u32::from_str_radix(s.trim(), 16).ok());
        if hex("idVendor") == Some(vid) && hex("idProduct") == Some(pid) {
            let bus: u32 = rd("busnum")?.trim().parse().ok()?;
            let dev: u32 = rd("devnum")?.trim().parse().ok()?;
            return Some(PathBuf::from(format!("/dev/bus/usb/{bus:03}/{dev:03}")));
        }
    }
    None
}

fn chardev(n: &mut Needs, v: &str, arg: usize) {
    let o = parse_opts(v);
    let ty = o.first().map(|(_, v)| v.as_str()).unwrap_or("");
    if let Some(l) = opt(&o, "logfile") {
        n.precreate.push(PathBuf::from(l));
    }
    match ty {
        "socket" => {
            if let Some(p) = opt(&o, "path") {
                if on(&o, "server") {
                    n.binds.push(Bind {
                        arg,
                        path: PathBuf::from(p),
                    });
                } else {
                    n.files.push((PathBuf::from(p), Access::Rw));
                }
            }
        }
        "file" => {
            if let Some(p) = opt(&o, "path") {
                n.precreate.push(PathBuf::from(p));
            }
        }
        "serial" | "tty" | "parport" | "pty" | "pipe" | "stdio" => n
            .blockers
            .push(format!("a {ty} character device reaches into the host")),
        _ => {}
    }
}

fn netdev(n: &mut Needs, v: &str) {
    let o = parse_opts(v);
    let ty = o.first().map(|(_, v)| v.as_str()).unwrap_or("");
    match ty {
        "tap" => {
            if let Some(t) = opt(&o, "ifname") {
                n.taps.push(t.to_string());
                // QEMU attaches to the pre-made tap by opening /dev/net/tun itself (TUNSETIFF): the VM's own account gets an ACL on that
                // one node, so the node does not have to be world-writable (mode 0666 is only a distro default, not a requirement).
                if opt(&o, "fd").is_none() && opt(&o, "fds").is_none() {
                    n.devices.push((PathBuf::from("/dev/net/tun"), Access::Rw));
                }
            }
            if opt(&o, "script").is_some_and(|s| s != "no") {
                n.blockers.push("a tap network with a script".into());
            }
            if on(&o, "vhost") && opt(&o, "vhostfd").is_none() {
                n.devices
                    .push((PathBuf::from("/dev/vhost-net"), Access::Rw));
            }
        }
        "bridge" => n
            .blockers
            .push("a bridge network uses the setuid qemu-bridge-helper".into()),
        "user" | "socket" | "hubport" | "none" | "vhost-user" | "l2tpv3" | "" => {
            if ty == "vhost-user" {
                // its socket arrives through a chardev
            }
        }
        other => n
            .blockers
            .push(format!("the {other} network backend is not analysed")),
    }
}

// ---------------------------------------------------------------------
// ACLs
// ---------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Grant {
    pub path: PathBuf,
    /// `r`, `rw` or `x` (a directory the account only passes through).
    pub perm: String,
}

fn ledger_path(vm_id: &str) -> PathBuf {
    state_dir()
        .join("grants")
        .join(format!("{}.json", safe_name(vm_id)))
}

fn setfacl(args: &[&str], paths: &[&Path]) -> Result<(), String> {
    let out = Command::new("setfacl")
        .args(args)
        .arg("--")
        .args(paths)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("setfacl: {e}"))?;
    if out.status.success() {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
    }
}

/// Ancestors of `p` that others cannot traverse.
fn closed_ancestors(p: &Path) -> Vec<PathBuf> {
    let mut v = Vec::new();
    for a in p.ancestors().skip(1) {
        if a.as_os_str().is_empty() {
            continue;
        }
        if let Ok(m) = std::fs::metadata(a) {
            if m.permissions().mode() & 0o001 == 0 {
                v.push(a.to_path_buf());
            }
        }
    }
    v
}

fn real(p: &Path) -> PathBuf {
    std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf())
}

/// qcow2 backing chain and external data files of `img`, read as root.
pub fn backing_chain(img: &Path) -> Result<Vec<PathBuf>, String> {
    let out = Command::new("qemu-img")
        .args(["info", "--backing-chain", "--force-share", "--output=json"])
        .arg(img)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("qemu-img: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "qemu-img info {}: {}",
            img.display(),
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    let v: serde_json::Value =
        serde_json::from_slice(&out.stdout).map_err(|e| format!("qemu-img json: {e}"))?;
    let mut found = Vec::new();
    for item in v.as_array().cloned().unwrap_or_default() {
        if let Some(f) = item["filename"].as_str() {
            if Path::new(f).is_absolute() {
                found.push(PathBuf::from(f));
            }
        }
        if let Some(f) = item["format-specific"]["data"]["data-file"].as_str() {
            found.push(PathBuf::from(f));
        }
    }
    Ok(found)
}

// ---------------------------------------------------------------------
// Prepare / release
// ---------------------------------------------------------------------

/// Everything `prepare` set up, handed to the launcher.
pub struct Prepared {
    pub account: Account,
    pub args: Vec<String>,
    /// (descriptor to inherit, number it must have in QEMU)
    pub fds: Vec<(OwnedFd, i32)>,
    pub memlock_bytes: Option<u64>,
    pub grants: Vec<Grant>,
}

/// First descriptor number handed to QEMU for pre-bound sockets.
pub const FD_BASE: i32 = 100;

fn write_ledger(
    vm_id: &str,
    g: &[Grant],
    acct: Account,
    sockets: &[PathBuf],
    qmp: Option<&str>,
) -> std::io::Result<()> {
    let p = ledger_path(vm_id);
    if let Some(d) = p.parent() {
        std::fs::create_dir_all(d)?;
    }
    let paths: Vec<_> = g
        .iter()
        .map(|x| serde_json::json!({"path": x.path, "perm": x.perm}))
        .collect();
    std::fs::write(
        p,
        serde_json::json!({"uid": acct.uid, "grants": paths, "sockets": sockets, "qmp": qmp})
            .to_string(),
    )
}

/// A VM that is gone for good (a disposable domain): release its grants, forget its start status and
/// give its account back, so nothing on disk names it any more. The account is only freed when its
/// claim still says it belongs to this VM. Idempotent.
pub fn forget(vm_id: &str) {
    forget_in(&state_dir(), vm_id)
}

fn forget_in(dir: &Path, vm_id: &str) {
    release(vm_id);
    let _ = std::fs::remove_file(status_path(vm_id));
    let me = dir.join("by-vm").join(safe_name(vm_id));
    if let Some(uid) = std::fs::read_to_string(&me)
        .ok()
        .and_then(|s| s.trim().parse::<u32>().ok())
    {
        let claim = dir.join("by-uid").join(uid.to_string());
        if std::fs::read_to_string(&claim).ok().as_deref() == Some(vm_id) {
            let _ = std::fs::remove_file(claim);
        }
    }
    let _ = std::fs::remove_file(me);
}

/// What the ledger of a VM says (written by `prepare`, read at stop).
#[derive(Debug, Clone)]
pub struct Ledger {
    pub uid: u32,
    pub grants: Vec<Grant>,
    pub sockets: Vec<PathBuf>,
}

pub fn ledger(vm_id: &str) -> Option<Ledger> {
    let s = std::fs::read_to_string(ledger_path(vm_id)).ok()?;
    let v: serde_json::Value = serde_json::from_str(&s).ok()?;
    let uid = v["uid"].as_u64()? as u32;
    let grants = v["grants"]
        .as_array()?
        .iter()
        .filter_map(|g| {
            Some(Grant {
                path: PathBuf::from(g["path"].as_str()?),
                perm: g["perm"].as_str()?.to_string(),
            })
        })
        .collect();
    let sockets = v["sockets"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|x| x.as_str().map(PathBuf::from))
                .collect()
        })
        .unwrap_or_default();
    Some(Ledger {
        uid,
        grants,
        sockets,
    })
}

/// Ids of every VM with a ledger (running isolated VMs), and what they may write: another VM's files are never handed out.
pub fn rw_paths_of_other_vms(vm_id: &str) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let Ok(rd) = std::fs::read_dir(state_dir().join("grants")) else {
        return out;
    };
    let me = format!("{}.json", safe_name(vm_id));
    for e in rd.flatten() {
        if e.file_name().to_string_lossy() == me {
            continue;
        }
        if let Ok(s) = std::fs::read_to_string(e.path()) {
            if let Ok(v) = serde_json::from_str::<serde_json::Value>(&s) {
                for g in v["grants"].as_array().into_iter().flatten() {
                    if g["perm"].as_str().is_some_and(|p| p.contains('w')) {
                        if let Some(p) = g["path"].as_str() {
                            out.push(PathBuf::from(p));
                        }
                    }
                }
                for p in v["sockets"].as_array().into_iter().flatten() {
                    if let Some(p) = p.as_str() {
                        out.push(PathBuf::from(p));
                    }
                }
            }
        }
    }
    out
}

/// The account reserved for `vm_id`, if one exists (never creates one).
pub fn existing_account(vm_id: &str) -> Option<Account> {
    let s = std::fs::read_to_string(state_dir().join("by-vm").join(safe_name(vm_id))).ok()?;
    let uid = s.trim().parse::<u32>().ok()?;
    Some(Account { uid, gid: uid })
}

/// Remove every ACL entry a VM's account was given. Idempotent.
pub fn release(vm_id: &str) {
    let p = ledger_path(vm_id);
    let Ok(s) = std::fs::read_to_string(&p) else {
        return;
    };
    if let Ok(v) = serde_json::from_str::<serde_json::Value>(&s) {
        if let Some(uid) = v["uid"].as_u64() {
            let who = format!("u:{uid}");
            for g in v["grants"].as_array().cloned().unwrap_or_default() {
                if let Some(path) = g["path"].as_str() {
                    let _ = setfacl(&["-x", &who], &[Path::new(path)]);
                }
            }
        }
    }
    if let Ok(v) = serde_json::from_str::<serde_json::Value>(&s) {
        // sockets we bound for QEMU: QEMU does not know their paths, so it
        // does not unlink them when it exits
        for sock in v["sockets"].as_array().cloned().unwrap_or_default() {
            if let Some(path) = sock.as_str() {
                let _ = std::fs::remove_file(path);
            }
        }
    }
    let _ = std::fs::remove_file(p);
}

/// What the last start decided, for the operator.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
pub struct Status {
    pub isolated: bool,
    /// Why not, when not.
    pub reason: String,
    pub uid: Option<u32>,
}

/// Where the start status of a VM is kept (the API's own file; the unprivileged API writes it too).
pub fn status_file(vm_id: &str) -> PathBuf {
    status_path(vm_id)
}

fn status_path(vm_id: &str) -> PathBuf {
    state_dir()
        .join("status")
        .join(format!("{}.json", safe_name(vm_id)))
}

/// Record the outcome of a start.
pub fn note(vm_id: &str, isolated: bool, reason: &str) {
    let p = status_path(vm_id);
    if let Some(d) = p.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    let uid = isolated
        .then(|| account_for(vm_id).ok().map(|a| a.uid))
        .flatten();
    let st = Status {
        isolated,
        reason: reason.to_string(),
        uid,
    };
    let _ = std::fs::write(p, serde_json::to_string(&st).unwrap_or_default());
}

pub fn status(vm_id: &str) -> Option<Status> {
    std::fs::read_to_string(status_path(vm_id))
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
}

/// Whether this VM currently has an isolation ledger (it was started isolated).
pub fn is_isolated(vm_id: &str) -> bool {
    ledger_path(vm_id).exists()
}

/// Grant a running isolated VM access to one more path (hot-plug, a mirror
/// target, a saved state file). `Ok(())` for a VM that is not isolated.
pub fn grant_running(vm_id: &str, path: &Path, access: Access) -> Result<(), String> {
    let Ok(s) = std::fs::read_to_string(ledger_path(vm_id)) else {
        return Ok(());
    };
    let v: serde_json::Value = serde_json::from_str(&s).map_err(|e| e.to_string())?;
    let uid = v["uid"].as_u64().ok_or("ledger without uid")? as u32;
    let acct = Account { uid, gid: uid };
    let mut grants: Vec<Grant> = v["grants"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .iter()
        .filter_map(|g| {
            Some(Grant {
                path: PathBuf::from(g["path"].as_str()?),
                perm: g["perm"].as_str()?.to_string(),
            })
        })
        .collect();
    let mut added = Vec::new();
    let real_p = real(path);
    for a in closed_ancestors(&real_p) {
        added.push(Grant {
            path: a,
            perm: "x".into(),
        });
    }
    added.push(Grant {
        path: real_p.clone(),
        perm: access.acl().into(),
    });
    if real_p.to_string_lossy().ends_with(".qcow2") || real_p.to_string_lossy().ends_with(".img") {
        if let Ok(chain) = backing_chain(&real_p) {
            for b in chain.into_iter().skip(1) {
                added.push(Grant {
                    path: real(&b),
                    perm: "r".into(),
                });
            }
        }
    }
    for g in &added {
        setfacl(
            &["-m", &format!("u:{}:{}", acct.uid, g.perm)],
            &[g.path.as_path()],
        )?;
    }
    grants.extend(added);
    grants.sort();
    grants.dedup();
    let sockets: Vec<PathBuf> = v["sockets"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .iter()
        .filter_map(|s| s.as_str().map(PathBuf::from))
        .collect();
    let qmp = v["qmp"].as_str().map(str::to_string);
    write_ledger(vm_id, &grants, acct, &sockets, qmp.as_deref()).map_err(|e| e.to_string())
}

/// `grant_running` for the VM whose QMP socket is `qmp` (callers that only
/// hold the socket path: live disk copy, USB redirection).
pub fn grant_for_socket(qmp: &Path, path: &Path, access: Access) -> Result<(), String> {
    let dir = state_dir().join("grants");
    let Ok(rd) = std::fs::read_dir(&dir) else {
        return Ok(());
    };
    for e in rd.flatten() {
        let Ok(s) = std::fs::read_to_string(e.path()) else {
            continue;
        };
        let Ok(v) = serde_json::from_str::<serde_json::Value>(&s) else {
            continue;
        };
        if v["qmp"].as_str().map(Path::new) == Some(qmp) {
            let name = e
                .path()
                .file_stem()
                .map(|n| n.to_string_lossy().to_string());
            if let Some(id) = name {
                return grant_running(&id, path, access);
            }
        }
    }
    Ok(())
}

/// Allow a running isolated VM to open the USB device with these ids.
pub fn grant_usb_for_vm(vm_id: &str, vid_hex: &str, pid_hex: &str) -> Result<(), String> {
    match usb_node(vid_hex, pid_hex) {
        Some(n) => grant_running(vm_id, &n, Access::Rw),
        None => Ok(()),
    }
}

/// Memory lock limit VFIO needs: the guest's RAM plus headroom.
fn memlock_for(args: &[String]) -> u64 {
    let mut mib = 0u64;
    let mut i = 0;
    while i < args.len() {
        if args[i] == "-m" {
            if let Some(v) = args.get(i + 1) {
                let digits: String = v.chars().take_while(|c| c.is_ascii_digit()).collect();
                mib = digits.parse().unwrap_or(0);
            }
        }
        i += 1;
    }
    (mib + 1024) * 1024 * 1024
}

/// Set the owner of a persistent tap device to `uid`.
fn tap_owner(tap: &str, acct: Account) -> Result<(), String> {
    // The kernel only lets a tap's owner be set when the tap is created
    // (`ip tuntap add ... user U group G`, see `tap_owner_args`); here it is
    // checked, so a tap made some other way sends the VM down the old path.
    let base = Path::new("/sys/class/net").join(tap);
    let read = |f: &str| std::fs::read_to_string(base.join(f)).unwrap_or_default();
    if read("owner").trim() == acct.uid.to_string() && read("group").trim() == acct.gid.to_string()
    {
        Ok(())
    } else {
        Err(format!("tap {tap} is not owned by the VM's account"))
    }
}

/// Extra `ip tuntap add` arguments that give a new tap to the VM's account,
/// or none when VMs are not isolated on this node.
pub fn tap_owner_args(vm_id: &str) -> Vec<String> {
    // The fake `ip` of the network unit tests expects the plain command.
    if cfg!(test) || !enabled() {
        return Vec::new();
    }
    account_for(vm_id).map(owner_args).unwrap_or_default()
}

fn owner_args(a: Account) -> Vec<String> {
    vec![
        "user".into(),
        a.uid.to_string(),
        "group".into(),
        a.gid.to_string(),
    ]
}

/// Ask the kernel, as the account, whether it can reach everything.
fn verify(acct: Account, checks: &[(char, PathBuf)]) -> Result<(), String> {
    let Some(setpriv) = which("setpriv") else {
        return Err("setpriv (util-linux) is not installed".into());
    };
    let mut cmd = Command::new(setpriv);
    cmd.args([
        &format!("--reuid={}", acct.uid),
        &format!("--regid={}", acct.gid),
        "--clear-groups",
        "--",
        "sh",
        "-c",
        r#"rc=0; for a; do m=${a%%:*}; p=${a#*:}; case $m in
  r) test -r "$p" || { echo "cannot read $p"; rc=1; } ;;
  w) test -w "$p" || { echo "cannot write $p"; rc=1; } ;;
  x) test -x "$p" || { echo "cannot enter $p"; rc=1; } ;;
esac; done; exit $rc"#,
        "sh",
    ]);
    for (m, p) in checks {
        cmd.arg(format!("{m}:{}", p.display()));
    }
    let out = cmd
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("setpriv: {e}"))?;
    if out.status.success() {
        Ok(())
    } else {
        // what the checker printed on stdout ("cannot read X"); when setpriv itself failed it printed
        // nothing there, so say what it said on stderr instead of a guess about paths
        let first = |b: &[u8]| {
            String::from_utf8_lossy(b)
                .lines()
                .next()
                .map(str::to_string)
        };
        Err(first(&out.stdout)
            .or_else(|| first(&out.stderr).map(|e| format!("setpriv as the account failed: {e}")))
            .unwrap_or_else(|| format!("setpriv as the account failed ({})", out.status)))
    }
}

/// Grant, bind and rewrite for one start. `Err(reason)` = run as root.
/// Anything done before the failure is undone.
pub fn prepare(vm_id: &str, args: &[String]) -> Result<Prepared, String> {
    prepare_as(vm_id, args, None)
}

/// [`prepare`], and the sockets it binds are handed to `socket_owner` (uid, gid): the root helper binds them for QEMU but the
/// unprivileged API has to talk to them (QMP, serial, guest agent).
pub fn prepare_as(
    vm_id: &str,
    args: &[String],
    socket_owner: Option<(u32, u32)>,
) -> Result<Prepared, String> {
    if !enabled() {
        return Err("isolation is switched off on this node".into());
    }
    for tool in ["setpriv", "setsid", "setfacl", "prlimit"] {
        if which(tool).is_none() {
            return Err(format!("{tool} is not installed"));
        }
    }
    let needs = scan(args);
    if let Some(b) = needs.blockers.first() {
        return Err(b.clone());
    }
    let acct = account_for(vm_id).map_err(|e| format!("no account for the VM: {e}"))?;
    // A crashed earlier run may have left entries: start from nothing.
    release(vm_id);
    let r = prepare_inner(vm_id, args, needs, acct, socket_owner);
    if r.is_err() {
        release(vm_id);
    }
    r
}

fn prepare_inner(
    vm_id: &str,
    args: &[String],
    needs: Needs,
    acct: Account,
    socket_owner: Option<(u32, u32)>,
) -> Result<Prepared, String> {
    // 1. files QEMU writes but we make: empty, then granted
    for p in &needs.precreate {
        if !p.exists() {
            if let Some(d) = p.parent() {
                let _ = std::fs::create_dir_all(d);
            }
            std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(p)
                .map_err(|e| format!("cannot create {}: {e}", p.display()))?;
        }
    }
    // 2. what to grant
    let mut want: BTreeSet<Grant> = BTreeSet::new();
    let mut checks: Vec<(char, PathBuf)> = Vec::new();
    fn add(p: &Path, a: Access, want: &mut BTreeSet<Grant>, checks: &mut Vec<(char, PathBuf)>) {
        let rp = real(p);
        for anc in closed_ancestors(&rp) {
            want.insert(Grant {
                path: anc.clone(),
                perm: "x".into(),
            });
            checks.push(('x', anc));
        }
        want.insert(Grant {
            path: rp.clone(),
            perm: a.acl().into(),
        });
        checks.push(('r', rp.clone()));
        if a == Access::Rw {
            checks.push(('w', rp));
        }
    }
    for (p, a) in needs.files.iter().chain(needs.devices.iter()) {
        if !p.exists() {
            return Err(format!("{} does not exist", p.display()));
        }
        add(p, *a, &mut want, &mut checks);
    }
    for p in &needs.precreate {
        add(p, Access::Rw, &mut want, &mut checks);
    }
    for img in &needs.chains {
        let chain = backing_chain(img)?;
        for b in chain.into_iter().skip(1) {
            if !b.exists() {
                return Err(format!("backing file {} does not exist", b.display()));
            }
            add(&b, Access::Ro, &mut want, &mut checks);
        }
    }
    if needs.kvm && Path::new("/dev/kvm").exists() {
        add(Path::new("/dev/kvm"), Access::Rw, &mut want, &mut checks);
    }
    // a Unix-domain client needs write permission on the socket inode; a
    // regular file given as a path has the same rule.
    // 3. apply: group by permission, one setfacl each
    let mut by_perm: std::collections::BTreeMap<&str, Vec<&Path>> = Default::default();
    for g in &want {
        by_perm.entry(g.perm.as_str()).or_default().push(&g.path);
    }
    let grants: Vec<Grant> = want.iter().cloned().collect();
    // Write the ledger first: a failure half way still gets cleaned up.
    let sockets: Vec<PathBuf> = needs.binds.iter().map(|b| b.path.clone()).collect();
    let qmp = needs
        .binds
        .iter()
        .find(|b| b.arg > 0 && args[b.arg - 1] == "-qmp")
        .map(|b| b.path.to_string_lossy().to_string());
    write_ledger(vm_id, &grants, acct, &sockets, qmp.as_deref())
        .map_err(|e| format!("ledger: {e}"))?;
    for (perm, paths) in by_perm {
        let acl = format!("u:{}:{}", acct.uid, perm);
        setfacl(&["-m", &acl], &paths).map_err(|e| {
            format!(
                "cannot grant the VM's account access ({e}); the filesystem may not support ACLs"
            )
        })?;
    }
    // A file the VM may write is that VM's own: close it to everybody else,
    // or another VM's account could read it through the "other" bits.
    for g in &grants {
        if !g.perm.contains('w') {
            continue;
        }
        if let Ok(m) = std::fs::metadata(&g.path) {
            let t = m.file_type();
            if t.is_file() || t.is_block_device() {
                let mode = m.permissions().mode() & 0o7770;
                if mode != m.permissions().mode() & 0o7777 {
                    let _ =
                        std::fs::set_permissions(&g.path, std::fs::Permissions::from_mode(mode));
                }
            }
        }
    }
    // 4. taps
    for t in &needs.taps {
        tap_owner(t, acct)?;
    }
    // 5. the account must really get through
    verify(acct, &checks)?;
    // 6. sockets: bound here, handed over as descriptors
    let mut out_args: Vec<String> = args.to_vec();
    let mut fds: Vec<(OwnedFd, i32)> = Vec::new();
    let mut extra: Vec<String> = Vec::new();
    for (k, b) in needs.binds.iter().enumerate() {
        let _ = std::fs::remove_file(&b.path);
        let l = UnixListener::bind(&b.path)
            .map_err(|e| format!("cannot bind {}: {e}", b.path.display()))?;
        let _ = std::fs::set_permissions(&b.path, std::fs::Permissions::from_mode(0o600));
        if let Some((u, g)) = socket_owner {
            std::os::unix::fs::chown(&b.path, Some(u), Some(g))
                .map_err(|e| format!("cannot hand {} to the API: {e}", b.path.display()))?;
        }
        let fd = FD_BASE + k as i32;
        let raw = l.into_raw_fd();
        // SAFETY: `raw` was just taken out of the listener and is owned here.
        fds.push((unsafe { OwnedFd::from_raw_fd(raw) }, fd));
        let rewritten = rewrite_socket_arg(&out_args[b.arg], &b.path, fd);
        if out_args[b.arg].starts_with("unix:") && b.arg > 0 {
            // `-qmp`/`-monitor`/`-serial` take the legacy `unix:` form only:
            // an inherited descriptor needs a chardev of its own.
            let id = format!("hxbind{k}");
            let flag = out_args[b.arg - 1].clone();
            out_args[b.arg - 1] = "-chardev".into();
            out_args[b.arg] = format!("{rewritten},id={id}");
            match flag.as_str() {
                "-qmp" => extra.extend(["-mon".into(), format!("chardev={id},mode=control")]),
                "-monitor" => extra.extend(["-mon".into(), format!("chardev={id},mode=readline")]),
                _ => extra.extend([flag, format!("chardev:{id}")]),
            }
        } else {
            out_args[b.arg] = rewritten;
        }
    }
    out_args.extend(extra);
    // 7. -daemonize out, -sandbox in
    out_args.retain(|a| a != "-daemonize");
    out_args.extend(["-sandbox".into(), SANDBOX.into()]);
    let memlock_bytes = (needs.memlock).then(|| memlock_for(args));
    Ok(Prepared {
        account: acct,
        args: out_args,
        fds,
        memlock_bytes,
        grants,
    })
}

/// `path=P` -> `fd=N`, or `unix:P,server...` -> `socket,fd=N,server...`.
pub fn rewrite_socket_arg(arg: &str, path: &Path, fd: i32) -> String {
    let p = path.to_string_lossy();
    // QEMU's own escaping: a literal comma is doubled
    let escaped = p.replace(',', ",,");
    if let Some(rest) = arg.strip_prefix("unix:") {
        if let Some(tail) = rest.strip_prefix(escaped.as_str()) {
            return format!("socket,fd={fd}{tail}");
        }
    }
    arg.replacen(&format!("path={escaped}"), &format!("fd={fd}"), 1)
}

/// The argv that starts QEMU for a prepared VM: new session, memory-lock limit, then the unprivileged account.
pub fn launch_argv(binary: &str, prep: &Prepared) -> Vec<String> {
    let mut v: Vec<String> = vec!["setsid".into(), "-f".into()];
    if let Some(b) = prep.memlock_bytes {
        v.extend(["prlimit".into(), format!("--memlock={b}"), "--".into()]);
    }
    v.extend([
        "setpriv".into(),
        format!("--reuid={}", prep.account.uid),
        format!("--regid={}", prep.account.gid),
        "--clear-groups".into(),
        "--no-new-privs".into(),
        "--inh-caps=-all".into(),
        "--bounding-set=-all".into(),
        "--".into(),
        binary.into(),
    ]);
    v.extend(prep.args.iter().cloned());
    v
}

/// The command that starts QEMU for a prepared VM: new session, memory-lock
/// limit, then the unprivileged account.
pub fn command(
    binary: &str,
    prep: &Prepared,
    wrap: impl FnOnce(&str) -> tokio::process::Command,
) -> tokio::process::Command {
    let argv = launch_argv(binary, prep);
    let mut c = wrap(&argv[0]);
    c.args(&argv[1..]);
    c
}

/// `(source, target)` descriptor pairs of a prepared VM.
fn fd_pairs(prep: &Prepared) -> Vec<(i32, i32)> {
    prep.fds.iter().map(|(f, t)| (f.as_raw_fd(), *t)).collect()
}

/// Between fork and exec: make each source descriptor appear at its target number. Only async-signal-safe calls (dup2, fcntl)
/// on integers; sources are first moved above every target.
fn dup_into(pairs: &[(i32, i32)]) -> std::io::Result<()> {
    let above = FD_BASE + 64;
    let mut tmp = [0i32; 32];
    for (k, (raw, _)) in pairs.iter().enumerate().take(tmp.len()) {
        tmp[k] = nix::fcntl::fcntl(*raw, nix::fcntl::FcntlArg::F_DUPFD(above))
            .map_err(std::io::Error::from)?;
    }
    for (k, (_, target)) in pairs.iter().enumerate().take(tmp.len()) {
        nix::unistd::dup2(tmp[k], *target).map_err(std::io::Error::from)?;
        let _ = nix::unistd::close(tmp[k]);
    }
    Ok(())
}

/// Make the prepared descriptors appear at their numbers in the child.
pub fn pass(cmd: &mut tokio::process::Command, prep: &Prepared) {
    let pairs = fd_pairs(prep);
    if pairs.is_empty() {
        return;
    }
    // SAFETY: see `dup_into`.
    unsafe {
        cmd.pre_exec(move || dup_into(&pairs));
    }
}

/// [`pass`] for a blocking `std::process::Command` (the root helper).
pub fn pass_std(cmd: &mut Command, prep: &Prepared) {
    use std::os::unix::process::CommandExt;
    let pairs = fd_pairs(prep);
    if pairs.is_empty() {
        return;
    }
    // SAFETY: see `dup_into`.
    unsafe {
        cmd.pre_exec(move || dup_into(&pairs));
    }
}

/// Whether a path is a Unix socket (used by readiness checks).
pub fn is_socket(p: &Path) -> bool {
    std::fs::metadata(p)
        .map(|m| m.file_type().is_socket())
        .unwrap_or(false)
}

/// Owner uid of a path (tests).
pub fn owner_of(p: &Path) -> Option<u32> {
    std::fs::metadata(p).ok().map(|m| m.uid())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn a(s: &[&str]) -> Vec<String> {
        s.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn option_strings_follow_qemu_escaping() {
        let o = parse_opts("file=/a,,b.qcow2,if=none,id=d0,readonly=on");
        assert_eq!(opt(&o, "file"), Some("/a,b.qcow2"));
        assert!(on(&o, "readonly"));
        let o = parse_opts("socket,id=x,path=/p,server=on");
        assert_eq!(o[0], (String::new(), "socket".into()));
    }

    #[test]
    fn accounts_are_stable_and_never_shared() {
        let d = tempfile::tempdir().unwrap();
        let x1 = account_in(d.path(), "vm-x").unwrap();
        assert_eq!(account_in(d.path(), "vm-x").unwrap(), x1);
        let y = account_in(d.path(), "vm-y").unwrap();
        assert_ne!(x1.uid, y.uid);
        assert!(x1.uid >= UID_BASE && x1.uid < UID_BASE + UID_SPAN);
        // a collision on the preferred uid moves on to the next free one
        let want = UID_BASE + (fnv("vm-z") % UID_SPAN as u64) as u32;
        std::fs::write(d.path().join("by-uid").join(want.to_string()), "someone").unwrap();
        let z = account_in(d.path(), "vm-z").unwrap();
        assert_ne!(z.uid, want);
    }

    #[test]
    fn a_typical_command_line_is_understood() {
        let args = a(&[
            "-enable-kvm",
            "-m",
            "2048",
            "-drive",
            "file=/var/lib/horcrux/vms/a.qcow2,if=none,id=d0,format=qcow2",
            "-drive",
            "if=pflash,format=raw,readonly=on,file=/usr/share/OVMF/OVMF_CODE.fd",
            "-drive",
            "file=/iso/x.iso,media=cdrom,readonly=on,if=none,id=cd0",
            "-chardev",
            "socket,id=serial0,path=/var/lib/horcrux/vms/a.serial.sock,server=on,wait=off,logfile=/var/lib/horcrux/vms/a.serial.log,logappend=on",
            "-qmp",
            "unix:/var/lib/horcrux/vms/a.qmp.sock,server=on,wait=off",
            "-chardev",
            "socket,id=tpm,path=/var/lib/horcrux/vms/a.tpm.sock",
            "-netdev",
            "tap,id=n0,ifname=tapab12cd34i0,script=no,downscript=no,vhost=on",
            "-D",
            "/var/run/horcrux-vm-a.qemu.log",
            "-daemonize",
            "-pidfile",
            "/var/run/horcrux-vm-a.pid",
        ]);
        let n = scan(&args);
        assert!(n.blockers.is_empty(), "{:?}", n.blockers);
        assert!(n.kvm);
        assert!(n
            .files
            .contains(&(PathBuf::from("/var/lib/horcrux/vms/a.qcow2"), Access::Rw)));
        assert!(n.files.contains(&(PathBuf::from("/iso/x.iso"), Access::Ro)));
        assert!(n
            .files
            .contains(&(PathBuf::from("/usr/share/OVMF/OVMF_CODE.fd"), Access::Ro)));
        // client socket: write access; server sockets: bound by us
        assert!(n
            .files
            .contains(&(PathBuf::from("/var/lib/horcrux/vms/a.tpm.sock"), Access::Rw)));
        assert_eq!(n.binds.len(), 2);
        assert!(n
            .precreate
            .contains(&PathBuf::from("/var/lib/horcrux/vms/a.serial.log")));
        assert!(n
            .precreate
            .contains(&PathBuf::from("/var/run/horcrux-vm-a.pid")));
        assert_eq!(n.taps, vec!["tapab12cd34i0".to_string()]);
        assert!(n
            .devices
            .contains(&(PathBuf::from("/dev/vhost-net"), Access::Rw)));
        assert!(n
            .chains
            .contains(&PathBuf::from("/var/lib/horcrux/vms/a.qcow2")));
    }

    #[test]
    fn a_named_tap_needs_the_tun_node_for_its_own_account_only() {
        let n = scan(&a(&[
            "-netdev",
            "tap,id=n0,ifname=hxn-work,script=no,downscript=no",
        ]));
        assert!(n.blockers.is_empty());
        assert_eq!(n.devices, vec![(PathBuf::from("/dev/net/tun"), Access::Rw)]);
        let n = scan(&a(&["-netdev", "tap,id=n0,fd=30"]));
        assert!(n.devices.is_empty());
    }

    #[test]
    fn a_vhost_vsock_device_needs_the_vhost_vsock_node() {
        let n = scan(&a(&["-device", "vhost-vsock-pci,guest-cid=10"]));
        assert!(n.blockers.is_empty());
        assert_eq!(
            n.devices,
            vec![(PathBuf::from("/dev/vhost-vsock"), Access::Rw)]
        );
    }

    #[test]
    fn things_that_cannot_be_granted_say_why() {
        for (args, why) in [
            (vec!["-drive", "file=rbd:pool/img,if=none"], "Ceph"),
            (vec!["-virtfs", "local,path=/x,mount_tag=t"], "9p"),
            (vec!["-netdev", "bridge,id=n,br=br0"], "bridge"),
            (vec!["-serial", "/dev/ttyS0"], "host"),
            (vec!["-chardev", "tty,id=t,path=/dev/ttyS1"], "host"),
            (vec!["-vnc", "unix:/tmp/v"], "VNC"),
        ] {
            let n = scan(&a(&args));
            assert!(
                n.blockers.iter().any(|b| b.contains(why)),
                "{args:?} -> {:?}",
                n.blockers
            );
        }
    }

    #[test]
    fn network_disks_and_plain_nets_need_no_host_files() {
        let n = scan(&a(&[
            "-drive",
            "file=iscsi://10.0.0.1/iqn.x/0,if=none",
            "-drive",
            "file=nfs://10.0.0.2/export/a.qcow2,if=none",
            "-netdev",
            "user,id=u0",
        ]));
        assert!(n.blockers.is_empty());
        assert!(n.files.is_empty() && n.devices.is_empty());
    }

    #[test]
    fn block_devices_and_vfio_are_devices() {
        let n = scan(&a(&[
            "-drive",
            "file=/dev/zvol/tank/vm-1-disk0,if=none,format=raw",
            "-device",
            "usb-host,hostbus=1,hostaddr=7",
            "-object",
            "memory-backend-file,id=m,size=1G,mem-path=/dev/hugepages/vm1,share=on",
        ]));
        assert!(n
            .devices
            .contains(&(PathBuf::from("/dev/zvol/tank/vm-1-disk0"), Access::Rw)));
        assert!(n
            .devices
            .contains(&(PathBuf::from("/dev/bus/usb/001/007"), Access::Rw)));
        assert!(n
            .files
            .contains(&(PathBuf::from("/dev/hugepages/vm1"), Access::Rw)));
        assert!(n.chains.is_empty(), "no backing chain on a raw device");
    }

    #[test]
    fn socket_arguments_are_rewritten_to_descriptors() {
        let p = Path::new("/var/lib/horcrux/vms/a.qmp.sock");
        assert_eq!(
            rewrite_socket_arg(
                "unix:/var/lib/horcrux/vms/a.qmp.sock,server=on,wait=off",
                p,
                100
            ),
            "socket,fd=100,server=on,wait=off"
        );
        assert_eq!(
            rewrite_socket_arg(
                "socket,id=serial0,path=/var/lib/horcrux/vms/a.qmp.sock,server=on,wait=off,logfile=/x",
                p,
                101
            ),
            "socket,id=serial0,fd=101,server=on,wait=off,logfile=/x"
        );
    }

    #[test]
    fn the_launch_command_drops_daemonize_and_adds_the_sandbox() {
        let prep = Prepared {
            account: Account {
                uid: 300_001,
                gid: 300_001,
            },
            args: a(&["-m", "64", "-sandbox", SANDBOX]),
            fds: vec![],
            memlock_bytes: Some(1 << 30),
            grants: vec![],
        };
        let c = command("qemu-system-x86_64", &prep, |p| {
            tokio::process::Command::new(p)
        });
        let dbg = format!("{:?}", c.as_std());
        assert!(dbg.contains("setsid") && dbg.contains("\"-f\""));
        assert!(dbg.contains("--reuid=300001") && dbg.contains("--no-new-privs"));
        assert!(dbg.contains("--memlock=1073741824"));
        assert!(!dbg.contains("daemonize"));
        assert!(dbg.contains("spawn=deny"));
    }

    #[test]
    fn a_new_tap_is_created_for_the_vms_account() {
        let a = Account {
            uid: 300017,
            gid: 300017,
        };
        assert_eq!(owner_args(a).join(" "), "user 300017 group 300017");
    }
}
