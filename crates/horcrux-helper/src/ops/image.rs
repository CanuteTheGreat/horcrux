//! Family 3, storage: disk image files (`qemu-img`), their removal, and the cloud-init seed ISO.
//!
//! Where: every path is below a write root of the policy (`rw_roots`, directories closed to the API: see `paths`); a backing file or
//! source below a read root as well. Whose: a new image is recorded for its VM when the request names one (root-owned owner record);
//! an image a running VM holds (the ledger) is never resized or deleted. Nothing is taken from the caller but typed values: sizes in
//! bytes, a format enum, paths that passed the checks. `qemu-img` is started with a fixed argument layout and a cleared environment.
use super::own::{self, run, run_idle};
use super::{Ctx, OpError, OpResult};
use crate::paths::{self, Kind, Want};
use crate::proto::{
    AbsPath, AnswerFileName, CloudText, ImageFormat, SnapLabel, SourceFormat, VmId,
};
use std::path::{Path, PathBuf};

pub(crate) fn qemu_img(ctx: &Ctx) -> Vec<String> {
    if !ctx.store.qemu_img.is_empty() {
        return ctx.store.qemu_img.clone();
    }
    vec![std::env::var("HORCRUX_QEMU_IMG_BIN")
        .ok()
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| "qemu-img".into())]
}

/// A path that must not exist yet, in a closed directory below a write root.
fn new_path(ctx: &Ctx, p: &AbsPath) -> Result<PathBuf, OpError> {
    if std::fs::symlink_metadata(p.as_str()).is_ok() {
        return Err(OpError::refused(format!("{} exists already", p.as_str())));
    }
    if !ctx.enforce {
        return Ok(PathBuf::from(p.as_str()));
    }
    paths::check_new(&ctx.policy, Path::new(p.as_str()), Kind::File).map_err(OpError::refused)
}

pub(super) fn existing(ctx: &Ctx, p: &AbsPath, want: Want) -> Result<PathBuf, OpError> {
    if !ctx.enforce {
        return Ok(PathBuf::from(p.as_str()));
    }
    paths::check(&ctx.policy, Path::new(p.as_str()), Kind::File, want).map_err(OpError::refused)
}

fn not_held(ctx: &Ctx, real: &Path) -> Result<(), OpError> {
    if !ctx.enforce {
        return Ok(());
    }
    let real = own::canon(real);
    if horcrux_isolate::rw_paths_of_other_vms("")
        .iter()
        .any(|h| own::canon(h) == real)
    {
        return Err(OpError::refused(format!(
            "{} is open in a running VM",
            real.display()
        )));
    }
    Ok(())
}

fn record(ctx: &Ctx, path: &Path, vm: Option<&VmId>) -> Result<(), OpError> {
    if let Some(vm) = vm {
        let r = own::record_owner(ctx, path, vm.as_str());
        if ctx.enforce {
            r?;
        }
    }
    Ok(())
}

pub fn create(
    ctx: &Ctx,
    path: &AbsPath,
    format: ImageFormat,
    size_bytes: u64,
    backing: Option<&AbsPath>,
    backing_format: Option<ImageFormat>,
    vm: Option<&VmId>,
) -> OpResult {
    let dst = new_path(ctx, path)?;
    let size = size_bytes.to_string();
    let mut a: Vec<String> = vec!["create".into(), "-f".into(), format.as_str().into()];
    if let Some(b) = backing {
        let b = existing(ctx, b, Want::Ro)?;
        a.extend(["-b".into(), b.to_string_lossy().into()]);
        a.extend([
            "-F".into(),
            backing_format.unwrap_or(ImageFormat::Qcow2).as_str().into(),
        ]);
    }
    a.push(dst.to_string_lossy().into());
    // a backed image takes its size from the backing file unless one is given: the caller always gives one here
    a.push(size);
    let args: Vec<&str> = a.iter().map(String::as_str).collect();
    run(&qemu_img(ctx), &args)?;
    if let Err(e) = record(ctx, &dst, vm) {
        let _ = std::fs::remove_file(&dst);
        return Err(e);
    }
    Ok(serde_json::json!({"path": dst.to_string_lossy()}))
}

