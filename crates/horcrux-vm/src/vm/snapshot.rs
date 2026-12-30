//! VM Snapshot Management
//!
//! Provides snapshot functionality for virtual machines:
//! - Create snapshots (memory + disk state)
//! - List snapshots with metadata
//! - Restore to previous snapshot
//! - Delete snapshots
//! - Snapshot trees and rollback
use horcrux_common::{Result, VmConfig};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::PathBuf;
use tokio::fs;

/// VM snapshot metadata
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VmSnapshot {
    pub id: String,
    pub vm_id: String,
    pub name: String,
    pub description: Option<String>,
    pub created_at: i64,
    pub parent_snapshot: Option<String>,
    pub vm_state: VmSnapshotState,
    pub disk_snapshots: Vec<DiskSnapshot>,
    pub memory_snapshot: Option<String>,
    pub config_backup: VmConfig,
    /// RAM/device state is part of the snapshot (a live `savevm`; it lives
    /// inside the qcow2 images, so `memory_snapshot` stays `None`).
    #[serde(default)]
    pub memory_included: bool,
    /// Size of that saved VM state in bytes (`qemu-img info` vm-state-size).
    #[serde(default)]
    pub vm_state_bytes: u64,
    /// `config_backup` is the VM's complete settings at snapshot time (CPUs,
    /// memory, hardware) and a rollback restores them with the disks.
    /// False for snapshots taken before that was true: those roll back
    /// disks only, and the API says so.
    #[serde(default)]
    pub settings_saved: bool,
}

/// VM state at snapshot time
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub enum VmSnapshotState {
    Running, // Live snapshot with memory
    Stopped, // Disk-only snapshot
    Paused,  // VM was paused during snapshot
}

