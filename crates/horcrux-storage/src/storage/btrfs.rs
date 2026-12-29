use super::StoragePool;
/// BtrFS storage backend
///
/// Provides BtrFS filesystem support with native snapshots and subvolumes
///
/// Note: This module is complete but not yet fully integrated into the storage manager.
/// It will be activated when BtrFS backend support is enabled in the platform.
use horcrux_common::Result;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// BtrFS manager
#[allow(dead_code)]
pub struct BtrFsManager {}

/// BtrFS snapshot
#[allow(dead_code)]
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BtrFsSnapshot {
    pub name: String,
    pub path: String,
    pub created: String,
    pub is_readonly: bool,
}

/// BtrFS subvolume info
#[allow(dead_code)]
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SubvolumeInfo {
    pub id: u64,
    pub path: String,
    pub parent_id: u64,
}

#[allow(dead_code)]
impl Default for BtrFsManager {
    fn default() -> Self {
        Self::new()
    }
}

impl BtrFsManager {
    pub fn new() -> Self {
        Self {}
    }

    /// Validate BtrFS pool
    pub async fn validate_pool(&self, pool: &StoragePool) -> Result<()> {
        if pool.path.is_empty() {
            return Err(horcrux_common::Error::System(
                "BtrFS path is required".to_string(),
            ));
        }

        // Verify it's a BtrFS filesystem
        self.verify_btrfs(&pool.path).await?;

        Ok(())
    }

    /// Verify path is on BtrFS
    async fn verify_btrfs(&self, path: &str) -> Result<()> {
        // the file system type of the mount that holds `path` (the longest mount point that is a prefix)
        let mounts = tokio::fs::read_to_string("/proc/mounts")
            .await
            .map_err(|e| {
                horcrux_common::Error::System(format!("Failed to check filesystem: {}", e))
            })?;
        std::fs::metadata(path).map_err(|_| {
            horcrux_common::Error::System(format!("Path {} is not accessible", path))
        })?;
        let real = std::fs::canonicalize(path).unwrap_or_else(|_| PathBuf::from(path));
        let fs_type = mounts
            .lines()
            .filter_map(|l| {
                let mut f = l.split(' ');
                let (_, mp, ty) = (f.next()?, f.next()?, f.next()?);
                let mp = mp.replace("\\040", " ");
                real.starts_with(&mp).then(|| (mp.len(), ty.to_string()))
            })
            .max_by_key(|(n, _)| *n)
            .map(|(_, t)| t)
            .unwrap_or_default();

        if fs_type != "btrfs" {
            return Err(horcrux_common::Error::System(format!(
                "Path {} is not on BtrFS filesystem (found: {})",
                path, fs_type
            )));
        }

        Ok(())
    }

    /// Create BtrFS subvolume for VM
    pub async fn create_subvolume(&self, base_path: &str, name: &str) -> Result<String> {
        let subvol_path = PathBuf::from(base_path).join(name);
        tracing::info!("Creating BtrFS subvolume: {}", subvol_path.display());
        let p = subvol_path.to_string_lossy().to_string();
        super::helper::call(horcrux_helper::proto::Op::BtrfsSubvolCreate {
            path: super::helper::abs(&p)?,
        })
        .await?;
        Ok(p)
    }

    /// Delete BtrFS subvolume
    pub async fn delete_subvolume(&self, subvol_path: &str) -> Result<()> {
        tracing::info!("Deleting BtrFS subvolume: {}", subvol_path);
        super::helper::call(horcrux_helper::proto::Op::BtrfsSubvolDelete {
            path: super::helper::abs(subvol_path)?,
        })
        .await
        .map(|_| ())
    }

    /// Create VM volume (qcow2 on subvolume)
    pub async fn create_volume(
        &self,
        base_path: &str,
        volume_name: &str,
        size_gb: u64,
    ) -> Result<String> {
        super::check_names(&[volume_name])?;
        // Create subvolume for the VM
        let subvol_name = format!("vm-{}", volume_name);
        let subvol_path = self.create_subvolume(base_path, &subvol_name).await?;

        // Create qcow2 image in subvolume
        let image_path = PathBuf::from(&subvol_path).join(format!("{}.qcow2", volume_name));
        tracing::info!("Creating {}GB volume at {}", size_gb, image_path.display());
        let image = image_path.to_string_lossy().to_string();
        if let Err(e) = super::helper::image_create_qcow2(&image, size_gb).await {
            // Clean up subvolume on failure
            let _ = self.delete_subvolume(&subvol_path).await;
            return Err(e);
        }
        Ok(image)
    }

    /// Delete volume and its subvolume
    pub async fn delete_volume(&self, volume_path: &str) -> Result<()> {
        let path = PathBuf::from(volume_path);

        // Delete the qcow2 image
        if path.exists() {
            super::helper::image_delete(volume_path).await?;
        }

        // Delete the subvolume
        if let Some(parent) = path.parent() {
            self.delete_subvolume(parent.to_str().unwrap()).await?;
        }

        Ok(())
    }

