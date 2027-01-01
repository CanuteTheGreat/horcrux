//! The `[nas]` table of the policy: what the NAS operations (`nas_user`, `path_acl`, `config_install`) may touch.
use crate::proto::ConfigTarget;
use serde::Deserialize;
use std::path::PathBuf;

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct NasPolicy {
    /// Directories the NAS keeps its shares in. `path_acl` changes owner, mode and ACL only below one of them, and a share path in an
    /// include file must lie below one. Empty (the default): no path is changed and no share path is accepted. Never `/`, `/etc`,
    /// `/var/lib/horcrux` or a directory that contains or lies in them (refused when the policy is loaded, and again at each request).
    pub roots: Vec<PathBuf>,
    /// May the NAS create, change and remove accounts and groups? Only accounts in the group `horcrux-nas` with an id at or above
    /// `id_min` are ever touched.
    pub accounts: bool,
    /// The first id of the NAS (users and groups). The NAS crate allocates from 10000.
    pub id_min: u32,
    /// The include files that may be installed.
    pub config: Vec<ConfigTarget>,
}

impl Default for NasPolicy {
    fn default() -> Self {
        NasPolicy {
            roots: vec![],
            accounts: true,
            id_min: 10000,
            config: ConfigTarget::ALL.to_vec(),
        }
    }
}

/// Paths the NAS roots may never be, contain or lie in.
pub const FORBIDDEN_ROOTS: [&str; 7] = [
    "/",
    "/etc",
    "/var/lib/horcrux",
    "/boot",
    "/usr",
    "/root",
    "/proc",
];

impl NasPolicy {
    /// Why a root is refused, if it is.
    pub fn bad_root(r: &std::path::Path) -> Option<String> {
        if !r.is_absolute()
            || r.components().any(|c| {
                matches!(
                    c,
                    std::path::Component::ParentDir | std::path::Component::CurDir
                )
            })
        {
            return Some(format!("{} is not a plain absolute path", r.display()));
        }
        for f in FORBIDDEN_ROOTS {
            let f = std::path::Path::new(f);
            if r == f || (f != std::path::Path::new("/") && r.starts_with(f)) {
                return Some(format!("{} is in or is {}", r.display(), f.display()));
            }
            // an ancestor of a forbidden place (`/var`, `/var/lib`)
            if f != std::path::Path::new("/") && f.starts_with(r) {
                return Some(format!("{} contains {}", r.display(), f.display()));
            }
        }
        None
    }
}
