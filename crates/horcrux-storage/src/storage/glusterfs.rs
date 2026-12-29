//! GlusterFS distributed storage backend
//!
//! Provides GlusterFS volume support with native replication and distribution

#![allow(dead_code)]

use super::StoragePool;
use horcrux_common::Result;
use serde::{Deserialize, Serialize};

/// GlusterFS manager
pub struct GlusterFsManager {}

/// GlusterFS configuration
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GlusterFsConfig {
    pub server: String,                      // GlusterFS server hostname/IP
    pub volume: String,                      // GlusterFS volume name
    pub path: String,                        // Path within volume
    pub transport: Transport,                // Transport protocol
    pub backup_volfile_servers: Vec<String>, // Backup servers for redundancy
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum Transport {
    Tcp,
    Rdma,
    TcpRdma,
}

impl Transport {
    fn as_str(&self) -> &str {
        match self {
            Transport::Tcp => "tcp",
            Transport::Rdma => "rdma",
            Transport::TcpRdma => "tcp,rdma",
        }
    }
}

/// GlusterFS volume type
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum VolumeType {
    Distribute,          // Distributed (no redundancy)
    Replicate,           // Replicated (mirrored)
    DistributeReplicate, // Distributed-Replicate
    Disperse,            // Erasure coded
}

/// GlusterFS volume info
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GlusterFsVolumeInfo {
    pub name: String,
    pub volume_type: VolumeType,
    pub status: String,
    pub brick_count: usize,
    pub replica_count: Option<usize>,
    pub disperse_count: Option<usize>,
    pub bricks: Vec<String>,
}

impl Default for GlusterFsManager {
    fn default() -> Self {
        Self::new()
    }
}

impl GlusterFsManager {
    pub fn new() -> Self {
        Self {}
    }

    /// Validate GlusterFS pool configuration
    pub async fn validate_pool(&self, pool: &StoragePool) -> Result<()> {
        if pool.path.is_empty() {
            return Err(horcrux_common::Error::System(
                "GlusterFS volume path is required".to_string(),
            ));
        }

        Ok(())
    }

    /// Mount GlusterFS volume
    pub async fn mount_volume(&self, config: &GlusterFsConfig, mount_point: &str) -> Result<()> {
        tracing::info!(
            "Mounting GlusterFS volume {}:{} to {}",
            config.server,
            config.volume,
            mount_point
        );
        let backup = config
            .backup_volfile_servers
            .iter()
            .map(|b| super::helper::host(b))
            .collect::<Result<Vec<_>>>()?;
        super::helper::mount(
            horcrux_helper::proto::MountSpec::Glusterfs {
                server: super::helper::host(&config.server)?,
                volume: super::helper::share(&config.volume)?,
                rdma: config.transport.as_str() == "rdma",
                backup_servers: backup,
            },
            mount_point,
        )
        .await?;
        tracing::info!("Successfully mounted GlusterFS volume");

        // Test mount by creating a test file
        self.test_mount(mount_point).await?;

        Ok(())
    }

    /// Unmount GlusterFS volume
    pub async fn unmount_volume(&self, mount_point: &str) -> Result<()> {
        tracing::info!("Unmounting GlusterFS volume from {}", mount_point);
        super::helper::umount(mount_point).await
    }

    /// Test mount by creating a test file
    async fn test_mount(&self, mount_point: &str) -> Result<()> {
        super::helper::write_probe(mount_point)
            .await
            .map_err(|e| horcrux_common::Error::System(format!("Mount test write failed: {e}")))
    }

    /// Get GlusterFS volume information
    pub async fn get_volume_info(&self, server: &str, volume: &str) -> Result<GlusterFsVolumeInfo> {
        let stdout = super::helper::gluster(
            server,
            horcrux_helper::proto::GlusterWhat::Info {
                volume: super::helper::share(volume)?,
            },
        )
        .await?;
        self.parse_volume_info(volume, &stdout)
    }

    /// Parse gluster volume info output
    fn parse_volume_info(&self, volume_name: &str, output: &str) -> Result<GlusterFsVolumeInfo> {
        let mut volume_type = VolumeType::Distribute;
        let mut status = String::new();
        let mut brick_count = 0;
        let replica_count = None;
        let disperse_count = None;
        let mut bricks = Vec::new();

        for line in output.lines() {
            let line = line.trim();

            if line.starts_with("Type:") {
                let type_str = line.split(':').nth(1).unwrap_or("").trim();
                volume_type = match type_str {
                    "Distribute" => VolumeType::Distribute,
                    "Replicate" => VolumeType::Replicate,
                    "Distributed-Replicate" => VolumeType::DistributeReplicate,
                    "Disperse" => VolumeType::Disperse,
                    _ => VolumeType::Distribute,
                };
            } else if line.starts_with("Status:") {
                status = line.split(':').nth(1).unwrap_or("").trim().to_string();
            } else if line.starts_with("Number of Bricks:") {
                let count_str = line.split(':').nth(1).unwrap_or("0").trim();
                // Handle formats like "Number of Bricks: 2 x 2 = 4"
                let parts: Vec<&str> = count_str.split('=').collect();
                if parts.len() > 1 {
                    brick_count = parts[1].trim().parse().unwrap_or(0);
                } else {
                    brick_count = count_str.parse().unwrap_or(0);
                }
            } else if line.starts_with("Brick") {
                if let Some(brick_path) = line.split(':').nth(1) {
                    bricks.push(brick_path.trim().to_string());
                }
            }
        }

        Ok(GlusterFsVolumeInfo {
            name: volume_name.to_string(),
            volume_type,
            status,
            brick_count,
            replica_count,
            disperse_count,
            bricks,
        })
    }

    /// Create VM volume on GlusterFS
    pub async fn create_volume(
        &self,
        mount_point: &str,
        volume_name: &str,
        size_gb: u64,
    ) -> Result<String> {
        super::check_names(&[volume_name])?;
        tracing::info!("Creating {}GB volume {} on GlusterFS", size_gb, volume_name);
        let volume_path = format!(
            "{}/{}.qcow2",
            mount_point.trim_end_matches('/'),
            volume_name
        );
        super::helper::image_create_qcow2(&volume_path, size_gb).await?;
        Ok(volume_path)
    }

    /// Delete volume
    pub async fn delete_volume(&self, volume_path: &str) -> Result<()> {
        tracing::info!("Deleting volume: {}", volume_path);
        super::helper::image_delete(volume_path).await
    }

    /// Create snapshot
    pub async fn create_snapshot(&self, volume_path: &str, snapshot_name: &str) -> Result<String> {
        super::check_names(&[snapshot_name])?;
        tracing::info!("Creating snapshot {} of {}", snapshot_name, volume_path);
        // qcow2 internal snapshot
        super::helper::image_snapshot(volume_path, snapshot_name, false).await?;
        Ok(snapshot_name.to_string())
    }

    /// Restore a volume from a snapshot
    pub async fn restore_snapshot(&self, volume_path: &str, snapshot_name: &str) -> Result<()> {
        super::check_names(&[snapshot_name])?;
        tracing::info!(
            "Restoring volume {} to snapshot {}",
            volume_path,
            snapshot_name
        );
        // apply (roll back to) a qcow2 internal snapshot made by `create_snapshot`
        super::helper::image_snapshot(volume_path, snapshot_name, true).await
    }

    /// List GlusterFS volumes on server
    pub async fn list_volumes(server: &str) -> Result<Vec<String>> {
        let stdout =
            super::helper::gluster(server, horcrux_helper::proto::GlusterWhat::List {}).await?;
        let volumes = stdout
            .lines()
            .map(|l| l.trim().to_string())
            .filter(|l| !l.is_empty())
            .collect();
        Ok(volumes)
    }

    /// Check if GlusterFS is available
    pub fn check_glusterfs_available() -> bool {
        crate::san::tools::have("gluster")
    }
}

impl GlusterFsConfig {
    /// Parse GlusterFS path format: server:/volume/path
    pub fn parse(path: &str) -> Result<Self> {
        let parts: Vec<&str> = path.split(':').collect();

        if parts.len() != 2 {
            return Err(horcrux_common::Error::System(
                "Invalid GlusterFS path format. Expected: server:/volume/path".to_string(),
            ));
        }

        let server = parts[0].to_string();
        let volume_path = parts[1].to_string();

        // Extract volume name (first component of path)
        let volume_parts: Vec<&str> = volume_path.trim_start_matches('/').split('/').collect();
        let volume = volume_parts[0].to_string();
        let path = if volume_parts.len() > 1 {
            "/".to_string() + &volume_parts[1..].join("/")
        } else {
            "/".to_string()
        };

        Ok(Self {
            server,
            volume,
            path,
            transport: Transport::Tcp,
            backup_volfile_servers: Vec::new(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_glusterfs_path() {
        let config = GlusterFsConfig::parse("gluster1:/vmdata/vms").unwrap();
        assert_eq!(config.server, "gluster1");
        assert_eq!(config.volume, "vmdata");
        assert_eq!(config.path, "/vms");
    }

    #[test]
    fn test_parse_glusterfs_path_root() {
        let config = GlusterFsConfig::parse("gluster1:/vmdata").unwrap();
        assert_eq!(config.server, "gluster1");
        assert_eq!(config.volume, "vmdata");
        assert_eq!(config.path, "/");
    }

    #[test]
    fn test_invalid_glusterfs_path() {
        let result = GlusterFsConfig::parse("invalid-path");
        assert!(result.is_err());
    }
}
