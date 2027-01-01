//! `cp -a --reflink=auto SRC/. DST` with system calls instead of a program: directories, regular files (a reflink when the file
//! system has them, else a copy that keeps the holes of a sparse file), symbolic links, hard links, fifos and device nodes, with
//! owners (numeric), modes, times and extended attributes. Runs in its own thread at idle CPU and IO priority, so an import does not
//! slow down the guests of the host.
use std::collections::HashMap;
use std::ffi::CString;
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt};
use std::path::Path;

const FICLONE: nix::libc::c_ulong = 0x4004_9409;

/// The calling thread at niceness 19 and the idle IO class (a thread of its own: the priority is not given back).
fn idle_thread() {
    // SAFETY: plain system calls on the calling thread
    unsafe {
        let tid = nix::libc::syscall(nix::libc::SYS_gettid) as nix::libc::id_t;
        nix::libc::setpriority(nix::libc::PRIO_PROCESS, tid, 19);
        nix::libc::syscall(
            nix::libc::SYS_ioprio_set,
            1,
            tid as nix::libc::c_long,
            3 << 13,
        );
    }
}

/// Copy the contents of `src` into the existing directory `dst`, then give `dst` the attributes of `src`.
pub async fn copy_tree(src: &Path, dst: &Path) -> io::Result<()> {
    let (s, d) = (src.to_path_buf(), dst.to_path_buf());
    let (tx, rx) = tokio::sync::oneshot::channel();
    std::thread::Builder::new()
        .name("hx-import-copy".into())
        .spawn(move || {
            idle_thread();
            let _ = tx.send(copy_tree_now(&s, &d));
        })?;
    rx.await
        .map_err(|_| io::Error::other("the copy thread ended without an answer"))?
}

pub fn copy_tree_now(src: &Path, dst: &Path) -> io::Result<()> {
    let mut links: HashMap<(u64, u64), std::path::PathBuf> = HashMap::new();
    copy_dir(src, dst, &mut links)
}

fn c(p: &Path) -> io::Result<CString> {
    CString::new(p.as_os_str().as_bytes()).map_err(|_| io::Error::other("path with NUL"))
}

fn copy_dir(
    src: &Path,
    dst: &Path,
    links: &mut HashMap<(u64, u64), std::path::PathBuf>,
) -> io::Result<()> {
    for e in std::fs::read_dir(src)? {
        let e = e?;
        let (from, to) = (e.path(), dst.join(e.file_name()));
        let m = std::fs::symlink_metadata(&from)?;
        let t = m.file_type();
        if t.is_dir() {
            std::fs::create_dir(&to)?;
            copy_dir(&from, &to, links)?;
        } else if t.is_symlink() {
            std::os::unix::fs::symlink(std::fs::read_link(&from)?, &to)?;
            attrs(&from, &to, &m, true)?;
        } else {
            if m.nlink() > 1 {
                if let Some(first) = links.get(&(m.dev(), m.ino())) {
                    std::fs::hard_link(first, &to)?;
                    continue;
                }
                links.insert((m.dev(), m.ino()), to.clone());
            }
            if t.is_file() {
                copy_file(&from, &to, &m)?;
            } else if t.is_fifo() || t.is_char_device() || t.is_block_device() {
                use nix::sys::stat::{mknod, Mode, SFlag};
                let kind = if t.is_fifo() {
                    SFlag::S_IFIFO
                } else if t.is_char_device() {
                    SFlag::S_IFCHR
                } else {
                    SFlag::S_IFBLK
                };
                mknod(
                    &to,
                    kind,
                    Mode::from_bits_truncate(m.mode() & 0o7777),
                    m.rdev(),
                )?;
            } else {
                // a socket: `cp -a` copies none either
                continue;
            }
            attrs(&from, &to, &m, false)?;
        }
    }
    // the directory itself last: its mode may forbid writing, its times change with every entry
    let m = std::fs::symlink_metadata(src)?;
    attrs(src, dst, &m, false)
}

