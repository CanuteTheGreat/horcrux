//! File and drive redirection and the Horcrux printer (C5), the same on
//! every guest OS: the node lists directories under the file root, uploads
//! into it and downloads from it; finished print jobs in the spool go to
//! the client. Wire format: `horcrux-guest-proto` (`FileList` ...
//! `FileCancel`), flow control by the receiver's acknowledgements
//! (`FileStatus::bytes`), never more than the node's window in flight.
//!
//! Nothing outside the root is reachable: every request path is checked
//! part by part ([`proto::safe_rel_path`]) and the resolved directory must
//! still be under the canonical root (a symbolic link pointing out is
//! refused). An upload never overwrites: it is written to a hidden part
//! file and renamed to a free name when complete.
use crate::agent::Out;
use horcrux_guest_proto::{
    self as proto, FileEntry, FileGet, FileList, FileListing, FileOpen, FileStatus, HostHello, Msg,
    GUEST_ID_BASE,
};
use std::collections::HashMap;
use std::fs::File;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

/// Where files live for this guest, from the platform.
#[derive(Debug, Clone)]
pub struct Root {
    pub dir: PathBuf,
    /// Owner given to what an upload creates (Linux: the user whose home
    /// the root is; the agent runs as root).
    pub owner: Option<(u32, u32)>,
}

/// Acknowledgement state of one outgoing transfer.
struct Sending {
    acked: Mutex<(u64, bool, Option<String>)>,
    cv: Condvar,
    cancel: AtomicBool,
}

struct Upload {
    file: File,
    part: PathBuf,
    /// For files into the fixed Incoming folder: the folder as an open directory. Everything that follows (the part file,
    /// the final name, the owner) is done relative to THIS handle, never by walking the path again.
    dirfd: Option<dirfd::DirFd>,
    dir: PathBuf,
    name: String,
    size: u64,
    got: u64,
}

/// Remove a part file: relative to the open folder when there is one.
fn remove_part(dirfd: &Option<dirfd::DirFd>, part: &Path) {
    #[cfg(unix)]
    if let Some(d) = dirfd {
        if let Some(n) = part.file_name().and_then(|n| n.to_str()) {
            d.unlink(n);
        }
        return;
    }
    let _ = dirfd;
    let _ = std::fs::remove_file(part);
}

/// The free name in the folder: `name`, else `name (1).ext` ...
fn free_in(dirfd: &Option<dirfd::DirFd>, dir: &Path, name: &str) -> String {
    #[cfg(unix)]
    if let Some(d) = dirfd {
        return free_name_by(|n| d.exists(n), name);
    }
    let _ = dirfd;
    free_name(dir, name)
}

pub struct Files {
    root: Option<Root>,
    stall: Duration,
    /// The node allows files for the connected session.
    allowed: Arc<AtomicBool>,
    /// ...and print jobs.
    print_allowed: Arc<AtomicBool>,
    window: Arc<AtomicU32>,
    chunk: Arc<AtomicU32>,
    max_bytes: u64,
    uploads: HashMap<u32, Upload>,
    sending: Arc<Mutex<HashMap<u32, Arc<Sending>>>>,
    /// Print jobs sent, by transfer id: removed from the spool when done.
    printing: Arc<Mutex<HashMap<u32, PathBuf>>>,
    spool: Option<PathBuf>,
    poll: Duration,
    watcher: bool,
    next_guest_id: Arc<AtomicU32>,
}

/// The part-file name of one incoming upload: `.<id>-<counter>.<random>.hxpart`.
fn incoming_part_leaf(id: &str) -> std::io::Result<String> {
    Ok(part_name(&format!(
        "{id}-{}",
        horcrux_private_tmp::token()?
    )))
}

fn part_name(name: &str) -> String {
    format!(".{name}.hxpart")
}

/// A name another domain can have: what the host's domain records allow (lower-case letters, digits, `-`).
fn domain_slug(s: &str) -> bool {
    let b = s.as_bytes();
    !b.is_empty()
        && b.len() <= 31
        && b[0].is_ascii_alphanumeric()
        && b.iter()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'-')
}

/// Directory handles for the Incoming folder (Unix). The agent runs as root and the folder belongs to the user, who can
/// rename and replace anything inside their home at any moment. A path that is checked and then used again can be swapped
/// in between (a parent folder replaced by a link to `/etc`): so each folder is opened with `openat(O_NOFOLLOW)` from the
/// one before, its owner and mode are read from the OPEN handle, and the part file, the final name and the owner are
/// set relative to that handle. A swap after the open changes nothing about where the bytes go.
#[cfg(unix)]
mod dirfd {
    use std::ffi::CString;
    use std::fs::File;
    use std::io;
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::path::Path;

    pub struct DirFd(OwnedFd);