/// Disk snapshot information
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiskSnapshot {
    pub disk_id: String,
    pub storage_type: StorageType,
    pub snapshot_name: String,
    pub snapshot_path: String,
    pub size_bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub enum StorageType {
    Zfs,
    Lvm,
    Qcow2,
    Btrfs,
    Ceph,
}

/// Snapshot tree node for visualization
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SnapshotTreeNode {
    pub snapshot: VmSnapshot,
    pub children: Vec<SnapshotTreeNode>,
    pub is_current: bool,
}

/// VM Snapshot Manager
pub struct VmSnapshotManager {
    snapshots: HashMap<String, VmSnapshot>,
    snapshot_dir: String,
    /// Whether a QEMU process is running a VM right now (decides offline
    /// `qemu-img` vs. live QMP handling). Tests swap it to exercise the
    /// live paths against a fake QMP socket.
    process_running: fn(&str) -> bool,
}

impl VmSnapshotManager {
    pub fn new(snapshot_dir: String) -> Self {
        Self {
            snapshots: HashMap::new(),
            snapshot_dir,
            process_running: crate::vm::qemu::QemuManager::process_running,
        }
    }

    /// Kept for callers that pass the configured QMP socket pattern: the
    /// QMP socket of a Horcrux VM always sits next to its first disk
    /// (`vm::display::DisplayRuntime::qmp_socket`), so the pattern is unused.
    pub fn with_qmp_socket_pattern(snapshot_dir: String, _qmp_socket_pattern: String) -> Self {
        Self::new(snapshot_dir)
    }

    /// Create a VM snapshot
    pub async fn create_snapshot(
        &mut self,
        vm_config: &VmConfig,
        snapshot_name: String,
        description: Option<String>,
        include_memory: bool,
    ) -> Result<VmSnapshot> {
        let snapshot_id = uuid::Uuid::new_v4().to_string();
        let timestamp = chrono::Utc::now().timestamp();

        tracing::info!(
            "Creating snapshot '{}' for VM {} (include_memory: {})",
            snapshot_name,
            vm_config.id,
            include_memory
        );

        validate_snapshot_name(&snapshot_name)?;

        // Whether a QEMU process is really running this VM right now (the
        // stored status can be stale, e.g. after a QEMU crash). A running
        // QEMU holds its disk images locked, so `qemu-img snapshot` can't
        // touch them: live snapshots go through the VM's QMP socket.
        let live = vm_config.hypervisor == horcrux_common::VmHypervisor::Qemu
            && (self.process_running)(&vm_config.id);

        let (vm_state, disk_snapshots) = if live {
            self.create_live_snapshot(vm_config, &snapshot_name, include_memory)
                .await?
        } else {
            let mut disk_snapshots = Vec::new();
            for (idx, disk) in vm_config.disks.iter().enumerate() {
                let disk_snapshot = self
                    .create_disk_snapshot(&vm_config.id, &disk.path, &snapshot_name, idx)
                    .await?;
                disk_snapshots.push(disk_snapshot);
            }
            (VmSnapshotState::Stopped, disk_snapshots)
        };
        // RAM state of a live snapshot lives inside the qcow2 images
        // (`savevm`), not in a separate file.
        let memory_snapshot: Option<String> = None;
        let memory_included = vm_state == VmSnapshotState::Running;
        let vm_state_bytes: u64 = disk_snapshots.iter().map(|d| d.size_bytes).sum();

        // Track snapshot lineage: the new snapshot's parent is whichever
        // existing snapshot for this VM is currently the "head" of the chain
        // (the most recently created snapshot with no children yet). This
        // keeps `build_snapshot_tree`/`is_current_snapshot` -- which both
        // already rely on `parent_snapshot` being populated -- working
        // correctly instead of silently seeing a flat list of unrelated
        // root snapshots.
        let parent_snapshot = self
            .list_snapshots(&vm_config.id)
            .into_iter()
            .filter(|s| self.is_current_snapshot(&s.id))
            .max_by_key(|s| s.created_at)
            .map(|s| s.id);

        let snapshot = VmSnapshot {
            id: snapshot_id.clone(),
            vm_id: vm_config.id.clone(),
            name: snapshot_name,
            description,
            created_at: timestamp,
            parent_snapshot,
            vm_state,
            disk_snapshots,
            memory_snapshot,
            config_backup: {
                // Edits waiting for the next start are not part of the VM yet.
                let mut c = vm_config.clone();
                c.hardware.adv.pending.clear();
                c
            },
            memory_included,
            vm_state_bytes,
            settings_saved: true,
        };

        // The TPM state is part of a disk-only snapshot (a RAM snapshot
        // carries it in its device state): rolling the disk back to a
        // moment the TPM did not know about would break the guest's keys.
        if vm_config.hardware.tpm && snapshot.vm_state != VmSnapshotState::Running {
            if let Some(d0) = vm_config.disks.first() {
                let from =
                    super::firmware::tpm_state_dir(&super::rbd::anchor_of(&d0.path, &vm_config.id));
                if from.join(super::firmware::TPM_PERMALL).is_file() {
                    let to = self.tpm_copy_dir(&snapshot.id);
                    let (f, t) = (from.clone(), to.clone());
                    let r = tokio::task::spawn_blocking(move || {
                        super::firmware::copy_tpm_state_verified(&f, &t)
                    })
                    .await
                    .map_err(|e| horcrux_common::Error::System(e.to_string()))
                    .and_then(|r| r);
                    if let Err(e) = r {
                        let _ = fs::remove_dir_all(&to).await;
                        // Roll the disk snapshots back out: a snapshot without its TPM would be a trap.
                        for d in &snapshot.disk_snapshots {
                            let _ = self.delete_disk_snapshot(d).await;
                        }
                        return Err(e);
                    }
                }
            }
        }

        // Save snapshot metadata
        self.save_snapshot_metadata(&snapshot).await?;
        self.snapshots.insert(snapshot_id, snapshot.clone());

        tracing::info!("Snapshot created successfully: {}", snapshot.id);
        Ok(snapshot)
    }

    /// Where a disk-only snapshot keeps the VM's TPM state.
    fn tpm_copy_dir(&self, snapshot_id: &str) -> PathBuf {
        PathBuf::from(&self.snapshot_dir).join(format!("{snapshot_id}.tpm"))
    }

    /// Create a snapshot of a single disk
    async fn create_disk_snapshot(
        &self,
        _vm_id: &str,
        disk_path: &str,
        snapshot_name: &str,
        disk_idx: usize,
    ) -> Result<DiskSnapshot> {
        // Detect storage type from disk path
        let storage_type = self.detect_storage_type(disk_path)?;

        let snapshot_id = format!("{}_{}", snapshot_name, disk_idx);

        match storage_type {
            StorageType::Zfs => {
                self.create_zfs_snapshot(disk_path, &snapshot_id).await?;
            }
            StorageType::Lvm => {
                self.create_lvm_snapshot(disk_path, &snapshot_id).await?;
            }
            StorageType::Qcow2 => {
                self.create_qcow2_snapshot(disk_path, &snapshot_id).await?;
            }
            StorageType::Btrfs => {
                self.create_btrfs_snapshot(disk_path, &snapshot_id).await?;
            }
            StorageType::Ceph => {
                self.create_ceph_snapshot(disk_path, &snapshot_id).await?;
            }
        }

        // qcow2: what this snapshot holds on its own (its saved VM state;
        // its disk clusters are shared with the image). Others: as before.
        let size = match storage_type {
            StorageType::Qcow2 => qcow2_snapshot_state_size(disk_path, &snapshot_id).await,
            _ => self.get_disk_size(disk_path).await.unwrap_or(0),
        };

        Ok(DiskSnapshot {
            disk_id: format!("disk-{}", disk_idx),
            storage_type,
            snapshot_name: snapshot_id.clone(),
            snapshot_path: disk_path.to_string(),
            size_bytes: size,
        })
    }

    /// Create ZFS snapshot
    async fn create_zfs_snapshot(&self, zvol_path: &str, snapshot_name: &str) -> Result<()> {
        // Extract dataset from /dev/zvol/pool/dataset
        let dataset = zvol_path
            .strip_prefix("/dev/zvol/")
            .ok_or_else(|| horcrux_common::Error::System("Invalid ZFS path".to_string()))?;

        let snapshot_path = format!("{}@{}", dataset, snapshot_name);
        super::hx::call(horcrux_helper::proto::Op::ZfsSnapshot {
            dataset: super::hx::zfs(dataset)?,
            snap: super::hx::snap(snapshot_name)?,
        })
        .await?;
        tracing::info!("Created ZFS snapshot: {}", snapshot_path);
        Ok(())
    }

    /// Create LVM snapshot
    async fn create_lvm_snapshot(&self, lv_path: &str, snapshot_name: &str) -> Result<()> {
        // LVM path format: /dev/vg_name/lv_name. Snapshot size: 10G
        // (should be configurable).
        super::hx::call(lvm_snapshot_op(lv_path, snapshot_name)?).await?;
        tracing::info!("Created LVM snapshot: {}", snapshot_name);
        Ok(())
    }

    /// Create QCOW2 internal snapshot (VM stopped).
    async fn create_qcow2_snapshot(&self, qcow2_path: &str, snapshot_name: &str) -> Result<()> {
        qemu_img_snapshot("-c", snapshot_name, qcow2_path).await?;
        tracing::info!("Created QCOW2 snapshot: {}", snapshot_name);
        Ok(())
    }

    /// Create Btrfs snapshot
    async fn create_btrfs_snapshot(&self, subvol_path: &str, snapshot_name: &str) -> Result<()> {
        let snapshot_path = format!("{}.snap_{}", subvol_path, snapshot_name);

        // -r: read-only snapshot
        super::hx::call(horcrux_helper::proto::Op::BtrfsSnapshot {
            source: super::hx::abs(subvol_path)?,
            dest: super::hx::abs(&snapshot_path)?,
            readonly: true,
        })
        .await?;
        tracing::info!("Created Btrfs snapshot: {}", snapshot_path);
        Ok(())
    }

    /// Create Ceph RBD snapshot
    async fn create_ceph_snapshot(&self, rbd_path: &str, snapshot_name: &str) -> Result<()> {
        super::rbd::snap_create(&rbd_uri(rbd_path), snapshot_name).await?;
        tracing::info!("Created Ceph RBD snapshot: {}", snapshot_name);
        Ok(())
    }

    /// QMP socket of a VM (next to its first disk).
    fn qmp_socket_of(vm: &VmConfig) -> Result<PathBuf> {
        let disk = vm.disks.first().ok_or_else(|| {
            horcrux_common::Error::InvalidConfig(format!("VM {} has no disk", vm.id))
        })?;
        Ok(crate::vm::display::DisplayRuntime::qmp_socket(
            &super::rbd::anchor_of(&disk.path, &vm.id),
        ))
    }

    /// Snapshot a running QEMU VM through its QMP socket. With RAM:
    /// `savevm` (all disks + device/RAM state under one tag, atomic).
    /// Without: pause, internal snapshot of every disk, resume.
    async fn create_live_snapshot(
        &self,
        vm: &VmConfig,
        name: &str,
        include_memory: bool,
    ) -> Result<(VmSnapshotState, Vec<DiskSnapshot>)> {
        for d in &vm.disks {
            if self.detect_storage_type(&d.path)? != StorageType::Qcow2 {
                return Err(horcrux_common::Error::Conflict(format!(
                    "live snapshots need qcow2 disks ({} is not); stop VM {} first",
                    d.path, vm.id
                )));
            }
        }
        let sock = Self::qmp_socket_of(vm)?;
        let mut disks = Vec::new();
        if include_memory {
            hmp(&sock, &format!("savevm {name}")).await?;
            for (idx, d) in vm.disks.iter().enumerate() {
                disks.push(DiskSnapshot {
                    disk_id: format!("disk-{idx}"),
                    storage_type: StorageType::Qcow2,
                    snapshot_name: name.to_string(),
                    snapshot_path: d.path.clone(),
                    size_bytes: qcow2_snapshot_state_size(&d.path, name).await,
                });
            }
            return Ok((VmSnapshotState::Running, disks));
        }
        let disk0 = super::rbd::anchor_of(&vm.disks[0].path, &vm.id);
        crate::vm::hold::set(&disk0, crate::vm::hold::HoldAction::Resume, "live snapshot").await?;
        if let Err(e) = qmp_exec(&sock, "stop", None).await {
            crate::vm::hold::clear(&disk0).await;
            return Err(e);
        }
        let mut result = Ok(());
        for (idx, d) in vm.disks.iter().enumerate() {
            let snap = format!("{name}_{idx}");
            let r = async {
                let device = block_device_for(&sock, &d.path).await?;
                qmp_exec(
                    &sock,
                    "blockdev-snapshot-internal-sync",
                    Some(serde_json::json!({"device": device, "name": snap})),
                )
                .await
            }
            .await;
            if let Err(e) = r {
                result = Err(e);
                break;
            }
            disks.push(DiskSnapshot {
                disk_id: format!("disk-{idx}"),
                storage_type: StorageType::Qcow2,
                size_bytes: qcow2_snapshot_state_size(&d.path, &snap).await,
                snapshot_name: snap,
                snapshot_path: d.path.clone(),
            });
        }
        // Always resume, even if a disk snapshot failed.
        let resumed = qmp_exec(&sock, "cont", None).await;
        if resumed.is_ok() {
            crate::vm::hold::clear(&disk0).await;
        }
        result?;
        resumed?;
        Ok((VmSnapshotState::Paused, disks))
    }

    /// List all snapshots for a VM
    pub fn list_snapshots(&self, vm_id: &str) -> Vec<VmSnapshot> {
        self.snapshots
            .values()
            .filter(|s| s.vm_id == vm_id)
            .cloned()
            .collect()
    }

    /// Every snapshot of every VM (snapshot quotas count across VMs).
    pub fn all_snapshots(&self) -> Vec<VmSnapshot> {
        self.snapshots.values().cloned().collect()
    }

    /// Get a specific snapshot
    pub fn get_snapshot(&self, snapshot_id: &str) -> Option<&VmSnapshot> {
        self.snapshots.get(snapshot_id)
    }

    /// Delete a snapshot
    pub async fn delete_snapshot(&mut self, snapshot_id: &str) -> Result<()> {
        let snapshot = self
            .snapshots
            .get(snapshot_id)
            .ok_or_else(|| horcrux_common::Error::System("Snapshot not found".to_string()))?
            .clone();

        tracing::info!("Deleting snapshot: {}", snapshot_id);

        if (self.process_running)(&snapshot.vm_id) {
            // The running QEMU holds the images: delete through QMP.
            let sock = Self::qmp_socket_of(&snapshot.config_backup)?;
            if snapshot.vm_state == VmSnapshotState::Running {
                hmp(&sock, &format!("delvm {}", snapshot.name)).await?;
            } else {
                for disk_snap in &snapshot.disk_snapshots {
                    let device = block_device_for(&sock, &disk_snap.snapshot_path).await?;
                    qmp_exec(
                        &sock,
                        "blockdev-snapshot-delete-internal-sync",
                        Some(
                            serde_json::json!({"device": device, "name": disk_snap.snapshot_name}),
                        ),
                    )
                    .await?;
                }
            }
        } else {
            for disk_snap in &snapshot.disk_snapshots {
                self.delete_disk_snapshot(disk_snap).await?;
            }
        }

        let _ = fs::remove_dir_all(self.tpm_copy_dir(snapshot_id)).await;

        // Delete memory snapshot if exists
        if let Some(mem_file) = &snapshot.memory_snapshot {
            if let Err(e) = fs::remove_file(mem_file).await {
                tracing::warn!("Failed to delete memory snapshot file: {}", e);
            }
        }

        // Delete metadata file
        let metadata_file = format!("{}/{}.json", self.snapshot_dir, snapshot_id);
        if let Err(e) = fs::remove_file(&metadata_file).await {
            tracing::warn!("Failed to delete snapshot metadata: {}", e);
        }

        self.snapshots.remove(snapshot_id);
        tracing::info!("Snapshot deleted: {}", snapshot_id);
        Ok(())
    }

    /// Delete a disk snapshot
    async fn delete_disk_snapshot(&self, disk_snap: &DiskSnapshot) -> Result<()> {
        match disk_snap.storage_type {
            StorageType::Zfs => {
                let dataset = disk_snap
                    .snapshot_path
                    .strip_prefix("/dev/zvol/")
                    .unwrap_or(&disk_snap.snapshot_path);
                let snapshot_path = format!("{}@{}", dataset, disk_snap.snapshot_name);

                let _ = snapshot_path;
                super::hx::call(horcrux_helper::proto::Op::ZfsSnapshotDestroy {
                    dataset: super::hx::zfs(dataset)?,
                    snap: super::hx::snap(&disk_snap.snapshot_name)?,
                })
                .await?;
            }
            StorageType::Lvm => {
                let vg_name = disk_snap.snapshot_path.split('/').nth(2).unwrap_or("vg");
                super::hx::call(horcrux_helper::proto::Op::LvRemove {
                    vg: super::hx::vg(vg_name)?,
                    lv: super::hx::lv(&disk_snap.snapshot_name)?,
                })
                .await?;
            }
            StorageType::Qcow2 => {
                qemu_img_snapshot("-d", &disk_snap.snapshot_name, &disk_snap.snapshot_path).await?;
            }
            StorageType::Btrfs => {
                let snapshot_path = format!(
                    "{}.snap_{}",
                    disk_snap.snapshot_path, disk_snap.snapshot_name
                );
                super::hx::call(horcrux_helper::proto::Op::BtrfsSubvolDelete {
                    path: super::hx::abs(&snapshot_path)?,
                })
                .await?;
            }
            StorageType::Ceph => {
                super::rbd::snap_remove(
                    &rbd_uri(&disk_snap.snapshot_path),
                    &disk_snap.snapshot_name,
                )
                .await?;
            }
        }

        Ok(())
    }

    /// Restore VM to a snapshot.
    ///
    /// A running VM can only be rolled back to a snapshot that includes its
    /// RAM (`loadvm` through QMP; the VM keeps running from that point). A
    /// disk-only snapshot needs the VM stopped first, otherwise the guest
    /// would keep running on top of disks rewritten underneath it.
    pub async fn restore_snapshot(&self, snapshot_id: &str, _restore_memory: bool) -> Result<()> {
        let snapshot = self
            .snapshots
            .get(snapshot_id)
            .ok_or_else(|| horcrux_common::Error::NotFound("Snapshot not found".to_string()))?;

        tracing::info!("Restoring snapshot: {}", snapshot_id);
        let live = (self.process_running)(&snapshot.vm_id);
        if live {
            if snapshot.vm_state != VmSnapshotState::Running {
                return Err(horcrux_common::Error::Conflict(format!(
                    "VM {} is running: stop it before rolling back to the disk-only snapshot '{}'",
                    snapshot.vm_id, snapshot.name
                )));
            }
            let sock = Self::qmp_socket_of(&snapshot.config_backup)?;
            hmp(&sock, &format!("loadvm {}", snapshot.name)).await?;
        } else {
            for disk_snap in &snapshot.disk_snapshots {
                self.restore_disk_snapshot(disk_snap).await?;
            }
            // The TPM goes back to the snapshot's moment together with the disk.
            let saved = self.tpm_copy_dir(&snapshot.id);
            if saved.join(super::firmware::TPM_PERMALL).is_file() {
                if let Some(d0) = snapshot.config_backup.disks.first() {
                    let anchor = super::rbd::anchor_of(&d0.path, &snapshot.config_backup.id);
                    let to = super::firmware::tpm_state_dir(&anchor);
                    super::firmware::stop_swtpm(&anchor).await;
                    tokio::task::spawn_blocking(move || {
                        super::firmware::copy_tpm_state_verified(&saved, &to)
                    })
                    .await
                    .map_err(|e| horcrux_common::Error::System(e.to_string()))??;
                }
            }
        }

        tracing::info!("Snapshot restored: {}", snapshot_id);
        Ok(())
    }

    /// Restore a disk snapshot
    async fn restore_disk_snapshot(&self, disk_snap: &DiskSnapshot) -> Result<()> {
        match disk_snap.storage_type {
            StorageType::Zfs => {
                let dataset = disk_snap
                    .snapshot_path
                    .strip_prefix("/dev/zvol/")
                    .unwrap_or(&disk_snap.snapshot_path);
                let snapshot_path = format!("{}@{}", dataset, disk_snap.snapshot_name);

                let _ = snapshot_path;
                super::hx::call(horcrux_helper::proto::Op::ZfsRollback {
                    dataset: super::hx::zfs(dataset)?,
                    snap: super::hx::snap(&disk_snap.snapshot_name)?,
                    destroy_newer: true,
                })
                .await?;
            }
            StorageType::Lvm => {
                // LVM restore requires merge operation
                let vg_name = disk_snap.snapshot_path.split('/').nth(2).unwrap_or("vg");
                super::hx::call(horcrux_helper::proto::Op::LvMerge {
                    vg: super::hx::vg(vg_name)?,
                    snap: super::hx::lv(&disk_snap.snapshot_name)?,
                })
                .await?;
            }
            StorageType::Qcow2 => {
                qemu_img_snapshot("-a", &disk_snap.snapshot_name, &disk_snap.snapshot_path).await?;
            }
            StorageType::Btrfs => {
                restore_btrfs_snapshot(&disk_snap.snapshot_path, &disk_snap.snapshot_name).await?;
            }
            StorageType::Ceph => {
                super::rbd::snap_rollback(
                    &rbd_uri(&disk_snap.snapshot_path),
                    &disk_snap.snapshot_name,
                )
                .await?;
            }
        }

        Ok(())
    }

    /// Build snapshot tree for visualization
    pub fn build_snapshot_tree(&self, vm_id: &str) -> Vec<SnapshotTreeNode> {
        let snapshots = self.list_snapshots(vm_id);

        if snapshots.is_empty() {
            return Vec::new();
        }

        // Build tree structure from parent relationships
        self.build_tree_recursive(&snapshots, None)
    }

    /// Recursively build snapshot tree from parent-child relationships
    fn build_tree_recursive(
        &self,
        all_snapshots: &[VmSnapshot],
        parent_id: Option<&str>,
    ) -> Vec<SnapshotTreeNode> {
        all_snapshots
            .iter()
            .filter(|s| s.parent_snapshot.as_deref() == parent_id)
            .map(|snapshot| {
                // Recursively build children
                let children = self.build_tree_recursive(all_snapshots, Some(&snapshot.id));

                SnapshotTreeNode {
                    snapshot: snapshot.clone(),
                    children,
                    is_current: self.is_current_snapshot(&snapshot.id),
                }
            })
            .collect()
    }

    /// Check if a snapshot is the currently active one
    fn is_current_snapshot(&self, snapshot_id: &str) -> bool {
        // In a real implementation, this would check which snapshot
        // the VM is currently running from. For now, check if it's
        // the most recent snapshot without children.
        if self.snapshots.contains_key(snapshot_id) {
            // A snapshot is "current" if no other snapshots have it as parent
            !self
                .snapshots
                .values()
                .any(|s| s.parent_snapshot.as_deref() == Some(snapshot_id))
        } else {
            false
        }
    }

    // Helper methods

    fn detect_storage_type(&self, disk_path: &str) -> Result<StorageType> {
        if disk_path.starts_with("/dev/zvol/") {
            Ok(StorageType::Zfs)
        } else if disk_path.starts_with("/dev/") && disk_path.contains("/lv") {
            Ok(StorageType::Lvm)
        } else if disk_path.ends_with(".qcow2") {
            Ok(StorageType::Qcow2)
        } else if disk_path.contains("btrfs") {
            Ok(StorageType::Btrfs)
        } else if disk_path.contains("rbd") {
            Ok(StorageType::Ceph)
        } else {
            Err(horcrux_common::Error::System(format!(
                "Cannot detect storage type for: {}",
                disk_path
            )))
        }
    }

    async fn get_disk_size(&self, disk_path: &str) -> Result<u64> {
        let metadata = fs::metadata(disk_path).await?;
        Ok(metadata.len())
    }

    async fn save_snapshot_metadata(&self, snapshot: &VmSnapshot) -> Result<()> {
        fs::create_dir_all(&self.snapshot_dir).await?;

        let metadata_file = format!("{}/{}.json", self.snapshot_dir, snapshot.id);
        let json = serde_json::to_string_pretty(snapshot).map_err(|e| {
            horcrux_common::Error::System(format!("Failed to serialize snapshot: {}", e))
        })?;

        fs::write(&metadata_file, json).await?;
        Ok(())
    }

    /// Load snapshots from disk on startup
    pub async fn load_snapshots(&mut self) -> Result<()> {
        if !fs::try_exists(&self.snapshot_dir).await.unwrap_or(false) {
            fs::create_dir_all(&self.snapshot_dir).await?;
            return Ok(());
        }

        let mut entries = fs::read_dir(&self.snapshot_dir).await?;

        while let Some(entry) = entries.next_entry().await? {
            let path = entry.path();
            if path.extension().and_then(|s| s.to_str()) == Some("json") {
                if let Ok(content) = fs::read_to_string(&path).await {
                    if let Ok(snapshot) = serde_json::from_str::<VmSnapshot>(&content) {
                        self.snapshots.insert(snapshot.id.clone(), snapshot);
                    }
                }
            }
        }

        tracing::info!("Loaded {} snapshots from disk", self.snapshots.len());
        Ok(())
    }
}

/// Snapshot names end up on QEMU/HMP command lines and in qcow2 headers:
/// letters, digits, '-', '_' and '.', 1-64 characters, not starting with '-'.
pub fn validate_snapshot_name(name: &str) -> Result<()> {
    let ok = !name.is_empty()
        && name.len() <= 64
        && !name.starts_with('-')
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
    if ok {
        Ok(())
    } else {
        Err(horcrux_common::Error::Validation(format!(
            "invalid snapshot name {name:?}: use 1-64 letters, digits, '-', '_' or '.'"
        )))
    }
}

/// `rbd:pool/image` for a stored snapshot path (`pool/image` or already with the prefix).
fn rbd_uri(path: &str) -> String {
    if path.starts_with("rbd:") {
        path.to_string()
    } else {
        format!("rbd:{path}")
    }
}

/// Copy-on-write space given to an LVM snapshot: 10 GiB.
const LVM_SNAPSHOT_BYTES: u64 = 10 << 30;

/// The helper operation that snapshots the LV at `lv_path` (`/dev/<vg>/<lv>`).
fn lvm_snapshot_op(lv_path: &str, snapshot_name: &str) -> Result<horcrux_helper::proto::Op> {
    let (vg, origin) = lv_of(lv_path)?;
    Ok(horcrux_helper::proto::Op::LvSnapshot {
        vg: super::hx::vg(&vg)?,
        origin: super::hx::lv(&origin)?,
        name: super::hx::lv(snapshot_name)?,
        size_bytes: LVM_SNAPSHOT_BYTES,
    })
}

/// `vg` and `lv` of `/dev/<vg>/<lv>`.
fn lv_of(path: &str) -> Result<(String, String)> {
    let p: Vec<&str> = path.split('/').collect();
    if p.len() >= 4 && p[1] == "dev" {
        Ok((p[2].to_string(), p[3].to_string()))
    } else {
        Err(horcrux_common::Error::InvalidConfig(format!(
            "{path} is not an LVM path"
        )))
    }
}

#[cfg(test)]
fn ceph_snapshot_spec(path: &str, snapshot: &str) -> String {
    format!("{}@{}", path.strip_prefix("rbd:").unwrap_or(path), snapshot)
}

/// Roll a Btrfs subvolume back to its read-only snapshot
/// `<subvol>.snap_<name>`: the current subvolume is moved aside, a writable
/// snapshot of the saved one takes its place, and only then is the old one
/// deleted. If the new snapshot can't be made, the old subvolume is moved
/// back, so a failed rollback never leaves the VM without a disk.
async fn restore_btrfs_snapshot(subvol: &str, name: &str) -> Result<()> {
    let saved = format!("{subvol}.snap_{name}");
    let aside = format!("{subvol}.pre-rollback");
    tokio::fs::rename(subvol, &aside).await.map_err(|e| {
        horcrux_common::Error::System(format!(
            "Failed to roll back Btrfs snapshot: move {subvol} aside: {e}"
        ))
    })?;
    if let Err(e) = super::hx::call(horcrux_helper::proto::Op::BtrfsSnapshot {
        source: super::hx::abs(&saved)?,
        dest: super::hx::abs(subvol)?,
        readonly: false,
    })
    .await
    {
        let _ = tokio::fs::rename(&aside, subvol).await;
        return Err(e);
    }
    super::hx::call(horcrux_helper::proto::Op::BtrfsSubvolDelete {
        path: super::hx::abs(&aside)?,
    })
    .await
    .map(|_| ())
}

/// `qemu-img snapshot <op> <name> <image>` (op = -c create, -a apply,
/// -d delete); a failure is an error, never silently ignored.
async fn qemu_img_snapshot(op: &str, name: &str, image: &str) -> Result<()> {
    super::hx::call(horcrux_helper::proto::Op::ImageSnapshot {
        path: super::hx::abs(image)?,
        snap: super::hx::snap(name)?,
        apply: op == "-a",
        delete: op == "-d",
    })
    .await
    .map(|_| ())
}

/// Run one QMP command on a VM's QMP socket and return its `return`
/// value. Asynchronous events QEMU interleaves (STOP, RESUME, ...) are
/// skipped; a QMP error is returned as an error.
pub async fn qmp_exec(
    sock: &std::path::Path,
    command: &str,
    arguments: Option<serde_json::Value>,
) -> Result<serde_json::Value> {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let fut = async {
        let stream = tokio::net::UnixStream::connect(sock).await.map_err(|e| {
            horcrux_common::Error::System(format!("QMP connect {}: {e}", sock.display()))
        })?;
        let (rd, mut wr) = stream.into_split();
        let mut rd = BufReader::new(rd);
        let mut line = String::new();
        rd.read_line(&mut line).await?; // greeting
        for (i, cmd) in [
            serde_json::json!({"execute": "qmp_capabilities"}),
            match &arguments {
                Some(a) => serde_json::json!({"execute": command, "arguments": a}),
                None => serde_json::json!({"execute": command}),
            },
        ]
        .into_iter()
        .enumerate()
        {
            wr.write_all(format!("{cmd}\n").as_bytes()).await?;
            loop {
                line.clear();
                if rd.read_line(&mut line).await? == 0 {
                    return Err(horcrux_common::Error::System(
                        "QMP connection closed".to_string(),
                    ));
                }
                let v: serde_json::Value = match serde_json::from_str(&line) {
                    Ok(v) => v,
                    Err(_) => continue,
                };
                if let Some(err) = v.get("error") {
                    return Err(horcrux_common::Error::System(format!(
                        "QMP {command}: {}",
                        err["desc"].as_str().unwrap_or("error")
                    )));
                }
                if let Some(r) = v.get("return") {
                    if i == 1 {
                        return Ok(r.clone());
                    }
                    break;
                }
            }
        }
        Err(horcrux_common::Error::System(format!(
            "QMP {command}: no reply"
        )))
    };
    tokio::time::timeout(std::time::Duration::from_secs(600), fut)
        .await
        .map_err(|_| horcrux_common::Error::System(format!("QMP {command}: timed out")))?
}

/// What a qcow2 internal snapshot holds on its own as `qemu-img info`
/// reports it: its saved VM state (`vm-state-size`), 0 for a disk-only
/// snapshot or when the image can't be read.
async fn qcow2_snapshot_state_size(path: &str, name: &str) -> u64 {
    match super::hx::image_info(std::path::Path::new(path)).await {
        Ok(v) => snapshot_state_size(&v, name),
        Err(_) => 0,
    }
}

/// `vm-state-size` of snapshot `name` in a `qemu-img info --output=json`.
fn snapshot_state_size(info: &serde_json::Value, name: &str) -> u64 {
    info["snapshots"]
        .as_array()
        .and_then(|a| a.iter().find(|s| s["name"] == name))
        .and_then(|s| s["vm-state-size"].as_u64())
        .unwrap_or(0)
}

/// Run an HMP command through QMP. HMP reports failures as text in the
/// return value (e.g. "Error: ..."), so any output is treated as an error
/// for the commands used here (savevm/loadvm/delvm print nothing on success).
async fn hmp(sock: &std::path::Path, command_line: &str) -> Result<()> {
    let out = qmp_exec(
        sock,
        "human-monitor-command",
        Some(serde_json::json!({"command-line": command_line})),
    )
    .await?;
    let text = out.as_str().unwrap_or_default().trim();
    if !text.is_empty() {
        return Err(horcrux_common::Error::System(format!(
            "{command_line}: {text}"
        )));
    }
    Ok(())
}

/// The QEMU block device (drive id) backed by image `path`.
pub async fn block_device_for(sock: &std::path::Path, path: &str) -> Result<String> {
    let blocks = qmp_exec(sock, "query-block", None).await?;
    blocks
        .as_array()
        .into_iter()
        .flatten()
        .find(|b| b["inserted"]["file"].as_str() == Some(path))
        .and_then(|b| b["device"].as_str().map(str::to_string))
        .ok_or_else(|| {
            horcrux_common::Error::System(format!("no QEMU block device backed by {path}"))
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use horcrux_common::VmArchitecture;
    use horcrux_common::VmStatus;

    #[test]
    fn qemu_img_info_output_counts_only_when_qemu_img_succeeded() {
        // a failed `qemu-img info` reaches here as an Err and counts as 0 (qcow2_snapshot_state_size); the JSON of a good one is read by name
        let info = serde_json::json!({"snapshots": [{"name": "s", "vm-state-size": 4096}]});
        assert_eq!(snapshot_state_size(&info, "s"), 4096);
        assert_eq!(snapshot_state_size(&info, "other"), 0);
        assert_eq!(snapshot_state_size(&serde_json::json!({}), "s"), 0);
    }

    #[test]
    fn a_snapshot_reports_its_own_vm_state_size_not_the_image_size() {
        let info = serde_json::json!({
            "virtual-size": 10737418240u64, "actual-size": 718274560u64,
            "snapshots": [
                {"id": "1", "name": "disk-only", "vm-state-size": 0},
                {"id": "2", "name": "qa-snap1", "vm-state-size": 141557760u64}
            ]
        });
        assert_eq!(snapshot_state_size(&info, "qa-snap1"), 141557760);
        assert_eq!(snapshot_state_size(&info, "disk-only"), 0);
        assert_eq!(snapshot_state_size(&info, "missing"), 0);
        assert_eq!(snapshot_state_size(&serde_json::json!({}), "x"), 0);
    }

    fn create_test_vm_config() -> VmConfig {
        VmConfig {
            id: "test-vm-100".to_string(),
            name: "test-vm".to_string(),
            hypervisor: horcrux_common::VmHypervisor::Qemu,
            memory: 2048,
            cpus: 2,
            disk_size: 20 * 1024 * 1024 * 1024,
            status: VmStatus::Running,
            architecture: VmArchitecture::X86_64,
            disks: vec![],
            display: Default::default(),
            hardware: Default::default(),
        }
    }

    #[test]
    fn test_snapshot_manager_new() {
        let manager = VmSnapshotManager::new("/tmp/snapshots".to_string());
        assert_eq!(manager.snapshot_dir, "/tmp/snapshots");
        assert_eq!(manager.snapshots.len(), 0);
    }

    #[test]
    fn ceph_snapshot_spec_accepts_qemu_and_cli_paths() {
        assert_eq!(
            ceph_snapshot_spec("rbd:pool/image", "snap"),
            "pool/image@snap"
        );
        assert_eq!(ceph_snapshot_spec("pool/image", "snap"), "pool/image@snap");
    }

    #[test]
    fn test_detect_storage_type() {
        let manager = VmSnapshotManager::new("/tmp/snapshots".to_string());

        assert_eq!(
            manager
                .detect_storage_type("/dev/zvol/tank/vm-100-disk-0")
                .unwrap(),
            StorageType::Zfs
        );

        assert_eq!(
            manager.detect_storage_type("/dev/vg0/lv-vm-100").unwrap(),
            StorageType::Lvm
        );

        assert_eq!(
            manager
                .detect_storage_type("/var/lib/vz/images/100/vm-100-disk-0.qcow2")
                .unwrap(),
            StorageType::Qcow2
        );

        assert_eq!(
            manager
                .detect_storage_type("/mnt/btrfs/vm-100-disk-0")
                .unwrap(),
            StorageType::Btrfs
        );

        assert_eq!(
            manager.detect_storage_type("/dev/rbd0").unwrap(),
            StorageType::Ceph
        );
    }

    #[test]
    fn test_detect_storage_type_invalid() {
        let manager = VmSnapshotManager::new("/tmp/snapshots".to_string());
        let result = manager.detect_storage_type("");
        assert!(result.is_err());
    }

    #[test]
    fn test_list_snapshots_empty() {
        let manager = VmSnapshotManager::new("/tmp/snapshots".to_string());
        let snapshots = manager.list_snapshots("vm-100");
        assert_eq!(snapshots.len(), 0);
    }

    #[test]
    fn test_get_snapshot_not_found() {
        let manager = VmSnapshotManager::new("/tmp/snapshots".to_string());
        let result = manager.get_snapshot("non-existent");
        assert!(result.is_none());
    }

    #[test]
    fn test_vm_snapshot_state_equality() {
        assert_eq!(VmSnapshotState::Running, VmSnapshotState::Running);
        assert_eq!(VmSnapshotState::Stopped, VmSnapshotState::Stopped);
        assert_eq!(VmSnapshotState::Paused, VmSnapshotState::Paused);
        assert_ne!(VmSnapshotState::Running, VmSnapshotState::Stopped);
    }

    #[test]
    fn test_storage_type_equality() {
        assert_eq!(StorageType::Zfs, StorageType::Zfs);
        assert_eq!(StorageType::Lvm, StorageType::Lvm);
        assert_eq!(StorageType::Qcow2, StorageType::Qcow2);
        assert_eq!(StorageType::Btrfs, StorageType::Btrfs);
        assert_eq!(StorageType::Ceph, StorageType::Ceph);
        assert_ne!(StorageType::Zfs, StorageType::Lvm);
    }

    #[tokio::test]
    async fn test_create_snapshot_stopped_vm() {
        let mut manager = VmSnapshotManager::new("/tmp/test-snapshots".to_string());
        let mut vm_config = create_test_vm_config();
        vm_config.status = VmStatus::Stopped;

        let result = manager
            .create_snapshot(
                &vm_config,
                "test-snapshot".to_string(),
                Some("Test description".to_string()),
                false,
            )
            .await;

        assert!(result.is_ok());
        let snapshot = result.unwrap();
        assert_eq!(snapshot.vm_id, "test-vm-100");
        assert_eq!(snapshot.name, "test-snapshot");
        assert_eq!(snapshot.description, Some("Test description".to_string()));
        assert_eq!(snapshot.vm_state, VmSnapshotState::Stopped);
        assert!(snapshot.memory_snapshot.is_none());
    }

    /// Mutation run 66620 (2026-12-29): `replace != with ==` in the qcow2 guard of
    /// `create_live_snapshot` was MISSED. A non-qcow2 disk must be refused with
    /// a Conflict before anything is sent to the VM; a qcow2 disk must pass the
    /// guard (it then fails later, here because no QMP socket exists, never as
    /// a Conflict about the disk type).
    #[tokio::test]
    async fn live_snapshot_refuses_a_non_qcow2_disk_and_accepts_a_qcow2_one() {
        let manager = VmSnapshotManager::new("/tmp/test-snapshots".to_string());
        let mut vm = create_test_vm_config();
        vm.disks = vec![horcrux_common::VmDisk {
            path: "/dev/zvol/tank/vm-100-disk-0".to_string(),
            ..Default::default()
        }];
        let err = manager
            .create_live_snapshot(&vm, "s", true)
            .await
            .unwrap_err();
        assert!(
            matches!(&err, horcrux_common::Error::Conflict(m) if m.contains("live snapshots need qcow2")),
            "a zvol disk must be refused as a Conflict, got {err:?}"
        );

        vm.disks[0].path = "/tmp/horcrux-no-such-dir/vm-100.qcow2".to_string();
        let err = manager
            .create_live_snapshot(&vm, "s", true)
            .await
            .unwrap_err();
        assert!(
            !matches!(&err, horcrux_common::Error::Conflict(m) if m.contains("live snapshots need qcow2")),
            "a qcow2 disk must pass the storage-type guard, got {err:?}"
        );
    }

    /// cargo-mutants run 66620 (vm-snapshot shard 1): `get_disk_size` replaced by
    /// `Ok(0)` / `Ok(1)` was not noticed. The size must be the real file length.
    #[tokio::test]
    async fn get_disk_size_is_the_real_file_length() {
        let dir = tempfile::tempdir().unwrap();
        let disk = dir.path().join("vm-100.qcow2");
        std::fs::write(&disk, vec![0u8; 3000]).unwrap();
        let manager = VmSnapshotManager::new(dir.path().to_str().unwrap().to_string());
        assert_eq!(
            manager.get_disk_size(disk.to_str().unwrap()).await.unwrap(),
            3000
        );
        assert!(manager
            .get_disk_size(dir.path().join("missing").to_str().unwrap())
            .await
            .is_err());
    }

    #[tokio::test]
    async fn status_running_without_a_qemu_process_is_snapshotted_offline() {
        // The stored status said running, but no QEMU process exists for
        // the VM (e.g. it crashed): the snapshot is taken offline instead
        // of trying to pause a VM that isn't there.
        let mut manager = VmSnapshotManager::new("/tmp/test-snapshots".to_string());
        let vm_config = create_test_vm_config();

        let snapshot = manager
            .create_snapshot(&vm_config, "live-snapshot".to_string(), None, false)
            .await
            .unwrap();
        assert_eq!(snapshot.vm_state, VmSnapshotState::Stopped);
        assert!(snapshot.memory_snapshot.is_none());
    }

    #[test]
    fn snapshot_names_are_validated() {
        for ok in ["s1", "before-upgrade", "daily_2026.10.17", &"a".repeat(64)] {
            assert!(validate_snapshot_name(ok).is_ok(), "{ok}");
        }
        for bad in ["", "-x", "a b", "x;quit", "a/b", &"a".repeat(65)] {
            assert!(validate_snapshot_name(bad).is_err(), "{bad:?}");
        }
    }

    #[tokio::test]
    async fn invalid_snapshot_name_is_refused_before_touching_disks() {
        let mut manager = VmSnapshotManager::new("/tmp/test-snapshots".to_string());
        let vm_config = create_test_vm_config();
        let err = manager
            .create_snapshot(&vm_config, "x; quit".to_string(), None, false)
            .await
            .unwrap_err();
        assert!(
            matches!(err, horcrux_common::Error::Validation(_)),
            "{err:?}"
        );
    }

    #[tokio::test]
    async fn test_list_snapshots_filters_by_vm() {
        let mut manager = VmSnapshotManager::new("/tmp/test-snapshots".to_string());

        let mut vm_config1 = create_test_vm_config();
        vm_config1.id = "vm-100".to_string();
        vm_config1.status = VmStatus::Stopped;

        let mut vm_config2 = create_test_vm_config();
        vm_config2.id = "vm-200".to_string();
        vm_config2.status = VmStatus::Stopped;

        // Create snapshots for different VMs
        let _ = manager
            .create_snapshot(&vm_config1, "snap1".to_string(), None, false)
            .await;
        let _ = manager
            .create_snapshot(&vm_config1, "snap2".to_string(), None, false)
            .await;
        let _ = manager
            .create_snapshot(&vm_config2, "snap3".to_string(), None, false)
            .await;

        let vm100_snapshots = manager.list_snapshots("vm-100");
        let vm200_snapshots = manager.list_snapshots("vm-200");

        assert_eq!(vm100_snapshots.len(), 2);
        assert_eq!(vm200_snapshots.len(), 1);
    }

    #[tokio::test]
    async fn test_delete_snapshot() {
        let mut manager = VmSnapshotManager::new("/tmp/test-snapshots".to_string());
        let mut vm_config = create_test_vm_config();
        vm_config.status = VmStatus::Stopped;

        let snapshot = manager
            .create_snapshot(&vm_config, "delete-test".to_string(), None, false)
            .await
            .unwrap();

        let snapshot_id = snapshot.id.clone();

        // Verify snapshot exists
        assert!(manager.get_snapshot(&snapshot_id).is_some());

        // Delete snapshot
        let result = manager.delete_snapshot(&snapshot_id).await;
        assert!(result.is_ok());

        // Verify snapshot is gone
        assert!(manager.get_snapshot(&snapshot_id).is_none());
    }

    #[tokio::test]
    async fn test_delete_nonexistent_snapshot() {
        let mut manager = VmSnapshotManager::new("/tmp/test-snapshots".to_string());
        let result = manager.delete_snapshot("non-existent-id").await;
        assert!(result.is_err());
    }

    #[test]
    fn test_snapshot_tree_node_structure() {
        let vm_config = create_test_vm_config();
        let snapshot = VmSnapshot {
            id: "snap-1".to_string(),
            vm_id: "vm-100".to_string(),
            name: "root-snapshot".to_string(),
            description: None,
            created_at: 1234567890,
            parent_snapshot: None,
            vm_state: VmSnapshotState::Stopped,
            disk_snapshots: vec![],
            memory_snapshot: None,
            config_backup: vm_config,
            memory_included: false,
            vm_state_bytes: 0,
            settings_saved: true,
        };

        let tree_node = SnapshotTreeNode {
            snapshot: snapshot.clone(),
            children: vec![],
            is_current: true,
        };

        assert_eq!(tree_node.snapshot.id, "snap-1");
        assert_eq!(tree_node.children.len(), 0);
        assert!(tree_node.is_current);
    }

    #[test]
    fn test_disk_snapshot_structure() {
        let disk_snapshot = DiskSnapshot {
            disk_id: "disk-0".to_string(),
            storage_type: StorageType::Qcow2,
            snapshot_name: "snap-001".to_string(),
            snapshot_path: "/var/lib/vz/images/100/snap-001.qcow2".to_string(),
            size_bytes: 1073741824, // 1GB
        };

        assert_eq!(disk_snapshot.disk_id, "disk-0");
        assert_eq!(disk_snapshot.storage_type, StorageType::Qcow2);
        assert_eq!(disk_snapshot.size_bytes, 1073741824);
    }

    #[tokio::test]
    async fn test_snapshot_metadata_persistence() {
        use tokio::fs;

        let test_dir = "/tmp/test-snapshot-metadata";
        let mut manager = VmSnapshotManager::new(test_dir.to_string());
        let mut vm_config = create_test_vm_config();
        vm_config.status = VmStatus::Stopped;

        // Create snapshot
        let snapshot = manager
            .create_snapshot(
                &vm_config,
                "persist-test".to_string(),
                Some("Testing persistence".to_string()),
                false,
            )
            .await
            .unwrap();

        let snapshot_id = snapshot.id.clone();

        // Verify metadata file exists
        let metadata_file = format!("{}/{}.json", test_dir, snapshot_id);
        assert!(fs::try_exists(&metadata_file).await.unwrap_or(false));

        // Clean up
        let _ = fs::remove_dir_all(test_dir).await;
    }
    fn sh(prog: &str, args: &[&str]) -> String {
        let out = std::process::Command::new(prog)
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{prog} {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).to_string()
    }

    /// The byte pattern at offset 0 of a qcow2 image (via qemu-io).
    fn pattern_at_0(img: &str, byte: u8) -> bool {
        std::process::Command::new("qemu-io")
            .args(["-f", "qcow2", "-c", &format!("read -P {byte} 0 64k"), img])
            .output()
            .map(|o| {
                o.status.success()
                    && !String::from_utf8_lossy(&o.stdout).contains("Pattern verification failed")
            })
            .unwrap_or(false)
    }

    /// Offline (stopped VM) qcow2 snapshots for real: internal snapshots in
    /// the image, rollback restores the data, delete removes it from the
    /// image, the parent chain / current marker, and metadata reload.
    #[tokio::test]
    async fn qcow2_snapshot_rollback_delete_and_reload_for_real() {
        let dir = std::env::temp_dir().join(format!("hx-snap-real-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let img = dir.join("real-vm.qcow2");
        let img_s = img.to_string_lossy().to_string();
        sh("qemu-img", &["create", "-q", "-f", "qcow2", &img_s, "16M"]);
        sh(
            "qemu-io",
            &["-f", "qcow2", "-c", "write -P 0x11 0 64k", &img_s],
        );
        assert!(pattern_at_0(&img_s, 0x11));

        let meta = dir.join("meta").to_string_lossy().to_string();
        let mut m = VmSnapshotManager::new(meta.clone());
        let mut vm = create_test_vm_config();
        vm.id = format!("snap-real-{}", std::process::id());
        vm.status = VmStatus::Stopped;
        vm.disks = vec![horcrux_common::VmDisk {
            path: img_s.clone(),
            size_gb: 1,
            disk_type: "virtio".into(),
            cache: "none".into(),
            ..Default::default()
        }];

        let s1 = m
            .create_snapshot(&vm, "s1".into(), None, false)
            .await
            .unwrap();
        assert_eq!(s1.vm_state, VmSnapshotState::Stopped);
        assert_eq!(s1.parent_snapshot, None);
        assert_eq!(s1.disk_snapshots.len(), 1);
        let ds = &s1.disk_snapshots[0];
        assert_eq!(ds.storage_type, StorageType::Qcow2);
        // a disk-only snapshot holds no VM state of its own (not the
        // whole image file size)
        assert_eq!(ds.size_bytes, 0);
        assert!(!s1.memory_included);
        assert_eq!(s1.vm_state_bytes, 0);
        let list = sh("qemu-img", &["snapshot", "-l", &img_s]);
        assert!(list.contains(&ds.snapshot_name), "{list}");

        // Change the disk, take s2 (child of s1), then roll back to s1.
        sh(
            "qemu-io",
            &["-f", "qcow2", "-c", "write -P 0x22 0 64k", &img_s],
        );
        let s2 = m
            .create_snapshot(&vm, "s2".into(), None, false)
            .await
            .unwrap();
        assert_eq!(s2.parent_snapshot.as_deref(), Some(s1.id.as_str()));
        assert!(!m.is_current_snapshot(&s1.id), "s1 has a child");
        assert!(m.is_current_snapshot(&s2.id), "s2 is the head");
        assert!(!m.is_current_snapshot("no-such-snapshot"));
        let tree = m.build_snapshot_tree(&vm.id);
        assert_eq!(tree.len(), 1, "one root");
        assert_eq!(tree[0].snapshot.id, s1.id);
        assert!(!tree[0].is_current);
        assert_eq!(tree[0].children.len(), 1);
        assert_eq!(tree[0].children[0].snapshot.id, s2.id);
        assert!(tree[0].children[0].is_current);
        assert!(m.build_snapshot_tree("other-vm").is_empty());

        m.restore_snapshot(&s1.id, false).await.unwrap();
        assert!(pattern_at_0(&img_s, 0x11), "rolled back to s1's data");
        m.restore_snapshot(&s2.id, false).await.unwrap();
        assert!(pattern_at_0(&img_s, 0x22), "forward to s2's data");
        assert!(m.restore_snapshot("no-such-snapshot", false).await.is_err());

        // Metadata reloads into a fresh manager (API restart).
        let mut again = VmSnapshotManager::new(meta.clone());
        again.load_snapshots().await.unwrap();
        assert_eq!(again.list_snapshots(&vm.id).len(), 2);
        assert_eq!(again.get_snapshot(&s2.id).unwrap().name, "s2");

        // Delete s2: gone from the image and from the manager.
        let s2_disk = s2.disk_snapshots[0].snapshot_name.clone();
        m.delete_snapshot(&s2.id).await.unwrap();
        let list = sh("qemu-img", &["snapshot", "-l", &img_s]);
        assert!(!list.contains(&s2_disk), "{list}");
        assert!(list.contains(&ds.snapshot_name), "s1 kept: {list}");
        assert!(m.get_snapshot(&s2.id).is_none());
        assert!(m.is_current_snapshot(&s1.id), "s1 is the head again");

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `qcow2_snapshot_state_size` reads a real image's snapshot table via
    /// qemu-img. Saving real VM state needs a running QEMU, so the test
    /// takes a disk-only internal snapshot and then writes a vm-state size
    /// into its qcow2 snapshot table entry (32-bit `vm_state_size` at +32
    /// and the 64-bit `vm_state_size_large` extra-data field at +40).
    #[tokio::test]
    async fn qcow2_snapshot_state_size_reads_the_image_for_real() {
        use std::io::{Read, Seek, SeekFrom, Write};
        let dir = tempfile::tempdir().unwrap();
        let img = dir.path().join("state.qcow2");
        let img_s = img.to_string_lossy().to_string();
        sh("qemu-img", &["create", "-q", "-f", "qcow2", &img_s, "16M"]);
        sh("qemu-img", &["snapshot", "-c", "with-state", &img_s]);
        assert_eq!(qcow2_snapshot_state_size(&img_s, "with-state").await, 0);

        const STATE: u64 = 0x0123_4560;
        let mut f = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&img)
            .unwrap();
        let mut hdr = [0u8; 72];
        f.read_exact(&mut hdr).unwrap();
        assert_eq!(&hdr[0..4], b"QFI\xfb");
        assert_eq!(u32::from_be_bytes(hdr[60..64].try_into().unwrap()), 1);
        let table = u64::from_be_bytes(hdr[64..72].try_into().unwrap());
        let mut entry = [0u8; 40];
        f.seek(SeekFrom::Start(table)).unwrap();
        f.read_exact(&mut entry).unwrap();
        let extra = u32::from_be_bytes(entry[36..40].try_into().unwrap());
        f.seek(SeekFrom::Start(table + 32)).unwrap();
        f.write_all(&(STATE as u32).to_be_bytes()).unwrap();
        if extra >= 8 {
            f.seek(SeekFrom::Start(table + 40)).unwrap();
            f.write_all(&STATE.to_be_bytes()).unwrap();
        }
        drop(f);

        assert_eq!(qcow2_snapshot_state_size(&img_s, "with-state").await, STATE);
        assert_eq!(
            qcow2_snapshot_state_size(&img_s, "no-such-snapshot").await,
            0
        );
        let missing = dir.path().join("missing.qcow2");
        assert_eq!(
            qcow2_snapshot_state_size(&missing.to_string_lossy(), "with-state").await,
            0
        );
    }

    // ---- storage tools: a failure is an error, never a silent success ----

    /// Each backend's snapshot of a disk that doesn't exist fails (the tool
    /// is missing on the runner or refuses the bogus target), and the
    /// failure reaches the caller.
    #[tokio::test]
    async fn backend_snapshot_failures_reach_the_caller() {
        // the savestate test points $HORCRUX_ZFS_BIN at a fake zfs
        let _g = super::super::savestate::tests::ZFS_ENV_LOCK.lock().await;
        let m = VmSnapshotManager::new("/tmp/test-snapshots".to_string());
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("no-such-subvolume");

        let err = m
            .create_zfs_snapshot("/var/lib/not-a-zvol", "s")
            .await
            .unwrap_err();
        assert!(err.to_string().contains("Invalid ZFS path"), "{err}");
        assert!(m
            .create_zfs_snapshot("/dev/zvol/hx-no-such-pool/disk", "s")
            .await
            .is_err());
        assert!(m
            .create_lvm_snapshot("/dev/hx-no-such-vg/disk", "s")
            .await
            .is_err());
        assert!(m
            .create_btrfs_snapshot(&missing.to_string_lossy(), "s")
            .await
            .is_err());
        assert!(m
            .create_ceph_snapshot("hx-no-such-pool/disk", "s")
            .await
            .is_err());
    }

    /// A Btrfs rollback that cannot happen is an error, and the VM keeps its
    /// disk: the subvolume is moved back when the new snapshot can't be made.
    #[tokio::test]
    async fn btrfs_rollback_failure_is_an_error_and_keeps_the_disk() {
        let dir = tempfile::tempdir().unwrap();

        // nothing to roll back
        let missing = dir.path().join("no-such-subvolume");
        let err = restore_btrfs_snapshot(&missing.to_string_lossy(), "s")
            .await
            .unwrap_err();
        assert!(err.to_string().contains("move"), "{err}");

        // a plain directory is no subvolume (or `btrfs` is missing): the
        // snapshot step fails and the original comes back under its name
        let subvol = dir.path().join("disk");
        std::fs::create_dir(&subvol).unwrap();
        std::fs::write(subvol.join("data"), b"live").unwrap();
        let err = restore_btrfs_snapshot(&subvol.to_string_lossy(), "s")
            .await
            .unwrap_err();
        // (the typed op's own refusal or the missing tool; either way an error)
        let _ = err;
        assert_eq!(std::fs::read(subvol.join("data")).unwrap(), b"live");
        assert!(!dir.path().join("disk.pre-rollback").exists());
    }

    // ---- QMP: a fake QEMU monitor socket ----

    type Seen = std::sync::Arc<std::sync::Mutex<Vec<serde_json::Value>>>;

    /// A fake QEMU QMP endpoint on `sock`. Per connection: greeting,
    /// `qmp_capabilities` -> `{}`, then one command, answered with
    /// `answer(command)` after an async event and a non-JSON line (which
    /// clients must skip). Every command after the handshake is recorded.
    fn fake_qmp(
        sock: &std::path::Path,
        answer: impl Fn(&serde_json::Value) -> serde_json::Value + Send + 'static,
    ) -> Seen {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        let _ = std::fs::remove_file(sock);
        let listener = tokio::net::UnixListener::bind(sock).unwrap();
        let seen: Seen = Default::default();
        let log = seen.clone();
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let (rd, mut wr) = stream.into_split();
                let mut rd = BufReader::new(rd);
                let mut line = String::new();
                let _ = wr
                    .write_all(b"{\"QMP\": {\"version\": {}, \"capabilities\": []}}\n")
                    .await;
                if rd.read_line(&mut line).await.unwrap_or(0) == 0 {
                    continue;
                }
                let _ = wr.write_all(b"{\"return\": {}}\n").await;
                line.clear();
                if rd.read_line(&mut line).await.unwrap_or(0) == 0 {
                    continue;
                }
                let cmd: serde_json::Value = serde_json::from_str(&line).unwrap();
                log.lock().unwrap().push(cmd.clone());
                let reply = format!(
                    "{{\"event\": \"STOP\", \"timestamp\": {{}}}}\nnot json\n{}\n",
                    answer(&cmd)
                );
                let _ = wr.write_all(reply.as_bytes()).await;
            }
        });
        seen
    }

    fn commands(seen: &Seen) -> Vec<serde_json::Value> {
        seen.lock().unwrap().clone()
    }

    #[tokio::test]
    async fn qmp_exec_returns_the_commands_own_reply() {
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("vm.qmp.sock");
        let seen = fake_qmp(
            &sock,
            |cmd| serde_json::json!({"return": {"ran": cmd["execute"], "args": cmd["arguments"]}}),
        );

        let r = qmp_exec(&sock, "query-status", Some(serde_json::json!({"x": 1})))
            .await
            .unwrap();
        assert_eq!(
            r,
            serde_json::json!({"ran": "query-status", "args": {"x": 1}})
        );
        let r = qmp_exec(&sock, "stop", None).await.unwrap();
        assert_eq!(r, serde_json::json!({"ran": "stop", "args": null}));

        let sent = commands(&seen);
        assert_eq!(sent.len(), 2);
        assert_eq!(
            sent[0],
            serde_json::json!({"execute": "query-status", "arguments": {"x": 1}})
        );
        assert_eq!(sent[1], serde_json::json!({"execute": "stop"}));
    }

    #[tokio::test]
    async fn qmp_errors_and_a_missing_socket_are_errors() {
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("vm.qmp.sock");
        fake_qmp(
            &sock,
            |_| serde_json::json!({"error": {"class": "GenericError", "desc": "device is locked"}}),
        );
        let err = qmp_exec(&sock, "cont", None).await.unwrap_err().to_string();
        assert!(err.contains("QMP cont: device is locked"), "{err}");

        let err = qmp_exec(&dir.path().join("absent.sock"), "cont", None)
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("QMP connect"), "{err}");
    }

    #[tokio::test]
    async fn hmp_output_is_a_failure() {
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("vm.qmp.sock");
        let seen = fake_qmp(&sock, |cmd| {
            if cmd["arguments"]["command-line"] == "savevm good" {
                serde_json::json!({"return": ""})
            } else {
                serde_json::json!({"return": "Error: No block device can accept snapshots\r\n"})
            }
        });
        hmp(&sock, "savevm good").await.unwrap();
        let err = hmp(&sock, "savevm bad").await.unwrap_err().to_string();
        assert!(
            err.contains("savevm bad: Error: No block device can accept snapshots"),
            "{err}"
        );
        assert_eq!(
            commands(&seen)[0],
            serde_json::json!({"execute": "human-monitor-command",
                               "arguments": {"command-line": "savevm good"}})
        );
    }

    fn query_block(disk: &str) -> serde_json::Value {
        serde_json::json!({"return": [
            {"device": "ide1-cd0", "inserted": {"file": "/isos/install.iso"}},
            {"device": "floppy0"},
            {"device": "virtio0", "inserted": {"file": disk}},
        ]})
    }

    #[tokio::test]
    async fn block_device_for_finds_the_drive_backed_by_the_path() {
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("vm.qmp.sock");
        fake_qmp(&sock, |_| query_block("/vm/a.qcow2"));
        assert_eq!(
            block_device_for(&sock, "/vm/a.qcow2").await.unwrap(),
            "virtio0"
        );
        let err = block_device_for(&sock, "/vm/b.qcow2")
            .await
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("no QEMU block device backed by /vm/b.qcow2"),
            "{err}"
        );
    }

    /// A manager that sees every VM as running, with one snapshot of a VM
    /// whose disk (and so QMP socket) lives in `dir`.
    fn live_manager(dir: &std::path::Path, state: VmSnapshotState) -> (VmSnapshotManager, String) {
        let mut m = VmSnapshotManager::new(dir.join("meta").to_string_lossy().to_string());
        m.process_running = |_| true;
        let mut vm = create_test_vm_config();
        vm.disks = vec![horcrux_common::VmDisk {
            path: dir.join("vm.qcow2").to_string_lossy().to_string(),
            size_gb: 1,
            disk_type: "virtio".into(),
            cache: "none".into(),
            ..Default::default()
        }];
        let disk_snapshots = vec![DiskSnapshot {
            disk_id: "disk-0".into(),
            storage_type: StorageType::Qcow2,
            snapshot_name: "snap_0".into(),
            snapshot_path: vm.disks[0].path.clone(),
            size_bytes: 0,
        }];
        m.snapshots.insert(
            "snap-id".into(),
            VmSnapshot {
                id: "snap-id".into(),
                vm_id: vm.id.clone(),
                name: "snap".into(),
                description: None,
                created_at: 0,
                parent_snapshot: None,
                vm_state: state,
                disk_snapshots,
                memory_snapshot: None,
                config_backup: vm.clone(),
                memory_included: false,
                vm_state_bytes: 0,
                settings_saved: true,
            },
        );
        (m, vm.disks[0].path.clone())
    }

    fn fake_vm_qmp(dir: &std::path::Path, disk: String) -> Seen {
        fake_qmp(&dir.join("vm.qmp.sock"), move |cmd| {
            match cmd["execute"].as_str().unwrap_or_default() {
                "query-block" => query_block(&disk),
                _ => serde_json::json!({"return": ""}),
            }
        })
    }

    /// Running VM, snapshot with RAM: rollback and delete go through
    /// `loadvm`/`delvm` on the VM's QMP socket.
    #[tokio::test]
    async fn live_ram_snapshot_rolls_back_and_deletes_through_qmp() {
        let dir = tempfile::tempdir().unwrap();
        let (mut m, disk) = live_manager(dir.path(), VmSnapshotState::Running);
        let seen = fake_vm_qmp(dir.path(), disk);

        m.restore_snapshot("snap-id", true).await.unwrap();
        m.delete_snapshot("snap-id").await.unwrap();
        assert!(m.get_snapshot("snap-id").is_none());

        let lines: Vec<_> = commands(&seen)
            .iter()
            .map(|c| c["arguments"]["command-line"].clone())
            .collect();
        assert_eq!(lines, ["loadvm snap", "delvm snap"]);
    }

    /// Running VM, disk-only snapshot: rollback is refused (the guest would
    /// run on disks rewritten under it) without touching QEMU; delete
    /// removes the internal snapshot from the drive backed by the disk.
    #[tokio::test]
    async fn live_disk_only_snapshot_refuses_rollback_and_deletes_per_drive() {
        let dir = tempfile::tempdir().unwrap();
        let (mut m, disk) = live_manager(dir.path(), VmSnapshotState::Paused);
        let seen = fake_vm_qmp(dir.path(), disk);

        let err = m.restore_snapshot("snap-id", false).await.unwrap_err();
        assert!(matches!(err, horcrux_common::Error::Conflict(_)), "{err:?}");
        assert!(commands(&seen).is_empty(), "rollback refused before QMP");

        m.delete_snapshot("snap-id").await.unwrap();
        assert!(m.get_snapshot("snap-id").is_none());
        assert_eq!(
            commands(&seen),
            [
                serde_json::json!({"execute": "query-block"}),
                serde_json::json!({"execute": "blockdev-snapshot-delete-internal-sync",
                                   "arguments": {"device": "virtio0", "name": "snap_0"}}),
            ]
        );
    }

    /// Only a QEMU VM with a live QEMU process is snapshotted live: an
    /// LXD/Incus VM goes the offline way even when "running".
    #[tokio::test]
    async fn only_running_qemu_vms_are_snapshotted_live() {
        let dir = tempfile::tempdir().unwrap();
        let mut m = VmSnapshotManager::new(dir.path().to_string_lossy().to_string());
        m.process_running = |_| true;
        let mut vm = create_test_vm_config();
        vm.hypervisor = horcrux_common::VmHypervisor::Lxd;
        let snap = m
            .create_snapshot(&vm, "offline".into(), None, false)
            .await
            .unwrap();
        assert_eq!(snap.vm_state, VmSnapshotState::Stopped);

        // The same VM on QEMU takes the live path (which needs a disk for
        // its QMP socket, so this disk-less VM is refused).
        vm.hypervisor = horcrux_common::VmHypervisor::Qemu;
        let err = m
            .create_snapshot(&vm, "live".into(), None, false)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("has no disk"), "{err}");
    }

    /// `all_snapshots` returns every snapshot of every VM (quota counting
    /// relies on it), not an empty list.
    #[tokio::test]
    async fn all_snapshots_lists_every_vm_snapshots() {
        let dir = tempfile::tempdir().unwrap();
        let mut m = VmSnapshotManager::new(dir.path().to_string_lossy().to_string());
        assert!(m.all_snapshots().is_empty());
        let mut a = create_test_vm_config();
        a.id = "all-snap-a".into();
        a.status = VmStatus::Stopped;
        let mut b = create_test_vm_config();
        b.id = "all-snap-b".into();
        b.status = VmStatus::Stopped;
        let s1 = m
            .create_snapshot(&a, "one".into(), None, false)
            .await
            .unwrap();
        let s2 = m
            .create_snapshot(&a, "two".into(), None, false)
            .await
            .unwrap();
        let s3 = m
            .create_snapshot(&b, "three".into(), None, false)
            .await
            .unwrap();
        let mut got: Vec<String> = m.all_snapshots().into_iter().map(|s| s.id).collect();
        got.sort();
        let mut want = vec![s1.id, s2.id, s3.id];
        want.sort();
        assert_eq!(got, want);
    }

    /// A disk-only snapshot of a TPM VM carries the TPM state into
    /// `<snapshot_dir>/<snapshot id>.tpm` (verified copy); a VM without a
    /// TPM gets no TPM copy even when a stray state directory sits next to
    /// its disk.
    #[tokio::test]
    async fn disk_only_snapshot_copies_tpm_state_only_for_a_tpm_vm() {
        let dir = tempfile::tempdir().unwrap();
        let img = dir.path().join("tpm-vm.qcow2");
        let img_s = img.to_string_lossy().to_string();
        sh("qemu-img", &["create", "-q", "-f", "qcow2", &img_s, "16M"]);
        let state = super::super::firmware::tpm_state_dir(&img);
        std::fs::create_dir_all(&state).unwrap();
        let mut blob = vec![0u8; 64];
        blob[0] = 2;
        blob[6..10].copy_from_slice(&64u32.to_be_bytes());
        for (i, x) in blob.iter_mut().enumerate().skip(10) {
            *x = i as u8;
        }
        std::fs::write(state.join(super::super::firmware::TPM_PERMALL), &blob).unwrap();

        let meta = dir.path().join("meta").to_string_lossy().to_string();
        let mut m = VmSnapshotManager::new(meta.clone());
        let mut vm = create_test_vm_config();
        vm.id = format!("snap-tpm-{}", std::process::id());
        vm.status = VmStatus::Stopped;
        vm.disks = vec![horcrux_common::VmDisk {
            path: img_s.clone(),
            size_gb: 1,
            disk_type: "virtio".into(),
            cache: "none".into(),
            ..Default::default()
        }];

        // TPM VM: the state is copied to <snapshot_dir>/<id>.tpm.
        vm.hardware.tpm = true;
        let s = m
            .create_snapshot(&vm, "with-tpm".into(), None, false)
            .await
            .unwrap();
        assert_eq!(s.vm_state, VmSnapshotState::Stopped);
        let want = std::path::PathBuf::from(&meta).join(format!("{}.tpm", s.id));
        assert_eq!(m.tpm_copy_dir(&s.id), want);
        assert_eq!(
            std::fs::read(want.join(super::super::firmware::TPM_PERMALL)).unwrap(),
            blob
        );

        // No TPM: nothing is copied for that snapshot.
        vm.hardware.tpm = false;
        let s2 = m
            .create_snapshot(&vm, "no-tpm".into(), None, false)
            .await
            .unwrap();
        assert!(
            !m.tpm_copy_dir(&s2.id).exists(),
            "a VM without a TPM must not get a TPM copy"
        );
    }

    #[test]
    fn an_rbd_path_gets_the_rbd_prefix_once() {
        assert_eq!(rbd_uri("rbd/vm-100-disk-0"), "rbd:rbd/vm-100-disk-0");
        assert_eq!(rbd_uri("rbd:rbd/vm-100-disk-0"), "rbd:rbd/vm-100-disk-0");
        assert_eq!(rbd_uri("rbd:pool/img@snap"), "rbd:pool/img@snap");
        // what is stored is what the snapshot tool is told about
        assert_eq!(
            ceph_snapshot_spec(&rbd_uri("pool/img"), "s1"),
            "pool/img@s1"
        );
    }

    #[test]
    fn lv_of_splits_dev_vg_lv_and_refuses_anything_else() {
        assert_eq!(
            lv_of("/dev/vg0/vm-100-disk-0").unwrap(),
            ("vg0".to_string(), "vm-100-disk-0".to_string())
        );
        // the vg and the lv are different parts of the path
        assert_eq!(
            lv_of("/dev/a/b").unwrap(),
            ("a".to_string(), "b".to_string())
        );
        // a device-mapper style path has the same shape; extra parts are not part of the lv
        assert_eq!(lv_of("/dev/vg0/lv/extra").unwrap().1, "lv");
        for bad in [
            "",
            "/dev",
            "/dev/vg0",
            "vg0/lv",
            "/mnt/vg0/lv",
            "/srv/disk.qcow2",
            "dev/vg0/lv",
        ] {
            assert!(
                matches!(lv_of(bad), Err(horcrux_common::Error::InvalidConfig(_))),
                "{bad:?} is not an LVM path"
            );
        }
    }

    #[test]
    fn the_lvm_snapshot_asks_for_10_gib_of_copy_on_write_space_on_the_right_lv() {
        assert_eq!(LVM_SNAPSHOT_BYTES, 10 * 1024 * 1024 * 1024);
        let op = lvm_snapshot_op("/dev/vg0/vm-100-disk-0", "snap-1").unwrap();
        let v = serde_json::to_value(&op).unwrap();
        assert_eq!(v["op"], "lv_snapshot");
        assert_eq!(v["vg"], "vg0");
        assert_eq!(v["origin"], "vm-100-disk-0");
        assert_eq!(v["name"], "snap-1");
        assert_eq!(v["size_bytes"], 10u64 * 1024 * 1024 * 1024);
    }

    #[test]
    fn an_lvm_snapshot_of_a_path_that_is_not_an_lv_is_refused_before_any_helper_call() {
        assert!(lvm_snapshot_op("/srv/disk.qcow2", "snap-1").is_err());
        assert!(lvm_snapshot_op("/dev/vg0", "snap-1").is_err());
        assert!(lvm_snapshot_op("/dev/vg0/lv", "bad name; rm").is_err());
    }
}
