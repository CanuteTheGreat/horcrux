//! Files that must be whole after a power cut: write to a temporary file of the same folder, fsync it,
//! rename it over the final name, fsync the folder. The reader sees the old file or the complete new
//! one, never a short or empty file, and what the caller was told "saved" is on the disk.
//!
//! Use this for config, keys, secrets, guest definitions and journals (anything a person would be
//! upset to find half written or missing after the power came back). The node database has its own
//! rule (`synchronous=FULL`, crates/horcrux-core/src/db/mod.rs).

use std::io::Write;
use std::path::{Path, PathBuf};

/// fsync a folder so that a rename or a new file in it is on the disk (best effort: some
/// filesystems refuse to open a folder for sync; the file data itself was already synced).
pub fn sync_dir(dir: &Path) {
    let dir = if dir.as_os_str().is_empty() {
        Path::new(".")
    } else {
        dir
    };
    if let Ok(d) = std::fs::File::open(dir) {
        let _ = d.sync_all();
    }
}

fn tmp_name(path: &Path) -> PathBuf {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "x".into());
    path.with_file_name(format!(".{name}.tmp{}", std::process::id()))
}

/// Atomically replace `path` with `data`. `mode` is the unix mode of the new file (None = 0644 like
/// a normal create under umask 022). The temporary file never has a wider mode than the final one,
/// so a key is never readable by others, not even for a moment.
pub fn write_atomic(path: &Path, data: &[u8], mode: Option<u32>) -> std::io::Result<()> {
    let dir = path.parent().unwrap_or_else(|| Path::new("."));
    if !dir.as_os_str().is_empty() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = tmp_name(path);
    let r = (|| -> std::io::Result<()> {
        let mut o = std::fs::OpenOptions::new();
        o.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            o.mode(mode.unwrap_or(0o644));
        }
        let mut f = o.open(&tmp)?;
        #[cfg(unix)]
        if let Some(m) = mode {
            use std::os::unix::fs::PermissionsExt;
            f.set_permissions(std::fs::Permissions::from_mode(m))?;
        }
        f.write_all(data)?;
        f.sync_all()?;
        drop(f);
        std::fs::rename(&tmp, path)?;
        sync_dir(dir);
        Ok(())
    })();
    if r.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    r
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replaces_whole_and_leaves_no_temporary_file() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("sub/x.conf");
        write_atomic(&p, b"one", None).unwrap();
        write_atomic(&p, b"two two", None).unwrap();
        assert_eq!(std::fs::read(&p).unwrap(), b"two two");
        let names: Vec<_> = std::fs::read_dir(p.parent().unwrap())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, vec!["x.conf".to_string()]);
    }

    #[cfg(unix)]
    #[test]
    fn a_secret_is_0600_from_the_first_byte_and_after_a_rewrite() {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("key.pem");
        write_atomic(&p, b"k1", Some(0o600)).unwrap();
        write_atomic(&p, b"k2", Some(0o600)).unwrap();
        assert_eq!(
            std::fs::metadata(&p).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(std::fs::read(&p).unwrap(), b"k2");
    }
}
