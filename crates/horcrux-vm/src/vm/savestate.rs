//! Save a running QEMU VM's RAM and device state to a file ("suspend to
//! disk", Hyper-V's "Save state") and bring it back later with exactly the
//! same CPU, RAM and devices.
//!
//! Saving: the vCPUs are frozen (QMP `stop`), the whole machine state is
//! streamed to a file with `migrate` (`exec:cat > file`, works with KVM and
//! TCG and on every QEMU release), then QEMU exits. The file is written under
//! a temporary name and renamed once complete, so a half-written state is
//! never mistaken for a good one; if anything fails the guest is resumed
//! where it was and keeps running.
//!
//! Restoring: a fresh QEMU is started exactly like a normal start but with
//! `-S -incoming defer` (see `qemu::with_incoming`), the file is loaded with
//! `migrate-incoming` and the guest is continued. Whether the saved state
//! still matches the VM (same hardware, disks untouched since) is checked
//! first: loading RAM that no longer matches the disks would corrupt them.
//!
//! This module only does the QEMU part. Where the file lives, when to
//! delete it and the host-shutdown/boot orchestration are in horcrux-api's
//! `api/guest_state`.
use super::display::{qmp_command, DisplayRuntime};
use super::qemu::{self, QemuManager, QemuVm};
use super::{migrate, VmManager};
use horcrux_common::{Error, Result, VmConfig, VmHypervisor, VmStatus};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Name of the ZFS snapshot taken of a zvol disk when its VM's state is
/// saved. `written@<snapshot>` is exactly "bytes written since the save", so
/// it tells a clean reboot (nothing written) from a modified disk without
/// looking at the `/dev` node, which is recreated at every boot.
pub const ZFS_STATE_SNAPSHOT: &str = "hx-saved-state";

/// The ZFS side of a disk stamp: the snapshot taken right after QEMU exited.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ZfsStamp {
    pub dataset: String,
    /// The snapshot's guid: a snapshot destroyed and recreated is not ours.
    pub guid: String,
}

/// Identity of one file a saved state depends on: if it changed since the
/// state was saved, the state no longer matches the disks.
///
/// A regular file is identified by size and mtime. A block device (zvol, LVM
/// volume) is not: its `/dev` node reports size 0 and an mtime that is the
/// time devtmpfs/udev created it, i.e. every boot, so those fields say
/// nothing about the data. A block device is identified by its path and
/// capacity, and a zvol's content by a ZFS snapshot (see [`ZfsStamp`]).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FileStamp {
    pub path: String,
    pub size: u64,
    /// Modification time, nanoseconds since the epoch (0 for a block device).
    pub mtime_ns: u64,
    /// The path is a block device (stamps from before this field existed
    /// are `false` and cannot be verified for a device).
    #[serde(default)]
    pub block: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub zfs: Option<ZfsStamp>,
}

impl FileStamp {
    pub fn of(path: &Path) -> Option<FileStamp> {
        use std::os::unix::fs::FileTypeExt;
        let md = std::fs::metadata(path).ok()?;
        if md.file_type().is_block_device() {
            return Some(FileStamp {
                path: path.to_string_lossy().into_owned(),
                size: block_device_size(path)?,
                mtime_ns: 0,
                block: true,
                zfs: None,
            });
        }
        let mtime_ns = md
            .modified()
            .ok()?
            .duration_since(std::time::UNIX_EPOCH)
            .ok()?
            // temp-name-ok: a file modification time recorded to notice a changed disk, not a name
            .as_nanos() as u64;
        Some(FileStamp {
            path: path.to_string_lossy().into_owned(),
            size: md.len(),
            mtime_ns,
            block: false,
            zfs: None,
        })
    }

    /// Does the current stamp `now` of the same path still match what was
    /// saved? (The ZFS identity is checked separately, see
    /// [`zfs_unchanged`].) `Err` carries the reason.
    pub fn still_matches(&self, now: &FileStamp) -> std::result::Result<(), String> {
        if self.path != now.path {
            return Err("it is a different file".into());
        }
        if now.block || self.block {
            if !(now.block && self.block) {
                return Err(
                    "this state was saved by an older version that could not tell whether the \
                     disk changed"
                        .into(),
                );
            }
            if self.size != now.size {
                return Err("the disk was resized".into());
            }
            if self.zfs.is_none() {
                return Err(
                    "the state carries no proof that the disk is unchanged (no ZFS snapshot \
                     of it was taken at save time)"
                        .into(),
                );
            }
            return Ok(());
        }
        if self.size != now.size || self.mtime_ns != now.mtime_ns {
            return Err("its size or modification time changed".into());
        }
        Ok(())
    }
}

