//! Container move bundles: a tar FILE into a stage directory, and a stage directory into a tar FILE. Nothing streams over the socket.
//!
//! Where: a stage is a directory directly below a policy `move_roots` directory (root-owned, closed to the API); the tar file lies in a
//! scratch directory of the API (`.stage-*`, made by `backup_scratch`) directly below the same root, so the API writes the bundle it
//! received and reads the bundle it sends without being able to touch a stage.
//!
//! Extraction: the archive is read once and every member is checked ([`super::tarwalk`]: no absolute name, no `..`, nothing written
//! below a symbolic link the archive made, hard links only to regular members, no block devices) before it is handed to GNU tar
//! (`--numeric-owner --xattrs`, a cleared environment, in the archive cgroup, at idle priority); what fails leaves no stage behind.
//! Creation: GNU tar (`-S`, numeric owners, extended attributes) of the top level of the stage; a top-level symbolic link is followed
//! (the LXC container directory is linked into the stage), but only into a policy `lxc_paths` directory.
use super::{own, tarwalk, Ctx, OpError, OpResult};
use crate::paths;
use crate::proto::{AbsPath, ScratchName};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

fn plain_name(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 80
        && !s.starts_with(['-', '.'])
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

fn tar_cmd(ctx: &Ctx) -> Command {
    let mut c = Command::new(own::san_tool(ctx, "tar")[0].clone());
    c.env_clear()
        .env("PATH", own::tool_path())
        .env("LC_ALL", "C");
    horcrux_common::helper_guard::limit_only(horcrux_common::helper_guard::Class::Archive)
        .apply(&mut c);
    own::idle_priority(&mut c);
    use std::os::unix::process::CommandExt;
    // SAFETY: prctl is async-signal-safe; nothing else runs in the hook
    unsafe {
        c.pre_exec(|| {
            nix::libc::prctl(nix::libc::PR_SET_PDEATHSIG, nix::libc::SIGKILL);
            Ok(())
        });
    }
    c
}

/// The move root above `path`, made (root-owned, 0755) when it is missing: the scratch directory of a bundle is made before its stage.
pub(super) fn ensure_move_root(ctx: &Ctx, path: &Path) {
    if let Some(parent) = path.parent() {
        if ctx.enforce
            && ctx.policy.move_roots.iter().any(|r| r == parent)
            && std::fs::symlink_metadata(parent).is_err()
        {
            let _ = std::fs::create_dir_all(parent);
            let _ = std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o755));
        }
    }
}

/// `<move root>/<name>`: the directory a bundle is unpacked in, or read from.
fn stage_path(ctx: &Ctx, stage: &AbsPath, create_root: bool) -> Result<PathBuf, OpError> {
    let p = stage.as_path();
    paths::plain(p).map_err(OpError::refused)?;
    if !ctx.enforce {
        return Ok(p.to_path_buf());
    }
    let parent = p
        .parent()
        .ok_or_else(|| OpError::refused("no parent directory"))?;
    let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
    if !plain_name(name) || !ctx.policy.move_roots.iter().any(|r| r == parent) {
        return Err(OpError::refused(format!(
            "{} is not a directory directly below a move root of the policy (move_roots)",
            stage.as_str()
        )));
    }
    paths::closed_dir(&ctx.policy, &ctx.policy.move_roots, parent, create_root)
        .map_err(OpError::refused)?;
    Ok(p.to_path_buf())
}

/// A tar file directly in a scratch directory of the API, which lies directly below a move root.
fn archive_path(ctx: &Ctx, archive: &AbsPath) -> Result<PathBuf, OpError> {
    let p = archive.as_path();
    paths::plain(p).map_err(OpError::refused)?;
    if !ctx.enforce {
        return Ok(p.to_path_buf());
    }
    let scratch = p
        .parent()
        .ok_or_else(|| OpError::refused("no parent directory"))?;
    let root = scratch
        .parent()
        .ok_or_else(|| OpError::refused("no scratch directory"))?;
    let sname = scratch.file_name().and_then(|n| n.to_str()).unwrap_or("");
    let fname = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
    if ScratchName::new(sname).is_err()
        || !plain_name(fname)
        || !fname.ends_with(".tar")
        || !ctx.policy.move_roots.iter().any(|r| r == root)
    {
        return Err(OpError::refused(format!(
            "{} is not a .tar file in a scratch directory below a move root of the policy",
            archive.as_str()
        )));
    }
    paths::closed_dir(&ctx.policy, &ctx.policy.move_roots, root, false)
        .map_err(OpError::refused)?;
    let m = std::fs::symlink_metadata(scratch)
        .map_err(|e| OpError::refused(format!("{}: {e}", scratch.display())))?;
    let api = ctx.policy.api.map(|a| a.0);
    if m.file_type().is_symlink() || !m.is_dir() || api.is_some_and(|a| m.uid() != a) {
        return Err(OpError::refused(format!(
            "{} is not a scratch directory of the API account",
            scratch.display()
        )));
    }
    Ok(p.to_path_buf())
}