pub fn resize(ctx: &Ctx, path: &AbsPath, format: ImageFormat, size_bytes: u64) -> OpResult {
    let real = existing(ctx, path, Want::Rw)?;
    not_held(ctx, &real)?;
    if ctx.enforce {
        let cur = virtual_size(ctx, &real)?;
        if size_bytes < cur {
            return Err(OpError::refused(
                "an image is only grown: shrinking cuts off the end of its data",
            ));
        }
    }
    run(
        &qemu_img(ctx),
        &[
            "resize",
            "-f",
            format.as_str(),
            &real.to_string_lossy(),
            &size_bytes.to_string(),
        ],
    )?;
    Ok(serde_json::Value::Null)
}

/// A qcow2 internal snapshot: `-c` takes it, `-a` goes back to it.
pub fn snapshot(
    ctx: &Ctx,
    path: &AbsPath,
    snap: &SnapLabel,
    apply: bool,
    delete: bool,
) -> OpResult {
    if apply && delete {
        return Err(OpError::refused(
            "a snapshot is applied or deleted, not both",
        ));
    }
    let real = existing(ctx, path, Want::Rw)?;
    not_held(ctx, &real)?;
    run(
        &qemu_img(ctx),
        &[
            "snapshot",
            if apply {
                "-a"
            } else if delete {
                "-d"
            } else {
                "-c"
            },
            snap.as_str(),
            &real.to_string_lossy(),
        ],
    )?;
    Ok(serde_json::Value::Null)
}

fn virtual_size(ctx: &Ctx, real: &Path) -> Result<u64, OpError> {
    let t = run(
        &qemu_img(ctx),
        &["info", "--output=json", "-U", &real.to_string_lossy()],
    )?;
    serde_json::from_str::<serde_json::Value>(&t)
        .ok()
        .and_then(|v| v["virtual-size"].as_u64())
        .ok_or_else(|| OpError::failed("qemu-img info gave no virtual size"))
}

/// The daemon reads raw and qcow2 only: a parser of a foreign format is attack surface of a root process.
pub(super) fn native_only(ctx: &Ctx, f: Option<SourceFormat>) -> Result<(), OpError> {
    match f {
        Some(f) if ctx.enforce && !f.native() => Err(OpError::refused(format!(
            "the helper reads raw and qcow2 images, not {}",
            f.as_str()
        ))),
        _ => Ok(()),
    }
}

pub fn convert(
    ctx: &Ctx,
    src: &AbsPath,
    dst: &AbsPath,
    format: ImageFormat,
    vm: Option<&VmId>,
    src_format: Option<SourceFormat>,
    from_snapshot: Option<&SnapLabel>,
) -> OpResult {
    native_only(ctx, src_format)?;
    let from = existing(ctx, src, Want::Ro)?;
    let to = new_path(ctx, dst)?;
    let from_s = from.to_string_lossy().to_string();
    let to_s = to.to_string_lossy().to_string();
    let args = convert_argv(
        from_snapshot.map(|s| s.as_str()),
        src_format,
        format,
        &from_s,
        &to_s,
    );
    let mut argv = args.iter().map(String::as_str).collect::<Vec<_>>();
    // when the caller listens, the tool prints its percentage (`-p`) and every whole percent is passed on
    let progress = own::wants_progress();
    if progress {
        argv.insert(1, "-p");
    }
    // a conversion for a VM is the user waiting for it; one without (an import) runs at idle priority
    let idle = vm.is_none();
    if progress {
        own::run_progress(&qemu_img(ctx), &argv, idle)?;
    } else if idle {
        run_idle(&qemu_img(ctx), &argv)?;
    } else {
        run(&qemu_img(ctx), &argv)?;
    }
    if let Err(e) = record(ctx, &to, vm) {
        let _ = std::fs::remove_file(&to);
        return Err(e);
    }
    Ok(serde_json::json!({"path": to.to_string_lossy()}))
}