    /// Create BtrFS snapshot (read-only by default)
    pub async fn create_snapshot(
        &self,
        source_path: &str,
        snapshot_name: &str,
        readonly: bool,
    ) -> Result<String> {
        super::check_names(&[snapshot_name])?;
        let source = PathBuf::from(source_path);
        let parent = source
            .parent()
            .ok_or_else(|| horcrux_common::Error::System("Invalid source path".to_string()))?;

        let snapshot_path = parent.join(format!(
            "{}-snapshot-{}",
            source.file_name().unwrap().to_str().unwrap(),
            snapshot_name
        ));

        tracing::info!(
            "Creating BtrFS snapshot: {} -> {} (readonly: {})",
            source_path,
            snapshot_path.display(),
            readonly
        );

        super::helper::call(horcrux_helper::proto::Op::BtrfsSnapshot {
            source: super::helper::abs(source_path)?,
            dest: super::helper::abs(&snapshot_path.to_string_lossy())?,
            readonly,
        })
        .await?;

        Ok(snapshot_path.to_string_lossy().to_string())
    }

    /// List snapshots for a subvolume
    pub async fn list_snapshots(&self, base_path: &str) -> Result<Vec<BtrFsSnapshot>> {
        let v = super::helper::call(horcrux_helper::proto::Op::BtrfsQuery {
            what: horcrux_helper::proto::BtrfsWhat::Snapshots {
                path: super::helper::abs(base_path)?,
            },
        })
        .await?;
        let stdout = v["text"].as_str().unwrap_or_default();
        let mut snapshots = Vec::new();

        for line in stdout.lines().skip(1) {
            // Skip header
            let parts: Vec<&str> = line.split_whitespace().collect();
            if parts.len() >= 9 {
                snapshots.push(BtrFsSnapshot {
                    name: parts[8].to_string(),
                    path: format!("{}/{}", base_path, parts[8]),
                    created: format!("{} {}", parts[6], parts[7]),
                    is_readonly: line.contains("ro"),
                });
            }
        }

        Ok(snapshots)
    }

    /// Restore from snapshot
    pub async fn restore_snapshot(&self, snapshot_path: &str, target_path: &str) -> Result<()> {
        tracing::info!(
            "Restoring from snapshot {} to {}",
            snapshot_path,
            target_path
        );

        // Delete target if it exists
        if PathBuf::from(target_path).exists() {
            self.delete_subvolume(target_path).await?;
        }

        // Create writable snapshot at target location
        super::helper::call(horcrux_helper::proto::Op::BtrfsSnapshot {
            source: super::helper::abs(snapshot_path)?,
            dest: super::helper::abs(target_path)?,
            readonly: false,
        })
        .await
        .map(|_| ())
    }

    /// Get filesystem usage
    pub async fn get_usage(&self, path: &str) -> Result<(u64, u64)> {
        let v = super::helper::call(horcrux_helper::proto::Op::BtrfsQuery {
            what: horcrux_helper::proto::BtrfsWhat::Usage {
                path: super::helper::abs(path)?,
            },
        })
        .await?;
        let stdout = v["text"].as_str().unwrap_or_default();

        let mut total = 0u64;
        let mut used = 0u64;

        for line in stdout.lines() {
            if line.contains("Device size:") {
                if let Some(size_str) = line.split_whitespace().last() {
                    total = size_str.parse().unwrap_or(0);
                }
            } else if line.contains("Used:") {
                if let Some(size_str) = line.split_whitespace().last() {
                    used = size_str.parse().unwrap_or(0);
                }
            }
        }

        Ok((used, total))
    }

    /// Enable/disable compression
    pub async fn set_compression(&self, path: &str, algorithm: Option<&str>) -> Result<()> {
        use horcrux_helper::proto::BtrfsCompress;
        let algo = match algorithm {
            Some("zlib") => BtrfsCompress::Zlib,
            Some("lzo") => BtrfsCompress::Lzo,
            Some("zstd") => BtrfsCompress::Zstd,
            None => BtrfsCompress::None,
            Some(other) => {
                return Err(horcrux_common::Error::Validation(format!(
                    "unknown BtrFS compression {other:?} (zlib, lzo, zstd)"
                )))
            }
        };
        tracing::info!("Setting BtrFS compression on {}: {}", path, algo.as_str());
        super::helper::call(horcrux_helper::proto::Op::BtrfsSetCompression {
            path: super::helper::abs(path)?,
            algo,
        })
        .await
        .map(|_| ())
    }

    /// Defragment volume
    pub async fn defragment(&self, path: &str) -> Result<()> {
        tracing::info!("Defragmenting BtrFS volume: {}", path);
        super::helper::call(horcrux_helper::proto::Op::BtrfsDefrag {
            path: super::helper::abs(path)?,
        })
        .await
        .map(|_| ())
    }

    /// Check if BtrFS is available
    pub fn check_btrfs_available() -> bool {
        crate::san::tools::have("btrfs")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_btrfs_available() {
        // This test just checks if btrfs command is available
        let available = BtrFsManager::check_btrfs_available();
        // Don't assert - btrfs may not be installed on test system
        println!("BtrFS available: {}", available);
    }
}
