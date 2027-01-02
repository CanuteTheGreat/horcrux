//! Temporary names that are unique, private and ours.
//!
//! The habit this replaces: `format!("x-{pid}-{nanos}")` in a shared directory, then `File::create`.
//! Two requests can get the same name (same nanosecond, or two threads of one process), another local user can
//! predict the name and plant a symbolic link, and "clean up the old one first" removes somebody else's.
//!
//! Rules kept here, so no caller has to think about them:
//! - a file is made with `create_new` (O_CREAT|O_EXCL) and `O_NOFOLLOW`, mode 0600; a folder with `mkdir` mode 0700;
//!   a name that exists is never reused: a new name is drawn (bounded retries);
//! - names are `<prefix>.<counter>.<64 random bits>`: the counter is unique inside the process, the random part
//!   is from the kernel (`getrandom`), so nobody can predict it;
//! - the scratch base is our own directory (`/run/horcrux/tmp` as root, `$XDG_RUNTIME_DIR/horcrux-tmp` or
//!   `/tmp/horcrux-tmp-<uid>` otherwise), created 0700 and checked (real directory, ours, no group/other access)
//!   on every use; nothing that is not ours is ever removed;
//! - an atomic replace is write new (same folder), fsync, rename, fsync the folder.
#![deny(unsafe_op_in_unsafe_fn)]

use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

static COUNTER: AtomicU64 = AtomicU64::new(0);
const TRIES: usize = 64;

/// 64 random bits from the kernel. Falls back to /dev/urandom; if both fail the error is returned, never a guess.
fn random64() -> io::Result<u64> {
    let mut b = [0u8; 8];
    // the libc crate has getrandom on Linux and Android only; macOS, iOS and the BSDs take the /dev/urandom way below
    // (console clients build this crate for macOS and iOS: runs 76257, 76276)
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        // SAFETY: the buffer is valid for 8 bytes for the whole call.
        let n = unsafe { libc::getrandom(b.as_mut_ptr().cast(), b.len(), 0) };
        if n == b.len() as isize {
            return Ok(u64::from_le_bytes(b));
        }
    }
    #[cfg(unix)]
    {
        use std::io::Read;
        File::open("/dev/urandom")?.read_exact(&mut b)?;
        Ok(u64::from_le_bytes(b))
    }
    #[cfg(not(unix))]
    {
        // Windows: std seeds RandomState from the system's random generator (BCryptGenRandom)
        use std::hash::{BuildHasher, Hasher};
        b = std::collections::hash_map::RandomState::new()
            .build_hasher()
            .finish()
            .to_le_bytes();
        Ok(u64::from_le_bytes(b))
    }
}

/// `<counter>.<random>`: unique inside the process and unguessable from outside.
pub fn token() -> io::Result<String> {
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    Ok(format!("{n:x}.{:016x}", random64()?))
}

/// A nanosecond stamp that is different on every call in this process and only ever grows (two calls in the same
/// nanosecond, or a clock stepping back, get the next number): for ordered keys and ids that are not file names.
pub fn unique_nanos() -> u64 {
    static LAST: AtomicU64 = AtomicU64::new(0);
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        // temp-name-ok: this IS the counter-bumped clock stamp: the value is raised past the last one handed out below
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    let mut last = LAST.load(Ordering::SeqCst);
    loop {
        let next = now.max(last + 1);
        match LAST.compare_exchange(last, next, Ordering::SeqCst, Ordering::SeqCst) {
            Ok(_) => return next,
            Err(seen) => last = seen,
        }
    }
}

/// An unguessable secret of 256 bits as 64 hex characters (for join tokens and the like).
pub fn secret_hex() -> io::Result<String> {
    let mut s = String::with_capacity(64);
    for _ in 0..4 {
        s.push_str(&format!("{:016x}", random64()?));
    }
    Ok(s)
}

