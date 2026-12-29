//! Family 1, VM start: launch and stop QEMU as the VM's own account, hand out and take back ACL grants.
//!
//! What the helper does NOT take on trust, whatever the API says:
//! * the binary: one of the policy's QEMU binaries;
//! * every path on the command line (`horcrux_isolate::scan` reads them, the policy decides): disks below the policy's roots,
//!   no symbolic links, no directory the API can write, device nodes from the allow list only;
//! * runtime files: pidfile and log are `<run_dir>/horcrux-vm-<this id>.*`, the log is opened here and handed to QEMU as stderr;
//! * sockets QEMU listens on: bound here, below the policy's socket roots, never over an existing non-socket, never over a
//!   socket or file another running VM holds (its ledger);
//! * the account: the VM's own reserved uid, never a number from the request; QEMU runs under seccomp, `no_new_privs`, no caps.
//!
//! A VM that cannot run unprivileged (`scan` blockers: a Ceph keyring, a 9p share, a vhost-net...) is refused with `needs_root`:
//! the helper has no root fallback, the unprivileged API reports the reason.
use super::{own, Ctx, OpError, OpResult};
use crate::paths::{self, Kind, Want};
use crate::policy::DiskOwnerMode;
use crate::proto::{AbsPath, Access, VmId};
use horcrux_isolate as iso;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// Flags a generated command line never has and that reach outside what the checks understand.
const DENIED_FLAGS: &[&str] = &[
    "-readconfig",
    "-writeconfig",
    "-plugin",
    "-L",
    "-loadvm",
    "-add-fd",
    "-gdb",
    "-s",
    "-debugcon",
    "-fw_cfg",
    "-parallel",
    "-semihosting",
    "-semihosting-config",
    "-run-with",
    "-runas",
    "-chroot",
    "-name-file",
    "-trace",
    "-icount-file",
    "-drive-file",
    "-fsdev",
    "-virtfs",
    "-bt",
    "-tpmdev-file",
    "-uuid-file",
    "-watchdog-action-file",
];

/// Option keys whose value is a host path; every such value on the command line must be one `scan` knows.
const PATH_KEYS: &[&str] = &[
    "file",
    "path",
    "filename",
    "mem-path",
    "logfile",
    "script",
    "downscript",
    "helper",
    "romfile",
    "rendernode",
    "sysfsdev",
    "dir",
    "data-file",
    "cert",
    "key",
    "vhostfd-path",
    "pidfile",
];

fn pidfile(ctx: &Ctx, vm: &VmId) -> PathBuf {
    ctx.policy
        .run_dir
        .join(format!("horcrux-vm-{}.pid", vm.as_str()))
}
fn qemu_log(ctx: &Ctx, vm: &VmId) -> PathBuf {
    ctx.policy
        .run_dir
        .join(format!("horcrux-vm-{}.qemu.log", vm.as_str()))
}

fn base_flag(a: &str) -> &str {
    // QEMU accepts `--flag` for `-flag`
    a.strip_prefix("--")
        .map(|r| if r.is_empty() { a } else { &a[1..] })
        .unwrap_or(a)
}

/// Absolute paths named by a `key=/path` option inside `arg` (QEMU's `,,` escape respected).
fn path_values(arg: &str) -> Vec<String> {
    let mut out = Vec::new();
    for (k, v) in iso::parse_opts(arg) {
        if PATH_KEYS.contains(&k.as_str()) && v.starts_with('/') {
            out.push(v.clone());
        }
        // unix:/path,server (legacy -qmp/-monitor/-serial)
        if k.is_empty() || k == "unix" {
            if let Some(p) = v.strip_prefix("unix:") {
                out.push(p.to_string());
            }
        }
    }
    out
}

/// The real file behind `binary` when it is one of the policy's QEMU binaries: both sides are resolved first (`/bin/qemu-...` and
/// `/usr/bin/qemu-...` are one file on a merged-/usr system), and the caller executes the resolved path that was checked.
fn listed_binary(ctx: &Ctx, binary: &Path) -> Option<PathBuf> {
    let real = std::fs::canonicalize(binary).ok();
    let listed =
        ctx.policy.qemu_binaries.iter().any(|b| {
            b.as_path() == binary || real.is_some() && std::fs::canonicalize(b).ok() == real
        });
    // the resolved path when there is one (a symlink swapped after the check then changes nothing), else the listed name itself
    listed.then(|| real.unwrap_or_else(|| binary.to_path_buf()))
}

