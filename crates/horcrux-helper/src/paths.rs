//! Turning a path from a request into a path the helper may use.
//!
//! The rules, in order:
//! 1. the (already normalised) path must lie below one of the policy's roots for what it is wanted for;
//! 2. no component below the root may be a symbolic link;
//! 3. every directory from the root down to the file must be closed to the API: not owned by an untrusted account
//!    and not writable by group or others. The API therefore cannot swap a component for a link between this check and the
//!    use of the path (the race a path check always has); it is checked again, by the same walk, right before the use;
//! 4. the thing at the end must be of the right type (regular file or block device; socket; character device node).
//!
//! Device nodes (`/dev/...`) are matched against the policy's globs instead, may be links (udev makes
//! `/dev/zvol/...` links), and must end at a device node under `/dev`.
use crate::policy::{glob_match, Policy};
use std::os::unix::fs::{FileTypeExt, MetadataExt};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// regular file or block device a VM reads (and maybe writes)
    File,
    /// a Unix socket path the helper binds for QEMU, or a socket QEMU connects to
    Socket,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Want {
    Ro,
    Rw,
}

fn roots_for(p: &Policy, kind: Kind, want: Want) -> Vec<&PathBuf> {
    match kind {
        Kind::File => {
            let mut v: Vec<&PathBuf> = p.rw_roots.iter().collect();
            if want == Want::Ro {
                v.extend(p.ro_roots.iter());
            }
            v
        }
        Kind::Socket => p.socket_roots.iter().collect(),
    }
}

impl Policy {
    /// A directory the API account could rename things in.
    pub(crate) fn open_to_api(&self, m: &std::fs::Metadata) -> bool {
        self.untrusted.contains(&m.uid()) || m.mode() & 0o022 != 0
    }
}

/// Absolute, and every component a plain name: `Path::components` silently drops `.` and empty components, so a path with them
/// would pass a `starts_with` test for something it is not. Checked on the raw string, first, everywhere.
pub fn plain(path: &Path) -> Result<(), String> {
    let s = path.to_str().ok_or("path is not valid UTF-8")?;
    if !s.starts_with('/') || s.len() > crate::proto::MAX_PATH || s.chars().any(|c| c.is_control())
    {
        return Err(format!("{s:?} is not an absolute path"));
    }
    if s != "/"
        && s[1..]
            .split('/')
            .any(|c| c.is_empty() || c == "." || c == "..")
    {
        return Err(format!(
            "{s:?} is not a normalised path (., .. or // in it)"
        ));
    }
    Ok(())
}

/// `Ok(real path)` or the reason.
pub fn check(p: &Policy, path: &Path, kind: Kind, want: Want) -> Result<PathBuf, String> {
    plain(path)?;
    if path.to_string_lossy().starts_with("/dev/") {
        return check_device(p, path, want);
    }
    let roots = roots_for(p, kind, want);
    let Some(root) = roots
        .iter()
        .find(|r| path.starts_with(r) && path != r.as_path())
    else {
        return Err(format!(
            "{} is not below a directory the policy allows",
            path.display()
        ));
    };
    // the root itself: a real directory (no link), closed to the API
    let rm = std::fs::symlink_metadata(root).map_err(|e| format!("{}: {e}", root.display()))?;
    if !rm.is_dir() {
        return Err(format!("policy root {} is not a directory", root.display()));
    }
    if p.open_to_api(&rm) {
        return Err(format!(
            "policy root {} is writable by the API account",
            root.display()
        ));
    }
    let rel = path.strip_prefix(root).map_err(|e| e.to_string())?;
    let mut cur = root.to_path_buf();
    let comps: Vec<_> = rel.components().collect();
    for (i, c) in comps.iter().enumerate() {
        cur.push(c);
        let m = std::fs::symlink_metadata(&cur).map_err(|e| format!("{}: {e}", cur.display()))?;
        if m.file_type().is_symlink() {
            return Err(format!("{} is a symbolic link", cur.display()));
        }
        let last = i + 1 == comps.len();
        if !last {
            if !m.is_dir() {
                return Err(format!("{} is not a directory", cur.display()));
            }
            if p.open_to_api(&m) {
                return Err(format!(
                    "{} is writable by the API account: a path in it could be swapped between check and use",
                    cur.display()
                ));
            }
        } else {
            let t = m.file_type();
            match kind {
                Kind::File => {
                    if !(t.is_file() || t.is_block_device()) {
                        return Err(format!(
                            "{} is not a regular file or block device",
                            cur.display()
                        ));
                    }
                    if want == Want::Rw && t.is_file() && m.nlink() > 1 {
                        return Err(format!("{} has several hard links", cur.display()));
                    }
                    if p.untrusted.contains(&m.uid()) {
                        return Err(format!("{} belongs to the API account", cur.display()));
                    }
                }
                Kind::Socket => {
                    if !t.is_socket() {
                        return Err(format!("{} is not a socket", cur.display()));
                    }
                }
            }
        }
    }
    Ok(cur)
}

