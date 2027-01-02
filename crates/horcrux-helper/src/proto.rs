//! The wire format: one request per frame, `u32` big-endian length, then a JSON object.
//!
//! The parser is the first thing a taken-over API process reaches, so it is small, bounded and typed:
//! * a frame is at most [`MAX_FRAME`] bytes (the length is checked before a single byte of the body is read);
//! * the object is deserialised straight into [`Request`] with `deny_unknown_fields`: no free-form arguments, no
//!   operation that is not in [`Op`];
//! * every name, id and path is a validating newtype ([`VmId`], [`IfName`], [`AbsPath`]) that refuses what it cannot
//!   prove harmless *at parse time*; the checks against the root-owned policy come later, in `ops`.
//!
//! `parse_frame_body` and `read_frame` are the two entry points the fuzzer drives.
use serde::{Deserialize, Serialize};
use std::io::Read;

pub const VERSION: u32 = 1;
/// Largest frame, header excluded. A QEMU command line is a few KiB.
pub const MAX_FRAME: usize = 64 * 1024;
pub const MAX_ARGS: usize = 512;
pub const MAX_ARG_LEN: usize = 8 * 1024;
pub const MAX_PATH: usize = 4096;
pub const MAX_GRACE_MS: u32 = 600_000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProtoError {
    /// Peer closed (or timed out) in the middle of a frame.
    Truncated,
    /// Length 0 or above [`MAX_FRAME`].
    BadLength(usize),
    /// Not a request of this protocol.
    Malformed(String),
    /// Right shape, but a value is refused.
    Refused(String),
    Io(String),
}

impl std::fmt::Display for ProtoError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ProtoError::Truncated => write!(f, "message cut off"),
            ProtoError::BadLength(n) => write!(f, "message length {n} not allowed"),
            ProtoError::Malformed(m) => write!(f, "malformed request: {m}"),
            ProtoError::Refused(m) => write!(f, "{m}"),
            ProtoError::Io(m) => write!(f, "i/o: {m}"),
        }
    }
}
impl std::error::Error for ProtoError {}

// ---------------------------------------------------------------------
// Validating newtypes
// ---------------------------------------------------------------------

/// A VM id: the rules of `horcrux_core::validation::validate_vm_id` (letters, digits, `-`, at most 64, no leading `-`).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct VmId(String);

impl VmId {
    pub fn new(s: &str) -> Result<Self, ProtoError> {
        if s.is_empty()
            || s.len() > 64
            || s.starts_with('-')
            || !s.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
        {
            return Err(ProtoError::Refused(format!("not a VM id: {:?}", clip(s))));
        }
        Ok(VmId(s.to_string()))
    }
    pub fn as_str(&self) -> &str {
        &self.0
    }
}
impl TryFrom<String> for VmId {
    type Error = ProtoError;
    fn try_from(s: String) -> Result<Self, ProtoError> {
        VmId::new(&s)
    }
}
impl From<VmId> for String {
    fn from(v: VmId) -> String {
        v.0
    }
}

/// A Linux interface name: what `horcrux_common::valid_ifname` accepts.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct IfName(String);

impl IfName {
    pub fn new(s: &str) -> Result<Self, ProtoError> {
        if !horcrux_common::valid_ifname(s) {
            return Err(ProtoError::Refused(format!(
                "not an interface name: {:?}",
                clip(s)
            )));
        }
        Ok(IfName(s.to_string()))
    }
    pub fn as_str(&self) -> &str {
        &self.0
    }
}
impl TryFrom<String> for IfName {
    type Error = ProtoError;
    fn try_from(s: String) -> Result<Self, ProtoError> {
        IfName::new(&s)
    }
}
impl From<IfName> for String {
    fn from(v: IfName) -> String {
        v.0
    }
}

/// An absolute, already normalised path: no `..`, no `.`, no empty component, no NUL or control character, not too long.
/// Whether it lies where the policy allows is decided later; symlinks are resolved (and refused) later too.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct AbsPath(String);

impl AbsPath {
    pub fn new(s: &str) -> Result<Self, ProtoError> {
        if s.len() > MAX_PATH || !s.starts_with('/') || s.chars().any(|c| c.is_control()) {
            return Err(ProtoError::Refused(format!(
                "not an absolute path: {:?}",
                clip(s)
            )));
        }
        if s != "/" {
            for comp in s[1..].split('/') {
                if comp.is_empty() || comp == "." || comp == ".." {
                    return Err(ProtoError::Refused(format!(
                        "path is not normalised: {:?}",
                        clip(s)
                    )));
                }
            }
        }
        Ok(AbsPath(s.to_string()))
    }
    pub fn as_str(&self) -> &str {
        &self.0
    }
    pub fn as_path(&self) -> &std::path::Path {
        std::path::Path::new(&self.0)
    }
}
impl TryFrom<String> for AbsPath {
    type Error = ProtoError;
    fn try_from(s: String) -> Result<Self, ProtoError> {
        AbsPath::new(&s)
    }
}
impl From<AbsPath> for String {
    fn from(v: AbsPath) -> String {
        v.0
    }
}

fn clip(s: &str) -> String {
    s.chars().take(80).collect()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Access {
    Ro,
    Rw,
}

// ---------------------------------------------------------------------
// Network types (family 2)
// ---------------------------------------------------------------------

macro_rules! checked_string {
    ($(#[$m:meta])* $name:ident, $check:expr, $what:expr) => {
        $(#[$m])*
        #[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
        #[serde(try_from = "String", into = "String")]
        pub struct $name(String);
        impl $name {
            pub fn new(s: &str) -> Result<Self, ProtoError> {
                let ok: fn(&str) -> bool = $check;
                if !ok(s) {
                    return Err(ProtoError::Refused(format!("not {}: {:?}", $what, clip(s))));
                }
                Ok($name(s.to_string()))
            }
            pub fn as_str(&self) -> &str {
                &self.0
            }
        }
        impl TryFrom<String> for $name {
            type Error = ProtoError;
            fn try_from(s: String) -> Result<Self, ProtoError> {
                $name::new(&s)
            }
        }
        impl From<$name> for String {
            fn from(v: $name) -> String {
                v.0
            }
        }
    };
}

pub mod directory_types;
pub mod engine_types;
pub mod san_types;
pub use directory_types::*;
pub use engine_types::*;
pub use san_types::*;
pub mod ceph_admin_types;
pub use ceph_admin_types::*;

checked_string!(
    /// The name of an init service a root API manages itself (`service_control_local`): the rule of the services page, at most
    /// 100 characters of letters, digits and `@ . _ - : \\`, not starting with `-`.
    ServiceName,
    |s| !s.is_empty()
        && s.len() <= 100
        && !s.starts_with('-')
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '@' | '.' | '_' | '-' | ':' | '\\')),
    "an init service name"
);

checked_string!(
    /// A libvirt domain name: at most 255 characters, no control character, no `/`, not starting with `-`.
    LibvirtName,
    |s| !s.is_empty()
        && s.len() <= 255
        && !s.starts_with('-')
        && !s.contains('/')
        && !s.chars().any(|c| c.is_control()),
    "a libvirt domain name"
);

checked_string!(
    /// An nftables table name: a letter, then letters, digits, `_`, `-`; at most 32.
    NftTable,
    |s| !s.is_empty()
        && s.len() <= 32
        && s.chars().next().is_some_and(|c| c.is_ascii_alphabetic())
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-'),
    "an nftables table name"
);
checked_string!(
    /// An nftables chain name.
    NftChain,
    |s| !s.is_empty()
        && s.len() <= 64
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.')),
    "an nftables chain name"
);
checked_string!(
    /// One rule's expression, as `nft add rule` takes it after the chain name. A character class with no statement separator
    /// (`;`, newline), no backslash, backtick, `#` or control character: it cannot turn into a second statement.
    NftRule,
    |s| !s.is_empty()
        && s.len() <= 2048
        && s.chars().all(|c| c.is_ascii_alphanumeric()
            || matches!(
                c,
                ' ' | '_'
                    | '.'
                    | ','
                    | ':'
                    | '/'
                    | '-'
                    | '{'
                    | '}'
                    | '"'
                    | '!'
                    | '='
                    | '<'
                    | '>'
                    | '@'
                    | '*'
                    | '+'
                    | '('
                    | ')'
                    | '%'
                    | '&'
                    | '|'
                    | '^'
                    | '~'
                    | '['
                    | ']'
            ))
        && !s.contains("include")
        && !s.contains("flush ruleset"),
    "a rule expression"
);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NftFamily {
    Inet,
    Bridge,
    Ip,
    Ip6,
}
impl NftFamily {
    pub fn as_str(self) -> &'static str {
        match self {
            NftFamily::Inet => "inet",
            NftFamily::Bridge => "bridge",
            NftFamily::Ip => "ip",
            NftFamily::Ip6 => "ip6",
        }
    }
    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "inet" => NftFamily::Inet,
            "bridge" => NftFamily::Bridge,
            "ip" => NftFamily::Ip,
            "ip6" => NftFamily::Ip6,
            _ => return None,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChainType {
    Filter,
    Nat,
    Route,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Hook {
    Prerouting,
    Input,
    Forward,
    Output,
    Postrouting,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    Accept,
    Drop,
}

/// A base chain: `{ type filter hook input priority 0 ; policy drop ; }`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BaseChain {
    pub kind: ChainType,
    pub hook: Hook,
    pub priority: i32,
    pub policy: Option<Verdict>,
}

checked_string!(
    /// A kernel module name: lower-case letters, digits, `_`; at most 32.
    ModuleName,
    |s| !s.is_empty()
        && s.len() <= 32
        && s.chars().next().is_some_and(|c| c.is_ascii_lowercase())
        && s.chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_'),
    "a kernel module name"
);
checked_string!(
    /// A whole nftables ruleset for tables of the policy's list: only `table F T`, `delete table F T` and
    /// `table F T { ... }` blocks at the top (see [`nft_script_tables`]). At most 40 KiB of printable ASCII.
    NftScript,
    |s| nft_script_tables(s).is_ok(),
    "an nftables ruleset the helper accepts"
);

impl NftScript {
    /// The (family, table) of every top-level statement.
    pub fn tables(&self) -> Vec<(NftFamily, String)> {
        nft_script_tables(&self.0).unwrap_or_default()
    }
}

pub const NFT_SCRIPT_MAX: usize = 40 * 1024;

// ---------------------------------------------------------------------
// Open vSwitch and VXLAN (family 2)
// ---------------------------------------------------------------------

checked_string!(
    /// An Open vSwitch bridge or port name: at most 15 characters (the kernel's limit), letters, digits, `_ . -`, not starting with `-`.
    OvsName,
    |s| !s.is_empty()
        && s.len() <= 15
        && !s.starts_with('-')
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-')),
    "an Open vSwitch bridge or port name"
);
checked_string!(
    /// One word of an OpenFlow match or action: no `,` `=` space or quote, so it cannot become a second field.
    OvsToken,
    |s| !s.is_empty()
        && s.len() <= 64
        && !s.starts_with('-')
        && s.chars().all(|c| c.is_ascii_alphanumeric()
            || matches!(c, '_' | '.' | ':' | '/' | '-' | '(' | ')' | '>')),
    "an OpenFlow match or action word"
);
checked_string!(
    /// An OpenFlow match field name.
    OvsField,
    |s| !s.is_empty()
        && s.len() <= 32
        && s.chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_'),
    "an OpenFlow match field"
);
checked_string!(
    /// An OVS controller target: `tcp:HOST:PORT`, `ssl:...`, `unix:PATH`, `ptcp:...`, `pssl:...`, `punix:PATH`.
    OvsController,
    |s| s.len() <= 200
        && ["tcp:", "ssl:", "unix:", "ptcp:", "pssl:", "punix:"]
            .iter()
            .any(|p| s.starts_with(p))
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric()
                || matches!(c, ':' | '.' | '_' | '-' | '/' | '[' | ']')),
    "an OVS controller target"
);
checked_string!(
    /// An OpenFlow protocol version (`OpenFlow10` ... `OpenFlow15`).
    OvsProtocol,
    |s| s
        .strip_prefix("OpenFlow")
        .is_some_and(|n| matches!(n, "10" | "11" | "12" | "13" | "14" | "15")),
    "an OpenFlow protocol version"
);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OvsFailMode {
    Standalone,
    Secure,
}

/// What kind of port, with exactly the options that kind takes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "type", deny_unknown_fields)]
pub enum OvsPortKind {
    Internal {},
    System {},
    Patch {
        peer: OvsName,
    },
    Vxlan {
        remote_ip: std::net::IpAddr,
        key: Option<u32>,
    },
    Gre {
        remote_ip: std::net::IpAddr,
    },
    Geneve {
        remote_ip: std::net::IpAddr,
    },
}

/// A read-only Open vSwitch question; the answer is the tool's text.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "what", deny_unknown_fields)]
pub enum OvsWhat {
    Version {},
    ListBridges {},
    ListPorts { bridge: OvsName },
    BridgeInfo { bridge: OvsName },
    DumpFlows { bridge: OvsName },
}

/// Read-only questions about VXLAN links.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "what", deny_unknown_fields)]
pub enum VxlanWhat {
    List {},
    Info { vni: u32 },
}

// ---------------------------------------------------------------------
// Storage types (family 3)
// ---------------------------------------------------------------------

/// A ZFS dataset name (`pool/a/b`): components of letters, digits and `_ . : -`, no empty or `.`/`..` component, at most 200 bytes.
pub fn zfs_name_ok(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 200
        && s.split('/').all(|c| {
            !c.is_empty()
                && c != "."
                && c != ".."
                && !c.starts_with('-')
                && c.len() <= 120
                && c.chars()
                    .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '.' | ':' | '-'))
        })
        && s.chars().next().is_some_and(|c| c.is_ascii_alphabetic())
}

checked_string!(
    /// A ZFS dataset or volume name, without a snapshot part (`tank/horcrux/vm-100-disk0`).
    ZfsName,
    zfs_name_ok,
    "a ZFS dataset name"
);
checked_string!(
    /// A container name: a letter or digit, then letters, digits, `_ . -`; at most 64.
    ContainerName,
    |s| !s.is_empty()
        && s.len() <= 64
        && s.chars().next().is_some_and(|c| c.is_ascii_alphanumeric())
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-')),
    "a container name"
);
checked_string!(
    /// The label of a snapshot (the part after `@`).
    SnapLabel,
    |s| !s.is_empty()
        && s.len() <= 64
        && !s.starts_with('-')
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | ':' | '-')),
    "a snapshot label"
);
checked_string!(
    /// A ZFS pool name (one component, not `mirror`, `raidz*`, `spare`, `log`, `cache`).
    PoolName,
    |s| zfs_name_ok(s)
        && !s.contains('/')
        && !matches!(
            s,
            "mirror" | "spare" | "log" | "cache" | "special" | "dedup" | "draid"
        )
        && !s.starts_with("raidz")
        && !(s.starts_with('c') && s.chars().nth(1).is_some_and(|c| c.is_ascii_digit())),
    "a pool name"
);
checked_string!(
    /// A ZFS `compression` value.
    ZfsCompression,
    |s| matches!(
        s,
        "off" | "on" | "lz4" | "zle" | "lzjb" | "gzip" | "zstd" | "zstd-fast"
    ) || s
        .strip_prefix("gzip-")
        .is_some_and(|n| n.len() == 1 && matches!(n.as_bytes()[0], b'1'..=b'9'))
        || s.strip_prefix("zstd-")
            .is_some_and(|n| n.parse::<u8>().is_ok_and(|v| (1..=19).contains(&v))),
    "a ZFS compression setting"
);

checked_string!(
    /// A server for a network mount: a host name or an address (letters, digits, `.`, `-`, `:` for IPv6), not starting with `-`.
    MountHost,
    |s| !s.is_empty()
        && s.len() <= 253
        && !s.starts_with('-')
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | ':')),
    "a server name or address"
);
checked_string!(
    /// An export, share or volume name: a plain path or name, no `..`, no option separators.
    MountShare,
    |s| !s.is_empty()
        && s.len() <= 255
        && !s.starts_with('-')
        && !s.split('/').any(|c| c == "..")
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | '/' | '@' | '+')),
    "an export, share or volume name"
);
checked_string!(
    /// A CIFS account or domain name: nothing that ends an option (`,`), no NUL or line break.
    CifsName,
    |s| !s.is_empty()
        && s.len() <= 128
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | '@' | '$' | '\\')),
    "a CIFS user or domain name"
);
checked_string!(
    /// A secret handed to the mount tool through its environment, never on a command line.
    MountSecret,
    |s| s.len() <= 256 && !s.contains(['\0', '\n', '\r']),
    "a secret"
);
checked_string!(
    /// A protocol version string: `4`, `4.1`, `3.0`, `2.1`.
    MountVersion,
    |s| !s.is_empty() && s.len() <= 5 && s.chars().all(|c| c.is_ascii_digit() || c == '.'),
    "a protocol version"
);

