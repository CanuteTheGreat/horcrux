#![allow(clippy::if_same_then_else)]
//! iSCSI Target module
//!
//! Manages iSCSI targets for block-level storage access.
//! LIO (Linux-IO Target, `targetcli`) is the only backend; every change goes through the privileged helper.

use crate::nas::hx;
use crate::nas::privops;
use horcrux_common::{Error, Result};
use horcrux_helper::proto::{
    ChapSecret, ChapUser, IscsiChap, IscsiIqn, Op, ServiceVerb, TargetGlobal, TargetVerb, ZfsName,
    ZfsProp, ZfsPropValue,
};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// iSCSI backend implementation: LIO only (a saved `tgtd` setting reads as LIO)
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum IscsiBackend {
    /// LIO - Linux-IO Target (kernel-based)
    #[default]
    #[serde(alias = "tgtd")]
    Lio,
}

/// Global iSCSI configuration
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IscsiGlobalConfig {
    /// Backend implementation
    pub backend: IscsiBackend,
    /// iSNS server address (for automatic discovery)
    pub isns_server: Option<String>,
    /// Discovery authentication enabled
    pub discovery_auth: bool,
    /// Discovery CHAP username
    pub discovery_username: Option<String>,
    /// Discovery CHAP password
    pub discovery_password: Option<String>,
    /// Default portal group tag
    pub default_portal_tag: u32,
    /// Enable header digest
    pub header_digest: bool,
    /// Enable data digest
    pub data_digest: bool,
    /// Max connections per session
    pub max_connections: u32,
    /// Max burst length (bytes)
    pub max_burst_length: u32,
    /// First burst length (bytes)
    pub first_burst_length: u32,
    /// Max receive data segment length (bytes)
    pub max_recv_data_segment_length: u32,
    /// Max outstanding R2T
    pub max_outstanding_r2t: u32,
    /// Immediate data enabled
    pub immediate_data: bool,
    /// Initial R2T disabled
    pub initial_r2t: bool,
    /// Default time to wait (seconds)
    pub default_time_to_wait: u32,
    /// Default time to retain (seconds)
    pub default_time_to_retain: u32,
}

impl Default for IscsiGlobalConfig {
    fn default() -> Self {
        Self {
            backend: IscsiBackend::default(),
            isns_server: None,
            discovery_auth: false,
            discovery_username: None,
            discovery_password: None,
            default_portal_tag: 1,
            header_digest: false,
            data_digest: false,
            max_connections: 8,
            max_burst_length: 16776192,
            first_burst_length: 262144,
            max_recv_data_segment_length: 262144,
            max_outstanding_r2t: 1,
            immediate_data: true,
            initial_r2t: true,
            default_time_to_wait: 2,
            default_time_to_retain: 20,
        }
    }
}

/// iSCSI Target configuration
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IscsiTarget {
    /// Target IQN (iSCSI Qualified Name)
    pub iqn: String,
    /// Target alias (friendly name)
    pub alias: Option<String>,
    /// Enabled
    pub enabled: bool,
    /// LUNs attached to this target
    pub luns: Vec<IscsiLun>,
    /// Initiator ACLs
    pub acls: Vec<IscsiAcl>,
    /// CHAP authentication
    pub chap: Option<ChapAuth>,
    /// Mutual CHAP (bidirectional)
    pub mutual_chap: Option<ChapAuth>,
    /// Portal groups
    pub portals: Vec<IscsiPortal>,
    /// Target parameters
    pub params: Option<TargetParams>,
    /// Created at
    pub created_at: i64,
    /// Modified at
    pub modified_at: i64,
    /// Description
    pub description: Option<String>,
}

impl Default for IscsiTarget {
    fn default() -> Self {
        Self {
            iqn: String::new(),
            alias: None,
            enabled: true,
            luns: vec![],
            acls: vec![],
            chap: None,
            mutual_chap: None,
            portals: vec![IscsiPortal::default()],
            params: None,
            created_at: chrono::Utc::now().timestamp(),
            modified_at: chrono::Utc::now().timestamp(),
            description: None,
        }
    }
}

/// iSCSI Portal (network endpoint)
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IscsiPortal {
    /// IP address to listen on
    pub ip: String,
    /// TCP port (default 3260)
    pub port: u16,
    /// Portal group tag
    pub tag: u32,
}

