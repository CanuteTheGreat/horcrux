//! Backup archive format and the external tools that read/write it.
//!
//! An archive is a tar file (optionally compressed with zstd, gzip or lzo)
//! holding:
//! - `horcrux-backup.json`: the [`Manifest`] (guest config + file list with
//!   SHA-256 of every payload file),
//! - VM backups: `disk-N.qcow2`, a standalone (flattened) copy of every VM
//!   disk made with `qemu-img convert`,
//! - container backups: `rootfs.tar` (the container filesystem; for LXC the
//!   whole container directory including its `config`) and, for
//!   Docker/Podman, `inspect.json` (image config needed to recreate it).
use super::{Compression, TargetType};
use horcrux_common::job_lock::YieldGate;
use horcrux_common::{Error, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

pub const MANIFEST_NAME: &str = "horcrux-backup.json";
pub const FORMAT_VERSION: u32 = 1;

/// One payload file in the archive.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ArchiveFile {
    /// File name inside the archive.
    pub name: String,
    /// What the file is: "disk", "rootfs" or "inspect".
    pub kind: String,
    pub size: u64,
    pub sha256: String,
    /// Disk image format inside the archive ("qcow2"), for disks.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub format: Option<String>,
    /// Path of the source the file was made from (informational).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
}

/// `horcrux-backup.json`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Manifest {
    pub format_version: u32,
    pub backup_id: String,
    pub target_type: TargetType,
    pub target_id: String,
    pub target_name: String,
    pub created_at: i64,
    /// `VmConfig` or `ContainerConfig` of the guest at backup time.
    pub config: serde_json::Value,
    /// Container runtime ("docker", "podman", "lxc", ...), for containers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime: Option<String>,
    pub files: Vec<ArchiveFile>,
}

pub fn file_extension(c: &Compression) -> &'static str {
    match c {
        Compression::None => "tar",
        Compression::Gzip => "tar.gz",
        Compression::Lzo => "tar.lzo",
        Compression::Zstd => "tar.zst",
        Compression::Dedup => super::dedup::INDEX_EXT,
    }
}

/// (program, compress args, decompress args) for a compression.
fn compressor(
    c: &Compression,
) -> Option<(
    &'static str,
    &'static [&'static str],
    &'static [&'static str],
)> {
    match c {
        Compression::None | Compression::Dedup => None,
        Compression::Gzip => Some(("gzip", &["-c"], &["-d", "-c"])),
        Compression::Lzo => Some(("lzop", &["-c"], &["-d", "-c"])),
        Compression::Zstd => Some(("zstd", &["-q", "-T2", "-c"], &["-q", "-d", "-c"])),
    }
}

fn spawn_err(prog: &str, e: std::io::Error) -> Error {
    if e.kind() == std::io::ErrorKind::NotFound {
        Error::System(format!(
            "'{prog}' is not installed on this host (needed for backups)"
        ))
    } else {
        Error::System(format!("failed to run {prog}: {e}"))
    }
}

/// True when a helper's stderr says the target filesystem is full.
pub fn is_out_of_space(stderr: &str) -> bool {
    stderr.contains("No space left on device") || stderr.contains("Disk quota exceeded")
}

/// Refuse to start writing into a (nearly) full filesystem: a plain-words
/// error instead of a helper dying half way with a raw ENOSPC.
pub fn ensure_free_space(dir: &Path, label: &str) -> Result<()> {
    const MIN_FREE: u64 = 64 * 1024 * 1024;
    if let Ok(st) = nix::sys::statvfs::statvfs(dir) {
        let free = st.blocks_available().saturating_mul(st.fragment_size());
        if free < MIN_FREE {
            return Err(Error::Conflict(format!(
                "backup storage '{label}' is full ({} MiB free); free up space or choose \
                 another storage",
                free / (1024 * 1024)
            )));
        }
    }
    Ok(())
}

fn loader_gap_error(prog: &str, out: &std::process::Output) -> Option<Error> {
    let stderr = String::from_utf8_lossy(&out.stderr);
    horcrux_common::package_update::loader_failure(out.status.code(), &stderr)
        .then(|| Error::Conflict(horcrux_common::package_update::gap_message(prog, &stderr)))
}