/// The `qemu-img convert` command line. A snapshot lives in a qcow2 and the file may be open in a running VM, so it is read with `-U`.
fn convert_argv(
    snap: Option<&str>,
    src_format: Option<SourceFormat>,
    format: ImageFormat,
    from: &str,
    to: &str,
) -> Vec<String> {
    let mut a: Vec<String> = vec!["convert".into()];
    if let Some(snap) = snap {
        a.extend(["-U", "-f", "qcow2", "-l"].map(String::from));
        a.push(format!("snapshot.name={snap}"));
    } else if let Some(f) = src_format {
        a.extend(["-f".to_string(), f.as_str().to_string()]);
    }
    a.extend([
        "-O".to_string(),
        format.as_str().to_string(),
        from.to_string(),
        to.to_string(),
    ]);
    a
}

/// Open a file below an `ingest_roots` directory with no symbolic link anywhere on the way (`openat2`, `RESOLVE_NO_SYMLINKS`): the API
/// account owns these directories and could swap a component for a link between a check and the open.
fn open_ingest(ctx: &Ctx, src: &AbsPath) -> Result<std::fs::File, OpError> {
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::io::FromRawFd;
    let p = Path::new(src.as_str());
    paths::plain(p).map_err(OpError::refused)?;
    if !ctx
        .policy
        .ingest_roots
        .iter()
        .any(|r| p.starts_with(r) && p != r.as_path())
    {
        return Err(OpError::refused(format!(
            "{} is not below an ingest directory of the policy (ingest_roots)",
            src.as_str()
        )));
    }
    #[repr(C)]
    struct OpenHow {
        flags: u64,
        mode: u64,
        resolve: u64,
    }
    const SYS_OPENAT2: nix::libc::c_long = 437;
    const RESOLVE_NO_MAGICLINKS: u64 = 0x02;
    const RESOLVE_NO_SYMLINKS: u64 = 0x04;
    let c = std::ffi::CString::new(p.as_os_str().as_bytes())
        .map_err(|_| OpError::refused("path with NUL"))?;
    let how = OpenHow {
        flags: (nix::libc::O_RDONLY | nix::libc::O_CLOEXEC | nix::libc::O_NOFOLLOW) as u64,
        mode: 0,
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
        return Err(OpError::refused(format!(
            "{}: {e} (no symbolic link is followed below an ingest directory)",
            src.as_str()
        )));
    }
    // SAFETY: `fd` is a new descriptor that nothing else owns
    let f = unsafe { std::fs::File::from_raw_fd(fd as i32) };
    let m = f
        .metadata()
        .map_err(|e| OpError::failed(format!("{}: {e}", src.as_str())))?;
    if !m.is_file() {
        return Err(OpError::refused(format!(
            "{} is not a regular file",
            src.as_str()
        )));
    }
    Ok(f)
}

/// A qcow2 with a backing file or an external data file reads other files when it is converted.
fn flat_qcow2(ctx: &Ctx, snap: &Path) -> Result<(), OpError> {
    let t = run(
        &qemu_img(ctx),
        &[
            "info",
            "--output=json",
            "-f",
            "qcow2",
            &snap.to_string_lossy(),
        ],
    )?;
    let v: serde_json::Value = serde_json::from_str(&t)
        .map_err(|_| OpError::failed("qemu-img info gave no JSON for the ingested image"))?;
    let external = !v["backing-filename"].is_null()
        || !v["full-backing-filename"].is_null()
        || !v["format-specific"]["data"]["data-file"].is_null();
    if v["format"].as_str() != Some("qcow2") || external {
        return Err(OpError::refused(
            "the image is not a plain qcow2 (a backing file or an external data file is not accepted)",
        ));
    }
    Ok(())
}

