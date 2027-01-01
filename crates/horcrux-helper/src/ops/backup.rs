//! Family 3, storage: backup archives (`tar` with a compressor), unpacking them, and the standalone qcow2 copy of a VM disk.
//!
//! Where: archives are written and removed only below a policy `backup_roots` directory (closed to the API); the API's scratch
//! directories (`.stage-*`, `.unpack-*`) are made by the helper below a backup or write root and belong to the API account. A new archive
//! must not exist; it is written as `<name>.partial` (created exclusively) and renamed. What goes in: plain files of a scratch
//! directory. What comes out of an archive: only plain top-level files; the extraction is told to keep to top-level names
//! (`--no-wildcards-match-slash`), never to take owners or modes from the archive, and the result is checked: anything that is not a
//! plain file is removed and the whole unpack refused. No shell, no caller-chosen flag; tar and the compressors run with a cleared
//! environment in the archive cgroup (memory limit, low priority) and die with the helper.
use super::image::qemu_img;
use super::own::{run, tool_path};
use super::{Ctx, OpError, OpResult};
use crate::proto::{AbsPath, ArcName, ArchiveCompression, JobToken, ScratchName};
use serde_json::json;
use std::collections::HashMap;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::Mutex;

static JOBS: Mutex<Option<HashMap<String, Vec<u32>>>> = Mutex::new(None);

struct Registered(Option<String>);
impl Registered {
    fn new(token: Option<&JobToken>, pids: &[u32]) -> Registered {
        if let Some(t) = token {
            let mut g = JOBS.lock().unwrap_or_else(|e| e.into_inner());
            g.get_or_insert_with(HashMap::new)
                .insert(t.as_str().to_string(), pids.to_vec());
        }
        Registered(token.map(|t| t.as_str().to_string()))
    }
}
impl Drop for Registered {
    fn drop(&mut self) {
        if let Some(t) = &self.0 {
            let mut g = JOBS.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(m) = g.as_mut() {
                m.remove(t);
            }
        }
    }
}

pub fn signal(token: &JobToken, stop: bool) -> OpResult {
    let pids = JOBS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .and_then(|m| m.get(token.as_str()).cloned())
        .unwrap_or_default();
    let sig = if stop {
        nix::sys::signal::Signal::SIGSTOP
    } else {
        nix::sys::signal::Signal::SIGCONT
    };
    for p in &pids {
        let _ = nix::sys::signal::kill(nix::unistd::Pid::from_raw(*p as i32), sig);
    }
    Ok(json!({"signalled": pids.len()}))
}

fn compressor(
    c: ArchiveCompression,
) -> Option<(
    &'static str,
    &'static [&'static str],
    &'static [&'static str],
)> {
    match c {
        ArchiveCompression::None => None,
        ArchiveCompression::Gzip => Some(("gzip", &["-c"], &["-d", "-c"])),
        ArchiveCompression::Lzo => Some(("lzop", &["-c"], &["-d", "-c"])),
        ArchiveCompression::Zstd => Some(("zstd", &["-q", "-T2", "-c"], &["-q", "-d", "-c"])),
    }
}

/// A tool of the archive class: cleared environment, memory-limited cgroup, low priority, killed with the helper.
fn cmd(prog: &str) -> Command {
    let mut c = Command::new(prog);
    c.env_clear().env("PATH", tool_path()).env("LC_ALL", "C");
    if prog == "tar" && Path::new("/dev/zvol/rpool/horcrux/guests").is_dir() {
        // GNU tar writes 10 KiB records. Pace both packing and extraction.
        c.args(["--checkpoint=819", "--checkpoint-action=sleep=1"]);
    }
    horcrux_common::helper_guard::limit_only(horcrux_common::helper_guard::Class::Archive)
        .apply(&mut c);
    use std::os::unix::process::CommandExt;
    // SAFETY: prctl is async-signal-safe; nothing else runs in the hook.
    unsafe {
        c.pre_exec(|| {
            nix::libc::prctl(nix::libc::PR_SET_PDEATHSIG, nix::libc::SIGKILL);
            Ok(())
        });
    }
    c
}

