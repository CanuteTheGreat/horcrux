//! Values for the NAS operations that write whole disks (`zpool_create`, `disk_wipe`). The layout is a fixed word; no request carries
//! a pool option, a property, a tool path or a free argument list.
use super::{clip, ProtoError, SnapLabel, ZfsName};
use serde::{Deserialize, Serialize};

/// How the disks of a new pool are put together (`zpool create NAME [WORD] DISKS...`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ZpoolLayout {
    /// one disk, or a stripe of several
    Stripe,
    Mirror,
    Raidz,
    Raidz2,
    Raidz3,
}

impl ZpoolLayout {
    /// The word before the disks (none for a stripe).
    pub fn word(self) -> Option<&'static str> {
        match self {
            ZpoolLayout::Stripe => None,
            ZpoolLayout::Mirror => Some("mirror"),
            ZpoolLayout::Raidz => Some("raidz"),
            ZpoolLayout::Raidz2 => Some("raidz2"),
            ZpoolLayout::Raidz3 => Some("raidz3"),
        }
    }
    /// The fewest disks ZFS accepts for the layout.
    pub fn min_disks(self) -> usize {
        match self {
            ZpoolLayout::Stripe => 1,
            ZpoolLayout::Mirror | ZpoolLayout::Raidz => 2,
            ZpoolLayout::Raidz2 => 3,
            ZpoolLayout::Raidz3 => 4,
        }
    }
}

/// The most disks one `zpool_create` takes.
pub const MAX_POOL_DISKS: usize = 64;

checked_string!(
    /// A user or group name for a ZFS quota: letters, digits and `_ . @ -`, not starting with `-`, at most 64.
    QuotaAccount,
    |s| !s.is_empty()
        && s.len() <= 64
        && !s.starts_with('-')
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '@' | '-')),
    "a user or group name"
);
checked_string!(
    /// The tag of a snapshot hold.
    HoldTag,
    |s| !s.is_empty()
        && s.len() <= 64
        && !s.starts_with('-')
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | ':' | '-')),
    "a hold tag"
);
checked_string!(
    /// The value of a dataset property: a word or a size (`on`, `lz4`, `128K`, `10G`); checked again against the property it is for.
    ZfsPropValue,
    |s| !s.is_empty()
        && s.len() <= 32
        && !s.starts_with('-')
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-')),
    "a property value"
);

/// The dataset properties a NAS share may change. Everything that can reach outside the dataset (`mountpoint`, `canmount`,
/// `sharenfs`, `sharesmb`, `exec`, `setuid`, `devices`, `zoned`, ...) and the quotas (`zfs_set_quota`) are not in the list.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ZfsProp {
    Compression,
    Recordsize,
    Atime,
    Relatime,
    Sync,
    Dedup,
    Copies,
    Readonly,
    Xattr,
    Primarycache,
    Secondarycache,
    Logbias,
    Snapdir,
    Acltype,
    Aclinherit,
    Reservation,
    Refreservation,
}