/// A path the helper is going to create or replace (a socket to bind, a file QEMU writes): the file itself may be
/// missing, its parent must pass every directory rule.
pub fn check_new(p: &Policy, path: &Path, kind: Kind) -> Result<PathBuf, String> {
    plain(path)?;
    if path.exists() || std::fs::symlink_metadata(path).is_ok() {
        // an existing entry must be of the right kind (a stale socket, our own empty file); for sockets nothing else is removed
        return match kind {
            Kind::Socket => check(p, path, kind, Want::Rw),
            Kind::File => check(p, path, kind, Want::Rw),
        };
    }
    let parent = path.parent().ok_or("no parent directory")?;
    let name = path.file_name().ok_or("no file name")?;
    // the parent must be a directory below (or equal to) a root, closed to the API
    let roots: Vec<&PathBuf> = match kind {
        Kind::File => p
            .rw_roots
            .iter()
            .chain(std::iter::once(&p.run_dir))
            .collect(),
        Kind::Socket => p
            .socket_roots
            .iter()
            .chain(std::iter::once(&p.run_dir))
            .collect(),
    };
    let Some(root) = roots.iter().find(|r| parent.starts_with(r)) else {
        return Err(format!(
            "{} is not below a directory the policy allows",
            path.display()
        ));
    };
    let mut cur = root.to_path_buf();
    let rm = std::fs::symlink_metadata(&cur).map_err(|e| format!("{}: {e}", cur.display()))?;
    if rm.file_type().is_symlink() || !rm.is_dir() || p.open_to_api(&rm) {
        return Err(format!("{} is not a closed directory", cur.display()));
    }
    for c in parent
        .strip_prefix(root)
        .map_err(|e| e.to_string())?
        .components()
    {
        cur.push(c);
        let m = std::fs::symlink_metadata(&cur).map_err(|e| format!("{}: {e}", cur.display()))?;
        if m.file_type().is_symlink() || !m.is_dir() || p.open_to_api(&m) {
            return Err(format!("{} is not a closed directory", cur.display()));
        }
    }
    Ok(cur.join(name))
}

/// A regular file the helper is going to run or read as root (a program, a plug-in, a rule file): `path` lies strictly below `root`
/// (an entry of the policy), no component is a symbolic link, every directory from `root` down is closed to the API, and the file
/// itself is not the API account's and not writable by group or others.
pub fn check_file_below(p: &Policy, root: &Path, path: &Path) -> Result<PathBuf, String> {
    plain(path)?;
    plain(root)?;
    if !path.starts_with(root) || path == root {
        return Err(format!(
            "{} is not below {}",
            path.display(),
            root.display()
        ));
    }
    let rm = std::fs::symlink_metadata(root).map_err(|e| format!("{}: {e}", root.display()))?;
    if rm.file_type().is_symlink() || !rm.is_dir() || p.open_to_api(&rm) {
        return Err(format!(
            "{} is not a directory closed to the API",
            root.display()
        ));
    }
    let comps: Vec<_> = path
        .strip_prefix(root)
        .map_err(|e| e.to_string())?
        .components()
        .collect();
    let mut cur = root.to_path_buf();
    for (i, c) in comps.iter().enumerate() {
        cur.push(c);
        let m = std::fs::symlink_metadata(&cur).map_err(|e| format!("{}: {e}", cur.display()))?;
        if m.file_type().is_symlink() {
            return Err(format!("{} is a symbolic link", cur.display()));
        }
        if i + 1 < comps.len() {
            if !m.is_dir() || p.open_to_api(&m) {
                return Err(format!(
                    "{} is not a directory closed to the API",
                    cur.display()
                ));
            }
        } else if !m.is_file() || p.untrusted.contains(&m.uid()) || m.mode() & 0o022 != 0 {
            return Err(format!(
                "{} is not a plain file closed to the API (owned by it, or writable by group or others)",
                cur.display()
            ));
        }
    }
    Ok(cur)
}

/// [`check_file_below`] for a policy list of exact files: `path` must be one of them (its own directory is the root of the walk).
pub fn check_listed_file(p: &Policy, list: &[PathBuf], path: &Path) -> Result<PathBuf, String> {
    plain(path)?;
    if !list.iter().any(|l| l == path) {
        return Err(format!(
            "{} is not a program the policy lists",
            path.display()
        ));
    }
    check_file_below(p, path.parent().unwrap_or(Path::new("/")), path)
}

