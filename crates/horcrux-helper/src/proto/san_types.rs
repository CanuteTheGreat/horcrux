//! Values for the SAN operations (iSCSI, NVMe-oF, multipath, shared LVM). Each one is a character class that cannot start an option,
//! end a field or reach a second tool: what gets past these types is only a name.
use super::{clip, AbsPath, ProtoError};
use serde::{Deserialize, Serialize};

checked_string!(
    /// An iSCSI qualified name (`iqn.`, `eui.` or `naa.`), at most 223 characters.
    IscsiIqn,
    |s| s.len() <= 223
        && ["iqn.", "eui.", "naa."].iter().any(|p| s.starts_with(p))
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | ':' | '_' | '-')),
    "an iSCSI name"
);
checked_string!(
    /// A portal: `host`, `host:port`, `[v6]:port`, optionally `,tpgt`. Cannot start with `-`.
    IscsiPortal,
    |s| !s.is_empty()
        && s.len() <= 270
        && !s.starts_with('-')
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | ':' | '[' | ']' | '-' | ',')),
    "an iSCSI portal"
);
checked_string!(
    /// A CHAP user name.
    ChapUser,
    |s| !s.is_empty()
        && s.len() <= 128
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | '@' | ':')),
    "a CHAP user name"
);
checked_string!(
    /// A CHAP secret: it goes into a root-owned record file, never into an argument list. No NUL, line break or `=` edge cases.
    ChapSecret,
    |s| !s.is_empty() && s.len() <= 256 && !s.contains(['\0', '\n', '\r']),
    "a CHAP secret"
);
checked_string!(
    /// An NVMe qualified name.
    NvmeNqn,
    |s| s.len() <= 223
        && s.starts_with("nqn.")
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | ':' | '_' | '-')),
    "an NVMe qualified name"
);
checked_string!(
    /// An NVMe controller name: `nvme` and digits.
    NvmeCtrl,
    |s| s
        .strip_prefix("nvme")
        .is_some_and(|n| !n.is_empty() && n.len() <= 6 && n.chars().all(|c| c.is_ascii_digit())),
    "an NVMe controller"
);
checked_string!(
    /// A kernel block device name (`sda`, `dm-3`, `nvme0n1`), no path.
    BlockName,
    |s| !s.is_empty() && s.len() <= 32 && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '-'),
    "a block device name"
);
checked_string!(
    /// A multipath WWID.
    Wwid,
    |s| !s.is_empty()
        && s.len() <= 128
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | ':')),
    "a WWID"
);
checked_string!(
    /// An LVM volume group or logical volume name: not starting with `-` or `.`.
    LvmName,
    |s| !s.is_empty()
        && s.len() <= 127
        && !s.starts_with(['-', '.'])
        && s != "snapshot"
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | '+')),
    "an LVM name"
);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NvmeTr {
    Tcp,
    Rdma,
}

impl NvmeTr {
    pub fn as_str(self) -> &'static str {
        match self {
            NvmeTr::Tcp => "tcp",
            NvmeTr::Rdma => "rdma",
        }
    }
    pub fn module(self) -> &'static str {
        match self {
            NvmeTr::Tcp => "nvme_tcp",
            NvmeTr::Rdma => "nvme_rdma",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IscsiChap {
    pub user: ChapUser,
    pub secret: ChapSecret,
}

/// What `multipath` / `multipathd` / `udevadm` are asked. Every variant is one fixed command line.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "q", deny_unknown_fields)]
pub enum MpWhat {
    /// the WWID udev knows for a disk
    WwidOf {
        dev: BlockName,
    },
    AddWwid {
        wwid: Wwid,
    },
    AddPath {
        dev: BlockName,
    },
    Settle {
        secs: u32,
    },
    Reconfigure {},
    ShowMaps {},
}

/// The two files Horcrux owns for shared LVM; the helper renders the content.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "file", deny_unknown_fields)]
pub enum SanConf {
    Lvmlocal { host_id: u16 },
    Sanlock { watchdog: bool },
}

#[allow(dead_code)]
fn _unused(_: &AbsPath) {}
