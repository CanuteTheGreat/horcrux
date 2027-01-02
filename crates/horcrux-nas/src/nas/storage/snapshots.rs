//! Snapshot management
//!
//! Handles ZFS snapshots, Btrfs snapshots, and LVM snapshots with
//! automatic scheduling, retention policies, and lifecycle management.

use crate::nas::hx;
use crate::nas::storage::NasSnapshot;
use chrono::Datelike;
use horcrux_common::{Error, Result};
use horcrux_helper::proto::{AbsPath, LvName, LvmWhat, Op, VgName, ZfsName};
#[cfg(feature = "nas-zfs")]
use horcrux_helper::proto::{HoldTag, NasZfsRead, SnapLabel, ZfsQuery};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
#[cfg(any(feature = "nas-btrfs", feature = "nas-lvm"))]
use std::path::Path;

#[cfg(feature = "nas-zfs")]
fn zname(s: &str) -> Result<ZfsName> {
    ZfsName::new(s).map_err(hx::bad)
}

/// `pool/ds@snap` (or `@snap` with a dataset at hand) into the two typed names.
#[cfg(feature = "nas-zfs")]
fn split_snap(full: &str) -> Result<(ZfsName, SnapLabel)> {
    let (d, s) = full
        .split_once('@')
        .ok_or_else(|| Error::Validation(format!("'{full}' is not a snapshot name")))?;
    Ok((zname(d)?, SnapLabel::new(s).map_err(hx::bad)?))
}

/// Snapshot type based on backend
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub enum SnapshotType {
    /// ZFS snapshot
    Zfs,
    /// Btrfs snapshot (subvolume)
    Btrfs,
    /// LVM snapshot
    Lvm,
}

/// Retention period type
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq)]
pub enum RetentionPeriod {
    /// Keep X most recent
    Count(u32),
    /// Keep for X hours
    Hours(u32),
    /// Keep for X days
    Days(u32),
    /// Keep for X weeks
    Weeks(u32),
    /// Keep for X months
    Months(u32),
    /// Keep for X years
    Years(u32),
}

/// Snapshot retention policy
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RetentionPolicy {
    /// Policy name
    pub name: String,
    /// Keep X hourly snapshots
    pub keep_hourly: Option<u32>,
    /// Keep X daily snapshots
    pub keep_daily: Option<u32>,
    /// Keep X weekly snapshots
    pub keep_weekly: Option<u32>,
    /// Keep X monthly snapshots
    pub keep_monthly: Option<u32>,
    /// Keep X yearly snapshots
    pub keep_yearly: Option<u32>,
    /// Minimum age before deletion (days)
    pub min_age_days: Option<u32>,
    /// Maximum age for any snapshot (days)
    pub max_age_days: Option<u32>,
    /// Protect snapshots with holds
    pub protect_holds: bool,
    /// Protect manually created snapshots
    pub protect_manual: bool,
}

impl Default for RetentionPolicy {
    fn default() -> Self {
        Self {
            name: "default".to_string(),
            keep_hourly: Some(24),
            keep_daily: Some(7),
            keep_weekly: Some(4),
            keep_monthly: Some(12),
            keep_yearly: Some(2),
            min_age_days: Some(1),
            max_age_days: Some(365),
            protect_holds: true,
            protect_manual: true,
        }
    }
}

/// Snapshot schedule configuration
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SnapshotSchedule {
    /// Schedule ID
    pub id: String,
    /// Schedule name
    pub name: String,
    /// Target dataset/volume pattern (supports wildcards)
    pub target: String,
    /// Create recursive snapshots
    pub recursive: bool,
    /// Cron expression for schedule
    pub cron_expression: String,
    /// Snapshot name prefix
    pub prefix: String,
    /// Retention policy to apply
    pub retention: RetentionPolicy,
    /// Whether schedule is enabled
    pub enabled: bool,
    /// Last run timestamp
    pub last_run: Option<i64>,
    /// Last run status
    pub last_status: Option<String>,
}

/// Snapshot operation result
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SnapshotOperationResult {
    /// Operation succeeded
    pub success: bool,
    /// Snapshots created
    pub created: Vec<String>,
    /// Snapshots deleted
    pub deleted: Vec<String>,
    /// Errors encountered
    pub errors: Vec<String>,
    /// Duration in milliseconds
    pub duration_ms: u64,
}

/// Snapshot manager
pub struct SnapshotManager {
    /// Detected snapshot type capability
    pub capabilities: Vec<SnapshotType>,
}

impl SnapshotManager {
    /// Create a new snapshot manager
    pub fn new() -> Self {
        Self {
            capabilities: Vec::new(),
        }
    }