/// Capacity of a block device in bytes.
fn block_device_size(path: &Path) -> Option<u64> {
    use std::io::{Seek, SeekFrom};
    std::fs::File::open(path).ok()?.seek(SeekFrom::End(0)).ok()
}

/// A ZFS question or change through the helper; the error is the helper's text.
async fn zfs_q(q: horcrux_helper::proto::ZfsQuery) -> std::result::Result<String, String> {
    let v = super::hx::call(horcrux_helper::proto::Op::ZfsQuery { query: q })
        .await
        .map_err(|e| e.to_string())?;
    Ok(v["text"].as_str().unwrap_or_default().trim().to_string())
}

async fn zfs_snapshot(dataset: &str, snap: &str) -> std::result::Result<(), String> {
    let op = horcrux_helper::proto::Op::ZfsSnapshot {
        dataset: super::hx::zfs(dataset).map_err(|e| e.to_string())?,
        snap: super::hx::snap(snap).map_err(|e| e.to_string())?,
    };
    super::hx::call(op)
        .await
        .map(|_| ())
        .map_err(|e| e.to_string())
}

async fn zfs_snapshot_destroy(dataset: &str, snap: &str) -> std::result::Result<(), String> {
    let op = horcrux_helper::proto::Op::ZfsSnapshotDestroy {
        dataset: super::hx::zfs(dataset).map_err(|e| e.to_string())?,
        snap: super::hx::snap(snap).map_err(|e| e.to_string())?,
    };
    super::hx::call(op)
        .await
        .map(|_| ())
        .map_err(|e| e.to_string())
}

/// Snapshot the zvol behind `disk` for a saved state (QEMU has exited, so
/// the content is final). `None` when the disk is not a zvol or ZFS cannot
/// do it: the state is then not provable and will not be resumed.
async fn snapshot_zvol(disk: &Path) -> Option<ZfsStamp> {
    let dataset = super::sidecar::zvol_dataset(disk)?;
    let _ = zfs_snapshot_destroy(&dataset, ZFS_STATE_SNAPSHOT).await; // a leftover of an older save
    if let Err(e) = zfs_snapshot(&dataset, ZFS_STATE_SNAPSHOT).await {
        tracing::warn!("saved state: cannot snapshot {dataset}: {e}");
        return None;
    }
    let guid = zfs_q(horcrux_helper::proto::ZfsQuery::SnapGuid {
        dataset: super::hx::zfs(&dataset).ok()?,
        snap: super::hx::snap(ZFS_STATE_SNAPSHOT).ok()?,
    })
    .await
    .ok()?;
    Some(ZfsStamp { dataset, guid })
}

/// Has the zvol been written since its state snapshot was taken?
pub async fn zfs_unchanged(z: &ZfsStamp) -> std::result::Result<(), String> {
    let ds = super::hx::zfs(&z.dataset).map_err(|e| e.to_string())?;
    let sn = super::hx::snap(ZFS_STATE_SNAPSHOT).map_err(|e| e.to_string())?;
    let guid = zfs_q(horcrux_helper::proto::ZfsQuery::SnapGuid {
        dataset: ds.clone(),
        snap: sn.clone(),
    })
    .await
    .map_err(|_| "the ZFS snapshot taken when the state was saved is gone".to_string())?;
    if guid != z.guid {
        return Err("the ZFS snapshot taken when the state was saved was replaced".into());
    }
    let written = zfs_q(horcrux_helper::proto::ZfsQuery::SnapWritten {
        dataset: ds,
        snap: sn,
    })
    .await
    .map_err(|e| format!("cannot read the zvol's change counter: {e}"))?;
    if written != "0" {
        return Err(format!("{written} bytes were written to it since the save"));
    }
    Ok(())
}

/// Remove the ZFS snapshots a saved state holds (when it is resumed,
/// discarded or set aside). Never fails.
pub async fn drop_zfs_snapshots(stamps: &[FileStamp]) {
    for z in stamps.iter().filter_map(|s| s.zfs.as_ref()) {
        if zfs_snapshot_destroy(&z.dataset, ZFS_STATE_SNAPSHOT)
            .await
            .is_err()
        {
            tracing::debug!(
                "saved state: snapshot {}@{ZFS_STATE_SNAPSHOT} already gone",
                z.dataset
            );
        }
    }
}

/// What a successful save leaves behind (besides the state file).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VmSaveOutcome {
    pub size_bytes: u64,
    /// The VM's configuration at save time (without status and name).
    pub config: serde_json::Value,
    /// Disks (and the UEFI variable store) as they were when QEMU exited.
    pub stamps: Vec<FileStamp>,
    /// `kvm` or `tcg`.
    pub accel: String,
    /// How to make the VM's mediated devices / SR-IOV functions again after
    /// a host reboot (see `gpucap`); empty for a VM without host devices.
    #[serde(default)]
    pub devices: Vec<super::gpucap::DeviceRecipe>,
}