/// A network file system and what it needs. Nothing here is a free-form option: each field becomes a fixed part of the command.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "fs", deny_unknown_fields)]
pub enum MountSpec {
    Nfs {
        server: MountHost,
        export: MountShare,
        version: Option<MountVersion>,
    },
    Cifs {
        server: MountHost,
        share: MountShare,
        username: Option<CifsName>,
        password: Option<MountSecret>,
        domain: Option<CifsName>,
        version: MountVersion,
        read_only: bool,
    },
    Glusterfs {
        server: MountHost,
        volume: MountShare,
        rdma: bool,
        backup_servers: Vec<MountHost>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "q", deny_unknown_fields)]
pub enum GlusterWhat {
    List {},
    Info { volume: MountShare },
}

checked_string!(
    /// An LVM volume group name: letters, digits, `_`, `+`, `.`, `-`, not starting with `-` or `.`; at most 128.
    VgName,
    |s| lvm_name_ok(s),
    "an LVM volume group name"
);
checked_string!(
    /// An LVM logical volume name (same rules; a hidden `[...]` LV never matches).
    LvName,
    |s| lvm_name_ok(s),
    "an LVM logical volume name"
);

fn lvm_name_ok(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 128
        && !s.starts_with(['-', '.'])
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '+' | '.' | '-'))
}

/// How a logical volume is made available on this node.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LvmActivation {
    Off,
    Plain,
    Exclusive,
}

/// A read-only LVM question; the answer is the tool's text, bounded.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "what", deny_unknown_fields)]
pub enum LvmWhat {
    Groups {},
    /// `vg_size,vg_free` in bytes
    VgCapacity {
        vg: VgName,
    },
    /// `lv_name,lv_size,origin` of every LV of the group
    Lvs {
        vg: VgName,
    },
    /// `qemu-img info --backing-chain` of one LV
    Chain {
        vg: VgName,
        lv: LvName,
    },
}

/// What a BtrFS subvolume's compression property may be set to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BtrfsCompress {
    Zlib,
    Lzo,
    Zstd,
    None,
}

impl BtrfsCompress {
    pub fn as_str(&self) -> &'static str {
        match self {
            BtrfsCompress::Zlib => "zlib",
            BtrfsCompress::Lzo => "lzo",
            BtrfsCompress::Zstd => "zstd",
            BtrfsCompress::None => "none",
        }
    }
}

/// A read-only BtrFS question; the answer is the tool's text.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "q", deny_unknown_fields)]
pub enum BtrfsWhat {
    Snapshots { path: AbsPath },
    Usage { path: AbsPath },
}

checked_string!(
    /// An RBD pool, optionally with a namespace: `pool` or `pool/namespace` (letters, digits, `.`, `_`, `-`; no leading `-`).
    RbdPoolPath,
    |s| {
        let mut n = 0;
        let ok = s.split('/').all(|c| {
            n += 1;
            !c.is_empty()
                && c.len() <= 64
                && !c.starts_with('-')
                && c != ".."
                && c != "."
                && c.chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
        });
        ok && n <= 2
    },
    "an RBD pool"
);
checked_string!(
    /// An RBD image name: no `/`, no `@`, no leading `-`.
    RbdName,
    |s| !s.is_empty()
        && s.len() <= 128
        && !s.starts_with('-')
        && s != "."
        && s != ".."
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-')),
    "an RBD image name"
);
checked_string!(
    /// A kernel-mapped RBD device: `/dev/rbd` and a number.
    RbdDevice,
    |s| s
        .strip_prefix("/dev/rbd")
        .is_some_and(|n| !n.is_empty() && n.len() <= 9 && n.chars().all(|c| c.is_ascii_digit())),
    "an RBD device"
);

/// What a read-only Ceph question asks; the answer is the tool's text, bounded.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "what", deny_unknown_fields)]
pub enum CephQuery {
    /// `ceph osd pool ls`
    Pools {},
    /// `ceph df --format json`
    Df {},
    /// `rbd ls -l --format json POOL`
    Images { pool: RbdPoolPath },
    /// `rbd info --format json POOL/IMAGE`
    ImageInfo { pool: RbdPoolPath, image: RbdName },
    /// `rbd snap ls --format json POOL/IMAGE`
    SnapList { pool: RbdPoolPath, image: RbdName },
    /// `rbd children --all --format json POOL/IMAGE`
    Children { pool: RbdPoolPath, image: RbdName },
}

checked_string!(
    /// A file name inside a backup archive: no `/`, not starting with `-` or `.`, letters, digits, `.`, `_`, `-`; at most 128.
    ArcName,
    |s| !s.is_empty()
        && s.len() <= 128
        && !s.starts_with(['-', '.'])
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-')),
    "an archive member name"
);
checked_string!(
    /// A scratch directory name below a backup root: `.unpack-...` or `.stage-...`, at most 80.
    ScratchName,
    |s| s.len() <= 80
        && (s.starts_with(".unpack-") || s.starts_with(".stage-"))
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-')),
    "a backup scratch directory name"
);
checked_string!(
    /// Names a running archive job, so that it can be stopped and continued: letters, digits, `-`; at most 64.
    JobToken,
    |s| !s.is_empty() && s.len() <= 64 && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '-'),
    "a job token"
);

/// How a backup archive is compressed (the program is the helper's choice).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ArchiveCompression {
    None,
    Gzip,
    Lzo,
    Zstd,
}

/// Disk image formats the helper creates and resizes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ImageFormat {
    Qcow2,
    Raw,
}

impl ImageFormat {
    pub fn as_str(&self) -> &'static str {
        match self {
            ImageFormat::Qcow2 => "qcow2",
            ImageFormat::Raw => "raw",
        }
    }
}

/// The format of an image that is read in an import (`qemu-img -f`). The daemon reads raw and qcow2 only (a parser of a foreign
/// format is attack surface of a root process); a root API that runs the operations itself reads what the import page accepts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceFormat {
    Raw,
    Qcow2,
    Vmdk,
    Vdi,
    Vhdx,
    Vpc,
    Qed,
}

impl SourceFormat {
    pub fn as_str(&self) -> &'static str {
        match self {
            SourceFormat::Raw => "raw",
            SourceFormat::Qcow2 => "qcow2",
            SourceFormat::Vmdk => "vmdk",
            SourceFormat::Vdi => "vdi",
            SourceFormat::Vhdx => "vhdx",
            SourceFormat::Vpc => "vpc",
            SourceFormat::Qed => "qed",
        }
    }
    /// The formats the daemon reads.
    pub fn native(&self) -> bool {
        matches!(self, SourceFormat::Raw | SourceFormat::Qcow2)
    }
}

impl From<ImageFormat> for SourceFormat {
    fn from(f: ImageFormat) -> Self {
        match f {
            ImageFormat::Qcow2 => SourceFormat::Qcow2,
            ImageFormat::Raw => SourceFormat::Raw,
        }
    }
}

checked_string!(
    /// The text of one cloud-init file: at most 24 KiB, no NUL.
    CloudText,
    |s| s.len() <= 24 * 1024 && !s.contains('\0'),
    "cloud-init text"
);

checked_string!(
    /// The name of the one file on an unattended-install disc: letters, digits, `.`, `_`, `-`, at most 64, not starting with `.` or `-`.
    AnswerFileName,
    |s| !s.is_empty()
        && s.len() <= 64
        && !s.starts_with(['.', '-'])
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-')),
    "an answer file name"
);

impl ZfsName {
    pub fn pool(&self) -> &str {
        self.0.split('/').next().unwrap_or("")
    }
}

/// What a read-only ZFS question asks. The answer is the text of the tool, bounded; the API parses it as it always did.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "what", deny_unknown_fields)]
pub enum ZfsQuery {
    MountInfo {
        dataset: ZfsName,
    },
    Filesystems {},
    Encryption {
        dataset: ZfsName,
    },
    DatasetNames {
        dataset: ZfsName,
    },
    PoolBytes {
        pool: PoolName,
    },
    /// `zfs version`
    Version {},
    /// `zpool list -H -o name,size,alloc,free,health,cap`
    Pools {},
    /// `zpool status POOL`
    PoolStatus {
        pool: PoolName,
    },
    /// `zfs list -Hp -o used,avail -- DATASET`
    Capacity {
        dataset: ZfsName,
    },
    /// `zfs list -t snapshot -H -r -o name,used,refer,creation DATASET`
    Snapshots {
        dataset: ZfsName,
    },
    /// `zfs get -H -p volsize,used,available,compression,compressratio,referenced DATASET`
    VolumeProps {
        dataset: ZfsName,
    },
    /// `zfs list -H DATASET` (does it exist)
    Exists {
        dataset: ZfsName,
    },
    /// `zfs list -H -p -t volume -d 1 -o name,volsize,used DATASET`
    Volumes {
        dataset: ZfsName,
    },
    /// `zfs get -H -o value horcrux:guest DATASET` (the guest id the API recorded on a clone)
    GuestOwner {
        dataset: ZfsName,
    },
    /// `zfs get -Hp -o value guid DATASET@SNAP`
    SnapGuid {
        dataset: ZfsName,
        snap: SnapLabel,
    },
    /// `zfs get -Hp -o value written@SNAP DATASET`
    SnapWritten {
        dataset: ZfsName,
        snap: SnapLabel,
    },
}

/// A dataset property the adopt plan reads (a fixed list; the answer is one `name<TAB>value` row per name).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AdoptProp {
    Type,
    Volsize,
    Mounted,
    Mountpoint,
    Used,
}

impl AdoptProp {
    pub fn as_str(self) -> &'static str {
        match self {
            AdoptProp::Type => "type",
            AdoptProp::Volsize => "volsize",
            AdoptProp::Mounted => "mounted",
            AdoptProp::Mountpoint => "mountpoint",
            AdoptProp::Used => "used",
        }
    }
}

/// One step of taking over datasets a Proxmox VE node created (`zfs_adopt`). The sources lie below a policy `adopt_sources` name,
/// everything the step makes below a `zfs_roots` name; nothing outside the two lists is touched, and no value comes from the caller
/// except the names and the guest id.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "step", deny_unknown_fields)]
pub enum ZfsAdoptStep {
    /// `zfs get -Hp -o property,value NAMES DATASET`
    Props {
        dataset: ZfsName,
        names: Vec<AdoptProp>,
    },
    /// The properties set locally on the source that a clone must get again (the helper filters the list; see `zfs::local_props`).
    LocalProps { dataset: ZfsName },
    /// Bytes the guest changed in the dataset since `DATASET@SNAP` (0: the snapshot's data is exactly the data). The helper counts the
    /// data records of the incremental stream between the snapshot and a temporary one of its own, which it destroys again.
    ChangedSince { dataset: ZfsName, snap: SnapLabel },
    /// `zfs create -p -o mountpoint=none PARENT` when missing.
    EnsureParent { dataset: ZfsName },
    /// `zfs clone` of `DATASET@SNAP` into TARGET with the guest's mark, the source's local properties and, for a file system, no mount
    /// and the size as `refquota`.
    Clone {
        dataset: ZfsName,
        snap: SnapLabel,
        target: ZfsName,
        guest: VmId,
        size_bytes: Option<u64>,
    },
    /// `zfs rename SOURCE TARGET`: the source dataset moves below a Horcrux root (marked) and the guest keeps its data.
    Rename { dataset: ZfsName, target: ZfsName },
    /// Undo a `rename`: back to the name the source had.
    Unrename { dataset: ZfsName, target: ZfsName },
    /// `zfs destroy DATASET` of a clone this feature made (it carries the helper's mark).
    Destroy { dataset: ZfsName },
}

/// The strict top level of a ruleset script. Every statement outside braces is `table F T`, `delete table F T` or
/// `table F T {` (a block that ends with a line that is exactly `}`); no other command (`flush ruleset`, `include`, `define`,
/// another table's rules) can be written. Inside a block only nft's table grammar exists; `include`, `$`, backslash,
/// backtick and control characters are refused, `#` starts a comment, and a quote must close on its line.
pub fn nft_script_tables(s: &str) -> Result<Vec<(NftFamily, String)>, String> {
    if s.len() > NFT_SCRIPT_MAX {
        return Err("ruleset is too large".into());
    }
    if !s
        .chars()
        .all(|c| c == '\n' || c == '\t' || (' '..='~').contains(&c))
        || s.contains(['\\', '`', '$'])
        || s.to_ascii_lowercase().contains("include")
    {
        return Err("ruleset has a character or word that is not allowed".into());
    }
    let mut out = Vec::new();
    let mut depth: i32 = 0;
    for line in s.lines() {
        // a `#` comment runs to the end of the line; braces and quotes in it count for nothing
        // `run` is the depth while scanning the line: it may touch 0 only on a line that is exactly `}` (never `} table x {`)
        let (mut run, mut touched_zero, mut inq, mut end) = (depth, false, false, line.len());
        for (i, c) in line.char_indices() {
            match c {
                '"' => inq = !inq,
                '#' if !inq => {
                    end = i;
                    break;
                }
                '{' if !inq && depth > 0 => run += 1,
                '}' if !inq && depth > 0 => {
                    run -= 1;
                    touched_zero |= run <= 0;
                }
                _ => {}
            }
        }
        if inq {
            return Err("a quote is not closed on its line".into());
        }
        let t = line[..end].trim();
        if t.is_empty() {
            continue;
        }
        if depth == 0 {
            let w: Vec<&str> = t.split_whitespace().collect();
            let (fam, tab, open) = match w.as_slice() {
                ["table", f, t] | ["delete", "table", f, t] => (*f, *t, false),
                ["table", f, t, "{"] => (*f, *t, true),
                _ => return Err(format!("not a statement the helper accepts: {:?}", clip(t))),
            };
            let f = NftFamily::parse(fam).ok_or("unknown nft family")?;
            NftTable::new(tab).map_err(|e| e.to_string())?;
            out.push((f, tab.to_string()));
            if open {
                depth = 1;
            }
        } else {
            depth = run;
            if depth < 0 || (touched_zero && t != "}") {
                return Err("braces do not balance".into());
            }
        }
    }
    if depth != 0 || out.is_empty() {
        return Err("ruleset is empty or a block is not closed".into());
    }
    Ok(out)
}

/// One nftables change, typed. The helper only ever runs these against tables its policy lists.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "verb", rename_all = "snake_case", deny_unknown_fields)]
pub enum NftCmd {
    AddTable {
        family: NftFamily,
        table: NftTable,
    },
    FlushTable {
        family: NftFamily,
        table: NftTable,
    },
    DeleteTable {
        family: NftFamily,
        table: NftTable,
    },
    AddChain {
        family: NftFamily,
        table: NftTable,
        chain: NftChain,
        base: Option<BaseChain>,
    },
    FlushChain {
        family: NftFamily,
        table: NftTable,
        chain: NftChain,
    },
    DeleteChain {
        family: NftFamily,
        table: NftTable,
        chain: NftChain,
    },
    AddRule {
        family: NftFamily,
        table: NftTable,
        chain: NftChain,
        rule: NftRule,
    },
    DeleteRule {
        family: NftFamily,
        table: NftTable,
        chain: NftChain,
        handle: u64,
    },
    /// `nft list table`: the answer's `data.text` is the listing.
    ListTable {
        family: NftFamily,
        table: NftTable,
    },
    /// `nft [-a] list chain`: the answer's `data.text` is the listing (`handles`: with rule handles).
    ListChain {
        family: NftFamily,
        table: NftTable,
        chain: NftChain,
        handles: bool,
    },
}

impl NftCmd {
    pub fn table(&self) -> &NftTable {
        match self {
            NftCmd::AddTable { table, .. }
            | NftCmd::FlushTable { table, .. }
            | NftCmd::DeleteTable { table, .. }
            | NftCmd::AddChain { table, .. }
            | NftCmd::FlushChain { table, .. }
            | NftCmd::DeleteChain { table, .. }
            | NftCmd::AddRule { table, .. }
            | NftCmd::DeleteRule { table, .. }
            | NftCmd::ListTable { table, .. }
            | NftCmd::ListChain { table, .. } => table,
        }
    }

