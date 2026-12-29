//! ZFS storage backend: pools, volumes, snapshots and clones.
//!
//! Every change goes through the privileged helper's typed ZFS operations (`horcrux-helper`, family 3), which check that a
//! dataset is one Horcrux manages before they change or destroy anything. Reads are typed questions too, answered with the tool's
//! own text, parsed here as before. See docs/HORCRUX-PRIVILEGES.md.

#![allow(dead_code)]

use super::helper::{self, bad, call, query, zfs_name};
use super::StoragePool;
use horcrux_common::Result;
use horcrux_helper::proto::{AbsPath, Op, PoolName, SnapLabel, VmId, ZfsCompression, ZfsQuery};
use tracing::info;

/// ZFS storage manager
pub struct ZfsManager {}

impl Default for ZfsManager {
    fn default() -> Self {
        Self::new()
    }
}

const GB: u64 = 1024 * 1024 * 1024;

fn label(s: &str) -> Result<SnapLabel> {
    SnapLabel::new(s).map_err(bad)
}

impl ZfsManager {
    pub fn new() -> Self {
        Self {}
    }

    /// Validate a ZFS pool
    pub async fn validate_pool(&self, pool: &StoragePool) -> Result<()> {
        let dataset = zfs_name(&pool.path)?;
        query(ZfsQuery::Exists { dataset })
            .await
            .map_err(|e| match e {
                horcrux_common::Error::System(_) => horcrux_common::Error::InvalidConfig(format!(
                    "ZFS pool {} does not exist",
                    pool.path
                )),
                other => other,
            })?;
        Ok(())
    }

    /// Create a ZFS volume (zvol). `vm_id` records the VM the volume is made for (the helper keeps a root-owned owner record).
    pub async fn create_volume(
        &self,
        pool_path: &str,
        volume_name: &str,
        size_gb: u64,
    ) -> Result<String> {
        self.create_volume_for(pool_path, volume_name, size_gb, None)
            .await
    }

    pub async fn create_volume_for(
        &self,
        pool_path: &str,
        volume_name: &str,
        size_gb: u64,
        vm_id: Option<&str>,
    ) -> Result<String> {
        super::check_names(&[volume_name])?;
        info!(
            "Creating ZFS volume: {}/{} ({}GB)",
            pool_path, volume_name, size_gb
        );
        let volume_path = format!("{}/{}", pool_path, volume_name);
        call(Op::ZfsVolumeCreate {
            dataset: zfs_name(&volume_path)?,
            size_bytes: size_gb.saturating_mul(GB),
            sparse: false,
            vm_id: vm_id.map(|v| VmId::new(v).map_err(bad)).transpose()?,
        })
        .await?;
        // Return device path
        Ok(format!("/dev/zvol/{}", volume_path))
    }

    /// Delete a ZFS volume
    pub async fn delete_volume(&self, pool_path: &str, volume_name: &str) -> Result<()> {
        super::check_names(&[volume_name])?;
        info!("Deleting ZFS volume: {}/{}", pool_path, volume_name);
        let volume_path = format!("{}/{}", pool_path, volume_name);
        call(Op::ZfsDestroy {
            dataset: zfs_name(&volume_path)?,
            recursive: false,
        })
        .await?;
        Ok(())
    }

    /// Create a ZFS snapshot
    pub async fn create_snapshot(
        &self,
        pool_path: &str,
        volume_name: &str,
        snapshot_name: &str,
    ) -> Result<()> {
        super::check_names(&[volume_name, snapshot_name])?;
        info!(
            "Creating ZFS snapshot: {}/{}@{}",
            pool_path, volume_name, snapshot_name
        );
        call(Op::ZfsSnapshot {
            dataset: zfs_name(&format!("{}/{}", pool_path, volume_name))?,
            snap: label(snapshot_name)?,
        })
        .await?;
        Ok(())
    }

    /// Restore a ZFS snapshot
    pub async fn restore_snapshot(
        &self,
        pool_path: &str,
        volume_name: &str,
        snapshot_name: &str,
    ) -> Result<()> {
        super::check_names(&[volume_name, snapshot_name])?;
        info!(
            "Restoring ZFS snapshot: {}/{}@{}",
            pool_path, volume_name, snapshot_name
        );
        call(Op::ZfsRollback {
            dataset: zfs_name(&format!("{}/{}", pool_path, volume_name))?,
            snap: label(snapshot_name)?,
            destroy_newer: false,
        })
        .await?;
        Ok(())
    }