fn spawn_err(prog: &str, e: std::io::Error) -> OpError {
    if e.kind() == std::io::ErrorKind::NotFound {
        OpError::failed(format!(
            "'{prog}' is not installed on this host (needed for backups)"
        ))
    } else {
        OpError::failed(format!("failed to run {prog}: {e}"))
    }
}

fn status(prog: &str, o: &Output) -> Result<(), OpError> {
    if o.status.success() {
        Ok(())
    } else {
        Err(OpError::failed(format!(
            "{prog} failed ({}): {}",
            o.status,
            String::from_utf8_lossy(&o.stderr)
                .trim()
                .chars()
                .take(600)
                .collect::<String>()
        )))
    }
}

// ---- paths -----------------------------------------------------------------------------------------------------------------

/// `path` below a backup root (strictly), every existing directory on the way a real directory closed to the API.
fn below_root(ctx: &Ctx, path: &AbsPath) -> Result<PathBuf, OpError> {
    let p = Path::new(path.as_str());
    crate::paths::plain(p).map_err(OpError::refused)?;
    if !ctx.enforce {
        return Ok(p.to_path_buf());
    }
    let root = ctx
        .policy
        .backup_roots
        .iter()
        .find(|r| p != r.as_path() && p.starts_with(r))
        .ok_or_else(|| OpError::refused(format!("{} is not below a backup root", path.as_str())))?;
    let mut cur = root.clone();
    let rel: Vec<_> = p.strip_prefix(root).unwrap_or(p).components().collect();
    for (i, c) in std::iter::once(None)
        .chain(rel.iter().map(Some))
        .enumerate()
    {
        if let Some(c) = c {
            cur.push(c);
        }
        match std::fs::symlink_metadata(&cur) {
            Ok(m) => {
                if m.file_type().is_symlink() {
                    return Err(OpError::refused(format!(
                        "{} is a symbolic link",
                        cur.display()
                    )));
                }
                let last = i == rel.len();
                if (!last || m.is_dir()) && (!m.is_dir() || ctx.policy.open_to_api(&m)) {
                    return Err(OpError::refused(format!(
                        "{} is not a directory closed to the API",
                        cur.display()
                    )));
                }
            }
            Err(_) if i == rel.len() => {}
            Err(e) => return Err(OpError::refused(format!("{}: {e}", cur.display()))),
        }
    }
    Ok(p.to_path_buf())
}

/// An existing scratch directory: directly below a backup root, a scratch name, a real directory of the API account.
fn scratch_dir(ctx: &Ctx, path: &AbsPath, must_exist: bool) -> Result<PathBuf, OpError> {
    let p = Path::new(path.as_str());
    crate::paths::plain(p).map_err(OpError::refused)?;
    if !ctx.enforce {
        return Ok(p.to_path_buf());
    }
    let parent = p
        .parent()
        .ok_or_else(|| OpError::refused("no parent directory"))?;
    let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
    ScratchName::new(name).map_err(|e| OpError::refused(e.to_string()))?;
    // the parent: a directory at or below a backup root or a write root, every directory on the way closed to the API
    let root = ctx
        .policy
        .backup_roots
        .iter()
        .chain(&ctx.policy.rw_roots)
        .chain(&ctx.policy.move_roots)
        .find(|r| parent.starts_with(r))
        .ok_or_else(|| {
            OpError::refused(format!(
                "{} is not below a backup or write root",
                p.display()
            ))
        })?;
    let mut cur = root.clone();
    for c in std::iter::once(None).chain(
        parent
            .strip_prefix(root)
            .unwrap_or(parent)
            .components()
            .map(Some),
    ) {
        if let Some(c) = c {
            cur.push(c);
        }
        let m = std::fs::symlink_metadata(&cur)
            .map_err(|e| OpError::refused(format!("{}: {e}", cur.display())))?;
        if !m.is_dir() || ctx.policy.open_to_api(&m) {
            return Err(OpError::refused(format!(
                "{} is not a directory closed to the API",
                cur.display()
            )));
        }
    }
    match std::fs::symlink_metadata(p) {
        Ok(m) => {
            let api = ctx.policy.api.map(|a| a.0);
            if !m.is_dir() || api.is_some_and(|a| m.uid() != a) {
                return Err(OpError::refused(format!(
                    "{} is not a scratch directory of the API account",
                    p.display()
                )));
            }
        }
        Err(_) if !must_exist => {}
        Err(e) => return Err(OpError::refused(format!("{}: {e}", p.display()))),
    }
    Ok(p.to_path_buf())
}