    /// Detect available snapshot capabilities
    pub async fn detect_capabilities(&mut self) -> Result<Vec<SnapshotType>> {
        let mut caps = Vec::new();

        // Check ZFS
        if crate::nas::sysutil::command_exists_sync("zfs") {
            caps.push(SnapshotType::Zfs);
        }

        // Check Btrfs
        if crate::nas::sysutil::command_exists_sync("btrfs") {
            caps.push(SnapshotType::Btrfs);
        }

        // Check LVM
        if crate::nas::sysutil::command_exists_sync("lvcreate") {
            caps.push(SnapshotType::Lvm);
        }

        self.capabilities = caps.clone();
        Ok(caps)
    }

    /// Detect snapshot type for a given path/dataset
    pub async fn detect_type(&self, target: &str) -> Result<SnapshotType> {
        // Check if it's a ZFS dataset
        #[cfg(feature = "nas-zfs")]
        let zfs_exists = match ZfsName::new(target) {
            Ok(d) => hx::text(Op::ZfsQuery {
                query: ZfsQuery::Exists { dataset: d },
            })
            .await
            .is_some(),
            Err(_) => false,
        };
        #[cfg(not(feature = "nas-zfs"))]
        let zfs_exists = false;

        if zfs_exists {
            return Ok(SnapshotType::Zfs);
        }

        // Check if path is on Btrfs (the root directory of a subvolume, on a btrfs mount)
        if is_btrfs_subvolume(target) {
            return Ok(SnapshotType::Btrfs);
        }

        // Check if it's an LVM logical volume
        if lv_exists(target).await {
            return Ok(SnapshotType::Lvm);
        }

        Err(Error::NotFound(format!(
            "Cannot determine snapshot type for {}",
            target
        )))
    }
}

impl Default for SnapshotManager {
    fn default() -> Self {
        Self::new()
    }
}

/// List snapshots for a dataset
// With no snapshot-capable storage feature the dataset is not consulted.
#[cfg_attr(
    not(any(feature = "nas-zfs", feature = "nas-btrfs", feature = "nas-lvm")),
    allow(unused_variables)
)]
pub async fn list_snapshots(dataset: &str) -> Result<Vec<NasSnapshot>> {
    // Try ZFS first
    #[cfg(feature = "nas-zfs")]
    {
        if let Ok(snapshots) = list_zfs_snapshots(dataset).await {
            if !snapshots.is_empty() {
                return Ok(snapshots);
            }
        }
    }

    // Try Btrfs
    #[cfg(feature = "nas-btrfs")]
    {
        if let Ok(snapshots) = list_btrfs_snapshots(dataset).await {
            if !snapshots.is_empty() {
                return Ok(snapshots);
            }
        }
    }

    // Try LVM
    #[cfg(feature = "nas-lvm")]
    {
        if let Ok(snapshots) = list_lvm_snapshots(dataset).await {
            if !snapshots.is_empty() {
                return Ok(snapshots);
            }
        }
    }

    Ok(Vec::new())
}

/// List all snapshots (recursive)
pub async fn list_all_snapshots() -> Result<Vec<NasSnapshot>> {
    // Filled only by the storage backends compiled in.
    #[allow(unused_mut)]
    let mut all_snapshots = Vec::new();

    #[cfg(feature = "nas-zfs")]
    {
        // Every file system the policy names, with the snapshots below it (each snapshot once)
        let fs = hx::text(Op::ZfsQuery {
            query: ZfsQuery::Filesystems {},
        })
        .await
        .unwrap_or_default();
        let mut seen = std::collections::HashSet::new();
        for name in fs.lines().filter_map(|l| l.split('\t').next()) {
            let Ok(dataset) = zname(name) else { continue };
            let Some(stdout) = hx::text(Op::ZfsQuery {
                query: ZfsQuery::Snapshots { dataset },
            })
            .await
            else {
                continue;
            };
            for snapshot in parse_zfs_snapshot_list(&stdout) {
                if seen.insert(snapshot.full_name.clone()) {
                    all_snapshots.push(snapshot);
                }
            }
        }
        all_snapshots.sort_by_key(|s| s.created_at);
    }

    Ok(all_snapshots)
}

/// List ZFS snapshots
#[cfg(feature = "nas-zfs")]
async fn list_zfs_snapshots(dataset: &str) -> Result<Vec<NasSnapshot>> {
    let Some(stdout) = hx::text(Op::ZfsQuery {
        query: ZfsQuery::Snapshots {
            dataset: zname(dataset)?,
        },
    })
    .await
    else {
        return Ok(Vec::new());
    };
    let mut snapshots = Vec::new();

    for line in stdout.lines() {
        let parts: Vec<&str> = line.split('\t').collect();
        if parts.len() >= 4 {
            let full_name = parts[0].to_string();

            // Parse snapshot name from full_name (dataset@snapshot)
            let (parent_dataset, snap_name) = if let Some(idx) = full_name.find('@') {
                (
                    full_name[..idx].to_string(),
                    full_name[idx + 1..].to_string(),
                )
            } else {
                continue;
            };

            let used_bytes = super::parse_size(parts[1]).unwrap_or(0);
            let referenced_bytes = super::parse_size(parts[2]).unwrap_or(0);

            // Parse creation time (ZFS outputs in a specific format)
            let created_at = parse_zfs_timestamp(parts[3]).unwrap_or(0);

            // Check for holds
            let hold = check_snapshot_hold(&full_name).await.unwrap_or(false);

            snapshots.push(NasSnapshot {
                id: full_name.replace(['/', '@'], "_"),
                name: snap_name,
                full_name,
                dataset: parent_dataset,
                used_bytes,
                referenced_bytes,
                hold,
                created_at,
            });
        }
    }

    snapshots.sort_by_key(|s| s.created_at);
    Ok(snapshots)
}

