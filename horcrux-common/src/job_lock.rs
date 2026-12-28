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

/// Seconds a background job holds a freshly taken lock before it counts as taken (`CTG_JOBQ_SETTLE`, default 1 s).
///
/// When a lock is released the kernel takes its waiters off the blocked list until they run again, so for a few
/// milliseconds a woken backup is invisible in /proc/locks: a yielding job would win the lock back, see nobody
/// waiting and start its work a second time before the backup.  Holding the lock for a moment makes the woken
/// waiter block on us again, and it shows up.
pub fn settle_time() -> Duration {
    std::env::var("CTG_JOBQ_SETTLE")
        .ok()
        .and_then(|v| v.parse::<f64>().ok())
        .map_or(Duration::from_secs(1), Duration::from_secs_f64)
}

/// [`try_take_idle`] plus the settle period (blocking sleep: use [`still_idle_after`] in async code).
pub fn try_take_idle_settled(file: &File, settle: Duration) -> io::Result<bool> {
    if !try_take_idle(file)? {
        return Ok(false);
    }
    std::thread::sleep(settle);
    still_idle(file)
}

/// After the settle period: nobody queued behind us?  If somebody did, the lock is handed back.
pub fn still_idle(file: &File) -> io::Result<bool> {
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
    settle: Duration,
}

impl YieldGate {
    /// `file` must hold the lock now.
    pub fn new(file: Arc<File>) -> Self {
        let poll = std::env::var("CTG_JOBQ_POLL")
            .ok()
            .and_then(|v| v.parse::<f64>().ok())
            .map_or(Duration::from_secs(2), Duration::from_secs_f64);
        Self::with_timing(file, poll, settle_time())
    }

    /// Explicit poll interval and settle period (tests: no environment, no wall-clock waits that matter).
    pub fn with_timing(file: Arc<File>, poll: Duration, settle: Duration) -> Self {
        Self {
            file,
            last_check: Arc::new(std::sync::Mutex::new(
                Instant::now() - Duration::from_secs(3600),
            )),
            poll,
            settle,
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
            if try_take_idle_settled(&self.file, self.settle)? {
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
    use std::sync::mpsc;

    const LOCKS: &str = "\
1: FLOCK  ADVISORY  WRITE 4001 fd:01:777 0 EOF
1: -> FLOCK  ADVISORY  WRITE 4002 fd:01:777 0 EOF
1: -> FLOCK  ADVISORY  WRITE 4003 fd:01:777 0 EOF
2: FLOCK  ADVISORY  WRITE 4009 fd:01:888 0 EOF
2: -> FLOCK  ADVISORY  WRITE 4010 fd:01:888 0 EOF
3: POSIX  ADVISORY  WRITE 4011 fd:01:777 0 EOF
4: -> FLOCK  ADVISORY  WRITE 4012 00:2b:777 0 EOF
";

    /// Events are waited for with a deadline that only a deadlock reaches (no test asserts how long anything took).
    const DEADLINE: Duration = Duration::from_secs(120);

    fn wait_until(what: &str, mut cond: impl FnMut() -> bool) {
        let end = Instant::now() + DEADLINE;
        while !cond() {
            assert!(Instant::now() < end, "never happened: {what}");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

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
        let (got, got_rx) = mpsc::channel();
        let (release, release_rx) = mpsc::channel::<()>();
        let waiter = std::thread::spawn(move || {
            c.lock().unwrap();
            got.send(()).unwrap();
            release_rx.recv().unwrap();
        });
        wait_until("the blocked flock shows in /proc/locks", || {
            waiters(&a).unwrap() == 1
        });
        assert!(
            !still_idle(&a).unwrap(),
            "somebody waits: the lock is handed back, not kept"
        );
        got_rx.recv_timeout(DEADLINE).unwrap(); // the waiter got it
        assert!(!try_take_idle(&b).unwrap(), "foreground job holds it");
        release.send(()).unwrap();
        waiter.join().unwrap();
        assert!(try_take_idle(&b).unwrap());
    }

    #[test]
    fn yield_gate_hands_the_lock_to_a_waiter_and_takes_it_back() {
        let dir = tempfile::tempdir().unwrap();
        let (holder, other) = (lock_in(dir.path()), lock_in(dir.path()));
        let gate = YieldGate::with_timing(
            Arc::new(holder),
            Duration::ZERO, // checked on every call: no rate limit to wait out
            Duration::from_millis(50),
        );
        assert!(try_take_idle(gate.file()).unwrap());
        assert!(!gate.someone_waits());
        let (got, got_rx) = mpsc::channel();
        let (release, release_rx) = mpsc::channel::<()>();
        let backup = std::thread::spawn(move || {
            other.lock().unwrap();
            got.send(()).unwrap();
            release_rx.recv().unwrap(); // the "backup" runs until told it is done
            drop(other);
        });
        wait_until("the backup waits for the lock", || gate.someone_waits());
        let done = Arc::new(AtomicBool::new(false));
        let g2 = gate.clone();
        let d2 = done.clone();
        let dump = std::thread::spawn(move || g2.give_way(&d2).unwrap());
        got_rx.recv_timeout(DEADLINE).unwrap(); // the backup got the lock first
        std::thread::sleep(Duration::from_millis(50));
        assert!(
            !dump.is_finished(),
            "the dump must not take the lock back while the backup holds it"
        );
        release.send(()).unwrap();
        backup.join().unwrap();
        assert!(dump.join().unwrap(), "lock taken back after the backup");
    }

    #[test]
    fn a_woken_backup_that_is_not_yet_visible_is_still_waited_for() {
        // the settle rule: holding the lock for a moment lets a waiter that blocks right now show up
        let dir = tempfile::tempdir().unwrap();
        let (a, b) = (lock_in(dir.path()), lock_in(dir.path()));
        assert!(try_take_idle(&a).unwrap());
        let backup = std::thread::spawn(move || {
            b.lock().unwrap();
        });
        wait_until("waiter visible", || waiters(&a).unwrap() == 1);
        assert!(!still_idle(&a).unwrap());
        backup.join().unwrap();
    }
}
