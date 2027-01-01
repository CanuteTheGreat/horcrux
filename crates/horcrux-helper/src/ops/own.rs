//! What the storage operations know about *whose* a thing is, and whether it is in use. Everything here is read from facts only
//! root can create: the helper's own mark on a dataset (`horcrux:managed`, a ZFS user property set locally), the VM ledger the
//! helper writes at VM start, and the disk-owner records the helper writes when it creates a VM's volume. The API's own database
//! is never consulted: a taken-over API cannot make something "managed" or "free" by writing to it.
use super::{Ctx, OpError};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// Where the storage tools are looked for (production: `$PATH` of the helper, completed with the sbin directories).
#[derive(Debug, Clone)]
pub struct StorageEnv {
    /// empty = `$HORCRUX_ZFS_BIN` or `zfs`
    pub zfs: Vec<String>,
    pub zpool: Vec<String>,
    /// empty = `$HORCRUX_QEMU_IMG_BIN` or `qemu-img`
    pub qemu_img: Vec<String>,
    /// empty = genisoimage, mkisofs, xorriso from `$PATH`; tests list stand-ins (matched by name suffix)
    pub iso_tools: Vec<String>,
    /// empty = `mount`, `umount`, `showmount` from `$PATH`; tests list stand-ins
    pub mount_tool: Vec<String>,
    pub umount_tool: Vec<String>,
    pub showmount_tool: Vec<String>,
    pub gluster_tool: Vec<String>,
    /// empty = `ovs-vsctl` / `ovs-ofctl` from `$PATH`
    pub ovs_vsctl: Vec<String>,
    pub ovs_ofctl: Vec<String>,
    /// empty = `lvs`, `lvcreate`, ... from `$PATH`; tests give a stand-in script that takes the verb as its first argument
    pub lvm_prefix: Vec<String>,
    /// `/dev`
    pub dev_root: PathBuf,
    /// empty = `btrfs` from `$PATH`
    pub btrfs_tool: Vec<String>,
    /// empty = `$HORCRUX_RBD_BIN` or `rbd`; `$HORCRUX_CEPH_BIN` or `ceph`
    pub rbd_tool: Vec<String>,
    pub ceph_tool: Vec<String>,
    /// `/sys/bus/rbd/devices` and `/dev`
    pub sys_rbd: PathBuf,
    pub dev_dir: PathBuf,
    /// SAN tools (`iscsiadm`, `targetcli`, `nvme`, `multipath`, `vgs`, ...): a directory to take them from instead of `$PATH` (tests)
    pub san_tool_dir: Option<PathBuf>,
    /// `/`: the tree `/etc/lvm`, `/etc/sanlock`, `/etc/nvme`, `/var/lib/iscsi` are below (tests)
    pub root: PathBuf,
    /// tests only: the device in a disk guard is a plain file, not a block device
    pub allow_nonblock: bool,
    pub proc_mounts: PathBuf,
    /// `/proc/self/mountinfo` (device numbers of mounts)
    pub proc_mountinfo: PathBuf,
    pub proc_swaps: PathBuf,
    /// `/sys/class/block`
    pub sys_block: PathBuf,
    /// `/dev/zvol`
    pub dev_zvol: PathBuf,
}

impl StorageEnv {
    pub fn system() -> StorageEnv {
        StorageEnv {
            zfs: vec![],
            zpool: vec![],
            qemu_img: vec![],
            iso_tools: vec![],
            mount_tool: vec![],
            umount_tool: vec![],
            showmount_tool: vec![],
            gluster_tool: vec![],
            ovs_vsctl: vec![],
            ovs_ofctl: vec![],
            lvm_prefix: vec![],
            dev_root: "/dev".into(),
            btrfs_tool: vec![],
            rbd_tool: vec![],
            ceph_tool: vec![],
            sys_rbd: "/sys/bus/rbd/devices".into(),
            dev_dir: "/dev".into(),
            san_tool_dir: None,
            root: "/".into(),
            allow_nonblock: false,
            proc_mounts: "/proc/mounts".into(),
            proc_mountinfo: "/proc/self/mountinfo".into(),
            proc_swaps: "/proc/swaps".into(),
            sys_block: "/sys/class/block".into(),
            dev_zvol: "/dev/zvol".into(),
        }
    }
}