    fn c(name: &str) -> io::Result<CString> {
        CString::new(name).map_err(|_| io::Error::other("name with a NUL"))
    }
    fn cvt(r: libc::c_int) -> io::Result<libc::c_int> {
        if r < 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(r)
        }
    }

    impl DirFd {
        /// The file root itself (a canonical path the agent chose, not something the user names).
        pub fn open_root(p: &Path) -> io::Result<DirFd> {
            use std::os::unix::ffi::OsStrExt;
            let p = CString::new(p.as_os_str().as_bytes())
                .map_err(|_| io::Error::other("path with a NUL"))?;
            let fd = cvt(unsafe {
                libc::open(
                    p.as_ptr(),
                    libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                )
            })?;
            Ok(DirFd(unsafe { OwnedFd::from_raw_fd(fd) }))
        }

        /// The file root, opened by walking from `/` one folder at a time with `openat(O_NOFOLLOW)`. Every folder on the
        /// way is judged on its OPEN handle: it must belong to root or to the owner of the tree, and nobody else may be
        /// able to write in it (group or other write bits, a sticky `/tmp`-like folder included). Otherwise another user could
        /// rename a folder on the path and lead the root agent somewhere else. `base` is a canonical path.
        pub fn open_root_checked(base: &Path, owner: Option<(u32, u32)>) -> Result<DirFd, String> {
            Self::walk(Path::new("/"), base, owner)
        }

        /// The walk from `start` (always `/`; a test starts lower down) to `base`. `start` itself is judged only when it is `/`.
        pub fn walk(start: &Path, base: &Path, owner: Option<(u32, u32)>) -> Result<DirFd, String> {
            use std::path::Component;
            let mut cur = Self::open_root(start).map_err(|e| e.to_string())?;
            let mut at = start.to_path_buf();
            if start == Path::new("/") {
                cur.judge(&at, owner)?;
            }
            let rest = base
                .strip_prefix(start)
                .map_err(|_| "the folder is not under its start".to_string())?;
            for part in rest.components() {
                let Component::Normal(n) = part else { continue };
                let name = n.to_str().ok_or("the folder path is not text")?;
                at.push(name);
                let cn = c(name).map_err(|e| e.to_string())?;
                let fd = cur.open_child(&cn).map_err(|e| {
                    format!(
                        "files_root {}: cannot open {} without following links ({e})",
                        base.display(),
                        at.display()
                    )
                })?;
                cur = DirFd(fd);
                cur.judge(&at, owner)?;
            }
            Ok(cur)
        }

        fn judge(&self, at: &Path, owner: Option<(u32, u32)>) -> Result<(), String> {
            let mut st: libc::stat = unsafe { std::mem::zeroed() };
            cvt(unsafe { libc::fstat(self.0.as_raw_fd(), &mut st) }).map_err(|e| e.to_string())?;
            if st.st_uid != 0 && Some(st.st_uid) != owner.map(|o| o.0) {
                return Err(format!(
                    "the file folder is refused: {} belongs to user {}, not to root or the owner of the folder. Choose a folder whose whole path only root and its owner can change",
                    at.display(),
                    st.st_uid
                ));
            }
            if st.st_mode & 0o022 != 0 {
                let sticky = if st.st_mode & 0o1000 != 0 {
                    " (sticky, like /tmp)"
                } else {
                    ""
                };
                return Err(format!(
                    "the file folder is refused: {} can be written by other users{sticky}. Choose a folder whose whole path only root and its owner can change, for example a folder in the user's home",
                    at.display()
                ));
            }
            Ok(())
        }

        fn open_child(&self, name: &CString) -> io::Result<OwnedFd> {
            let fd = cvt(unsafe {
                libc::openat(
                    self.0.as_raw_fd(),
                    name.as_ptr(),
                    libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                )
            })?;
            Ok(unsafe { OwnedFd::from_raw_fd(fd) })
        }

        /// The sub folder `name`, made (mode 0700, given to `owner`) when it does not exist. Never through a link. An
        /// existing or new folder must belong to `owner` and be closed to group and others, judged on the open handle.
        pub fn child(&self, name: &str, owner: Option<(u32, u32)>) -> Result<DirFd, String> {
            let cn = c(name).map_err(|e| e.to_string())?;
            let fd = match self.open_child(&cn) {
                Ok(fd) => fd,
                Err(e) if e.raw_os_error() == Some(libc::ENOENT) => {
                    cvt(unsafe { libc::mkdirat(self.0.as_raw_fd(), cn.as_ptr(), 0o700) })
                        .map_err(|e| e.to_string())?;
                    let fd = self
                        .open_child(&cn)
                        .map_err(|_| format!("{name} was replaced while it was made"))?;
                    if let Some((u, g)) = owner {
                        cvt(unsafe { libc::fchown(fd.as_raw_fd(), u, g) })
                            .map_err(|e| e.to_string())?;
                    }
                    fd
                }
                // O_NOFOLLOW on a link, or O_DIRECTORY on a file
                Err(e) if matches!(e.raw_os_error(), Some(libc::ELOOP) | Some(libc::ENOTDIR)) => {
                    return Err(format!("{name} exists and is not a folder"))
                }
                Err(e) => return Err(e.to_string()),
            };
            let mut st: libc::stat = unsafe { std::mem::zeroed() };
            cvt(unsafe { libc::fstat(fd.as_raw_fd(), &mut st) }).map_err(|e| e.to_string())?;
            if let Some((u, _)) = owner {
                if st.st_uid != u || st.st_mode & 0o022 != 0 {
                    return Err(format!("{name} exists but is not private to the user"));
                }
            }
            Ok(DirFd(fd))
        }

        /// A new file, mode 0600, that must not exist yet and is not opened through a link.
        pub fn create_new(&self, name: &str) -> io::Result<File> {
            let cn = c(name)?;
            let fd = cvt(unsafe {
                libc::openat(
                    self.0.as_raw_fd(),
                    cn.as_ptr(),
                    libc::O_WRONLY
                        | libc::O_CREAT
                        | libc::O_EXCL
                        | libc::O_NOFOLLOW
                        | libc::O_CLOEXEC,
                    0o600 as libc::c_uint,
                )
            })?;
            Ok(unsafe { File::from_raw_fd(fd) })
        }

        /// Is there an entry of this name (a link counts, not what it points to)?
        pub fn exists(&self, name: &str) -> bool {
            let Ok(cn) = c(name) else { return true };
            let mut st: libc::stat = unsafe { std::mem::zeroed() };
            unsafe {
                libc::fstatat(
                    self.0.as_raw_fd(),
                    cn.as_ptr(),
                    &mut st,
                    libc::AT_SYMLINK_NOFOLLOW,
                ) == 0
            }
        }

        /// A second name for `from`; fails when `to` exists. A link `from` is linked as it is, not followed.
        pub fn link(&self, from: &str, to: &str) -> io::Result<()> {
            let (f, t) = (c(from)?, c(to)?);
            cvt(unsafe {
                libc::linkat(
                    self.0.as_raw_fd(),
                    f.as_ptr(),
                    self.0.as_raw_fd(),
                    t.as_ptr(),
                    0,
                )
            })
            .map(|_| ())
        }

        /// Rename without replacing: fails when `to` exists (RENAME_NOREPLACE is not everywhere, so check, then rename; the
        /// folder is private to the user and the agent, and `link` is the way that really never replaces).
        pub fn rename(&self, from: &str, to: &str) -> io::Result<()> {
            if self.exists(to) {
                return Err(io::Error::from(io::ErrorKind::AlreadyExists));
            }
            let (f, t) = (c(from)?, c(to)?);
            cvt(unsafe {
                libc::renameat(
                    self.0.as_raw_fd(),
                    f.as_ptr(),
                    self.0.as_raw_fd(),
                    t.as_ptr(),
                )
            })
            .map(|_| ())
        }

        pub fn unlink(&self, name: &str) {
            if let Ok(n) = c(name) {
                unsafe { libc::unlinkat(self.0.as_raw_fd(), n.as_ptr(), 0) };
            }
        }

        /// Hand an OPEN file to the user (by its handle: no name that could be swapped for a link is involved).
        pub fn chown_file(f: &File, owner: Option<(u32, u32)>) -> io::Result<()> {
            match owner {
                Some((u, g)) => cvt(unsafe { libc::fchown(f.as_raw_fd(), u, g) }).map(|_| ()),
                None => Ok(()),
            }
        }
    }
}

#[cfg(not(unix))]
mod dirfd {
    /// Windows has no equivalent used here: the path-based code below stays.
    pub struct DirFd;
}

/// The root folder as an open handle; the whole path is judged (see `DirFd::open_root_checked`). Tests work in `/tmp`
/// (writable by all), so they skip the judgement unless they ask for it.
#[cfg(unix)]
fn open_root_of(base: &Path, owner: Option<(u32, u32)>) -> Result<dirfd::DirFd, String> {
    #[cfg(test)]
    if !STRICT_ROOT.with(|s| s.get()) {
        return dirfd::DirFd::open_root(base).map_err(|e| e.to_string());
    }
    dirfd::DirFd::open_root_checked(base, owner)
}

/// Refuse a file root whose path another user could change (checked when the root is chosen and again before each use).
#[cfg(unix)]
pub fn check_root(root: &Root) -> Result<(), String> {
    let base = root
        .dir
        .canonicalize()
        .map_err(|e| format!("files_root {}: {e}", root.dir.display()))?;
    open_root_of(&base, root.owner).map(|_| ())
}

#[cfg(test)]
thread_local! {
    static STRICT_ROOT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// The fixed folder for files that another domain was allowed to send: `<file root>/Incoming/<source domain>/`. Made on first use
/// (mode 0700, owned like the file root); an existing entry of that name must be a real directory, never a link, owned by the
/// user and closed to others. Returns the folder as an OPEN handle (Unix) and its path (for the answer only).
fn open_incoming(root: &Root, source: &str) -> Result<(Option<dirfd::DirFd>, PathBuf), String> {
    if !domain_slug(source) {
        return Err("the sending domain's name is not valid".into());
    }
    let base = root.dir.canonicalize().map_err(|e| e.to_string())?;
    let path = base.join("Incoming").join(source);
    #[cfg(unix)]
    {
        let r = open_root_of(&base, root.owner)?;
        let d = r.child("Incoming", root.owner)?.child(source, root.owner)?;
        Ok((Some(d), path))
    }
    #[cfg(not(unix))]
    {
        let mut p = base;
        for part in ["Incoming", source] {
            p.push(part);
            match std::fs::symlink_metadata(&p) {
                Ok(m) if m.file_type().is_dir() => {}
                Ok(_) => return Err(format!("{part} exists and is not a folder")),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    std::fs::create_dir(&p).map_err(|e| e.to_string())?;
                }
                Err(e) => return Err(e.to_string()),
            }
        }
        Ok((None, path))
    }
}