impl ZfsProp {
    pub fn as_str(self) -> &'static str {
        match self {
            ZfsProp::Compression => "compression",
            ZfsProp::Recordsize => "recordsize",
            ZfsProp::Atime => "atime",
            ZfsProp::Relatime => "relatime",
            ZfsProp::Sync => "sync",
            ZfsProp::Dedup => "dedup",
            ZfsProp::Copies => "copies",
            ZfsProp::Readonly => "readonly",
            ZfsProp::Xattr => "xattr",
            ZfsProp::Primarycache => "primarycache",
            ZfsProp::Secondarycache => "secondarycache",
            ZfsProp::Logbias => "logbias",
            ZfsProp::Snapdir => "snapdir",
            ZfsProp::Acltype => "acltype",
            ZfsProp::Aclinherit => "aclinherit",
            ZfsProp::Reservation => "reservation",
            ZfsProp::Refreservation => "refreservation",
        }
    }

    /// May the property have this value? (a size is digits and one of `KMGT`, or plain digits)
    pub fn value_ok(self, v: &str) -> bool {
        let size = |s: &str| {
            let d = s.strip_suffix(['K', 'M', 'G', 'T']).unwrap_or(s);
            !d.is_empty()
                && d.chars().all(|c| c.is_ascii_digit())
                && d.parse::<u64>().is_ok_and(|n| n > 0)
        };
        let one = |list: &[&str]| list.contains(&v);
        match self {
            ZfsProp::Compression => super::ZfsCompression::new(v).is_ok(),
            ZfsProp::Recordsize => {
                let (d, unit) = match (v.strip_suffix('K'), v.strip_suffix('M')) {
                    (Some(d), _) => (d, 1024u64),
                    (_, Some(d)) => (d, 1 << 20),
                    _ => (v, 1),
                };
                d.parse::<u64>()
                    .ok()
                    .and_then(|n| n.checked_mul(unit))
                    .is_some_and(|b| b.is_power_of_two() && (512..=(16 << 20)).contains(&b))
            }
            ZfsProp::Atime | ZfsProp::Relatime | ZfsProp::Readonly => one(&["on", "off"]),
            ZfsProp::Sync => one(&["standard", "always", "disabled"]),
            ZfsProp::Dedup => one(&["on", "off", "verify", "sha256"]),
            ZfsProp::Copies => one(&["1", "2", "3"]),
            ZfsProp::Xattr => one(&["on", "off", "sa", "dir"]),
            ZfsProp::Primarycache | ZfsProp::Secondarycache => one(&["all", "none", "metadata"]),
            ZfsProp::Logbias => one(&["latency", "throughput"]),
            ZfsProp::Snapdir => one(&["hidden", "visible"]),
            ZfsProp::Acltype => one(&["off", "posix", "posixacl", "nfsv4"]),
            ZfsProp::Aclinherit => one(&[
                "discard",
                "noallow",
                "restricted",
                "passthrough",
                "passthrough-x",
            ]),
            ZfsProp::Reservation | ZfsProp::Refreservation => v == "none" || size(v),
        }
    }
}

/// What a quota is set on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "on", deny_unknown_fields)]
pub enum QuotaKind {
    Quota {},
    Refquota {},
    Userquota { user: QuotaAccount },
    Groupquota { group: QuotaAccount },
}

impl QuotaKind {
    /// The property name (`quota`, `userquota@alice`, ...).
    pub fn property(&self) -> String {
        match self {
            QuotaKind::Quota {} => "quota".into(),
            QuotaKind::Refquota {} => "refquota".into(),
            QuotaKind::Userquota { user } => format!("userquota@{}", user.as_str()),
            QuotaKind::Groupquota { group } => format!("groupquota@{}", group.as_str()),
        }
    }
}

/// The new limit: removed, or this many bytes (1 to 2^60; `0` would mean "none" to ZFS, so it is refused).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QuotaLimit {
    None,
    Bytes(u64),
}

impl QuotaLimit {
    pub fn check(self) -> Result<(), ProtoError> {
        match self {
            QuotaLimit::Bytes(b) if !(1..=(1u64 << 60)).contains(&b) => {
                Err(ProtoError::Refused("a quota is 1 to 2^60 bytes".into()))
            }
            _ => Ok(()),
        }
    }
    pub fn text(self) -> String {
        match self {
            QuotaLimit::None => "none".into(),
            QuotaLimit::Bytes(b) => b.to_string(),
        }
    }
}

/// Who a space table is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SpaceBy {
    User,
    Group,
}