fn check_status(prog: &str, out: std::process::Output) -> Result<std::process::Output> {
    if out.status.success() {
        Ok(out)
    } else {
        let stderr = String::from_utf8_lossy(&out.stderr);
        if let Some(e) = loader_gap_error(prog, &out) {
            // a package update on this node has not (yet) put a library back: a plain, retryable message, never an internal error
            return Err(e);
        }
        if is_out_of_space(&stderr) {
            return Err(Error::Conflict(
                "the backup storage ran out of space while writing the backup; free up space \
                 or choose another storage and try again"
                    .to_string(),
            ));
        }
        Err(Error::System(format!(
            "{prog} failed ({}): {}",
            out.status,
            String::from_utf8_lossy(&out.stderr).trim()
        )))
    }
}

/// Run a command to completion (blocking; call from spawn_blocking).
/// A helper command (qemu-img, tar, compressors) that dies with
/// horcrux-api: if the API is killed mid-backup or mid-restore, its
/// children must not keep running, holding a VM's disk lock (so the VM
/// can't be started again) or writing into a half-finished archive.
/// PR_SET_PDEATHSIG fires when the spawning thread exits; every caller
/// waits for its children on that same thread.
fn command(prog: &str) -> Command {
    #[allow(unused_mut)]
    let mut c = Command::new(prog);
    if prog == "tar" && Path::new("/dev/zvol/rpool/horcrux/guests").is_dir() {
        // GNU tar writes 10 KiB records. Pace both packing and extraction.
        c.args(["--checkpoint=819", "--checkpoint-action=sleep=1"]);
    }
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::process::CommandExt;
        // Memory: tar, the compressors and qemu-img run in the archive cgroup with a hard limit, no swap and a low
        // priority, so a big backup or restore can fail on its own limit but never push the host into a global OOM.
        horcrux_common::helper_guard::limit_only(horcrux_common::helper_guard::Class::Archive)
            .apply(&mut c);
        // SAFETY: prctl is async-signal-safe; nothing else runs in the hook.
        unsafe {
            c.pre_exec(|| {
                nix::sys::prctl::set_pdeathsig(nix::sys::signal::Signal::SIGKILL)
                    .map_err(std::io::Error::from)
            });
        }
    }
    c
}

pub fn run(prog: &str, args: &[&str]) -> Result<std::process::Output> {
    let out = horcrux_common::package_update::retry_on_loader_gap(prog, || {
        command(prog).args(args).stdin(Stdio::null()).output()
    })
    .map_err(|e| spawn_err(prog, e))?;
    check_status(prog, out)
}

/// Async wrapper for [`run`] with owned arguments.
pub async fn run_async(prog: &'static str, args: Vec<String>) -> Result<std::process::Output> {
    tokio::task::spawn_blocking(move || {
        let refs: Vec<&str> = args.iter().map(String::as_str).collect();
        run(prog, &refs)
    })
    .await
    .map_err(|e| Error::System(format!("task failed: {e}")))?
}

/// Write `files` (relative to `dir`) into a (compressed) tar at `out`.
/// Writes to `<out>.partial` and renames on success, so a crash never
/// leaves a truncated archive under the final name.
pub fn write_archive(
    dir: &Path,
    files: &[String],
    out: &Path,
    c: &Compression,
) -> Result<Option<super::dedup::DedupStats>> {
    write_archive_gated(dir, files, out, c, None)
}