impl Default for IscsiPortal {
    fn default() -> Self {
        Self {
            ip: "0.0.0.0".to_string(),
            port: 3260,
            tag: 1,
        }
    }
}

/// Target-specific parameters
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct TargetParams {
    /// Maximum connections
    pub max_connections: Option<u32>,
    /// Immediate data
    pub immediate_data: Option<bool>,
    /// Initial R2T
    pub initial_r2t: Option<bool>,
    /// Max burst length
    pub max_burst_length: Option<u32>,
    /// First burst length
    pub first_burst_length: Option<u32>,
    /// Max outstanding R2T
    pub max_outstanding_r2t: Option<u32>,
    /// Max receive data segment
    pub max_recv_data_segment: Option<u32>,
    /// Data sequence in order
    pub data_pdu_in_order: Option<bool>,
    /// Data sequence in order
    pub data_sequence_in_order: Option<bool>,
    /// Error recovery level
    pub error_recovery_level: Option<u32>,
    /// Queue depth
    pub queue_depth: Option<u32>,
}

/// iSCSI LUN
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IscsiLun {
    /// LUN ID
    pub lun_id: u32,
    /// Backing store path (zvol or file)
    pub path: String,
    /// LUN type
    pub lun_type: LunType,
    /// Size in bytes
    pub size_bytes: u64,
    /// Sector size (512 or 4096)
    pub sector_size: u32,
    /// Read-only
    pub read_only: bool,
    /// Write cache enabled
    pub write_cache: bool,
    /// Serial number
    pub serial: Option<String>,
    /// Vendor ID
    pub vendor_id: Option<String>,
    /// Product ID
    pub product_id: Option<String>,
    /// SCSI device type
    pub device_type: ScsiDeviceType,
    /// Thin provisioning (for file-backed)
    pub thin_provisioning: bool,
}

impl Default for IscsiLun {
    fn default() -> Self {
        Self {
            lun_id: 0,
            path: String::new(),
            lun_type: LunType::Block,
            size_bytes: 0,
            sector_size: 512,
            read_only: false,
            write_cache: true,
            serial: None,
            vendor_id: Some("HORCRUX".to_string()),
            product_id: Some("iSCSI LUN".to_string()),
            device_type: ScsiDeviceType::Disk,
            thin_provisioning: false,
        }
    }
}

/// LUN backing store type
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LunType {
    /// Block device (zvol, LVM LV)
    Block,
    /// File-backed (sparse file)
    File,
    /// RAMDISK (for testing)
    Ramdisk,
    /// Pass-through to existing block device
    Passthrough,
}

/// SCSI device type
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ScsiDeviceType {
    /// Disk (TYPE_DISK)
    Disk,
    /// Tape (TYPE_TAPE)
    Tape,
    /// CD/DVD (TYPE_ROM)
    Cdrom,
    /// Pass-through
    Passthrough,
}

/// iSCSI initiator ACL
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct IscsiAcl {
    /// Initiator IQN pattern
    pub initiator_iqn: String,
    /// Allowed
    pub allowed: bool,
    /// LUN mapping (optional, if not set all LUNs visible)
    pub lun_mapping: Option<HashMap<u32, u32>>,
    /// Initiator-specific CHAP
    pub chap: Option<ChapAuth>,
}

/// CHAP authentication
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChapAuth {
    /// Username
    pub username: String,
    /// Password
    #[serde(skip_serializing)]
    pub password: String,
}

/// iSCSI session info
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IscsiSession {
    /// Session ID
    pub sid: u32,
    /// Initiator IQN
    pub initiator: String,
    /// Target IQN
    pub target: String,
    /// Connection info
    pub connections: Vec<IscsiConnection>,
    /// Session state
    pub state: SessionState,
    /// TSIH (Target Session Identifying Handle)
    pub tsih: u32,
    /// Connected at
    pub connected_at: i64,
    /// Read bytes
    pub read_bytes: u64,
    /// Write bytes
    pub write_bytes: u64,
    /// Commands processed
    pub commands: u64,
}

/// iSCSI connection info
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IscsiConnection {
    /// Connection ID
    pub cid: u32,
    /// Initiator IP address
    pub initiator_ip: String,
    /// Initiator port
    pub initiator_port: u16,
    /// Target IP address
    pub target_ip: String,
    /// Target port
    pub target_port: u16,
    /// Connection state
    pub state: ConnectionState,
    /// Header digest enabled
    pub header_digest: bool,
    /// Data digest enabled
    pub data_digest: bool,
}