pub fn scratch(ctx: &Ctx, path: &AbsPath) -> OpResult {
    super::tar::ensure_move_root(ctx, Path::new(path.as_str()));
    let p = scratch_dir(ctx, path, false)?;
    if !ctx.enforce {
        std::fs::create_dir_all(&p)
            .map_err(|e| OpError::failed(format!("{}: {e}", p.display())))?;
        return Ok(json!({"path": p.to_string_lossy()}));
    }
    std::fs::create_dir(&p).map_err(|e| OpError::refused(format!("{}: {e}", p.display())))?;
    if let Some((uid, gid)) = ctx.policy.api {
        std::os::unix::fs::chown(&p, Some(uid), Some(gid))
            .map_err(|e| OpError::failed(e.to_string()))?;
    }
    use std::os::unix::fs::PermissionsExt;
    let _ = std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o700));
    Ok(json!({"path": p.to_string_lossy()}))
}

pub fn scratch_remove(ctx: &Ctx, path: &AbsPath) -> OpResult {
    let p = scratch_dir(ctx, path, false)?;
    if p.components().count() < 3 {
        return Err(OpError::refused("not a scratch directory"));
    }
    match std::fs::symlink_metadata(&p) {
        Ok(m) if m.is_dir() => std::fs::remove_dir_all(&p)
            .map_err(|e| OpError::failed(format!("{}: {e}", p.display())))?,
        Ok(_) => {
            return Err(OpError::refused(format!(
                "{} is not a directory",
                p.display()
            )))
        }
        Err(_) => {}
    }
    Ok(serde_json::Value::Null)
}

// ---- pack / unpack ----------------------------------------------------------------------------------------------------------

pub fn pack(
    ctx: &Ctx,
    staging: &AbsPath,
    names: &[ArcName],
    out: &AbsPath,
    comp: ArchiveCompression,
    token: Option<&JobToken>,
) -> OpResult {
    let dir = scratch_dir(ctx, staging, true)?;
    let outp = below_root(ctx, out)?;
    if std::fs::symlink_metadata(&outp).is_ok() {
        return Err(OpError::refused(format!(
            "{} exists already",
            outp.display()
        )));
    }
    for n in names.iter().filter(|_| ctx.enforce) {
        let m = std::fs::symlink_metadata(dir.join(n.as_str()))
            .map_err(|e| OpError::refused(format!("{}: {e}", n.as_str())))?;
        if !m.is_file() {
            return Err(OpError::refused(format!(
                "{} is not a plain file",
                n.as_str()
            )));
        }
    }
    let partial = PathBuf::from(format!("{}.partial", outp.display()));
    let r = pack_into(&dir, names, &partial, comp, token, ctx.enforce);
    match r {
        Ok(()) => {
            std::fs::rename(&partial, &outp).map_err(|e| OpError::failed(e.to_string()))?;
            Ok(serde_json::Value::Null)
        }
        Err(e) => {
            let _ = std::fs::remove_file(&partial);
            Err(e)
        }
    }
}