/// Parse ZFS timestamp format
fn parse_zfs_timestamp(ts: &str) -> Option<i64> {
    // ZFS outputs timestamps like "Mon Oct 21 14:30 2024"
    // For simplicity, we'll just use the current approach
    // In production, use chrono to parse properly
    chrono::DateTime::parse_from_str(ts, "%a %b %d %H:%M %Y")
        .ok()
        .map(|dt| dt.timestamp())
        .or_else(|| {
            // Try Unix timestamp format
            ts.parse::<i64>().ok()
        })
}

/// Check if a snapshot has a hold
#[cfg(feature = "nas-zfs")]
async fn check_snapshot_hold(snapshot: &str) -> Result<bool> {
    let (dataset, snap) = split_snap(snapshot)?;
    Ok(hx::text(Op::ZfsNasRead {
        read: NasZfsRead::Holds { dataset, snap },
    })
    .await
    .is_some_and(|t| !t.trim().is_empty()))
}

/// Create a snapshot
pub async fn create_snapshot(dataset: &str, name: &str) -> Result<NasSnapshot> {
    #[cfg(feature = "nas-zfs")]
    {
        create_zfs_snapshot(dataset, name).await
    }

    #[cfg(not(feature = "nas-zfs"))]
    {
        let _ = (dataset, name);
        Err(Error::Internal("ZFS not enabled".to_string()))
    }
}

/// Create a ZFS snapshot
#[cfg(feature = "nas-zfs")]
async fn create_zfs_snapshot(dataset: &str, name: &str) -> Result<NasSnapshot> {
    let full_name = format!("{}@{}", dataset, name);

    hx::call(Op::ZfsSnapshot {
        dataset: zname(dataset)?,
        snap: SnapLabel::new(name).map_err(hx::bad)?,
    })
    .await?;

    // Get the created snapshot
    let snapshots = list_zfs_snapshots(dataset).await?;
    snapshots
        .into_iter()
        .find(|s| s.full_name == full_name)
        .ok_or_else(|| Error::Internal("Snapshot created but not found".to_string()))
}

/// Delete a snapshot
pub async fn delete_snapshot(snapshot: &str) -> Result<()> {
    #[cfg(feature = "nas-zfs")]
    {
        let (dataset, snap) = split_snap(snapshot)?;
        hx::call(Op::ZfsSnapshotDestroy { dataset, snap }).await?;
    }

    #[cfg(not(feature = "nas-zfs"))]
    {
        let _ = snapshot;
    }

    Ok(())
}

/// Rollback to a snapshot
pub async fn rollback_snapshot(snapshot: &str) -> Result<()> {
    #[cfg(feature = "nas-zfs")]
    {
        let (dataset, snap) = split_snap(snapshot)?;
        hx::call(Op::ZfsRollback {
            dataset,
            snap,
            destroy_newer: true,
        })
        .await?;
    }

    #[cfg(not(feature = "nas-zfs"))]
    {
        let _ = snapshot;
    }

    Ok(())
}

/// Clone a snapshot to a new dataset
pub async fn clone_snapshot(snapshot: &str, target: &str) -> Result<()> {
    #[cfg(feature = "nas-zfs")]
    {
        let (dataset, snap) = split_snap(snapshot)?;
        hx::call(Op::ZfsClone {
            dataset,
            snap,
            target: zname(target)?,
        })
        .await?;
    }

    #[cfg(not(feature = "nas-zfs"))]
    {
        let _ = (snapshot, target);
    }

    Ok(())
}

/// Hold a snapshot (prevent deletion)
pub async fn hold_snapshot(snapshot: &str, tag: &str) -> Result<()> {
    #[cfg(feature = "nas-zfs")]
    {
        let (dataset, snap) = split_snap(snapshot)?;
        hx::call(Op::ZfsHold {
            dataset,
            snap,
            tag: HoldTag::new(tag).map_err(hx::bad)?,
            release: false,
        })
        .await?;
    }

    #[cfg(not(feature = "nas-zfs"))]
    {
        let _ = (snapshot, tag);
    }

    Ok(())
}