/// Session state
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SessionState {
    Active,
    Failed,
    Blocked,
    Unknown,
}

/// Connection state
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ConnectionState {
    /// Normal operation
    Logged,
    /// Negotiating
    Login,
    /// Logging out
    Logout,
    /// Cleanup
    Cleanup,
    /// Unknown
    Unknown,
}

/// iSCSI target info (runtime status)
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IscsiTargetInfo {
    /// Target ID
    pub tid: u32,
    /// Target IQN
    pub iqn: String,
    /// Alias
    pub alias: Option<String>,
    /// Enabled
    pub enabled: bool,
    /// LUNs attached
    pub luns: Vec<IscsiLunInfo>,
    /// Active sessions
    pub sessions: u32,
    /// Total read bytes
    pub read_bytes: u64,
    /// Total write bytes
    pub write_bytes: u64,
    /// Initiators allowed to log in (`ALL` = any initiator)
    #[serde(default)]
    pub acls: Vec<String>,
}

/// iSCSI LUN info (runtime status)
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IscsiLunInfo {
    /// LUN ID
    pub lun_id: u32,
    /// Backing store path
    pub path: String,
    /// Size in bytes
    pub size_bytes: u64,
    /// Type
    pub lun_type: String,
    /// Online
    pub online: bool,
    /// Read bytes
    pub read_bytes: u64,
    /// Write bytes
    pub write_bytes: u64,
}

/// iSCSI service status
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IscsiStatus {
    /// Service running
    pub running: bool,
    /// Backend type
    pub backend: IscsiBackend,
    /// Version
    pub version: Option<String>,
    /// Number of targets
    pub target_count: u32,
    /// Number of active sessions
    pub session_count: u32,
    /// Total LUNs across all targets
    pub total_luns: u32,
    /// Total storage size
    pub total_size_bytes: u64,
    /// iSNS registered
    pub isns_registered: bool,
    /// Listening portals
    pub portals: Vec<IscsiPortal>,
}

/// Create LUN options
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateLunOptions {
    /// Size in bytes
    pub size_bytes: u64,
    /// LUN type
    pub lun_type: LunType,
    /// For ZFS zvol: pool name
    pub zfs_pool: Option<String>,
    /// For file-backed: directory
    pub file_dir: Option<String>,
    /// Sparse (thin provisioned)
    pub sparse: bool,
    /// Sector size
    pub sector_size: u32,
    /// Block size (for zvol)
    pub block_size: Option<u32>,
    /// Compression (for zvol)
    pub compression: Option<String>,
}

impl Default for CreateLunOptions {
    fn default() -> Self {
        Self {
            size_bytes: 10 * 1024 * 1024 * 1024, // 10GB
            lun_type: LunType::Block,
            zfs_pool: None,
            file_dir: Some("/var/lib/iscsi".to_string()),
            sparse: true,
            sector_size: 512,
            block_size: None,
            compression: None,
        }
    }
}

/// iSCSI Target Manager: every change goes through the helper's typed target operations (`NasTarget`, `NasTargetGlobal`, the SAN
/// LUN operations and the ZFS volume operations); this crate runs no program for it.
pub struct IscsiTargetManager {
    config: IscsiGlobalConfig,
}

fn iqn_of(s: &str) -> Result<IscsiIqn> {
    IscsiIqn::new(s).map_err(hx::bad)
}

fn lun16(id: u32) -> Result<u16> {
    u16::try_from(id).map_err(|_| Error::Validation("LUN id must be 0-65535".to_string()))
}

async fn step(iqn: &str, verb: TargetVerb) -> Result<serde_json::Value> {
    hx::call(Op::NasTarget {
        iqn: iqn_of(iqn)?,
        verb,
    })
    .await
}

impl IscsiTargetManager {
    /// Create a new iSCSI target manager
    pub fn new() -> Self {
        Self {
            config: IscsiGlobalConfig::default(),
        }
    }

    /// Create with specific configuration
    pub fn with_config(config: IscsiGlobalConfig) -> Self {
        Self { config }
    }

    /// Set global configuration
    pub fn set_config(&mut self, config: IscsiGlobalConfig) {
        self.config = config;
    }

