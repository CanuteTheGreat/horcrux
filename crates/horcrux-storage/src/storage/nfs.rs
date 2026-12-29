//! NFS storage backend
//!
//! Provides Network File System (NFS) storage support.
//! Compatible with NFSv3 and NFSv4.

#![allow(dead_code)]

use super::StoragePool;
use horcrux_common::Result;
use serde::{Deserialize, Serialize};
use tracing::{error, info};

/// Where the API keeps pool `id`'s export mounted:
/// `<HORCRUX_DATA_DIR or /var/lib/horcrux>/mnt/nfs/<id>`.
pub fn mount_dir(id: &str) -> String {
    let base = std::env::var("HORCRUX_DATA_DIR").unwrap_or_else(|_| "/var/lib/horcrux".into());
    format!("{}/mnt/nfs/{}", base.trim_end_matches('/'), id)
}

/// Whether `dir` is a mount point right now (/proc/mounts).
pub fn is_mounted(dir: &str) -> bool {
    std::fs::read_to_string("/proc/mounts")
        .map(|m| m.lines().any(|l| l.split(' ').nth(1) == Some(dir)))
        .unwrap_or(false)
}

/// NFS storage manager
pub struct NfsManager {}

impl Default for NfsManager {
    fn default() -> Self {
        Self::new()
    }
}

impl NfsManager {
    pub fn new() -> Self {
        Self {}
    }

    /// Validate an NFS export
    pub async fn validate_pool(&self, pool: &StoragePool) -> Result<()> {
        let config = NfsConfig::parse(&pool.path)?;

        // Test mount
        self.test_mount(&config).await?;

        Ok(())
    }

    /// Mount NFS export
    pub async fn mount_export(&self, config: &NfsConfig, mount_point: &str) -> Result<()> {
        info!("Mounting NFS export {} to {}", config.export, mount_point);
        // `server:/export/path`: the helper makes the directory and runs the mount with a fixed layout
        let (server, export) = config.export.split_once(':').ok_or_else(|| {
            horcrux_common::Error::InvalidConfig("Invalid NFS path format".to_string())
        })?;
        let version = match config.version.as_deref() {
            Some(v) => {
                Some(horcrux_helper::proto::MountVersion::new(v).map_err(super::helper::bad)?)
            }
            None => None,
        };
        super::helper::mount(
            horcrux_helper::proto::MountSpec::Nfs {
                server: super::helper::host(server)?,
                export: super::helper::share(export)?,
                version,
            },
            mount_point,
        )
        .await
    }

    /// Mount the export on `dir` unless it is mounted already.
    pub async fn ensure_mounted(&self, config: &NfsConfig, dir: &str) -> Result<()> {
        if is_mounted(dir) {
            return Ok(());
        }
        self.mount_export(config, dir).await
    }

    /// Unmount NFS export
    pub async fn unmount_export(&self, mount_point: &str) -> Result<()> {
        info!("Unmounting NFS export from {}", mount_point);
        super::helper::umount(mount_point).await
    }

    /// Test NFS mount
    async fn test_mount(&self, config: &NfsConfig) -> Result<()> {
        let test_point = super::helper::test_mount_dir("nfs");
        self.mount_export(config, &test_point).await?;
        // write access, tried by the helper; the trial mount goes again either way
        if let Err(e) = super::helper::write_probe(&test_point).await {
            error!("NFS write test failed: {}", e);
        }
        let _ = self.unmount_export(&test_point).await;
        Ok(())
    }

    /// Create a volume on NFS export
    pub async fn create_volume(
        &self,
        mount_point: &str,
        volume_name: &str,
        size_gb: u64,
    ) -> Result<String> {
        super::check_names(&[volume_name])?;
        let volume_path = format!("{}/{}.qcow2", mount_point, volume_name);
        tracing::info!("Creating volume {} ({}GB)", volume_path, size_gb);
        super::helper::image_create_qcow2(&volume_path, size_gb).await?;
        Ok(volume_path)
    }

    /// Delete a volume from NFS export
    pub async fn delete_volume(&self, volume_path: &str) -> Result<()> {
        tracing::info!("Deleting volume: {}", volume_path);
        super::helper::image_delete(volume_path).await
    }

    /// Create a snapshot (copy-on-write)
    pub async fn create_snapshot(&self, volume_path: &str, snapshot_name: &str) -> Result<()> {
        super::check_names(&[snapshot_name])?;
        info!("Creating NFS snapshot: {}", snapshot_name);
        // a qcow2 file on top of the volume (copy-on-write)
        let snapshot_path = format!("{}.{}", volume_path, snapshot_name);
        super::helper::image_on_top_of(&snapshot_path, volume_path).await
    }

    /// List NFS exports on a server
    pub async fn list_exports(server: &str) -> Result<Vec<String>> {
        let v = super::helper::call(horcrux_helper::proto::Op::ShowMount {
            server: super::helper::host(server)?,
        })
        .await?;
        let stdout = v["text"].as_str().unwrap_or_default();
        let exports: Vec<String> = stdout
            .lines()
            .skip(1) // Skip header
            .map(|line| line.split_whitespace().next().unwrap_or("").to_string())
            .filter(|s| !s.is_empty())
            .collect();

        Ok(exports)
    }

    /// Check if NFS client is available
    pub fn check_nfs_available() -> bool {
        crate::san::tools::have("mount.nfs")
    }
}

/// NFS configuration
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NfsConfig {
    pub server: String,
    pub export: String,          // server:/export/path
    pub version: Option<String>, // "3", "4", "4.1"
    pub read_only: bool,
}

impl NfsConfig {
    /// Parse NFS path
    pub fn parse(path: &str) -> Result<Self> {
        // Expected format: nfs://server/export/path
        // Or: server:/export/path

        let export = if path.starts_with("nfs://") {
            let path = path.strip_prefix("nfs://").unwrap();
            let parts: Vec<&str> = path.splitn(2, '/').collect();
            if parts.len() != 2 {
                return Err(horcrux_common::Error::InvalidConfig(
                    "Invalid NFS path format".to_string(),
                ));
            }
            format!("{}:/{}", parts[0], parts[1])
        } else if path.contains(':') {
            path.to_string()
        } else {
            return Err(horcrux_common::Error::InvalidConfig(
                "Invalid NFS path format".to_string(),
            ));
        };

        let server = export.split(':').next().unwrap_or("").to_string();

        Ok(NfsConfig {
            server,
            export,
            version: Some("4".to_string()),
            read_only: false,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mount_dir_is_per_pool_under_the_data_dir() {
        let d = mount_dir("abc");
        assert!(d.ends_with("/mnt/nfs/abc"), "{d}");
        assert!(!is_mounted("/definitely/not/a/mount/point"));
        assert!(is_mounted("/proc"));
    }

    #[test]
    fn test_parse_nfs_path() {
        let config = NfsConfig::parse("nfs://192.168.1.100/export/vms").unwrap();
        assert_eq!(config.server, "192.168.1.100");
        assert_eq!(config.export, "192.168.1.100:/export/vms");
    }

    #[test]
    fn test_parse_nfs_path_colon() {
        let config = NfsConfig::parse("192.168.1.100:/export/vms").unwrap();
        assert_eq!(config.server, "192.168.1.100");
        assert_eq!(config.export, "192.168.1.100:/export/vms");
    }
}