/// Release a snapshot hold
pub async fn release_hold(snapshot: &str, tag: &str) -> Result<()> {
    #[cfg(feature = "nas-zfs")]
    {
        let (dataset, snap) = split_snap(snapshot)?;
        hx::call(Op::ZfsHold {
            dataset,
            snap,
            tag: HoldTag::new(tag).map_err(hx::bad)?,
            release: true,
        })
        .await?;
    }

    #[cfg(not(feature = "nas-zfs"))]
    {
        let _ = (snapshot, tag);
    }

    Ok(())
}

/// Generate automatic snapshot name based on type
pub fn auto_snapshot_name(prefix: &str) -> String {
    let now = chrono::Utc::now();
    format!("{}-{}", prefix, now.format("%Y%m%d-%H%M%S"))
}

/// Parse ZFS snapshot list output
#[cfg(feature = "nas-zfs")]
fn parse_zfs_snapshot_list(output: &str) -> Vec<NasSnapshot> {
    let mut snapshots = Vec::new();

    for line in output.lines() {
        let parts: Vec<&str> = line.split('\t').collect();
        if parts.len() >= 4 {
            let full_name = parts[0].to_string();

            let (parent_dataset, snap_name) = if let Some(idx) = full_name.find('@') {
                (
                    full_name[..idx].to_string(),
                    full_name[idx + 1..].to_string(),
                )
            } else {
                continue;
            };

            let used_bytes = super::parse_size(parts[1]).unwrap_or(0);
            let referenced_bytes = super::parse_size(parts[2]).unwrap_or(0);
            let created_at = parse_zfs_timestamp(parts[3]).unwrap_or(0);

            snapshots.push(NasSnapshot {
                id: full_name.replace(['/', '@'], "_"),
                name: snap_name,
                full_name,
                dataset: parent_dataset,
                used_bytes,
                referenced_bytes,
                hold: false,
                created_at,
            });
        }
    }

    snapshots
}

// ============================================================================
// Btrfs Snapshot Functions
// ============================================================================

/// Is `path` the root of a Btrfs subvolume? (a directory with inode 256 on a mount of type btrfs)
#[cfg(any(feature = "nas-btrfs", feature = "nas-lvm"))]
fn is_btrfs_subvolume(path: &str) -> bool {
    use std::os::unix::fs::MetadataExt;
    let Ok(real) = std::fs::canonicalize(path) else {
        return false;
    };
    let Ok(m) = std::fs::metadata(&real) else {
        return false;
    };
    if !m.is_dir() || m.ino() != 256 {
        return false;
    }
    let mounts = std::fs::read_to_string("/proc/self/mounts").unwrap_or_default();
    mounts
        .lines()
        .filter_map(|l| {
            let mut f = l.split_whitespace();
            let (_, mp, ty) = (f.next()?, f.next()?, f.next()?);
            Some((mp.replace("\\040", " "), ty.to_string()))
        })
        .filter(|(mp, _)| real.starts_with(mp))
        .max_by_key(|(mp, _)| mp.len())
        .is_some_and(|(_, ty)| ty == "btrfs")
}

/// List Btrfs snapshots in a directory: the subvolumes directly below it (a subvolume's root directory has inode 256)
#[cfg(feature = "nas-btrfs")]
pub async fn list_btrfs_snapshots(subvolume: &str) -> Result<Vec<NasSnapshot>> {
    use std::os::unix::fs::MetadataExt;
    let mut snapshots = Vec::new();
    let Ok(rd) = std::fs::read_dir(subvolume) else {
        return Ok(Vec::new());
    };
    for e in rd.flatten() {
        let Ok(m) = std::fs::symlink_metadata(e.path()) else {
            continue;
        };
        if m.is_dir() && m.ino() == 256 {
            if let Ok(info) = get_btrfs_snapshot_info(&e.path().to_string_lossy()).await {
                snapshots.push(info);
            }
        }
    }
    Ok(snapshots)
}

/// The bytes of the files below a directory (symbolic links are not followed; what cannot be read counts for nothing)
#[cfg(feature = "nas-btrfs")]
fn tree_bytes(p: &Path, depth: u32) -> u64 {
    use std::os::unix::fs::MetadataExt;
    let Ok(m) = std::fs::symlink_metadata(p) else {
        return 0;
    };
    if m.is_dir() && depth < 64 {
        let Ok(rd) = std::fs::read_dir(p) else {
            return 0;
        };
        rd.flatten().map(|e| tree_bytes(&e.path(), depth + 1)).sum()
    } else {
        m.size()
    }
}

