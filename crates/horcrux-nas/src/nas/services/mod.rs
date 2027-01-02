//! NAS Services module
//!
//! Manages NAS-related system services including:
//! - SMB (smbd, nmbd, winbindd)
//! - NFS (nfs-server, rpcbind, mountd)
//! - AFP (netatalk)
//! - S3 Gateway (minio)
//! - iSCSI Target (tgt)
//! - Rsync (rsyncd)

#[cfg(feature = "iscsi-target")]
pub mod iscsi;
#[cfg(feature = "rsync-server")]
pub mod rsync;
#[cfg(feature = "s3-gateway")]
pub mod s3;
#[cfg(feature = "timemachine")]
pub mod timemachine;

use crate::nas::privops;
use crate::nas::ServiceStatus;
use horcrux_common::{Error, Result};
use serde::{Deserialize, Serialize};

/// NAS service types
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum NasService {
    /// Samba SMB daemon
    Smbd,
    /// NetBIOS name service daemon
    Nmbd,
    /// Winbind daemon for AD/domain support
    Winbindd,
    /// NFS server
    NfsServer,
    /// RPC portmapper
    Rpcbind,
    /// NFS mount daemon
    Mountd,
    /// Netatalk (AFP)
    Netatalk,
    /// ProFTPD
    Proftpd,
    /// OpenSSH (for SFTP)
    Sshd,
    /// MinIO (S3 gateway)
    Minio,
    /// iSCSI target (LIO's `target` unit)
    Target,
    /// Rsync daemon
    Rsyncd,
}

impl NasService {
    /// Get all NAS services
    pub fn all() -> Vec<NasService> {
        vec![
            NasService::Smbd,
            NasService::Nmbd,
            NasService::Winbindd,
            NasService::NfsServer,
            NasService::Rpcbind,
            NasService::Mountd,
            NasService::Netatalk,
            NasService::Proftpd,
            NasService::Sshd,
            // MinIO is not an init-system service: Horcrux supervises it
            // itself (NAS > S3 Gateway, services::s3).
            NasService::Target,
            NasService::Rsyncd,
        ]
    }

    /// Get the systemd/OpenRC service name
    pub fn service_name(&self) -> &'static str {
        match self {
            NasService::Smbd => "smbd",
            NasService::Nmbd => "nmbd",
            NasService::Winbindd => "winbindd",
            NasService::NfsServer => "nfs-server",
            NasService::Rpcbind => "rpcbind",
            NasService::Mountd => "nfs-mountd",
            NasService::Netatalk => "netatalk",
            NasService::Proftpd => "proftpd",
            NasService::Sshd => "sshd",
            NasService::Minio => "minio",
            NasService::Target => "target",
            NasService::Rsyncd => "rsyncd",
        }
    }

    /// Get the OpenRC service name (may differ from systemd)
    pub fn openrc_name(&self) -> &'static str {
        match self {
            NasService::Smbd => "samba",
            NasService::Nmbd => "samba",
            NasService::Winbindd => "samba",
            NasService::NfsServer => "nfs",
            NasService::Rpcbind => "rpcbind",
            NasService::Mountd => "nfs",
            NasService::Netatalk => "netatalk",
            NasService::Proftpd => "proftpd",
            NasService::Sshd => "sshd",
            NasService::Minio => "minio",
            NasService::Target => "target",
            NasService::Rsyncd => "rsyncd",
        }
    }
}

impl std::fmt::Display for NasService {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.service_name())
    }
}

/// Service action
pub enum ServiceAction {
    Start,
    Stop,
    Restart,
    Reload,
    Enable,
    Disable,
}

impl ServiceAction {
    fn as_str(&self) -> &'static str {
        match self {
            ServiceAction::Start => "start",
            ServiceAction::Stop => "stop",
            ServiceAction::Restart => "restart",
            ServiceAction::Reload => "reload",
            ServiceAction::Enable => "enable",
            ServiceAction::Disable => "disable",
        }
    }
}

/// Init system type
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InitSystem {
    Systemd,
    OpenRC,
}

/// Detect the init system
pub fn detect_init_system() -> InitSystem {
    if std::path::Path::new("/run/systemd/system").exists() {
        InitSystem::Systemd
    } else {
        InitSystem::OpenRC
    }
}

/// The unit the helper knows a NAS service by (its policy list and the init scripts of both init systems).
pub fn unit_name(service: &NasService) -> &'static str {
    match service {
        NasService::Winbindd => "winbind",
        NasService::Rsyncd => "rsync",
        NasService::Target => "target",
        s => s.service_name(),
    }
}

