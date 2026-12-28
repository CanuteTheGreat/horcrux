//! Queue rules for `/var/lib/ctg-backup/job.lock` (the host's backup lock).
//!
//! `ctg-restic` (backup, prune, check), `ctg-job-queue`/`horcrux-job-queue` and horcrux-api
//! (the weekly guest dump, a ZFS scrub) all serialise on this one flock.  Until 2026-12-27 they
//! queued first come first served, so one multi-hour guest dump (the 33 GB `apps-standby` tar)
//! made the 03:45 host backup wait behind it every Sunday.  The rules now are the ones of
//! `ctg-job-queue run` (ctg-ops):
//!
//! * a real backup (`ctg-restic backup`, a manual API backup or restore) blocks on the lock and
//!   goes first;
//! * background work (scheduled dumps, scrubs) takes the lock only when it is free AND nobody
//!   waits for it ([`take_idle`]), and gives it back at once when someone starts to wait
//!   ([`YieldGate`]): the dump's helper processes are stopped (SIGSTOP), the lock is released,
//!   and when the lock is idle again they continue.  There is no time limit: progress decides.
//!
//! Waiters are read from `/proc/locks` (a blocked flock shows as `N: -> FLOCK ...`).

use std::fs::{File, OpenOptions};
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// The host's backup lock.
pub const JOB_LOCK: &str = "/var/lib/ctg-backup/job.lock";

/// Lock file path; `CTG_JOB_LOCK` overrides it (tests).
pub fn lock_path() -> PathBuf {
    std::env::var_os("CTG_JOB_LOCK")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(JOB_LOCK))
}

fn proc_locks() -> String {
    let path = std::env::var_os("CTG_PROC_LOCKS").unwrap_or_else(|| "/proc/locks".into());
    std::fs::read_to_string(path).unwrap_or_default()
}

/// Open (create) the lock file.
pub fn open() -> io::Result<File> {
    let path = lock_path();
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    OpenOptions::new().create(true).append(true).open(path)
}

fn split_dev(dev: u64) -> (u64, u64) {
    // glibc's major()/minor()
    let major = ((dev >> 8) & 0xfff) | ((dev >> 32) & !0xfff);
    let minor = (dev & 0xff) | ((dev >> 12) & !0xff);
    (major, minor)
}

/// Number of processes blocked on the flock of the file `(dev, ino)` according to the text of
/// `/proc/locks`.  The device is matched by the holder's line: on overlay and container
/// filesystems `st_dev` differs from what the kernel prints.
pub fn count_waiters(proc_locks: &str, dev: (u64, u64), ino: u64) -> usize {
    struct Line {
        waiter: bool,
        dev: (u64, u64),
    }
    let mut lines = Vec::new();
    for l in proc_locks.lines() {
        let f: Vec<&str> = l.split_whitespace().collect();
        let waiter = f.get(1) == Some(&"->");
        let o = if waiter { 1 } else { 0 };
        if f.get(1 + o) != Some(&"FLOCK") {
            continue;
        }
        let Some(id) = f.get(5 + o) else { continue };
        let mut it = id.split(':');
        let (Some(ma), Some(mi), Some(i)) = (it.next(), it.next(), it.next()) else {
            continue;
        };
        let (Ok(ma), Ok(mi), Ok(i)) = (
            u64::from_str_radix(ma, 16),
            u64::from_str_radix(mi, 16),
            i.parse::<u64>(),
        ) else {
            continue;
        };
        if i == ino {
            lines.push(Line {
                waiter,
                dev: (ma, mi),
            });
        }
    }
    let dev = if lines.iter().any(|l| !l.waiter && l.dev == dev) {
        dev
    } else {
        lines.iter().find(|l| !l.waiter).map_or(dev, |l| l.dev)
    };
    lines.iter().filter(|l| l.waiter && l.dev == dev).count()
}