/// Only plain name characters go into a name: a prefix never smuggles a `/` or `..` in.
fn clean(part: &str) -> String {
    part.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                c
            } else {
                '_'
            }
        })
        .take(40)
        .collect::<String>()
        .replace("..", "_")
}

/// `<prefix>.<token><suffix>` (prefix and suffix are cleaned; the suffix may start with a dot).
pub fn unique_name(prefix: &str, suffix: &str) -> io::Result<String> {
    let suf: String = suffix
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                c
            } else {
                '_'
            }
        })
        .take(16)
        .collect::<String>()
        .replace("..", "_");
    Ok(format!("{}.{}{}", clean(prefix), token()?, suf))
}

#[cfg(unix)]
fn open_new(path: &Path, mode: u32) -> io::Result<File> {
    use std::os::unix::fs::OpenOptionsExt;
    OpenOptions::new()
        .write(true)
        .read(true)
        .create_new(true)
        .mode(mode)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(path)
}

#[cfg(not(unix))]
fn open_new(path: &Path, _mode: u32) -> io::Result<File> {
    OpenOptions::new()
        .write(true)
        .read(true)
        .create_new(true)
        .open(path)
}

/// A new, empty, private (0600) file in `dir` that did not exist. `dir` must be a folder of ours: this does not
/// check it (use [`ensure_private_dir`] or [`scratch_dir`] for a scratch folder).
pub fn create_file_in(dir: &Path, prefix: &str, suffix: &str) -> io::Result<(File, PathBuf)> {
    for _ in 0..TRIES {
        let path = dir.join(unique_name(prefix, suffix)?);
        match open_new(&path, 0o600) {
            Ok(f) => return Ok((f, path)),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(io::Error::other("no unused temporary name found"))
}

/// A new private (0700) folder below `dir`.
pub fn create_dir_in(dir: &Path, prefix: &str) -> io::Result<PathBuf> {
    for _ in 0..TRIES {
        let path = dir.join(unique_name(prefix, "")?);
        match mkdir(&path, 0o700) {
            Ok(()) => return Ok(path),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(io::Error::other("no unused temporary name found"))
}

#[cfg(unix)]
fn mkdir(path: &Path, mode: u32) -> io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    std::fs::DirBuilder::new().mode(mode).create(path)
}
#[cfg(not(unix))]
fn mkdir(path: &Path, _mode: u32) -> io::Result<()> {
    std::fs::create_dir(path)
}

/// Make `dir` (0700) if it is missing; if it exists it must be a real directory (not a link), owned by us, with no
/// access for group/other. Anything else is an error: it is somebody else's and is never touched or removed.
#[cfg(unix)]
pub fn ensure_private_dir(dir: &Path) -> io::Result<()> {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    match mkdir(dir, 0o700) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            if let Some(p) = dir.parent() {
                std::fs::create_dir_all(p)?;
            }
            match mkdir(dir, 0o700) {
                Ok(()) => {}
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(e),
            }
        }
        Err(e) => return Err(e),
    }
    let md = std::fs::symlink_metadata(dir)?;
    // SAFETY: geteuid has no preconditions.
    let me = unsafe { libc::geteuid() };
    if !md.file_type().is_dir() || md.uid() != me || md.permissions().mode() & 0o077 != 0 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!(
                "{} is not a private folder of ours (refusing to use it)",
                dir.display()
            ),
        ));
    }
    Ok(())
}

#[cfg(not(unix))]
pub fn ensure_private_dir(dir: &Path) -> io::Result<()> {
    std::fs::create_dir_all(dir)
}