/// Free space needed to save a guest with `memory_mb` of RAM: all of it
/// (zero pages are skipped by QEMU, but a busy guest has none) plus device
/// state.
/// Nanoseconds since the Unix epoch for `guest-set-time`.
pub fn clock_ns(now: std::time::SystemTime) -> i64 {
    now.duration_since(std::time::UNIX_EPOCH)
        // temp-name-ok: the guest clock value for guest-set-time, not a name
        .map(|d| d.as_nanos() as i64)
        .unwrap_or(0)
}

/// Set a just-resumed guest's clock from the host (QEMU guest agent
/// `guest-set-time`). A guest without the agent keeps the old time until its
/// own time sync (NTP, chrony) catches up; never fails the resume.
async fn sync_guest_clock(id: &str, qga: &Path) {
    if !qga.exists() {
        return;
    }
    let ns = clock_ns(std::time::SystemTime::now());
    match super::devices::qga_exec(qga, "guest-set-time", json!({ "time": ns }), 5).await {
        Ok(_) => tracing::info!("VM {id}: guest clock set from the host after the resume"),
        Err(e) => tracing::info!("VM {id}: guest clock not set after the resume: {e}"),
    }
}

pub fn space_needed(memory_mb: u64) -> u64 {
    memory_mb * 1024 * 1024 + 64 * 1024 * 1024
}

/// Free bytes on the file system holding `dir` (which must exist).
pub fn free_space(dir: &Path) -> Result<u64> {
    let st = nix::sys::statvfs::statvfs(dir)
        .map_err(|e| Error::System(format!("cannot check free space of {}: {e}", dir.display())))?;
    Ok(st.blocks_available() as u64 * st.fragment_size() as u64)
}

/// Refuse early, with the numbers, when `dir` cannot hold a saved state.
pub fn check_free_space(dir: &Path, memory_mb: u64) -> Result<()> {
    let need = space_needed(memory_mb);
    let have = free_space(dir)?;
    if have < need {
        return Err(Error::Validation(format!(
            "Not enough free space to save this guest's state on {}: about {} MB are needed \
             (the guest's {} MB of RAM plus device state) but only {} MB are free. \
             Free up space or choose another storage for saved states.",
            dir.display(),
            need / 1024 / 1024,
            memory_mb,
            have / 1024 / 1024
        )));
    }
    Ok(())
}

/// A path QEMU may put into an `exec:` migration URI (run by `sh -c`).
fn shell_safe(path: &Path) -> Result<String> {
    let s = path.to_string_lossy();
    if s.contains(['\'', '\n', '\0']) {
        return Err(Error::Validation(format!(
            "the saved-state path may not contain quotes or newlines: {s}"
        )));
    }
    Ok(s.into_owned())
}

/// The part of a VM's configuration a saved state depends on.
pub fn config_fingerprint(config: &VmConfig) -> serde_json::Value {
    let mut v = serde_json::to_value(config).unwrap_or_default();
    if let Some(o) = v.as_object_mut() {
        o.remove("status");
        o.remove("name");
        // Bookkeeping, not configuration: set once the TPM state exists.
        if let Some(h) = o.get_mut("hardware").and_then(|h| h.as_object_mut()) {
            h.remove("tpm_state_expected");
        }
    }
    v
}

/// Disks and UEFI variable store of `vm`, as stamps.
fn current_stamps(vm: &QemuVm) -> Vec<FileStamp> {
    let mut files: Vec<PathBuf> = vm
        .all_disks()
        .iter()
        .map(|d| PathBuf::from(&d.path))
        .collect();
    // The EFI variable store and the TPM state: a saved state resumed on top
    // of a different TPM or NVRAM would not match its guest.
    files.extend(
        super::firmware::carried_state(&vm.disk_path)
            .into_iter()
            .map(|(_, _, p)| p),
    );
    files.iter().filter_map(|f| FileStamp::of(f)).collect()
}

/// Stamps taken right after a save: also snapshots every zvol disk.
async fn stamps_after_save(vm: &QemuVm) -> Vec<FileStamp> {
    let mut v = current_stamps(vm);
    for s in v.iter_mut().filter(|s| s.block) {
        s.zfs = snapshot_zvol(Path::new(&s.path)).await;
    }
    v
}

/// A QMP command that can never block the shutdown pass: QEMU's monitor
/// answers late when its migration thread is stuck writing to a wedged
/// target.
async fn qmp_bounded(sock: &Path, cmd: serde_json::Value) -> Option<serde_json::Value> {
    tokio::time::timeout(Duration::from_secs(20), qmp_command(sock, cmd))
        .await
        .ok()
        .and_then(|r| r.ok())
}

