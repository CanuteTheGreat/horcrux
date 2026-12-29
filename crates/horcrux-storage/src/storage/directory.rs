//! Directory-based storage backend
//! Simple file-based storage using qcow2 or raw files

#![allow(dead_code)]

use super::StoragePool;
use horcrux_common::Result;
use tracing::info;

/// Directory storage manager
pub struct DirectoryManager {}

impl Default for DirectoryManager {
    fn default() -> Self {
        Self::new()
    }
}

impl DirectoryManager {
    pub fn new() -> Self {
        Self {}
    }

    /// Validate a directory storage path
    pub async fn validate_pool(&self, pool: &StoragePool) -> Result<()> {
        use std::path::Path;

        let path = Path::new(&pool.path);

        // 1. Verify path exists
        let metadata = tokio::fs::metadata(&pool.path).await.map_err(|e| {
            horcrux_common::Error::InvalidConfig(format!(
                "Path does not exist or is not accessible: {} - {}",
                pool.path, e
            ))
        })?;

        // 2. Verify it's a directory
        if !metadata.is_dir() {
            return Err(horcrux_common::Error::InvalidConfig(format!(
                "Path is not a directory: {}",
                pool.path
            )));
        }

        // 3. Verify write permissions by creating and deleting a test file
        let test_file = path.join(".horcrux_test");
        tokio::fs::write(&test_file, b"test").await.map_err(|e| {
            horcrux_common::Error::InvalidConfig(format!(
                "No write permission for directory {}: {}",
                pool.path, e
            ))
        })?;

        tokio::fs::remove_file(&test_file).await.map_err(|e| {
            horcrux_common::Error::InvalidConfig(format!("Failed to clean up test file: {}", e))
        })?;

        // 4. Verify qemu-img is available (needed for creating volumes)
        if !Self::check_directory_available() {
            return Err(horcrux_common::Error::InvalidConfig(
                "qemu-img not found. Directory storage requires qemu-img to be installed."
                    .to_string(),
            ));
        }

        info!("Directory storage validation passed for: {}", pool.path);
        Ok(())
    }

    /// Create a qcow2 image file
    pub async fn create_volume(
        &self,
        dir_path: &str,
        volume_name: &str,
        size_gb: u64,
    ) -> Result<String> {
        super::check_names(&[volume_name])?;
        info!(
            "Creating directory volume: {}/{}.qcow2 ({}GB)",
            dir_path, volume_name, size_gb
        );

        let volume_path = format!("{}/{}.qcow2", dir_path, volume_name);

        super::helper::call(horcrux_helper::proto::Op::ImageCreate {
            path: horcrux_helper::proto::AbsPath::new(&volume_path).map_err(super::helper::bad)?,
            format: horcrux_helper::proto::ImageFormat::Qcow2,
            size_bytes: size_gb.saturating_mul(1024 * 1024 * 1024),
            backing: None,
            backing_format: None,
            vm_id: None,
        })
        .await?;

        Ok(volume_path)
    }

    /// Delete a volume file
    pub async fn delete_volume(&self, dir_path: &str, volume_name: &str) -> Result<()> {
        super::check_names(&[volume_name])?;
        info!(
            "Deleting directory volume: {}/{}.qcow2",
            dir_path, volume_name
        );

        let volume_path = format!("{}/{}.qcow2", dir_path, volume_name);

        super::helper::call(horcrux_helper::proto::Op::ImageDelete {
            path: horcrux_helper::proto::AbsPath::new(&volume_path).map_err(super::helper::bad)?,
        })
        .await?;

        Ok(())
    }

    /// Check if directory storage is available
    pub fn check_directory_available() -> bool {
        // Directory storage just needs qemu-img
        crate::san::tools::have("qemu-img")
    }
}