/// [`write_archive`] for background work: while the helpers (tar, compressor) run, `gate` gives
/// `job.lock` way to anyone who starts waiting for it: the helpers are stopped, the lock is
/// released, and they continue when the lock is idle again (ctg-job-queue rules).
pub fn write_archive_gated(
    dir: &Path,
    files: &[String],
    out: &Path,
    c: &Compression,
    gate: Option<&YieldGate>,
) -> Result<Option<super::dedup::DedupStats>> {
    if *c == Compression::Dedup {
        return super::dedup::write_dedup(dir, files, out).map(Some);
    }
    let partial = PathBuf::from(format!("{}.partial", out.display()));
    let result = (|| -> Result<()> {
        match compressor(c) {
            None => {
                let mut args: Vec<String> = vec![
                    "-cf".into(),
                    partial.to_string_lossy().into(),
                    "-C".into(),
                    dir.to_string_lossy().into(),
                    "--".into(),
                ];
                args.extend(files.iter().cloned());
                let refs: Vec<&str> = args.iter().map(String::as_str).collect();
                run("tar", &refs)?;
            }
            Some((prog, cargs, _)) => {
                let mut tar = command("tar")
                    .arg("-cf")
                    .arg("-")
                    .arg("-C")
                    .arg(dir)
                    .arg("--")
                    .args(files)
                    .stdin(Stdio::null())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped())
                    .spawn()
                    .map_err(|e| spawn_err("tar", e))?;
                let tar_out = tar.stdout.take().expect("piped stdout");
                let file = std::fs::File::create(&partial)?;
                let comp = command(prog)
                    .args(cargs)
                    .stdin(Stdio::from(tar_out))
                    .stdout(Stdio::from(file))
                    .stderr(Stdio::piped())
                    .spawn();
                let comp = match comp {
                    Ok(c) => c,
                    Err(e) => {
                        let _ = tar.kill();
                        let _ = tar.wait();
                        return Err(spawn_err(prog, e));
                    }
                };
                let (tar_out, comp_out) = match gate {
                    Some(g) => wait_pair_yielding(tar, comp, g)?,
                    None => {
                        let comp_out = comp.wait_with_output()?;
                        (tar.wait_with_output()?, comp_out)
                    }
                };
                check_status("tar", tar_out)?;
                check_status(prog, comp_out)?;
            }
        }
        std::fs::rename(&partial, out)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&partial);
    }
    result.map(|()| None)
}

/// Wait for the `tar | compressor` pair; whenever somebody waits for `job.lock` meanwhile, both
/// are stopped and the lock is handed over until it is idle again.  Their stderr is drained by
/// the waiting threads, so a stopped pair never fills a pipe.
fn wait_pair_yielding(
    tar: std::process::Child,
    comp: std::process::Child,
    gate: &YieldGate,
) -> Result<(std::process::Output, std::process::Output)> {
    use std::sync::atomic::{AtomicBool, Ordering};
    let pids = [tar.id(), comp.id()];
    let done = AtomicBool::new(false);
    std::thread::scope(|scope| {
        let t = scope.spawn(|| {
            let r = tar.wait_with_output();
            done.store(true, Ordering::Relaxed);
            r
        });
        let c = scope.spawn(|| {
            let r = comp.wait_with_output();
            done.store(true, Ordering::Relaxed);
            r
        });
        while !(t.is_finished() && c.is_finished()) {
            match gate.pause_pids_if_waited_on(&pids, &done) {
                Ok(true) => tracing::info!("backup archive resumed after giving job.lock way"),
                Ok(false) => {}
                Err(e) => tracing::warn!("job.lock yield failed: {e}"),
            }
            std::thread::sleep(std::time::Duration::from_millis(500));
        }
        let comp_out = c
            .join()
            .map_err(|_| Error::System("compressor wait panicked".into()))??;
        let tar_out = t
            .join()
            .map_err(|_| Error::System("tar wait panicked".into()))??;
        Ok((tar_out, comp_out))
    })
}

/// Extract the whole archive into `dir` (which must exist).
pub fn extract_archive(archive: &Path, dir: &Path, c: &Compression) -> Result<()> {
    if *c == Compression::Dedup {
        return super::dedup::extract_dedup(archive, dir);
    }
    match compressor(c) {
        None => {
            run(
                "tar",
                &[
                    "-xf",
                    &archive.to_string_lossy(),
                    "-C",
                    &dir.to_string_lossy(),
                ],
            )?;
        }
        Some((prog, _, dargs)) => {
            let input = std::fs::File::open(archive)?;
            let mut dec = command(prog)
                .args(dargs)
                .stdin(Stdio::from(input))
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .map_err(|e| spawn_err(prog, e))?;
            let dec_out = dec.stdout.take().expect("piped stdout");
            let tar = command("tar")
                .arg("-xf")
                .arg("-")
                .arg("-C")
                .arg(dir)
                .stdin(Stdio::from(dec_out))
                .stdout(Stdio::null())
                .stderr(Stdio::piped())
                .spawn();
            let tar = match tar {
                Ok(t) => t,
                Err(e) => {
                    let _ = dec.kill();
                    let _ = dec.wait();
                    return Err(spawn_err("tar", e));
                }
            };
            let tar_out = tar.wait_with_output()?;
            let dec_out = dec.wait_with_output()?;
            check_status(prog, dec_out)?;
            check_status("tar", tar_out)?;
        }
    }
    Ok(())
}