fn copy_file(from: &Path, to: &Path, m: &std::fs::Metadata) -> io::Result<()> {
    let src = std::fs::File::open(from)?;
    let dst = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode_of(0o600)
        .open(to)?;
    // SAFETY: two open descriptors, FICLONE takes the source descriptor as its argument
    let cloned = unsafe { nix::libc::ioctl(dst.as_raw_fd(), FICLONE, src.as_raw_fd()) } == 0;
    if cloned {
        return Ok(());
    }
    let len = m.len();
    dst.set_len(len)?;
    let mut off: i64 = 0;
    loop {
        let data = match nix::unistd::lseek(src.as_raw_fd(), off, nix::unistd::Whence::SeekData) {
            Ok(d) => d,
            Err(nix::errno::Errno::ENXIO) => break,
            Err(e) => return Err(e.into()),
        };
        let hole = nix::unistd::lseek(src.as_raw_fd(), data, nix::unistd::Whence::SeekHole)?;
        let (mut o_in, mut o_out) = (data, data);
        while o_in < hole {
            let n = (hole - o_in).min(1 << 30) as usize;
            let r = unsafe {
                nix::libc::copy_file_range(
                    src.as_raw_fd(),
                    &mut o_in,
                    dst.as_raw_fd(),
                    &mut o_out,
                    n,
                    0,
                )
            };
            match if r < 0 {
                Err(io::Error::last_os_error())
            } else {
                Ok(r)
            } {
                Ok(0) => break,
                Ok(_) => {}
                Err(_) => {
                    // a file system without it: read and write the rest of this extent
                    use std::os::unix::fs::FileExt;
                    let mut buf = vec![0u8; 1 << 20];
                    while o_in < hole {
                        let want = ((hole - o_in) as usize).min(buf.len());
                        let got = src.read_at(&mut buf[..want], o_in as u64)?;
                        if got == 0 {
                            break;
                        }
                        dst.write_all_at(&buf[..got], o_in as u64)?;
                        o_in += got as i64;
                    }
                    break;
                }
            }
        }
        off = hole;
        if off as u64 >= len {
            break;
        }
    }
    Ok(())
}

trait ModeOf {
    fn mode_of(&mut self, m: u32) -> &mut Self;
}
impl ModeOf for std::fs::OpenOptions {
    fn mode_of(&mut self, m: u32) -> &mut Self {
        use std::os::unix::fs::OpenOptionsExt;
        self.mode(m)
    }
}

/// Owner (numeric, not followed), extended attributes, mode, times.
fn attrs(from: &Path, to: &Path, m: &std::fs::Metadata, link: bool) -> io::Result<()> {
    use nix::sys::stat::{utimensat, UtimensatFlags};
    use nix::sys::time::TimeSpec;
    use nix::unistd::{fchownat, Gid, Uid};
    fchownat(
        None,
        to,
        Some(Uid::from_raw(m.uid())),
        Some(Gid::from_raw(m.gid())),
        nix::fcntl::AtFlags::AT_SYMLINK_NOFOLLOW,
    )?;
    copy_xattrs(from, to)?;
    if !link {
        std::fs::set_permissions(to, std::fs::Permissions::from_mode(m.mode() & 0o7777))?;
    }
    utimensat(
        None,
        to,
        &TimeSpec::new(m.atime(), m.atime_nsec()),
        &TimeSpec::new(m.mtime(), m.mtime_nsec()),
        UtimensatFlags::NoFollowSymlink,
    )?;
    Ok(())
}