    /// Generate IQN for a target
    pub fn generate_iqn(name: &str) -> String {
        let now = chrono::Utc::now();
        format!(
            "iqn.{}.com.horcrux:{}",
            now.format("%Y-%m"),
            name.to_lowercase().replace([' ', '_'], "-")
        )
    }

    /// Validate IQN format
    pub fn validate_iqn(iqn: &str) -> Result<()> {
        if !iqn.starts_with("iqn.") && !iqn.starts_with("eui.") && !iqn.starts_with("naa.") {
            return Err(Error::Validation(
                "IQN must start with iqn., eui., or naa.".to_string(),
            ));
        }
        if iqn.len() > 223 {
            return Err(Error::Validation(
                "IQN exceeds maximum length of 223 characters".to_string(),
            ));
        }
        Ok(())
    }

    /// The only backend is LIO (`targetcli`); the tgtd backend is gone.
    pub async fn detect_backend() -> IscsiBackend {
        IscsiBackend::Lio
    }

    // ==================== Target Operations ====================

    /// Create a target
    pub async fn create_target(&self, target: &IscsiTarget) -> Result<u32> {
        Self::validate_iqn(&target.iqn)?;
        step(&target.iqn, TargetVerb::Create).await?;
        for lun in &target.luns {
            self.add_lun(&target.iqn, lun).await?;
        }
        for acl in &target.acls {
            if acl.allowed {
                self.set_acl(&target.iqn, &acl.initiator_iqn).await?;
            }
        }
        Ok(1) // LIO doesn't use TIDs the same way
    }

    /// Delete a target
    pub async fn delete_target(&self, iqn: &str) -> Result<()> {
        step(iqn, TargetVerb::Delete).await.map(|_| ())
    }

    /// Enable/disable a target
    pub async fn set_target_enabled(&self, iqn: &str, enabled: bool) -> Result<()> {
        step(iqn, TargetVerb::Enable { on: enabled })
            .await
            .map(|_| ())
    }

    /// List all targets
    pub async fn list_targets(&self) -> Result<Vec<IscsiTargetInfo>> {
        Ok(
            match hx::text(Op::NasTargetGlobal {
                step: TargetGlobal::List,
            })
            .await
            {
                Some(t) => self.parse_lio_targets(&t),
                None => Vec::new(),
            },
        )
    }

    /// Parse LIO target output
    fn parse_lio_targets(&self, output: &str) -> Vec<IscsiTargetInfo> {
        let mut targets = Vec::new();
        let mut tid = 0u32;

        for line in output.lines() {
            let line = line.trim();
            if line.contains("iqn.") {
                // Extract IQN from targetcli output
                let parts: Vec<&str> = line.split_whitespace().collect();
                for part in parts {
                    if part.starts_with("iqn.") || part.contains(":iqn.") {
                        let iqn = if part.contains(':') {
                            part.split(':')
                                .find(|s| s.starts_with("iqn."))
                                .unwrap_or(part)
                        } else {
                            part
                        };
                        tid += 1;
                        targets.push(IscsiTargetInfo {
                            tid,
                            iqn: iqn.trim_end_matches(']').trim_end_matches('/').to_string(),
                            alias: None,
                            enabled: true,
                            luns: Vec::new(),
                            sessions: 0,
                            read_bytes: 0,
                            write_bytes: 0,
                            acls: Vec::new(),
                        });
                        break;
                    }
                }
            }
        }

        targets
    }

    /// Get target by IQN
    pub async fn get_target(&self, iqn: &str) -> Result<IscsiTargetInfo> {
        let targets = self.list_targets().await?;
        let mut target = targets
            .into_iter()
            .find(|t| t.iqn == iqn)
            .ok_or_else(|| Error::NotFound(format!("Target '{}' not found", iqn)))?;
        target.acls = self.list_acls_lio(iqn).await;
        Ok(target)
    }

    /// Initiators with an ACL on a LIO target (`targetcli .../acls ls`)
    async fn list_acls_lio(&self, iqn: &str) -> Vec<String> {
        let Ok(iqn) = iqn_of(iqn) else {
            return Vec::new();
        };
        let Some(text) = hx::text(Op::NasTarget {
            iqn,
            verb: TargetVerb::AclList,
        })
        .await
        else {
            return Vec::new();
        };
        text.lines()
            .filter_map(|l| l.trim().strip_prefix("o- "))
            .map(|l| l.split_whitespace().next().unwrap_or("").to_string())
            .filter(|n| n.starts_with("iqn.") || n.starts_with("eui.") || n.starts_with("naa."))
            .collect()
    }