/// Processes currently blocked waiting for this lock.
pub fn waiters(file: &File) -> io::Result<usize> {
    let md = file.metadata()?;
    Ok(count_waiters(&proc_locks(), split_dev(md.dev()), md.ino()))
}

/// Background rule: take the lock only if it is free and nobody waits for it.  A lock that
/// someone waits for is handed back at once (the waiter wakes up and we go behind it).
pub fn try_take_idle(file: &File) -> io::Result<bool> {
    match file.try_lock() {
        Ok(()) => {}
        Err(std::fs::TryLockError::WouldBlock) => return Ok(false),
        Err(std::fs::TryLockError::Error(e)) => return Err(e),
    }
    if waiters(file)? == 0 {
        return Ok(true);
    }
    file.unlock()?;
    Ok(false)
}

/// Block (polling) until [`try_take_idle`] succeeds.  `stop` is checked between polls.
pub fn take_idle(file: &File, poll: Duration, stop: &dyn Fn() -> bool) -> io::Result<bool> {
    loop {
        if try_take_idle(file)? {
            return Ok(true);
        }
        if stop() {
            return Ok(false);
        }
        std::thread::sleep(poll);
    }
}

/// Foreground rule: block on the lock (it shows up as a waiter, so background work gives way).
pub fn take_blocking(file: &File) -> io::Result<()> {
    file.lock()
}

/// Held background slot that can give the lock way to a waiter and take it back later.
#[derive(Clone)]
pub struct YieldGate {
    file: Arc<File>,
    last_check: Arc<std::sync::Mutex<Instant>>,
    poll: Duration,
}

impl YieldGate {
    /// `file` must hold the lock now.
    pub fn new(file: Arc<File>) -> Self {
        let poll = std::env::var("CTG_JOBQ_POLL")
            .ok()
            .and_then(|v| v.parse::<f64>().ok())
            .map_or(Duration::from_secs(2), Duration::from_secs_f64);
        Self {
            file,
            last_check: Arc::new(std::sync::Mutex::new(
                Instant::now() - Duration::from_secs(3600),
            )),
            poll,
        }
    }

    pub fn file(&self) -> &Arc<File> {
        &self.file
    }

    /// True when somebody waits for the lock (looked at most once per poll interval).
    pub fn someone_waits(&self) -> bool {
        let mut last = self.last_check.lock().unwrap_or_else(|e| e.into_inner());
        if last.elapsed() < self.poll {
            return false;
        }
        *last = Instant::now();
        waiters(&self.file).map(|n| n > 0).unwrap_or(false)
    }

    /// Release the lock, wait until it is idle again, take it back.  Blocks the calling thread
    /// for as long as the others need.  `done` ends the wait early (the work finished or was
    /// cancelled meanwhile); the lock is then NOT held.
    pub fn give_way(&self, done: &AtomicBool) -> io::Result<bool> {
        self.file.unlock()?;
        loop {
            if done.load(Ordering::Relaxed) {
                return Ok(false);
            }
            std::thread::sleep(self.poll);
            if try_take_idle(&self.file)? {
                return Ok(true);
            }
        }
    }