/// A root API that runs the operations in its own process (`Ctx::direct`, the switch off) keeps the `$PATH` its tools were found
/// with before the helper existed; the daemon always uses the fixed list below.
static INHERIT_PATH: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn inherit_path() {
    INHERIT_PATH.store(true, std::sync::atomic::Ordering::Relaxed);
}

pub fn tool_path() -> String {
    if INHERIT_PATH.load(std::sync::atomic::Ordering::Relaxed) {
        if let Ok(p) = std::env::var("PATH") {
            if !p.is_empty() {
                return p;
            }
        }
    }
    PATH.to_string()
}

const PATH: &str = "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin";
/// An answer is cut here: it has to fit in one reply frame.
pub const MAX_OUT: usize = 48 * 1024;

/// Run one program with a fixed environment and no input; stdout on success, the tool's stderr as the error.
pub fn run(tool: &[String], args: &[&str]) -> Result<String, OpError> {
    run_env(tool, args, &[])
}

/// The result of a tool that ran: its exit status and both streams (cut), for callers that read the text of a failure.
pub struct Raw {
    pub ok: bool,
    pub stdout: String,
    pub stderr: String,
}

impl Raw {
    pub fn json(&self) -> serde_json::Value {
        serde_json::json!({"ok": self.ok, "stdout": self.stdout, "stderr": self.stderr})
    }
}

fn cut(b: &[u8]) -> String {
    cut_to(b, MAX_OUT)
}

fn cut_to(b: &[u8], limit: usize) -> String {
    let mut s = String::from_utf8_lossy(b).to_string();
    if s.len() > limit {
        let mut c = limit;
        while !s.is_char_boundary(c) {
            c -= 1;
        }
        s.truncate(c);
    }
    s
}

/// A SAN tool by name: from the test directory, else the name (looked up in `$PATH`).
pub fn san_tool(ctx: &Ctx, name: &str) -> Vec<String> {
    match &ctx.store.san_tool_dir {
        Some(d) => vec![d.join(name).display().to_string()],
        None => vec![name.to_string()],
    }
}

/// Run one program with a fixed environment, no input and a deadline; never fails on a non-zero exit (the caller reads `ok`).
pub fn run_raw(tool: &[String], args: &[&str], secs: u32) -> Result<Raw, OpError> {
    run_capture(tool, args, secs, false)
}

pub(super) fn run_capture(
    tool: &[String],
    args: &[&str],
    secs: u32,
    firewall: bool,
) -> Result<Raw, OpError> {
    run_capture_env(tool, args, secs, firewall, &[])
}

pub(super) fn run_capture_env(
    tool: &[String],
    args: &[&str],
    secs: u32,
    firewall: bool,
    env: &[(&str, &str)],
) -> Result<Raw, OpError> {
    run_capture_limit(tool, args, secs, firewall, env, MAX_OUT)
}

/// As [`run_raw`], but the text is kept up to 1 MiB (an operation that shrinks a big answer itself, such as a cluster dump).
pub fn run_raw_big(tool: &[String], args: &[&str], secs: u32) -> Result<Raw, OpError> {
    run_capture_limit(tool, args, secs, false, &[], 1 << 20)
}