    // ==================== LUN Operations ====================

    /// Add LUN to target. A file LUN is a new image the helper makes below its target root (the `path` is not used); a block LUN
    /// is a zvol the helper manages.
    pub async fn add_lun(&self, iqn: &str, lun: &IscsiLun) -> Result<()> {
        let id = lun16(lun.lun_id)?;
        match lun.lun_type {
            LunType::File => {
                hx::call(Op::TargetLunCreate {
                    iqn: iqn_of(iqn)?,
                    lun_id: id,
                    size_bytes: lun.size_bytes,
                })
                .await?;
                // the SAN operation saves nothing itself
                hx::call(Op::NasTargetGlobal {
                    step: TargetGlobal::Save,
                })
                .await
                .map(|_| ())
            }
            LunType::Block => {
                let zvol = lun.path.strip_prefix("/dev/zvol/").ok_or_else(|| {
                    Error::Validation("a block LUN is a zvol (/dev/zvol/POOL/NAME)".to_string())
                })?;
                step(
                    iqn,
                    TargetVerb::LunBlock {
                        lun_id: id,
                        zvol: ZfsName::new(zvol).map_err(hx::bad)?,
                    },
                )
                .await
                .map(|_| ())
            }
            LunType::Ramdisk | LunType::Passthrough => Err(Error::Validation(
                "ramdisk and pass-through LUNs are not offered: use a zvol or an image file"
                    .to_string(),
            )),
        }
    }

    /// Remove LUN from target, and its backstore (and image file)
    pub async fn remove_lun(&self, iqn: &str, lun_id: u32) -> Result<()> {
        let id = lun16(lun_id)?;
        step(iqn, TargetVerb::LunRemove { lun_id: id }).await?;
        step(iqn, TargetVerb::BackingRemove { lun_id: id })
            .await
            .map(|_| ())
    }

    /// Create a new LUN backing store (a zvol; a file LUN is made by `add_lun`)
    pub async fn create_lun_backing(
        &self,
        name: &str,
        options: &CreateLunOptions,
    ) -> Result<String> {
        match options.lun_type {
            LunType::Block => {
                let pool = options.zfs_pool.as_deref().ok_or_else(|| {
                    Error::Validation("ZFS pool required for block LUN".to_string())
                })?;
                if options.block_size.is_some() {
                    return Err(Error::Validation(
                        "a zvol block size is not offered".to_string(),
                    ));
                }
                let zvol_name = format!("{}/iscsi-{}", pool, name);
                let ds = ZfsName::new(&zvol_name).map_err(hx::bad)?;
                hx::call(Op::ZfsVolumeCreate {
                    dataset: ds.clone(),
                    size_bytes: options.size_bytes,
                    sparse: options.sparse,
                    vm_id: None,
                })
                .await?;
                if let Some(ref comp) = options.compression {
                    hx::call(Op::ZfsSetProp {
                        dataset: ds,
                        prop: ZfsProp::Compression,
                        value: ZfsPropValue::new(comp).map_err(hx::bad)?,
                    })
                    .await?;
                }
                Ok(format!("/dev/zvol/{}", zvol_name))
            }
            LunType::File => {
                let dir = options.file_dir.as_deref().unwrap_or("/var/lib/iscsi");
                Ok(format!("{}/{}.img", dir, name))
            }
            _ => Err(Error::Validation(
                "Unsupported LUN type for creation".to_string(),
            )),
        }
    }

    /// Delete LUN backing store (a zvol; an image file goes with `remove_lun`)
    pub async fn delete_lun_backing(&self, path: &str) -> Result<()> {
        if let Some(zvol) = path.strip_prefix("/dev/zvol/") {
            hx::call(Op::ZfsDestroy {
                dataset: ZfsName::new(zvol).map_err(hx::bad)?,
                recursive: false,
            })
            .await?;
        }
        Ok(())
    }

    // ==================== ACL Operations ====================

    /// Set initiator ACL
    pub async fn set_acl(&self, iqn: &str, initiator_iqn: &str) -> Result<()> {
        step(
            iqn,
            TargetVerb::Acl {
                initiator: iqn_of(initiator_iqn)?,
                add: true,
            },
        )
        .await
        .map(|_| ())
    }

