//! Small system lookups the NAS code used to run a program for: `which NAME` (a walk over `$PATH` and the sbin directories, no
//! spawn) and `sudo -u USER test -r|-w|-x PATH` (the permission bits of the file against the user's uid and groups, no spawn).
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

/// Where an administrator's tools live even when the service's own `$PATH` has no sbin directory.
const SBIN: [&str; 3] = ["/usr/local/sbin", "/usr/sbin", "/sbin"];

/// The executable file `cmd` resolves to (what `which` printed), or `None`. A name with a slash is taken as it is.
pub fn find_in_path(cmd: &str) -> Option<PathBuf> {
    if cmd.is_empty() {
        return None;
    }
    let is_exec = |p: &Path| {
        std::fs::metadata(p)
            .map(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
            .unwrap_or(false)
    };
    if cmd.contains('/') {
        let p = PathBuf::from(cmd);
        return is_exec(&p).then_some(p);
    }
    let path = std::env::var_os("PATH").unwrap_or_default();
    std::env::split_paths(&path)
        .chain(SBIN.iter().map(PathBuf::from))
        .filter(|d| d.is_absolute())
        .map(|d| d.join(cmd))
        .find(|p| is_exec(p))
}

pub fn command_exists_sync(cmd: &str) -> bool {
    find_in_path(cmd).is_some()
}

/// `(read, write, execute)` of `path` for the account `user`, from the mode bits: owner class when the uid matches, else the group
/// class when one of the user's groups matches, else other. Root may read and write everything and execute what has an x bit.
/// (Access lists are not consulted; the old `sudo -u USER test` did, and needed root to run.)
pub fn effective_access(user: &str, path: &str) -> (bool, bool, bool) {
    let Ok(Some(u)) = nix::unistd::User::from_name(user) else {
        return (false, false, false);
    };
    let Ok(m) = std::fs::metadata(path) else {
        return (false, false, false);
    };
    let mode = m.mode();
    if u.uid.as_raw() == 0 {
        return (true, true, mode & 0o111 != 0 || m.is_dir());
    }
    let class = if m.uid() == u.uid.as_raw() {
        (mode >> 6) & 7
    } else if in_group(&u, m.gid()) {
        (mode >> 3) & 7
    } else {
        mode & 7
    };
    (class & 4 != 0, class & 2 != 0, class & 1 != 0)
}

fn in_group(u: &nix::unistd::User, gid: u32) -> bool {
    if u.gid.as_raw() == gid {
        return true;
    }
    let Ok(name) = std::ffi::CString::new(u.name.as_str()) else {
        return false;
    };
    nix::unistd::getgrouplist(&name, u.gid)
        .map(|g| g.iter().any(|x| x.as_raw() == gid))
        .unwrap_or(false)
}

/// A job or replication script: the path of an executable file, run directly (never through `sh -c`). Absolute, no blanks or
/// control characters, a regular file with an x bit that other users cannot write.
pub fn script_path(script: &str) -> Result<PathBuf, String> {
    let s = script.trim();
    if !s.starts_with('/') || s.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(
            "a script is the absolute path of an executable file (no shell line, no arguments)"
                .to_string(),
        );
    }
    let m = std::fs::metadata(s).map_err(|e| format!("{s}: {e}"))?;
    if !m.is_file() || m.permissions().mode() & 0o111 == 0 {
        return Err(format!("{s} is not an executable file"));
    }
    if m.permissions().mode() & 0o002 != 0 {
        return Err(format!("{s} is writable by everyone"));
    }
    Ok(PathBuf::from(s))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_sh_and_not_nonsense() {
        assert!(find_in_path("sh").is_some());
        assert!(find_in_path("/bin/sh").is_some() || find_in_path("/usr/bin/sh").is_some());
        assert!(find_in_path("definitely-not-a-program-xyz").is_none());
        assert!(find_in_path("").is_none());
    }

    #[test]
    fn scripts_are_paths_not_shell_lines() {
        assert!(script_path("echo hi; rm -rf /").is_err());
        assert!(script_path("/bin/echo hi").is_err());
        assert!(script_path("relative.sh").is_err());
        assert!(script_path("/nonexistent/x").is_err());
    }

    #[test]
    fn access_follows_the_mode_bits() {
        let d = tempfile::tempdir().unwrap();
        let f = d.path().join("f");
        std::fs::write(&f, "x").unwrap();
        std::fs::set_permissions(&f, std::fs::Permissions::from_mode(0o640)).unwrap();
        let me = nix::unistd::User::from_uid(nix::unistd::geteuid())
            .unwrap()
            .unwrap();
        let (r, w, x) = effective_access(&me.name, f.to_str().unwrap());
        assert!(r && w && !x || me.uid.as_raw() == 0);
        assert_eq!(
            effective_access("no-such-user-xyz", f.to_str().unwrap()),
            (false, false, false)
        );
    }
}