/// A directory at or below one of `roots`, every directory from the root down closed to the API (not owned by it, not writable by
/// group or others), no link on the way. With `create`, missing directories (root-owned, 0755) are made, the root first.
pub fn closed_dir(
    p: &Policy,
    roots: &[PathBuf],
    dir: &Path,
    create: bool,
) -> Result<PathBuf, String> {
    use std::os::unix::fs::PermissionsExt;
    plain(dir)?;
    let Some(root) = roots.iter().find(|r| dir.starts_with(r)) else {
        return Err(format!(
            "{} is not below a directory the policy allows",
            dir.display()
        ));
    };
    let make = |q: &Path| -> Result<(), String> {
        if create && std::fs::symlink_metadata(q).is_err() {
            std::fs::create_dir(q).map_err(|e| format!("{}: {e}", q.display()))?;
            let _ = std::fs::set_permissions(q, std::fs::Permissions::from_mode(0o755));
        }
        Ok(())
    };
    let check = |q: &Path| -> Result<(), String> {
        let m = std::fs::symlink_metadata(q).map_err(|e| format!("{}: {e}", q.display()))?;
        if m.file_type().is_symlink() || !m.is_dir() || p.open_to_api(&m) {
            return Err(format!(
                "{} is not a directory closed to the API",
                q.display()
            ));
        }
        Ok(())
    };
    if create && std::fs::symlink_metadata(root).is_err() {
        std::fs::create_dir_all(root).map_err(|e| format!("{}: {e}", root.display()))?;
        let _ = std::fs::set_permissions(root, std::fs::Permissions::from_mode(0o755));
    }
    check(root)?;
    let mut cur = root.clone();
    for c in dir.strip_prefix(root).unwrap_or(Path::new("")).components() {
        cur.push(c);
        make(&cur)?;
        check(&cur)?;
    }
    Ok(cur)
}

/// Is this device node on the policy's list (the name only: nothing is looked at on disk)?
pub fn device_listed(p: &Policy, path: &Path) -> bool {
    let s = path.to_string_lossy();
    p.devices.iter().any(|g| glob_match(g, &s))
}