/// Direct children of `pid` (the `exec:` migration helper `sh`/`cat` is one).
fn child_pids(pid: u32) -> Vec<u32> {
    let mut out = Vec::new();
    let Ok(rd) = std::fs::read_dir("/proc") else {
        return out;
    };
    for e in rd.flatten() {
        let Ok(child) = e.file_name().to_string_lossy().parse::<u32>() else {
            continue;
        };
        // /proc/PID/stat: "PID (comm) S PPID ..." (comm may contain spaces)
        let Ok(stat) = std::fs::read_to_string(e.path().join("stat")) else {
            continue;
        };
        let ppid = stat
            .rsplit_once(')')
            .and_then(|(_, rest)| rest.split_whitespace().nth(1))
            .and_then(|p| p.parse::<u32>().ok());
        if ppid == Some(pid) {
            out.push(child);
        }
    }
    out
}

/// The save timed out: the writer of the state file is stuck (a stopped or
/// wedged target). QEMU cannot cancel a migration whose thread is blocked in
/// write(), so end the helper process; QEMU then sees a broken pipe, the
/// migration fails and the guest can be continued.
async fn kill_exec_helpers(vm_id: &str) {
    let Some(pid) = tokio::fs::read_to_string(qemu::pidfile(vm_id))
        .await
        .ok()
        .and_then(|s| s.trim().parse::<u32>().ok())
    else {
        return;
    };
    for c in child_pids(pid) {
        let _ = nix::sys::signal::kill(
            nix::unistd::Pid::from_raw(c as i32),
            nix::sys::signal::Signal::SIGKILL,
        );
    }
}

/// A failed save: continue the guest where it was, drop the partial file.
async fn undo(sock: &Path, tmp: &Path, was_running: bool, msg: String) -> Error {
    if was_running {
        let _ = qmp_bounded(sock, json!({"execute": "cont"})).await;
    }
    let _ = tokio::fs::remove_file(tmp).await;
    Error::System(msg)
}

/// A failed resume: no half-started QEMU may stay behind.
async fn abort_resume(vm: &QemuVm, msg: String) -> Error {
    migrate::kill_qemu(&vm.id).await;
    qemu::cleanup_after_exit(vm).await;
    super::firmware::stop_swtpm(&vm.disk_path).await;
    Error::System(msg)
}

async fn query_status(sock: &Path) -> Result<String> {
    let s = qmp_command(sock, json!({"execute": "query-status"})).await?;
    Ok(s["status"].as_str().unwrap_or("").to_string())
}

/// Make `dir` root-only and create `file` empty with mode 0600.
fn private_file(dir: &Path, file: &Path) -> Result<()> {
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
        .map_err(|e| Error::System(format!("cannot restrict {}: {e}", dir.display())))?;
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(file)
        .map_err(|e| Error::System(format!("cannot create {}: {e}", file.display())))?;
    Ok(())
}