fn copy_xattrs(from: &Path, to: &Path) -> io::Result<()> {
    let (f, t) = (c(from)?, c(to)?);
    // SAFETY: NUL-terminated paths, buffers of the sizes passed
    unsafe {
        let n = nix::libc::llistxattr(f.as_ptr(), std::ptr::null_mut(), 0);
        if n <= 0 {
            return Ok(());
        }
        let mut names = vec![0u8; n as usize];
        let n = nix::libc::llistxattr(f.as_ptr(), names.as_mut_ptr() as *mut _, names.len());
        if n <= 0 {
            return Ok(());
        }
        for name in names[..n as usize]
            .split(|b| *b == 0)
            .filter(|x| !x.is_empty())
        {
            let key = CString::new(name).map_err(|_| io::Error::other("xattr name"))?;
            let sz = nix::libc::lgetxattr(f.as_ptr(), key.as_ptr(), std::ptr::null_mut(), 0);
            if sz < 0 {
                continue;
            }
            let mut val = vec![0u8; sz as usize];
            let sz = nix::libc::lgetxattr(
                f.as_ptr(),
                key.as_ptr(),
                val.as_mut_ptr() as *mut _,
                val.len(),
            );
            if sz < 0 {
                continue;
            }
            if nix::libc::lsetxattr(
                t.as_ptr(),
                key.as_ptr(),
                val.as_ptr() as *const _,
                sz as usize,
                0,
            ) != 0
            {
                let e = io::Error::last_os_error();
                // like `cp -a`: a namespace the target does not take (e.g. system.posix_acl without ACL support) is not fatal
                if !matches!(
                    e.raw_os_error(),
                    Some(nix::libc::ENOTSUP) | Some(nix::libc::EPERM)
                ) {
                    return Err(e);
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    #[test]
    fn a_tree_is_copied_with_links_holes_modes_and_times() {
        let d = tempfile::tempdir().unwrap();
        let (src, dst) = (d.path().join("src"), d.path().join("dst"));
        std::fs::create_dir_all(src.join("a/b")).unwrap();
        std::fs::create_dir(&dst).unwrap();
        std::fs::write(src.join("a/file"), b"hello").unwrap();
        std::fs::set_permissions(src.join("a/file"), std::fs::Permissions::from_mode(0o640))
            .unwrap();
        symlink("/etc/passwd", src.join("a/abs")).unwrap();
        symlink("file", src.join("a/rel")).unwrap();
        std::fs::hard_link(src.join("a/file"), src.join("a/b/again")).unwrap();
        // a sparse file: 64 MiB with data at both ends
        {
            use std::os::unix::fs::FileExt;
            let f = std::fs::File::create(src.join("sparse")).unwrap();
            f.set_len(64 << 20).unwrap();
            f.write_all_at(b"head", 0).unwrap();
            f.write_all_at(b"tail", (64 << 20) - 4).unwrap();
        }
        std::fs::set_permissions(&src, std::fs::Permissions::from_mode(0o750)).unwrap();
        nix::unistd::mkfifo(
            &src.join("fifo"),
            nix::sys::stat::Mode::from_bits_truncate(0o600),
        )
        .unwrap();
        let t = nix::sys::time::TimeSpec::new(1_600_000_000, 0);
        nix::sys::stat::utimensat(
            None,
            &src.join("a/file"),
            &t,
            &t,
            nix::sys::stat::UtimensatFlags::NoFollowSymlink,
        )
        .unwrap();
        // an extended attribute where the file system takes one
        let x = c(&src.join("a/file")).unwrap();
        let has_xattr = unsafe {
            nix::libc::lsetxattr(
                x.as_ptr(),
                c"user.hx".as_ptr(),
                b"v".as_ptr() as *const _,
                1,
                0,
            )
        } == 0;

        copy_tree_now(&src, &dst).unwrap();

        assert_eq!(std::fs::read(dst.join("a/file")).unwrap(), b"hello");
        let m = std::fs::metadata(dst.join("a/file")).unwrap();
        assert_eq!(m.mode() & 0o777, 0o640);
        assert_eq!(m.mtime(), 1_600_000_000);
        assert_eq!(
            std::fs::read_link(dst.join("a/abs")).unwrap(),
            Path::new("/etc/passwd")
        );
        assert_eq!(
            std::fs::read_link(dst.join("a/rel")).unwrap(),
            Path::new("file")
        );
        assert_eq!(
            std::fs::metadata(dst.join("a/file")).unwrap().ino(),
            std::fs::metadata(dst.join("a/b/again")).unwrap().ino()
        );
        assert!(std::fs::symlink_metadata(dst.join("fifo"))
            .unwrap()
            .file_type()
            .is_fifo());
        assert_eq!(std::fs::metadata(&dst).unwrap().mode() & 0o777, 0o750);
        let s = std::fs::metadata(dst.join("sparse")).unwrap();
        assert_eq!(s.len(), 64 << 20);
        let mut head = [0u8; 4];
        use std::os::unix::fs::FileExt;
        std::fs::File::open(dst.join("sparse"))
            .unwrap()
            .read_exact_at(&mut head, 0)
            .unwrap();
        assert_eq!(&head, b"head");
        std::fs::File::open(dst.join("sparse"))
            .unwrap()
            .read_exact_at(&mut head, (64 << 20) - 4)
            .unwrap();
        assert_eq!(&head, b"tail");
        // the holes stay holes (blocks are 512 bytes): far fewer than 64 MiB allocated, unless the file system cloned it whole
        assert!(
            s.blocks() * 512 < 32 << 20,
            "{} bytes allocated",
            s.blocks() * 512
        );
        if has_xattr {
            let y = c(&dst.join("a/file")).unwrap();
            let mut buf = [0u8; 8];
            let n = unsafe {
                nix::libc::lgetxattr(
                    y.as_ptr(),
                    c"user.hx".as_ptr(),
                    buf.as_mut_ptr() as *mut _,
                    8,
                )
            };
            assert_eq!(n, 1);
        }
    }

    #[test]
    fn an_existing_name_is_not_overwritten() {
        let d = tempfile::tempdir().unwrap();
        let (src, dst) = (d.path().join("s"), d.path().join("d"));
        std::fs::create_dir_all(&src).unwrap();
        std::fs::create_dir_all(&dst).unwrap();
        std::fs::write(src.join("f"), b"new").unwrap();
        std::fs::write(dst.join("f"), b"old").unwrap();
        assert!(copy_tree_now(&src, &dst).is_err());
        assert_eq!(std::fs::read(dst.join("f")).unwrap(), b"old");
    }
}