/// The whole command-line check (see the module comment). `Ok(needs)` is what `scan` found, for the grants.
fn verify(ctx: &Ctx, vm: &VmId, binary: &AbsPath, args: &[String]) -> Result<iso::Needs, OpError> {
    verify_claims(ctx, vm, binary, args).map(|(n, _)| n)
}

/// `verify`, and the disks this start would make the VM's own (no owner record yet, policy `claim`).
fn verify_claims(
    ctx: &Ctx,
    vm: &VmId,
    binary: &AbsPath,
    args: &[String],
) -> Result<(iso::Needs, Vec<PathBuf>), OpError> {
    if listed_binary(ctx, binary.as_path()).is_none() {
        return Err(OpError::refused(format!(
            "{} is not a QEMU binary the policy lists",
            binary.as_str()
        )));
    }
    // flags
    for a in args {
        if a.starts_with('-') && DENIED_FLAGS.contains(&base_flag(a)) {
            return Err(OpError::refused(format!("QEMU option {a} is not allowed")));
        }
    }
    let mut i = 0;
    while i < args.len() {
        if base_flag(&args[i]) == "-incoming" {
            let v = args.get(i + 1).map(String::as_str).unwrap_or("");
            if !(v == "defer" || v.starts_with("tcp:") || v.starts_with("rdma:")) {
                return Err(OpError::refused("-incoming may only be defer or tcp:"));
            }
        }
        i += 1;
    }
    let needs = iso::scan(args);
    if let Some(b) = needs.blockers.first() {
        return Err(OpError::needs_root(format!(
            "this VM cannot run unprivileged: {b}"
        )));
    }
    let others: BTreeSet<PathBuf> = iso::rw_paths_of_other_vms(vm.as_str())
        .into_iter()
        .collect();
    let held_by_other = |p: &Path| others.contains(p);
    let mut known: BTreeSet<String> = BTreeSet::new();
    let mut disks: Vec<PathBuf> = Vec::new();
    for (p, a) in &needs.files {
        let want = if *a == iso::Access::Rw {
            Want::Rw
        } else {
            Want::Ro
        };
        // a socket QEMU connects to (a chardev client) is a socket, anything else a disk-like file
        let real = if p.exists()
            && std::fs::symlink_metadata(p)
                .map(|m| std::os::unix::fs::FileTypeExt::is_socket(&m.file_type()))
                .unwrap_or(false)
        {
            paths::check(&ctx.policy, p, Kind::Socket, want)
        } else {
            paths::check(&ctx.policy, p, Kind::File, want)
        }
        .map_err(OpError::refused)?;
        if want == Want::Rw && held_by_other(&real) {
            return Err(OpError::refused(format!(
                "{} is in use by another VM",
                p.display()
            )));
        }
        known.insert(p.to_string_lossy().into());
        if want == Want::Rw && !socket_path(p) {
            disks.push(p.clone());
        }
    }
    for (p, a) in &needs.devices {
        let want = if *a == iso::Access::Rw {
            Want::Rw
        } else {
            Want::Ro
        };
        paths::check(&ctx.policy, p, Kind::File, want).map_err(OpError::refused)?;
        known.insert(p.to_string_lossy().into());
        if want == Want::Rw {
            disks.push(p.clone());
        }
    }
    let mut claims = Vec::new();
    for d in &disks {
        match own::owner_of(ctx, d) {
            Some(o) if o == vm.as_str() => {}
            Some(o) => {
                return Err(OpError::refused(format!(
                    "{} was made for VM {o}, not for {}: the helper does not start a VM on another VM's disk",
                    d.display(),
                    vm.as_str()
                )))
            }
            None if ctx.policy.disk_owner == DiskOwnerMode::Require => {
                return Err(OpError::refused(format!(
                    "{} has no owner record (policy disk_owner = \"require\": disks are made for their VM through the helper)",
                    d.display()
                )))
            }
            None => claims.push(d.clone()),
        }
    }
    for p in &needs.chains {
        paths::check(&ctx.policy, p, Kind::File, Want::Ro).map_err(OpError::refused)?;
    }
    // files QEMU writes and the helper creates: this VM's own pidfile and log, or a file below a policy root
    for p in &needs.precreate {
        let s = p.to_string_lossy().to_string();
        if p.parent() == Some(ctx.policy.run_dir.as_path()) {
            if p != &pidfile(ctx, vm) && p != &qemu_log(ctx, vm) {
                return Err(OpError::refused(format!(
                    "{s} is not this VM's runtime file"
                )));
            }
        } else {
            let real = paths::check_new(&ctx.policy, p, Kind::File).map_err(OpError::refused)?;
            if held_by_other(&real) {
                return Err(OpError::refused(format!("{s} is in use by another VM")));
            }
        }
        known.insert(s);
    }
    for b in &needs.binds {
        let real =
            paths::check_new(&ctx.policy, &b.path, Kind::Socket).map_err(OpError::refused)?;
        if held_by_other(&real) {
            return Err(OpError::refused(format!(
                "{} is another VM's socket",
                b.path.display()
            )));
        }
        known.insert(b.path.to_string_lossy().into());
    }
    for t in &needs.taps {
        if !(0..horcrux_common::MAX_VM_NICS)
            .any(|i| &horcrux_common::vm_tap_name(vm.as_str(), i) == t)
        {
            return Err(OpError::refused(format!("tap {t} is not one of this VM's")));
        }
    }
    // every host path the command line names must be one of the above (or sysfs, for mediated devices)
    for a in args {
        for p in path_values(a) {
            if known.contains(&p) || p.starts_with("/sys/bus/") {
                continue;
            }
            return Err(OpError::refused(format!(
                "the command line names {p}, which the helper does not know what for"
            )));
        }
    }
    Ok((needs, claims))
}