/// Get Btrfs snapshot info
#[cfg(feature = "nas-btrfs")]
async fn get_btrfs_snapshot_info(path: &str) -> Result<NasSnapshot> {
    let m = std::fs::metadata(path)
        .map_err(|e| Error::Internal(format!("Failed to get snapshot info: {e}")))?;
    let name = Path::new(path)
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_default();
    let created_at = m
        .created()
        .or_else(|_| m.modified())
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let p = path.to_string();
    let du_output = tokio::task::spawn_blocking(move || tree_bytes(Path::new(&p), 0))
        .await
        .unwrap_or(0);

    Ok(NasSnapshot {
        id: path.replace('/', "_"),
        name: name.clone(),
        full_name: path.to_string(),
        dataset: Path::new(path)
            .parent()
            .map(|p| p.to_string_lossy().to_string())
            .unwrap_or_default(),
        used_bytes: du_output,
        referenced_bytes: du_output,
        hold: false,
        created_at,
    })
}

/// Create a Btrfs snapshot (of a subvolume the helper made, below a write root of its policy)
#[cfg(feature = "nas-btrfs")]
pub async fn create_btrfs_snapshot(
    source: &str,
    dest: &str,
    readonly: bool,
) -> Result<NasSnapshot> {
    hx::call(Op::BtrfsSnapshot {
        source: AbsPath::new(source).map_err(hx::bad)?,
        dest: AbsPath::new(dest).map_err(hx::bad)?,
        readonly,
    })
    .await?;
    get_btrfs_snapshot_info(dest).await
}

/// Delete a Btrfs snapshot
#[cfg(feature = "nas-btrfs")]
pub async fn delete_btrfs_snapshot(path: &str) -> Result<()> {
    hx::call(Op::BtrfsSubvolDelete {
        path: AbsPath::new(path).map_err(hx::bad)?,
    })
    .await
    .map(|_| ())
}

// ============================================================================
// LVM Snapshot Functions
// ============================================================================

/// `vg/lv` or `/dev/vg/lv` as the two typed names
fn vg_lv(path: &str) -> Result<(VgName, LvName)> {
    let t = path.strip_prefix("/dev/").unwrap_or(path);
    let (vg, lv) = t
        .split_once('/')
        .ok_or_else(|| Error::Validation(format!("'{path}' is not VG/LV")))?;
    Ok((
        VgName::new(vg).map_err(hx::bad)?,
        LvName::new(lv).map_err(hx::bad)?,
    ))
}

/// Is `path` a logical volume (`/dev/VG/LV`)?
async fn lv_exists(path: &str) -> bool {
    if !path.starts_with("/dev/") {
        return false;
    }
    let Ok((vg, lv)) = vg_lv(path) else {
        return false;
    };
    hx::text(Op::LvmQuery {
        query: LvmWhat::Lvs { vg },
    })
    .await
    .is_some_and(|t| {
        t.lines()
            .any(|l| l.trim().split('|').next() == Some(lv.as_str()))
    })
}

/// List LVM snapshots (the helper's listing has no creation time: it reads as 0)
#[cfg(feature = "nas-lvm")]
pub async fn list_lvm_snapshots(volume_group: &str) -> Result<Vec<NasSnapshot>> {
    let vg =
        VgName::new(volume_group.strip_prefix("/dev/").unwrap_or(volume_group)).map_err(hx::bad)?;
    let Some(stdout) = hx::text(Op::LvmQuery {
        query: LvmWhat::Lvs { vg },
    })
    .await
    else {
        return Ok(Vec::new());
    };
    let mut snapshots = Vec::new();

    for line in stdout.lines() {
        // name|size in bytes|origin
        let parts: Vec<&str> = line.trim().split('|').collect();
        if parts.len() >= 3 {
            let name = parts[0].to_string();
            let origin = parts[2].to_string();

            // Skip if not a snapshot (origin is empty)
            if origin.is_empty() {
                continue;
            }

            let size = parts[1].trim().parse::<u64>().unwrap_or(0);

            snapshots.push(NasSnapshot {
                id: format!("{}_{}", volume_group.replace('/', "_"), name),
                name: name.clone(),
                full_name: format!("{}/{}", volume_group, name),
                dataset: format!("{}/{}", volume_group, origin),
                used_bytes: size,
                referenced_bytes: size,
                hold: false,
                created_at: 0,
            });
        }
    }

    Ok(snapshots)
}

/// Create an LVM snapshot
#[cfg(feature = "nas-lvm")]
pub async fn create_lvm_snapshot(
    source_lv: &str,
    snapshot_name: &str,
    size: &str,
) -> Result<NasSnapshot> {
    let (vg, origin) = vg_lv(source_lv)?;
    let size_bytes = super::parse_size(size)
        .ok_or_else(|| Error::Validation(format!("'{size}' is not a size")))?;
    hx::call(Op::LvSnapshot {
        vg,
        origin,
        name: LvName::new(snapshot_name).map_err(hx::bad)?,
        size_bytes,
    })
    .await?;

    // Extract VG from source_lv path
    let vg = Path::new(source_lv)
        .parent()
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_else(|| source_lv.to_string());

    // Get the created snapshot
    let snapshots = list_lvm_snapshots(&vg).await?;
    snapshots
        .into_iter()
        .find(|s| s.name == snapshot_name)
        .ok_or_else(|| Error::Internal("Snapshot created but not found".to_string()))
}