fn pack_into(
    dir: &Path,
    names: &[ArcName],
    partial: &Path,
    comp: ArchiveCompression,
    token: Option<&JobToken>,
    strict: bool,
) -> Result<(), OpError> {
    let file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o644)
        .open(partial)
        .map_err(|e| OpError::refused(format!("{}: {e}", partial.display())))?;
    let members = || names.iter().map(|n| n.as_str().to_string());
    let mut tar = cmd("tar");
    tar.arg("-c");
    if strict {
        tar.args(["--no-recursion", "--one-file-system"]);
    }
    tar.arg("-C").arg(dir);
    match compressor(comp) {
        None => {
            tar.arg("-f").arg("-").arg("--").args(members());
            let t = tar
                .stdin(Stdio::null())
                .stdout(Stdio::from(file))
                .stderr(Stdio::piped())
                .spawn()
                .map_err(|e| spawn_err("tar", e))?;
            let _reg = Registered::new(token, &[t.id()]);
            status(
                "tar",
                &t.wait_with_output()
                    .map_err(|e| OpError::failed(e.to_string()))?,
            )
        }
        Some((prog, cargs, _)) => {
            tar.arg("-f").arg("-").arg("--").args(members());
            let mut t = tar
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .map_err(|e| spawn_err("tar", e))?;
            let tar_out = t.stdout.take().expect("piped stdout");
            let c = cmd(prog)
                .args(cargs)
                .stdin(Stdio::from(tar_out))
                .stdout(Stdio::from(file))
                .stderr(Stdio::piped())
                .spawn();
            let c = match c {
                Ok(c) => c,
                Err(e) => {
                    let _ = t.kill();
                    let _ = t.wait();
                    return Err(spawn_err(prog, e));
                }
            };
            let _reg = Registered::new(token, &[t.id(), c.id()]);
            let c_out = c
                .wait_with_output()
                .map_err(|e| OpError::failed(e.to_string()))?;
            let t_out = t
                .wait_with_output()
                .map_err(|e| OpError::failed(e.to_string()))?;
            status("tar", &t_out)?;
            status(prog, &c_out)
        }
    }
}

pub fn unpack(
    ctx: &Ctx,
    archive: &AbsPath,
    target: &AbsPath,
    comp: ArchiveCompression,
    token: Option<&JobToken>,
) -> OpResult {
    let a = below_root(ctx, archive)?;
    let m = std::fs::symlink_metadata(&a)
        .map_err(|e| OpError::refused(format!("{}: {e}", a.display())))?;
    if !m.is_file() {
        return Err(OpError::refused(format!(
            "{} is not a plain file",
            a.display()
        )));
    }
    let t = scratch_dir(ctx, target, true)?;
    if ctx.enforce
        && !std::fs::read_dir(&t)
            .map_err(|e| OpError::refused(format!("{}: {e}", t.display())))?
            .next()
            .is_none()
    {
        return Err(OpError::refused(format!("{} is not empty", t.display())));
    }
    let mut tar = cmd("tar");
    if ctx.enforce {
        tar.args([
            "-x",
            "--no-same-owner",
            "--no-same-permissions",
            "--no-overwrite-dir",
            "--wildcards",
            "--no-wildcards-match-slash",
            "-C",
        ])
        .arg(&t);
        tar.args(["-f", "-", "--", "*"]);
    } else {
        // a root API in its own process: the extraction it always did
        tar.arg("-x").arg("-C").arg(&t).args(["-f", "-"]);
    }
    let res: Result<String, OpError> = through(&a, comp, tar, token);
    let res = res.map(|_| ());
    // whatever the archive made, only plain files may stay
    let mut odd = None;
    if let Ok(rd) = std::fs::read_dir(&t).map(|r| r.filter(|_| ctx.enforce)) {
        for e in rd.flatten() {
            if !e.file_type().map(|f| f.is_file()).unwrap_or(false) {
                odd = Some(e.file_name().to_string_lossy().to_string());
                break;
            }
        }
    }
    if let Some(n) = odd {
        if let Ok(rd) = std::fs::read_dir(&t) {
            for e in rd.flatten() {
                let p = e.path();
                if e.file_type().map(|f| f.is_dir()).unwrap_or(false) {
                    let _ = std::fs::remove_dir_all(&p);
                } else {
                    let _ = std::fs::remove_file(&p);
                }
            }
        }
        return Err(OpError::refused(format!(
            "the archive holds {n:?}, which is not a plain file: refused"
        )));
    }
    res?;
    Ok(serde_json::Value::Null)
}

