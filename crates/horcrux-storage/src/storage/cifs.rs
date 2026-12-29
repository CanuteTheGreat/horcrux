//! CIFS/SMB storage backend
//!
//! Provides Windows file share (SMB/CIFS) storage support.
//! Compatible with Windows Server, Samba, and Azure Files.

#![allow(dead_code)]

use super::StoragePool;
use horcrux_common::Result;
use serde::{Deserialize, Serialize};
use tracing::info;

/// CIFS/SMB storage manager
pub struct CifsManager {}

impl Default for CifsManager {
    fn default() -> Self {
        Self::new()
    }
}

impl CifsManager {
    pub fn new() -> Self {
        Self {}
    }

    /// Validate a CIFS share
    pub async fn validate_pool(&self, pool: &StoragePool) -> Result<()> {
        let config = CifsConfig::parse(&pool.path)?;

        // Test mount
        self.test_mount(&config).await?;

        Ok(())
    }

    /// Mount CIFS share
    pub async fn mount_share(&self, config: &CifsConfig, mount_point: &str) -> Result<()> {
        info!("Mounting CIFS share {} to {}", config.share, mount_point);
        // `//server/share`: the helper makes the directory; the password travels in its environment
        let rest = config.share.trim_start_matches('/');
        let (server, share) = rest.split_once('/').ok_or_else(|| {
            horcrux_common::Error::InvalidConfig("Invalid CIFS path format".to_string())
        })?;
        let name = |v: &Option<String>| -> Result<Option<horcrux_helper::proto::CifsName>> {
            v.as_deref()
                .map(|s| horcrux_helper::proto::CifsName::new(s).map_err(super::helper::bad))
                .transpose()
        };
        let password = match config.password.as_deref() {
            Some(p) => {
                Some(horcrux_helper::proto::MountSecret::new(p).map_err(super::helper::bad)?)
            }
            None => None,
        };
        super::helper::mount(
            horcrux_helper::proto::MountSpec::Cifs {
                server: super::helper::host(server)?,
                share: super::helper::share(share)?,
                username: name(&config.username)?,
                password,
                domain: name(&config.domain)?,
                version: horcrux_helper::proto::MountVersion::new(config.version.as_str())
                    .map_err(super::helper::bad)?,
                read_only: config.read_only,
            },
            mount_point,
        )
        .await
    }

    /// Unmount CIFS share
    pub async fn unmount_share(&self, mount_point: &str) -> Result<()> {
        info!("Unmounting CIFS share from {}", mount_point);
        super::helper::umount(mount_point).await
    }

    /// Test CIFS mount
    async fn test_mount(&self, config: &CifsConfig) -> Result<()> {
        let test_point = super::helper::test_mount_dir("cifs");
        self.mount_share(config, &test_point).await?;
        let _ = self.unmount_share(&test_point).await;
        Ok(())
    }

    /// Create a file (volume) on CIFS share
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

    /// Delete a volume from CIFS share
    pub async fn delete_volume(&self, volume_path: &str) -> Result<()> {
        tracing::info!("Deleting volume: {}", volume_path);
        super::helper::image_delete(volume_path).await
    }

    /// Check if CIFS client is available
    pub fn check_cifs_available() -> bool {
        crate::san::tools::have("mount.cifs")
    }
}

/// CIFS configuration
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CifsConfig {
    pub share: String, // //server/share
    pub username: Option<String>,
    pub password: Option<String>,
    pub domain: Option<String>,
    pub version: SmbVersion,
    pub read_only: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum SmbVersion {
    #[serde(rename = "3.0")]
    V3_0,
    #[serde(rename = "3.1.1")]
    V3_1_1,
    #[serde(rename = "2.1")]
    V2_1,
}

impl SmbVersion {
    fn as_str(&self) -> &str {
        match self {
            SmbVersion::V3_0 => "3.0",
            SmbVersion::V3_1_1 => "3.1.1",
            SmbVersion::V2_1 => "2.1",
        }
    }
}

impl CifsConfig {
    /// Parse CIFS path
    pub fn parse(path: &str) -> Result<Self> {
        // Expected format: cifs://username:password@server/share
        // Or: cifs://server/share

        if !path.starts_with("cifs://") {
            return Err(horcrux_common::Error::InvalidConfig(
                "Invalid CIFS path format".to_string(),
            ));
        }

        let path = path.strip_prefix("cifs://").unwrap();

        let (credentials, share_path) = if path.contains('@') {
            let parts: Vec<&str> = path.splitn(2, '@').collect();
            (Some(parts[0]), parts[1])
        } else {
            (None, path)
        };

        let (username, password) = if let Some(creds) = credentials {
            if creds.contains(':') {
                let parts: Vec<&str> = creds.splitn(2, ':').collect();
                (Some(parts[0].to_string()), Some(parts[1].to_string()))
            } else {
                (Some(creds.to_string()), None)
            }
        } else {
            (None, None)
        };

        Ok(CifsConfig {
            share: format!("//{}", share_path),
            username,
            password,
            domain: None,
            version: SmbVersion::V3_1_1,
            read_only: false,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_cifs_path() {
        let config = CifsConfig::parse("cifs://user:pass@server/share").unwrap();
        assert_eq!(config.share, "//server/share");
        assert_eq!(config.username, Some("user".to_string()));
        assert_eq!(config.password, Some("pass".to_string()));
    }

    #[test]
    fn test_parse_cifs_path_no_creds() {
        let config = CifsConfig::parse("cifs://server/share").unwrap();
        assert_eq!(config.share, "//server/share");
        assert_eq!(config.username, None);
    }
}
