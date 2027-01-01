//! Never become DRM master.
//!
//! The first process that opens a KMS primary node (`/dev/dri/cardN`) while
//! nobody holds it becomes its DRM master, and a master that stays open
//! locks the display server out: gnome-shell/Xorg/kwin then fail with
//! EBUSY ("Failed to open gpu '/dev/dri/card0'", "No GPUs found") and the
//! login screen never appears. FFmpeg's kmsgrab keeps the node open for as
//! long as it captures, so a console client that connects while the guest
//! boots (before the display manager has the card) used to take the card.
//!
//! The rules here, used by both capture paths (`video`, `shm`):
//!  1. Open the card only while another process already has it open (a
//!     display server, or plymouth/logind on its behalf). Otherwise capture
//!     the text console through `/dev/fb0`, which needs no master.
//!  2. A kmsgrab already running is left alone when its display server
//!     restarts, but it is replaced by the framebuffer path when no server
//!     has held the card for a few seconds, and a new kmsgrab is never
//!     spawned in that gap (greeter -> session switch, GDM restart).
//!  3. Whatever ffmpeg opened, drop master on its descriptor at once
//!     (`DRM_IOCTL_DROP_MASTER`; harmless EINVAL when it is not master).
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// The legacy framebuffer (fbcon, also used by the plain text console).
pub const FB_DEVICE: &str = "/dev/fb0";

/// How long the card must have no other holder before a running kmsgrab is
/// swapped for the framebuffer path (covers a greeter -> session switch).
pub const GAP: Duration = Duration::from_secs(4);

fn ppid_of(stat: &str) -> Option<u32> {
    // pid (comm) state ppid ...: comm may contain spaces and parens
    let rest = &stat[stat.rfind(')')? + 1..];
    rest.split_whitespace().nth(1)?.parse().ok()
}

/// Pids (other than `me` and its children) that have `target` open, found
/// by scanning `proc_root` (`/proc`).
pub fn holders_in(proc_root: &Path, target: &Path, me: u32) -> Vec<u32> {
    let mut v = Vec::new();
    let Ok(rd) = std::fs::read_dir(proc_root) else {
        return v;
    };
    for e in rd.flatten() {
        let Some(pid) = e.file_name().to_str().and_then(|s| s.parse::<u32>().ok()) else {
            continue;
        };
        if pid == me {
            continue;
        }
        let Ok(fds) = std::fs::read_dir(e.path().join("fd")) else {
            continue;
        };
        let mut has = false;
        for fd in fds.flatten() {
            if std::fs::read_link(fd.path()).is_ok_and(|l| l == target) {
                has = true;
                break;
            }
        }
        if !has {
            continue;
        }
        let child = std::fs::read_to_string(e.path().join("stat"))
            .ok()
            .and_then(|s| ppid_of(&s))
            == Some(me);
        if !child {
            v.push(pid);
        }
    }
    v
}

fn real(card: &str) -> PathBuf {
    std::fs::canonicalize(card).unwrap_or_else(|_| PathBuf::from(card))
}

/// Does another process (not us, not our ffmpeg) have the card open?
pub fn display_server_holds(card: &str) -> bool {
    // temp-name-ok: our own pid only tells "not us" apart from the other holders of the card; nothing is named with it
    !holders_in(Path::new("/proc"), &real(card), std::process::id()).is_empty()
}

pub fn fb_available() -> bool {
    Path::new(FB_DEVICE).exists()
}

/// Remembers when the card last had another holder (for the `GAP` rule).
#[derive(Debug, Clone, Copy)]
pub struct Watch {
    last_held: Instant,
}

impl Watch {
    pub fn new() -> Self {
        Watch {
            last_held: Instant::now(),
        }
    }
    /// True when a running kmsgrab should be replaced by the framebuffer.
    pub fn kms_should_yield(&mut self, card: &str) -> bool {
        if display_server_holds(card) {
            self.last_held = Instant::now();
            return false;
        }
        self.last_held.elapsed() >= GAP
    }
}

impl Default for Watch {
    fn default() -> Self {
        Self::new()
    }
}

// `libc::Ioctl` is c_ulong on glibc and c_int on musl (the release agent is a static musl build)
const DRM_IOCTL_DROP_MASTER: libc::Ioctl = 0x641f;

/// Drop DRM master on every descriptor `pid` has open on the card (ffmpeg's
/// kmsgrab). Polls for a short while because the child opens the card a few
/// milliseconds after spawn. Errors are ignored: not being master is the
/// goal, and the kernel answers EINVAL for a descriptor that is not master.
pub fn drop_master_of(pid: u32, card: &str) {
    let target = real(card);
    let deadline = Instant::now() + Duration::from_millis(3000);
    let mut done: Vec<i32> = Vec::new();
    while Instant::now() < deadline {
        let dir = format!("/proc/{pid}/fd");
        let Ok(rd) = std::fs::read_dir(&dir) else {
            return; // the child is gone
        };
        for fd in rd.flatten() {
            let Some(n) = fd.file_name().to_str().and_then(|s| s.parse::<i32>().ok()) else {
                continue;
            };
            if done.contains(&n) || std::fs::read_link(fd.path()).ok().as_deref() != Some(&target) {
                continue;
            }
            drop_master_fd(pid, n);
            done.push(n);
        }
        if !done.is_empty() {
            return;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn drop_master_fd(pid: u32, fd: i32) {
    // SAFETY: plain syscalls; the duplicated descriptor is closed below.
    unsafe {
        let pidfd = libc::syscall(libc::SYS_pidfd_open, pid as libc::c_int, 0) as i32;
        if pidfd < 0 {
            return;
        }
        let mine = libc::syscall(libc::SYS_pidfd_getfd, pidfd, fd, 0) as i32;
        if mine >= 0 {
            libc::ioctl(mine, DRM_IOCTL_DROP_MASTER, 0);
            libc::close(mine);
        }
        libc::close(pidfd);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    fn fake_proc(root: &Path, pid: u32, ppid: u32, comm: &str, links: &[&Path]) {
        let d = root.join(pid.to_string());
        std::fs::create_dir_all(d.join("fd")).unwrap();
        std::fs::write(
            d.join("stat"),
            format!("{pid} ({comm}) S {ppid} 1 1 0 -1 0\n"),
        )
        .unwrap();
        for (i, l) in links.iter().enumerate() {
            symlink(l, d.join("fd").join(i.to_string())).unwrap();
        }
    }

    #[test]
    fn holders_ignore_us_our_children_and_other_files() {
        let root = std::env::temp_dir().join(format!("hxdrm-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let card = Path::new("/dev/dri/card0");
        let other = Path::new("/dev/null");
        fake_proc(&root, 100, 1, "gnome-shell", &[card]);
        fake_proc(&root, 200, 50, "ffmpeg", &[card]); // our child (me = 50)
        fake_proc(&root, 300, 1, "bash (x) y", &[other]);
        fake_proc(&root, 50, 1, "horcrux-guest-agent", &[card]); // me
        assert_eq!(holders_in(&root, card, 50), vec![100]);
        assert!(holders_in(&root, Path::new("/dev/dri/card1"), 50).is_empty());
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn ppid_parses_comm_with_parens() {
        assert_eq!(ppid_of("5 (a) b) S 77 1"), Some(77));
    }

    #[test]
    fn yields_only_after_the_gap() {
        let mut w = Watch::new();
        w.last_held = Instant::now() - GAP - Duration::from_secs(1);
        // a card nobody has open
        assert!(w.kms_should_yield("/nonexistent/card9"));
        let mut w = Watch::new();
        assert!(!w.kms_should_yield("/nonexistent/card9"));
    }
}
