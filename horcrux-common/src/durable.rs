//! Files that must be whole after a power cut: write to a temporary file of the same folder, fsync it,
//! rename it over the final name, fsync the folder. The reader sees the old file or the complete new
//! one, never a short or empty file, and what the caller was told "saved" is on the disk.
//!
//! Use this for config, keys, secrets, guest definitions and journals (anything a person would be
//! upset to find half written or missing after the power came back). The node database has its own
//! rule (`synchronous=FULL`, crates/horcrux-core/src/db/mod.rs).

use std::path::Path;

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

/// Atomically replace `path` with `data`. `mode` is the unix mode of the new file (None = 0644 like
/// a normal create under umask 022). The temporary file is a new private file of its own (created new,
/// 0600 while it is written, never a link somebody planted, a name no other writer of the same path can
/// meet), so a key is never readable by others, not even for a moment.
pub fn write_atomic(path: &Path, data: &[u8], mode: Option<u32>) -> std::io::Result<()> {
    let dir = path.parent().unwrap_or_else(|| Path::new("."));
    if !dir.as_os_str().is_empty() {
        std::fs::create_dir_all(dir)?;
    }
    horcrux_private_tmp::write_atomic(path, data, Some(mode.unwrap_or(0o644)))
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

    #[test]
    fn sixteen_threads_writing_the_same_path_never_meet_and_leave_nothing() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("same.conf");
        let hs: Vec<_> = (0..16)
            .map(|n| {
                let p = p.clone();
                std::thread::spawn(move || {
                    for k in 0..40 {
                        write_atomic(&p, format!("writer {n} round {k}").as_bytes(), None).unwrap();
                    }
                })
            })
            .collect();
        for h in hs {
            h.join().unwrap();
        }
        assert!(std::fs::read_to_string(&p).unwrap().starts_with("writer "));
        let names: Vec<_> = std::fs::read_dir(d.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, vec!["same.conf".to_string()]);
    }
}