/// Our own scratch base. `HORCRUX_PRIVATE_TMP` overrides it (tests, odd layouts).
#[cfg(unix)]
pub fn scratch_base() -> PathBuf {
    if let Some(p) = std::env::var_os("HORCRUX_PRIVATE_TMP").filter(|p| !p.is_empty()) {
        return PathBuf::from(p);
    }
    // SAFETY: geteuid has no preconditions.
    let uid = unsafe { libc::geteuid() };
    if uid == 0 && Path::new("/run").is_dir() {
        return PathBuf::from("/run/horcrux/tmp");
    }
    if let Some(x) = std::env::var_os("XDG_RUNTIME_DIR").filter(|p| !p.is_empty()) {
        if Path::new(&x).is_dir() {
            return Path::new(&x).join("horcrux-tmp");
        }
    }
    // temp-name-ok: the only /tmp name here is a per-uid folder that ensure_private_dir() checks (real dir, ours, 0700) before use
    std::env::temp_dir().join(format!("horcrux-tmp-{uid}"))
}

#[cfg(not(unix))]
pub fn scratch_base() -> PathBuf {
    // temp-name-ok: no shared /tmp semantics outside unix; the per-user profile temp folder is private already
    std::env::temp_dir().join("horcrux-tmp")
}

/// The checked scratch base, created if needed.
pub fn scratch_dir() -> io::Result<PathBuf> {
    let d = scratch_base();
    ensure_private_dir(&d)?;
    Ok(d)
}

/// A private scratch file in our own scratch folder.
pub fn scratch_file(prefix: &str, suffix: &str) -> io::Result<(File, PathBuf)> {
    create_file_in(&scratch_dir()?, prefix, suffix)
}

/// A private scratch folder in our own scratch folder.
pub fn scratch_subdir(prefix: &str) -> io::Result<PathBuf> {
    create_dir_in(&scratch_dir()?, prefix)
}

/// A private, fixed-name folder for one purpose (a per-user download or print folder): `<scratch>/<name>`.
pub fn named_scratch_dir(name: &str) -> io::Result<PathBuf> {
    let d = scratch_dir()?.join(clean(name));
    ensure_private_dir(&d)?;
    Ok(d)
}

/// Write `bytes` to `dest` so a reader sees the old file or the whole new one, never a part: new private file in
/// the same folder, write, fsync, rename, fsync the folder. `mode` is applied to the new file (default 0600).
/// The temporary file is removed on failure (it is ours: made here with create_new).
pub fn write_atomic(dest: &Path, bytes: &[u8], mode: Option<u32>) -> io::Result<()> {
    let (mut f, tmp) = atomic_file(dest)?;
    let r = (|| {
        f.write_all(bytes)?;
        finish_atomic(f, &tmp, dest, mode)
    })();
    if r.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    r
}

/// The temporary file for an atomic replace of `dest` (same folder, so the rename cannot cross a device).
/// Finish with [`finish_atomic`]; remove it yourself on failure.
pub fn atomic_file(dest: &Path) -> io::Result<(File, PathBuf)> {
    let dir = dest
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let leaf = dest
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    create_file_in(dir, &format!(".{leaf}"), ".tmp")
}

/// fsync `f`, set the mode, rename `tmp` onto `dest`, fsync the folder.
pub fn finish_atomic(f: File, tmp: &Path, dest: &Path, mode: Option<u32>) -> io::Result<()> {
    #[cfg(unix)]
    if let Some(m) = mode {
        use std::os::unix::fs::PermissionsExt;
        f.set_permissions(std::fs::Permissions::from_mode(m))?;
    }
    #[cfg(not(unix))]
    let _ = mode;
    f.sync_all()?;
    drop(f);
    std::fs::rename(tmp, dest)?;
    fsync_dir(
        dest.parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new(".")),
    );
    Ok(())
}

/// Like [`finish_atomic`] but never replaces a file that is already at `dest` (hard link, then drop the
/// temporary name): for content-addressed stores where an existing file is, by definition, the same content.
/// Returns true when this call put the file there.
pub fn finish_no_clobber(f: File, tmp: &Path, dest: &Path) -> io::Result<bool> {
    f.sync_all()?;
    drop(f);
    let r = match std::fs::hard_link(tmp, dest) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Ok(false),
        // a store that cannot hard-link (some network file systems): an existing file has the same content
        // by definition, so the rename is the same outcome
        Err(_) if !dest.exists() => std::fs::rename(tmp, dest).map(|()| true),
        Err(e) => Err(e),
    };
    let _ = std::fs::remove_file(tmp); // ours: created by atomic_file (already gone after a rename)
    if r.is_ok() {
        fsync_dir(
            dest.parent()
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or(Path::new(".")),
        );
    }
    r
}