/// SHA-256 (hex) and size of a file (blocking).
pub fn sha256_file(path: &Path) -> Result<(String, u64)> {
    hash_payload(path, Path::new("/dev/zvol/rpool/horcrux/guests").is_dir())
}

fn pressure_high(sample: &str) -> bool {
    sample.lines().any(|line| {
        let mut fields = line.split_whitespace();
        let limit = match fields.next() {
            Some("some") => 20.0,
            Some("full") => 10.0,
            _ => return false,
        };
        fields
            .filter_map(|v| v.strip_prefix("avg10="))
            .any(|v| v.parse::<f64>().is_ok_and(|value| value >= limit))
    })
}

#[test]
fn pressure_uses_short_average() {
    assert!(pressure_high("some avg10=22.11 avg60=2.0"));
    assert!(pressure_high("full avg10=11.00"));
    assert!(!pressure_high("some avg10=1.0 avg60=28.0"));
}

/// Sleep that holds hashing to ~8 MiB/s while paced.
fn pace_delay(n: usize) -> std::time::Duration {
    std::time::Duration::from_secs_f64(n as f64 / 8388608.0)
}

#[test]
fn pace_delay_is_bytes_over_8mib_per_sec() {
    assert_eq!(pace_delay(0), std::time::Duration::ZERO);
    assert_eq!(
        pace_delay(8 * 1024 * 1024),
        std::time::Duration::from_secs(1)
    );
    assert_eq!(pace_delay(1 << 20), std::time::Duration::from_millis(125));
    assert_eq!(
        pace_delay(16 * 1024 * 1024),
        std::time::Duration::from_secs(2)
    );
}

pub(super) fn hash_payload(path: &Path, paced: bool) -> Result<(String, u64)> {
    hash_payload_gated(path, paced, None)
}

pub(super) fn hash_payload_gated(
    path: &Path,
    paced: bool,
    gate: Option<&YieldGate>,
) -> Result<(String, u64)> {
    use sha2::{Digest, Sha256};
    use std::io::Read;
    let mut f = std::fs::File::open(path)
        .map_err(|e| Error::System(format!("cannot open {}: {e}", path.display())))?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    let mut total = 0u64;
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        total += n as u64;
        h.update(&buf[..n]);
        if let Some(g) = gate {
            if g.someone_waits() {
                g.give_way(&std::sync::atomic::AtomicBool::new(false))?;
            }
        }
        if paced {
            while std::fs::read_to_string("/proc/pressure/io").is_ok_and(|s| pressure_high(&s)) {
                std::thread::sleep(std::time::Duration::from_secs(5));
            }
            std::thread::sleep(pace_delay(n));
        }
    }
    Ok((hex::encode(h.finalize()), total))
}

/// Hash a freshly written archive as background work: gives `job.lock` way while hashing.
pub async fn sha256_file_gated_async(
    path: PathBuf,
    gate: Option<YieldGate>,
) -> Result<(String, u64)> {
    tokio::task::spawn_blocking(move || {
        hash_payload_gated(
            &path,
            Path::new("/dev/zvol/rpool/horcrux/guests").is_dir(),
            gate.as_ref(),
        )
    })
    .await
    .map_err(|e| Error::System(format!("task failed: {e}")))?
}

pub async fn sha256_file_async(path: PathBuf) -> Result<(String, u64)> {
    tokio::task::spawn_blocking(move || sha256_file(&path))
        .await
        .map_err(|e| Error::System(format!("task failed: {e}")))?
}

/// Image format of a disk file per `qemu-img info`.
pub fn disk_format(path: &Path, force_share: bool) -> Result<String> {
    let p = path.to_string_lossy();
    let mut args = vec!["info", "--output=json"];
    if force_share {
        args.push("-U");
    }
    args.push(&p);
    let out = run("qemu-img", &args)?;
    let v: serde_json::Value = serde_json::from_slice(&out.stdout)
        .map_err(|e| Error::System(format!("qemu-img info output: {e}")))?;
    Ok(v["format"].as_str().unwrap_or("raw").to_string())
}

