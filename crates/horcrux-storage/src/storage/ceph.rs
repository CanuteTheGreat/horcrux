//! Ceph RBD storage backend
//! Provides Ceph RADOS Block Device (RBD) management for distributed storage

#![allow(dead_code)]

use super::StoragePool;
use horcrux_common::Result;
use horcrux_helper::proto::{CephQuery, Op};
use tracing::{error, info};

/// Ceph RBD storage manager
pub struct CephManager {}

impl Default for CephManager {
    fn default() -> Self {
        Self::new()
    }
}

impl CephManager {
    pub fn new() -> Self {
        Self {}
    }

    /// Validate a Ceph pool
    pub async fn validate_pool(&self, pool: &StoragePool) -> Result<()> {
        let pools = super::helper::ceph_query(CephQuery::Pools {})
            .await
            .map_err(|_| {
                horcrux_common::Error::System("Failed to communicate with Ceph cluster".to_string())
            })?;
        if !pools.lines().any(|line| line.trim() == pool.path) {
            return Err(horcrux_common::Error::InvalidConfig(format!(
                "Ceph pool {} does not exist",
                pool.path
            )));
        }
        Ok(())
    }

    /// Create a Ceph RBD image
    pub async fn create_volume(
        &self,
        pool_path: &str,
        volume_name: &str,
        size_gb: u64,
    ) -> Result<String> {
        super::check_names(&[volume_name])?;
        info!(
            "Creating Ceph RBD image: {}/{} ({}GB)",
            pool_path, volume_name, size_gb
        );
        let r = super::helper::call(Op::RbdCreate {
            pool: super::helper::rbd_pool(pool_path)?,
            image: super::helper::rbd_name(volume_name)?,
            size_bytes: size_gb.saturating_mul(1024 * 1024 * 1024),
        })
        .await;
        if let Err(horcrux_common::Error::System(msg)) = &r {
            // An image of that name already exists: a conflict (409), not a server error.
            if msg.contains("already exists") || msg.contains("File exists") {
                return Err(horcrux_common::Error::AlreadyExists(format!(
                    "Volume {} already exists in pool {}",
                    volume_name, pool_path
                )));
            }
            error!("Failed to create Ceph RBD image: {}", msg);
        }
        r?;
        // Return RBD device path (will be mapped when needed)
        Ok(format!("rbd:{}/{}", pool_path, volume_name))
    }

    /// Delete a Ceph RBD image
    pub async fn delete_volume(&self, pool_path: &str, volume_name: &str) -> Result<()> {
        super::check_names(&[volume_name])?;
        info!("Deleting Ceph RBD image: {}/{}", pool_path, volume_name);
        super::helper::call(Op::RbdRemove {
            pool: super::helper::rbd_pool(pool_path)?,
            image: super::helper::rbd_name(volume_name)?,
        })
        .await
        .map(|_| ())
    }

    /// Create a Ceph RBD snapshot
    pub async fn create_snapshot(
        &self,
        pool_path: &str,
        volume_name: &str,
        snapshot_name: &str,
    ) -> Result<()> {
        super::check_names(&[volume_name, snapshot_name])?;
        info!(
            "Creating Ceph RBD snapshot: {}/{}@{}",
            pool_path, volume_name, snapshot_name
        );
        super::helper::call(Op::RbdSnapCreate {
            pool: super::helper::rbd_pool(pool_path)?,
            image: super::helper::rbd_name(volume_name)?,
            snap: super::helper::snap(snapshot_name)?,
        })
        .await
        .map(|_| ())
    }

    /// Restore a Ceph RBD snapshot (rollback)
    pub async fn restore_snapshot(
        &self,
        pool_path: &str,
        volume_name: &str,
        snapshot_name: &str,
    ) -> Result<()> {
        super::check_names(&[volume_name, snapshot_name])?;
        info!(
            "Restoring Ceph RBD snapshot: {}/{}@{}",
            pool_path, volume_name, snapshot_name
        );
        super::helper::call(Op::RbdSnapRollback {
            pool: super::helper::rbd_pool(pool_path)?,
            image: super::helper::rbd_name(volume_name)?,
            snap: super::helper::snap(snapshot_name)?,
        })
        .await
        .map(|_| ())
    }