/// The path of the folder, made as above (tests and callers that only need the path).
#[cfg(test)]
fn incoming_dir(root: &Root, source: &str) -> Result<PathBuf, String> {
    open_incoming(root, source).map(|(_, p)| p)
}

/// A new file only the owner can read or write, never executable (the Unix agent uses `DirFd::create_new` for the same).
#[cfg(not(unix))]
fn create_private(p: &Path) -> std::io::Result<File> {
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.mode(0o600);
    }
    o.open(p)
}

/// `name`, else `name (1).ext`, `name (2).ext`, ... whichever does not
/// exist in `dir`.
pub fn free_name(dir: &Path, name: &str) -> String {
    free_name_by(|n| dir.join(n).exists(), name)
}

/// `free_name` for any way of asking whether a name is taken.
fn free_name_by(taken: impl Fn(&str) -> bool, name: &str) -> String {
    if !taken(name) {
        return name.to_string();
    }
    let (stem, ext) = match name.rfind('.') {
        Some(i) if i > 0 => (&name[..i], &name[i..]),
        _ => (name, ""),
    };
    (1..)
        .map(|n| format!("{stem} ({n}){ext}"))
        .find(|c| !taken(c))
        .unwrap_or_else(|| name.to_string())
}

/// Resolve a request path under the root; `None` when it is not a safe
/// relative path or leads outside the root.
pub fn resolve(root: &Path, rel: &str) -> Option<PathBuf> {
    if !proto::safe_rel_path(rel) {
        return None;
    }
    let base = root.canonicalize().ok()?;
    let mut p = base.clone();
    for part in rel.split('/').filter(|s| !s.is_empty()) {
        p.push(part);
    }
    let real = p.canonicalize().ok()?;
    real.starts_with(&base).then_some(real)
}

