//! Migration of an EXISTING Horcrux installation to the Occlumency role, and the way back (milestone M3).
//! The check is read-only. Guests are never recreated, renamed or copied: they are adopted in place.

pub mod adapter;
pub mod check;
pub mod cluster;
pub mod db;
#[cfg(feature = "live")]
pub mod gather;
pub mod inventory;
pub mod manifest;

use crate::probe::Probe;

pub(crate) fn root_is_zfs(p: &Probe) -> bool {
    p.read("/proc/cmdline")
        .is_some_and(|c| c.split_whitespace().any(|w| w.starts_with("root=ZFS=")))
        || p.read("/proc/mounts").is_some_and(|m| {
            m.lines().any(|l| {
                let f: Vec<&str> = l.split_whitespace().collect();
                f.len() > 2 && f[1] == "/" && f[2] == "zfs"
            })
        })
}