fn socket_path(p: &Path) -> bool {
    std::fs::symlink_metadata(p)
        .map(|m| std::os::unix::fs::FileTypeExt::is_socket(&m.file_type()))
        .unwrap_or(false)
}

/// The command-line check on its own (fuzz entry point): `true` = the helper would go on to grant and start.
pub fn command_line_accepted(ctx: &Ctx, vm: &VmId, binary: &AbsPath, args: &[String]) -> bool {
    verify(ctx, vm, binary, args).is_ok()
}

fn api_owner(ctx: &Ctx) -> Option<(u32, u32)> {
    if ctx.enforce {
        ctx.policy.api
    } else {
        None
    }
}

pub fn launch(ctx: &Ctx, vm: &VmId, binary: &AbsPath, args: &[String]) -> OpResult {
    let mut claims = Vec::new();
    if ctx.enforce {
        claims = verify_claims(ctx, vm, binary, args)?.1;
    }
    // the sockets and files below are made by `prepare`; QEMU's runtime files go to this VM's names only
    let prep = iso::prepare_as(vm.as_str(), args, api_owner(ctx)).map_err(|e| {
        if e.starts_with("isolation is switched off") {
            OpError::needs_root(e)
        } else {
            OpError::failed(e)
        }
    })?;
    // `prepare` closes the pidfile to everyone but the VM's account (other::---). The API reads it to know whether the VM runs:
    // one read entry for that account, nothing else (the file stays root's, so the API cannot forge it).
    if let Some((api_uid, _)) = api_owner(ctx) {
        let _ = std::process::Command::new("setfacl")
            .arg("-m")
            .arg(format!("u:{api_uid}:r"))
            .arg(pidfile(ctx, vm))
            .status();
    }
    // what was checked is what runs: the resolved path (a symlink swapped after the check cannot change it)
    let exe = if ctx.enforce {
        listed_binary(ctx, binary.as_path())
            .map(|p| p.to_string_lossy().to_string())
            .unwrap_or_else(|| binary.as_str().to_string())
    } else {
        binary.as_str().to_string()
    };
    match spawn(ctx, vm, &exe, &prep) {
        Ok(()) => {
            // the disks nobody had claimed are this VM's from now on
            for d in &claims {
                let _ = own::record_owner(ctx, d, vm.as_str());
            }
            Ok(serde_json::json!({"uid": prep.account.uid, "gid": prep.account.gid}))
        }
        Err(e) => {
            undo(ctx, vm);
            Err(OpError::failed(e))
        }
    }
}