fn mtime(m: &std::fs::Metadata) -> i64 {
    m.modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// The entries of a directory: folders first, then by name (case
/// insensitive); part files of running uploads are not shown.
pub fn list_dir(dir: &Path) -> Result<Vec<FileEntry>, String> {
    let mut v: Vec<FileEntry> = std::fs::read_dir(dir)
        .map_err(|e| e.to_string())?
        .filter_map(Result::ok)
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            if name.ends_with(".hxpart") {
                return None;
            }
            // follows links: a link to a folder lists as a folder
            let m = std::fs::metadata(e.path()).ok()?;
            Some(FileEntry {
                name,
                dir: m.is_dir(),
                size: if m.is_dir() { 0 } else { m.len() },
                mtime: mtime(&m),
            })
        })
        .collect();
    v.sort_by(|a, b| {
        b.dir
            .cmp(&a.dir)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    Ok(v)
}

#[cfg(unix)]
fn give(path: &Path, owner: Option<(u32, u32)>) {
    if let Some((u, g)) = owner {
        // never through a link: a path swapped for a symlink since it was made must not hand somebody else's file over
        let _ = std::os::unix::fs::lchown(path, Some(u), Some(g));
    }
}
#[cfg(not(unix))]
fn give(_: &Path, _: Option<(u32, u32)>) {}

impl Files {
    pub fn new(root: Option<Root>, spool: Option<PathBuf>, stall_ms: u64, poll_ms: u64) -> Self {
        Self {
            root,
            stall: Duration::from_millis(stall_ms),
            allowed: Arc::new(AtomicBool::new(false)),
            print_allowed: Arc::new(AtomicBool::new(false)),
            window: Arc::new(AtomicU32::new(1 << 20)),
            chunk: Arc::new(AtomicU32::new(32 << 10)),
            max_bytes: 0,
            uploads: HashMap::new(),
            sending: Arc::new(Mutex::new(HashMap::new())),
            printing: Arc::new(Mutex::new(HashMap::new())),
            spool,
            poll: Duration::from_millis(poll_ms),
            watcher: false,
            next_guest_id: Arc::new(AtomicU32::new(GUEST_ID_BASE)),
        }
    }

    pub fn has_root(&self) -> bool {
        self.root.is_some()
    }

    /// The root can change between viewers (a user logged in since).
    pub fn set_root(&mut self, root: Option<Root>) {
        self.root = root;
    }

    /// The printer can appear later (CUPS started after the agent).
    pub fn set_spool(&mut self, spool: Option<PathBuf>) {
        if spool.is_some() {
            self.spool = spool;
        }
    }

    pub fn has_spool(&self) -> bool {
        self.spool.is_some()
    }

    /// A node (re)connected: what it allows now. Transfers of the previous
    /// connection are over (their peer is gone).
    pub fn host_hello(&mut self, h: &HostHello, out: &Out) {
        self.reset();
        self.allowed.store(h.files, Ordering::Relaxed);
        if h.file_window > 0 {
            self.window.store(h.file_window, Ordering::Relaxed);
        }
        if h.file_chunk > 0 {
            self.chunk
                .store(h.file_chunk.clamp(1024, 1 << 20), Ordering::Relaxed);
        }
        self.max_bytes = h.file_max_bytes;
        self.print_allowed
            .store(h.files && h.print, Ordering::Relaxed);
        if h.files && h.print && !self.watcher {
            if let Some(dir) = self.spool.clone() {
                self.watcher = true;
                self.watch_spool(dir, out.clone());
            }
        }
    }

    /// The node went away: drop partial uploads, stop senders.
    pub fn reset(&mut self) {
        self.allowed.store(false, Ordering::Relaxed);
        self.print_allowed.store(false, Ordering::Relaxed);
        for (_, u) in self.uploads.drain() {
            drop(u.file);
            remove_part(&u.dirfd, &u.part);
        }
        if let Ok(mut m) = self.sending.lock() {
            for (_, s) in m.drain() {
                s.cancel.store(true, Ordering::Relaxed);
                s.cv.notify_all();
            }
        }
        if let Ok(mut p) = self.printing.lock() {
            p.clear();
        }
    }

    fn refuse(out: &Out, id: u32, why: impl Into<String>) {
        let _ = out.send(Msg::FileStatus(FileStatus {
            id,
            error: Some(why.into()),
            ..Default::default()
        }));
    }

    /// Handle one file message from the node. Returns false for messages
    /// that are not file messages.
    pub fn handle(&mut self, m: Msg, out: &Out) -> bool {
        let allowed = self.allowed.load(Ordering::Relaxed);
        match m {
            Msg::FileList(FileList { req, path }) => {
                let r = match (&self.root, allowed) {
                    (_, false) => Err("file transfer is not allowed in this session".to_string()),
                    (None, _) => Err("this guest has no file folder".to_string()),
                    (Some(root), true) => match resolve(&root.dir, &path) {
                        None => Err("no such folder".to_string()),
                        Some(d) => list_dir(&d).map(|e| (root.dir.display().to_string(), e)),
                    },
                };
                let l = match r {
                    Ok((root, entries)) => FileListing {
                        req,
                        path,
                        root,
                        entries,
                        error: None,
                    },
                    Err(e) => FileListing {
                        req,
                        path,
                        error: Some(e),
                        ..Default::default()
                    },
                };
                let _ = out.send(Msg::FileListing(l));
            }
            Msg::FileOpen(o) => self.open_upload(o, allowed, out),
            Msg::FileData(d) => {
                let Some(u) = self.uploads.get_mut(&d.id) else {
                    return true;
                };
                let end = u.got + d.data.len() as u64;
                let err = if d.offset != u.got {
                    Some(format!("data at {} but {} expected", d.offset, u.got))
                } else if end > u.size {
                    Some("more data than the announced size".into())
                } else {
                    u.file.write_all(&d.data).err().map(|e| e.to_string())
                };
                if let Some(e) = err {
                    let u = self.uploads.remove(&d.id).unwrap();
                    drop(u.file);
                    remove_part(&u.dirfd, &u.part);
                    Self::refuse(out, d.id, e);
                    return true;
                }
                u.got = end;
                if u.got == u.size {
                    let u = self.uploads.remove(&d.id).unwrap();
                    self.finish_upload(d.id, u, out);
                } else {
                    let _ = out.send(Msg::FileStatus(FileStatus {
                        id: d.id,
                        bytes: u.got,
                        ..Default::default()
                    }));
                }
            }
            Msg::FileGet(FileGet { id, path }) => self.start_download(id, &path, allowed, out),
            Msg::FileStatus(st) => {
                let s = self
                    .sending
                    .lock()
                    .ok()
                    .and_then(|m| m.get(&st.id).cloned());
                if let Some(s) = s {
                    if let Ok(mut a) = s.acked.lock() {
                        a.0 = a.0.max(st.bytes);
                        a.1 |= st.done;
                        if st.error.is_some() {
                            a.2 = st.error.clone();
                        }
                    }
                    s.cv.notify_all();
                }
            }
            Msg::FileCancel(id) => {
                if let Some(u) = self.uploads.remove(&id) {
                    drop(u.file);
                    remove_part(&u.dirfd, &u.part);
                }
                let s = self.sending.lock().ok().and_then(|mut m| m.remove(&id));
                if let Some(s) = s {
                    s.cancel.store(true, Ordering::Relaxed);
                    s.cv.notify_all();
                }
            }
            _ => return false,
        }
        true
    }

    fn open_upload(&mut self, o: FileOpen, allowed: bool, out: &Out) {
        if !allowed {
            return Self::refuse(out, o.id, "file transfer is not allowed in this session");
        }
        let Some(root) = self.root.clone() else {
            return Self::refuse(out, o.id, "this guest has no file folder");
        };
        if o.id >= GUEST_ID_BASE || self.uploads.contains_key(&o.id) {
            return Self::refuse(out, o.id, "bad transfer id");
        }
        if !proto::safe_file_name(&o.name) {
            return Self::refuse(out, o.id, "this file name cannot be used here");
        }
        if self.max_bytes > 0 && o.size > self.max_bytes {
            return Self::refuse(out, o.id, "the file is larger than the node allows");
        }
        let incoming = o.kind == "incoming";
        let (dirfd, dir) = if incoming {
            match open_incoming(&root, &o.path) {
                Ok(d) => d,
                Err(e) => return Self::refuse(out, o.id, e),
            }
        } else {
            match resolve(&root.dir, &o.path).filter(|d| d.is_dir()) {
                Some(d) => (None, d),
                None => return Self::refuse(out, o.id, "no such folder"),
            }
        };
        // a short name of ours (a long file name plus the suffix would not fit in a file name, and a name made of the sender's
        // text has no business on disk before the file is complete)
        let part_leaf = if incoming {
            // unique per attempt (counter + random, never the clock): a part file left behind by a crash must not block the
            // next upload from this domain, and two uploads can never meet on one name
            match incoming_part_leaf(&o.id.to_string()) {
                Ok(l) => l,
                Err(e) => {
                    return Self::refuse(out, o.id, format!("no unique name for the upload: {e}"))
                }
            }
        } else {
            part_name(&format!("{}-{}", o.id, o.name))
        };
        let part = dir.join(&part_leaf);
        #[cfg(unix)]
        let created = match (&dirfd, incoming) {
            // given to the user through the open handle right away: the final link needs no chown by name
            (Some(d), _) => d.create_new(&part_leaf).and_then(|f| {
                if let Err(e) = dirfd::DirFd::chown_file(&f, root.owner) {
                    d.unlink(&part_leaf);
                    return Err(e);
                }
                Ok(f)
            }),
            (None, true) => Err(std::io::Error::other("no folder handle")),
            (None, false) => File::create(&part),
        };
        #[cfg(not(unix))]
        let created = if incoming {
            create_private(&part)
        } else {
            File::create(&part)
        };
        let file = match created {
            Ok(f) => f,
            Err(e) => return Self::refuse(out, o.id, e.to_string()),
        };
        let u = Upload {
            file,
            part,
            dirfd,
            dir,
            name: o.name,
            size: o.size,
            got: 0,
        };
        if o.size == 0 {
            self.finish_upload(o.id, u, out);
        } else {
            self.uploads.insert(o.id, u);
            let _ = out.send(Msg::FileStatus(FileStatus {
                id: o.id,
                ..Default::default()
            }));
        }
    }

    fn finish_upload(&mut self, id: u32, mut u: Upload, out: &Out) {
        let r = u.file.flush().and_then(|_| u.file.sync_all());
        drop(u.file);
        let mut name = free_in(&u.dirfd, &u.dir, &u.name);
        let mut dst = u.dir.join(&name);
        let part_leaf = u
            .part
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("")
            .to_string();
        // never over a file that showed up since the name was looked at: link (fails when the name exists), then drop the part
        let mut r = r;
        let mut placed = false;
        if r.is_ok() {
            for _ in 0..32 {
                #[cfg(unix)]
                let linked = match &u.dirfd {
                    Some(d) => d.link(&part_leaf, &name),
                    None => std::fs::hard_link(&u.part, &dst),
                };
                #[cfg(not(unix))]
                let linked = std::fs::hard_link(&u.part, &dst);
                match linked {
                    Ok(()) => {
                        remove_part(&u.dirfd, &u.part);
                        placed = true;
                        break;
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                        name = free_in(&u.dirfd, &u.dir, &u.name);
                        dst = u.dir.join(&name);
                    }
                    // a file system without hard links: the plain rename
                    Err(_) => {
                        #[cfg(unix)]
                        {
                            r = match &u.dirfd {
                                Some(d) => d.rename(&part_leaf, &name),
                                None => std::fs::rename(&u.part, &dst),
                            };
                        }
                        #[cfg(not(unix))]
                        {
                            r = std::fs::rename(&u.part, &dst);
                        }
                        placed = true;
                        break;
                    }
                }
            }
            if r.is_ok() && !placed {
                r = Err(std::io::Error::other("no free file name"));
            }
        }
        if let Err(e) = r {
            remove_part(&u.dirfd, &u.part);
            return Self::refuse(out, id, e.to_string());
        }
        let owner = self.root.as_ref().and_then(|r| r.owner);
        // an Incoming file was given to the user while it was a part file (by handle); the other kind is given by name, as before
        if u.dirfd.is_none() {
            give(&dst, owner);
        }
        let rel = self
            .root
            .as_ref()
            .and_then(|r| r.dir.canonicalize().ok())
            .and_then(|r| dst.strip_prefix(r).ok().map(|p| p.to_path_buf()))
            .map(|p| {
                p.components()
                    .map(|c| c.as_os_str().to_string_lossy().into_owned())
                    .collect::<Vec<_>>()
                    .join("/")
            })
            .unwrap_or(name);
        let _ = out.send(Msg::FileStatus(FileStatus {
            id,
            bytes: u.size,
            done: true,
            error: None,
            path: Some(rel),
        }));
    }

    fn start_download(&mut self, id: u32, path: &str, allowed: bool, out: &Out) {
        if !allowed {
            return Self::refuse(out, id, "file transfer is not allowed in this session");
        }
        let Some(root) = &self.root else {
            return Self::refuse(out, id, "this guest has no file folder");
        };
        if id >= GUEST_ID_BASE {
            return Self::refuse(out, id, "bad transfer id");
        }
        let Some(p) = resolve(&root.dir, path).filter(|p| p.is_file()) else {
            return Self::refuse(out, id, "no such file");
        };
        let name = p
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        self.send_file(id, "file", p, name, String::new(), out.clone(), None);
    }

    /// Send a file to the node on its own thread, inside the window.
    #[allow(clippy::too_many_arguments)]
    fn send_file(
        &self,
        id: u32,
        kind: &str,
        path: PathBuf,
        name: String,
        mime: String,
        out: Out,
        on_done: Option<Box<dyn FnOnce(bool) + Send>>,
    ) {
        let st = Arc::new(Sending {
            acked: Mutex::new((0, false, None)),
            cv: Condvar::new(),
            cancel: AtomicBool::new(false),
        });
        if let Ok(mut m) = self.sending.lock() {
            m.insert(id, st.clone());
        }
        let sending = self.sending.clone();
        let (window, chunk, stall) = (self.window.clone(), self.chunk.clone(), self.stall);
        let max = self.max_bytes;
        let kind = kind.to_string();
        std::thread::spawn(move || {
            let r = send_loop(
                id, &kind, &path, &name, &mime, &out, &st, &window, &chunk, stall, max,
            );
            if let Ok(mut m) = sending.lock() {
                m.remove(&id);
            }
            if let Err(e) = &r {
                if !st.cancel.load(Ordering::Relaxed) {
                    Files::refuse(&out, id, e.clone());
                }
            }
            if let Some(f) = on_done {
                f(r.is_ok());
            }
        });
    }

    /// Finished jobs in the spool (`*.pdf` / `*.ps`, renamed there by the
    /// backend when complete) go to the client one at a time; a job is
    /// removed once the client has it all.
    fn watch_spool(&self, dir: PathBuf, out: Out) {
        let allowed = self.print_allowed.clone();
        let printing = self.printing.clone();
        let next = self.next_guest_id.clone();
        let poll = self.poll;
        let me = Files {
            root: None,
            stall: self.stall,
            allowed: self.allowed.clone(),
            print_allowed: self.print_allowed.clone(),
            window: self.window.clone(),
            chunk: self.chunk.clone(),
            max_bytes: 0,
            uploads: HashMap::new(),
            sending: self.sending.clone(),
            printing: self.printing.clone(),
            spool: None,
            poll,
            watcher: true,
            next_guest_id: self.next_guest_id.clone(),
        };
        std::thread::spawn(move || loop {
            std::thread::sleep(poll);
            if !allowed.load(Ordering::Relaxed) {
                continue;
            }
            let busy = printing.lock().map(|p| !p.is_empty()).unwrap_or(true);
            if busy {
                continue;
            }
            #[cfg(windows)]
            crate::windows::print::claim(&dir);
            let Some(job) = next_job(&dir) else { continue };
            let id = next.fetch_add(1, Ordering::Relaxed).max(GUEST_ID_BASE);
            let mime = match job.extension().and_then(|e| e.to_str()) {
                Some("pdf") => "application/pdf",
                Some("ps") => "application/postscript",
                _ => "application/octet-stream",
            }
            .to_string();
            let name = job
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| "print.pdf".into());
            if let Ok(mut p) = printing.lock() {
                p.insert(id, job.clone());
            }
            let pr = printing.clone();
            let jp = job.clone();
            me.send_file(
                id,
                "print",
                job,
                name,
                mime,
                out.clone(),
                Some(Box::new(move |ok| {
                    if ok {
                        let _ = std::fs::remove_file(&jp);
                    }
                    if let Ok(mut p) = pr.lock() {
                        p.remove(&id);
                    }
                })),
            );
        });
    }
}