/// Standalone qcow2 copy of a VM disk. The VM must be stopped, or paused
/// (`force_share`: QEMU still holds the image lock but has flushed it).
pub fn export_disk(src: &Path, dst: &Path, force_share: bool) -> Result<()> {
    if !src.exists() {
        return Err(Error::System(format!(
            "VM disk {} does not exist",
            src.display()
        )));
    }
    let fmt = disk_format(src, force_share)?;
    let (src_s, dst_s) = (src.to_string_lossy(), dst.to_string_lossy());
    let mut args = vec!["convert"];
    if force_share {
        args.push("-U");
    }
    args.extend(["-f", &fmt, "-O", "qcow2", &src_s, &dst_s]);
    run("qemu-img", &args)?;
    Ok(())
}

/// `qemu-img check` a qcow2 image. Leaked clusters (exit 3) are harmless
/// and accepted; corruption (exit 2) or an unreadable image is an error.
pub fn check_disk(path: &Path) -> Result<()> {
    let out = horcrux_common::package_update::retry_on_loader_gap("qemu-img", || {
        command("qemu-img")
            .args(["check", "-f", "qcow2"])
            .arg(path)
            .stdin(Stdio::null())
            .output()
    })
    .map_err(|e| spawn_err("qemu-img", e))?;
    if let Some(e) = loader_gap_error("qemu-img", &out) {
        return Err(e);
    }
    match out.status.code() {
        Some(0) | Some(3) => Ok(()),
        _ => Err(Error::System(format!(
            "qemu-img check {}: {}{}",
            path.display(),
            String::from_utf8_lossy(&out.stdout).trim(),
            String::from_utf8_lossy(&out.stderr).trim()
        ))),
    }
}

/// Read and validate the manifest in an extracted archive directory.
pub fn read_manifest(dir: &Path) -> Result<Manifest> {
    let raw = std::fs::read(dir.join(MANIFEST_NAME))
        .map_err(|e| Error::System(format!("archive has no {MANIFEST_NAME}: {e}")))?;
    let m: Manifest = serde_json::from_slice(&raw)
        .map_err(|e| Error::System(format!("invalid {MANIFEST_NAME}: {e}")))?;
    if m.format_version > FORMAT_VERSION {
        return Err(Error::System(format!(
            "backup format version {} is newer than this Horcrux supports ({FORMAT_VERSION})",
            m.format_version
        )));
    }
    for f in &m.files {
        if f.name.contains('/') || f.name.starts_with('.') {
            return Err(Error::System(format!(
                "invalid file name '{}' in manifest",
                f.name
            )));
        }
    }
    Ok(m)
}