/// Delete an LVM snapshot
#[cfg(feature = "nas-lvm")]
pub async fn delete_lvm_snapshot(snapshot_path: &str) -> Result<()> {
    let (vg, lv) = vg_lv(snapshot_path)?;
    hx::call(Op::LvRemove { vg, lv }).await?;
    Ok(())
}

// ============================================================================
// Retention Policy Execution
// ============================================================================

/// Apply retention policy to snapshots
pub async fn apply_retention_policy(
    dataset: &str,
    policy: &RetentionPolicy,
    prefix: Option<&str>,
) -> Result<SnapshotOperationResult> {
    let start_time = std::time::Instant::now();
    let mut result = SnapshotOperationResult {
        success: true,
        created: Vec::new(),
        deleted: Vec::new(),
        errors: Vec::new(),
        duration_ms: 0,
    };

    // Get all snapshots for the dataset
    let mut snapshots = list_snapshots(dataset).await?;

    // Filter by prefix if specified
    if let Some(prefix) = prefix {
        snapshots.retain(|s| s.name.starts_with(prefix));
    }

    // Sort by creation time (newest first)
    snapshots.sort_by_key(|x| std::cmp::Reverse(x.created_at));

    let now = chrono::Utc::now().timestamp();

    // Categorize snapshots by time bucket
    let mut hourly: Vec<&NasSnapshot> = Vec::new();
    let mut daily: Vec<&NasSnapshot> = Vec::new();
    let mut weekly: Vec<&NasSnapshot> = Vec::new();
    let mut monthly: Vec<&NasSnapshot> = Vec::new();
    let mut yearly: Vec<&NasSnapshot> = Vec::new();

    let mut seen_hours = std::collections::HashSet::new();
    let mut seen_days = std::collections::HashSet::new();
    let mut seen_weeks = std::collections::HashSet::new();
    let mut seen_months = std::collections::HashSet::new();
    let mut seen_years = std::collections::HashSet::new();

    for snapshot in &snapshots {
        let dt = chrono::DateTime::from_timestamp(snapshot.created_at, 0)
            .unwrap_or_else(chrono::Utc::now);

        let hour_key = dt.format("%Y%m%d%H").to_string();
        let day_key = dt.format("%Y%m%d").to_string();
        let week_key = format!("{}{}", dt.format("%Y"), dt.iso_week().week());
        let month_key = dt.format("%Y%m").to_string();
        let year_key = dt.format("%Y").to_string();

        if !seen_hours.contains(&hour_key) {
            seen_hours.insert(hour_key);
            hourly.push(snapshot);
        }
        if !seen_days.contains(&day_key) {
            seen_days.insert(day_key);
            daily.push(snapshot);
        }
        if !seen_weeks.contains(&week_key) {
            seen_weeks.insert(week_key);
            weekly.push(snapshot);
        }
        if !seen_months.contains(&month_key) {
            seen_months.insert(month_key);
            monthly.push(snapshot);
        }
        if !seen_years.contains(&year_key) {
            seen_years.insert(year_key);
            yearly.push(snapshot);
        }
    }

    // Determine which snapshots to keep
    let mut keep_set = std::collections::HashSet::new();

    if let Some(keep) = policy.keep_hourly {
        for snap in hourly.iter().take(keep as usize) {
            keep_set.insert(&snap.full_name);
        }
    }
    if let Some(keep) = policy.keep_daily {
        for snap in daily.iter().take(keep as usize) {
            keep_set.insert(&snap.full_name);
        }
    }
    if let Some(keep) = policy.keep_weekly {
        for snap in weekly.iter().take(keep as usize) {
            keep_set.insert(&snap.full_name);
        }
    }
    if let Some(keep) = policy.keep_monthly {
        for snap in monthly.iter().take(keep as usize) {
            keep_set.insert(&snap.full_name);
        }
    }
    if let Some(keep) = policy.keep_yearly {
        for snap in yearly.iter().take(keep as usize) {
            keep_set.insert(&snap.full_name);
        }
    }

    // Delete snapshots that should not be kept
    for snapshot in &snapshots {
        let age_days = (now - snapshot.created_at) / 86400;

        // Check minimum age
        if let Some(min_age) = policy.min_age_days {
            if age_days < min_age as i64 {
                continue; // Too young to delete
            }
        }

        // Check if in keep set
        if keep_set.contains(&snapshot.full_name) {
            continue;
        }

        // Check if held
        if policy.protect_holds && snapshot.hold {
            continue;
        }

        // Check if manual snapshot
        if policy.protect_manual && !snapshot.name.contains('-') {
            continue;
        }

        // Check max age
        if let Some(max_age) = policy.max_age_days {
            if age_days > max_age as i64 {
                // Must delete regardless
            }
        }

        // Delete the snapshot
        match delete_snapshot(&snapshot.full_name).await {
            Ok(_) => {
                result.deleted.push(snapshot.full_name.clone());
            }
            Err(e) => {
                result
                    .errors
                    .push(format!("Failed to delete {}: {}", snapshot.full_name, e));
                result.success = false;
            }
        }
    }

    result.duration_ms = start_time.elapsed().as_millis() as u64;
    Ok(result)
}