fn spawn(ctx: &Ctx, vm: &VmId, binary: &str, prep: &iso::Prepared) -> Result<(), String> {
    use std::os::unix::fs::OpenOptionsExt;
    let log_path = qemu_log(ctx, vm);
    // opened here (root), handed to QEMU as stderr: QEMU's account needs no write access to the run directory
    let log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o640)
        .custom_flags(nix::libc::O_NOFOLLOW)
        .open(&log_path)
        .map_err(|e| format!("cannot open the QEMU log: {e}"))?;
    if let Some((u, g)) = api_owner(ctx) {
        std::os::unix::fs::chown(&log_path, Some(u), Some(g)).map_err(|e| format!("log: {e}"))?;
    }
    let argv = iso::launch_argv(binary, prep);
    // On a systemd host QEMU gets a scope of its own, outside this daemon's cgroup: restarting or updating the helper must never
    // end a running guest (the same rule as for the API, see horcrux-vm's scope.rs). Elsewhere the argv is run as it is.
    let argv = scoped(vm, argv);
    let mut cmd = Command::new(&argv[0]);
    cmd.args(&argv[1..])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::from(log));
    iso::pass_std(&mut cmd, prep);
    let st = cmd
        .status()
        .map_err(|e| format!("cannot run the launcher: {e}"))?;
    if !st.success() {
        return Err(format!("the launcher failed ({st})"));
    }
    Ok(())
}

/// `systemd-run --scope` in front of `argv` when systemd is the init system and `systemd-run` is installed.
fn scoped(vm: &VmId, argv: Vec<String>) -> Vec<String> {
    let has_run = std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).any(|d| d.join("systemd-run").is_file()))
        .unwrap_or(false);
    if !(Path::new("/run/systemd/system").is_dir() && has_run) {
        return argv;
    }
    let mut v: Vec<String> = vec![
        "systemd-run".into(),
        "--scope".into(),
        "--quiet".into(),
        "--collect".into(),
        "--slice=horcrux-vms.slice".into(),
        format!("--unit=horcrux-vm-{}-qemu", vm.as_str()),
        "--".into(),
    ];
    v.extend(argv);
    v
}

/// A failed launch leaves nothing: processes, pidfile, grants, sockets.
fn undo(ctx: &Ctx, vm: &VmId) {
    for pid in qemu_pids(ctx, vm) {
        let _ = nix::sys::signal::kill(
            nix::unistd::Pid::from_raw(pid as i32),
            nix::sys::signal::Signal::SIGKILL,
        );
    }
    let _ = std::fs::remove_file(pidfile(ctx, vm));
    remove_sockets(vm);
    iso::release(vm.as_str());
}

fn remove_sockets(vm: &VmId) {
    if let Some(l) = iso::ledger(vm.as_str()) {
        for s in l.sockets {
            if std::fs::symlink_metadata(&s)
                .map(|m| std::os::unix::fs::FileTypeExt::is_socket(&m.file_type()))
                .unwrap_or(false)
            {
                let _ = std::fs::remove_file(&s);
            }
        }
    }
}

/// QEMU processes of this VM: a process whose executable is one of the policy's QEMU binaries and that carries exactly this VM's
/// pidfile argument (an isolated VM's QEMU, or one an older root API started). Nothing else is ever signalled.
fn qemu_pids(ctx: &Ctx, vm: &VmId) -> Vec<u32> {
    let want = pidfile(ctx, vm).to_string_lossy().to_string();
    let bins: Vec<PathBuf> = ctx
        .policy
        .qemu_binaries
        .iter()
        .filter_map(|b| std::fs::canonicalize(b).ok())
        .collect();
    let mut out = Vec::new();
    let Ok(rd) = std::fs::read_dir("/proc") else {
        return out;
    };
    for e in rd.flatten() {
        let Some(pid) = e.file_name().to_str().and_then(|s| s.parse::<u32>().ok()) else {
            continue;
        };
        let Ok(exe) = std::fs::read_link(e.path().join("exe")) else {
            continue;
        };
        if !bins.contains(&exe) {
            continue;
        }
        let Ok(cmd) = std::fs::read(e.path().join("cmdline")) else {
            continue;
        };
        if cmd.split(|b| *b == 0).any(|a| a == want.as_bytes()) {
            out.push(pid);
        }
    }
    out
}