/// The oldest finished job in the spool.
pub fn next_job(dir: &Path) -> Option<PathBuf> {
    std::fs::read_dir(dir)
        .ok()?
        .filter_map(Result::ok)
        .filter(|e| {
            let n = e.file_name().to_string_lossy().into_owned();
            // job.pdf: the Windows printer's port file, still being
            // written until the agent claims it under a name of its own
            !n.starts_with('.') && n != "job.pdf" && (n.ends_with(".pdf") || n.ends_with(".ps"))
        })
        .filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path())))
        .min()
        .map(|(_, p)| p)
}

#[allow(clippy::too_many_arguments)]
fn send_loop(
    id: u32,
    kind: &str,
    path: &Path,
    name: &str,
    mime: &str,
    out: &Out,
    st: &Sending,
    window: &AtomicU32,
    chunk: &AtomicU32,
    stall: Duration,
    max: u64,
) -> Result<(), String> {
    let mut f = File::open(path).map_err(|e| e.to_string())?;
    let size = f.metadata().map_err(|e| e.to_string())?.len();
    if max > 0 && size > max {
        return Err("the file is larger than the node allows".into());
    }
    out.send(Msg::FileOpen(FileOpen {
        id,
        kind: kind.into(),
        path: String::new(),
        name: name.into(),
        size,
        mime: mime.into(),
    }))
    .map_err(|_| "port closed".to_string())?;
    let mut off = 0u64;
    let mut buf = vec![0u8; chunk.load(Ordering::Relaxed) as usize];
    loop {
        // wait for room in the window (or the end)
        let mut last = Instant::now();
        let mut seen = 0u64;
        loop {
            if st.cancel.load(Ordering::Relaxed) {
                return Err("cancelled".into());
            }
            let a = st.acked.lock().map_err(|_| "lock")?;
            if let Some(e) = &a.2 {
                return Err(e.clone());
            }
            if a.1 && off >= size {
                return Ok(());
            }
            if a.0 != seen {
                seen = a.0;
                last = Instant::now();
            }
            let room = off < size && off - a.0.min(off) < window.load(Ordering::Relaxed) as u64;
            if room {
                break;
            }
            if last.elapsed() > stall {
                return Err("the receiver stopped answering".into());
            }
            let _ = st.cv.wait_timeout(a, Duration::from_millis(200));
        }
        let n = f.read(&mut buf).map_err(|e| e.to_string())?;
        if n == 0 {
            return Err("the file got shorter while it was sent".into());
        }
        let n = n.min((size - off) as usize);
        out.send(Msg::FileData(proto::FileData {
            id,
            offset: off,
            data: buf[..n].to_vec(),
        }))
        .map_err(|_| "port closed".to_string())?;
        off += n as u64;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    fn tmp(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("hxgt-files-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn hh(files: bool) -> HostHello {
        HostHello {
            files,
            print: files,
            file_window: 64 << 10,
            file_chunk: 16 << 10,
            ..Default::default()
        }
    }

    #[test]
    fn names_never_overwrite() {
        let d = tmp("names");
        assert_eq!(free_name(&d, "a.txt"), "a.txt");
        std::fs::write(d.join("a.txt"), "x").unwrap();
        std::fs::write(d.join("a (1).txt"), "x").unwrap();
        assert_eq!(free_name(&d, "a.txt"), "a (2).txt");
        std::fs::write(d.join("noext"), "x").unwrap();
        assert_eq!(free_name(&d, "noext"), "noext (1)");
        std::fs::write(d.join(".bashrc"), "x").unwrap();
        assert_eq!(free_name(&d, ".bashrc"), ".bashrc (1)");
        let _ = std::fs::remove_dir_all(d);
    }

    #[cfg(unix)]
    #[test]
    fn paths_stay_under_the_root() {
        let d = tmp("resolve");
        let root = d.join("home");
        std::fs::create_dir_all(root.join("Docs")).unwrap();
        std::fs::create_dir_all(d.join("secret")).unwrap();
        std::os::unix::fs::symlink(d.join("secret"), root.join("out")).unwrap();
        std::os::unix::fs::symlink(root.join("Docs"), root.join("in")).unwrap();
        assert!(resolve(&root, "Docs").is_some());
        assert!(resolve(&root, "").is_some());
        assert!(
            resolve(&root, "in").is_some(),
            "a link inside the root is fine"
        );
        assert!(
            resolve(&root, "out").is_none(),
            "a link out of the root is refused"
        );
        assert!(resolve(&root, "../secret").is_none());
        assert!(resolve(&root, "/etc").is_none());
        assert!(resolve(&root, "missing").is_none());
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn upload_list_download_and_refusals() {
        let d = tmp("flow");
        std::fs::create_dir_all(d.join("Downloads")).unwrap();
        let (tx, rx) = mpsc::sync_channel::<Msg>(1024);
        let mut f = Files::new(
            Some(Root {
                dir: d.clone(),
                owner: None,
            }),
            None,
            2000,
            100,
        );
        // not allowed before the node says so
        f.handle(
            Msg::FileList(FileList {
                req: 1,
                path: String::new(),
            }),
            &tx,
        );
        match rx.recv().unwrap() {
            Msg::FileListing(l) => assert!(l.error.is_some()),
            m => panic!("{m:?}"),
        }
        f.host_hello(&hh(true), &tx);
        // upload 40000 bytes in three pieces
        let data: Vec<u8> = (0..40000u32).map(|i| (i % 251) as u8).collect();
        f.handle(
            Msg::FileOpen(FileOpen {
                id: 5,
                kind: "file".into(),
                path: "Downloads".into(),
                name: "a b.bin".into(),
                size: data.len() as u64,
                ..Default::default()
            }),
            &tx,
        );
        assert!(matches!(
            rx.recv().unwrap(),
            Msg::FileStatus(FileStatus {
                id: 5,
                bytes: 0,
                done: false,
                error: None,
                ..
            })
        ));
        let mut off = 0;
        for c in data.chunks(16384) {
            f.handle(
                Msg::FileData(proto::FileData {
                    id: 5,
                    offset: off,
                    data: c.to_vec(),
                }),
                &tx,
            );
            off += c.len() as u64;
        }
        let mut last = None;
        while let Ok(m) = rx.try_recv() {
            last = Some(m);
        }
        match last.unwrap() {
            Msg::FileStatus(s) => {
                assert!(s.done && s.error.is_none(), "{s:?}");
                assert_eq!(s.path.as_deref(), Some("Downloads/a b.bin"));
            }
            m => panic!("{m:?}"),
        }
        assert_eq!(std::fs::read(d.join("Downloads/a b.bin")).unwrap(), data);
        // list shows it (no part files)
        f.handle(
            Msg::FileList(FileList {
                req: 2,
                path: "Downloads".into(),
            }),
            &tx,
        );
        match rx.recv().unwrap() {
            Msg::FileListing(l) => {
                assert_eq!(l.req, 2);
                assert_eq!(l.entries.len(), 1);
                assert_eq!(l.entries[0].size, 40000);
            }
            m => panic!("{m:?}"),
        }
        // refusals: escape, bad name, wrong offset
        for (path, name) in [("..", "x"), ("Downloads", "../x"), ("Downloads", "a:b")] {
            f.handle(
                Msg::FileOpen(FileOpen {
                    id: 6,
                    path: path.into(),
                    name: name.into(),
                    size: 3,
                    ..Default::default()
                }),
                &tx,
            );
            assert!(matches!(
                rx.recv().unwrap(),
                Msg::FileStatus(FileStatus {
                    id: 6,
                    error: Some(_),
                    ..
                })
            ));
        }
        f.handle(
            Msg::FileOpen(FileOpen {
                id: 7,
                path: "Downloads".into(),
                name: "z".into(),
                size: 3,
                ..Default::default()
            }),
            &tx,
        );
        rx.recv().unwrap();
        f.handle(
            Msg::FileData(proto::FileData {
                id: 7,
                offset: 1,
                data: vec![1],
            }),
            &tx,
        );
        assert!(matches!(
            rx.recv().unwrap(),
            Msg::FileStatus(FileStatus {
                id: 7,
                error: Some(_),
                ..
            })
        ));
        assert!(!d.join("Downloads/z").exists());
        // download with acknowledgements (window 64 KiB, chunk 16 KiB)
        f.handle(
            Msg::FileGet(FileGet {
                id: 9,
                path: "Downloads/a b.bin".into(),
            }),
            &tx,
        );
        let mut got = Vec::new();
        let t0 = Instant::now();
        while got.len() < data.len() {
            match rx.recv_timeout(Duration::from_secs(5)).unwrap() {
                Msg::FileOpen(o) => assert_eq!((o.id, o.size, o.kind.as_str()), (9, 40000, "file")),
                Msg::FileData(c) => {
                    assert_eq!(c.offset as usize, got.len());
                    got.extend_from_slice(&c.data);
                    f.handle(
                        Msg::FileStatus(FileStatus {
                            id: 9,
                            bytes: got.len() as u64,
                            done: got.len() == data.len(),
                            ..Default::default()
                        }),
                        &tx,
                    );
                }
                m => panic!("{m:?}"),
            }
            assert!(t0.elapsed() < Duration::from_secs(10));
        }
        assert_eq!(got, data);
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn sender_waits_for_the_window() {
        let d = tmp("window");
        std::fs::write(d.join("big"), vec![7u8; 200 << 10]).unwrap();
        let (tx, rx) = mpsc::sync_channel::<Msg>(1024);
        let mut f = Files::new(
            Some(Root {
                dir: d.clone(),
                owner: None,
            }),
            None,
            1000,
            100,
        );
        f.host_hello(&hh(true), &tx);
        f.handle(
            Msg::FileGet(FileGet {
                id: 1,
                path: "big".into(),
            }),
            &tx,
        );
        std::thread::sleep(Duration::from_millis(300));
        let mut bytes = 0;
        let mut err = None;
        while let Ok(m) = rx.try_recv() {
            match m {
                Msg::FileData(c) => bytes += c.data.len(),
                Msg::FileStatus(s) => err = s.error,
                _ => {}
            }
        }
        assert_eq!(
            bytes,
            64 << 10,
            "no more than the window without acknowledgements"
        );
        assert!(err.is_none());
        // no acknowledgement at all: the sender gives up after file_stall_ms
        let m = rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(
            matches!(
                m,
                Msg::FileStatus(FileStatus {
                    id: 1,
                    error: Some(_),
                    ..
                })
            ),
            "{m:?}"
        );
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn print_jobs_go_out_and_leave_the_spool() {
        let d = tmp("spool");
        std::fs::write(d.join(".x.pdf.part"), b"partial").unwrap();
        std::fs::write(d.join("job-1.pdf"), b"%PDF-1.4 test").unwrap();
        let (tx, rx) = mpsc::sync_channel::<Msg>(64);
        let mut f = Files::new(None, Some(d.clone()), 2000, 50);
        f.host_hello(&hh(true), &tx);
        let open = loop {
            if let Msg::FileOpen(o) = rx.recv_timeout(Duration::from_secs(5)).unwrap() {
                break o;
            }
        };
        assert_eq!(open.kind, "print");
        assert_eq!(open.mime, "application/pdf");
        assert!(open.id >= GUEST_ID_BASE);
        let data = match rx.recv_timeout(Duration::from_secs(5)).unwrap() {
            Msg::FileData(c) => c,
            m => panic!("{m:?}"),
        };
        assert_eq!(data.data, b"%PDF-1.4 test");
        f.handle(
            Msg::FileStatus(FileStatus {
                id: open.id,
                bytes: 13,
                done: true,
                ..Default::default()
            }),
            &tx,
        );
        let t0 = Instant::now();
        while d.join("job-1.pdf").exists() && t0.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(
            !d.join("job-1.pdf").exists(),
            "a delivered job leaves the spool"
        );
        assert!(d.join(".x.pdf.part").exists(), "unfinished jobs stay");
        let _ = std::fs::remove_dir_all(d);
    }

    /// A tree of our own: `<tmp>/<tag>/a/b` with the mode of `a` chosen; returns (start, base, owner).
    #[cfg(unix)]
    fn judged_tree(tag: &str, mode_a: u32) -> (PathBuf, PathBuf, Option<(u32, u32)>) {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let start = tmp(tag);
        let base = start.join("a").join("b");
        std::fs::create_dir_all(&base).unwrap();
        std::fs::set_permissions(start.join("a"), std::fs::Permissions::from_mode(mode_a)).unwrap();
        std::fs::set_permissions(&base, std::fs::Permissions::from_mode(0o755)).unwrap();
        let m = std::fs::metadata(&base).unwrap();
        (start, base, Some((m.uid(), m.gid())))
    }

    #[cfg(unix)]
    #[test]
    fn a_files_root_behind_a_folder_others_can_write_is_refused() {
        // group/other writable, and sticky like /tmp: both count as writable by somebody else
        for (mode, word) in [
            (0o775, "can be written"),
            (0o777, "can be written"),
            (0o1777, "sticky"),
        ] {
            let (start, base, owner) = judged_tree(&format!("wr{mode:o}"), mode);
            let e = dirfd::DirFd::walk(&start, &base, owner)
                .err()
                .expect("must be refused");
            assert!(
                e.contains(word) && e.contains("Choose a folder"),
                "{mode:o}: {e}"
            );
            let _ = std::fs::remove_dir_all(&start);
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_files_root_behind_a_link_or_a_foreign_owner_is_refused_and_a_private_path_works() {
        use std::os::unix::fs::symlink;
        let (start, base, owner) = judged_tree("priv", 0o755);
        assert!(dirfd::DirFd::walk(&start, &base, owner).is_ok());
        // a link on the path is never followed
        symlink(start.join("a"), start.join("l")).unwrap();
        let e = dirfd::DirFd::walk(&start, &start.join("l").join("b"), owner)
            .err()
            .expect("link refused");
        assert!(e.contains("without following links"), "{e}");
        // the folders belong to somebody who is neither root nor the owner of the tree
        let me = owner.unwrap().0;
        let other = Some((me.wrapping_add(1).max(1), 0));
        if me != 0 {
            let e = dirfd::DirFd::walk(&start, &base, other)
                .err()
                .expect("foreign owner refused");
            assert!(e.contains("belongs to user"), "{e}");
        }
        let _ = std::fs::remove_dir_all(&start);
    }

    #[cfg(unix)]
    #[test]
    fn the_real_check_judges_the_whole_path_from_slash() {
        // the test folders live in /tmp, which is sticky and writable by all: refused when judged, working when not judged
        use std::os::unix::fs::MetadataExt;
        let home = tmp("strict");
        let me = std::fs::metadata(&home).unwrap();
        let root = Root {
            dir: home.clone(),
            owner: Some((me.uid(), me.gid())),
        };
        assert!(open_incoming(&root, "work").is_ok());
        STRICT_ROOT.with(|s| s.set(true));
        let tmp_is_open = std::fs::metadata(std::env::temp_dir()).unwrap().mode() & 0o022 != 0;
        let r = open_incoming(&root, "work");
        STRICT_ROOT.with(|s| s.set(false));
        if tmp_is_open {
            let e = r
                .err()
                .expect("a root under a writable temp folder is refused");
            assert!(e.contains("can be written by other users"), "{e}");
        }
        let _ = std::fs::remove_dir_all(&home);
    }

    #[cfg(unix)]
    #[test]
    fn incoming_folder_is_private_per_source_and_never_a_link() {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let home = tmp("incoming");
        let me = std::fs::metadata(&home).unwrap();
        let root = Root {
            dir: home.clone(),
            owner: Some((me.uid(), me.gid())),
        };
        let d = incoming_dir(&root, "work").unwrap();
        assert!(d.ends_with("Incoming/work"));
        assert_eq!(
            std::fs::metadata(&d).unwrap().permissions().mode() & 0o777,
            0o700
        );
        assert_eq!(
            incoming_dir(&root, "work").unwrap(),
            d,
            "second use is the same folder"
        );
        for bad in ["../x", "a/b", "", "Work", ".hidden", "a b", &"x".repeat(40)] {
            assert!(incoming_dir(&root, bad).is_err(), "{bad:?}");
        }
        // a link in place of the folder is refused
        std::os::unix::fs::symlink("/tmp", home.join("Incoming").join("evil")).unwrap();
        assert!(incoming_dir(&root, "evil").is_err());
        // a folder that other users can write to is refused
        std::fs::create_dir(home.join("Incoming").join("open")).unwrap();
        std::fs::set_permissions(
            home.join("Incoming").join("open"),
            std::fs::Permissions::from_mode(0o777),
        )
        .unwrap();
        assert!(incoming_dir(&root, "open").is_err());
        // files are created private and never over an existing one
        let f = d.join("a.bin");
        let (fd, _) = open_incoming(&root, "work").unwrap();
        let fd = fd.unwrap();
        drop(fd.create_new("a.bin").unwrap());
        assert_eq!(
            std::fs::metadata(&f).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert!(fd.create_new("a.bin").is_err());
    }

    /// The folder is open: whatever the user does to its parents afterwards (the agent runs as root, the user owns the home)
    /// changes nothing about where the part file is made.
    #[cfg(unix)]
    #[test]
    fn a_parent_swapped_for_a_link_after_the_open_changes_nothing() {
        use std::os::unix::fs::MetadataExt;
        let home = tmp("race-after-open");
        let outside = tmp("race-after-open-out");
        let me = std::fs::metadata(&home).unwrap();
        let root = Root {
            dir: home.clone(),
            owner: Some((me.uid(), me.gid())),
        };
        let (fd, _) = open_incoming(&root, "work").unwrap();
        let fd = fd.unwrap();
        std::fs::rename(home.join("Incoming"), home.join("Incoming.moved")).unwrap();
        std::os::unix::fs::symlink(&outside, home.join("Incoming")).unwrap();
        drop(fd.create_new(".x.hxpart").unwrap());
        assert!(home.join("Incoming.moved/work/.x.hxpart").exists());
        assert_eq!(
            std::fs::read_dir(&outside).unwrap().count(),
            0,
            "nothing was made behind the link"
        );
        // and the link in place of the folder is refused when it is opened later
        assert!(open_incoming(&root, "work").is_err());
        let _ = std::fs::remove_dir_all(home);
        let _ = std::fs::remove_dir_all(outside);
    }

    /// Swap two names atomically (Linux); false when that is not possible here.
    #[cfg(unix)]
    fn exchange(a: &Path, b: &Path) -> bool {
        #[cfg(target_os = "linux")]
        {
            use std::ffi::CString;
            use std::os::unix::ffi::OsStrExt;
            let (Ok(a), Ok(b)) = (
                CString::new(a.as_os_str().as_bytes()),
                CString::new(b.as_os_str().as_bytes()),
            ) else {
                return false;
            };
            unsafe {
                libc::syscall(
                    libc::SYS_renameat2,
                    libc::AT_FDCWD,
                    a.as_ptr(),
                    libc::AT_FDCWD,
                    b.as_ptr(),
                    libc::RENAME_EXCHANGE,
                ) == 0
            }
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = (a, b);
            false
        }
    }

    /// A guest user who swaps `Incoming` for a link to somewhere else as fast as they can, while files arrive: nothing may
    /// ever be written outside the folder.
    #[cfg(unix)]
    #[test]
    fn uploads_never_land_behind_a_parent_that_is_swapped_for_a_link() {
        use std::os::unix::fs::MetadataExt;
        use std::sync::atomic::AtomicBool;
        let home = tmp("race-stress");
        let outside = tmp("race-stress-out");
        std::fs::create_dir_all(outside.join("work")).unwrap();
        let me = std::fs::metadata(&home).unwrap();
        let root = Root {
            dir: home.clone(),
            owner: Some((me.uid(), me.gid())),
        };
        incoming_dir(&root, "work").unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let swapper = {
            let (stop, home, outside) = (stop.clone(), home.clone(), outside.clone());
            std::thread::spawn(move || {
                // `Incoming` and a link `L` to the outside trade places in ONE step (renameat2 RENAME_EXCHANGE), so there is never a moment
                // with no `Incoming` (an upload would make a new folder there and the swapper would be stuck for good: the run then never
                // sees a refusal). Where that call is missing, the name is taken away and put back, as before.
                let _ = std::os::unix::fs::symlink(&outside, home.join("L"));
                let (inc, l) = (home.join("Incoming"), home.join("L"));
                while !stop.load(Ordering::Relaxed) {
                    if exchange(&inc, &l) {
                        std::thread::yield_now();
                        exchange(&inc, &l);
                        // and a short while as a folder again, so that uploads are seen both ways
                        std::thread::sleep(Duration::from_micros(200));
                    } else if std::fs::rename(&inc, home.join("I2")).is_ok() {
                        let _ = std::os::unix::fs::symlink(&outside, &inc);
                        std::thread::yield_now();
                        let _ = std::fs::remove_file(&inc);
                        let _ = std::fs::rename(home.join("I2"), &inc);
                    }
                }
            })
        };
        let (tx, rx) = mpsc::sync_channel::<Msg>(1024);
        let mut f = Files::new(Some(root), None, 2000, 100);
        f.host_hello(&hh(true), &tx);
        let (mut stored, mut refused) = (0u32, 0u32);
        // The race is exercised when uploads went through (the folder was a folder) AND were refused (it was a link) while it was swapped. How many of each a
        // run gets depends on how the two threads share the CPUs (fresh-install-style starved VM, run 73012: 1500 uploads, none stored), so the loop runs until
        // both have happened enough times, never for a fixed count or a time; only a very generous bound ends a run that cannot get there.
        let (want_stored, want_refused, min_tries, max_tries) = (20u32, 20u32, 1500u32, 200_000u32);
        let mut i = 0u32;
        while i < min_tries || ((stored < want_stored || refused < want_refused) && i < max_tries) {
            f.handle(
                Msg::FileOpen(FileOpen {
                    id: i + 1,
                    kind: "incoming".into(),
                    path: "work".into(),
                    name: format!("f{i}.bin"),
                    size: 4,
                    ..Default::default()
                }),
                &tx,
            );
            while rx.try_recv().is_ok() {}
            f.handle(
                Msg::FileData(proto::FileData {
                    id: i + 1,
                    offset: 0,
                    data: b"data".to_vec(),
                }),
                &tx,
            );
            let mut answered = false;
            while let Ok(m) = rx.try_recv() {
                if let Msg::FileStatus(ref s) = m {
                    if s.done && s.error.is_none() {
                        stored += 1;
                        answered = true;
                    }
                }
            }
            if !answered {
                refused += 1;
            }
            i += 1;
            if i.is_multiple_of(64) {
                // the swapper and this loop are two threads: on a starved CPU give it the processor, so that both states are seen
                std::thread::yield_now();
            }
        }
        stop.store(true, Ordering::Relaxed);
        swapper.join().unwrap();
        // the security assertion FIRST: a precondition that fails must never hide a file that landed behind the link
        let leaked: Vec<_> = std::fs::read_dir(outside.join("work"))
            .unwrap()
            .flatten()
            .map(|e| e.file_name())
            .collect();
        assert!(
            leaked.is_empty(),
            "files written behind the link: {leaked:?}"
        );
        // the test means something only when uploads went through AND were refused while the folder was being swapped
        assert!(
            stored >= want_stored && refused >= want_refused,
            "the race was not exercised: {stored} uploads stored, {refused} refused in {i} tries"
        );
        let _ = std::fs::remove_dir_all(home);
        let _ = std::fs::remove_dir_all(outside);
    }

    /// A 250-character name (the part file of the old scheme, `.<id>-<name>.hxpart`, did not fit in a file name) and the
    /// folder's owner: the file arrives, belongs to the user, is private, and no part file is left.
    #[cfg(unix)]
    #[test]
    fn a_long_name_arrives_owned_by_the_user_and_leaves_no_part_file() {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let home = tmp("long-name");
        let me = std::fs::metadata(&home).unwrap();
        let root = Root {
            dir: home.clone(),
            owner: Some((me.uid(), me.gid())),
        };
        let (tx, rx) = mpsc::sync_channel::<Msg>(64);
        let mut f = Files::new(Some(root), None, 2000, 100);
        f.host_hello(&hh(true), &tx);
        let name = format!("{}.txt", "n".repeat(250));
        f.handle(
            Msg::FileOpen(FileOpen {
                id: 1,
                kind: "incoming".into(),
                path: "work".into(),
                name: name.clone(),
                size: 4,
                ..Default::default()
            }),
            &tx,
        );
        f.handle(
            Msg::FileData(proto::FileData {
                id: 1,
                offset: 0,
                data: b"data".to_vec(),
            }),
            &tx,
        );
        let mut done = false;
        while let Ok(m) = rx.try_recv() {
            if let Msg::FileStatus(s) = m {
                assert!(s.error.is_none(), "{:?}", s.error);
                done |= s.done;
            }
        }
        assert!(done);
        let dir = home.join("Incoming/work");
        let entries: Vec<_> = std::fs::read_dir(&dir).unwrap().flatten().collect();
        assert_eq!(entries.len(), 1, "only the file, no part file");
        let m = entries[0].metadata().unwrap();
        assert_eq!(m.uid(), me.uid());
        assert_eq!(m.permissions().mode() & 0o777, 0o600);
        let _ = std::fs::remove_dir_all(home);
    }

    #[test]
    fn sixteen_threads_never_get_the_same_upload_part_name() {
        let hs: Vec<_> = (0..16)
            .map(|_| {
                std::thread::spawn(|| {
                    (0..200)
                        .map(|_| incoming_part_leaf("7").unwrap())
                        .collect::<Vec<_>>()
                })
            })
            .collect();
        let all: std::collections::HashSet<String> =
            hs.into_iter().flat_map(|h| h.join().unwrap()).collect();
        assert_eq!(all.len(), 16 * 200);
        assert!(all
            .iter()
            .all(|n| n.starts_with(".7-") && n.ends_with(".hxpart") && !n.contains('/')));
    }
}