    /// Remove ACL
    pub async fn remove_acl(&self, iqn: &str, initiator_iqn: &str) -> Result<()> {
        step(
            iqn,
            TargetVerb::Acl {
                initiator: iqn_of(initiator_iqn)?,
                add: false,
            },
        )
        .await
        .map(|_| ())
    }

    // ==================== CHAP Operations ====================

    /// Set CHAP authentication (the secret goes to the helper, which gives it to `targetcli` on its standard input)
    pub async fn set_chap(&self, iqn: &str, chap: &ChapAuth, _is_outgoing: bool) -> Result<()> {
        step(
            iqn,
            TargetVerb::Chap {
                chap: IscsiChap {
                    user: ChapUser::new(&chap.username).map_err(hx::bad)?,
                    secret: ChapSecret::new(&chap.password).map_err(hx::bad)?,
                },
            },
        )
        .await
        .map(|_| ())
    }

    // ==================== Session Operations ====================

    /// List active sessions (LIO's own listing has no parser yet: none are reported)
    pub async fn list_sessions(&self) -> Result<Vec<IscsiSession>> {
        let _ = hx::text(Op::NasTargetGlobal {
            step: TargetGlobal::Sessions,
        })
        .await;
        Ok(Vec::new())
    }

    /// Disconnect a session: LIO has no single call for it, so the initiator's ACL is removed
    pub async fn disconnect_session(&self, iqn: &str, initiator_iqn: &str) -> Result<()> {
        self.remove_acl(iqn, initiator_iqn).await
    }

    // ==================== Service Management ====================

    /// Start iSCSI service (LIO's `target` unit)
    pub async fn start(&self) -> Result<()> {
        let _ = privops::service("target", ServiceVerb::Start).await;
        Ok(())
    }

    /// Stop iSCSI service
    pub async fn stop(&self) -> Result<()> {
        let _ = privops::service("target", ServiceVerb::Stop).await;
        Ok(())
    }

    /// Check if service is running
    pub async fn is_running(&self) -> bool {
        privops::running("target").await
    }

    /// Get service status
    pub async fn get_status(&self) -> Result<IscsiStatus> {
        let running = self.is_running().await;
        let targets = if running {
            self.list_targets().await.unwrap_or_default()
        } else {
            Vec::new()
        };
        let sessions = if running {
            self.list_sessions().await.unwrap_or_default()
        } else {
            Vec::new()
        };

        let total_luns: u32 = targets.iter().map(|t| t.luns.len() as u32).sum();
        let total_size: u64 = targets
            .iter()
            .flat_map(|t| t.luns.iter())
            .map(|l| l.size_bytes)
            .sum();

        Ok(IscsiStatus {
            running,
            backend: self.config.backend,
            version: None,
            target_count: targets.len() as u32,
            session_count: sessions.len() as u32,
            total_luns,
            total_size_bytes: total_size,
            isns_registered: self.config.isns_server.is_some(),
            portals: vec![IscsiPortal::default()],
        })
    }

    // ==================== Configuration Persistence ====================

    /// Restore the saved configuration of the system
    pub async fn restore_config(&self) -> Result<()> {
        hx::call(Op::NasTargetGlobal {
            step: TargetGlobal::Restore,
        })
        .await
        .map(|_| ())
    }
}

impl Default for IscsiTargetManager {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_generate_iqn() {
        let iqn = IscsiTargetManager::generate_iqn("test_storage");
        assert!(iqn.starts_with("iqn."));
        assert!(iqn.contains("com.horcrux:"));
        assert!(iqn.contains("test-storage"));
    }

    #[test]
    fn test_validate_iqn() {
        assert!(IscsiTargetManager::validate_iqn("iqn.2024-01.com.horcrux:storage").is_ok());
        assert!(IscsiTargetManager::validate_iqn("invalid").is_err());
    }

    #[test]
    fn test_default_config() {
        let config = IscsiGlobalConfig::default();
        assert_eq!(config.max_connections, 8);
        assert!(config.immediate_data);
    }
    #[test]
    fn test_default_lun() {
        let lun = IscsiLun::default();
        assert_eq!(lun.sector_size, 512);
        assert_eq!(lun.device_type, ScsiDeviceType::Disk);
        assert!(!lun.read_only);
    }

    #[test]
    fn test_create_lun_options() {
        let opts = CreateLunOptions::default();
        assert_eq!(opts.size_bytes, 10 * 1024 * 1024 * 1024);
        assert!(opts.sparse);
    }
}