    /// The `nft` argument list for this command (the helper's only way to build one).
    pub fn argv(&self) -> Vec<String> {
        let s = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<String>>();
        match self {
            NftCmd::AddTable { family, table } => {
                s(&["add", "table", family.as_str(), table.as_str()])
            }
            NftCmd::FlushTable { family, table } => {
                s(&["flush", "table", family.as_str(), table.as_str()])
            }
            NftCmd::DeleteTable { family, table } => {
                s(&["delete", "table", family.as_str(), table.as_str()])
            }
            NftCmd::AddChain {
                family,
                table,
                chain,
                base,
            } => {
                let mut v = s(&[
                    "add",
                    "chain",
                    family.as_str(),
                    table.as_str(),
                    chain.as_str(),
                ]);
                if let Some(b) = base {
                    let kind = match b.kind {
                        ChainType::Filter => "filter",
                        ChainType::Nat => "nat",
                        ChainType::Route => "route",
                    };
                    let hook = match b.hook {
                        Hook::Prerouting => "prerouting",
                        Hook::Input => "input",
                        Hook::Forward => "forward",
                        Hook::Output => "output",
                        Hook::Postrouting => "postrouting",
                    };
                    let mut spec = format!("{{ type {kind} hook {hook} priority {} ;", b.priority);
                    if let Some(p) = b.policy {
                        spec.push_str(if p == Verdict::Accept {
                            " policy accept ;"
                        } else {
                            " policy drop ;"
                        });
                    }
                    spec.push_str(" }");
                    v.push(spec);
                }
                v
            }
            NftCmd::FlushChain {
                family,
                table,
                chain,
            } => s(&[
                "flush",
                "chain",
                family.as_str(),
                table.as_str(),
                chain.as_str(),
            ]),
            NftCmd::DeleteChain {
                family,
                table,
                chain,
            } => s(&[
                "delete",
                "chain",
                family.as_str(),
                table.as_str(),
                chain.as_str(),
            ]),
            NftCmd::AddRule {
                family,
                table,
                chain,
                rule,
            } => s(&[
                "add",
                "rule",
                family.as_str(),
                table.as_str(),
                chain.as_str(),
                rule.as_str(),
            ]),
            NftCmd::DeleteRule {
                family,
                table,
                chain,
                handle,
            } => {
                let mut v = s(&[
                    "delete",
                    "rule",
                    family.as_str(),
                    table.as_str(),
                    chain.as_str(),
                    "handle",
                ]);
                v.push(handle.to_string());
                v
            }
            NftCmd::ListTable { family, table } => {
                s(&["list", "table", family.as_str(), table.as_str()])
            }
            NftCmd::ListChain {
                family,
                table,
                chain,
                handles,
            } => {
                let mut v = Vec::new();
                if *handles {
                    v.push("-a".to_string());
                }
                v.extend(s(&[
                    "list",
                    "chain",
                    family.as_str(),
                    table.as_str(),
                    chain.as_str(),
                ]));
                v
            }
        }
    }

    /// Typed form of an `nft` argument list as horcrux-sdn writes them (`["add", "rule", "inet", T, C, expr]`, ...).
    pub fn from_args(a: &[&str]) -> Result<NftCmd, ProtoError> {
        let bad = || {
            ProtoError::Refused(format!(
                "nft {}: not a command the helper knows",
                clip(&a.join(" "))
            ))
        };
        let fam = |s: &str| NftFamily::parse(s).ok_or_else(bad);
        let tab = |s: &str| NftTable::new(s);
        let cha = |s: &str| NftChain::new(s);
        Ok(match a {
            ["add", "table", f, t] => NftCmd::AddTable {
                family: fam(f)?,
                table: tab(t)?,
            },
            ["flush", "table", f, t] => NftCmd::FlushTable {
                family: fam(f)?,
                table: tab(t)?,
            },
            ["delete", "table", f, t] => NftCmd::DeleteTable {
                family: fam(f)?,
                table: tab(t)?,
            },
            ["add", "chain", f, t, c] => NftCmd::AddChain {
                family: fam(f)?,
                table: tab(t)?,
                chain: cha(c)?,
                base: None,
            },
            ["add", "chain", f, t, c, spec] => NftCmd::AddChain {
                family: fam(f)?,
                table: tab(t)?,
                chain: cha(c)?,
                base: Some(parse_base_chain(spec).ok_or_else(bad)?),
            },
            ["flush", "chain", f, t, c] => NftCmd::FlushChain {
                family: fam(f)?,
                table: tab(t)?,
                chain: cha(c)?,
            },
            ["delete", "chain", f, t, c] => NftCmd::DeleteChain {
                family: fam(f)?,
                table: tab(t)?,
                chain: cha(c)?,
            },
            ["add", "rule", f, t, c, rule] => NftCmd::AddRule {
                family: fam(f)?,
                table: tab(t)?,
                chain: cha(c)?,
                rule: NftRule::new(rule)?,
            },
            ["delete", "rule", f, t, c, "handle", h] => NftCmd::DeleteRule {
                family: fam(f)?,
                table: tab(t)?,
                chain: cha(c)?,
                handle: h.parse().map_err(|_| bad())?,
            },
            ["list", "table", f, t] => NftCmd::ListTable {
                family: fam(f)?,
                table: tab(t)?,
            },
            ["-a", "list", "chain", f, t, c] => NftCmd::ListChain {
                family: fam(f)?,
                table: tab(t)?,
                chain: cha(c)?,
                handles: true,
            },
            ["list", "chain", f, t, c] => NftCmd::ListChain {
                family: fam(f)?,
                table: tab(t)?,
                chain: cha(c)?,
                handles: false,
            },
            _ => return Err(bad()),
        })
    }
}

/// `{ type filter hook input priority 0 ; policy drop ; }` (spaces and the optional policy as nft takes them).
pub fn parse_base_chain(spec: &str) -> Option<BaseChain> {
    let inner = spec.trim().strip_prefix('{')?.strip_suffix('}')?;
    let mut kind = None;
    let mut hook = None;
    let mut prio = None;
    let mut policy = None;
    for part in inner.split(';') {
        let t: Vec<&str> = part.split_whitespace().collect();
        match t.as_slice() {
            [] => {}
            ["type", k, "hook", h, "priority", p] => {
                kind = Some(match *k {
                    "filter" => ChainType::Filter,
                    "nat" => ChainType::Nat,
                    "route" => ChainType::Route,
                    _ => return None,
                });
                hook = Some(match *h {
                    "prerouting" => Hook::Prerouting,
                    "input" => Hook::Input,
                    "forward" => Hook::Forward,
                    "output" => Hook::Output,
                    "postrouting" => Hook::Postrouting,
                    _ => return None,
                });
                prio = Some(p.parse::<i32>().ok().filter(|p| (-500..=500).contains(p))?);
            }
            ["policy", "accept"] => policy = Some(Verdict::Accept),
            ["policy", "drop"] => policy = Some(Verdict::Drop),
            _ => return None,
        }
    }
    Some(BaseChain {
        kind: kind?,
        hook: hook?,
        priority: prio?,
        policy,
    })
}

// ---------------------------------------------------------------------
// Requests
// ---------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    pub v: u32,
    /// Echoed in the answer.
    pub id: u64,
    pub call: Op,
}

/// Only these exact init names can appear in either policy or requests.
macro_rules! service_names {
    ($name:ident, $($variant:ident => $wire:literal),+ $(,)?) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
        pub enum $name {
            $(#[serde(rename = $wire)] $variant),+
        }
        impl $name {
            pub fn as_str(self) -> &'static str {
                match self { $(Self::$variant => $wire),+ }
            }
        }
    };
}

service_names!(ServiceUnit,
    Guests => "horcrux-guests", ZramSwap => "zram-swap", Corosync => "corosync", Pacemaker => "pacemaker", Smbd => "smbd",
    Nmbd => "nmbd", Winbind => "winbind", Slapd => "slapd", Nslcd => "nslcd", Chronyd => "chronyd", Ntpd => "ntpd",
    NfsServer => "nfs-server", NfsKernelServer => "nfs-kernel-server",
    Rsync => "rsync", Tgt => "tgt", Target => "target", Netatalk => "netatalk",
    Docker => "docker", Incus => "incus",
    Proftpd => "proftpd", Nginx => "nginx", AvahiDaemon => "avahi-daemon", Sshd => "sshd",
    Rpcbind => "rpcbind", NfsMountd => "nfs-mountd",
);
service_names!(ServiceVerb,
    Start => "start", Stop => "stop", Restart => "restart",
    Reload => "reload", Status => "status",
    BootEnable => "boot_enable", BootDisable => "boot_disable", BootEnabled => "boot_enabled",
);
/// The link type of a VLAN device: 802.1Q (the customer tag), or 802.1ad (the QinQ service tag).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VlanProtocol {
    #[default]
    Dot1q,
    Dot1ad,
}

fn yes() -> bool {
    true
}

service_names!(ClusterVerb, Quorum => "quorum", Version => "version");
service_names!(IpmiVerb, Sensors => "sensors");
service_names!(FenceAgent, Ipmi => "ipmi", Snmp => "snmp", Libvirt => "libvirt");
service_names!(FenceVerb, Off => "off", SoftOff => "soft_off", On => "on", Reboot => "reboot", Status => "status");
service_names!(PowerAction, Reboot => "reboot");

pub mod svc_net_types;
pub use svc_net_types::*;
pub mod sec_types;
pub use sec_types::*;
pub mod root_types;
pub use root_types::*;
pub mod nas_types;
pub use nas_types::*;
pub mod nas_disk_types;
pub use nas_disk_types::*;