fn run_capture_limit(
    tool: &[String],
    args: &[&str],
    secs: u32,
    firewall: bool,
    env: &[(&str, &str)],
    limit: usize,
) -> Result<Raw, OpError> {
    use std::io::Read;
    let mut child = Command::new(&tool[0])
        .args(&tool[1..])
        .args(args)
        .env_clear()
        .envs(env.iter().copied())
        .env("PATH", tool_path())
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| OpError::failed(format!("{}: {e}", tool[0])))?;
    let mut so = child.stdout.take().expect("piped");
    let mut se = child.stderr.take().expect("piped");
    let t1 = std::thread::spawn(move || {
        if firewall {
            return super::services::firewall_tail(so);
        }
        let mut b = Vec::new();
        let _ = so.by_ref().take(1 << 20).read_to_end(&mut b);
        b
    });
    let t2 = std::thread::spawn(move || {
        let mut b = Vec::new();
        let _ = se.by_ref().take(1 << 20).read_to_end(&mut b);
        b
    });
    let end = std::time::Instant::now() + std::time::Duration::from_secs(secs.max(1) as u64);
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break Some(s),
            Ok(None) if std::time::Instant::now() < end => {
                std::thread::sleep(std::time::Duration::from_millis(20))
            }
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
            Err(e) => return Err(OpError::failed(format!("{}: {e}", tool[0]))),
        }
    };
    let (out, err) = (t1.join().unwrap_or_default(), t2.join().unwrap_or_default());
    match status {
        Some(s) => Ok(Raw {
            ok: s.success(),
            stdout: cut_to(&out, limit),
            stderr: cut(&err),
        }),
        None => Err(OpError::failed(format!(
            "{} did not finish within {secs}s",
            tool[0]
        ))),
    }
}

/// As [`run`], with extra environment variables (a secret goes here, never into the argument list).
pub fn run_env(tool: &[String], args: &[&str], env: &[(&str, &str)]) -> Result<String, OpError> {
    run_cmd(tool, args, env, false)
}

/// As [`run`], at idle CPU and IO priority: the work of an import, which must not slow the host's guests.
pub fn run_idle(tool: &[String], args: &[&str]) -> Result<String, OpError> {
    run_cmd(tool, args, &[], true)
}

/// A function that is told the percentage (0 to 100) of the running operation.
pub type ProgressSink = Box<dyn FnMut(f32)>;

thread_local! {
    /// Where the running operation of this thread reports how far it is (percent). The connection (or the in-process client) sets it.
    static PROGRESS: std::cell::RefCell<Option<ProgressSink>> = const { std::cell::RefCell::new(None) };
}

/// Install (or remove) the progress sink of the operation this thread is about to run.
pub fn set_progress_sink(sink: Option<ProgressSink>) {
    PROGRESS.with(|p| *p.borrow_mut() = sink);
}

fn progress_wanted() -> bool {
    PROGRESS.with(|p| p.borrow().is_some())
}

fn report_progress(pct: f32) {
    PROGRESS.with(|p| {
        if let Some(f) = p.borrow_mut().as_mut() {
            f(pct)
        }
    });
}

/// The last `(12.34/100%)` of what `qemu-img -p` has written so far (`\r` separated, no line ends).
pub fn parse_progress(text: &str) -> Option<f32> {
    let end = text.rfind("/100%)")?;
    let head = &text[..end];
    let start = head.rfind('(')?;
    head[start + 1..]
        .trim()
        .parse::<f32>()
        .ok()
        .filter(|p| (0.0..=100.0).contains(p))
}

/// Whether the operation's caller listens to progress: a tool that prints it (`qemu-img convert -p`) is then asked to.
pub fn wants_progress() -> bool {
    progress_wanted()
}