/// Execute a snapshot schedule
pub async fn execute_schedule(schedule: &SnapshotSchedule) -> Result<SnapshotOperationResult> {
    let start_time = std::time::Instant::now();
    let mut result = SnapshotOperationResult {
        success: true,
        created: Vec::new(),
        deleted: Vec::new(),
        errors: Vec::new(),
        duration_ms: 0,
    };

    // Generate snapshot name
    let snap_name = auto_snapshot_name(&schedule.prefix);

    // Create snapshot(s)
    if schedule.recursive {
        // Get all child datasets
        let datasets = get_child_datasets(&schedule.target).await?;

        for dataset in datasets {
            match create_snapshot(&dataset, &snap_name).await {
                Ok(snap) => {
                    result.created.push(snap.full_name);
                }
                Err(e) => {
                    result
                        .errors
                        .push(format!("Failed to create snapshot for {}: {}", dataset, e));
                    result.success = false;
                }
            }
        }
    } else {
        match create_snapshot(&schedule.target, &snap_name).await {
            Ok(snap) => {
                result.created.push(snap.full_name);
            }
            Err(e) => {
                result.errors.push(format!(
                    "Failed to create snapshot for {}: {}",
                    schedule.target, e
                ));
                result.success = false;
            }
        }
    }

    // Apply retention policy
    let retention_result = apply_retention_policy(
        &schedule.target,
        &schedule.retention,
        Some(&schedule.prefix),
    )
    .await?;

    result.deleted.extend(retention_result.deleted);
    result.errors.extend(retention_result.errors);
    if !retention_result.success {
        result.success = false;
    }

    result.duration_ms = start_time.elapsed().as_millis() as u64;
    Ok(result)
}

/// Get child datasets for recursive operations
#[cfg(feature = "nas-zfs")]
async fn get_child_datasets(parent: &str) -> Result<Vec<String>> {
    let Some(stdout) = hx::text(Op::ZfsQuery {
        query: ZfsQuery::DatasetNames {
            dataset: zname(parent)?,
        },
    })
    .await
    else {
        return Ok(vec![parent.to_string()]);
    };

    let datasets: Vec<String> = stdout
        .lines()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();

    Ok(datasets)
}

/// Without ZFS there are no child datasets: a recursive schedule covers the target itself.
#[cfg(not(feature = "nas-zfs"))]
async fn get_child_datasets(parent: &str) -> Result<Vec<String>> {
    Ok(vec![parent.to_string()])
}

/// Create recursive snapshot
pub async fn create_recursive_snapshot(dataset: &str, name: &str) -> Result<Vec<NasSnapshot>> {
    #[cfg(feature = "nas-zfs")]
    {
        // one typed snapshot per file system below (the helper takes a snapshot of a dataset it marked; no `-r`)
        let snap = SnapLabel::new(name).map_err(hx::bad)?;
        for ds in get_child_datasets(dataset).await? {
            hx::call(Op::ZfsSnapshot {
                dataset: zname(&ds)?,
                snap: snap.clone(),
            })
            .await?;
        }

        // Get all created snapshots
        let datasets = get_child_datasets(dataset).await?;
        let mut snapshots = Vec::new();

        for ds in datasets {
            let snap_full_name = format!("{}@{}", ds, name);
            if let Ok(snaps) = list_zfs_snapshots(&ds).await {
                if let Some(snap) = snaps.into_iter().find(|s| s.full_name == snap_full_name) {
                    snapshots.push(snap);
                }
            }
        }

        Ok(snapshots)
    }

    #[cfg(not(feature = "nas-zfs"))]
    {
        let _ = (dataset, name);
        Err(Error::Internal("ZFS not enabled".to_string()))
    }
}

/// Get snapshot space usage summary
pub async fn get_snapshot_usage(dataset: &str) -> Result<SnapshotUsageSummary> {
    let snapshots = list_snapshots(dataset).await?;

    let total_count = snapshots.len() as u32;
    let total_used: u64 = snapshots.iter().map(|s| s.used_bytes).sum();
    let total_referenced: u64 = snapshots.iter().map(|s| s.referenced_bytes).sum();

    let oldest = snapshots.iter().map(|s| s.created_at).min();
    let newest = snapshots.iter().map(|s| s.created_at).max();

    // Count by prefix
    let mut by_prefix: HashMap<String, u32> = HashMap::new();
    for snap in &snapshots {
        let prefix = snap.name.split('-').next().unwrap_or("manual").to_string();
        *by_prefix.entry(prefix).or_insert(0) += 1;
    }

    Ok(SnapshotUsageSummary {
        dataset: dataset.to_string(),
        total_count,
        total_used_bytes: total_used,
        total_referenced_bytes: total_referenced,
        oldest_snapshot: oldest,
        newest_snapshot: newest,
        count_by_prefix: by_prefix,
    })
}