fn fsync_dir(dir: &Path) {
    if let Ok(d) = File::open(dir) {
        let _ = d.sync_all();
    }
}

/// Removes its own file on drop (only ever a file this crate created).
pub struct TempPath(pub PathBuf);
impl Drop for TempPath {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::collections::HashSet;
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    use std::sync::{Arc, Barrier, Mutex};

    #[test]
    fn sixteen_threads_get_sixteen_hundred_different_private_files() {
        let d = tempfile::tempdir().unwrap();
        let gate = Arc::new(Barrier::new(16));
        let seen = Arc::new(Mutex::new(HashSet::new()));
        let hs: Vec<_> = (0..16)
            .map(|_| {
                let (gate, seen, dir) = (gate.clone(), seen.clone(), d.path().to_path_buf());
                std::thread::spawn(move || {
                    gate.wait();
                    for _ in 0..100 {
                        let (_f, p) = create_file_in(&dir, "x", ".out").unwrap();
                        assert!(seen.lock().unwrap().insert(p.clone()), "name reused: {p:?}");
                        assert_eq!(
                            std::fs::metadata(&p).unwrap().permissions().mode() & 0o777,
                            0o600
                        );
                    }
                })
            })
            .collect();
        for h in hs {
            h.join().unwrap();
        }
        assert_eq!(seen.lock().unwrap().len(), 1600);
    }

    #[test]
    fn a_planted_link_is_never_followed() {
        let d = tempfile::tempdir().unwrap();
        let victim = d.path().join("victim");
        std::fs::write(&victim, "precious").unwrap();
        // the attacker plants a link at every name it could guess: here, directly at the path open_new() is given
        let planted = d.path().join("planted");
        std::os::unix::fs::symlink(&victim, &planted).unwrap();
        assert!(open_new(&planted, 0o600).is_err());
        assert_eq!(std::fs::read_to_string(&victim).unwrap(), "precious");
        // and a link as the last component of a path that exists already is refused by O_NOFOLLOW/O_EXCL
        let dest = d.path().join("dest");
        std::os::unix::fs::symlink(&victim, &dest).unwrap();
        write_atomic(&dest, b"new", None).unwrap(); // rename replaces the LINK, it does not write through it
        assert_eq!(std::fs::read_to_string(&victim).unwrap(), "precious");
        assert_eq!(std::fs::read_to_string(&dest).unwrap(), "new");
        assert!(!std::fs::symlink_metadata(&dest)
            .unwrap()
            .file_type()
            .is_symlink());
    }

    #[test]
    fn a_scratch_folder_that_is_not_ours_is_refused_and_left_alone() {
        let d = tempfile::tempdir().unwrap();
        let wide = d.path().join("wide");
        std::fs::create_dir(&wide).unwrap();
        std::fs::set_permissions(&wide, std::fs::Permissions::from_mode(0o777)).unwrap();
        std::fs::write(wide.join("theirs"), "x").unwrap();
        assert!(ensure_private_dir(&wide).is_err());
        assert!(wide.join("theirs").exists());
        let link = d.path().join("link");
        std::os::unix::fs::symlink(&wide, &link).unwrap();
        assert!(ensure_private_dir(&link).is_err());
        let ours = d.path().join("ours");
        ensure_private_dir(&ours).unwrap();
        ensure_private_dir(&ours).unwrap();
        assert_eq!(std::fs::metadata(&ours).unwrap().mode() & 0o777, 0o700);
    }