/// A read-only question about NAS datasets and pools. The answer is `{"text": ...}`, the tool's own text, bounded.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "what", deny_unknown_fields)]
pub enum NasZfsRead {
    /// `zfs list -H -r -t filesystem,volume -o name,used,refer,avail,quota,refquota,compression,recordsize,atime,sync,mountpoint -- DATASET`
    /// (only rows below a policy root or above one)
    Table { dataset: ZfsName },
    /// `zfs holds -H -- DATASET@SNAP`
    Holds { dataset: ZfsName, snap: SnapLabel },
    /// `zfs get -Hp -o value userused@NAME,userquota@NAME -- DATASET` (or group)
    AccountQuota {
        dataset: ZfsName,
        by: SpaceBy,
        name: QuotaAccount,
    },
    /// `zfs userspace|groupspace -H -o name,used,quota -- DATASET`
    Space { dataset: ZfsName, by: SpaceBy },
    /// `zpool get all -H -o property,value -- POOL`
    PoolProps { pool: super::PoolName },
    /// `zpool status -P -- POOL`
    PoolPaths { pool: super::PoolName },
    /// `zfs diff -H -- DATASET@FROM DATASET@TO`
    Diff {
        dataset: ZfsName,
        from: SnapLabel,
        to: SnapLabel,
    },
}

/// What is done to one local iSCSI target (LIO, `targetcli`). Every variant is a fixed command line; the target must be one the
/// policy manages (`iscsi_targets`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "do", deny_unknown_fields)]
pub enum TargetVerb {
    /// `/iscsi create IQN`, then the portal group attributes (no authentication, generated node ACLs, writable), then save.
    Create,
    /// `/iscsi delete IQN`, then save.
    Delete,
    /// `demo_mode_write_protect` 0 (on) or 1 (off) on the first portal group, then save.
    Enable { on: bool },
    /// Add or remove one initiator ACL, then save.
    Acl {
        initiator: super::IscsiIqn,
        add: bool,
    },
    /// Read the ACL list of the target.
    AclList,
    /// Set the CHAP user and secret of the portal group and turn authentication on. The secret goes to `targetcli` on its standard
    /// input, never into an argument list.
    Chap { chap: super::IscsiChap },
    /// Back LUN `lun_id` with a zvol of a marked dataset (`/dev/zvol/NAME`): a block backstore, then the LUN, then save.
    LunBlock { lun_id: u16, zvol: super::ZfsName },
    /// Remove LUN `lun_id` (made by the helper: it carries the mark), then save.
    LunRemove { lun_id: u16 },
    /// Remove the backstore of a LUN that is gone, and the image file or mark it had.
    BackingRemove { lun_id: u16 },
}

/// A question or step that is about the local target as a whole.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TargetGlobal {
    /// `targetcli ls /iscsi -d 1`
    List,
    /// `targetcli sessions detail`
    Sessions,
    /// `targetcli saveconfig`
    Save,
    /// `targetcli restoreconfig` (the saved file of the system)
    Restore,
}

/// Whose quota a file-system quota call is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FsQuotaKind {
    User,
    Group,
}

impl FsQuotaKind {
    pub fn flag(self) -> &'static str {
        match self {
            FsQuotaKind::User => "-u",
            FsQuotaKind::Group => "-g",
        }
    }
}

/// One step of the Linux disk quota tools on a NAS path (`setquota`, `quota`, `repquota`, `quotaon`, `quotacheck`). The path lies
/// below a NAS root; the step is one fixed command line for that path only (never `-a`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "do", deny_unknown_fields)]
pub enum FsQuotaStep {
    /// `setquota -u|-g NAME BSOFT BHARD 0 0 PATH` (limits in 1 KiB blocks)
    Set {
        kind: FsQuotaKind,
        name: QuotaAccount,
        soft_kb: u64,
        hard_kb: u64,
    },
    /// `quota -u|-g NAME -w -p -f PATH`
    Get {
        kind: FsQuotaKind,
        name: QuotaAccount,
    },
    /// `repquota -u|-g -n -p PATH`
    Report { kind: FsQuotaKind },
    /// `quotaon -p PATH`; when it is off, `quotaon -vug PATH`.
    On,
    /// `quotacheck -vugm PATH`
    Check,
}

/// The most blocks (1 KiB) a quota limit may name: 2^50 (1 EiB).
pub const MAX_QUOTA_KB: u64 = 1 << 50;