/// Snapshot usage summary
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SnapshotUsageSummary {
    /// Dataset name
    pub dataset: String,
    /// Total snapshot count
    pub total_count: u32,
    /// Total space used by snapshots
    pub total_used_bytes: u64,
    /// Total referenced space
    pub total_referenced_bytes: u64,
    /// Oldest snapshot timestamp
    pub oldest_snapshot: Option<i64>,
    /// Newest snapshot timestamp
    pub newest_snapshot: Option<i64>,
    /// Count by prefix
    pub count_by_prefix: HashMap<String, u32>,
}

/// Compare two snapshots (diff)
#[cfg(feature = "nas-zfs")]
pub async fn diff_snapshots(snapshot1: &str, snapshot2: &str) -> Result<Vec<SnapshotDiff>> {
    let (dataset, from) = split_snap(snapshot1)?;
    let (dataset2, to) = split_snap(snapshot2)?;
    if dataset != dataset2 {
        return Err(Error::Validation(
            "both snapshots must be of the same dataset".to_string(),
        ));
    }
    let stdout = hx::call(Op::ZfsNasRead {
        read: NasZfsRead::Diff { dataset, from, to },
    })
    .await?["text"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    let mut diffs = Vec::new();

    for line in stdout.lines() {
        let parts: Vec<&str> = line.splitn(2, '\t').collect();
        if parts.len() >= 2 {
            let change_type = match parts[0] {
                "+" => SnapshotChangeType::Added,
                "-" => SnapshotChangeType::Removed,
                "M" => SnapshotChangeType::Modified,
                "R" => SnapshotChangeType::Renamed,
                _ => continue,
            };

            diffs.push(SnapshotDiff {
                change_type,
                path: parts[1].to_string(),
                new_path: None,
            });
        }
    }

    Ok(diffs)
}

/// Snapshot diff entry
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SnapshotDiff {
    /// Type of change
    pub change_type: SnapshotChangeType,
    /// Path that changed
    pub path: String,
    /// New path (for renames)
    pub new_path: Option<String>,
}

/// Snapshot change type
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub enum SnapshotChangeType {
    Added,
    Removed,
    Modified,
    Renamed,
}

/// Send snapshot to file (for backup)
#[cfg(feature = "nas-zfs")]
pub async fn send_snapshot_to_file(
    snapshot: &str,
    output_path: &str,
    compressed: bool,
    incremental_base: Option<&str>,
) -> Result<u64> {
    // The stream goes to a new file the helper creates below its write roots. The helper writes the plain stream: a gzip layer
    // (`compressed`) is no longer added, and no shell is involved.
    let _ = compressed;
    let (dataset, snap) = split_snap(snapshot)?;
    let from = match incremental_base {
        Some(b) => Some(SnapLabel::new(b.rsplit('@').next().unwrap_or(b)).map_err(hx::bad)?),
        None => None,
    };
    hx::call(Op::ZfsSendToFile {
        dataset,
        snap,
        from_snap: from,
        path: AbsPath::new(output_path).map_err(hx::bad)?,
    })
    .await?;

    // Get file size
    let metadata = tokio::fs::metadata(output_path)
        .await
        .map_err(|e| Error::Internal(format!("Failed to get file size: {}", e)))?;

    Ok(metadata.len())
}

/// Receive snapshot from file
#[cfg(feature = "nas-zfs")]
pub async fn receive_snapshot_from_file(
    input_path: &str,
    target_dataset: &str,
    force: bool,
) -> Result<()> {
    // `force` is decided by the helper (an existing target is rolled back only when it is Horcrux's own and idle); gzip input is
    // not read any more (no `gunzip | zfs` shell line)
    let _ = force;
    if input_path.ends_with(".gz") {
        return Err(Error::Validation(
            "a gzip stream cannot be received here: decompress it first".to_string(),
        ));
    }
    hx::call(Op::ZfsReceiveFromFile {
        path: AbsPath::new(input_path).map_err(hx::bad)?,
        target: zname(target_dataset)?,
    })
    .await?;

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_auto_snapshot_name() {
        let name = auto_snapshot_name("hourly");
        assert!(name.starts_with("hourly-"));
        assert!(name.len() > 7);
    }

    #[test]
    fn test_retention_policy_default() {
        let policy = RetentionPolicy::default();
        assert_eq!(policy.keep_hourly, Some(24));
        assert_eq!(policy.keep_daily, Some(7));
        assert_eq!(policy.keep_weekly, Some(4));
        assert_eq!(policy.keep_monthly, Some(12));
        assert_eq!(policy.keep_yearly, Some(2));
    }
}