/// Manage a NAS service
pub async fn manage_service(service: &NasService, action: ServiceAction) -> Result<()> {
    use horcrux_helper::proto::ServiceVerb;
    let verb = match action {
        ServiceAction::Start => ServiceVerb::Start,
        ServiceAction::Stop => ServiceVerb::Stop,
        ServiceAction::Restart => ServiceVerb::Restart,
        ServiceAction::Reload => ServiceVerb::Reload,
        ServiceAction::Enable => ServiceVerb::BootEnable,
        ServiceAction::Disable => ServiceVerb::BootDisable,
    };
    if privops::service(unit_name(service), verb).await? {
        Ok(())
    } else {
        Err(Error::Internal(format!(
            "{} {} failed",
            action.as_str(),
            service.service_name()
        )))
    }
}

/// Get service status
pub async fn get_service_status(service: &NasService) -> Result<ServiceStatus> {
    let (running, enabled, pid) = get_init_status(service).await?;

    // Get uptime and connections based on service type
    let (uptime_seconds, connections) = match service {
        #[cfg(feature = "smb")]
        NasService::Smbd => get_smb_stats().await.unwrap_or((None, 0)),
        #[cfg(feature = "nfs-server")]
        NasService::NfsServer => get_nfs_stats().await.unwrap_or((None, 0)),
        _ => (None, 0),
    };

    Ok(ServiceStatus {
        service: *service,
        running,
        enabled,
        pid,
        uptime_seconds,
        connections,
        last_error: None,
    })
}

/// Check if a service is currently running by its raw unit name (through the helper's service control).
pub async fn is_service_running(name: &str) -> bool {
    privops::running(name).await
}

/// Running, enabled at boot, and the pid from the service's pid file.
async fn get_init_status(service: &NasService) -> Result<(bool, bool, Option<u32>)> {
    use horcrux_helper::proto::ServiceVerb;
    let unit = unit_name(service);
    let is_active = privops::running(unit).await;
    let is_enabled = match privops::call(horcrux_helper::proto::Op::ServiceControl {
        unit: serde_json::from_value(unit.into()).map_err(|e| Error::Internal(e.to_string()))?,
        verb: ServiceVerb::BootEnabled,
    })
    .await
    {
        // OpenRC answers the whole `rc-update show` table
        Ok(v) if detect_init_system() == InitSystem::OpenRC => v["stdout"]
            .as_str()
            .is_some_and(|t| t.contains(service.openrc_name())),
        Ok(v) => v["ok"] == true,
        Err(_) => false,
    };
    let pid = tokio::fs::read_to_string(format!("/var/run/{}.pid", service.openrc_name()))
        .await
        .ok()
        .and_then(|s| s.trim().parse::<u32>().ok());
    Ok((is_active, is_enabled, pid))
}

/// Get SMB statistics
#[cfg(feature = "smb")]
async fn get_smb_stats() -> Result<(Option<u64>, u32)> {
    let output = privops::probe("smbstatus", &["--shares", "--json"])
        .await
        .ok();

    if let Some(output) = output {
        if output.status.success() {
            // Parse JSON output to count connections
            let stdout = String::from_utf8_lossy(&output.stdout);
            let connections = stdout.matches("\"pid\"").count() as u32;
            return Ok((None, connections));
        }
    }

    Ok((None, 0))
}

/// Get NFS statistics
#[cfg(feature = "nfs-server")]
async fn get_nfs_stats() -> Result<(Option<u64>, u32)> {
    // Count NFS clients from /proc/fs/nfsd/clients
    let clients_dir = std::path::Path::new("/proc/fs/nfsd/clients");
    if clients_dir.exists() {
        if let Ok(entries) = std::fs::read_dir(clients_dir) {
            let count = entries.count() as u32;
            return Ok((None, count));
        }
    }

    Ok((None, 0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_service_names() {
        assert_eq!(NasService::Smbd.service_name(), "smbd");
        assert_eq!(NasService::NfsServer.service_name(), "nfs-server");
        assert_eq!(NasService::Minio.service_name(), "minio");
    }

    #[test]
    fn test_openrc_names() {
        // Samba has different OpenRC naming
        assert_eq!(NasService::Smbd.openrc_name(), "samba");
        assert_eq!(NasService::NfsServer.openrc_name(), "nfs");
    }

    #[test]
    fn test_all_services() {
        let all = NasService::all();
        assert!(all.len() >= 11);
        assert!(
            !all.contains(&NasService::Minio),
            "MinIO is supervised by the S3 gateway, not the init system"
        );
        assert!(all.contains(&NasService::Smbd));
    }
}