/// The operations, family by family. Adding one means adding a variant here, its checks in `ops`, a hostile test and a
/// line in docs/HORCRUX-PRIVILEGES.md.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum Op {
    Ping {},
    ImageCompare {
        src: AbsPath,
        dst: AbsPath,
        format: SourceFormat,
    },
    /// `virsh undefine DOMAIN --keep-nvram --keep-tpm` of a domain that is shut off (the import cleanup of a migrated libvirt guest).
    LibvirtUndefine {
        domain: LibvirtName,
    },
    ImageFlatten {
        src: AbsPath,
        dst: AbsPath,
    },
    InterfaceAddress {
        dev: IfName,
        addr: std::net::IpAddr,
        prefix: u8,
        add: bool,
        nodad: bool,
    },
    PortVlans {
        port: IfName,
        first: u16,
        last: u16,
        add: bool,
        local: bool,
    },
    ScanMount {
        image: AbsPath,
        ro: bool,
    },
    /// Give one scan mount back: the mount point `scan_mount` answered with; none = the only one that is held.
    ScanUnmount {
        #[serde(default)]
        mountpoint: Option<AbsPath>,
    },
    FenceAction {
        agent: FenceAgent,
        target: String,
        verb: FenceVerb,
        dry_run: bool,
    },
    SysGroupMember {
        group: String,
        user: String,
        add: bool,
    },
    /// Write the configuration of one DHCP/DNS server from typed fields (below a policy `dhcp_roots` directory, closed to the API)
    /// and start `dnsmasq` on it. The interface must be a bridge or VLAN link and carry an address the policy lists.
    DnsmasqRun {
        dir: AbsPath,
        net: DnsmasqNet,
    },
    /// Stop the `dnsmasq` whose pid record the helper owns in `dir`; `purge` also removes its configuration and leases.
    DnsmasqStop {
        dir: AbsPath,
        id: IfName,
        purge: bool,
    },
    /// Start the runtime sensor (Falco): the helper renders its configuration, keeps the JSON lines in a file only the API group
    /// can read, runs one process in its own cgroup and supervises it. The program, plug-in and rule files must be the policy's.
    SensorStart {
        settings: SensorSettings,
    },
    SensorStop {},
    SensorStatus {},
    /// Unpack the tar FILE `archive` (in a scratch directory of the API) into the new directory `stage` below a policy `move_roots`
    /// directory: numeric owners, extended attributes; members are checked one by one before they reach the extractor.
    TarExtract {
        archive: AbsPath,
        stage: AbsPath,
    },
    /// Write the top level of `stage` (below a policy `move_roots` directory) into a new tar FILE in a scratch directory of the API.
    TarCreate {
        stage: AbsPath,
        archive: AbsPath,
    },
    /// What the helper knows about an encrypted volume (read only).
    CryptVolumeQuery {
        volume: CryptVolume,
    },
    /// Create an encrypted volume (root-only key file, made by the helper) and mount it at a policy `crypt_mountpoints` directory.
    CryptVolumeCreate {
        volume: CryptVolume,
        mountpoint: AbsPath,
        size_bytes: u64,
    },
    /// Unlock and mount a volume the node created earlier. Idempotent.
    CryptVolumeOpen {
        volume: CryptVolume,
        mountpoint: AbsPath,
    },
    /// The node's management link tool `--mgmt-apply -` (the tool path is the policy's), the record on its stdin.
    MgmtApply {
        record: MgmtRecordWire,
        live: bool,
        timeout_secs: u32,
    },
    /// The rollback timer's `try-apply` (path from the policy), the record on its stdin.
    NetguardTryApply {
        record: MgmtRecordWire,
        confirm: GuardConfirm,
        rollback_secs: u32,
        timeout_secs: u32,
    },
    /// `horcrux-netguard confirm` or `rollback`.
    NetguardAnswer {
        verb: GuardVerb,
    },
    /// A bond for the host network page (`ip link add .. type bond`). Direct mode only: the daemon does not create bonds.
    BondCreate {
        name: IfName,
        mode: BondMode,
        miimon: u32,
        xmit_hash_policy: Option<HashPolicy>,
    },
    ClusterQuery {
        verb: ClusterVerb,
    },
    KernelLog {
        lines: u16,
    },
    IpmiQuery {
        verb: IpmiVerb,
    },
    /// The same verbs for any init service by name: only a root API that runs the operations itself (no policy, `Ctx::direct`) is
    /// served; the daemon refuses it, because its services are the policy list of `service_control`.
    ServiceControlLocal {
        name: ServiceName,
        verb: ServiceVerb,
    },
    ServiceControl {
        unit: ServiceUnit,
        verb: ServiceVerb,
    },
    HostPower {
        action: PowerAction,
    },
    /// The detection engine's block table: its policy-listed table, one fixed layout (two timeout sets, two drop rules).
    SecBlock {
        table: NftTable,
        change: BlockChange,
    },
    /// `auditctl -s` or `-l`.
    AuditQuery {
        verb: AuditQueryVerb,
    },
    /// `auditctl -D -k hx-KIND`: only Horcrux's own keys.
    AuditDelete {
        kind: AuditKind,
    },
    /// Write this fixed-layout rule set to its drop-in file and load it (`auditctl -R` of a file the helper writes). A failed load
    /// removes the drop-in again.
    AuditLoad {
        rules: AuditRuleSet,
        file: AuditRulesFile,
    },
    /// Remove a rules drop-in the helper may write.
    AuditRemoveFile {
        file: AuditRulesFile,
    },
    /// `sshd -T`, `nft list tables`, `nft list ruleset`, `journalctl --rotate` or `journalctl --vacuum-time=1s`: one verb, no arguments.
    HostAdmin {
        verb: HostVerb,
    },
    /// `ausearch --checkpoint ... --start checkpoint --format raw` with the helper's own checkpoint; `reset` forgets the checkpoint first.
    AuditSearch {
        reset: bool,
    },
    /// AIDE `--init`, `--check`, `--update` or `--version` with a configuration the helper renders; init and accept move the new
    /// baseline into place. `program` names another AIDE only for a root API that calls the operation itself.
    IntegrityRun {
        verb: IntegrityVerb,
        params: IntegrityParams,
        program: Option<AbsPath>,
    },
    /// One `horcrux-be` verb with typed names.
    BootEnv {
        verb: BootEnvVerb,
    },
    /// `horcrux role migrate start|back`, detached.
    RoleMigrate {
        verb: RoleMigrateVerb,
    },
    /// One `smartctl` verb on a whole block device.
    DiskSmart {
        device: AbsPath,
        verb: SmartVerb,
    },
    /// `horcrux-update-policy tracks|status|apply` with the setting as fixed fields.
    UpdateEngine {
        verb: UpdateEngineVerb,
        setting: Option<UpdateSetting>,
    },
    /// `net ads join -U user domain` with the password on standard input. The domain must be in the policy's `directory_domains`.
    DirectoryJoin {
        domain: DirectoryDomain,
        admin_user: DirectoryUser,
        password: DirectoryPassword,
        /// `createcomputer=OU`
        #[serde(default, skip_serializing_if = "Option::is_none")]
        computer_ou: Option<DirectoryOu>,
        /// `--no-dns-updates`
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        no_dns_updates: bool,
    },
    /// `net ads leave`, only while the host is joined (`net ads testjoin`).
    DirectoryLeave {},
    /// One fixed `net` verb on the machine account of a joined host: DNS records, trust password, cache, keytab from the machine
    /// account. Refused unless the policy lists a domain and `net ads testjoin` says the host is joined (cache flush: listed only).
    DirectoryMachine {
        verb: MachineVerb,
    },
    /// Put one principal's keys into a keytab the helper keeps (root-owned 0600 in a root-owned directory, written by a rename).
    /// The password travels on the request and reaches `ktutil` on standard input; never an argument, a file or the answer.
    KeytabInstall {
        name: KeytabName,
        principal: KrbPrincipal,
        password: DirectoryPassword,
        kvno: u8,
        enctypes: Vec<KrbEnctype>,
    },
    /// Take every entry of `principal` out of the named keytab.
    KeytabRemove {
        name: KeytabName,
        principal: KrbPrincipal,
    },
    /// The principals in the named keytab (the file is root-only: the API account cannot read it).
    KeytabList {
        name: KeytabName,
    },
    /// One change to a NAS account or group (useradd, usermod, userdel, groupadd, groupdel, chpasswd, smbpasswd, authorized_keys):
    /// only accounts in the group `horcrux-nas` with an id of the NAS range, passwords on standard input.
    NasUser {
        act: NasUserAct,
    },
    /// Owner, group, mode and ACL of a path below the policy's `nas.roots` (no `/`, `/etc`, `/var/lib/horcrux`); chown and chmod are
    /// system calls on a handle opened without following links, `setfacl` gets that handle.
    PathAcl {
        path: AbsPath,
        owner: Option<NasOwner>,
        group: Option<NasOwner>,
        mode: Option<u32>,
        recursive: bool,
        acl: Option<AclChange>,
    },
    /// An include file of a NAS service: the text is checked by the helper (its own rules, then the service's checker) and installed
    /// atomically; a text the checker refuses leaves the old file in place.
    ConfigInstall {
        target: ConfigTarget,
        name: ConfigName,
        text: ConfigText,
    },
    /// Remove an include file the helper may install.
    ConfigRemove {
        target: ConfigTarget,
        name: ConfigName,
    },
    /// One call on a container engine's own API socket (Docker, Podman, Incus, LXD): typed fields only, the managed mark rule of
    /// `ops::engine`.
    Engine {
        engine: EngineKind,
        call: EngineCall,
    },
    // -- family 1: VM start --------------------------------------------------------------------------------
    /// Start QEMU for `vm_id` as the VM's own account: grants, sockets, log, seccomp, `setsid`. `binary` must be one of the
    /// policy's QEMU binaries; `args` is the final command line, checked token by token.
    VmLaunch {
        vm_id: VmId,
        binary: AbsPath,
        args: Vec<String>,
    },
    /// SIGTERM, then SIGKILL, the QEMU processes of an isolated VM (found by the account's uid and the pidfile argument).
    VmStop {
        vm_id: VmId,
        term_grace_ms: u32,
        kill_grace_ms: u32,
    },
    /// Remove every ACL entry the VM's account was given.
    VmRelease {
        vm_id: VmId,
    },
    /// A VM that is gone for good: release, forget its status, free its account.
    VmForget {
        vm_id: VmId,
    },
    /// Hot-plug: give the running VM's account access to one more path.
    VmGrant {
        vm_id: VmId,
        path: AbsPath,
        access: Access,
    },
    /// Hot-plug by the VM's QMP socket path (live copy target, USB hot-plug): the helper finds the VM whose monitor that is.
    VmGrantViaSocket {
        qmp: AbsPath,
        path: AbsPath,
        access: Access,
    },
    /// Give the running VM's account access to the USB device with these ids.
    VmGrantUsb {
        vm_id: VmId,
        vendor: u16,
        product: u16,
    },
    /// Create the tap of NIC `index` of `vm_id` (its name is derived, never given), owned by the VM's account, enslaved to an
    /// existing bridge.
    TapCreate {
        vm_id: VmId,
        index: u8,
        bridge: IfName,
        vlan: Option<u16>,
        rate_mbps: Option<u32>,
        /// Queue pairs (`ip tuntap add ... multi_queue`); absent = a single-queue tap.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        queues: Option<u8>,
    },
    /// Remove every tap of the VM.
    TapRemoveAll {
        vm_id: VmId,
    },
    // -- family 2: network -----------------------------------------------------------------------------------
    /// `ip link add name N type bridge` (an existing bridge is fine), optionally VLAN-aware, then up.
    BridgeCreate {
        name: IfName,
        vlan_filtering: bool,
        /// Bring the bridge up at the end (the default). The SDN zones create theirs down, switch IPv6 off on it and only then bring it up.
        #[serde(default = "yes")]
        up: bool,
    },
    /// Delete a bridge, VLAN or VXLAN link or a tap (never a physical NIC).
    LinkDelete {
        name: IfName,
    },
    /// Bring a bridge, VLAN or VXLAN link or a tap up or down.
    LinkSetState {
        name: IfName,
        up: bool,
    },
    BridgePortAdd {
        bridge: IfName,
        port: IfName,
    },
    BridgePortRemove {
        port: IfName,
    },
    BridgeVlanFiltering {
        bridge: IfName,
        on: bool,
    },
    /// `ip link add link P name N type vlan [protocol 802.1ad] id V`, then up. `protocol` is the QinQ service tag's link type.
    VlanCreate {
        parent: IfName,
        id: u16,
        name: IfName,
        #[serde(default)]
        protocol: VlanProtocol,
    },
    /// The SDN zone's VXLAN carrier `ip link add NAME type vxlan id VNI dstport PORT [local L]` (no underlay device), enslaved to the
    /// zone's bridge. The name must be `vx<vni>` and the bridge one the policy's `sdn_bridges` lists.
    VxlanLink {
        name: IfName,
        vni: u32,
        port: u16,
        local: Option<std::net::IpAddr>,
        bridge: IfName,
    },
    /// One entry of a VXLAN link's head-end replication list: `bridge fdb append|del 00:00:00:00:00:00 dev DEV dst D`.
    FdbFlood {
        dev: IfName,
        dst: std::net::IpAddr,
        add: bool,
    },
    /// `net.ipv6.conf.DEV.disable_ipv6 = 1` on an SDN bridge (no link-local address: nothing of the host listens on it).
    LinkIpv6Off {
        dev: IfName,
    },
    /// `net.ipv4.ip_forward = 1` (a node that masquerades SDN subnets).
    IpForwardOn {},
    /// `ip route replace default via G dev D`.
    RouteDefaultSet {
        via: std::net::IpAddr,
        dev: IfName,
    },
    /// One nftables change in a table of the policy's list.
    Nft {
        cmd: NftCmd,
    },
    /// A whole ruleset for tables of the policy's list, loaded in one transaction (`nft -f -`), or only checked (`nft -c -f -`).
    NftRuleset {
        script: NftScript,
        check_only: bool,
    },
    /// Load a kernel module of the policy's list (`modprobe`).
    ModuleLoad {
        name: ModuleName,
    },
    // -- family 3: storage ---------------------------------------------------------------------------------
    /// Drop the owner record of a disk (it was detached from its VM). Refused while the VM it was made for runs.
    DiskOwnerRelease {
        path: AbsPath,
    },
    /// `qemu-img create` of a new image below a write root; a backing file must be readable by policy.
    ImageCreate {
        path: AbsPath,
        format: ImageFormat,
        size_bytes: u64,
        backing: Option<AbsPath>,
        backing_format: Option<ImageFormat>,
        vm_id: Option<VmId>,
    },
    /// Grow an image (never shrink); refused while a running VM holds it.
    ImageResize {
        path: AbsPath,
        format: ImageFormat,
        size_bytes: u64,
    },
    /// `qemu-img convert -O FORMAT SRC DST` into a new file.
    ImageConvert {
        src: AbsPath,
        dst: AbsPath,
        format: ImageFormat,
        vm_id: Option<VmId>,
        /// The source's own format (`-f`); none = let qemu-img probe it.
        #[serde(default)]
        src_format: Option<SourceFormat>,
        /// Read this internal qcow2 snapshot of the source (`-l snapshot.name=`); the source may be open in a running VM.
        #[serde(default)]
        from_snapshot: Option<SnapLabel>,
        /// Send the tool's percentage as interim `progress` frames before the answer (only a client that reads them asks).
        #[serde(default)]
        progress: bool,
    },
    /// Turn a verified qcow2 download the API account owns (below a policy `ingest_roots` directory) into a new qcow2 below a write root, and
    /// grow it to `size_bytes` when that is more than it has. The helper copies the file to a private file first and refuses an image with a
    /// backing file or an external data file; the source is never read twice.
    ImageIngest {
        src: AbsPath,
        dst: AbsPath,
        size_bytes: Option<u64>,
        vm_id: Option<VmId>,
    },
    /// The PID of a running LXC container's init process: `lxc-info [-P PATH] -n NAME -p -H` (a read; the answer's `text` is the PID).
    LxcInitPid {
        name: ContainerName,
        lxc_path: Option<AbsPath>,
    },
    /// A plain sparse copy of an image into a new file.
    ImageCopy {
        src: AbsPath,
        dst: AbsPath,
        vm_id: Option<VmId>,
    },
    /// `qemu-img info --output=json -U`
    ImageInfo {
        path: AbsPath,
    },
    /// Delete an image file below a write root (refused while a running VM holds it).
    ImageDelete {
        path: AbsPath,
    },
    /// A cloud-init NoCloud seed ISO (volume id `cidata`) from the three files, built by the helper.
    CloudInitIso {
        path: AbsPath,
        user_data: CloudText,
        meta_data: CloudText,
        network_config: Option<CloudText>,
        vm_id: Option<VmId>,
    },
    /// The unattended-install disc of a pentest or Windows template VM: an ISO (volume id `HXANSWERS`) holding one file, built by the
    /// helper next to the VM's disk, like the cloud-init seed.
    AnswersIso {
        path: AbsPath,
        file_name: AnswerFileName,
        content: CloudText,
        vm_id: Option<VmId>,
    },
    /// Create a volume below a root of the policy's `zfs_roots`; the helper marks it as managed. `vm_id` records which VM owns it.
    ZfsVolumeCreate {
        dataset: ZfsName,
        size_bytes: u64,
        sparse: bool,
        vm_id: Option<VmId>,
    },
    /// Destroy a managed dataset or volume (never a pool, never one without the helper's mark, never one a running VM holds).
    ZfsDestroy {
        dataset: ZfsName,
        recursive: bool,
    },
    ZfsSnapshot {
        dataset: ZfsName,
        snap: SnapLabel,
    },
    ZfsSnapshotDestroy {
        dataset: ZfsName,
        snap: SnapLabel,
    },
    ZfsRollback {
        dataset: ZfsName,
        snap: SnapLabel,
        /// `zfs rollback -r`: also destroy the snapshots newer than `snap` (of this dataset only, never clones)
        #[serde(default)]
        destroy_newer: bool,
    },
    ZfsClone {
        dataset: ZfsName,
        snap: SnapLabel,
        target: ZfsName,
    },
    ZfsVolumeResize {
        dataset: ZfsName,
        size_bytes: u64,
    },
    /// A full copy of a snapshot into a new dataset: `zfs send DATASET@SNAP | zfs receive TARGET`, run by the helper (no shell).
    ZfsCopy {
        dataset: ZfsName,
        snap: SnapLabel,
        target: ZfsName,
    },
    ZfsSetCompression {
        dataset: ZfsName,
        compression: ZfsCompression,
    },
    /// `zfs send [-i FROM] DATASET@SNAP > PATH` (PATH is a new file below the policy's write roots).
    ZfsSendToFile {
        dataset: ZfsName,
        snap: SnapLabel,
        from_snap: Option<SnapLabel>,
        path: AbsPath,
    },
    /// `zfs receive TARGET < PATH` (PATH is a file below the policy's roots; TARGET below a ZFS root).
    ZfsReceiveFromFile {
        path: AbsPath,
        target: ZfsName,
    },
    ZpoolScrub {
        pool: PoolName,
        stop: bool,
    },
    ZfsQuery {
        query: ZfsQuery,
    },
    /// Create a NAS pool on whole disks. Every disk passes `own::disk_guard` first (listed in `pool_devices`, blank or helper-made,
    /// not in use in any way); the pool name must hold a policy `zfs_roots` name. Never `-f`.
    ZpoolCreate {
        pool: PoolName,
        layout: ZpoolLayout,
        devices: Vec<AbsPath>,
    },
    /// Create a NAS share's file system below a policy ZFS root; the helper sets its mark.
    ZfsFsCreate {
        dataset: ZfsName,
    },
    /// Destroy a pool the helper made (every disk of it carries the helper's record). Never `-f`.
    ZpoolDestroy {
        pool: PoolName,
    },
    /// One property of a marked dataset from a fixed list, with a value checked against the property.
    ZfsSetProp {
        dataset: ZfsName,
        prop: ZfsProp,
        value: ZfsPropValue,
    },
    /// A quota, refquota, user or group quota on a marked dataset.
    ZfsSetQuota {
        dataset: ZfsName,
        kind: QuotaKind,
        limit: QuotaLimit,
    },
    /// Hold or release a snapshot of a marked dataset.
    ZfsHold {
        dataset: ZfsName,
        snap: SnapLabel,
        tag: HoldTag,
        release: bool,
    },
    /// Read-only questions about NAS datasets and pools.
    ZfsNasRead {
        read: NasZfsRead,
    },
    /// Clear the signatures of a disk that passes the same guard (blank, or carrying only what the helper itself made).
    DiskWipe {
        device: AbsPath,
    },
    ZfsAdopt {
        step: ZfsAdoptStep,
    },
    /// Mount a network file system on a new directory below a mount root; the helper makes the directory.
    Mount {
        spec: MountSpec,
        target: AbsPath,
    },
    /// Unmount something the helper mounted (never `-f`, never `-l`).
    Umount {
        target: AbsPath,
    },
    /// The exports an NFS server offers (`showmount -e`).
    ShowMount {
        server: MountHost,
    },
    /// A new RBD image (the helper marks it as its own).
    RbdCreate {
        pool: RbdPoolPath,
        image: RbdName,
        size_bytes: u64,
    },
    /// Remove an RBD image the helper made, that no running VM holds.
    RbdRemove {
        pool: RbdPoolPath,
        image: RbdName,
    },
    RbdSnapCreate {
        pool: RbdPoolPath,
        image: RbdName,
        snap: SnapLabel,
    },
    /// Remove a snapshot of an image the helper made (unprotecting it first; refused while clones depend on it).
    RbdSnapRemove {
        pool: RbdPoolPath,
        image: RbdName,
        snap: SnapLabel,
    },
    /// Make a clone independent of its parent snapshot.
    RbdFlatten {
        pool: RbdPoolPath,
        image: RbdName,
    },
    /// Rename an image within its pool (to a name that does not exist).
    RbdRename {
        pool: RbdPoolPath,
        from: RbdName,
        to: RbdName,
    },
    RbdSnapProtect {
        pool: RbdPoolPath,
        image: RbdName,
        snap: SnapLabel,
    },
    RbdSnapRollback {
        pool: RbdPoolPath,
        image: RbdName,
        snap: SnapLabel,
    },
    /// `rbd clone` of a snapshot to a new image.
    RbdClone {
        pool: RbdPoolPath,
        image: RbdName,
        snap: SnapLabel,
        clone: RbdName,
    },
    /// A full copy of a snapshot into a new image: `rbd export | rbd import`, piped by the helper.
    RbdCopy {
        pool: RbdPoolPath,
        image: RbdName,
        snap: SnapLabel,
        target: RbdName,
    },
    /// Grow an image (never shrink).
    RbdResize {
        pool: RbdPoolPath,
        image: RbdName,
        size_bytes: u64,
    },
    /// Replace the contents of a managed RBD image with a disk image: `rbd resize --allow-shrink --size N`, then
    /// `qemu-img convert -n -f FORMAT -O raw SRC rbd:POOL/IMAGE` (the disk import of a VM whose first disk is on RBD).
    ImageToRbd {
        src: AbsPath,
        src_format: SourceFormat,
        pool: RbdPoolPath,
        image: RbdName,
        size_bytes: u64,
    },
    RbdMap {
        pool: RbdPoolPath,
        image: RbdName,
    },
    RbdUnmap {
        device: RbdDevice,
    },
    CephQuery {
        query: CephQuery,
    },
    /// `ip link set dev NAME mtu N` on a bridge, VLAN or VXLAN link.
    LinkMtu {
        name: IfName,
        mtu: u16,
    },
    /// `ip -4 addr flush dev DEV` on a bridge, VLAN or VXLAN link the policy's `interface_addresses` names.
    AddrFlush {
        dev: IfName,
    },
    /// One read of the cluster: `ceph VERB --connect-timeout 8 -f json`, the cephx identity from the policy.
    CephAdminRead {
        verb: CephRead,
    },
    /// One change of the cluster (flag, OSD in/out/purge, recovery throttle, pool, CRUSH rule); see [`CephAct`] for what each needs.
    CephAdmin {
        act: CephAct,
    },
    /// One change to an OSD on this node: stop its daemon, start the OpenRC ones, create it on a guarded blank disk, take a purged one apart.
    CephOsdLocal {
        act: OsdLocal,
    },
    // -- family 2: Open vSwitch and VXLAN -----------------------------------------------------------------
    /// `ovs-vsctl add-br`, marked as the helper's own (`external_ids:horcrux-managed`); the name must match the policy's `ovs_bridges`.
    OvsBridgeCreate {
        name: OvsName,
        netdev: bool,
        fail_mode: Option<OvsFailMode>,
        protocols: Vec<OvsProtocol>,
        controller: Option<OvsController>,
    },
    /// Only a bridge the helper made.
    OvsBridgeDelete {
        name: OvsName,
    },
    OvsPortAdd {
        bridge: OvsName,
        port: OvsName,
        kind: OvsPortKind,
        tag: Option<u16>,
        trunks: Vec<u16>,
    },
    OvsPortDelete {
        bridge: OvsName,
        port: OvsName,
    },
    OvsPortSetTag {
        port: OvsName,
        tag: u16,
    },
    OvsPortSetTrunks {
        port: OvsName,
        trunks: Vec<u16>,
    },
    OvsFlowAdd {
        bridge: OvsName,
        table: u8,
        priority: u16,
        matches: Vec<(OvsField, OvsToken)>,
        actions: Vec<OvsToken>,
    },
    OvsFlowsDelete {
        bridge: OvsName,
    },
    OvsQuery {
        query: OvsWhat,
    },
    /// `ip link add vxlan<vni> type vxlan ...` enslaved to a bridge, up; the name is derived from the VNI.
    VxlanCreate {
        vni: u32,
        local: std::net::IpAddr,
        group: Option<std::net::IpAddr>,
        remotes: Vec<std::net::IpAddr>,
        port: u16,
        bridge: IfName,
        device: IfName,
    },
    VxlanDelete {
        vni: u32,
    },
    /// `bridge fdb append|delete 00:00:00:00:00:00 dev vxlan<vni> dst REMOTE`
    VxlanRemote {
        vni: u32,
        remote: std::net::IpAddr,
        add: bool,
    },
    VxlanQuery {
        query: VxlanWhat,
    },
    /// What a GlusterFS server says about its volumes (read-only).
    GlusterQuery {
        server: MountHost,
        what: GlusterWhat,
    },
    /// A new logical volume, tagged as Horcrux's. The helper only changes volumes that carry its tag, in groups the policy lists.
    LvCreate {
        vg: VgName,
        lv: LvName,
        size_bytes: u64,
        vm_id: Option<VmId>,
    },
    LvRemove {
        vg: VgName,
        lv: LvName,
    },
    LvRename {
        vg: VgName,
        from: LvName,
        to: LvName,
    },
    /// A copy-on-write snapshot LV of `origin`.
    LvSnapshot {
        vg: VgName,
        origin: LvName,
        name: LvName,
        size_bytes: u64,
    },
    /// Merge a snapshot LV back into its origin.
    LvMerge {
        vg: VgName,
        snap: LvName,
    },
    /// Grow only.
    LvExtend {
        vg: VgName,
        lv: LvName,
        size_bytes: u64,
    },
    LvActivate {
        vg: VgName,
        lv: LvName,
        mode: LvmActivation,
    },
    /// A qcow2 image written onto an LV, optionally on top of another LV of the group.
    LvImage {
        vg: VgName,
        lv: LvName,
        virtual_bytes: u64,
        backing: Option<LvName>,
    },
    /// Rebase an LV's qcow2 onto `parent` (none = flatten).
    LvRebase {
        vg: VgName,
        lv: LvName,
        parent: Option<LvName>,
    },
    /// Copy the content of one LV onto another (the destination is the helper's).
    LvCopy {
        vg: VgName,
        src: LvName,
        dst: LvName,
    },
    LvmQuery {
        query: LvmWhat,
    },
    /// `qemu-img measure`: the size a fully allocated qcow2 of this virtual size takes.
    ImageMeasure {
        size_bytes: u64,
    },
    /// A new BtrFS subvolume (below a write root; recorded as the helper's own).
    BtrfsSubvolCreate {
        path: AbsPath,
    },
    /// Delete a subvolume the helper made (never one a running VM holds).
    BtrfsSubvolDelete {
        path: AbsPath,
    },
    BtrfsSnapshot {
        source: AbsPath,
        dest: AbsPath,
        readonly: bool,
    },
    BtrfsQuery {
        what: BtrfsWhat,
    },
    BtrfsSetCompression {
        path: AbsPath,
        algo: BtrfsCompress,
    },
    BtrfsDefrag {
        path: AbsPath,
    },
    /// A scratch directory (`.stage-*`, `.unpack-*`) made directly below a backup root, owned by the API account.
    BackupScratch {
        path: AbsPath,
    },
    BackupScratchRemove {
        path: AbsPath,
    },
    /// `tar | compressor` of plain files of a scratch directory into a new archive below a backup root.
    BackupPack {
        staging: AbsPath,
        names: Vec<ArcName>,
        out: AbsPath,
        compression: ArchiveCompression,
        token: Option<JobToken>,
    },
    /// `decompressor | tar -x` of an archive below a backup root into an empty scratch directory. Only plain top-level files are
    /// extracted; anything else in the archive is refused and removed.
    BackupUnpack {
        archive: AbsPath,
        target: AbsPath,
        compression: ArchiveCompression,
        token: Option<JobToken>,
    },
    /// A volume's file tree from an archive into an existing directory of the write roots.
    BackupRestoreTree {
        archive: AbsPath,
        target: AbsPath,
        compression: ArchiveCompression,
        token: Option<JobToken>,
    },
    /// Stop or continue the processes of a running archive job.
    BackupSignal {
        token: JobToken,
        stop: bool,
    },
    /// Remove an archive (or its `.partial`) below a backup root.
    BackupDelete {
        path: AbsPath,
    },
    /// A standalone qcow2 copy of a VM disk into a new file of a scratch directory.
    DiskExport {
        src: AbsPath,
        dst: AbsPath,
        force_share: bool,
    },
    /// `qemu-img check -f qcow2`; leaked clusters are fine.
    DiskCheck {
        path: AbsPath,
    },
    /// A qcow2 internal snapshot of an image: take it, or go back to it.
    ImageSnapshot {
        path: AbsPath,
        snap: SnapLabel,
        apply: bool,
        /// `qemu-img snapshot -d` (exclusive with `apply`)
        #[serde(default)]
        delete: bool,
    },
    // ---- SAN: iSCSI initiator and target, NVMe-oF, multipath (answers: ok, stdout, stderr of the one fixed command) ----
    IscsiDiscover {
        portal: IscsiPortal,
        timeout_secs: u32,
    },
    IscsiEnsurePath {
        iqn: IscsiIqn,
        portal: IscsiPortal,
        startup_automatic: bool,
        replacement_timeout_secs: u32,
        login_timeout_secs: u32,
        chap: Option<IscsiChap>,
        timeout_secs: u32,
    },
    IscsiLogin {
        iqn: IscsiIqn,
        portal: IscsiPortal,
        timeout_secs: u32,
    },
    IscsiLogout {
        iqn: IscsiIqn,
        portal: IscsiPortal,
        timeout_secs: u32,
    },
    IscsiRemovePath {
        iqn: IscsiIqn,
        portal: IscsiPortal,
        timeout_secs: u32,
    },
    IscsiSessions {
        detail: bool,
        timeout_secs: u32,
    },
    IscsiSetChap {
        iqn: IscsiIqn,
        portal: IscsiPortal,
        chap: IscsiChap,
    },
    /// A file-backed LUN on the local target (`targetcli`): the image goes below a target root, new, marked as the helper's.
    TargetLunCreate {
        iqn: IscsiIqn,
        lun_id: u16,
        size_bytes: u64,
    },
    TargetLunDelete {
        iqn: IscsiIqn,
        lun_id: u16,
    },
    /// One step on a local iSCSI target the policy manages (create, delete, ACL, CHAP, block LUN, ...).
    NasTarget {
        iqn: IscsiIqn,
        verb: TargetVerb,
    },
    /// Linux disk quotas (`setquota` and its kin) on a path below a NAS root.
    NasFsQuota {
        path: AbsPath,
        step: FsQuotaStep,
    },
    /// The local target as a whole: list, sessions, save, restore.
    NasTargetGlobal {
        step: TargetGlobal,
    },
    NvmeLoadTransport {
        transport: NvmeTr,
    },
    NvmeEnsureHostnqn {},
    NvmeDiscover {
        transport: NvmeTr,
        host: MountHost,
        port: u16,
        timeout_secs: u32,
    },
    NvmeConnect {
        transport: NvmeTr,
        host: MountHost,
        port: u16,
        subnqn: NvmeNqn,
        /// -1 = never give up (nvme-cli's own meaning)
        ctrl_loss_tmo_secs: i32,
        reconnect_delay_secs: u32,
        timeout_secs: u32,
    },
    NvmeDisconnect {
        ctrl: NvmeCtrl,
        timeout_secs: u32,
    },
    MultipathTool {
        what: MpWhat,
        timeout_secs: u32,
    },
    SanConfWrite {
        conf: SanConf,
    },
    SanConfRemove {
        conf: SanConf,
    },
    // san-lvm: verbs of shared LVM on a SAN LUN (lvmlockd + sanlock)
    LvmVgLockType {
        vg: LvmName,
        timeout_secs: u32,
    },
    /// The only call that writes a device: refused unless a disk guard passes (listed in `san_devices`, not mounted, not a holder or
    /// member of anything, not swap, not a VM's, no signature).
    LvmVgCreateShared {
        vg: LvmName,
        device: AbsPath,
        timeout_secs: u32,
    },
    LvmLock {
        vg: LvmName,
        start: bool,
        timeout_secs: u32,
    },
    LvmActivate {
        vg: LvmName,
        lv: LvmName,
        active: bool,
        timeout_secs: u32,
    },
    LvmScrub {
        vg: LvmName,
        lv: LvmName,
        wipe: bool,
        discard: bool,
        timeout_secs: u32,
    },
}