/// As [`run`] / [`run_idle`] for a tool that prints `(NN.NN/100%)` on its standard output (`qemu-img convert -p`): every whole
/// percent gained is sent to the progress sink of this thread. No deadline, as with [`run`].
pub fn run_progress(tool: &[String], args: &[&str], idle: bool) -> Result<String, OpError> {
    use std::io::Read;
    let mut c = Command::new(&tool[0]);
    c.args(&tool[1..])
        .args(args)
        .env_clear()
        .env("PATH", tool_path())
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if idle {
        idle_priority(&mut c);
    }
    let mut child = c
        .spawn()
        .map_err(|e| OpError::failed(format!("{}: {e}", tool[0])))?;
    let mut se = child.stderr.take().expect("piped");
    let t = std::thread::spawn(move || {
        let mut b = Vec::new();
        let _ = se.by_ref().take(1 << 20).read_to_end(&mut b);
        b
    });
    let mut so = child.stdout.take().expect("piped");
    let (mut buf, mut window, mut last) = ([0u8; 512], String::new(), -1i32);
    loop {
        let n = so.read(&mut buf).unwrap_or(0);
        if n == 0 {
            break;
        }
        window.push_str(&String::from_utf8_lossy(&buf[..n]));
        if let Some(p) = parse_progress(&window) {
            if p as i32 > last {
                last = p as i32;
                report_progress(p);
            }
        }
        // only the tail can hold the start of the next figure
        if window.len() > 64 {
            let mut cut = window.len() - 32;
            while !window.is_char_boundary(cut) {
                cut += 1;
            }
            window.drain(..cut);
        }
    }
    let status = child
        .wait()
        .map_err(|e| OpError::failed(format!("{}: {e}", tool[0])))?;
    let err = t.join().unwrap_or_default();
    if status.success() {
        Ok(String::new())
    } else {
        let mut argv: Vec<&str> = tool[1..].iter().map(String::as_str).collect();
        argv.extend_from_slice(args);
        let err: String = String::from_utf8_lossy(&err)
            .trim()
            .chars()
            .take(600)
            .collect();
        Err(OpError::failed(format!(
            "{} {}: {err}",
            tool[0],
            argv.join(" ")
        )))
    }
}

/// CPU niceness 19 and the idle IO class, set by the process itself between fork and exec (no `nice`, no `ionice`).
pub fn idle_priority(c: &mut Command) {
    use std::os::unix::process::CommandExt;
    // SAFETY: only async-signal-safe system calls in the hook
    unsafe {
        c.pre_exec(|| {
            nix::libc::setpriority(nix::libc::PRIO_PROCESS, 0, 19);
            // IOPRIO_WHO_PROCESS, this process, class IDLE (3) in the top bits
            nix::libc::syscall(nix::libc::SYS_ioprio_set, 1, 0, 3 << 13);
            Ok(())
        });
    }
}

/// Open `path` with no symbolic link anywhere on the way (`openat2`, `RESOLVE_NO_SYMLINKS`): for directories the API account can
/// change, where a component could be swapped for a link between a check and the open.
pub fn open_nosym(path: &Path, flags: i32, mode: u32) -> std::io::Result<std::fs::File> {
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::io::FromRawFd;
    #[repr(C)]
    struct OpenHow {
        flags: u64,
        mode: u64,
        resolve: u64,
    }
    const SYS_OPENAT2: nix::libc::c_long = 437;
    const RESOLVE_NO_MAGICLINKS: u64 = 0x02;
    const RESOLVE_NO_SYMLINKS: u64 = 0x04;
    let c = std::ffi::CString::new(path.as_os_str().as_bytes())
        .map_err(|_| std::io::Error::other("path with NUL"))?;
    let how = OpenHow {
        flags: (flags | nix::libc::O_CLOEXEC | nix::libc::O_NOFOLLOW) as u64,
        mode: mode as u64,
        resolve: RESOLVE_NO_SYMLINKS | RESOLVE_NO_MAGICLINKS,
    };
    // SAFETY: a plain system call with a NUL-terminated path and a struct that lives through the call
    let fd = unsafe {
        nix::libc::syscall(
            SYS_OPENAT2,
            nix::libc::AT_FDCWD,
            c.as_ptr(),
            &how as *const OpenHow,
            std::mem::size_of::<OpenHow>(),
        )
    };
    if fd < 0 {
        let e = std::io::Error::last_os_error();
        // a kernel or a system call filter without openat2: the same guarantee, one component at a time
        if matches!(
            e.raw_os_error(),
            Some(nix::libc::ENOSYS) | Some(nix::libc::EPERM)
        ) {
            return open_nosym_walk(path, flags, mode);
        }
        return Err(e);
    }
    // SAFETY: `fd` is a new descriptor that nothing else owns
    Ok(unsafe { std::fs::File::from_raw_fd(fd as i32) })
}

