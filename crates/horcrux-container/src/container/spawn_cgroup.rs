//! A fresh, empty cgroup to run LXC tools from (`lxc.cgroup.relative = 1`),
//! shared by `lxc-start` (lxc.rs) and `lxc-checkpoint` (savestate.rs).
use std::path::{Path, PathBuf};

/// Whether LXC tools must run from their own cgroup on this node. LXC run as
/// root uses PID 1's cgroup (minus a trailing `/init.scope`) as its base, and
/// creates the container's cgroups below it, which needs the base to take
/// controllers for its children: impossible while it holds processes
/// (cgroup2's no-internal-process rule). That is the case on
///
/// * OpenRC hosts: the `cgroups` service moves PID 1 and every root process
///   into `/openrc`;
/// * nodes nested in a container (Docker, LXC, Incus, CI siblings): the base
///   is the cgroup-namespace root, a non-root cgroup with controllers enabled
///   for its children, which CRIU's escape into it (checkpoint and restore)
///   cannot enter either.
///
/// systemd hosts (PID 1 in `/init.scope`, base = the real root) are fine.
/// `pid1_cgroup` is `/proc/1/cgroup`; `mode` `Some("1")` forces it,
/// `Some("0")` forbids it.
pub(super) fn spawn_needed(root: &Path, pid1_cgroup: &str, mode: Option<&str>) -> bool {
    if mode == Some("0") || !root.join("cgroup.controllers").exists() {
        return false;
    }
    if mode == Some("1") {
        return true;
    }
    let Some(base) = pid1_cgroup.lines().find_map(|l| l.strip_prefix("0::")) else {
        return false;
    };
    let base = base.trim();
    let base = base.strip_suffix("/init.scope").unwrap_or(base);
    let dir = root.join(base.trim_start_matches('/'));
    let at_root = base.trim_start_matches('/').is_empty();
    let has_type = dir.join("cgroup.type").exists();
    // The real root cgroup (no `cgroup.type`) takes controllers and processes at once.
    if at_root && !has_type {
        return false;
    }
    let busy = !std::fs::read_to_string(dir.join("cgroup.procs"))
        .unwrap_or_default()
        .trim()
        .is_empty();
    let delegated = !std::fs::read_to_string(dir.join("cgroup.subtree_control"))
        .unwrap_or_default()
        .trim()
        .is_empty();
    (busy && !at_root) || (has_type && delegated)
}

/// The cgroup below `<root>/horcrux.lxc` named `name`, freshly made and empty
/// (None: not needed, or cannot be made); see [`spawn_needed`].
pub(super) fn lxc_spawn_cgroup_in(
    root: &Path,
    pid1_cgroup: &str,
    name: &str,
    mode: Option<&str>,
) -> Option<PathBuf> {
    if !spawn_needed(root, pid1_cgroup, mode) {
        return None;
    }
    // Delegate what the root offers (LXC writes memory/cpu/io/pids limits in
    // the payload cgroup): root, then the empty horcrux.lxc parent.
    let parent = root.join("horcrux.lxc");
    std::fs::create_dir_all(&parent).ok()?;
    let ctl = std::fs::read_to_string(root.join("cgroup.controllers")).unwrap_or_default();
    for dir in [root, parent.as_path()] {
        for c in ctl.split_whitespace() {
            let _ = std::fs::write(dir.join("cgroup.subtree_control"), format!("+{c}"));
        }
    }
    // Always a FRESH cgroup: after a start LXC has enabled controllers in it
    // (cgroup.subtree_control), and a cgroup with delegated controllers
    // takes no process (EBUSY): the next start would fail. The container is
    // stopped here, so its old cgroup and LXC's leftovers (lxc.pivot) are empty.
    remove_spawn_cgroup(root, name);
    let dir = parent.join(name);
    std::fs::create_dir_all(&dir).ok()?;
    Some(dir)
}

/// Remove a container's spawn cgroup and everything below it that is empty
/// (LXC leaves `lxc.payload.<name>`, `lxc.monitor.<name>` and `lxc.pivot`
/// behind, and a restore's CRIU makes its own below them). `rmdir` only
/// succeeds on a cgroup without processes, so a live one stays.
pub(super) fn remove_spawn_cgroup(root: &Path, name: &str) {
    remove_empty_tree(&root.join("horcrux.lxc").join(name));
}

pub(super) fn remove_empty_tree(dir: &Path) {
    if let Ok(rd) = std::fs::read_dir(dir) {
        for e in rd.flatten() {
            if e.path().is_dir() {
                remove_empty_tree(&e.path());
            }
        }
    }
    let _ = std::fs::remove_dir(dir);
}