pub fn ingest(
    ctx: &Ctx,
    src: &AbsPath,
    dst: &AbsPath,
    size_bytes: Option<u64>,
    vm: Option<&VmId>,
) -> OpResult {
    use std::io::{Read, Write};
    use std::os::unix::fs::OpenOptionsExt;
    if size_bytes.is_some_and(|s| !(512..=1 << 60).contains(&s) || s % 512 != 0) {
        return Err(OpError::refused(
            "image size must be a multiple of 512 bytes, at most 1 EiB",
        ));
    }
    let to = new_path(ctx, dst)?;
    let to_s = to.to_string_lossy().to_string();
    let snap = to.with_file_name(format!(
        ".{}.ingest",
        to.file_name().unwrap_or_default().to_string_lossy()
    ));
    let work = || -> Result<(), OpError> {
        let from: PathBuf = if ctx.enforce {
            // the API account can still write the source: work on a private copy, which nobody else can change
            let mut i = open_ingest(ctx, src)?;
            let mut o = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .custom_flags(nix::fcntl::OFlag::O_NOFOLLOW.bits())
                .open(&snap)
                .map_err(|e| OpError::failed(format!("{}: {e}", snap.display())))?;
            let mut buf = vec![0u8; 1 << 20];
            loop {
                let n = i
                    .read(&mut buf)
                    .map_err(|e| OpError::failed(format!("{}: {e}", src.as_str())))?;
                if n == 0 {
                    break;
                }
                o.write_all(&buf[..n])
                    .map_err(|e| OpError::failed(format!("{}: {e}", snap.display())))?;
            }
            o.sync_all().ok();
            flat_qcow2(ctx, &snap)?;
            snap.clone()
        } else {
            PathBuf::from(src.as_str())
        };
        run(
            &qemu_img(ctx),
            &[
                "convert",
                "-f",
                "qcow2",
                "-O",
                "qcow2",
                &from.to_string_lossy(),
                &to_s,
            ],
        )?;
        if let Some(size) = size_bytes {
            if !ctx.enforce || size > virtual_size(ctx, &to)? {
                run(
                    &qemu_img(ctx),
                    &["resize", "-f", "qcow2", &to_s, &size.to_string()],
                )?;
            }
        }
        if let Ok(f) = std::fs::File::open(&to) {
            let _ = f.sync_all();
        }
        record(ctx, &to, vm)
    };
    let r = work();
    let _ = std::fs::remove_file(&snap);
    match r {
        Ok(()) => Ok(serde_json::json!({"path": to_s})),
        Err(e) => {
            let _ = std::fs::remove_file(&to);
            Err(e)
        }
    }
}

pub fn copy(ctx: &Ctx, src: &AbsPath, dst: &AbsPath, vm: Option<&VmId>) -> OpResult {
    use std::io::{Read, Write};
    use std::os::unix::fs::OpenOptionsExt;
    let from = existing(ctx, src, Want::Ro)?;
    let to = new_path(ctx, dst)?;
    let mut i = std::fs::File::open(&from)
        .map_err(|e| OpError::failed(format!("{}: {e}", from.display())))?;
    let mut o = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(nix::fcntl::OFlag::O_NOFOLLOW.bits())
        .open(&to)
        .map_err(|e| OpError::failed(format!("{}: {e}", to.display())))?;
    let mut buf = vec![0u8; 1 << 20];
    let r: std::io::Result<()> = (|| loop {
        let n = i.read(&mut buf)?;
        if n == 0 {
            return Ok(());
        }
        if buf[..n].iter().all(|b| *b == 0) {
            // keep the copy sparse
            use std::io::Seek;
            o.seek(std::io::SeekFrom::Current(n as i64))?;
        } else {
            o.write_all(&buf[..n])?;
        }
    })();
    let r = r.and_then(|_| {
        let len = i.metadata()?.len();
        o.set_len(len)
    });
    if let Err(e) = r {
        let _ = std::fs::remove_file(&to);
        return Err(OpError::failed(format!("copy {}: {e}", to.display())));
    }
    if let Err(e) = record(ctx, &to, vm) {
        let _ = std::fs::remove_file(&to);
        return Err(e);
    }
    Ok(serde_json::json!({"path": to.to_string_lossy()}))
}