impl Op {
    pub fn name(&self) -> &'static str {
        match self {
            Op::Ping {} => "ping",
            Op::ImageCompare { .. } => "image_compare",
            Op::ImageFlatten { .. } => "image_flatten",
            Op::LibvirtUndefine { .. } => "libvirt_undefine",
            Op::InterfaceAddress { .. } => "interface_address",
            Op::PortVlans { .. } => "port_vlans",
            Op::ScanMount { .. } => "scan_mount",
            Op::ScanUnmount { .. } => "scan_unmount",
            Op::FenceAction { .. } => "fence_action",
            Op::SysGroupMember { .. } => "sys_group_member",
            Op::ClusterQuery { .. } => "cluster_query",
            Op::DnsmasqRun { .. } => "dnsmasq_run",
            Op::SensorStart { .. } => "sensor_start",
            Op::SensorStop { .. } => "sensor_stop",
            Op::SensorStatus { .. } => "sensor_status",
            Op::TarExtract { .. } => "tar_extract",
            Op::TarCreate { .. } => "tar_create",
            Op::CryptVolumeQuery { .. } => "crypt_volume_query",
            Op::CryptVolumeCreate { .. } => "crypt_volume_create",
            Op::CryptVolumeOpen { .. } => "crypt_volume_open",
            Op::DnsmasqStop { .. } => "dnsmasq_stop",
            Op::MgmtApply { .. } => "mgmt_apply",
            Op::NetguardTryApply { .. } => "netguard_try_apply",
            Op::NetguardAnswer { .. } => "netguard_answer",
            Op::BondCreate { .. } => "bond_create",
            Op::KernelLog { .. } => "kernel_log",
            Op::IpmiQuery { .. } => "ipmi_query",
            Op::ServiceControl { .. } => "service_control",
            Op::ServiceControlLocal { .. } => "service_control_local",
            Op::HostPower { .. } => "host_power",
            Op::SecBlock { .. } => "sec_block",
            Op::AuditQuery { .. } => "audit_query",
            Op::AuditDelete { .. } => "audit_delete",
            Op::AuditLoad { .. } => "audit_load",
            Op::AuditRemoveFile { .. } => "audit_remove_file",
            Op::BootEnv { .. } => "boot_env",
            Op::AuditSearch { .. } => "audit_search",
            Op::IntegrityRun { .. } => "integrity_run",
            Op::HostAdmin { .. } => "host_admin",
            Op::RoleMigrate { .. } => "role_migrate",
            Op::DiskSmart { .. } => "disk_smart",
            Op::UpdateEngine { .. } => "update_engine",
            Op::DirectoryJoin { .. } => "directory_join",
            Op::NasUser { .. } => "nas_user",
            Op::PathAcl { .. } => "path_acl",
            Op::ConfigInstall { .. } => "config_install",
            Op::ConfigRemove { .. } => "config_remove",
            Op::Engine { .. } => "engine",
            Op::DirectoryLeave {} => "directory_leave",
            Op::DirectoryMachine { .. } => "directory_machine",
            Op::KeytabInstall { .. } => "keytab_install",
            Op::KeytabRemove { .. } => "keytab_remove",
            Op::KeytabList { .. } => "keytab_list",
            Op::VmLaunch { .. } => "vm_launch",
            Op::VmStop { .. } => "vm_stop",
            Op::VmRelease { .. } => "vm_release",
            Op::VmForget { .. } => "vm_forget",
            Op::VmGrant { .. } => "vm_grant",
            Op::VmGrantViaSocket { .. } => "vm_grant_via_socket",
            Op::VmGrantUsb { .. } => "vm_grant_usb",
            Op::TapCreate { .. } => "tap_create",
            Op::TapRemoveAll { .. } => "tap_remove_all",
            Op::BridgeCreate { .. } => "bridge_create",
            Op::LinkDelete { .. } => "link_delete",
            Op::LinkSetState { .. } => "link_set_state",
            Op::BridgePortAdd { .. } => "bridge_port_add",
            Op::BridgePortRemove { .. } => "bridge_port_remove",
            Op::BridgeVlanFiltering { .. } => "bridge_vlan_filtering",
            Op::VlanCreate { .. } => "vlan_create",
            Op::VxlanLink { .. } => "vxlan_link",
            Op::FdbFlood { .. } => "fdb_flood",
            Op::LinkIpv6Off { .. } => "link_ipv6_off",
            Op::IpForwardOn { .. } => "ip_forward_on",
            Op::RouteDefaultSet { .. } => "route_default_set",
            Op::Nft { .. } => "nft",
            Op::NftRuleset { .. } => "nft_ruleset",
            Op::ModuleLoad { .. } => "module_load",
            Op::DiskOwnerRelease { .. } => "disk_owner_release",
            Op::ImageCreate { .. } => "image_create",
            Op::ImageResize { .. } => "image_resize",
            Op::ImageConvert { .. } => "image_convert",
            Op::ImageIngest { .. } => "image_ingest",
            Op::LxcInitPid { .. } => "lxc_init_pid",
            Op::ImageCopy { .. } => "image_copy",
            Op::ImageInfo { .. } => "image_info",
            Op::ImageDelete { .. } => "image_delete",
            Op::CloudInitIso { .. } => "cloud_init_iso",
            Op::AnswersIso { .. } => "answers_iso",
            Op::ZfsVolumeCreate { .. } => "zfs_volume_create",
            Op::ZfsDestroy { .. } => "zfs_destroy",
            Op::ZfsSnapshot { .. } => "zfs_snapshot",
            Op::ZfsSnapshotDestroy { .. } => "zfs_snapshot_destroy",
            Op::ZfsRollback { .. } => "zfs_rollback",
            Op::ZfsClone { .. } => "zfs_clone",
            Op::ZfsCopy { .. } => "zfs_copy",
            Op::ZfsVolumeResize { .. } => "zfs_volume_resize",
            Op::ZfsSetCompression { .. } => "zfs_set_compression",
            Op::ZfsSendToFile { .. } => "zfs_send_to_file",
            Op::ZfsReceiveFromFile { .. } => "zfs_receive_from_file",
            Op::ZpoolScrub { .. } => "zpool_scrub",
            Op::ZfsQuery { .. } => "zfs_query",
            Op::ZpoolCreate { .. } => "zpool_create",
            Op::DiskWipe { .. } => "disk_wipe",
            Op::ZfsFsCreate { .. } => "zfs_fs_create",
            Op::ZpoolDestroy { .. } => "zpool_destroy",
            Op::ZfsSetProp { .. } => "zfs_set_prop",
            Op::ZfsSetQuota { .. } => "zfs_set_quota",
            Op::ZfsHold { .. } => "zfs_hold",
            Op::ZfsNasRead { .. } => "zfs_nas_read",
            Op::ZfsAdopt { .. } => "zfs_adopt",
            Op::Mount { .. } => "mount",
            Op::Umount { .. } => "umount",
            Op::ShowMount { .. } => "show_mount",
            Op::RbdCreate { .. } => "rbd_create",
            Op::RbdRemove { .. } => "rbd_remove",
            Op::RbdSnapCreate { .. } => "rbd_snap_create",
            Op::RbdSnapRemove { .. } => "rbd_snap_remove",
            Op::RbdFlatten { .. } => "rbd_flatten",
            Op::RbdRename { .. } => "rbd_rename",
            Op::RbdSnapProtect { .. } => "rbd_snap_protect",
            Op::RbdSnapRollback { .. } => "rbd_snap_rollback",
            Op::RbdClone { .. } => "rbd_clone",
            Op::RbdCopy { .. } => "rbd_copy",
            Op::RbdResize { .. } => "rbd_resize",
            Op::RbdMap { .. } => "rbd_map",
            Op::ImageToRbd { .. } => "image_to_rbd",
            Op::RbdUnmap { .. } => "rbd_unmap",
            Op::CephQuery { .. } => "ceph_query",
            Op::LinkMtu { .. } => "link_mtu",
            Op::AddrFlush { .. } => "addr_flush",
            Op::CephAdminRead { .. } => "ceph_admin_read",
            Op::CephAdmin { .. } => "ceph_admin",
            Op::CephOsdLocal { .. } => "ceph_osd_local",
            Op::GlusterQuery { .. } => "gluster_query",
            Op::ImageSnapshot { .. } => "image_snapshot",
            Op::OvsBridgeCreate { .. } => "ovs_bridge_create",
            Op::OvsBridgeDelete { .. } => "ovs_bridge_delete",
            Op::OvsPortAdd { .. } => "ovs_port_add",
            Op::OvsPortDelete { .. } => "ovs_port_delete",
            Op::OvsPortSetTag { .. } => "ovs_port_set_tag",
            Op::OvsPortSetTrunks { .. } => "ovs_port_set_trunks",
            Op::OvsFlowAdd { .. } => "ovs_flow_add",
            Op::OvsFlowsDelete { .. } => "ovs_flows_delete",
            Op::OvsQuery { .. } => "ovs_query",
            Op::VxlanCreate { .. } => "vxlan_create",
            Op::VxlanDelete { .. } => "vxlan_delete",
            Op::VxlanRemote { .. } => "vxlan_remote",
            Op::VxlanQuery { .. } => "vxlan_query",
            Op::BackupScratch { .. } => "backup_scratch",
            Op::BackupScratchRemove { .. } => "backup_scratch_remove",
            Op::BackupPack { .. } => "backup_pack",
            Op::BackupUnpack { .. } => "backup_unpack",
            Op::BackupSignal { .. } => "backup_signal",
            Op::BackupRestoreTree { .. } => "backup_restore_tree",
            Op::BackupDelete { .. } => "backup_delete",
            Op::DiskExport { .. } => "disk_export",
            Op::DiskCheck { .. } => "disk_check",
            Op::LvCreate { .. } => "lv_create",
            Op::LvRemove { .. } => "lv_remove",
            Op::LvRename { .. } => "lv_rename",
            Op::LvSnapshot { .. } => "lv_snapshot",
            Op::LvMerge { .. } => "lv_merge",
            Op::LvExtend { .. } => "lv_extend",
            Op::LvActivate { .. } => "lv_activate",
            Op::LvImage { .. } => "lv_image",
            Op::LvRebase { .. } => "lv_rebase",
            Op::LvCopy { .. } => "lv_copy",
            Op::LvmQuery { .. } => "lvm_query",
            Op::ImageMeasure { .. } => "image_measure",
            Op::BtrfsSubvolCreate { .. } => "btrfs_subvol_create",
            Op::BtrfsSubvolDelete { .. } => "btrfs_subvol_delete",
            Op::BtrfsSnapshot { .. } => "btrfs_snapshot",
            Op::BtrfsQuery { .. } => "btrfs_query",
            Op::BtrfsSetCompression { .. } => "btrfs_set_compression",
            Op::BtrfsDefrag { .. } => "btrfs_defrag",
            Op::IscsiDiscover { .. } => "iscsi_discover",
            Op::IscsiEnsurePath { .. } => "iscsi_ensure_path",
            Op::IscsiLogin { .. } => "iscsi_login",
            Op::IscsiLogout { .. } => "iscsi_logout",
            Op::IscsiRemovePath { .. } => "iscsi_remove_path",
            Op::IscsiSessions { .. } => "iscsi_sessions",
            Op::IscsiSetChap { .. } => "iscsi_set_chap",
            Op::TargetLunCreate { .. } => "target_lun_create",
            Op::NasTarget { .. } => "nas_target",
            Op::NasFsQuota { .. } => "nas_fs_quota",
            Op::NasTargetGlobal { .. } => "nas_target_global",
            Op::TargetLunDelete { .. } => "target_lun_delete",
            Op::NvmeLoadTransport { .. } => "nvme_load_transport",
            Op::NvmeEnsureHostnqn { .. } => "nvme_ensure_hostnqn",
            Op::NvmeDiscover { .. } => "nvme_discover",
            Op::NvmeConnect { .. } => "nvme_connect",
            Op::NvmeDisconnect { .. } => "nvme_disconnect",
            Op::MultipathTool { .. } => "multipath_tool",
            Op::SanConfWrite { .. } => "san_conf_write",
            Op::SanConfRemove { .. } => "san_conf_remove",
            Op::LvmVgLockType { .. } => "lvm_vg_lock_type",
            Op::LvmVgCreateShared { .. } => "lvm_vg_create_shared",
            Op::LvmLock { .. } => "lvm_lock",
            Op::LvmActivate { .. } => "lvm_activate",
            Op::LvmScrub { .. } => "lvm_scrub",
        }
    }
    /// The thing this operation changes, for serialising operations on one object (a VM, or a ZFS dataset).
    pub fn lock_key(&self) -> Option<String> {
        match self {
            Op::ZfsVolumeCreate { dataset, .. }
            | Op::ZfsDestroy { dataset, .. }
            | Op::ZfsSnapshot { dataset, .. }
            | Op::ZfsSnapshotDestroy { dataset, .. }
            | Op::ZfsRollback { dataset, .. }
            | Op::ZfsVolumeResize { dataset, .. }
            | Op::ZfsSetCompression { dataset, .. }
            | Op::ZfsSendToFile { dataset, .. } => Some(format!("zfs:{}", dataset.as_str())),
            Op::ImageCreate { path, .. }
            | Op::ImageResize { path, .. }
            | Op::ImageSnapshot { path, .. }
            | Op::BtrfsSubvolCreate { path }
            | Op::BtrfsSubvolDelete { path }
            | Op::BtrfsSetCompression { path, .. }
            | Op::BtrfsDefrag { path }
            | Op::ImageDelete { path }
            | Op::AnswersIso { path, .. }
            | Op::CloudInitIso { path, .. } => Some(format!("image:{}", path.as_str())),
            Op::BtrfsSnapshot { dest, .. } => Some(format!("image:{}", dest.as_str())),
            Op::ImageConvert { dst, .. }
            | Op::ImageIngest { dst, .. }
            | Op::ImageCopy { dst, .. } => Some(format!("image:{}", dst.as_str())),
            Op::IscsiEnsurePath { iqn, portal, .. }
            | Op::IscsiLogin { iqn, portal, .. }
            | Op::IscsiLogout { iqn, portal, .. }
            | Op::IscsiRemovePath { iqn, portal, .. }
            | Op::IscsiSetChap { iqn, portal, .. } => {
                Some(format!("iscsi:{}:{}", iqn.as_str(), portal.as_str()))
            }
            Op::TargetLunCreate { iqn, .. }
            | Op::TargetLunDelete { iqn, .. }
            | Op::NasTarget { iqn, .. } => Some(format!("target:{}", iqn.as_str())),
            Op::NasFsQuota { path, .. } => Some(format!("fsquota:{}", path.as_str())),
            Op::NvmeConnect { subnqn, .. } => Some(format!("nvme:{}", subnqn.as_str())),
            Op::LvmLock { vg, .. }
            | Op::LvmActivate { vg, .. }
            | Op::LvmScrub { vg, .. }
            | Op::LvmVgCreateShared { vg, .. } => Some(format!("vg:{}", vg.as_str())),
            Op::SanConfWrite { .. } | Op::SanConfRemove { .. } => Some("sanconf".to_string()),
            Op::ZpoolCreate { pool, .. } => Some(format!("zpool:{}", pool.as_str())),
            Op::DiskWipe { device } => Some(format!("disk:{}", device.as_str())),
            Op::ZpoolDestroy { pool } => Some(format!("zpool:{}", pool.as_str())),
            Op::ZfsFsCreate { dataset }
            | Op::ZfsSetProp { dataset, .. }
            | Op::ZfsSetQuota { dataset, .. }
            | Op::ZfsHold { dataset, .. } => Some(format!("zfs:{}", dataset.as_str())),
            Op::ZfsClone { target, .. }
            | Op::ZfsCopy { target, .. }
            | Op::ZfsReceiveFromFile { target, .. } => Some(format!("zfs:{}", target.as_str())),
            Op::LvCreate { vg, lv, .. }
            | Op::LvRemove { vg, lv }
            | Op::LvExtend { vg, lv, .. }
            | Op::LvActivate { vg, lv, .. }
            | Op::LvImage { vg, lv, .. }
            | Op::LvRebase { vg, lv, .. } => Some(format!("lv:{}/{}", vg.as_str(), lv.as_str())),
            Op::LvRename { vg, from, .. } => Some(format!("lv:{}/{}", vg.as_str(), from.as_str())),
            Op::LvSnapshot { vg, origin, .. } => {
                Some(format!("lv:{}/{}", vg.as_str(), origin.as_str()))
            }
            Op::LvMerge { vg, snap } => Some(format!("lv:{}/{}", vg.as_str(), snap.as_str())),
            Op::LvCopy { vg, dst, .. } => Some(format!("lv:{}/{}", vg.as_str(), dst.as_str())),
            Op::RbdCreate { pool, image, .. }
            | Op::RbdRemove { pool, image }
            | Op::RbdSnapCreate { pool, image, .. }
            | Op::RbdSnapProtect { pool, image, .. }
            | Op::RbdSnapRollback { pool, image, .. }
            | Op::RbdResize { pool, image, .. }
            | Op::ImageToRbd { pool, image, .. }
            | Op::RbdMap { pool, image } => {
                Some(format!("rbd:{}/{}", pool.as_str(), image.as_str()))
            }
            Op::RbdClone {
                pool, clone: image, ..
            }
            | Op::RbdCopy {
                pool,
                target: image,
                ..
            } => Some(format!("rbd:{}/{}", pool.as_str(), image.as_str())),
            Op::RbdUnmap { device } => Some(format!("rbd:{}", device.as_str())),
            Op::DirectoryJoin { .. } | Op::DirectoryLeave {} | Op::DirectoryMachine { .. } => {
                Some("directory".to_string())
            }
            Op::KeytabInstall { .. } | Op::KeytabRemove { .. } | Op::KeytabList { .. } => {
                Some("keytab".to_string())
            }
            Op::NasUser { .. } => Some("nas-accounts".to_string()),
            Op::PathAcl { .. } => Some("nas-paths".to_string()),
            Op::ConfigInstall { target, .. } | Op::ConfigRemove { target, .. } => {
                Some(format!("nas-config:{target:?}"))
            }
            Op::Engine { engine, call } => call
                .lock_name()
                .map(|n| format!("engine:{}:{n}", engine.name())),
            Op::OvsBridgeCreate { .. }
            | Op::OvsBridgeDelete { .. }
            | Op::OvsPortAdd { .. }
            | Op::OvsPortDelete { .. }
            | Op::OvsPortSetTag { .. }
            | Op::OvsPortSetTrunks { .. }
            | Op::OvsFlowAdd { .. }
            | Op::OvsFlowsDelete { .. } => Some("ovs".to_string()),
            Op::VxlanCreate { vni, .. } | Op::VxlanDelete { vni } | Op::VxlanRemote { vni, .. } => {
                Some(format!("vxlan:{vni}"))
            }
            Op::BackupPack { out, .. } => Some(format!("backup:{}", out.as_str())),
            Op::BackupRestoreTree { target, .. } => Some(format!("backup:{}", target.as_str())),
            Op::BackupUnpack { target, .. } => Some(format!("backup:{}", target.as_str())),
            Op::BackupDelete { path } => Some(format!("backup:{}", path.as_str())),
            Op::Mount { target, .. } | Op::Umount { target } => {
                Some(format!("mount:{}", target.as_str()))
            }
            Op::SensorStart { .. } | Op::SensorStop { .. } => Some("sensor".to_string()),
            Op::TarExtract { stage, .. } | Op::TarCreate { stage, .. } => {
                Some(format!("tar:{}", stage.as_str()))
            }
            Op::CryptVolumeCreate { .. } | Op::CryptVolumeOpen { .. } => Some("crypt".to_string()),
            other => other.vm().map(|v| v.as_str().to_string()),
        }
    }
    /// The VM this operation is about, if any (the server serialises operations per VM).
    pub fn vm(&self) -> Option<&VmId> {
        match self {
            Op::Ping {}
            | Op::ImageCompare { .. }
            | Op::ImageFlatten { .. }
            | Op::LibvirtUndefine { .. }
            | Op::InterfaceAddress { .. }
            | Op::PortVlans { .. }
            | Op::ScanMount { .. }
            | Op::ScanUnmount { .. }
            | Op::FenceAction { .. }
            | Op::SysGroupMember { .. }
            | Op::ClusterQuery { .. }
            | Op::DnsmasqRun { .. }
            | Op::SensorStart { .. }
            | Op::SensorStop { .. }
            | Op::SensorStatus { .. }
            | Op::TarExtract { .. }
            | Op::TarCreate { .. }
            | Op::CryptVolumeQuery { .. }
            | Op::CryptVolumeCreate { .. }
            | Op::CryptVolumeOpen { .. }
            | Op::DnsmasqStop { .. }
            | Op::MgmtApply { .. }
            | Op::NetguardTryApply { .. }
            | Op::NetguardAnswer { .. }
            | Op::BondCreate { .. }
            | Op::KernelLog { .. }
            | Op::IpmiQuery { .. }
            | Op::ServiceControl { .. }
            | Op::ServiceControlLocal { .. }
            | Op::HostPower { .. }
            | Op::SecBlock { .. }
            | Op::AuditQuery { .. }
            | Op::AuditDelete { .. }
            | Op::AuditLoad { .. }
            | Op::AuditRemoveFile { .. }
            | Op::BootEnv { .. }
            | Op::AuditSearch { .. }
            | Op::IntegrityRun { .. }
            | Op::HostAdmin { .. }
            | Op::RoleMigrate { .. }
            | Op::DiskSmart { .. }
            | Op::UpdateEngine { .. }
            | Op::DirectoryJoin { .. }
            | Op::DirectoryLeave {}
            | Op::DirectoryMachine { .. }
            | Op::KeytabInstall { .. }
            | Op::KeytabRemove { .. }
            | Op::KeytabList { .. }
            | Op::NasUser { .. }
            | Op::PathAcl { .. }
            | Op::ConfigInstall { .. }
            | Op::ConfigRemove { .. }
            | Op::Engine { .. }
            | Op::VmGrantViaSocket { .. }
            | Op::BridgeCreate { .. }
            | Op::LinkDelete { .. }
            | Op::LinkSetState { .. }
            | Op::BridgePortAdd { .. }
            | Op::BridgePortRemove { .. }
            | Op::BridgeVlanFiltering { .. }
            | Op::VlanCreate { .. }
            | Op::VxlanLink { .. }
            | Op::FdbFlood { .. }
            | Op::LinkIpv6Off { .. }
            | Op::IpForwardOn { .. }
            | Op::RouteDefaultSet { .. }
            | Op::Nft { .. }
            | Op::NftRuleset { .. }
            | Op::ModuleLoad { .. }
            | Op::DiskOwnerRelease { .. }
            | Op::ImageCreate { .. }
            | Op::ImageResize { .. }
            | Op::ImageConvert { .. }
            | Op::ImageIngest { .. }
            | Op::LxcInitPid { .. }
            | Op::ImageCopy { .. }
            | Op::ImageInfo { .. }
            | Op::ImageDelete { .. }
            | Op::CloudInitIso { .. }
            | Op::AnswersIso { .. }
            | Op::ZfsVolumeCreate { .. }
            | Op::ZfsDestroy { .. }
            | Op::ZfsSnapshot { .. }
            | Op::ZfsSnapshotDestroy { .. }
            | Op::ZfsRollback { .. }
            | Op::ZfsClone { .. }
            | Op::ZfsCopy { .. }
            | Op::ZfsVolumeResize { .. }
            | Op::ZfsSetCompression { .. }
            | Op::ZfsSendToFile { .. }
            | Op::ZfsReceiveFromFile { .. }
            | Op::ZpoolScrub { .. }
            | Op::ZfsQuery { .. }
            | Op::ZfsAdopt { .. }
            | Op::ShowMount { .. }
            | Op::OvsBridgeCreate { .. }
            | Op::OvsBridgeDelete { .. }
            | Op::OvsPortAdd { .. }
            | Op::OvsPortDelete { .. }
            | Op::OvsPortSetTag { .. }
            | Op::OvsPortSetTrunks { .. }
            | Op::OvsFlowAdd { .. }
            | Op::OvsFlowsDelete { .. }
            | Op::OvsQuery { .. }
            | Op::VxlanCreate { .. }
            | Op::VxlanDelete { .. }
            | Op::VxlanRemote { .. }
            | Op::VxlanQuery { .. }
            | Op::BackupScratch { .. }
            | Op::BackupScratchRemove { .. }
            | Op::BackupPack { .. }
            | Op::BackupUnpack { .. }
            | Op::BackupSignal { .. }
            | Op::BackupRestoreTree { .. }
            | Op::BackupDelete { .. }
            | Op::DiskExport { .. }
            | Op::DiskCheck { .. }
            | Op::RbdSnapRemove { .. }
            | Op::RbdFlatten { .. }
            | Op::RbdRename { .. }
            | Op::LvRemove { .. }
            | Op::LvRename { .. }
            | Op::LvSnapshot { .. }
            | Op::LvMerge { .. }
            | Op::LvExtend { .. }
            | Op::LvActivate { .. }
            | Op::LvImage { .. }
            | Op::LvRebase { .. }
            | Op::LvCopy { .. }
            | Op::LvmQuery { .. }
            | Op::ImageMeasure { .. }
            | Op::LvCreate { .. }
            | Op::RbdCreate { .. }
            | Op::RbdRemove { .. }
            | Op::RbdSnapCreate { .. }
            | Op::RbdSnapProtect { .. }
            | Op::RbdSnapRollback { .. }
            | Op::RbdClone { .. }
            | Op::RbdCopy { .. }
            | Op::RbdResize { .. }
            | Op::RbdMap { .. }
            | Op::ImageToRbd { .. }
            | Op::RbdUnmap { .. }
            | Op::CephQuery { .. }
            | Op::LinkMtu { .. }
            | Op::AddrFlush { .. }
            | Op::CephAdminRead { .. }
            | Op::CephAdmin { .. }
            | Op::CephOsdLocal { .. }
            | Op::GlusterQuery { .. }
            | Op::BtrfsSubvolCreate { .. }
            | Op::BtrfsSubvolDelete { .. }
            | Op::BtrfsSnapshot { .. }
            | Op::BtrfsQuery { .. }
            | Op::BtrfsSetCompression { .. }
            | Op::BtrfsDefrag { .. }
            | Op::IscsiDiscover { .. }
            | Op::IscsiEnsurePath { .. }
            | Op::IscsiLogin { .. }
            | Op::IscsiLogout { .. }
            | Op::IscsiRemovePath { .. }
            | Op::IscsiSessions { .. }
            | Op::IscsiSetChap { .. }
            | Op::TargetLunCreate { .. }
            | Op::TargetLunDelete { .. }
            | Op::NasTarget { .. }
            | Op::NasFsQuota { .. }
            | Op::NasTargetGlobal { .. }
            | Op::NvmeLoadTransport { .. }
            | Op::NvmeEnsureHostnqn { .. }
            | Op::NvmeDiscover { .. }
            | Op::NvmeConnect { .. }
            | Op::NvmeDisconnect { .. }
            | Op::MultipathTool { .. }
            | Op::SanConfWrite { .. }
            | Op::SanConfRemove { .. }
            | Op::LvmVgLockType { .. }
            | Op::LvmVgCreateShared { .. }
            | Op::LvmLock { .. }
            | Op::LvmActivate { .. }
            | Op::LvmScrub { .. }
            | Op::ZpoolCreate { .. }
            | Op::DiskWipe { .. }
            | Op::ZfsFsCreate { .. }
            | Op::ZpoolDestroy { .. }
            | Op::ZfsSetProp { .. }
            | Op::ZfsSetQuota { .. }
            | Op::ZfsHold { .. }
            | Op::ZfsNasRead { .. }
            | Op::ImageSnapshot { .. }
            | Op::Mount { .. }
            | Op::Umount { .. } => None,
            Op::VmLaunch { vm_id, .. }
            | Op::VmStop { vm_id, .. }
            | Op::VmRelease { vm_id }
            | Op::VmForget { vm_id }
            | Op::VmGrant { vm_id, .. }
            | Op::VmGrantUsb { vm_id, .. }
            | Op::TapCreate { vm_id, .. }
            | Op::TapRemoveAll { vm_id } => Some(vm_id),
        }
    }
}