/// Check every payload file in an extracted archive against the manifest.
pub fn verify_extracted(dir: &Path, m: &Manifest) -> Result<()> {
    for f in &m.files {
        let p = dir.join(&f.name);
        let (sum, size) = sha256_file(&p)?;
        if sum != f.sha256 || size != f.size {
            return Err(Error::System(format!(
                "{} checksum mismatch (expected {} / {} bytes, got {} / {} bytes)",
                f.name, f.sha256, f.size, sum, size
            )));
        }
        if f.kind == "disk" {
            check_disk(&p)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn enospc_text_is_recognised() {
        assert!(super::is_out_of_space(
            "qemu-img: error while writing at byte 1048576: No space left on device"
        ));
        assert!(!super::is_out_of_space("permission denied"));
    }

    #[test]
    fn check_status_maps_a_missing_library_to_a_plain_conflict() {
        use std::os::unix::process::ExitStatusExt;
        let out = std::process::Output {
            status: std::process::ExitStatus::from_raw(127 << 8),
            stdout: vec![],
            stderr: b"qemu-img: error while loading shared libraries: libnghttp3.so.9: cannot open shared object file".to_vec(),
        };
        let e = super::check_status("qemu-img", out).unwrap_err();
        assert!(
            matches!(e, horcrux_common::Error::Conflict(m) if m.contains("libnghttp3.so.9") && m.contains("Try again"))
        );
    }

    #[test]
    fn check_status_maps_enospc_to_conflict() {
        use std::os::unix::process::ExitStatusExt;
        let out = std::process::Output {
            status: std::process::ExitStatus::from_raw(1 << 8),
            stdout: vec![],
            stderr: b"No space left on device".to_vec(),
        };
        let e = super::check_status("qemu-img", out).unwrap_err();
        assert!(matches!(e, horcrux_common::Error::Conflict(m) if m.contains("ran out of space")));
    }

    use super::*;

    fn tool_present(prog: &str) -> bool {
        std::env::var_os("PATH")
            .map(|p| std::env::split_paths(&p).any(|d| d.join(prog).is_file()))
            .unwrap_or(false)
    }

    /// Two payload files; returns (tempdir, file names).
    fn payload() -> (tempfile::TempDir, Vec<String>) {
        let t = tempfile::tempdir().unwrap();
        std::fs::write(t.path().join("a.bin"), b"alpha payload ".repeat(500)).unwrap();
        std::fs::write(t.path().join("b.json"), b"{\"k\":\"v\"}").unwrap();
        (t, vec!["a.bin".to_string(), "b.json".to_string()])
    }

    fn roundtrip(c: Compression, magic: &[u8]) -> Option<super::super::dedup::DedupStats> {
        let (src, names) = payload();
        let store = tempfile::tempdir().unwrap();
        let out = store.path().join(format!("x.{}", file_extension(&c)));
        let stats = write_archive(src.path(), &names, &out, &c).unwrap();
        assert!(out.is_file(), "archive was not written");
        assert!(
            !PathBuf::from(format!("{}.partial", out.display())).exists(),
            "partial file left behind"
        );
        let head = std::fs::read(&out).unwrap();
        assert!(
            head.starts_with(magic),
            "unexpected archive header for {c:?}"
        );
        if c == Compression::None {
            // plain tar: "ustar" magic at offset 257
            assert_eq!(&head[257..262], b"ustar");
        }
        let dst = tempfile::tempdir().unwrap();
        extract_archive(&out, dst.path(), &c).unwrap();
        for n in &names {
            assert_eq!(
                std::fs::read(dst.path().join(n)).unwrap(),
                std::fs::read(src.path().join(n)).unwrap(),
                "{n} differs after extract ({c:?})"
            );
        }
        stats
    }

    #[test]
    fn compressor_programs_and_arguments_are_exact() {
        assert!(compressor(&Compression::None).is_none());
        assert!(compressor(&Compression::Dedup).is_none());
        assert_eq!(
            compressor(&Compression::Gzip),
            Some(("gzip", &["-c"][..], &["-d", "-c"][..]))
        );
        assert_eq!(
            compressor(&Compression::Lzo),
            Some(("lzop", &["-c"][..], &["-d", "-c"][..]))
        );
        assert_eq!(
            compressor(&Compression::Zstd),
            Some(("zstd", &["-q", "-T2", "-c"][..], &["-q", "-d", "-c"][..]))
        );
    }

    #[test]
    fn plain_tar_roundtrip_returns_no_dedup_stats() {
        assert!(roundtrip(Compression::None, b"").is_none());
    }

    #[test]
    fn gzip_roundtrip_returns_no_dedup_stats() {
        assert!(roundtrip(Compression::Gzip, &[0x1f, 0x8b]).is_none());
    }

    #[test]
    fn zstd_roundtrip_returns_no_dedup_stats() {
        if !tool_present("zstd") {
            eprintln!("zstd not installed: skipping");
            return;
        }
        assert!(roundtrip(Compression::Zstd, &[0x28, 0xb5, 0x2f, 0xfd]).is_none());
    }

    #[test]
    fn dedup_roundtrip_returns_real_stats() {
        let s = roundtrip(Compression::Dedup, b"").expect("dedup reports stats");
        assert!(s.chunks > 0, "{s:?}");
        assert_eq!(s.new_chunks, s.chunks, "{s:?}");
        assert!(s.new_bytes > 0, "{s:?}");
    }

    #[test]
    fn extract_failure_is_reported_not_swallowed() {
        let dst = tempfile::tempdir().unwrap();
        let missing = dst.path().join("nope.tar");
        assert!(extract_archive(&missing, dst.path(), &Compression::None).is_err());
        assert!(extract_archive(&missing, dst.path(), &Compression::Gzip).is_err());
    }

    #[cfg(target_os = "linux")]
    /// The weekly guest dump (a background job) holds job.lock while tar | zstd run for hours.
    /// A host backup that starts to wait must get the lock while the pair is still running, not when the dump
    /// ends: the pair is stopped, the lock handed over, and the pair continues afterwards.
    /// Event driven: nothing here asserts how long anything took; every wait ends on an event, with a deadline only a
    /// deadlock reaches.
    #[test]
    fn weekly_dump_pipeline_yields_job_lock_to_a_waiting_backup() {
        use horcrux_common::job_lock::{self, YieldGate};
        use std::fs::OpenOptions;
        use std::sync::mpsc;
        use std::sync::Arc;
        use std::time::{Duration, Instant};
        const DEADLINE: Duration = Duration::from_secs(120);
        let wait_until = |what: &str, mut cond: Box<dyn FnMut() -> bool>| {
            let end = Instant::now() + DEADLINE;
            while !cond() {
                assert!(Instant::now() < end, "never happened: {what}");
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("job.lock");
        let open = move || {
            OpenOptions::new()
                .create(true)
                .append(true)
                .open(&path)
                .unwrap()
        };
        let dump_lock = Arc::new(open());
        assert!(job_lock::try_take_idle(&dump_lock).unwrap());
        let gate = YieldGate::with_timing(dump_lock, Duration::ZERO, Duration::from_millis(50));
        let spawn = || {
            Command::new("sh")
                .args(["-c", "exec sleep 600"]) // killed below: the test never waits for it
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap()
        };
        let (tar, comp) = (spawn(), spawn());
        let pids = [tar.id(), comp.id()];
        let state = |pid: u32| {
            let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap_or_default();
            stat.rsplit(')')
                .next()
                .unwrap_or("")
                .trim()
                .chars()
                .next()
                .unwrap_or('?')
        };
        let g2 = gate.clone();
        let dump = std::thread::spawn(move || wait_pair_yielding(tar, comp, &g2));
        // the host backup: blocks on the lock like `ctg-restic backup`
        let (got, got_rx) = mpsc::channel();
        let (release, release_rx) = mpsc::channel::<()>();
        let open_b = open.clone();
        let backup = std::thread::spawn(move || {
            let backup = open_b();
            backup.lock().unwrap();
            got.send(()).unwrap();
            release_rx.recv().unwrap();
            drop(backup);
        });
        got_rx
            .recv_timeout(DEADLINE)
            .expect("the backup never got job.lock while the dump pipeline ran");
        // SIGSTOP was sent before the unlock; the helpers take it up asynchronously, and stay stopped
        // for as long as the backup holds the lock
        wait_until(
            "both helpers are stopped while the backup holds the lock",
            Box::new(move || state(pids[0]) == 'T' && state(pids[1]) == 'T'),
        );
        assert!(!dump.is_finished());
        release.send(()).unwrap();
        backup.join().unwrap();
        // idle again: the dump takes the lock back and continues the pair
        let (g3, open2) = (gate.clone(), open.clone());
        wait_until(
            "the dump holds job.lock again",
            Box::new(move || {
                let probe = open2();
                let held = probe.try_lock().is_err();
                if !held {
                    probe.unlock().unwrap();
                }
                let _ = &g3;
                held
            }),
        );
        wait_until(
            "the pair continues",
            Box::new(move || state(pids[0]) != 'T' && state(pids[1]) != 'T'),
        );
        for pid in pids {
            let _ = nix::sys::signal::kill(
                nix::unistd::Pid::from_raw(pid as i32),
                nix::sys::signal::Signal::SIGKILL,
            );
        }
        dump.join()
            .unwrap()
            .expect("pipeline ends once the helpers are gone");
    }

    #[test]
    fn helpers_die_with_the_thread_that_spawned_them() {
        let pid = std::thread::spawn(|| command("sleep").arg("30").spawn().unwrap().id())
            .join()
            .unwrap();
        let mut dead = false;
        for _ in 0..100 {
            match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
                Err(_) => dead = true,
                Ok(s) => dead = s.rsplit_once(')').unwrap().1.trim_start().starts_with('Z'),
            }
            if dead {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert!(dead, "helper {pid} outlived its parent thread");
        let _ = nix::sys::wait::waitpid(nix::unistd::Pid::from_raw(pid as i32), None);
    }
}
