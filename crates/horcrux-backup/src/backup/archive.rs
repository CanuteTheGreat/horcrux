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
const MIN_FREE: u64 = 64 * 1024 * 1024;

/// Bytes a non-root writer can still use on the filesystem of `dir` (None when it cannot be asked).
fn free_bytes(dir: &Path) -> Option<u64> {
    let st = nix::sys::statvfs::statvfs(dir).ok()?;
    Some(st.blocks_available().saturating_mul(st.fragment_size()))
}

fn is_short_of_space(free: u64) -> bool {
    free < MIN_FREE
}

pub fn ensure_free_space(dir: &Path, label: &str) -> Result<()> {
    match free_bytes(dir) {
        Some(free) => check_free(free, label),
        None => Ok(()),
    }
}

fn check_free(free: u64, label: &str) -> Result<()> {
    if is_short_of_space(free) {
        return Err(Error::Conflict(format!(
            "backup storage '{label}' is full ({} MiB free); free up space or choose \
             another storage",
            free / (1024 * 1024)
        )));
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

/// Only `tar`, and only on a host with the guest zvol tree, is paced (the decision apart from the filesystem, so it is testable).
fn paces_tar(prog: &str, zvol_tree_present: bool) -> bool {
    prog == "tar" && zvol_tree_present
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
    if paces_tar(prog, Path::new("/dev/zvol/rpool/horcrux/guests").is_dir()) {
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
    use super::helper;
    use horcrux_helper::proto::{ArcName, JobToken, Op};
    use std::sync::atomic::{AtomicBool, Ordering};
    if *c == Compression::Dedup {
        return super::dedup::write_dedup(dir, files, out).map(Some);
    }
    let names = files
        .iter()
        .map(|f| ArcName::new(f).map_err(helper::bad))
        .collect::<Result<Vec<_>>>()?;
    // a job the helper can stop and continue, so that job.lock can be handed over while the archive is written
    let token = gate
        .map(|_| JobToken::new(&uuid::Uuid::new_v4().to_string()).expect("a uuid is a job token"));
    let op = Op::BackupPack {
        staging: helper::abs(dir)?,
        names,
        out: helper::abs(out)?,
        compression: helper::compression(c),
        token: token.clone(),
    };
    match (gate, token) {
        (Some(g), Some(t)) => {
            let done = AtomicBool::new(false);
            std::thread::scope(|scope| {
                let h = scope.spawn(|| {
                    let r = helper::call(op);
                    done.store(true, Ordering::Relaxed);
                    r
                });
                let signal = |stop: bool| {
                    let _ = helper::call(Op::BackupSignal {
                        token: t.clone(),
                        stop,
                    });
                };
                yield_while(g, &done, &signal);
                h.join()
                    .map_err(|_| Error::System("archive task panicked".into()))?
            })?;
        }
        _ => {
            helper::call(op)?;
        }
    }
    Ok(None)
}

/// While the archive job runs (`done` unset): whenever somebody waits for `job.lock`, stop the job, hand the lock over, and
/// continue the job when the lock is idle again (ctg-job-queue rules).
fn yield_while(gate: &YieldGate, done: &std::sync::atomic::AtomicBool, signal: &dyn Fn(bool)) {
    use std::sync::atomic::Ordering;
    while !done.load(Ordering::Relaxed) {
        if gate.someone_waits() {
            signal(true);
            let r = gate.give_way(done);
            signal(false);
            match r {
                Ok(_) => tracing::info!("backup archive resumed after giving job.lock way"),
                Err(e) => tracing::warn!("job.lock yield failed: {e}"),
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(500));
    }
}

/// Wait for the `tar | compressor` pair; whenever somebody waits for `job.lock` meanwhile, both
/// are stopped and the lock is handed over until it is idle again.  Their stderr is drained by
/// the waiting threads, so a stopped pair never fills a pipe.
#[cfg(test)]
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
    use super::helper;
    helper::call(horcrux_helper::proto::Op::BackupUnpack {
        archive: helper::abs(archive)?,
        target: helper::abs(dir)?,
        compression: helper::compression(c),
        token: None,
    })?;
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
    // `qemu-img info` through the helper (the same answer `export_disk` takes its format from)
    let _ = force_share;
    let v = super::helper::call(horcrux_helper::proto::Op::ImageInfo {
        path: super::helper::abs(path)?,
    })?;
    let info: serde_json::Value = v["text"]
        .as_str()
        .and_then(|t| serde_json::from_str(t).ok())
        .ok_or_else(|| Error::System("qemu-img info gave no JSON".into()))?;
    Ok(info["format"].as_str().unwrap_or("raw").to_string())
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
    super::helper::call(horcrux_helper::proto::Op::DiskExport {
        src: super::helper::abs(src)?,
        dst: super::helper::abs(dst)?,
        force_share,
    })?;
    Ok(())
}

/// `qemu-img check` a qcow2 image. Leaked clusters (exit 3) are harmless
/// and accepted; corruption (exit 2) or an unreadable image is an error.
pub fn check_disk(path: &Path) -> Result<()> {
    super::helper::call(horcrux_helper::proto::Op::DiskCheck {
        path: super::helper::abs(path)?,
    })?;
    Ok(())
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
    use super::*;

    #[test]
    fn file_extension_names_every_compression() {
        assert_eq!(file_extension(&Compression::None), "tar");
        assert_eq!(file_extension(&Compression::Gzip), "tar.gz");
        assert_eq!(file_extension(&Compression::Lzo), "tar.lzo");
        assert_eq!(file_extension(&Compression::Zstd), "tar.zst");
        assert_eq!(
            file_extension(&Compression::Dedup),
            super::super::dedup::INDEX_EXT
        );
    }

    #[test]
    fn a_missing_program_is_named_as_not_installed_and_other_errors_as_failed_to_run() {
        let nf = spawn_err("tar", std::io::Error::from(std::io::ErrorKind::NotFound));
        assert!(nf.to_string().contains("'tar' is not installed"), "{nf}");
        let other = spawn_err(
            "tar",
            std::io::Error::from(std::io::ErrorKind::PermissionDenied),
        );
        assert!(other.to_string().contains("failed to run tar"), "{other}");
        assert!(!other.to_string().contains("not installed"), "{other}");
    }

    #[test]
    fn the_space_check_refuses_below_64_mib_and_accepts_exactly_64_mib() {
        assert!(is_short_of_space(0));
        assert!(is_short_of_space(MIN_FREE - 1));
        assert!(!is_short_of_space(MIN_FREE));
        assert!(!is_short_of_space(MIN_FREE + 1));
        assert_eq!(MIN_FREE, 64 * 1024 * 1024);
    }

    #[test]
    fn free_bytes_is_available_blocks_times_fragment_size() {
        let d = tempfile::tempdir().unwrap();
        let st = nix::sys::statvfs::statvfs(d.path()).unwrap();
        let fr = st.fragment_size() as u64;
        let got = free_bytes(d.path()).unwrap();
        assert_eq!(got % fr, 0, "a whole number of fragments");
        // the free space moves a little while this runs: within 1 GiB of a fresh reading and never a sum or a quotient of the two numbers
        let again = st.blocks_available() as u64 * fr;
        assert!(got.abs_diff(again) < (1 << 30), "{got} vs {again}");
        assert_eq!(free_bytes(Path::new("/nonexistent-hx-dir")), None);
    }

    #[test]
    fn a_full_storage_is_refused_in_plain_words_naming_it_and_the_free_mib() {
        let e = check_free(10 * 1024 * 1024 + 5, "nas1").unwrap_err();
        let m = e.to_string();
        assert!(
            m.contains("backup storage 'nas1' is full (10 MiB free)"),
            "{m}"
        );
        assert!(matches!(e, Error::Conflict(_)));
        check_free(MIN_FREE, "nas1").unwrap();
    }

    #[test]
    fn ensure_free_space_passes_on_a_dir_with_room_and_its_message_names_the_storage() {
        let d = tempfile::tempdir().unwrap();
        if free_bytes(d.path()).unwrap() >= MIN_FREE {
            ensure_free_space(d.path(), "nas1").unwrap();
        }
        // an unreadable dir is not "full": the write itself reports what is wrong
        ensure_free_space(Path::new("/nonexistent-hx-dir"), "nas1").unwrap();
    }

    #[test]
    fn only_tar_on_a_zvol_host_is_paced() {
        assert!(paces_tar("tar", true));
        assert!(!paces_tar("tar", false));
        assert!(!paces_tar("gzip", true));
        assert!(!paces_tar("gzip", false));
    }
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

    // ---- the gated archive write: the dump gives job.lock way while the archive is being written ------------------------

    fn gate_on(dir: &Path) -> (YieldGate, impl Fn() -> std::fs::File + Clone) {
        use horcrux_common::job_lock;
        let path = dir.join("job.lock");
        let open = move || {
            std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&path)
                .unwrap()
        };
        let held = std::sync::Arc::new(open());
        assert!(job_lock::try_take_idle(&held).unwrap());
        let gate = YieldGate::with_timing(
            held,
            std::time::Duration::ZERO,
            std::time::Duration::from_millis(50),
        );
        (gate, open)
    }

    /// Kill the tar / compressor processes that pack `staging` (found by their command line, so no other test's helpers).
    fn kill_pack_helpers(staging: &Path) -> usize {
        let needle = staging.to_string_lossy().to_string();
        let mut n = 0;
        for e in std::fs::read_dir("/proc").unwrap().flatten() {
            let Some(pid) = e.file_name().to_str().and_then(|s| s.parse::<i32>().ok()) else {
                continue;
            };
            let cmd = std::fs::read(format!("/proc/{pid}/cmdline")).unwrap_or_default();
            let cmd = String::from_utf8_lossy(&cmd).replace('\0', " ");
            let comm = std::fs::read_to_string(format!("/proc/{pid}/comm")).unwrap_or_default();
            if cmd.contains(&needle) && matches!(comm.trim(), "tar" | "gzip") {
                let _ = nix::sys::signal::kill(
                    nix::unistd::Pid::from_raw(pid),
                    nix::sys::signal::Signal::SIGKILL,
                );
                n += 1;
            }
        }
        n
    }

    /// A host backup (or any job) that waits for job.lock while an archive is written gets the lock while the archive is still being
    /// written, not when it is done; a pack that dies half way leaves neither the archive nor its `.partial`.
    /// Event driven: the archive is a 4 GiB sparse file through gzip, which cannot end within the second the hand-over takes.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_waiting_job_gets_job_lock_while_the_archive_is_written_and_a_killed_pack_leaves_nothing() {
        use std::sync::mpsc;
        use std::time::{Duration, Instant};
        const DEADLINE: Duration = Duration::from_secs(60);
        let src = tempfile::tempdir().unwrap();
        let f = std::fs::File::create(src.path().join("big.img")).unwrap();
        f.set_len(4 << 30).unwrap();
        std::fs::write(src.path().join("b.json"), b"{}").unwrap();
        let names = vec!["big.img".to_string(), "b.json".to_string()];
        let store = tempfile::tempdir().unwrap();
        let out = store.path().join("x.tar.gz");
        let locks = tempfile::tempdir().unwrap();
        let (gate, open) = gate_on(locks.path());

        let (dir, o, n) = (src.path().to_path_buf(), out.clone(), names.clone());
        let pack = std::thread::spawn(move || {
            write_archive_gated(&dir, &n, &o, &Compression::Gzip, Some(&gate))
        });
        let (got, got_rx) = mpsc::channel();
        let (release, release_rx) = mpsc::channel::<()>();
        let waiter = std::thread::spawn(move || {
            let l = open();
            l.lock().unwrap();
            got.send(()).unwrap();
            release_rx.recv().unwrap();
            drop(l);
        });
        let end = Instant::now() + DEADLINE;
        loop {
            match got_rx.recv_timeout(Duration::from_millis(20)) {
                Ok(()) => break,
                Err(_) => {
                    assert!(
                        !pack.is_finished(),
                        "the archive was finished before the waiting job got job.lock: no hand-over"
                    );
                    assert!(Instant::now() < end, "the waiting job never got job.lock");
                }
            }
        }
        assert!(
            !pack.is_finished(),
            "the waiting job got the lock only when the archive was done"
        );
        // half way: the pack dies (tar and gzip killed). The state is waited for, not the clock: while the waiting job holds job.lock
        // the gate keeps tar and gzip stopped, so they are there to be killed whatever the load of the host. (Killing after the release
        // raced the resume: on a slow host the pack could be stopped late, continue and finish before the first look, "found no tar".)
        let end = Instant::now() + DEADLINE;
        while kill_pack_helpers(src.path()) == 0 {
            assert!(Instant::now() < end, "found no tar to kill");
            std::thread::sleep(Duration::from_millis(10));
        }
        release.send(()).unwrap();
        waiter.join().unwrap();
        let r = pack.join().unwrap();
        assert!(r.is_err(), "a pack that was killed must not report success");
        assert!(!out.exists(), "a half written archive under the final name");
        assert!(
            !PathBuf::from(format!("{}.partial", out.display())).exists(),
            "a .partial file left behind"
        );
    }

    #[test]
    fn a_gated_write_with_an_idle_gate_writes_a_complete_archive() {
        let (src, names) = payload();
        let store = tempfile::tempdir().unwrap();
        let locks = tempfile::tempdir().unwrap();
        let (gate, _open) = gate_on(locks.path());
        let out = store.path().join("g.tar.gz");
        let stats =
            write_archive_gated(src.path(), &names, &out, &Compression::Gzip, Some(&gate)).unwrap();
        assert!(stats.is_none());
        let dst = tempfile::tempdir().unwrap();
        extract_archive(&out, dst.path(), &Compression::Gzip).unwrap();
        for n in &names {
            assert_eq!(
                std::fs::read(dst.path().join(n)).unwrap(),
                std::fs::read(src.path().join(n)).unwrap()
            );
        }
        assert!(!PathBuf::from(format!("{}.partial", out.display())).exists());
    }

    #[test]
    fn a_pack_that_cannot_finish_keeps_what_was_there_and_leaves_no_partial() {
        let (src, names) = payload();
        let store = tempfile::tempdir().unwrap();
        // restore over existing data: an archive of that name exists: refused, and its bytes are untouched
        let out = store.path().join("keep.tar");
        std::fs::write(&out, b"the older backup").unwrap();
        assert!(write_archive(src.path(), &names, &out, &Compression::None).is_err());
        assert_eq!(std::fs::read(&out).unwrap(), b"the older backup");
        assert!(!PathBuf::from(format!("{}.partial", out.display())).exists());
        // a member that is not there: nothing is left under either name
        let out2 = store.path().join("new.tar.gz");
        let mut gone = names.clone();
        gone.push("missing.bin".into());
        assert!(write_archive(src.path(), &gone, &out2, &Compression::Gzip).is_err());
        assert!(!out2.exists());
        assert!(!PathBuf::from(format!("{}.partial", out2.display())).exists());
    }

    // ---- disks: real qemu-img, a healthy image, a damaged one, one that is already there -----------------------------------

    fn qemu_img(args: &[&str]) {
        assert!(
            tool_present("qemu-img"),
            "qemu-img (qemu-utils) is needed by these tests"
        );
        let o = Command::new("qemu-img").args(args).output().unwrap();
        assert!(o.status.success(), "qemu-img {args:?}: {o:?}");
    }

    /// A raw file with a recognisable pattern and a qcow2 image of it.
    fn disks() -> (tempfile::TempDir, PathBuf, PathBuf, Vec<u8>) {
        let t = tempfile::tempdir().unwrap();
        let data: Vec<u8> = (0..(2u32 << 20)).map(|i| (i % 253) as u8 + 1).collect();
        let raw = t.path().join("d.raw");
        std::fs::write(&raw, &data).unwrap();
        let q = t.path().join("d.qcow2");
        qemu_img(&[
            "convert",
            "-f",
            "raw",
            "-O",
            "qcow2",
            raw.to_str().unwrap(),
            q.to_str().unwrap(),
        ]);
        (t, raw, q, data)
    }

    #[test]
    fn disk_format_names_the_real_format_of_the_file() {
        let (_t, raw, q, _) = disks();
        assert_eq!(disk_format(&q, false).unwrap(), "qcow2");
        assert_eq!(disk_format(&q, true).unwrap(), "qcow2");
        assert_eq!(disk_format(&raw, false).unwrap(), "raw");
        assert!(disk_format(&raw.with_extension("nope"), false).is_err());
    }

    #[test]
    fn export_disk_writes_a_standalone_qcow2_with_the_same_content() {
        let (t, raw, q, data) = disks();
        for src in [&raw, &q] {
            let dst = t.path().join(format!(
                "out-{}.qcow2",
                src.extension().unwrap().to_str().unwrap()
            ));
            export_disk(src, &dst, false).unwrap();
            assert!(dst.is_file(), "export_disk reported success, wrote nothing");
            assert_eq!(disk_format(&dst, false).unwrap(), "qcow2");
            check_disk(&dst).unwrap();
            let back = t.path().join("back.raw");
            qemu_img(&[
                "convert",
                "-f",
                "qcow2",
                "-O",
                "raw",
                dst.to_str().unwrap(),
                back.to_str().unwrap(),
            ]);
            assert_eq!(std::fs::read(&back).unwrap(), data);
            std::fs::remove_file(&back).unwrap();
        }
    }

    #[test]
    fn export_disk_refuses_to_overwrite_and_reports_a_missing_source() {
        let (t, _raw, q, _) = disks();
        // restore over existing data: the target is there already, and stays what it was
        let dst = t.path().join("exists.qcow2");
        std::fs::write(&dst, b"existing data").unwrap();
        assert!(export_disk(&q, &dst, false).is_err());
        assert_eq!(std::fs::read(&dst).unwrap(), b"existing data");
        // no such source: an error that names it, and nothing is created
        let gone = t.path().join("gone.qcow2");
        let new = t.path().join("new.qcow2");
        let e = export_disk(&gone, &new, false).unwrap_err().to_string();
        assert!(e.contains("does not exist"), "{e}");
        assert!(!new.exists());
    }

    #[test]
    fn check_disk_passes_a_healthy_image_and_fails_a_damaged_one() {
        let (t, _raw, q, _) = disks();
        check_disk(&q).unwrap();

        // cut short: the end of the data is gone
        let cut = t.path().join("cut.qcow2");
        let whole = std::fs::read(&q).unwrap();
        std::fs::write(&cut, &whole[..whole.len() / 2]).unwrap();
        assert!(check_disk(&cut).is_err(), "a truncated image passed");

        // the refcount table overwritten
        let bad = t.path().join("bad.qcow2");
        let mut b = whole.clone();
        let rt = u64::from_be_bytes(b[48..56].try_into().unwrap()) as usize;
        for x in &mut b[rt..rt + 64] {
            *x = 0xff;
        }
        std::fs::write(&bad, &b).unwrap();
        assert!(check_disk(&bad).is_err(), "a damaged refcount table passed");

        // not an image
        let junk = t.path().join("junk.qcow2");
        std::fs::write(&junk, vec![0x5au8; 65536]).unwrap();
        assert!(check_disk(&junk).is_err());
        assert!(check_disk(&t.path().join("none.qcow2")).is_err());
    }

    fn manifest_of(version: u32, files: Vec<ArchiveFile>) -> Manifest {
        Manifest {
            format_version: version,
            backup_id: "b".into(),
            target_type: TargetType::Vm,
            target_id: "100".into(),
            target_name: "vm".into(),
            created_at: 0,
            config: serde_json::json!({}),
            runtime: None,
            files,
        }
    }

    fn file_named(name: &str, size: u64, sha256: &str) -> ArchiveFile {
        ArchiveFile {
            name: name.into(),
            kind: "rootfs".into(),
            size,
            sha256: sha256.into(),
            format: None,
            source: None,
        }
    }

    fn manifest_dir(m: &Manifest) -> tempfile::TempDir {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join(MANIFEST_NAME), serde_json::to_vec(m).unwrap()).unwrap();
        d
    }

    #[test]
    fn a_manifest_of_this_or_an_older_format_reads_and_a_newer_one_is_refused() {
        let d = manifest_dir(&manifest_of(FORMAT_VERSION, vec![]));
        assert_eq!(
            read_manifest(d.path()).unwrap().format_version,
            FORMAT_VERSION
        );
        let d = manifest_dir(&manifest_of(FORMAT_VERSION + 1, vec![]));
        let e = read_manifest(d.path()).unwrap_err().to_string();
        assert!(e.contains("is newer than this Horcrux supports"), "{e}");
        let d = manifest_dir(&manifest_of(0, vec![]));
        read_manifest(d.path()).unwrap();
    }

    #[test]
    fn a_manifest_file_name_with_a_slash_or_a_leading_dot_is_refused_each_on_its_own() {
        let ok = manifest_dir(&manifest_of(
            FORMAT_VERSION,
            vec![file_named("disk.qcow2", 1, "x")],
        ));
        read_manifest(ok.path()).unwrap();
        for bad in ["a/b", "../x", ".hidden", "sub/.x"] {
            let d = manifest_dir(&manifest_of(FORMAT_VERSION, vec![file_named(bad, 1, "x")]));
            let e = read_manifest(d.path()).unwrap_err().to_string();
            assert!(e.contains("invalid file name"), "{bad}: {e}");
        }
    }

    #[test]
    fn verify_extracted_fails_on_a_wrong_checksum_alone_and_on_a_wrong_size_alone() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("r.tar"), b"abc").unwrap();
        const ABC: &str = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        verify_extracted(
            d.path(),
            &manifest_of(FORMAT_VERSION, vec![file_named("r.tar", 3, ABC)]),
        )
        .unwrap();
        // right size, wrong checksum
        let e = verify_extracted(
            d.path(),
            &manifest_of(FORMAT_VERSION, vec![file_named("r.tar", 3, "00")]),
        )
        .unwrap_err();
        assert!(e.to_string().contains("checksum mismatch"), "{e}");
        // right checksum, wrong size
        let e = verify_extracted(
            d.path(),
            &manifest_of(FORMAT_VERSION, vec![file_named("r.tar", 4, ABC)]),
        )
        .unwrap_err();
        assert!(e.to_string().contains("checksum mismatch"), "{e}");
    }

    #[test]
    fn the_async_gated_hash_returns_the_real_checksum_and_size() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("f");
        std::fs::write(&p, b"abc").unwrap();
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let (sum, size) = rt.block_on(sha256_file_gated_async(p, None)).unwrap();
        assert_eq!(
            sum,
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(size, 3);
    }

    #[test]
    fn an_extracted_archive_with_a_damaged_disk_does_not_verify() {
        let (t, _raw, q, _) = disks();
        let (sum, size) = sha256_file(&q).unwrap();
        let m = Manifest {
            format_version: FORMAT_VERSION,
            backup_id: "b".into(),
            target_type: TargetType::Vm,
            target_id: "100".into(),
            target_name: "vm".into(),
            created_at: 0,
            config: serde_json::json!({}),
            runtime: None,
            files: vec![ArchiveFile {
                name: "d.qcow2".into(),
                kind: "disk".into(),
                size,
                sha256: sum,
                format: Some("qcow2".into()),
                source: None,
            }],
        };
        verify_extracted(t.path(), &m).unwrap();
        // the same size and checksum recorded, but the disk is damaged (checksum caught first)
        let mut b = std::fs::read(&q).unwrap();
        let rt = u64::from_be_bytes(b[48..56].try_into().unwrap()) as usize;
        for x in &mut b[rt..rt + 64] {
            *x = 0xff;
        }
        std::fs::write(&q, &b).unwrap();
        assert!(verify_extracted(t.path(), &m).is_err());
        // a manifest made from the damaged file still fails on the disk check
        let (sum2, size2) = sha256_file(&q).unwrap();
        let mut m2 = m.clone();
        m2.files[0].sha256 = sum2;
        m2.files[0].size = size2;
        assert!(verify_extracted(t.path(), &m2).is_err());
    }
}