pub fn compare(ctx: &Ctx, src: &AbsPath, dst: &AbsPath, format: SourceFormat) -> OpResult {
    native_only(ctx, Some(format))?;
    let from = existing(ctx, src, Want::Ro)?;
    let to = existing(ctx, dst, Want::Ro)?;
    run_idle(
        &qemu_img(ctx),
        &[
            "compare",
            "-U",
            "-f",
            format.as_str(),
            "-F",
            "qcow2",
            &from.to_string_lossy(),
            &to.to_string_lossy(),
        ],
    )?;
    Ok(serde_json::Value::Null)
}

pub fn flatten(ctx: &Ctx, src: &AbsPath, dst: &AbsPath) -> OpResult {
    let from = existing(ctx, src, Want::Ro)?;
    let to = new_path(ctx, dst)?;
    if let Err(e) = run(
        &qemu_img(ctx),
        &[
            "convert",
            "-U",
            "-O",
            "qcow2",
            &from.to_string_lossy(),
            &to.to_string_lossy(),
        ],
    ) {
        let _ = std::fs::remove_file(to);
        return Err(e);
    }
    Ok(serde_json::Value::Null)
}

pub fn info(ctx: &Ctx, path: &AbsPath) -> OpResult {
    // a read: a file below a write or read root (the API gets sizes of images it can no longer open itself)
    let real = existing(ctx, path, Want::Ro)?;
    let t = run(
        &qemu_img(ctx),
        &["info", "--output=json", "-U", &real.to_string_lossy()],
    )?;
    Ok(serde_json::json!({"text": t}))
}

pub fn delete(ctx: &Ctx, path: &AbsPath) -> OpResult {
    let real = existing(ctx, path, Want::Rw)?;
    not_held(ctx, &real)?;
    if ctx.enforce {
        if let Some(o) =
            own::owner_of(ctx, &real).or_else(|| own::owner_of(ctx, Path::new(path.as_str())))
        {
            if own::vm_is_running(&o) {
                return Err(OpError::refused(format!(
                    "{} belongs to VM {o}, which is running",
                    path.as_str()
                )));
            }
        }
    }
    std::fs::remove_file(&real).map_err(|e| OpError::failed(format!("{}: {e}", real.display())))?;
    own::forget_owner(ctx, &real);
    own::forget_owner(ctx, Path::new(path.as_str()));
    Ok(serde_json::Value::Null)
}

/// The ISO writers, in the order the API always tried them; a missing one is skipped.
const ISO_TOOLS: [&str; 3] = ["genisoimage", "mkisofs", "xorriso"];

/// The folder of a new file may not exist yet (a fresh data directory has no `cloudinit/` until the first seed is made; the API
/// made it itself before the seed was built here, so nothing makes it now: run 70944, "<folder>/.cidata-...: No such file or
/// directory", an HTTP 500 for a VM made from a cloud image). Make it, as the helper (root, mode 0755, closed to the API).
/// With the policy on, only below a write root, component by component: nothing that exists may be a symlink or a file, and
/// `..` is never followed. Two requests at once are fine: a folder that appeared meanwhile is the one wanted.
fn ensure_parent(ctx: &Ctx, path: &AbsPath) -> Result<(), OpError> {
    use std::os::unix::fs::DirBuilderExt;
    let Some(parent) = Path::new(path.as_str()).parent() else {
        return Ok(());
    };
    if parent.is_dir() {
        return Ok(());
    }
    let mut cur = if ctx.enforce {
        let Some(root) = ctx.policy.rw_roots.iter().find(|r| parent.starts_with(r)) else {
            return Err(OpError::refused(format!(
                "{} is not below a directory the policy allows",
                path.as_str()
            )));
        };
        root.to_path_buf()
    } else {
        PathBuf::new()
    };
    let rest = if ctx.enforce {
        parent.strip_prefix(&cur).unwrap_or(parent)
    } else {
        parent
    };
    for c in rest.components() {
        use std::path::Component;
        match c {
            Component::RootDir | Component::Normal(_) => cur.push(c),
            _ => {
                return Err(OpError::refused(format!(
                    "{} is not a plain path",
                    path.as_str()
                )))
            }
        }
        match std::fs::symlink_metadata(&cur) {
            Ok(m) if m.is_dir() => {}
            Ok(_) => {
                return Err(OpError::refused(format!(
                    "{} is not a directory",
                    cur.display()
                )))
            }
            Err(_) => match std::fs::DirBuilder::new().mode(0o755).create(&cur) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && cur.is_dir() => {}
                Err(e) => {
                    return Err(OpError::failed(format!(
                        "cannot make the folder {}: {e}",
                        cur.display()
                    )))
                }
            },
        }
    }
    Ok(())
}