    /// Protect a snapshot (required for cloning); an already protected one is fine.
    pub async fn protect_snapshot(
        &self,
        pool_path: &str,
        volume_name: &str,
        snapshot_name: &str,
    ) -> Result<()> {
        super::check_names(&[volume_name, snapshot_name])?;
        super::helper::call(Op::RbdSnapProtect {
            pool: super::helper::rbd_pool(pool_path)?,
            image: super::helper::rbd_name(volume_name)?,
            snap: super::helper::snap(snapshot_name)?,
        })
        .await
        .map(|_| ())
    }

    /// Clone a Ceph RBD snapshot
    pub async fn clone_snapshot(
        &self,
        pool_path: &str,
        volume_name: &str,
        snapshot_name: &str,
        clone_name: &str,
    ) -> Result<String> {
        super::check_names(&[volume_name, snapshot_name, clone_name])?;
        info!(
            "Cloning Ceph RBD snapshot: {}/{}@{} -> {}",
            pool_path, volume_name, snapshot_name, clone_name
        );
        // Protect snapshot (required for cloning); it may be protected already
        let _ = self
            .protect_snapshot(pool_path, volume_name, snapshot_name)
            .await;
        super::helper::call(Op::RbdClone {
            pool: super::helper::rbd_pool(pool_path)?,
            image: super::helper::rbd_name(volume_name)?,
            snap: super::helper::snap(snapshot_name)?,
            clone: super::helper::rbd_name(clone_name)?,
        })
        .await?;
        Ok(format!("rbd:{}/{}", pool_path, clone_name))
    }

    /// A full copy of a snapshot into a new image (`rbd export | rbd import`, piped by the helper).
    pub async fn copy_snapshot(
        &self,
        pool_path: &str,
        volume_name: &str,
        snapshot_name: &str,
        target: &str,
    ) -> Result<()> {
        super::check_names(&[volume_name, snapshot_name, target])?;
        super::helper::call(Op::RbdCopy {
            pool: super::helper::rbd_pool(pool_path)?,
            image: super::helper::rbd_name(volume_name)?,
            snap: super::helper::snap(snapshot_name)?,
            target: super::helper::rbd_name(target)?,
        })
        .await
        .map(|_| ())
    }

    /// Grow a Ceph RBD image to `size_gb` (never shrinks).
    pub async fn resize_volume(
        &self,
        pool_path: &str,
        volume_name: &str,
        size_gb: u64,
    ) -> Result<()> {
        super::check_names(&[volume_name])?;
        super::helper::call(Op::RbdResize {
            pool: super::helper::rbd_pool(pool_path)?,
            image: super::helper::rbd_name(volume_name)?,
            size_bytes: size_gb.saturating_mul(1024 * 1024 * 1024),
        })
        .await
        .map(|_| ())
    }

    /// Map a Ceph RBD image to a local device
    pub async fn map_rbd(&self, pool_path: &str, volume_name: &str) -> Result<String> {
        super::check_names(&[volume_name])?;
        info!("Mapping Ceph RBD image: {}/{}", pool_path, volume_name);
        let v = super::helper::call(Op::RbdMap {
            pool: super::helper::rbd_pool(pool_path)?,
            image: super::helper::rbd_name(volume_name)?,
        })
        .await?;
        Ok(v["device"].as_str().unwrap_or_default().to_string())
    }

    /// Unmap a Ceph RBD image
    pub async fn unmap_rbd(&self, device: &str) -> Result<()> {
        info!("Unmapping Ceph RBD device: {}", device);
        super::helper::call(Op::RbdUnmap {
            device: horcrux_helper::proto::RbdDevice::new(device).map_err(super::helper::bad)?,
        })
        .await
        .map(|_| ())
    }

    /// Check if Ceph is available
    pub fn check_ceph_available() -> bool {
        crate::san::tools::have("ceph")
    }
}