/// Bounds that serde cannot express.
fn bound(r: Request) -> Result<Request, ProtoError> {
    if r.v != VERSION {
        return Err(ProtoError::Refused(format!(
            "protocol version {} is not supported",
            r.v
        )));
    }
    match &r.call {
        Op::SecBlock { change, .. } => change.check()?,
        Op::AuditLoad { rules, .. } => rules.check()?,
        Op::RoleMigrate { verb } => verb.check()?,
        Op::IntegrityRun { params, .. } => params.check()?,
        Op::UpdateEngine {
            setting: Some(s), ..
        } => s.check()?,
        Op::CephAdmin { act } => act.check()?,
        Op::CephOsdLocal { act } => act.check()?,
        Op::VmLaunch { args, .. } => {
            if args.is_empty() || args.len() > MAX_ARGS {
                return Err(ProtoError::Refused(
                    "number of arguments out of range".into(),
                ));
            }
            let mut total = 0usize;
            for a in args {
                total += a.len();
                if a.len() > MAX_ARG_LEN || a.contains('\0') {
                    return Err(ProtoError::Refused(
                        "an argument is too long or holds NUL".into(),
                    ));
                }
            }
            if total > MAX_FRAME {
                return Err(ProtoError::Refused("arguments too long".into()));
            }
        }
        Op::VmStop {
            term_grace_ms,
            kill_grace_ms,
            ..
        } if *term_grace_ms > MAX_GRACE_MS || *kill_grace_ms > MAX_GRACE_MS => {
            return Err(ProtoError::Refused("grace period out of range".into()));
        }
        Op::TapCreate {
            index,
            vlan,
            rate_mbps,
            queues,
            ..
        } => {
            if queues.is_some_and(|q| {
                !(horcrux_common::NIC_QUEUES_MIN..=horcrux_common::NIC_QUEUES_MAX).contains(&q)
            }) {
                return Err(ProtoError::Refused("tap queues out of range".into()));
            }
            if *index as usize >= horcrux_common::MAX_VM_NICS {
                return Err(ProtoError::Refused("NIC index out of range".into()));
            }
            if vlan.is_some_and(|v| !(1..=4094).contains(&v)) {
                return Err(ProtoError::Refused("VLAN tag must be 1-4094".into()));
            }
            if rate_mbps.is_some_and(|m| m == 0 || m > 1_000_000) {
                return Err(ProtoError::Refused("rate out of range".into()));
            }
        }
        Op::ImageIngest {
            size_bytes: Some(size_bytes),
            ..
        } if *size_bytes < 512 || *size_bytes > 1 << 60 || size_bytes % 512 != 0 => {
            return Err(ProtoError::Refused(
                "image size must be a multiple of 512 bytes, at most 1 EiB".into(),
            ));
        }
        Op::ImageToRbd { size_bytes, .. }
            if *size_bytes < 1 << 20 || *size_bytes > 1 << 60 || size_bytes % (1 << 20) != 0 =>
        {
            return Err(ProtoError::Refused(
                "image size must be a multiple of 1 MiB, at most 1 EiB".into(),
            ));
        }
        Op::ImageCreate { size_bytes, .. } | Op::ImageResize { size_bytes, .. }
            if *size_bytes < 512 || *size_bytes > 1 << 60 || size_bytes % 512 != 0 =>
        {
            return Err(ProtoError::Refused(
                "image size must be a multiple of 512 bytes, at most 1 EiB".into(),
            ));
        }
        Op::DnsmasqRun { net, .. } => {
            net.check().map_err(ProtoError::Refused)?;
        }
        Op::SensorStart { settings } => settings.check()?,
        Op::CryptVolumeCreate { size_bytes, .. } if !crypt_size_ok(*size_bytes) => {
            return Err(ProtoError::Refused(
                "an encrypted volume is 2 GiB to 16 TiB".into(),
            ));
        }
        Op::MgmtApply {
            record,
            timeout_secs,
            ..
        } => {
            record.check()?;
            if !(1..=600).contains(timeout_secs) {
                return Err(ProtoError::Refused("tool time limit is 1-600 s".into()));
            }
        }
        Op::NetguardTryApply {
            record,
            rollback_secs,
            timeout_secs,
            ..
        } => {
            record.check()?;
            if !(1..=1800).contains(timeout_secs) || !(10..=900).contains(rollback_secs) {
                return Err(ProtoError::Refused(
                    "tool time limit is 1-1800 s, rollback 10-900 s".into(),
                ));
            }
        }
        Op::BondCreate { miimon, .. } if !(1..=60000).contains(miimon) => {
            return Err(ProtoError::Refused("bond miimon is 1-60000 ms".into()));
        }
        Op::VxlanCreate { vni, remotes, .. } if *vni > 16_777_215 || remotes.len() > 64 => {
            return Err(ProtoError::Refused(
                "VXLAN VNI must be 0-16777215 and at most 64 remote endpoints".into(),
            ));
        }
        Op::VxlanLink { vni, .. } if *vni == 0 || *vni > 16_777_215 => {
            return Err(ProtoError::Refused("VXLAN VNI must be 1-16777215".into()));
        }
        Op::VxlanLink { port: 0, .. } => {
            return Err(ProtoError::Refused("VXLAN port must not be 0".into()));
        }
        Op::VxlanDelete { vni }
        | Op::VxlanRemote { vni, .. }
        | Op::VxlanQuery {
            query: VxlanWhat::Info { vni },
        } if *vni > 16_777_215 => {
            return Err(ProtoError::Refused("VXLAN VNI must be 0-16777215".into()));
        }
        Op::OvsPortAdd { tag, trunks, .. }
            if tag.is_some_and(|t| t == 0 || t > 4095)
                || trunks.len() > 128
                || trunks.iter().any(|t| *t == 0 || *t > 4095) =>
        {
            return Err(ProtoError::Refused(
                "VLAN ids are 1-4095, at most 128 trunks".into(),
            ));
        }
        Op::OvsPortSetTag { tag, .. } if *tag == 0 || *tag > 4095 => {
            return Err(ProtoError::Refused("VLAN ids are 1-4095".into()));
        }
        Op::OvsPortSetTrunks { trunks, .. }
            if trunks.len() > 128 || trunks.iter().any(|t| *t == 0 || *t > 4095) =>
        {
            return Err(ProtoError::Refused(
                "VLAN ids are 1-4095, at most 128 trunks".into(),
            ));
        }
        Op::OvsBridgeCreate { protocols, .. } if protocols.len() > 6 => {
            return Err(ProtoError::Refused("too many protocols".into()));
        }
        Op::OvsFlowAdd {
            matches, actions, ..
        } if matches.len() > 32 || actions.len() > 32 || actions.is_empty() => {
            return Err(ProtoError::Refused(
                "a flow has 1-32 actions and at most 32 matches".into(),
            ));
        }
        Op::LvCreate { size_bytes, .. }
        | Op::LvSnapshot { size_bytes, .. }
        | Op::LvExtend { size_bytes, .. }
            if *size_bytes < 1 << 20 || *size_bytes > 1 << 60 || size_bytes % 512 != 0 =>
        {
            return Err(ProtoError::Refused(
                "volume size must be a multiple of 512 bytes, between 1 MiB and 1 EiB".into(),
            ));
        }
        Op::LvImage { virtual_bytes, .. }
        | Op::ImageMeasure {
            size_bytes: virtual_bytes,
        } if *virtual_bytes < 512 || *virtual_bytes > 1 << 60 || virtual_bytes % 512 != 0 => {
            return Err(ProtoError::Refused(
                "image size must be a multiple of 512 bytes, at most 1 EiB".into(),
            ));
        }
        Op::BackupPack { names, .. } if names.is_empty() || names.len() > 64 => {
            return Err(ProtoError::Refused("1 to 64 archive members".into()));
        }
        Op::CloudInitIso {
            user_data,
            meta_data,
            network_config,
            ..
        } if user_data.as_str().len()
            + meta_data.as_str().len()
            + network_config.as_ref().map_or(0, |n| n.as_str().len())
            > 56 * 1024 =>
        {
            return Err(ProtoError::Refused("cloud-init files too long".into()));
        }
        Op::ZfsVolumeCreate { size_bytes, .. } | Op::ZfsVolumeResize { size_bytes, .. }
            if *size_bytes < 1 << 20 || *size_bytes > 1 << 60 || size_bytes % 512 != 0 =>
        {
            return Err(ProtoError::Refused(
                "volume size must be a multiple of 512 bytes, between 1 MiB and 1 EiB".into(),
            ));
        }
        Op::RbdCreate { size_bytes, .. } | Op::RbdResize { size_bytes, .. }
            if *size_bytes < 1 << 20 || *size_bytes > 1 << 60 || size_bytes % (1 << 20) != 0 =>
        {
            return Err(ProtoError::Refused(
                "image size must be a whole number of MiB, between 1 MiB and 1 EiB".into(),
            ));
        }
        Op::TargetLunCreate { size_bytes, .. }
            if *size_bytes < 1 << 20 || *size_bytes > 1 << 60 || size_bytes % 512 != 0 =>
        {
            return Err(ProtoError::Refused(
                "LUN size must be a multiple of 512 bytes, between 1 MiB and 1 EiB".into(),
            ));
        }
        Op::NasFsQuota {
            step: FsQuotaStep::Set {
                soft_kb, hard_kb, ..
            },
            ..
        } if *soft_kb > MAX_QUOTA_KB || *hard_kb > MAX_QUOTA_KB => {
            return Err(ProtoError::Refused(
                "a quota limit is at most 2^50 blocks (1 EiB)".into(),
            ));
        }
        Op::SanConfWrite {
            conf: SanConf::Lvmlocal { host_id },
        } if !(1..=2000).contains(host_id) => {
            return Err(ProtoError::Refused("sanlock host id must be 1-2000".into()));
        }
        Op::IscsiDiscover { timeout_secs, .. }
        | Op::IscsiEnsurePath { timeout_secs, .. }
        | Op::IscsiLogin { timeout_secs, .. }
        | Op::IscsiLogout { timeout_secs, .. }
        | Op::IscsiRemovePath { timeout_secs, .. }
        | Op::IscsiSessions { timeout_secs, .. }
        | Op::NvmeDiscover { timeout_secs, .. }
        | Op::NvmeConnect { timeout_secs, .. }
        | Op::NvmeDisconnect { timeout_secs, .. }
        | Op::MultipathTool { timeout_secs, .. }
        | Op::LvmVgLockType { timeout_secs, .. }
        | Op::LvmVgCreateShared { timeout_secs, .. }
        | Op::LvmLock { timeout_secs, .. }
        | Op::LvmActivate { timeout_secs, .. }
        | Op::LvmScrub { timeout_secs, .. }
            if !(1..=600).contains(timeout_secs) =>
        {
            return Err(ProtoError::Refused("timeout must be 1-600 seconds".into()));
        }
        Op::IscsiEnsurePath {
            replacement_timeout_secs,
            login_timeout_secs,
            ..
        } if *replacement_timeout_secs > 86_400 || *login_timeout_secs > 600 => {
            return Err(ProtoError::Refused("iSCSI timeout out of range".into()));
        }
        Op::NvmeConnect {
            ctrl_loss_tmo_secs,
            reconnect_delay_secs,
            ..
        } if !(-1..=86_400 * 7).contains(ctrl_loss_tmo_secs) || *reconnect_delay_secs > 3600 => {
            return Err(ProtoError::Refused("NVMe timeout out of range".into()));
        }
        Op::MultipathTool {
            what: MpWhat::Settle { secs },
            ..
        } if !(1..=600).contains(secs) => {
            return Err(ProtoError::Refused(
                "settle time must be 1-600 seconds".into(),
            ));
        }
        Op::VlanCreate { id, .. } if !(1..=4094).contains(id) => {
            return Err(ProtoError::Refused("VLAN id must be 1-4094".into()));
        }
        _ => {}
    }
    Ok(r)
}