/// The fallback of [`open_nosym`]: every component is opened relative to the one before with `O_NOFOLLOW`, so a link anywhere fails.
fn open_nosym_walk(path: &Path, flags: i32, mode: u32) -> std::io::Result<std::fs::File> {
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::io::FromRawFd;
    let names: Vec<&std::ffi::OsStr> = path
        .components()
        .filter_map(|c| match c {
            std::path::Component::Normal(n) => Some(n),
            _ => None,
        })
        .collect();
    if !path.is_absolute() || names.is_empty() {
        return Err(std::io::Error::other("not an absolute path"));
    }
    let open = |dir: i32, name: &std::ffi::OsStr, fl: i32| -> std::io::Result<i32> {
        let c = std::ffi::CString::new(name.as_bytes())
            .map_err(|_| std::io::Error::other("path with NUL"))?;
        // SAFETY: a plain openat with a NUL-terminated name
        let fd = unsafe {
            nix::libc::openat(
                dir,
                c.as_ptr(),
                fl | nix::libc::O_CLOEXEC | nix::libc::O_NOFOLLOW,
                mode,
            )
        };
        if fd < 0 {
            Err(std::io::Error::last_os_error())
        } else {
            Ok(fd)
        }
    };
    // SAFETY: opening the root directory by name
    let mut cur = unsafe {
        nix::libc::open(
            c"/".as_ptr(),
            nix::libc::O_RDONLY | nix::libc::O_DIRECTORY | nix::libc::O_CLOEXEC,
        )
    };
    if cur < 0 {
        return Err(std::io::Error::last_os_error());
    }
    for (i, n) in names.iter().enumerate() {
        let last = i + 1 == names.len();
        let fl = if last {
            flags
        } else {
            nix::libc::O_RDONLY | nix::libc::O_DIRECTORY
        };
        let r = open(cur, n, fl);
        // SAFETY: `cur` is a descriptor this function owns
        unsafe { nix::libc::close(cur) };
        cur = r?;
    }
    // SAFETY: `cur` is a new descriptor that nothing else owns
    Ok(unsafe { std::fs::File::from_raw_fd(cur) })
}

fn run_cmd(
    tool: &[String],
    args: &[&str],
    env: &[(&str, &str)],
    idle: bool,
) -> Result<String, OpError> {
    let mut c = Command::new(&tool[0]);
    c.args(&tool[1..])
        .args(args)
        .env_clear()
        .env("PATH", tool_path())
        .env("LC_ALL", "C")
        .envs(env.iter().copied())
        .stdin(Stdio::null());
    if idle {
        idle_priority(&mut c);
    }
    let out = c
        .output()
        .map_err(|e| OpError::failed(format!("{}: {e}", tool[0])))?;
    if out.status.success() {
        let mut s = String::from_utf8_lossy(&out.stdout).to_string();
        if s.len() > MAX_OUT {
            let mut cut = MAX_OUT;
            while !s.is_char_boundary(cut) {
                cut -= 1;
            }
            s.truncate(cut);
        }
        Ok(s)
    } else {
        let mut argv: Vec<&str> = tool[1..].iter().map(String::as_str).collect();
        argv.extend_from_slice(args);
        let err: String = String::from_utf8_lossy(&out.stderr)
            .trim()
            .chars()
            .take(600)
            .collect();
        Err(OpError::failed(format!(
            "{} {}: {err}",
            tool[0],
            argv.join(" ")
        )))
    }
}

// ---------------------------------------------------------------------------------------------
// Disk-owner records: which VM a volume was created for (written by the helper, root-owned).
// ---------------------------------------------------------------------------------------------

fn owner_dir(ctx: &Ctx) -> PathBuf {
    ctx.policy
        .sidecar_dir
        .join(".isolation")
        .join("disk-owners")
}

fn owner_file(ctx: &Ctx, device: &Path) -> Option<PathBuf> {
    let name = device.to_str()?.replace('%', "%25").replace('/', "%2F");
    (name.len() <= 200).then(|| owner_dir(ctx).join(name))
}