    #[test]
    fn atomic_writers_from_sixteen_threads_leave_one_whole_file_and_no_leftovers() {
        let d = tempfile::tempdir().unwrap();
        let dest = d.path().join("state.json");
        let gate = Arc::new(Barrier::new(16));
        let hs: Vec<_> = (0..16)
            .map(|t| {
                let (gate, dest) = (gate.clone(), dest.clone());
                std::thread::spawn(move || {
                    gate.wait();
                    let body = vec![b'a' + t as u8; 100_000];
                    for _ in 0..20 {
                        write_atomic(&dest, &body, Some(0o640)).unwrap();
                    }
                })
            })
            .collect();
        for h in hs {
            h.join().unwrap();
        }
        let got = std::fs::read(&dest).unwrap();
        assert_eq!(got.len(), 100_000);
        assert!(got.iter().all(|b| *b == got[0]), "torn file");
        assert_eq!(std::fs::read_dir(d.path()).unwrap().count(), 1);
    }

    #[test]
    fn no_clobber_keeps_the_first_file() {
        let d = tempfile::tempdir().unwrap();
        let dest = d.path().join("chunk");
        let (mut f, tmp) = atomic_file(&dest).unwrap();
        f.write_all(b"one").unwrap();
        assert!(finish_no_clobber(f, &tmp, &dest).unwrap());
        let (mut f, tmp) = atomic_file(&dest).unwrap();
        f.write_all(b"two").unwrap();
        assert!(!finish_no_clobber(f, &tmp, &dest).unwrap());
        assert_eq!(std::fs::read(&dest).unwrap(), b"one");
        assert_eq!(std::fs::read_dir(d.path()).unwrap().count(), 1);
    }

    #[test]
    fn unique_nanos_never_repeats_across_sixteen_threads() {
        let hs: Vec<_> = (0..16)
            .map(|_| std::thread::spawn(|| (0..2000).map(|_| unique_nanos()).collect::<Vec<_>>()))
            .collect();
        let all: HashSet<u64> = hs.into_iter().flat_map(|h| h.join().unwrap()).collect();
        assert_eq!(all.len(), 16 * 2000);
    }

    #[test]
    fn names_cannot_escape_and_secrets_differ() {
        let n = unique_name("../../etc/x y", "/../z").unwrap();
        assert!(!n.contains('/'), "{n}");
        assert_ne!(secret_hex().unwrap(), secret_hex().unwrap());
        assert_eq!(secret_hex().unwrap().len(), 64);
    }

    /// The two folders the console client used to put under a fixed name in the shared /tmp: another user made
    /// `/tmp/horcrux-console-print` (or a link with that name) first. Now they live under our checked scratch base.
    #[test]
    fn the_console_client_folders_refuse_a_planted_link_or_foreign_folder() {
        let d = tempfile::tempdir().unwrap();
        let victim = d.path().join("victim");
        std::fs::create_dir(&victim).unwrap();
        let base = d.path().join("base");
        std::env::set_var("HORCRUX_PRIVATE_TMP", &base);
        for name in ["console-print", "console-downloads"] {
            let ok = named_scratch_dir(name).unwrap();
            assert_eq!(std::fs::metadata(&ok).unwrap().mode() & 0o777, 0o700);
            // an attacker replaces it by a link to a folder of theirs, or by an open folder
            std::fs::remove_dir(&ok).unwrap();
            std::os::unix::fs::symlink(&victim, &ok).unwrap();
            assert!(named_scratch_dir(name).is_err(), "{name}: link followed");
            std::fs::remove_file(&ok).unwrap();
            std::fs::create_dir(&ok).unwrap();
            std::fs::set_permissions(&ok, std::fs::Permissions::from_mode(0o777)).unwrap();
            assert!(
                named_scratch_dir(name).is_err(),
                "{name}: foreign folder used"
            );
        }
        assert_eq!(std::fs::read_dir(&victim).unwrap().count(), 0);
        std::env::remove_var("HORCRUX_PRIVATE_TMP");
    }
}