fn stderr_text(b: &[u8]) -> String {
    String::from_utf8_lossy(b)
        .trim()
        .chars()
        .take(600)
        .collect()
}

pub fn extract(ctx: &Ctx, archive: &AbsPath, stage: &AbsPath) -> OpResult {
    let stage = stage_path(ctx, stage, true)?;
    let arch = archive_path(ctx, archive)?;
    let file = if ctx.enforce {
        own::open_nosym(&arch, nix::libc::O_RDONLY, 0)
    } else {
        std::fs::File::open(&arch)
    }
    .map_err(|e| OpError::refused(format!("{}: {e}", arch.display())))?;
    let m = file
        .metadata()
        .map_err(|e| OpError::failed(format!("{}: {e}", arch.display())))?;
    if !m.is_file() {
        return Err(OpError::refused(format!(
            "{} is not a regular file",
            arch.display()
        )));
    }
    // a stage is new, or an empty directory
    match std::fs::symlink_metadata(&stage) {
        Ok(m) if m.is_dir() => {
            if std::fs::read_dir(&stage)
                .map_err(|e| OpError::failed(format!("{}: {e}", stage.display())))?
                .next()
                .is_some()
            {
                return Err(OpError::refused(format!(
                    "{} is not empty",
                    stage.display()
                )));
            }
        }
        Ok(_) => {
            return Err(OpError::refused(format!(
                "{} exists and is not a directory",
                stage.display()
            )))
        }
        Err(_) => {
            let r = if ctx.enforce {
                std::fs::create_dir(&stage)
            } else {
                std::fs::create_dir_all(&stage)
            };
            r.map_err(|e| OpError::failed(format!("{}: {e}", stage.display())))?;
            let _ = std::fs::set_permissions(&stage, std::fs::Permissions::from_mode(0o755));
        }
    }
    let mut c = tar_cmd(ctx);
    c.args([
        "-x",
        "--numeric-owner",
        "--xattrs",
        "--same-owner",
        "-p",
        "-f",
        "-",
        "-C",
    ])
    .arg(&stage)
    .stdin(Stdio::piped())
    .stdout(Stdio::null())
    .stderr(Stdio::piped());
    let mut child = c.spawn().map_err(|e| {
        let _ = std::fs::remove_dir_all(&stage);
        OpError::failed(format!("tar: {e}"))
    })?;
    let mut stdin = child.stdin.take().expect("piped");
    let err_thread = {
        let mut e = child.stderr.take().expect("piped");
        std::thread::spawn(move || {
            use std::io::Read;
            let mut b = Vec::new();
            let _ = e.by_ref().take(64 * 1024).read_to_end(&mut b);
            b
        })
    };
    let mut rules = tarwalk::Rules::default();
    let mut reader = std::io::BufReader::with_capacity(256 * 1024, file);
    let walked = tarwalk::walk(&mut reader, &mut stdin, &mut rules);
    drop(stdin);
    if walked.is_err() {
        let _ = child.kill();
    }
    let status = child.wait();
    let err = err_thread.join().unwrap_or_default();
    let fail = |msg: String| {
        let _ = std::fs::remove_dir_all(&stage);
        Err(OpError::failed(msg))
    };
    if let Err(e) = walked {
        let _ = std::fs::remove_dir_all(&stage);
        return Err(OpError::refused(format!("bundle refused: {e}")));
    }
    match status {
        Ok(s) if s.success() => Ok(serde_json::json!({"members": rules.members})),
        Ok(s) => fail(format!("tar failed ({s}): {}", stderr_text(&err))),
        Err(e) => fail(format!("tar: {e}")),
    }
}