/// Parse the body of one frame (fuzz entry point). Never panics, never allocates more than the body.
pub fn parse_frame_body(body: &[u8]) -> Result<Request, ProtoError> {
    if body.is_empty() || body.len() > MAX_FRAME {
        return Err(ProtoError::BadLength(body.len()));
    }
    let r: Request = serde_json::from_slice(body)
        .map_err(|e| ProtoError::Malformed(e.to_string().chars().take(200).collect()))?;
    bound(r)
}

/// Read one frame from a stream (fuzz entry point). `Ok(None)` = clean end before a new frame.
pub fn read_frame<R: Read>(r: &mut R) -> Result<Option<Request>, ProtoError> {
    let mut hdr = [0u8; 4];
    let mut got = 0;
    while got < 4 {
        match r.read(&mut hdr[got..]) {
            Ok(0) if got == 0 => return Ok(None),
            Ok(0) => return Err(ProtoError::Truncated),
            Ok(n) => got += n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) =>
            {
                return Err(if got == 0 {
                    ProtoError::Io("timeout".into())
                } else {
                    ProtoError::Truncated
                })
            }
            Err(e) => return Err(ProtoError::Io(e.to_string())),
        }
    }
    let len = u32::from_be_bytes(hdr) as usize;
    if len == 0 || len > MAX_FRAME {
        return Err(ProtoError::BadLength(len));
    }
    let mut body = vec![0u8; len];
    let mut got = 0;
    while got < len {
        match r.read(&mut body[got..]) {
            Ok(0) => return Err(ProtoError::Truncated),
            Ok(n) => got += n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) =>
            {
                return Err(ProtoError::Truncated)
            }
            Err(e) => return Err(ProtoError::Io(e.to_string())),
        }
    }
    parse_frame_body(&body).map(Some)
}