impl VmManager {
    /// Save the running QEMU VM `id` to `dest` and stop it (see the module
    /// docs). On any failure the guest is continued and keeps running.
    pub async fn save_state_to(
        &self,
        id: &str,
        dest: &Path,
        timeout: Duration,
    ) -> Result<VmSaveOutcome> {
        let vm = self.qemu_vm(id).await?;
        if vm.hypervisor != VmHypervisor::Qemu {
            return Err(Error::Validation(
                "only QEMU VMs can be saved to a file".into(),
            ));
        }
        if !QemuManager::process_running(&vm.id) {
            return Err(Error::Conflict(format!("VM {id} is not running")));
        }
        let dir = dest
            .parent()
            .ok_or_else(|| Error::Validation("invalid saved-state path".into()))?;
        tokio::fs::create_dir_all(dir)
            .await
            .map_err(|e| Error::System(format!("cannot create {}: {e}", dir.display())))?;
        check_free_space(dir, vm.memory)?;

        // The devices exist now; after a host reboot they do not.
        let recipes = super::gpucap::recipes_of(Path::new("/sys"), &vm.hardware.hostpci);

        let sock = DisplayRuntime::qmp_socket(&vm.disk_path);
        let tmp = dest.with_extension("tmp");
        let uri = format!("exec:cat > '{}'", shell_safe(&tmp)?);
        let _ = tokio::fs::remove_file(&tmp).await;
        // A RAM image holds the guest's secrets: root-only directory, and the
        // file exists with mode 0600 before QEMU writes the first byte (`cat >`
        // keeps the mode of an existing file).
        private_file(dir, &tmp)?;

        // Freeze the guest (stays frozen if it already was: a paused VM is
        // saved as paused-then-running like any other).
        let was_running = query_status(&sock).await? == "running";
        if was_running {
            qmp_command(&sock, json!({"execute": "stop"})).await?;
        }

        // A file is not a network: no bandwidth cap.
        let _ = qmp_command(
            &sock,
            json!({"execute": "migrate-set-parameters",
                   "arguments": {"max-bandwidth": 1u64 << 40}}),
        )
        .await;
        let sent = if super::isolation::is_isolated(&vm.id) {
            // An isolated QEMU cannot spawn `cat`: it gets the open file.
            match std::fs::OpenOptions::new().write(true).open(&tmp) {
                Ok(f) => {
                    super::display::qmp_command_with_fd(
                        &sock,
                        &f,
                        "hxsave",
                        json!({"execute": "migrate", "arguments": {"uri": "fd:hxsave"}}),
                    )
                    .await
                }
                Err(e) => Err(Error::System(format!("cannot open {}: {e}", tmp.display()))),
            }
        } else {
            qmp_command(
                &sock,
                json!({"execute": "migrate", "arguments": {"uri": uri}}),
            )
            .await
        };
        if let Err(e) = sent {
            return Err(undo(
                &sock,
                &tmp,
                was_running,
                format!("QEMU refused to save the state: {e}"),
            )
            .await);
        }
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            // QEMU answers late (or not at all) while its migration thread is
            // blocked writing to a wedged target: never wait past the deadline.
            let left = deadline.saturating_duration_since(tokio::time::Instant::now())
                + Duration::from_secs(2);
            let asked = tokio::time::timeout(
                left,
                qmp_command(&sock, json!({"execute": "query-migrate"})),
            )
            .await;
            let m = match asked {
                Err(_) => json!({"status": "unresponsive"}),
                Ok(Ok(m)) => m,
                Ok(Err(e)) => {
                    return Err(undo(
                        &sock,
                        &tmp,
                        was_running,
                        format!("lost QEMU while saving the state: {e}"),
                    )
                    .await)
                }
            };
            match m["status"].as_str() {
                Some("completed") => break,
                Some("failed") | Some("cancelled") => {
                    let why = m["error-desc"].as_str().unwrap_or("no reason given");
                    return Err(undo(
                        &sock,
                        &tmp,
                        was_running,
                        format!("saving the state failed: {why}"),
                    )
                    .await);
                }
                _ => {}
            }
            if tokio::time::Instant::now() >= deadline {
                kill_exec_helpers(&vm.id).await;
                let _ = qmp_bounded(&sock, json!({"execute": "migrate_cancel"})).await;
                return Err(undo(
                    &sock,
                    &tmp,
                    was_running,
                    format!(
                        "saving the state did not finish within {} s",
                        timeout.as_secs()
                    ),
                )
                .await);
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }

        // The state is out. QEMU exits; the guest never ran after the
        // freeze, so the disks match the state exactly.
        let _ = qmp_command(&sock, json!({"execute": "quit"})).await;
        for _ in 0..100 {
            if !QemuManager::process_running(&vm.id) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        if QemuManager::process_running(&vm.id) {
            migrate::kill_qemu(&vm.id).await;
        }
        qemu::cleanup_after_exit(&vm).await;
        super::firmware::stop_swtpm(&vm.disk_path).await;

        let size = tokio::fs::metadata(&tmp)
            .await
            .map(|m| m.len())
            .map_err(|e| Error::System(format!("saved state missing after save: {e}")))?;
        if size == 0 {
            let _ = tokio::fs::remove_file(&tmp).await;
            return Err(Error::System("saved state is empty".into()));
        }
        // Durable before it counts as saved.
        if let Ok(f) = std::fs::File::open(&tmp) {
            let _ = f.sync_all();
        }
        tokio::fs::rename(&tmp, dest)
            .await
            .map_err(|e| Error::System(format!("cannot finalize {}: {e}", dest.display())))?;
        if let Ok(d) = std::fs::File::open(dir) {
            let _ = d.sync_all();
        }
        let _ = self.record_status(id, VmStatus::Stopped).await;
        Ok(VmSaveOutcome {
            size_bytes: size,
            config: config_fingerprint(&vm.to_config()),
            stamps: stamps_after_save(&vm).await,
            accel: if tokio::fs::metadata("/dev/kvm").await.is_ok() {
                "kvm"
            } else {
                "tcg"
            }
            .into(),
            devices: recipes,
        })
    }

    /// Can the state of VM `id` be saved given the host devices it owns?
    /// (The node setting `mode` and the kernel's VFIO migration answer; see
    /// `gpucap`.) A VM without host devices is `NotApplicable`.
    pub async fn device_save_report(
        &self,
        id: &str,
        mode: super::gpucap::DeviceSaveMode,
    ) -> Result<super::gpucap::DeviceSaveReport> {
        let vm = self.qemu_vm(id).await?;
        let devices = vm.hardware.hostpci.clone();
        let disk = vm.disk_path.clone();
        tokio::task::spawn_blocking(move || {
            let cache = super::gpucap::load_cache(&disk);
            let env = super::gpucap::Env {
                sys: Path::new("/sys"),
                dev: Path::new("/dev"),
                probe: &super::gpucap::KernelVfio,
            };
            super::gpucap::vm_device_save(&env, &devices, mode, &cache)
        })
        .await
        .map_err(|e| Error::System(format!("device probe failed: {e}")))
    }

    /// Why a saved state of `id` can no longer be resumed, if so (hardware
    /// changed, a disk was modified, file gone). `Ok` means it can be tried.
    pub async fn check_saved_state(
        &self,
        id: &str,
        file: &Path,
        saved: &VmSaveOutcome,
    ) -> Result<()> {
        let vm = self.qemu_vm(id).await?;
        if !file.is_file() {
            return Err(Error::Conflict(format!(
                "the saved state file {} is gone",
                file.display()
            )));
        }
        if config_fingerprint(&vm.to_config()) != saved.config {
            return Err(Error::Conflict(
                "the VM's hardware (CPU, memory, disks, network cards, firmware) changed since \
                 its state was saved, so the state cannot be loaded. Discard the saved state \
                 to start the VM normally."
                    .into(),
            ));
        }
        let now = current_stamps(&vm);
        for s in &saved.stamps {
            let why = match now.iter().find(|n| n.path == s.path) {
                None => Some("it no longer exists".to_string()),
                Some(n) => match s.still_matches(n) {
                    Err(e) => Some(e),
                    Ok(()) => match &s.zfs {
                        Some(z) => zfs_unchanged(z).await.err(),
                        None => None,
                    },
                },
            };
            if let Some(why) = why {
                return Err(Error::Conflict(format!(
                    "{} was modified since the state was saved ({why}), so the state no longer \
                     matches the disks and resuming it would corrupt them. Discard the saved \
                     state to start the VM normally.",
                    s.path
                )));
            }
        }
        Ok(())
    }

    /// Start QEMU for `id` and load the state in `file` (checked first with
    /// [`Self::check_saved_state`]); the guest continues exactly where it
    /// was saved. The file is not touched: deleting it after success is the
    /// caller's job, and on failure it stays for another try.
    pub async fn resume_from_file(
        &self,
        id: &str,
        file: &Path,
        saved: &VmSaveOutcome,
        timeout: Duration,
    ) -> Result<VmConfig> {
        self.ensure_writable_sandbox_base(id).await?;
        self.check_saved_state(id, file, saved).await?;
        self.resume_with_runtime(id, file, saved, timeout, &Default::default())
            .await
    }

    pub(super) async fn resume_with_runtime(
        &self,
        id: &str,
        file: &Path,
        saved: &VmSaveOutcome,
        timeout: Duration,
        runtime: &super::sandbox::Runtime<'_>,
    ) -> Result<VmConfig> {
        let mut vm = self.qemu_vm(id).await?;
        if QemuManager::process_running(&vm.id) {
            return Err(Error::Conflict(format!("VM {id} is already running")));
        }
        vm.status = VmStatus::Stopped;
        // Mediated devices and SR-IOV functions are gone after a reboot.
        for what in super::gpucap::restore_devices(Path::new("/sys"), &saved.devices).await? {
            tracing::info!("VM {id}: {what}");
        }
        self.qemu.start_vm_with(&vm, true, runtime).await?;
        let sock = DisplayRuntime::qmp_socket(&vm.disk_path);
        let uri = format!("exec:cat '{}'", shell_safe(file)?);
        let loaded =
            if super::isolation::is_isolated(&vm.id) {
                match std::fs::File::open(file) {
                    Ok(f) => super::display::qmp_command_with_fd(
                        &sock,
                        &f,
                        "hxload",
                        json!({"execute": "migrate-incoming", "arguments": {"uri": "fd:hxload"}}),
                    )
                    .await,
                    Err(e) => Err(Error::System(format!(
                        "cannot open {}: {e}",
                        file.display()
                    ))),
                }
            } else {
                qmp_command(
                    &sock,
                    json!({"execute": "migrate-incoming", "arguments": {"uri": uri}}),
                )
                .await
            };
        if let Err(e) = loaded {
            return Err(
                abort_resume(&vm, format!("QEMU refused to load the saved state: {e}")).await,
            );
        }
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            if !QemuManager::process_running(&vm.id) {
                let said = std::fs::read_to_string(qemu::qemu_log(&vm.id))
                    .unwrap_or_default()
                    .lines()
                    .rev()
                    .find(|l| !l.trim().is_empty())
                    .map(|l| format!(": {}", l.trim()))
                    .unwrap_or_default();
                return Err(abort_resume(
                    &vm,
                    format!(
                        "QEMU exited while loading the saved state (it does not match this \
                         QEMU/host any more){said}"
                    ),
                )
                .await);
            }
            match query_status(&sock).await {
                Ok(s) if s == "running" => break,
                Ok(s) if matches!(s.as_str(), "paused" | "prelaunch" | "postmigrate") => {
                    // Loaded; `-S` keeps it frozen until now.
                    let m = qmp_command(&sock, json!({"execute": "query-migrate"}))
                        .await
                        .unwrap_or_default();
                    if m["status"].as_str() == Some("failed") {
                        let why = m["error-desc"].as_str().unwrap_or("no reason given");
                        return Err(abort_resume(
                            &vm,
                            format!("loading the saved state failed: {why}"),
                        )
                        .await);
                    }
                    let _ = qmp_command(&sock, json!({"execute": "cont"})).await;
                }
                _ => {}
            }
            if tokio::time::Instant::now() >= deadline {
                return Err(abort_resume(
                    &vm,
                    format!(
                        "loading the saved state did not finish within {} s",
                        timeout.as_secs()
                    ),
                )
                .await);
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        // The guest's clock stood still while the state sat on disk (Hyper-V
        // syncs it after a resume too): set it from the host's. Best effort,
        // only where a guest agent answers.
        sync_guest_clock(id, &DisplayRuntime::qga_socket(&vm.disk_path)).await;
        self.record_status(id, VmStatus::Running).await
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    #[test]
    fn guest_clock_is_in_nanoseconds_since_the_epoch() {
        let t = std::time::UNIX_EPOCH + Duration::from_secs(1_796_082_536);
        assert_eq!(clock_ns(t), 1_796_082_536_000_000_000);
    }

    #[test]
    fn space_needed_is_ram_plus_device_state() {
        assert_eq!(space_needed(256), (256 + 64) * 1024 * 1024);
    }

    #[test]
    fn free_space_check_reports_numbers() {
        let dir = tempfile::tempdir().unwrap();
        assert!(free_space(dir.path()).unwrap() > 0);
        // 100 TB of RAM never fits.
        let err = check_free_space(dir.path(), 100 * 1024 * 1024 * 1024)
            .unwrap_err()
            .to_string();
        assert!(err.contains("Not enough free space"), "{err}");
        assert!(err.contains("MB are free"), "{err}");
        check_free_space(dir.path(), 1).unwrap();
        assert!(free_space(&dir.path().join("absent")).is_err());
    }

    #[test]
    fn child_pids_finds_the_exec_helper() {
        let mut c = std::process::Command::new("sleep")
            .arg("5")
            .spawn()
            .unwrap();
        let kids = child_pids(std::process::id());
        let found = kids.contains(&c.id());
        c.kill().unwrap();
        c.wait().unwrap();
        assert!(found, "{kids:?} should contain {}", c.id());
    }

    #[test]
    fn saved_state_files_are_private() {
        use std::os::unix::fs::PermissionsExt;
        let d = std::env::temp_dir().join(format!("hx-priv-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let f = d.join("vmstate.tmp");
        private_file(&d, &f).unwrap();
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&d), 0o700);
        assert_eq!(mode(&f), 0o600);
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn exec_uri_paths_are_checked() {
        assert!(shell_safe(Path::new("/var/lib/horcrux/a b/vmstate.bin")).is_ok());
        assert!(shell_safe(Path::new("/tmp/it's")).is_err());
        assert!(shell_safe(Path::new("/tmp/a\nb")).is_err());
    }

    #[test]
    fn file_stamp_tracks_size_and_mtime() {
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("d.qcow2");
        std::fs::write(&f, b"abc").unwrap();
        let a = FileStamp::of(&f).unwrap();
        assert_eq!(a.size, 3);
        assert_eq!(FileStamp::of(&f).unwrap(), a);
        std::fs::write(&f, b"abcd").unwrap();
        assert_ne!(FileStamp::of(&f).unwrap(), a);
        assert!(FileStamp::of(&dir.path().join("none")).is_none());
    }

    fn dev_stamp(zfs: bool) -> FileStamp {
        FileStamp {
            path: "/dev/zvol/rpool/horcrux/guests/dns-scsi0".into(),
            size: 40 << 30,
            mtime_ns: 0,
            block: true,
            zfs: zfs.then(|| ZfsStamp {
                dataset: "rpool/horcrux/guests/dns-scsi0".into(),
                guid: "123".into(),
            }),
        }
    }

    /// Regression (azkaban 2026-12-06): a zvol's /dev node is recreated at
    /// every boot, so its mtime/size changed seconds after a clean save and
    /// every zvol VM's state was rejected as "modified".
    #[test]
    fn a_zvol_stamp_ignores_the_recreated_dev_node() {
        let saved = dev_stamp(true);
        let after_reboot = dev_stamp(false); // node stamps carry no zfs part
        let mut moved = after_reboot.clone();
        moved.mtime_ns = 1_796_000_000_000_000_000; // boot-time node mtime
        assert!(saved.still_matches(&after_reboot).is_ok());
        assert!(saved.still_matches(&moved).is_ok());
        let mut resized = after_reboot.clone();
        resized.size += 1 << 30;
        assert!(saved.still_matches(&resized).is_err());
    }

    #[test]
    fn a_device_state_without_proof_is_not_resumed() {
        assert!(dev_stamp(false).still_matches(&dev_stamp(false)).is_err());
        // a stamp from before `block` existed: file-style stamp of a device
        let legacy = FileStamp {
            block: false,
            mtime_ns: 5,
            ..dev_stamp(false)
        };
        let e = legacy.still_matches(&dev_stamp(false)).unwrap_err();
        assert!(e.contains("older version"), "{e}");
    }

    #[test]
    fn old_stamps_without_new_fields_still_parse() {
        let s: FileStamp =
            serde_json::from_str(r#"{"path":"/v/a.qcow2","size":3,"mtime_ns":9}"#).unwrap();
        assert!(!s.block && s.zfs.is_none());
        assert!(s.still_matches(&s.clone()).is_ok());
    }

    #[test]
    fn a_regular_file_is_still_caught_by_mtime() {
        let a = FileStamp {
            path: "/v/a.qcow2".into(),
            size: 3,
            mtime_ns: 9,
            block: false,
            zfs: None,
        };
        let mut b = a.clone();
        b.mtime_ns = 10;
        assert!(a.still_matches(&b).is_err());
    }

    /// A fake `zfs` that models snapshot + written@: proves the whole
    /// save -> clean reboot -> check path and the modified-disk refusal.
    #[tokio::test]
    async fn zfs_snapshot_proves_the_zvol_unchanged() {
        let d = tempfile::tempdir().unwrap();
        let bin = d.path().join("zfs");
        std::fs::write(
            &bin,
            r#"#!/bin/sh
# shell builtins only: a program that cannot be started (refused fork, run 70257) must not read as "no snapshot" or an empty answer
st=${0%/*}
show() { read -r v < "$1" 2>/dev/null || return 1; echo "$v"; }
case "$1" in
 destroy) rm -f "$st/snap" || exit 99; exit 0;;
 snapshot) echo 777 > "$st/snap"; echo 0 > "$st/written"; exit 0;;
 get) case "$5" in
   guid) show "$st/snap" || exit 1;;
   written@*) show "$st/written";;
   *) # the argument order is: get -Hp -o value <prop> <target>
      case "$6" in *@hx-saved-state) show "$st/snap" || exit 1;; esac;;
  esac;;
esac
"#,
        )
        .unwrap();
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let _g = ZFS_ENV_LOCK.lock().await;
        std::env::set_var("HORCRUX_ZFS_BIN", &bin);
        let z = snapshot_zvol(Path::new("/dev/zvol/rpool/x/vm-scsi0"))
            .await
            .expect("snapshot");
        assert_eq!(z.dataset, "rpool/x/vm-scsi0");
        assert_eq!(z.guid, "777");
        assert!(zfs_unchanged(&z).await.is_ok(), "clean reboot: unchanged");
        std::fs::write(d.path().join("written"), "4096\n").unwrap();
        let e = zfs_unchanged(&z).await.unwrap_err();
        assert!(e.contains("4096 bytes"), "{e}");
        std::fs::write(d.path().join("written"), "0\n").unwrap();
        std::fs::write(d.path().join("snap"), "999\n").unwrap();
        assert!(zfs_unchanged(&z).await.unwrap_err().contains("replaced"));
        drop_zfs_snapshots(&[FileStamp {
            zfs: Some(z),
            ..dev_stamp(true)
        }])
        .await;
        assert!(!d.path().join("snap").exists());
        std::env::remove_var("HORCRUX_ZFS_BIN");
    }

    pub(crate) static ZFS_ENV_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    #[test]
    fn fingerprint_ignores_status_and_name_only() {
        let mut c = VmConfig {
            id: "v".into(),
            name: "a".into(),
            hypervisor: VmHypervisor::Qemu,
            memory: 256,
            cpus: 1,
            disk_size: 1,
            status: VmStatus::Running,
            architecture: Default::default(),
            disks: vec![],
            display: Default::default(),
            hardware: Default::default(),
        };
        let a = config_fingerprint(&c);
        c.name = "b".into();
        c.status = VmStatus::Stopped;
        assert_eq!(config_fingerprint(&c), a);
        c.memory = 512;
        assert_ne!(config_fingerprint(&c), a);
    }
}