/// `decompressor < archive | tar ...`: the archive is the input, tar's standard output is returned.
fn through(
    archive: &Path,
    comp: ArchiveCompression,
    mut tar: Command,
    token: Option<&JobToken>,
) -> Result<String, OpError> {
    let input = std::fs::File::open(archive).map_err(|e| OpError::failed(e.to_string()))?;
    match compressor(comp) {
        None => {
            let c = tar
                .stdin(Stdio::from(input))
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .map_err(|e| spawn_err("tar", e))?;
            let _reg = Registered::new(token, &[c.id()]);
            let o = c
                .wait_with_output()
                .map_err(|e| OpError::failed(e.to_string()))?;
            status("tar", &o)?;
            Ok(String::from_utf8_lossy(&o.stdout).to_string())
        }
        Some((prog, _, dargs)) => {
            let mut dec = cmd(prog)
                .args(dargs)
                .stdin(Stdio::from(input))
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .map_err(|e| spawn_err(prog, e))?;
            let dec_out = dec.stdout.take().expect("piped stdout");
            let tr = tar
                .stdin(Stdio::from(dec_out))
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn();
            let tr = match tr {
                Ok(t) => t,
                Err(e) => {
                    let _ = dec.kill();
                    let _ = dec.wait();
                    return Err(spawn_err("tar", e));
                }
            };
            let _reg = Registered::new(token, &[dec.id(), tr.id()]);
            let t_out = tr
                .wait_with_output()
                .map_err(|e| OpError::failed(e.to_string()))?;
            let d_out = dec
                .wait_with_output()
                .map_err(|e| OpError::failed(e.to_string()))?;
            status(prog, &d_out)?;
            status("tar", &t_out)?;
            Ok(String::from_utf8_lossy(&t_out.stdout).to_string())
        }
    }
}

/// A volume's file tree restored into a directory of the write roots: the listing is read first and refused when a member is
/// absolute, climbs with `..`, or is a link that points out of the tree; then it is extracted without taking owners from the archive.
pub fn restore_tree(
    ctx: &Ctx,
    archive: &AbsPath,
    target: &AbsPath,
    comp: ArchiveCompression,
    token: Option<&JobToken>,
) -> OpResult {
    let a = below_root(ctx, archive)?;
    let m = std::fs::symlink_metadata(&a)
        .map_err(|e| OpError::refused(format!("{}: {e}", a.display())))?;
    if !m.is_file() {
        return Err(OpError::refused(format!(
            "{} is not a plain file",
            a.display()
        )));
    }
    let t = PathBuf::from(target.as_str());
    crate::paths::plain(&t).map_err(OpError::refused)?;
    if ctx.enforce {
        let root = ctx
            .policy
            .rw_roots
            .iter()
            .find(|r| t != r.as_path() && t.starts_with(r))
            .ok_or_else(|| {
                OpError::refused(format!("{} is not below a write root", t.display()))
            })?;
        let mut cur = root.clone();
        for c in
            std::iter::once(None).chain(t.strip_prefix(root).unwrap_or(&t).components().map(Some))
        {
            if let Some(c) = c {
                cur.push(c);
            }
            let m = std::fs::symlink_metadata(&cur)
                .map_err(|e| OpError::refused(format!("{}: {e}", cur.display())))?;
            if !m.is_dir() || ctx.policy.open_to_api(&m) {
                return Err(OpError::refused(format!(
                    "{} is not a directory closed to the API",
                    cur.display()
                )));
            }
        }
        let real = super::own::canon(&t);
        if horcrux_isolate::rw_paths_of_other_vms("")
            .iter()
            .any(|h| super::own::canon(h).starts_with(&real))
        {
            return Err(OpError::refused(format!(
                "a running VM has a disk below {}",
                t.display()
            )));
        }
    }
    let mut list = cmd("tar");
    list.args(["-t", "-v", "-f", "-"]);
    let text = through(&a, comp, list, token)?;
    for l in text.lines() {
        let (name, link) = if let Some((n, l)) = l.split_once(" -> ") {
            (n, Some(l))
        } else if let Some((n, l)) = l.split_once(" link to ") {
            (n, Some(l))
        } else {
            (l, None)
        };
        let member = name.split_whitespace().last().unwrap_or("");
        let bad = |p: &str| p.starts_with('/') || p.split('/').any(|c| c == "..");
        if bad(member) || link.is_some_and(bad) {
            return Err(OpError::refused(format!(
                "the archive has a member that leaves the target: {l:?}"
            )));
        }
    }
    let mut tar = cmd("tar");
    tar.args(["-x", "--no-same-owner", "--no-overwrite-dir", "-C"])
        .arg(&t)
        .args(["-f", "-"]);
    through(&a, comp, tar, token)?;
    Ok(serde_json::Value::Null)
}