fn check_device(p: &Policy, path: &Path, want: Want) -> Result<PathBuf, String> {
    let s = path.to_string_lossy();
    if !device_listed(p, path) {
        return Err(format!("device {s} is not on the policy's list"));
    }
    let real = std::fs::canonicalize(path).map_err(|e| format!("{s}: {e}"))?;
    if !real.starts_with("/dev") {
        return Err(format!("{s} does not lead to a device node"));
    }
    let m = std::fs::metadata(&real).map_err(|e| format!("{s}: {e}"))?;
    let t = m.file_type();
    if !(t.is_char_device() || t.is_block_device()) {
        return Err(format!("{s} is not a device node"));
    }
    let _ = want;
    Ok(real)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{symlink, PermissionsExt};

    fn policy(root: &Path) -> Policy {
        let mut p = Policy::builtin();
        p.rw_roots = vec![root.to_path_buf()];
        p.ro_roots = vec![];
        p.socket_roots = vec![root.to_path_buf()];
        p.untrusted = vec![4_242_424];
        p
    }

    fn closed(p: &Path) {
        std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    #[test]
    fn only_plain_files_below_a_root_pass() {
        let d = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(d.path()).unwrap();
        closed(&root);
        std::fs::create_dir(root.join("sub")).unwrap();
        closed(&root.join("sub"));
        std::fs::write(root.join("sub/a.qcow2"), b"x").unwrap();
        std::fs::write(root.join("outside-data"), b"x").unwrap();
        let p = policy(&root);
        assert!(check(&p, &root.join("sub/a.qcow2"), Kind::File, Want::Rw).is_ok());
        // outside every root
        assert!(check(&p, Path::new("/etc/shadow"), Kind::File, Want::Ro).is_err());
        assert!(check(&p, Path::new("/etc/passwd"), Kind::File, Want::Rw).is_err());
        // the root itself, a directory
        assert!(check(&p, &root, Kind::File, Want::Ro).is_err());
        assert!(check(&p, &root.join("sub"), Kind::File, Want::Ro).is_err());
        // missing
        assert!(check(&p, &root.join("sub/none"), Kind::File, Want::Ro).is_err());
        // a sibling directory whose name merely starts like the root
        let sib = PathBuf::from(format!("{}-x", root.display()));
        assert!(check(&p, &sib.join("f"), Kind::File, Want::Ro).is_err());
    }

    #[test]
    fn dot_dotdot_and_double_slash_are_refused_before_anything_else() {
        let d = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(d.path()).unwrap();
        closed(&root);
        std::fs::write(root.join("a"), b"x").unwrap();
        let p = policy(&root);
        let r = root.display();
        for bad in [
            format!("{r}/./a"),
            format!("{r}//a"),
            format!("{r}/../{}/a", root.file_name().unwrap().to_str().unwrap()),
            format!("{r}/a/"),
            "relative/a".to_string(),
        ] {
            assert!(
                check(&p, Path::new(&bad), Kind::File, Want::Ro).is_err(),
                "{bad}"
            );
            assert!(check_new(&p, Path::new(&bad), Kind::File).is_err(), "{bad}");
        }
        assert!(check(&p, &root.join("a"), Kind::File, Want::Ro).is_ok());
    }

    #[test]
    fn symbolic_links_are_refused_in_any_component() {
        let d = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(d.path()).unwrap();
        closed(&root);
        std::fs::create_dir(root.join("real")).unwrap();
        closed(&root.join("real"));
        std::fs::write(root.join("real/disk"), b"x").unwrap();
        symlink("/etc/shadow", root.join("shadow-link")).unwrap();
        symlink(root.join("real"), root.join("dirlink")).unwrap();
        symlink(root.join("real/disk"), root.join("filelink")).unwrap();
        let p = policy(&root);
        assert!(check(&p, &root.join("shadow-link"), Kind::File, Want::Ro).is_err());
        assert!(check(&p, &root.join("filelink"), Kind::File, Want::Ro).is_err());
        assert!(check(&p, &root.join("dirlink/disk"), Kind::File, Want::Ro).is_err());
        assert!(check(&p, &root.join("real/disk"), Kind::File, Want::Ro).is_ok());
    }

    #[test]
    fn a_directory_the_api_can_write_is_refused() {
        let d = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(d.path()).unwrap();
        closed(&root);
        let me = nix::unistd::geteuid().as_raw();
        std::fs::create_dir(root.join("mine")).unwrap();
        closed(&root.join("mine"));
        std::fs::write(root.join("mine/disk"), b"x").unwrap();
        let mut p = policy(&root);
        assert!(check(&p, &root.join("mine/disk"), Kind::File, Want::Rw).is_ok());
        // the API account owns the directory: it could rename a component between check and use
        p.untrusted = vec![me];
        let e = check(&p, &root.join("mine/disk"), Kind::File, Want::Rw).unwrap_err();
        assert!(e.contains("API account"), "{e}");
        // group/other-writable directory
        p.untrusted = vec![4_242_424];
        std::fs::set_permissions(root.join("mine"), std::fs::Permissions::from_mode(0o775))
            .unwrap();
        assert!(check(&p, &root.join("mine/disk"), Kind::File, Want::Rw).is_err());
    }

    #[test]
    fn hard_links_and_directories_are_not_disks() {
        let d = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(d.path()).unwrap();
        closed(&root);
        std::fs::write(root.join("a"), b"x").unwrap();
        std::fs::hard_link(root.join("a"), root.join("b")).unwrap();
        let p = policy(&root);
        assert!(check(&p, &root.join("a"), Kind::File, Want::Rw).is_err());
        assert!(check(&p, &root.join("a"), Kind::File, Want::Ro).is_ok());
    }

    #[test]
    fn devices_come_from_the_list_and_must_be_nodes() {
        let p = Policy::builtin();
        assert!(
            check(&p, Path::new("/dev/null"), Kind::File, Want::Rw).is_err(),
            "not on the list"
        );
        assert!(check(&p, Path::new("/dev/sda"), Kind::File, Want::Rw).is_err());
        assert!(
            check(&p, Path::new("/dev/mapper/control"), Kind::File, Want::Rw).is_ok()
                || !Path::new("/dev/mapper/control").exists()
        );
        let mut p = Policy::builtin();
        p.devices.push("/dev/null".into());
        assert!(check(&p, Path::new("/dev/null"), Kind::File, Want::Rw).is_ok());
    }

    #[test]
    fn new_paths_need_a_closed_parent() {
        let d = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(d.path()).unwrap();
        closed(&root);
        let p = policy(&root);
        assert!(check_new(&p, &root.join("x.sock"), Kind::Socket).is_ok());
        assert!(check_new(&p, Path::new("/etc/x.sock"), Kind::Socket).is_err());
        symlink("/etc", root.join("etc-link")).unwrap();
        assert!(check_new(&p, &root.join("etc-link/x.sock"), Kind::Socket).is_err());
        // an existing non-socket is never replaced
        std::fs::write(root.join("file"), b"x").unwrap();
        assert!(check_new(&p, &root.join("file"), Kind::Socket).is_err());
    }
}
