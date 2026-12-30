//! Values for the Ceph cluster administration operations (`ceph_admin_read`, `ceph_admin`, `ceph_osd_local`). Each verb fixes the
//! layout of what the helper runs: no request carries an option, a tool path, a shell string or a free argument vector.
use super::{clip, ProtoError};
use serde::{Deserialize, Serialize};

macro_rules! names {
    ($name:ident, $($variant:ident => $wire:literal),+ $(,)?) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
        pub enum $name {
            $(#[serde(rename = $wire)] $variant),+
        }
        impl $name {
            pub fn as_str(self) -> &'static str {
                match self { $(Self::$variant => $wire),+ }
            }
            pub fn parse(s: &str) -> Option<Self> {
                match s { $($wire => Some(Self::$variant),)+ _ => None }
            }
        }
    };
}

// What a read of the cluster asks. The answer is the JSON `ceph` prints (`-f json`), bounded.
names!(CephRead,
    Status => "status", MonDump => "mon_dump", OsdTree => "osd_tree", OsdDump => "osd_dump",
    PoolLsDetail => "pool_ls_detail", Df => "df", CrushRuleDump => "crush_rule_dump", Versions => "versions",
);

impl CephRead {
    /// The words after `ceph`.
    pub fn words(self) -> &'static [&'static str] {
        match self {
            CephRead::Status => &["status"],
            CephRead::MonDump => &["mon", "dump"],
            CephRead::OsdTree => &["osd", "tree"],
            CephRead::OsdDump => &["osd", "dump"],
            CephRead::PoolLsDetail => &["osd", "pool", "ls", "detail"],
            CephRead::Df => &["df"],
            CephRead::CrushRuleDump => &["osd", "crush", "rule", "dump"],
            CephRead::Versions => &["versions"],
        }
    }
}

// The cluster flags the console toggles (`ceph osd set|unset FLAG`).
names!(CephFlag,
    Noout => "noout", Noin => "noin", Nodown => "nodown", Noup => "noup", Norebalance => "norebalance",
    Norecover => "norecover", Nobackfill => "nobackfill", Noscrub => "noscrub", NodeepScrub => "nodeep-scrub", Pause => "pause",
);

// The OSD recovery throttles (`ceph config set osd KEY VALUE`).
names!(RecoveryKey,
    MaxBackfills => "osd_max_backfills", RecoveryMaxActive => "osd_recovery_max_active",
    RecoverySleepHdd => "osd_recovery_sleep_hdd", RecoverySleepSsd => "osd_recovery_sleep_ssd",
);

names!(OsdMark, In => "in", Out => "out");
names!(OsdCheck, OkToStop => "ok-to-stop", SafeToDestroy => "safe-to-destroy");
names!(PoolApp, Rbd => "rbd", Cephfs => "cephfs", Rgw => "rgw");
names!(FailureDomain,
    Osd => "osd", Host => "host", Chassis => "chassis", Rack => "rack", Row => "row", Pdu => "pdu", Pod => "pod",
    Room => "room", Datacenter => "datacenter", Zone => "zone", Region => "region",
);

checked_string!(
    /// A pool, CRUSH rule, CRUSH root or device class name: 1 to 64 letters, digits, `_ . -`, not starting with `.` or `-`.
    CephName,
    |s| !s.is_empty()
        && s.len() <= 64
        && !s.starts_with(['.', '-'])
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-')),
    "a Ceph name"
);

checked_string!(
    /// A recovery throttle value: digits with at most one decimal point, at most 10 characters (`3`, `0.1`).
    TuneValue,
    |s| !s.is_empty()
        && s.len() <= 10
        && s.chars().next().is_some_and(|c| c.is_ascii_digit())
        && s.chars().all(|c| c.is_ascii_digit() || c == '.')
        && s.matches('.').count() <= 1
        && !s.ends_with('.'),
    "a throttle value"
);