    /// Clone a ZFS snapshot
    pub async fn clone_snapshot(
        &self,
        pool_path: &str,
        volume_name: &str,
        snapshot_name: &str,
        clone_name: &str,
    ) -> Result<String> {
        super::check_names(&[volume_name, snapshot_name, clone_name])?;
        info!(
            "Cloning ZFS snapshot: {}/{}@{} -> {}",
            pool_path, volume_name, snapshot_name, clone_name
        );
        let clone_path = format!("{}/{}", pool_path, clone_name);
        call(Op::ZfsClone {
            dataset: zfs_name(&format!("{}/{}", pool_path, volume_name))?,
            snap: label(snapshot_name)?,
            target: zfs_name(&clone_path)?,
        })
        .await?;
        Ok(format!("/dev/zvol/{}", clone_path))
    }

    /// A full copy of a snapshot into a new volume (the helper runs `zfs send | zfs receive`).
    pub async fn copy_snapshot(
        &self,
        pool_path: &str,
        volume_name: &str,
        snapshot_name: &str,
        new_name: &str,
    ) -> Result<String> {
        super::check_names(&[volume_name, snapshot_name, new_name])?;
        info!(
            "Copying ZFS snapshot: {}/{}@{} -> {}",
            pool_path, volume_name, snapshot_name, new_name
        );
        let target = format!("{}/{}", pool_path, new_name);
        call(Op::ZfsCopy {
            dataset: zfs_name(&format!("{}/{}", pool_path, volume_name))?,
            snap: label(snapshot_name)?,
            target: zfs_name(&target)?,
        })
        .await?;
        Ok(format!("/dev/zvol/{}", target))
    }

    /// Is ZFS on this node (does `zfs version` answer)?
    pub fn check_zfs_available() -> bool {
        helper::query_blocking(ZfsQuery::Version {}).is_ok()
    }

    /// Get ZFS version
    pub async fn get_zfs_version() -> Result<String> {
        let version = query(ZfsQuery::Version {}).await.map_err(|_| {
            horcrux_common::Error::System("ZFS not found or not working".to_string())
        })?;
        Ok(version.lines().next().unwrap_or("Unknown").to_string())
    }

    /// List all ZFS pools
    pub async fn list_pools(&self) -> Result<Vec<ZfsPoolInfo>> {
        let stdout = query(ZfsQuery::Pools {}).await?;
        let pools = stdout
            .lines()
            .filter_map(|line| {
                let parts: Vec<_> = line.split('\t').collect();
                if parts.len() >= 6 {
                    Some(ZfsPoolInfo {
                        name: parts[0].to_string(),
                        size: parts[1].to_string(),
                        allocated: parts[2].to_string(),
                        free: parts[3].to_string(),
                        health: parts[4].to_string(),
                        capacity_percent: parts[5].trim_end_matches('%').parse().unwrap_or(0),
                    })
                } else {
                    None
                }
            })
            .collect();
        Ok(pools)
    }

    /// Get pool status and health details
    pub async fn get_pool_status(&self, pool_name: &str) -> Result<String> {
        query(ZfsQuery::PoolStatus {
            pool: PoolName::new(pool_name).map_err(bad)?,
        })
        .await
    }

    /// Start a scrub on a ZFS pool
    pub async fn start_scrub(&self, pool_name: &str) -> Result<()> {
        info!("Starting scrub on pool: {}", pool_name);
        call(Op::ZpoolScrub {
            pool: PoolName::new(pool_name).map_err(bad)?,
            stop: false,
        })
        .await?;
        Ok(())
    }

    /// Stop a running scrub
    pub async fn stop_scrub(&self, pool_name: &str) -> Result<()> {
        info!("Stopping scrub on pool: {}", pool_name);
        call(Op::ZpoolScrub {
            pool: PoolName::new(pool_name).map_err(bad)?,
            stop: true,
        })
        .await?;
        Ok(())
    }

    /// List snapshots for a volume
    pub async fn list_snapshots(&self, volume_path: &str) -> Result<Vec<ZfsSnapshotInfo>> {
        let stdout = query(ZfsQuery::Snapshots {
            dataset: zfs_name(volume_path)?,
        })
        .await?;
        let snapshots = stdout
            .lines()
            .filter_map(|line| {
                let parts: Vec<_> = line.split('\t').collect();
                if parts.len() >= 4 {
                    let name = parts[0].to_string();
                    let snapshot_name = name.split('@').next_back().unwrap_or(&name).to_string();
                    Some(ZfsSnapshotInfo {
                        full_name: name,
                        name: snapshot_name,
                        used: parts[1].to_string(),
                        referenced: parts[2].to_string(),
                        creation: parts[3].to_string(),
                    })
                } else {
                    None
                }
            })
            .collect();
        Ok(snapshots)
    }