/// The arguments for one top-level entry of a stage: a plain entry is taken as it is, a link into the container store is followed.
fn entry_args(ctx: &Ctx, stage: &Path, name: &str) -> Result<Vec<String>, OpError> {
    if !plain_name(name) {
        return Err(OpError::refused(format!(
            "the stage holds {name:?}, which is not a plain name"
        )));
    }
    let path = stage.join(name);
    match std::fs::read_link(&path) {
        Ok(target) => {
            let parent = target.parent().unwrap_or(Path::new("/")).to_path_buf();
            let base = target
                .file_name()
                .and_then(|b| b.to_str())
                .unwrap_or("")
                .to_string();
            paths::plain(&target).map_err(OpError::refused)?;
            if !plain_name(&base) {
                return Err(OpError::refused(format!(
                    "{name} leads to {}, which is not a plain directory name",
                    target.display()
                )));
            }
            if ctx.enforce && !ctx.policy.lxc_paths.iter().any(|r| parent.starts_with(r)) {
                return Err(OpError::refused(format!(
                    "{name} leads to {}, which is not below a container directory of the policy (lxc_paths)",
                    target.display()
                )));
            }
            Ok(vec![
                "-C".into(),
                parent.display().to_string(),
                format!("--transform=s,^{}/,{}/,", base.replace('.', "\\."), name),
                format!("--transform=s,^{}$,{},", base.replace('.', "\\."), name),
                base,
            ])
        }
        Err(_) => Ok(vec![
            "-C".into(),
            stage.display().to_string(),
            name.to_string(),
        ]),
    }
}

pub fn create(ctx: &Ctx, stage: &AbsPath, archive: &AbsPath) -> OpResult {
    let stage = stage_path(ctx, stage, false)?;
    let arch = archive_path(ctx, archive)?;
    let m = std::fs::symlink_metadata(&stage)
        .map_err(|e| OpError::refused(format!("{}: {e}", stage.display())))?;
    if m.file_type().is_symlink() || !m.is_dir() {
        return Err(OpError::refused(format!(
            "{} is not a directory",
            stage.display()
        )));
    }
    let mut names: Vec<String> = std::fs::read_dir(&stage)
        .map_err(|e| OpError::failed(format!("{}: {e}", stage.display())))?
        .flatten()
        .map(|e| e.file_name().to_string_lossy().to_string())
        .collect();
    names.sort();
    if names.is_empty() {
        return Err(OpError::refused(format!("{} is empty", stage.display())));
    }
    let mut args: Vec<String> = vec![
        "--numeric-owner".into(),
        "--xattrs".into(),
        "-cSf".into(),
        "-".into(),
    ];
    for n in &names {
        args.extend(entry_args(ctx, &stage, n)?);
    }
    use std::os::unix::fs::OpenOptionsExt;
    let out = if ctx.enforce {
        own::open_nosym(
            &arch,
            nix::libc::O_WRONLY | nix::libc::O_CREAT | nix::libc::O_EXCL,
            0o600,
        )
    } else {
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&arch)
    }
    .map_err(|e| OpError::refused(format!("{}: {e}", arch.display())))?;
    if let Some((uid, gid)) = ctx.policy.api.filter(|_| ctx.enforce) {
        std::os::unix::fs::fchown(&out, Some(uid), Some(gid))
            .map_err(|e| OpError::failed(format!("{}: {e}", arch.display())))?;
    }
    let o = tar_cmd(ctx)
        .args(&args)
        .stdin(Stdio::null())
        .stdout(Stdio::from(out))
        .stderr(Stdio::piped())
        .output();
    let o = match o {
        Ok(o) => o,
        Err(e) => {
            let _ = std::fs::remove_file(&arch);
            return Err(OpError::failed(format!("tar: {e}")));
        }
    };
    // exit 1 is tar's "a file changed as it was read" (a log line of the stopped container): the data went through
    let code = o.status.code();
    if code != Some(0) && code != Some(1) {
        let _ = std::fs::remove_file(&arch);
        return Err(OpError::failed(format!(
            "tar of the bundle failed ({}): {}",
            o.status,
            stderr_text(&o.stderr)
        )));
    }
    let size = std::fs::metadata(&arch).map(|m| m.len()).unwrap_or(0);
    Ok(serde_json::json!({"size": size, "warnings": code == Some(1)}))
}