/// One change of the cluster (`ceph ...`). Needs the policy's `ceph_admin`; pool changes need the pool in `ceph_pools` as well.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "act", rename_all = "snake_case", deny_unknown_fields)]
pub enum CephAct {
    /// `ceph osd set|unset FLAG`
    Flag { flag: CephFlag, set: bool },
    /// `ceph osd in|out N`
    OsdMark { osd: u16, mark: OsdMark },
    /// `ceph osd ok-to-stop|safe-to-destroy N`
    OsdCheck { osd: u16, check: OsdCheck },
    /// `ceph osd purge N --yes-i-really-mean-it`: only an OSD that is down and out.
    OsdPurge { osd: u16 },
    /// `ceph config set osd KEY VALUE`
    Tune { key: RecoveryKey, value: TuneValue },
    /// `ceph osd pool create`, `pool set size|min_size|crush_rule`, `pool application enable`.
    PoolCreate {
        pool: CephName,
        pg_num: u32,
        size: u8,
        min_size: Option<u8>,
        crush_rule: Option<CephName>,
        application: Option<PoolApp>,
    },
    /// `ceph osd pool delete NAME NAME --yes-i-really-really-mean-it`
    PoolDelete { pool: CephName },
    /// `ceph osd crush rule create-replicated NAME ROOT DOMAIN [CLASS]`
    CrushRule {
        name: CephName,
        root: CephName,
        failure_domain: FailureDomain,
        device_class: Option<CephName>,
    },
}

impl CephAct {
    pub fn check(&self) -> Result<(), ProtoError> {
        let bad = |m: &str| Err(ProtoError::Refused(clip(m)));
        match self {
            CephAct::PoolCreate {
                pool,
                pg_num,
                size,
                min_size,
                ..
            } => {
                if pool.as_str().starts_with('.') {
                    return bad("a system pool");
                }
                if *pg_num == 0 || *pg_num > 32768 || !pg_num.is_power_of_two() {
                    return bad("pg_num must be a power of two between 1 and 32768");
                }
                if !(1..=7).contains(size) {
                    return bad("size must be 1-7");
                }
                if min_size.is_some_and(|m| m == 0 || m > *size) {
                    return bad("min_size must be between 1 and size");
                }
            }
            CephAct::OsdMark { osd, .. }
            | CephAct::OsdCheck { osd, .. }
            | CephAct::OsdPurge { osd }
                if *osd > 9999 =>
            {
                return bad("OSD id out of range");
            }
            _ => {}
        }
        Ok(())
    }
}

/// What the helper does on THIS node for an OSD (daemon, disk). Needs `ceph_admin`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "act", rename_all = "snake_case", deny_unknown_fields)]
pub enum OsdLocal {
    /// Is there a data directory of this OSD on this node? (A read: the API account cannot look into `/var/lib/ceph`.)
    Present { osd: u16 },
    /// Stop the daemon of an OSD that has a data directory on this node.
    Stop { osd: u16 },
    /// OpenRC nodes: write the boot script, then enable and start `ceph-osd.N` for every OSD directory of the node.
    StartAllOpenrc {},
    /// `ceph-volume lvm create --data DEVICE` on a blank whole disk: the **disk guard** (device in `ceph_osd_devices`, no holder, mount,
    /// swap, running VM, ZFS membership or signature) comes first.
    Create { device: super::AbsPath },
    /// After `ceph osd purge`: take the volume of a purged OSD apart and wipe its disk. The disk is the one the OSD's own `block` link
    /// names (never one from the request), and only a Ceph-made volume that is alone in its volume group.
    Remove { osd: u16 },
}

impl OsdLocal {
    pub fn check(&self) -> Result<(), ProtoError> {
        match self {
            OsdLocal::Present { osd } | OsdLocal::Stop { osd } | OsdLocal::Remove { osd }
                if *osd > 9999 =>
            {
                Err(ProtoError::Refused("OSD id out of range".into()))
            }
            _ => Ok(()),
        }
    }
}