fn alive(pid: u32) -> bool {
    match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
        Ok(s) => !s
            .rsplit(')')
            .next()
            .unwrap_or("")
            .trim_start()
            .starts_with('Z'),
        Err(_) => false,
    }
}

fn wait_dead(pids: &[u32], d: std::time::Duration) -> bool {
    let end = std::time::Instant::now() + d;
    loop {
        if !pids.iter().any(|p| alive(*p)) {
            return true;
        }
        if std::time::Instant::now() >= end {
            return false;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}

pub fn stop(ctx: &Ctx, vm: &VmId, term_ms: u32, kill_ms: u32) -> OpResult {
    use nix::sys::signal::{kill, Signal};
    if iso::existing_account(vm.as_str()).is_none() {
        return Err(OpError::refused(format!(
            "{} is not a VM this helper started",
            vm.as_str()
        )));
    }
    let pids = qemu_pids(ctx, vm);
    for p in &pids {
        let _ = kill(nix::unistd::Pid::from_raw(*p as i32), Signal::SIGTERM);
    }
    if !wait_dead(&pids, std::time::Duration::from_millis(term_ms as u64)) {
        for p in pids.iter().filter(|p| alive(**p)) {
            let _ = kill(nix::unistd::Pid::from_raw(*p as i32), Signal::SIGKILL);
        }
        if !wait_dead(&pids, std::time::Duration::from_millis(kill_ms as u64)) {
            let stuck: Vec<String> = pids
                .iter()
                .filter(|p| alive(**p))
                .map(|p| p.to_string())
                .collect();
            return Err(OpError::failed(format!(
                "QEMU process {} did not exit even after SIGKILL (blocked in the kernel, usually storage I/O); its disks are still in use",
                stuck.join(", ")
            )));
        }
    }
    let _ = std::fs::remove_file(pidfile(ctx, vm));
    remove_sockets(vm);
    iso::release(vm.as_str());
    Ok(serde_json::json!({"stopped": pids}))
}

pub fn release(_ctx: &Ctx, vm: &VmId) -> OpResult {
    // never while its QEMU runs: the VM would lose its disk under the guest
    if iso::existing_account(vm.as_str()).is_some() && !qemu_pids(_ctx, vm).is_empty() {
        return Err(OpError::refused("the VM is running"));
    }
    iso::release(vm.as_str());
    Ok(serde_json::Value::Null)
}

pub fn forget(ctx: &Ctx, vm: &VmId) -> OpResult {
    if !qemu_pids(ctx, vm).is_empty() {
        return Err(OpError::refused("the VM is running"));
    }
    iso::forget(vm.as_str());
    // a VM that is gone for good frees the disks that were made for it
    own::forget_all_of(ctx, vm.as_str());
    Ok(serde_json::Value::Null)
}

/// Give a disk up: the owner record goes, the next VM to start on it claims it. Refused while the owner VM runs.
pub fn disk_owner_release(ctx: &Ctx, path: &AbsPath) -> OpResult {
    let p = Path::new(path.as_str());
    crate::paths::plain(p).map_err(OpError::refused)?;
    if ctx.enforce {
        if let Some(o) = own::owner_of(ctx, p) {
            if own::vm_is_running(&o) {
                return Err(OpError::refused(format!(
                    "{} belongs to VM {o}, which is running",
                    path.as_str()
                )));
            }
        }
    }
    own::forget_owner(ctx, p);
    Ok(serde_json::Value::Null)
}

pub fn grant(ctx: &Ctx, vm: &VmId, path: &AbsPath, access: Access) -> OpResult {
    // only for a VM that runs isolated: the grant goes to its account
    if iso::existing_account(vm.as_str()).is_none() || qemu_pids(ctx, vm).is_empty() {
        return Err(OpError::refused(format!(
            "{} is not a running VM of this helper",
            vm.as_str()
        )));
    }
    let want = if access == Access::Rw {
        Want::Rw
    } else {
        Want::Ro
    };
    let real = if ctx.enforce {
        let r = paths::check(&ctx.policy, path.as_path(), Kind::File, want)
            .map_err(OpError::refused)?;
        if want == Want::Rw && iso::rw_paths_of_other_vms(vm.as_str()).contains(&r) {
            return Err(OpError::refused(format!(
                "{} is in use by another VM",
                path.as_str()
            )));
        }
        r
    } else {
        path.as_path().to_path_buf()
    };
    let a = if access == Access::Rw {
        iso::Access::Rw
    } else {
        iso::Access::Ro
    };
    iso::grant_running(vm.as_str(), &real, a).map_err(OpError::failed)?;
    Ok(serde_json::Value::Null)
}

pub fn grant_via_socket(ctx: &Ctx, qmp: &AbsPath, path: &AbsPath, access: Access) -> OpResult {
    let want = if access == Access::Rw {
        Want::Rw
    } else {
        Want::Ro
    };
    let real = if ctx.enforce {
        paths::check(&ctx.policy, qmp.as_path(), Kind::Socket, Want::Rw)
            .map_err(OpError::refused)?;
        let r = paths::check(&ctx.policy, path.as_path(), Kind::File, want)
            .map_err(OpError::refused)?;
        if want == Want::Rw && iso::rw_paths_of_other_vms("").contains(&r) {
            return Err(OpError::refused(format!(
                "{} is in use by another VM",
                path.as_str()
            )));
        }
        r
    } else {
        path.as_path().to_path_buf()
    };
    let a = if access == Access::Rw {
        iso::Access::Rw
    } else {
        iso::Access::Ro
    };
    iso::grant_for_socket(qmp.as_path(), &real, a).map_err(OpError::failed)?;
    Ok(serde_json::Value::Null)
}

pub fn grant_usb(ctx: &Ctx, vm: &VmId, vendor: u16, product: u16) -> OpResult {
    if iso::existing_account(vm.as_str()).is_none() || qemu_pids(ctx, vm).is_empty() {
        return Err(OpError::refused(format!(
            "{} is not a running VM of this helper",
            vm.as_str()
        )));
    }
    // the isolate code finds the node by ids in sysfs; only /dev/bus/usb nodes can result
    iso::grant_usb_for_vm(
        vm.as_str(),
        &format!("{vendor:04x}"),
        &format!("{product:04x}"),
    )
    .map_err(OpError::failed)?;
    Ok(serde_json::Value::Null)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::policy::Policy;
    use std::os::unix::fs::PermissionsExt;

    /// A policy rooted in a temporary directory; `untrusted` is a uid nobody here has.
    fn ctx(root: &Path) -> Ctx {
        let mut p = Policy::builtin();
        p.rw_roots = vec![root.join("vms")];
        p.ro_roots = vec![root.join("iso")];
        p.socket_roots = vec![root.join("vms")];
        p.run_dir = root.join("run");
        p.qemu_binaries = vec!["/usr/bin/qemu-system-x86_64".into()];
        p.untrusted = vec![4_242_424];
        Ctx::new(p)
    }

    fn lab() -> (tempfile::TempDir, PathBuf) {
        let d = tempfile::tempdir().unwrap();
        let r = std::fs::canonicalize(d.path()).unwrap();
        for s in ["", "vms", "iso", "run"] {
            std::fs::create_dir_all(r.join(s)).unwrap();
            std::fs::set_permissions(r.join(s), std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        std::fs::write(r.join("vms/a.qcow2"), b"x").unwrap();
        std::fs::write(r.join("iso/boot.iso"), b"x").unwrap();
        (d, r)
    }

    fn args(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    fn vmid(s: &str) -> VmId {
        VmId::new(s).unwrap()
    }

    fn bin() -> AbsPath {
        AbsPath::new("/usr/bin/qemu-system-x86_64").unwrap()
    }

    fn good(r: &Path) -> Vec<String> {
        args(&[
            "-m",
            "512",
            "-drive",
            &format!("file={}/vms/a.qcow2,format=qcow2,if=virtio", r.display()),
            "-cdrom",
            &format!("{}/iso/boot.iso", r.display()),
            "-pidfile",
            &format!("{}/run/horcrux-vm-vm-1.pid", r.display()),
            "-D",
            &format!("{}/run/horcrux-vm-vm-1.qemu.log", r.display()),
            "-qmp",
            &format!("unix:{}/vms/a.qmp.sock,server,nowait", r.display()),
        ])
    }

    #[test]
    fn a_normal_command_line_passes() {
        let (_d, r) = lab();
        let c = ctx(&r);
        verify(&c, &vmid("vm-1"), &bin(), &good(&r))
            .map(|_| ())
            .unwrap_or_else(|e| panic!("{}", e.msg));
    }

    #[test]
    fn the_binary_must_be_on_the_list() {
        let (_d, r) = lab();
        let c = ctx(&r);
        for b in ["/bin/sh", "/usr/bin/qemu-system-x86_64.evil", "/tmp/qemu"] {
            assert!(
                verify(&c, &vmid("vm-1"), &AbsPath::new(b).unwrap(), &good(&r)).is_err(),
                "{b}"
            );
        }
    }

    #[test]
    fn paths_outside_the_roots_are_refused_whatever_the_flag() {
        let (_d, r) = lab();
        let c = ctx(&r);
        let base = good(&r);
        let mut evil: Vec<Vec<String>> = Vec::new();
        for flag_val in [
            ("-drive", "file=/etc/shadow,format=raw"),
            ("-drive", "file=/etc/shadow,format=raw,readonly=on"),
            ("-hda", "/etc/shadow"),
            ("-kernel", "/root/.ssh/id_ed25519"),
            ("-initrd", "/etc/shadow"),
            ("-bios", "/etc/shadow"),
            ("-pflash", "/etc/shadow"),
            ("-smbios", "file=/etc/shadow"),
            ("-object", "secret,id=s,file=/etc/shadow"),
            ("-mem-path", "/etc/shadow"),
            ("-qmp", "unix:/etc/evil.sock,server,nowait"),
            ("-chardev", "socket,id=c,path=/run/docker.sock"),
            ("-chardev", "file,id=c,path=/etc/cron.d/x"),
            ("-serial", "file:/etc/cron.d/x"),
            ("-pidfile", "/var/run/horcrux-vm-other.pid"),
            ("-D", "/etc/passwd"),
            ("-device", "virtio-gpu,romfile=/etc/shadow"),
            ("-display", "egl-headless,rendernode=/dev/sda"),
            ("-drive", "file=/dev/sda,format=raw"),
            ("-drive", "file=/dev/kvm/../sda"),
        ] {
            let mut a = base.clone();
            a.extend([flag_val.0.to_string(), flag_val.1.to_string()]);
            evil.push(a);
        }
        for a in evil {
            let r = verify(&c, &vmid("vm-1"), &bin(), &a);
            assert!(r.is_err(), "accepted: {a:?}");
        }
    }

    #[test]
    fn flags_that_reach_outside_are_refused() {
        let (_d, r) = lab();
        let c = ctx(&r);
        for f in [
            vec!["-readconfig", "/etc/x"],
            vec!["-plugin", "file=/tmp/x.so"],
            vec!["-L", "/tmp"],
            vec!["-fw_cfg", "name=x,file=/etc/shadow"],
            vec!["-gdb", "tcp::1234"],
            vec!["-incoming", "exec:cat /etc/shadow"],
            vec!["-virtfs", "local,path=/,mount_tag=r,security_model=none"],
            vec!["-runas", "root"],
            vec!["--readconfig", "/etc/x"],
        ] {
            let mut a = good(&r);
            a.extend(f.iter().map(|s| s.to_string()));
            assert!(verify(&c, &vmid("vm-1"), &bin(), &a).is_err(), "{f:?}");
        }
        let mut a = good(&r);
        a.extend(args(&["-incoming", "defer"]));
        assert!(verify(&c, &vmid("vm-1"), &bin(), &a).is_ok());
    }

    #[test]
    fn symlinks_and_dotdot_do_not_get_through() {
        let (_d, r) = lab();
        let c = ctx(&r);
        std::os::unix::fs::symlink("/etc/shadow", r.join("vms/evil.qcow2")).unwrap();
        let mut a = good(&r);
        a[3] = format!("file={}/vms/evil.qcow2,format=raw", r.display());
        assert!(verify(&c, &vmid("vm-1"), &bin(), &a).is_err());
        // `..` is refused: lexically by the path rules (the request parser refuses it for typed paths; here it reaches `scan`)
        let mut a = good(&r);
        a[3] = format!("file={}/vms/../../../etc/shadow,format=raw", r.display());
        assert!(verify(&c, &vmid("vm-1"), &bin(), &a).is_err());
    }

    #[test]
    fn runtime_files_of_another_vm_are_refused() {
        let (_d, r) = lab();
        let c = ctx(&r);
        // vm-2 asks for vm-1's pidfile and log
        assert!(verify(&c, &vmid("vm-2"), &bin(), &good(&r)).is_err());
    }

    #[test]
    fn vms_that_need_root_say_so() {
        let (_d, r) = lab();
        let c = ctx(&r);
        let mut a = good(&r);
        a.extend(args(&[
            "-virtfs",
            "local,path=/x,mount_tag=t,security_model=none",
        ]));
        let e = verify(&c, &vmid("vm-1"), &bin(), &a).err().unwrap();
        assert!(matches!(
            e.code,
            crate::proto::Code::Refused | crate::proto::Code::NeedsRoot
        ));
        let mut a = good(&r);
        a.extend(args(&["-device", "vfio-ap"]));
        let e = verify(&c, &vmid("vm-1"), &bin(), &a).err().unwrap();
        assert_eq!(e.code, crate::proto::Code::NeedsRoot);
    }

    #[test]
    fn stop_and_grant_only_for_vms_the_helper_started() {
        let (_d, r) = lab();
        let c = ctx(&r);
        let e = stop(&c, &vmid("never-started-hx"), 10, 10).err().unwrap();
        assert_eq!(e.code, crate::proto::Code::Refused);
        let e = grant(
            &c,
            &vmid("never-started-hx"),
            &AbsPath::new(&format!("{}/vms/a.qcow2", r.display())).unwrap(),
            Access::Rw,
        )
        .err()
        .unwrap();
        assert_eq!(e.code, crate::proto::Code::Refused);
    }

    fn owner_ctx(r: &Path, mode: DiskOwnerMode) -> Ctx {
        let mut c = ctx(r);
        c.policy.sidecar_dir = r.join("sidecars");
        c.policy.disk_owner = mode;
        c
    }

    #[test]
    fn a_disk_made_for_one_vm_is_not_started_by_another() {
        let (_d, r) = lab();
        let c = owner_ctx(&r, DiskOwnerMode::Claim);
        let disk = r.join("vms/a.qcow2");
        own::record_owner(&c, &disk, "vm-7").unwrap();
        // vm-1 asks for vm-7's disk
        let e = verify_claims(&c, &vmid("vm-1"), &bin(), &good(&r)).expect_err("refused");
        assert!(e.msg.contains("made for VM vm-7"), "{}", e.msg);
        // the VM it was made for may (its own runtime file names are vm-1's)
        own::record_owner(&c, &disk, "vm-1").unwrap();
        let claims = match verify_claims(&c, &vmid("vm-1"), &bin(), &good(&r)) {
            Ok((_, claims)) => claims,
            Err(e) => panic!("refused: {}", e.msg),
        };
        assert!(claims.is_empty());
    }

    #[test]
    fn an_unrecorded_disk_is_claimed_or_refused_by_policy() {
        let (_d, r) = lab();
        let disk = r.join("vms/a.qcow2");
        let c = owner_ctx(&r, DiskOwnerMode::Claim);
        let (_, claims) = verify_claims(&c, &vmid("vm-1"), &bin(), &good(&r)).expect("accepted");
        assert_eq!(claims, vec![disk.clone()]);
        let c = owner_ctx(&r, DiskOwnerMode::Require);
        let e = verify_claims(&c, &vmid("vm-1"), &bin(), &good(&r)).expect_err("refused");
        assert!(e.msg.contains("no owner record"), "{}", e.msg);
        // the ISO (read-only) and the VM's own sockets never need an owner
        own::record_owner(&c, &disk, "vm-1").unwrap();
        assert!(verify_claims(&c, &vmid("vm-1"), &bin(), &good(&r)).is_ok());
    }

    #[test]
    fn release_and_forget_free_a_disk() {
        let (_d, r) = lab();
        let c = owner_ctx(&r, DiskOwnerMode::Claim);
        let disk = r.join("vms/a.qcow2");
        let p = AbsPath::new(disk.to_str().unwrap()).unwrap();
        own::record_owner(&c, &disk, "vm-7").unwrap();
        disk_owner_release(&c, &p).expect("released");
        assert!(own::owner_of(&c, &disk).is_none());
        own::record_owner(&c, &disk, "vm-7").unwrap();
        forget(&c, &vmid("vm-7")).expect("forgotten");
        assert!(own::owner_of(&c, &disk).is_none());
    }
}