/// The real path of a disk or volume (a zvol link resolves to `/dev/zdN`), or the path itself when it does not exist (yet).
pub fn canon(p: &Path) -> PathBuf {
    std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf())
}

/// Record that `device` was made for `vm`. The record is keyed by the name the volume is known by (`/dev/zvol/tank/x`): that is what
/// a QEMU command line carries, and what stays stable when the node appears and disappears.
pub fn record_owner(ctx: &Ctx, device: &Path, vm: &str) -> Result<(), OpError> {
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    let d = owner_dir(ctx);
    std::fs::create_dir_all(&d).map_err(|e| OpError::failed(format!("{}: {e}", d.display())))?;
    let _ = std::fs::set_permissions(&d, std::fs::Permissions::from_mode(0o700));
    let f = owner_file(ctx, device).ok_or_else(|| OpError::refused("device name too long"))?;
    let tmp = f.with_extension("new");
    let _ = std::fs::remove_file(&tmp);
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create_new(true).mode(0o600);
    use std::io::Write;
    o.open(&tmp)
        .and_then(|mut h| h.write_all(vm.as_bytes()))
        .and_then(|_| std::fs::rename(&tmp, &f))
        .map_err(|e| OpError::failed(format!("owner record {}: {e}", f.display())))
}

pub fn owner_of(ctx: &Ctx, device: &Path) -> Option<String> {
    let f = owner_file(ctx, device)?;
    std::fs::read_to_string(f)
        .ok()
        .map(|s| s.trim().to_string())
}

pub fn forget_owner(ctx: &Ctx, device: &Path) {
    if let Some(f) = owner_file(ctx, device) {
        let _ = std::fs::remove_file(f);
    }
}

/// `Some(reason)` when something holds the block device: a running VM (its ledger), a mount, swap, or another block device stacked
/// on it (device-mapper, md, a partition table entry holding it).
pub fn device_in_use(ctx: &Ctx, dev: &Path) -> Option<String> {
    let real = canon(dev);
    for p in horcrux_isolate::rw_paths_of_other_vms("") {
        if canon(&p) == real {
            return Some(format!("{} is open in a running VM", dev.display()));
        }
    }
    for table in [&ctx.store.proc_mounts, &ctx.store.proc_swaps] {
        if let Ok(t) = std::fs::read_to_string(table) {
            for l in t.lines() {
                let first = l.split_whitespace().next().unwrap_or("");
                if first.starts_with('/') && canon(Path::new(first)) == real {
                    return Some(format!("{} is mounted or used as swap", dev.display()));
                }
            }
        }
    }
    if let Some(n) = real.file_name() {
        let h = ctx.store.sys_block.join(n).join("holders");
        if std::fs::read_dir(&h).is_ok_and(|mut d| d.next().is_some()) {
            return Some(format!(
                "{} is used by another block device (device-mapper, md, ...)",
                dev.display()
            ));
        }
    }
    None
}

/// Every device name that has a record for `vm` (for `vm_forget`).
pub fn owned_by(ctx: &Ctx, vm: &str) -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Ok(rd) = std::fs::read_dir(owner_dir(ctx)) {
        for e in rd.flatten() {
            if std::fs::read_to_string(e.path()).is_ok_and(|s| s.trim() == vm) {
                out.push(e.path());
            }
        }
    }
    out
}

pub fn forget_all_of(ctx: &Ctx, vm: &str) {
    for f in owned_by(ctx, vm) {
        let _ = std::fs::remove_file(f);
    }
}

/// Is a VM with this id running through the helper (it has a ledger)?
pub fn vm_is_running(vm: &str) -> bool {
    horcrux_isolate::ledger(vm).is_some()
}

/// Why a whole disk must not be written, or the disk's real path. The guard of every operation that writes a whole disk
/// (`zpool_create`, `disk_wipe`): see [`super::diskguard`].
pub fn disk_guard(ctx: &Ctx, dev: &crate::proto::AbsPath) -> Result<PathBuf, OpError> {
    super::diskguard::guard(ctx, dev)
}