pub fn cloud_init_iso(
    ctx: &Ctx,
    path: &AbsPath,
    user_data: &CloudText,
    meta_data: &CloudText,
    network_config: Option<&CloudText>,
    vm: Option<&VmId>,
) -> OpResult {
    let mut files = vec![
        ("user-data", user_data.as_str()),
        ("meta-data", meta_data.as_str()),
    ];
    if let Some(n) = network_config {
        files.push(("network-config", n.as_str()));
    }
    iso_of_files(ctx, path, "cidata", ".cidata", &files, vm)
}

/// A new, empty staging directory below `parent`, for one request only. The name carries a counter: two requests in the same
/// nanosecond got the same name (main run 74152), and the old code then removed the directory of the other request. A
/// directory that is already there is never touched, the next number is taken.
fn new_stage_dir(parent: &std::path::Path, prefix: &str) -> Result<std::path::PathBuf, OpError> {
    use std::os::unix::fs::DirBuilderExt;
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    for _ in 0..16 {
        let stage = parent.join(format!(
            "{prefix}-{}-{nanos}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        match std::fs::DirBuilder::new().mode(0o700).create(&stage) {
            Ok(()) => return Ok(stage),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(OpError::failed(format!("{}: {e}", stage.display()))),
        }
    }
    Err(OpError::failed(format!(
        "{}: no free name for a staging directory",
        parent.display()
    )))
}

/// The unattended-install disc: one file, volume id `HXANSWERS`.
pub fn answers_iso(
    ctx: &Ctx,
    path: &AbsPath,
    file_name: &AnswerFileName,
    content: &CloudText,
    vm: Option<&VmId>,
) -> OpResult {
    iso_of_files(
        ctx,
        path,
        "HXANSWERS",
        ".answers",
        &[(file_name.as_str(), content.as_str())],
        vm,
    )
}

fn iso_of_files(
    ctx: &Ctx,
    path: &AbsPath,
    volid: &str,
    stage_prefix: &str,
    files: &[(&str, &str)],
    vm: Option<&VmId>,
) -> OpResult {
    if std::fs::symlink_metadata(path.as_str()).is_err() {
        ensure_parent(ctx, path)?;
    }
    let to = new_path(ctx, path)?;
    let parent = to
        .parent()
        .ok_or_else(|| OpError::refused("no parent directory"))?;
    // the staging directory is made by the helper, in a directory the API cannot write
    let stage = new_stage_dir(parent, stage_prefix)?;
    let done = (|| -> Result<(), OpError> {
        for (n, t) in files {
            std::fs::write(stage.join(n), t)
                .map_err(|e| OpError::failed(format!("{}/{n}: {e}", stage.display())))?;
        }
        let mut last = String::from("no ISO writer is installed (genisoimage, mkisofs or xorriso)");
        for tool in ISO_TOOLS {
            let mut a: Vec<String> = Vec::new();
            if tool == "xorriso" {
                a.extend(["-as".into(), "mkisofs".into()]);
            }
            a.extend([
                "-output".into(),
                to.to_string_lossy().into(),
                "-volid".into(),
                volid.into(),
                "-joliet".into(),
                "-rock".into(),
                stage.to_string_lossy().into(),
            ]);
            let args: Vec<&str> = a.iter().map(String::as_str).collect();
            let prog = if ctx.store.iso_tools.is_empty() {
                vec![tool.to_string()]
            } else if let Some(t) = ctx.store.iso_tools.iter().find(|t| t.ends_with(tool)) {
                vec![t.clone()]
            } else {
                continue;
            };
            match run(&prog, &args) {
                Ok(_) => return Ok(()),
                Err(e) => last = e.msg,
            }
        }
        Err(OpError::failed(last))
    })();
    let _ = std::fs::remove_dir_all(&stage);
    if let Err(e) = done {
        let _ = std::fs::remove_file(&to);
        return Err(e);
    }
    if let Err(e) = record(ctx, &to, vm) {
        let _ = std::fs::remove_file(&to);
        return Err(e);
    }
    Ok(serde_json::json!({"path": to.to_string_lossy()}))
}

#[cfg(test)]
mod tests {
    /// The helper in-process (policy off, as the API's own tests and the CI depth run use it): the seed's folder does not exist
    /// (a fresh data directory), eight seeds are asked at once (run 70944: "<folder>/.cidata-...: No such file or directory").
    #[test]
    fn a_seed_makes_its_missing_folder_with_the_policy_off_and_with_requests_at_once() {
        use crate::ops::Ctx;
        use crate::policy::Policy;
        use crate::proto::{AbsPath, CloudText};
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        let tool = d.path().join("genisoimage");
        std::fs::write(
            &tool,
            "#!/bin/sh\nwhile [ $# -gt 1 ]; do [ \"$1\" = -output ] && out=$2; shift; done\n: > \"$out\"\n",
        )
        .unwrap();
        std::fs::set_permissions(&tool, std::fs::Permissions::from_mode(0o755)).unwrap();
        let mut ctx = Ctx::new(Policy::builtin());
        ctx.enforce = false;
        ctx.store.iso_tools = vec![tool.display().to_string()];
        let dir = d.path().join("data/cloudinit");
        let ctx = std::sync::Arc::new(ctx);
        let hs: Vec<_> = (0..8)
            .map(|i| {
                let (ctx, dir) = (ctx.clone(), dir.clone());
                std::thread::spawn(move || {
                    let p =
                        AbsPath::new(&format!("{}/cloudinit-vm-{i}.iso", dir.display())).unwrap();
                    let t = CloudText::new("#cloud-config\n").unwrap();
                    super::cloud_init_iso(&ctx, &p, &t, &t, None, None)
                })
            })
            .collect();
        for (i, h) in hs.into_iter().enumerate() {
            let r = h.join().unwrap();
            assert!(r.is_ok(), "request {i}: {:?}", r.err());
            assert!(dir.join(format!("cloudinit-vm-{i}.iso")).is_file());
        }
    }

    /// Every request has its own staging directory, whatever the clock says, and only the helper can read it.
    #[test]
    fn a_staging_directory_is_never_shared() {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        let hs: Vec<_> = (0..16)
            .map(|_| {
                let p = d.path().to_path_buf();
                std::thread::spawn(move || {
                    (0..200)
                        .map(|_| super::new_stage_dir(&p, ".cidata").unwrap())
                        .collect::<Vec<_>>()
                })
            })
            .collect();
        let mut all: Vec<_> = hs.into_iter().flat_map(|h| h.join().unwrap()).collect();
        let n = all.len();
        let mode = std::fs::metadata(&all[0]).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o700);
        all.sort();
        all.dedup();
        assert_eq!((n, all.len()), (3200, 3200));
    }

    #[test]
    fn snapshot_clone_reads_the_named_internal_snapshot() {
        let a = super::convert_argv(
            Some("snap-1"),
            None,
            super::ImageFormat::Qcow2,
            "/v/a.qcow2",
            "/v/b.qcow2",
        );
        assert_eq!(
            a.join(" "),
            "convert -U -f qcow2 -l snapshot.name=snap-1 -O qcow2 /v/a.qcow2 /v/b.qcow2"
        );
    }
}