    /// Stop `pids` (SIGSTOP), give way, continue them (SIGCONT).  Used by the helper pipelines
    /// of a dump.  Returns true if it had to wait.
    #[cfg(unix)]
    pub fn pause_pids_if_waited_on(&self, pids: &[u32], done: &AtomicBool) -> io::Result<bool> {
        use nix::sys::signal::{kill, Signal};
        use nix::unistd::Pid;
        if !self.someone_waits() {
            return Ok(false);
        }
        let send = |sig: Signal| {
            for p in pids {
                let _ = kill(Pid::from_raw(*p as i32), sig);
            }
        };
        send(Signal::SIGSTOP);
        let r = self.give_way(done);
        send(Signal::SIGCONT);
        r.map(|_| true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LOCKS: &str = "\
1: FLOCK  ADVISORY  WRITE 4001 fd:01:777 0 EOF
1: -> FLOCK  ADVISORY  WRITE 4002 fd:01:777 0 EOF
1: -> FLOCK  ADVISORY  WRITE 4003 fd:01:777 0 EOF
2: FLOCK  ADVISORY  WRITE 4009 fd:01:888 0 EOF
2: -> FLOCK  ADVISORY  WRITE 4010 fd:01:888 0 EOF
3: POSIX  ADVISORY  WRITE 4011 fd:01:777 0 EOF
4: -> FLOCK  ADVISORY  WRITE 4012 00:2b:777 0 EOF
";

    #[test]
    fn counts_only_blocked_flocks_of_that_inode_and_device() {
        assert_eq!(count_waiters(LOCKS, (0xfd, 1), 777), 2);
        assert_eq!(count_waiters(LOCKS, (0xfd, 1), 888), 1);
        assert_eq!(count_waiters(LOCKS, (0xfd, 1), 999), 0);
    }

    #[test]
    fn device_is_taken_from_the_holder_line_when_st_dev_differs() {
        // an overlay/container filesystem: st_dev says 0:30, the kernel prints fd:01
        assert_eq!(count_waiters(LOCKS, (0, 0x30), 777), 2);
    }

    fn lock_in(dir: &std::path::Path) -> File {
        OpenOptions::new()
            .create(true)
            .append(true)
            .open(dir.join("job.lock"))
            .unwrap()
    }

    #[test]
    fn background_takes_only_an_idle_lock() {
        let dir = tempfile::tempdir().unwrap();
        let (a, b, c) = (
            lock_in(dir.path()),
            lock_in(dir.path()),
            lock_in(dir.path()),
        );
        assert!(try_take_idle(&a).unwrap(), "free lock is taken");
        assert!(!try_take_idle(&b).unwrap(), "a held lock is not");
        a.unlock().unwrap();
        // a foreground job blocks on it: a waiter exists while a holder holds
        assert!(try_take_idle(&a).unwrap());
        let waiter = std::thread::spawn(move || c.lock().map(|_| c));
        let mut seen = false;
        for _ in 0..200 {
            if waiters(&a).unwrap() == 1 {
                seen = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(seen, "blocked flock is visible in /proc/locks");
        a.unlock().unwrap();
        let c = waiter.join().unwrap().unwrap(); // the waiter got it
        assert!(!try_take_idle(&b).unwrap(), "foreground job holds it");
        drop(c);
        assert!(try_take_idle(&b).unwrap());
    }

    #[test]
    fn yield_gate_hands_the_lock_to_a_waiter_and_takes_it_back() {
        let dir = tempfile::tempdir().unwrap();
        let (holder, other) = (lock_in(dir.path()), lock_in(dir.path()));
        let gate = YieldGate {
            file: Arc::new(holder),
            last_check: Arc::new(std::sync::Mutex::new(
                Instant::now() - Duration::from_secs(60),
            )),
            poll: Duration::from_millis(20),
        };
        assert!(try_take_idle(gate.file()).unwrap());
        assert!(!gate.someone_waits());
        let waiter = std::thread::spawn(move || {
            other.lock().unwrap();
            std::thread::sleep(Duration::from_millis(300));
            drop(other); // the "backup" is done
        });
        let mut waits = false;
        for _ in 0..200 {
            std::thread::sleep(Duration::from_millis(20));
            *gate.last_check.lock().unwrap() = Instant::now() - Duration::from_secs(60);
            if gate.someone_waits() {
                waits = true;
                break;
            }
        }
        assert!(waits);
        let done = AtomicBool::new(false);
        let t0 = Instant::now();
        assert!(
            gate.give_way(&done).unwrap(),
            "lock taken back after the backup"
        );
        assert!(
            t0.elapsed() >= Duration::from_millis(250),
            "it waited for the backup"
        );
        waiter.join().unwrap();
    }
}