    /// Delete a snapshot
    pub async fn delete_snapshot(
        &self,
        pool_path: &str,
        volume_name: &str,
        snapshot_name: &str,
    ) -> Result<()> {
        super::check_names(&[volume_name, snapshot_name])?;
        info!(
            "Deleting ZFS snapshot: {}/{}@{}",
            pool_path, volume_name, snapshot_name
        );
        call(Op::ZfsSnapshotDestroy {
            dataset: zfs_name(&format!("{}/{}", pool_path, volume_name))?,
            snap: label(snapshot_name)?,
        })
        .await?;
        Ok(())
    }

    /// Send a snapshot into a new file (below the helper's write roots), for copying to another host.
    /// `dataset` is the volume path, `snapshot_name` the label after `@`.
    pub async fn send_snapshot_to_file(
        &self,
        dataset: &str,
        snapshot_name: &str,
        incremental_base: Option<&str>,
        path: &str,
    ) -> Result<()> {
        info!("Sending ZFS snapshot: {}@{}", dataset, snapshot_name);
        call(Op::ZfsSendToFile {
            dataset: zfs_name(dataset)?,
            snap: label(snapshot_name)?,
            from_snap: incremental_base.map(label).transpose()?,
            path: AbsPath::new(path).map_err(bad)?,
        })
        .await?;
        Ok(())
    }

    /// Receive a stream file (below the helper's roots) into `target_path`.
    pub async fn receive_snapshot_from_file(&self, path: &str, target_path: &str) -> Result<()> {
        info!("Receiving ZFS snapshot to: {}", target_path);
        call(Op::ZfsReceiveFromFile {
            path: AbsPath::new(path).map_err(bad)?,
            target: zfs_name(target_path)?,
        })
        .await?;
        Ok(())
    }

    /// Resize a volume
    pub async fn resize_volume(
        &self,
        pool_path: &str,
        volume_name: &str,
        new_size_gb: u64,
    ) -> Result<()> {
        super::check_names(&[volume_name])?;
        info!(
            "Resizing ZFS volume: {}/{} to {}GB",
            pool_path, volume_name, new_size_gb
        );
        call(Op::ZfsVolumeResize {
            dataset: zfs_name(&format!("{}/{}", pool_path, volume_name))?,
            size_bytes: new_size_gb.saturating_mul(GB),
        })
        .await?;
        Ok(())
    }

    /// Get volume properties
    pub async fn get_volume_properties(&self, volume_path: &str) -> Result<ZfsVolumeProperties> {
        let stdout = query(ZfsQuery::VolumeProps {
            dataset: zfs_name(volume_path)?,
        })
        .await?;
        let mut props = ZfsVolumeProperties::default();
        for line in stdout.lines() {
            let parts: Vec<_> = line.split('\t').collect();
            if parts.len() >= 3 {
                match parts[1] {
                    "volsize" => props.volsize = parts[2].parse().unwrap_or(0),
                    "used" => props.used = parts[2].parse().unwrap_or(0),
                    "available" => props.available = parts[2].parse().unwrap_or(0),
                    "compression" => props.compression = parts[2].to_string(),
                    "compressratio" => props.compress_ratio = parts[2].to_string(),
                    "referenced" => props.referenced = parts[2].parse().unwrap_or(0),
                    _ => {}
                }
            }
        }
        Ok(props)
    }

    /// Enable compression on a volume
    pub async fn set_compression(
        &self,
        volume_path: &str,
        compression: &str, // lz4, zstd, gzip, off
    ) -> Result<()> {
        info!("Setting compression {} on: {}", compression, volume_path);
        call(Op::ZfsSetCompression {
            dataset: zfs_name(volume_path)?,
            compression: ZfsCompression::new(compression).map_err(bad)?,
        })
        .await?;
        Ok(())
    }
}

/// ZFS pool information
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ZfsPoolInfo {
    pub name: String,
    pub size: String,
    pub allocated: String,
    pub free: String,
    pub health: String,
    pub capacity_percent: u32,
}

/// ZFS snapshot information
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ZfsSnapshotInfo {
    pub full_name: String,
    pub name: String,
    pub used: String,
    pub referenced: String,
    pub creation: String,
}

/// ZFS volume properties
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct ZfsVolumeProperties {
    pub volsize: u64,
    pub used: u64,
    pub available: u64,
    pub compression: String,
    pub compress_ratio: String,
    pub referenced: u64,
}