pub fn write_frame<W: std::io::Write, T: Serialize>(w: &mut W, v: &T) -> std::io::Result<()> {
    let body = serde_json::to_vec(v).map_err(std::io::Error::other)?;
    if body.len() > MAX_FRAME {
        return Err(std::io::Error::other("frame too large"));
    }
    w.write_all(&(body.len() as u32).to_be_bytes())?;
    w.write_all(&body)?;
    w.flush()
}

// ---------------------------------------------------------------------
// Answers
// ---------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Code {
    Ok,
    /// The caller is not allowed to talk to the helper at all.
    Denied,
    /// The request is well formed, but the policy refuses it (path outside the allow list, foreign VM, ...).
    Refused,
    /// The request is fine, but this VM cannot run unprivileged (`isolation::scan` blocker): never retried as root.
    NeedsRoot,
    /// Could not parse the frame.
    Malformed,
    /// The operation was tried and failed.
    Failed,
    /// Not an answer: a running operation says how far it is (`data.percent`, 0 to 100). The answer follows on the same connection.
    Progress,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Reply {
    pub id: u64,
    pub code: Code,
    #[serde(default)]
    pub message: String,
    /// Operation result (e.g. the account of a launched VM).
    #[serde(default)]
    pub data: serde_json::Value,
}

impl Reply {
    /// An interim frame of a running operation (an image conversion): `percent` 0 to 100.
    pub fn progress(id: u64, percent: f32) -> Reply {
        Reply {
            id,
            code: Code::Progress,
            message: String::new(),
            data: serde_json::json!({ "percent": percent }),
        }
    }
    pub fn ok(id: u64, data: serde_json::Value) -> Reply {
        Reply {
            id,
            code: Code::Ok,
            message: String::new(),
            data,
        }
    }
    pub fn err(id: u64, code: Code, message: impl Into<String>) -> Reply {
        Reply {
            id,
            code,
            message: message.into(),
            data: serde_json::Value::Null,
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn ruleset_scripts_have_a_strict_top_level() {
        let good = "table bridge hx_policy\ndelete table bridge hx_policy\ntable bridge hx_policy {\n  chain c { # dom 1 port tap1 {\n    type filter hook forward priority 0; policy drop;\n    iifname \"tap1\" accept comment \"a } b\"\n  }\n}\n";
        let t = nft_script_tables(good).unwrap();
        assert_eq!(t.len(), 3);
        for evil in [
            "flush ruleset\n",
            "table bridge x\nflush ruleset\n",
            "include \"/etc/x\"\n",
            "table bridge t {\n include \"/etc/shadow\"\n}\n",
            "table bridge t {\n}\nadd rule bridge t c drop\n",
            "table bridge t {\n} table inet u {\n}\n",
            "table bridge t {\n} {\n}\n",
            "table bridge t {\n}}\n",
            "table bridge t {\n chain c {\n}\n",
            "table bridge t {\n}\n}\n",
            "table bridge t {\n x \"unclosed\n}\n",
            "table bridge t {\n x $y\n}\n",
            "table bridge t {\n x \\\n}\n",
            "table bridge t\0\n",
            "table foo t\n",
            "table bridge ../t\n",
            "",
            "\n\n",
        ] {
            assert!(nft_script_tables(evil).is_err(), "{evil:?}");
        }
        assert!(nft_script_tables(&"table bridge t\n".repeat(NFT_SCRIPT_MAX)).is_err());
        let j = serde_json::json!({"v":1,"id":1,"call":{"op":"nft_ruleset","script":"flush ruleset","check_only":false}});
        assert!(parse_frame_body(&serde_json::to_vec(&j).unwrap()).is_err());
        let j = serde_json::json!({"v":1,"id":1,"call":{"op":"module_load","name":"../x"}});
        assert!(parse_frame_body(&serde_json::to_vec(&j).unwrap()).is_err());
        let j = serde_json::json!({"v":1,"id":1,"call":{"op":"module_load","name":"vhost_vsock"}});
        assert!(parse_frame_body(&serde_json::to_vec(&j).unwrap()).is_ok());
        assert_eq!(
            NftCmd::from_args(&["list", "table", "bridge", "hx_policy"]).unwrap(),
            NftCmd::ListTable {
                family: NftFamily::Bridge,
                table: NftTable::new("hx_policy").unwrap()
            }
        );
    }

    use super::*;

    fn req(v: serde_json::Value) -> Result<Request, ProtoError> {
        parse_frame_body(v.to_string().as_bytes())
    }

    #[test]
    fn a_good_request_parses() {
        let r = req(serde_json::json!({"v":1,"id":7,"call":{"op":"vm_release","vm_id":"vm-1"}}))
            .unwrap();
        assert_eq!(r.call.name(), "vm_release");
        assert_eq!(r.call.vm().unwrap().as_str(), "vm-1");
    }

    #[test]
    fn names_and_paths_are_refused_at_parse_time() {
        for bad in [
            "",
            "-x",
            "a/b",
            "../x",
            "a b",
            "a\0b",
            &"a".repeat(65),
            "vm_1",
            "vm.1",
        ] {
            assert!(VmId::new(bad).is_err(), "{bad:?}");
        }
        for bad in [
            "", "rel/p", "/a/../b", "/a/./b", "/a//b", "/a/", "/a\nb", "/a\0b",
        ] {
            assert!(AbsPath::new(bad).is_err(), "{bad:?}");
        }
        assert!(AbsPath::new("/var/lib/horcrux/vms/a.qcow2").is_ok());
        assert!(IfName::new("vmbr0").is_ok());
        for bad in ["", "a/b", "a b", "0123456789abcdef", "..", "."] {
            assert!(IfName::new(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn unknown_operations_fields_and_versions_are_malformed() {
        assert!(req(serde_json::json!({"v":1,"id":1,"call":{"op":"run","argv":["id"]}})).is_err());
        assert!(req(
            serde_json::json!({"v":1,"id":1,"call":{"op":"vm_release","vm_id":"a","extra":1}})
        )
        .is_err());
        assert!(req(serde_json::json!({"v":1,"id":1,"extra":1,"call":{"op":"ping"}})).is_err());
        assert!(req(serde_json::json!({"v":2,"id":1,"call":{"op":"ping"}})).is_err());
        assert!(req(serde_json::json!({"v":1,"call":{"op":"ping"}})).is_err());
        assert!(parse_frame_body(b"").is_err());
        assert!(parse_frame_body(b"[]").is_err());
        assert!(parse_frame_body(b"{").is_err());
    }

    #[test]
    fn bounds_hold() {
        let launch = |args: Vec<String>| {
            req(
                serde_json::json!({"v":1,"id":1,"call":{"op":"vm_launch","vm_id":"a","binary":"/usr/bin/qemu-system-x86_64","args":args}}),
            )
        };
        assert!(launch(vec![]).is_err());
        assert!(launch(vec!["-m".into(); MAX_ARGS + 1]).is_err());
        assert!(launch(vec!["x".repeat(MAX_ARG_LEN + 1)]).is_err());
        assert!(launch(vec!["a\0b".into()]).is_err());
        assert!(launch(vec!["-m".into(), "512".into()]).is_ok());
        let tap = |i: u32, v: Option<u32>, r: Option<u64>| {
            req(
                serde_json::json!({"v":1,"id":1,"call":{"op":"tap_create","vm_id":"a","index":i,"bridge":"vmbr0","vlan":v,"rate_mbps":r}}),
            )
        };
        assert!(tap(0, None, None).is_ok());
        assert!(tap(8, None, None).is_err());
        assert!(tap(0, Some(0), None).is_err());
        assert!(tap(0, Some(4095), None).is_err());
        assert!(tap(0, None, Some(0)).is_err());
    }

    #[test]
    fn frames_are_bounded_and_cut_off_ones_are_refused() {
        // too long: refused from the header alone
        let mut hdr: &[u8] = &((MAX_FRAME as u32 + 1).to_be_bytes());
        assert_eq!(
            read_frame(&mut hdr),
            Err(ProtoError::BadLength(MAX_FRAME + 1))
        );
        let mut hdr: &[u8] = &0u32.to_be_bytes();
        assert_eq!(read_frame(&mut hdr), Err(ProtoError::BadLength(0)));
        let mut huge: &[u8] = &u32::MAX.to_be_bytes();
        assert!(matches!(
            read_frame(&mut huge),
            Err(ProtoError::BadLength(_))
        ));
        // cut off in the header, in the body
        let mut c: &[u8] = &[0, 0];
        assert_eq!(read_frame(&mut c), Err(ProtoError::Truncated));
        let mut c: &[u8] = &[0, 0, 0, 10, b'{'];
        assert_eq!(read_frame(&mut c), Err(ProtoError::Truncated));
        // clean end
        let mut e: &[u8] = &[];
        assert_eq!(read_frame(&mut e), Ok(None));
        // round trip
        let body = br#"{"v":1,"id":3,"call":{"op":"ping"}}"#;
        let mut buf = (body.len() as u32).to_be_bytes().to_vec();
        buf.extend_from_slice(body);
        let mut s: &[u8] = &buf;
        assert_eq!(read_frame(&mut s).unwrap().unwrap().id, 3);
    }

    #[test]
    fn nft_commands_round_trip_and_cannot_chain_statements() {
        let cases: Vec<Vec<&str>> = vec![
            vec!["add", "table", "inet", "horcrux"],
            vec!["flush", "chain", "bridge", "horcrux", "vm-1-in"],
            vec![
                "add",
                "chain",
                "inet",
                "horcrux",
                "host-in",
                "{ type filter hook input priority 0 ; policy drop ; }",
            ],
            vec![
                "add",
                "chain",
                "bridge",
                "horcrux",
                "forward",
                "{ type filter hook forward priority -1 ; }",
            ],
            vec![
                "add",
                "rule",
                "bridge",
                "horcrux",
                "vm-1-in",
                "oifname \"tap1*\" ct state established,related accept",
            ],
            vec![
                "add",
                "rule",
                "inet",
                "horcrux",
                "c",
                "tcp dport { 22, 8006 } accept comment \"x:1\"",
            ],
            vec!["delete", "rule", "inet", "horcrux", "c", "handle", "17"],
            vec!["-a", "list", "chain", "bridge", "horcrux", "forward"],
        ];
        for c in cases {
            let cmd = NftCmd::from_args(&c).unwrap_or_else(|e| panic!("{c:?}: {e}"));
            // the argv the helper builds is the same command
            assert_eq!(
                cmd.argv().join(" ").replace("  ", " "),
                c.join(" "),
                "{c:?}"
            );
            let j = serde_json::to_vec(&Request {
                v: 1,
                id: 1,
                call: Op::Nft { cmd: cmd.clone() },
            })
            .unwrap();
            assert_eq!(parse_frame_body(&j).unwrap().call, Op::Nft { cmd });
        }
        for evil in [
            vec![
                "add",
                "rule",
                "inet",
                "horcrux",
                "c",
                "accept ; flush ruleset",
            ],
            vec![
                "add",
                "rule",
                "inet",
                "horcrux",
                "c",
                "accept\nflush ruleset",
            ],
            vec!["add", "rule", "inet", "horcrux", "c", "accept # x"],
            vec!["add", "rule", "inet", "horcrux", "c", "include \"/etc/x\""],
            vec!["flush", "ruleset"],
            vec!["add", "table", "inet", "a b"],
            vec!["add", "table", "foo", "horcrux"],
            vec![
                "add",
                "chain",
                "inet",
                "horcrux",
                "c",
                "{ type filter hook input priority 9999 ; }",
            ],
            vec![
                "add",
                "chain",
                "inet",
                "horcrux",
                "c",
                "{ type filter hook input priority 0 ; flush ruleset ; }",
            ],
            vec!["-f", "-"],
            vec!["delete", "rule", "inet", "horcrux", "c", "handle", "x"],
        ] {
            assert!(NftCmd::from_args(&evil).is_err(), "{evil:?}");
        }
    }

    #[test]
    fn deeply_nested_json_does_not_crash() {
        let mut s = String::from(r#"{"v":1,"id":1,"call":"#);
        s.push_str(&"[".repeat(5000));
        assert!(parse_frame_body(s.as_bytes()).is_err());
    }
}