pub fn delete(ctx: &Ctx, path: &AbsPath) -> OpResult {
    let p = below_root(ctx, path)?;
    let m = std::fs::symlink_metadata(&p)
        .map_err(|e| OpError::refused(format!("{}: {e}", p.display())))?;
    if !m.is_file() {
        return Err(OpError::refused(format!(
            "{} is not a plain file",
            p.display()
        )));
    }
    std::fs::remove_file(&p).map_err(|e| OpError::failed(format!("{}: {e}", p.display())))?;
    Ok(serde_json::Value::Null)
}

// ---- disks ---------------------------------------------------------------------------------------------------------------------

pub fn disk_export(ctx: &Ctx, src: &AbsPath, dst: &AbsPath, force_share: bool) -> OpResult {
    let s = Path::new(src.as_str());
    if ctx.enforce {
        crate::paths::check(
            &ctx.policy,
            s,
            crate::paths::Kind::File,
            crate::paths::Want::Ro,
        )
        .map_err(OpError::refused)?;
    }
    let d = Path::new(dst.as_str());
    crate::paths::plain(d).map_err(OpError::refused)?;
    if ctx.enforce {
        let parent = d
            .parent()
            .ok_or_else(|| OpError::refused("no parent directory"))?;
        let pa =
            AbsPath::new(&parent.to_string_lossy()).map_err(|e| OpError::refused(e.to_string()))?;
        scratch_dir(ctx, &pa, true)?;
        ArcName::new(d.file_name().and_then(|n| n.to_str()).unwrap_or(""))
            .map_err(|e| OpError::refused(e.to_string()))?;
    }
    if std::fs::symlink_metadata(d).is_ok() {
        return Err(OpError::refused(format!("{} exists already", d.display())));
    }
    if !s.exists() {
        return Err(OpError::failed(format!(
            "VM disk {} does not exist",
            s.display()
        )));
    }
    let q = qemu_img(ctx);
    let mut info = vec!["info", "--output=json"];
    if force_share {
        info.push("-U");
    }
    let ss = s.to_string_lossy();
    info.push(&ss);
    let t = run(&q, &info)?;
    let fmt = serde_json::from_str::<serde_json::Value>(&t)
        .ok()
        .and_then(|v| v["format"].as_str().map(str::to_string))
        .unwrap_or_else(|| "raw".into());
    let ds = d.to_string_lossy();
    let mut args = vec!["convert"];
    if force_share {
        args.push("-U");
    }
    args.extend(["-f", &fmt, "-O", "qcow2", &ss, &ds]);
    run(&q, &args)?;
    Ok(serde_json::Value::Null)
}

pub fn disk_check(ctx: &Ctx, path: &AbsPath) -> OpResult {
    let p = Path::new(path.as_str());
    crate::paths::plain(p).map_err(OpError::refused)?;
    if ctx.enforce {
        let parent = p
            .parent()
            .ok_or_else(|| OpError::refused("no parent directory"))?;
        let pa =
            AbsPath::new(&parent.to_string_lossy()).map_err(|e| OpError::refused(e.to_string()))?;
        scratch_dir(ctx, &pa, true)?;
    }
    let q = qemu_img(ctx);
    let out = Command::new(&q[0])
        .args(&q[1..])
        .args(["check", "-f", "qcow2"])
        .arg(p)
        .env_clear()
        .env("PATH", tool_path())
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .output()
        .map_err(|e| spawn_err("qemu-img", e))?;
    match out.status.code() {
        Some(0) | Some(3) => Ok(serde_json::Value::Null),
        _ => Err(OpError::failed(format!(
            "qemu-img check {}: {}{}",
            p.display(),
            String::from_utf8_lossy(&out.stdout).trim(),
            String::from_utf8_lossy(&out.stderr).trim()
        ))),
    }
}
