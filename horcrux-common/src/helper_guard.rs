//! Memory guard for the helper programs the manager starts (vulnerability scanners, compressors, archivers, checkpoint tools,
//! penetration-test and IDS tools).
//!
//! The 2026-12-28 lesson: a nightly scan ran `grype` over a big container root file system, the scanner grew to 6.4 GB on a
//! 31 GB hypervisor whose RAM was already full of guests, zram swap was full, and the kernel had to kill a process in a *global*
//! OOM. The next victim could have been a router guest. A helper must never be able to do that. Three layers:
//!
//! 1. [`admit`]: a helper does not start at all when the host is short of memory (little `MemAvailable`, swap nearly full,
//!    memory pressure). The caller records "not scanned: too little memory" instead of keeping an old good result.
//! 2. Every admitted helper runs in the cgroup of its class (`horcrux-helpers/<class>`, kept between runs, so the limit also
//!    bounds helpers of one class that run together) with a hard `memory.max` derived from what the host can spare (never
//!    more than a small share of RAM), `memory.swap.max=0` (a helper never fills swap), `memory.oom.group`, a low CPU and IO
//!    weight, `oom_score_adj` +1000 and idle IO class. The parent cgroup bounds all helpers together.
//!    When the cgroup cannot be made (no cgroup v2, not root) the helper still gets the priorities and the caller's own
//!    resident-size watchdog.
//! 3. [`limit_own_cgroup`]: the manager's own service cgroup gets a hard cap too, so a helper that nobody wrapped is still
//!    bounded.
//!
//! Pure planning functions take a [`HostMem`] so they are testable; file access takes a cgroup root so tests use a temp dir.

use std::path::{Path, PathBuf};

pub const MIB: u64 = 1024 * 1024;
/// Parent cgroup of every helper cgroup (directly under the cgroup v2 root).
pub const HELPERS_DIR: &str = "horcrux-helpers";
pub const CGROUP_ROOT: &str = "/sys/fs/cgroup";

/// Kinds of memory-hungry helper. The class decides the share of RAM and the hard ceiling.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Class {
    /// grype / trivy: the heap grows with the number of files and packages in the target.
    Scanner,
    /// Compressors, archivers, container checkpoint/restore: stream data, but a bad level or a huge process can grow.
    Archive,
    /// Penetration-test and IDS tools (nmap, suricata, ...): their memory depends on the network and rule sets.
    Probe,
    /// qemu-img convert/check/commit and qemu-nbd on a big image.
    Convert,
}

impl Class {
    pub fn name(self) -> &'static str {
        match self {
            Class::Scanner => "scanner",
            Class::Archive => "archive",
            Class::Probe => "probe",
            Class::Convert => "convert",
        }
    }
    /// Share of the host's RAM one helper of this class may use at most, in per mille.
    fn share_permille(self) -> u64 {
        match self {
            Class::Scanner => 50,
            Class::Archive => 50,
            Class::Convert => 30,
            Class::Probe => 40,
        }
    }
    /// Absolute ceiling in MiB however large the host is.
    fn ceiling_mb(self) -> u64 {
        match self {
            Class::Scanner => 2048,
            Class::Probe | Class::Archive => 1536,
            Class::Convert => 1024,
        }
    }
    /// Below this the helper cannot do its work: do not start it.
    fn floor_mb(self) -> u64 {
        match self {
            Class::Scanner => 768,
            Class::Probe => 256,
            Class::Archive | Class::Convert => 192,
        }
    }
}

/// What the kernel says about memory right now.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct HostMem {
    pub total_mb: u64,
    pub available_mb: u64,
    pub swap_total_mb: u64,
    pub swap_free_mb: u64,
    /// Share of the last 10 s in which some task stalled on memory (percent), when PSI exists.
    pub psi_some_avg10: Option<f64>,
}

/// Why a helper was not started. `Display` is the text for the operator ("not scanned: too little memory ...").
#[derive(Debug, Clone, PartialEq)]
pub enum Refusal {
    LowMemory { available_mb: u64, needed_mb: u64 },
    SwapFull { free_mb: u64, total_mb: u64 },
    Pressure { some_avg10: f64 },
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Refusal::LowMemory { available_mb, needed_mb } => write!(
                f,
                "too little memory: {available_mb} MB available, {needed_mb} MB needed to start safely"
            ),
            Refusal::SwapFull { free_mb, total_mb } => write!(
                f,
                "too little memory: swap is nearly full ({free_mb} of {total_mb} MB free)"
            ),
            Refusal::Pressure { some_avg10 } => write!(
                f,
                "too little memory: the host is under memory pressure ({some_avg10:.0}% of the last 10 s stalled)"
            ),
        }
    }
}

impl std::error::Error for Refusal {}

/// Memory kept for the host and its guests: a tenth of RAM, at least 1 GiB.
pub fn reserve_mb(total_mb: u64) -> u64 {
    (total_mb / 10).max(1024)
}

/// Memory pressure above this (percent of 10 s stalled) refuses a new helper.
pub const PSI_REFUSE: f64 = 20.0;

/// The hard memory limit for one helper in MiB, or the reason it must not start.
/// `user_cap_mb` (0 = none) is an operator limit that can only lower the result.
pub fn plan(class: Class, host: &HostMem, user_cap_mb: u64) -> Result<u64, Refusal> {
    if host.swap_total_mb > 0 && host.swap_free_mb * 5 < host.swap_total_mb {
        return Err(Refusal::SwapFull {
            free_mb: host.swap_free_mb,
            total_mb: host.swap_total_mb,
        });
    }
    if let Some(p) = host.psi_some_avg10 {
        if p > PSI_REFUSE {
            return Err(Refusal::Pressure { some_avg10: p });
        }
    }
    let spare = host.available_mb.saturating_sub(reserve_mb(host.total_mb));
    // Never take more than half of what is spare, a small share of RAM, and the class ceiling.
    let mut limit = (spare / 2)
        .min(host.total_mb * class.share_permille() / 1000)
        .min(class.ceiling_mb());
    if user_cap_mb > 0 {
        limit = limit.min(user_cap_mb);
    }
    let need = class.floor_mb();
    if limit < need {
        return Err(Refusal::LowMemory {
            available_mb: host.available_mb,
            needed_mb: reserve_mb(host.total_mb) + 2 * need,
        });
    }
    Ok(limit)
}

pub fn parse_meminfo(text: &str) -> HostMem {
    let get = |key: &str| {
        text.lines()
            .find_map(|l| l.strip_prefix(key))
            .and_then(|r| r.split_whitespace().next())
            .and_then(|n| n.parse::<u64>().ok())
            .unwrap_or(0)
            / 1024
    };
    HostMem {
        total_mb: get("MemTotal:"),
        available_mb: get("MemAvailable:"),
        swap_total_mb: get("SwapTotal:"),
        swap_free_mb: get("SwapFree:"),
        psi_some_avg10: None,
    }
}

/// `some avg10=1.23 ...` line of `/proc/pressure/memory`.
pub fn parse_psi_some_avg10(text: &str) -> Option<f64> {
    text.lines()
        .find(|l| l.starts_with("some "))?
        .split_whitespace()
        .find_map(|t| t.strip_prefix("avg10="))?
        .parse()
        .ok()
}

/// Test hook: a directory with `meminfo` and `pressure_memory` (same format as /proc/meminfo and
/// /proc/pressure/memory) that replaces the host's own numbers, so a test does not depend on the load of the machine
/// that runs it. Only a debug build (cargo test, CI) looks at it: a release build ignores the variable, so nobody can
/// switch the protection off in production by setting it. A debug build that uses it says so in the log.
pub const TEST_MEMDIR_ENV: &str = "HORCRUX_HELPER_TEST_MEMDIR";

/// The directory to read the numbers from instead of /proc, if the hook applies. Pure for tests.
pub fn test_memdir(value: Option<&std::ffi::OsStr>, debug_build: bool) -> Option<PathBuf> {
    let dir = PathBuf::from(value?);
    (debug_build && dir.is_absolute() && dir.join("meminfo").is_file()).then_some(dir)
}

/// `read_host_mem` from a directory holding `meminfo` and (optional) `pressure_memory`.
pub fn read_host_mem_from(dir: &Path) -> HostMem {
    let mut h = parse_meminfo(&std::fs::read_to_string(dir.join("meminfo")).unwrap_or_default());
    h.psi_some_avg10 = std::fs::read_to_string(dir.join("pressure_memory"))
        .ok()
        .and_then(|t| parse_psi_some_avg10(&t));
    h
}

pub fn read_host_mem() -> HostMem {
    let var = std::env::var_os(TEST_MEMDIR_ENV);
    if let Some(dir) = test_memdir(var.as_deref(), cfg!(debug_assertions)) {
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| {
            eprintln!(
                "helper_guard: memory numbers come from {} ({TEST_MEMDIR_ENV}, debug build only)",
                dir.display()
            )
        });
        return read_host_mem_from(&dir);
    }
    let mut h = parse_meminfo(&std::fs::read_to_string("/proc/meminfo").unwrap_or_default());
    h.psi_some_avg10 = std::fs::read_to_string("/proc/pressure/memory")
        .ok()
        .and_then(|t| parse_psi_some_avg10(&t));
    h
}

/// What a started helper runs under. Cheap to keep or drop: the cgroup belongs to the class, not to the run.
#[derive(Debug)]
pub struct Grant {
    pub class: Class,
    pub limit_mb: u64,
    cgroup: Option<PathBuf>,
    /// `oom_kill` of the class cgroup when this helper was admitted, to tell a kill that happened during this run.
    kills_before: u64,
}

impl Grant {
    /// The class cgroup, when one could be made.
    pub fn cgroup(&self) -> Option<&Path> {
        self.cgroup.as_deref()
    }

    /// True when the kernel killed something in the class cgroup for hitting `memory.max` since this grant was made.
    pub fn hit_limit(&self) -> bool {
        let Some(dir) = &self.cgroup else {
            return false;
        };
        std::fs::read_to_string(dir.join("memory.events"))
            .map(|t| events_counter(&t, "oom_kill") > self.kills_before)
            .unwrap_or(false)
    }

    /// Put the child into the limits before it execs: the class cgroup, `oom_score_adj` 1000 (first victim of any OOM),
    /// CPU niceness and the idle IO class. Best effort inside the child (a refusal leaves the default).
    #[cfg(target_os = "linux")]
    pub fn apply(&self, cmd: &mut std::process::Command) {
        use std::os::unix::process::CommandExt;
        let procs = self.cgroup.as_ref().and_then(|d| {
            std::ffi::CString::new(d.join("cgroup.procs").to_string_lossy().as_bytes()).ok()
        });
        // SAFETY: only async-signal-safe libc calls (open, write, close, setpriority, syscall) between fork and exec.
        unsafe {
            cmd.pre_exec(move || {
                if let Some(p) = &procs {
                    let fd = nix::libc::open(p.as_ptr(), nix::libc::O_WRONLY);
                    if fd >= 0 {
                        nix::libc::write(fd, b"0".as_ptr().cast(), 1);
                        nix::libc::close(fd);
                    }
                }
                nix::libc::setpriority(nix::libc::PRIO_PROCESS, 0, 15);
                let fd = nix::libc::open(c"/proc/self/oom_score_adj".as_ptr(), nix::libc::O_WRONLY);
                if fd >= 0 {
                    nix::libc::write(fd, b"1000".as_ptr().cast(), 4);
                    nix::libc::close(fd);
                }
                // ioprio_set(IOPRIO_WHO_PROCESS, self, IOPRIO_CLASS_IDLE << 13)
                nix::libc::syscall(
                    nix::libc::SYS_ioprio_set,
                    1 as nix::libc::c_long,
                    0 as nix::libc::c_long,
                    (3 << 13) as nix::libc::c_long,
                );
                Ok(())
            });
        }
    }
}

fn events_counter(text: &str, key: &str) -> u64 {
    text.lines()
        .find_map(|l| l.strip_prefix(key)?.trim().parse().ok())
        .unwrap_or(0)
}

fn write_ok(path: &Path, value: &str) -> bool {
    std::fs::write(path, value).is_ok()
}

/// Make (or reuse) `<root>/horcrux-helpers/<class>` with the limits. Err when the memory limit could not be set (the helper
/// then runs without a cgroup rather than with a half-built one). While helpers of the class run, their limit is left alone:
/// lowering `memory.max` under live use would make the kernel kill one of them.
pub fn make_cgroup(
    root: &Path,
    class: Class,
    limit_mb: u64,
    total_mb: u64,
) -> std::io::Result<PathBuf> {
    let parent = root.join(HELPERS_DIR);
    std::fs::create_dir_all(&parent)?;
    // Controllers have to be enabled one level up for the children to have the files. Already-enabled is fine.
    let _ = std::fs::write(root.join("cgroup.subtree_control"), "+memory");
    // All helpers together stay under a tenth of RAM (at least two classes' ceilings) and never use swap.
    let all = (total_mb / 10).max(2048).max(limit_mb);
    let _ = write_ok(&parent.join("memory.max"), &format!("{}", all * MIB));
    let _ = write_ok(&parent.join("memory.swap.max"), "0");
    for c in ["+memory", "+cpu", "+io"] {
        let _ = std::fs::write(parent.join("cgroup.subtree_control"), c);
    }
    let dir = parent.join(class.name());
    std::fs::create_dir_all(&dir)?;
    let in_use = std::fs::read_to_string(dir.join("cgroup.procs"))
        .map(|t| !t.trim().is_empty())
        .unwrap_or(false);
    let bytes = limit_mb * MIB;
    if !in_use || !dir.join("memory.max").exists() {
        // Only the hard limit, no `memory.high`: with no swap, anonymous memory cannot be reclaimed, so `memory.high` would not
        // stop a runaway helper, it would throttle it to a crawl until the timeout instead of failing it at once.
        std::fs::write(dir.join("memory.max"), bytes.to_string())?;
    }
    let _ = write_ok(&dir.join("memory.swap.max"), "0");
    let _ = write_ok(&dir.join("memory.oom.group"), "1");
    let _ = write_ok(&dir.join("cpu.weight"), "10");
    let _ = write_ok(&dir.join("io.weight"), "default 10");
    Ok(dir)
}

/// Decide, then build the limits. `Err` = do not start the helper.
pub fn admit_with(
    root: &Path,
    host: &HostMem,
    class: Class,
    user_cap_mb: u64,
) -> Result<Grant, Refusal> {
    let limit_mb = plan(class, host, user_cap_mb)?;
    let cgroup = make_cgroup(root, class, limit_mb, host.total_mb).ok();
    let kills_before = cgroup
        .as_ref()
        .and_then(|d| std::fs::read_to_string(d.join("memory.events")).ok())
        .map(|t| events_counter(&t, "oom_kill"))
        .unwrap_or(0);
    Ok(Grant {
        class,
        limit_mb,
        cgroup,
        kills_before,
    })
}

/// Limits without the refusal, for helpers that move data the operator asked for (backup and restore archivers): the memory limit
/// is the planned one, or the class's share of RAM when the host is short (the helper then fails cleanly at its own limit
/// instead of being refused, and it is still the first victim of any OOM).
pub fn limit_only_with(root: &Path, host: &HostMem, class: Class) -> Grant {
    let limit_mb = plan(class, host, 0).unwrap_or_else(|_| {
        (host.total_mb * class.share_permille() / 1000)
            .min(class.ceiling_mb())
            .max(class.floor_mb())
    });
    let cgroup = make_cgroup(root, class, limit_mb, host.total_mb).ok();
    let kills_before = cgroup
        .as_ref()
        .and_then(|d| std::fs::read_to_string(d.join("memory.events")).ok())
        .map(|t| events_counter(&t, "oom_kill"))
        .unwrap_or(0);
    Grant {
        class,
        limit_mb,
        cgroup,
        kills_before,
    }
}

/// [`limit_only_with`] on the real host.
pub fn limit_only(class: Class) -> Grant {
    limit_only_with(Path::new(CGROUP_ROOT), &read_host_mem(), class)
}

/// [`admit_with`] on the real host.
pub fn admit(class: Class, user_cap_mb: u64) -> Result<Grant, Refusal> {
    admit_with(Path::new(CGROUP_ROOT), &read_host_mem(), class, user_cap_mb)
}

/// Cap for the manager's own service cgroup in MiB: a quarter of RAM, at least 2 GiB, at most 16 GiB. A backstop only (the
/// per-helper cgroups are the tight limit); generous because container runtimes started by the manager may share the cgroup.
pub fn service_cap_mb(total_mb: u64) -> u64 {
    (total_mb / 4).clamp(2048, 16384)
}

/// `0::/openrc.horcrux-api` -> `openrc.horcrux-api`. Only a cgroup of its own that names horcrux is ever limited, never the
/// root or a shared slice (`/`, `/user.slice/...`).
pub fn own_service_cgroup(proc_self_cgroup: &str) -> Option<String> {
    let path = proc_self_cgroup
        .lines()
        .find_map(|l| l.strip_prefix("0::"))?
        .trim();
    let p = path.trim_start_matches('/');
    if p.is_empty()
        || p.contains("..")
        || !p.contains("horcrux")
        || p.contains("horcrux-vms")
        || p.contains("horcrux.lxc")
    {
        return None;
    }
    Some(p.to_string())
}

/// Give the manager's own cgroup a hard memory cap, so every helper it starts (also those no code wraps) is bounded by the
/// kernel's cgroup OOM killer, not the global one. Returns the cap when it was applied.
pub fn limit_own_cgroup(root: &Path, own: &str, total_mb: u64) -> Option<u64> {
    let dir = root.join(own);
    if !dir.is_dir() {
        return None;
    }
    let cap = service_cap_mb(total_mb);
    let bytes = (cap * MIB).to_string();
    let cur = std::fs::read_to_string(dir.join("memory.max")).unwrap_or_default();
    if cur.trim() == bytes || std::fs::write(dir.join("memory.max"), &bytes).is_err() {
        return None;
    }
    Some(cap)
}

#[cfg(test)]
mod tests {
    use super::*;

    const GB: u64 = 1024;

    fn azkaban_at_1_24() -> HostMem {
        // 31.5 GB host, 1.8 GB available, zram swap full.
        HostMem {
            total_mb: 31510,
            available_mb: 1893,
            swap_total_mb: 7877,
            swap_free_mb: 0,
            psi_some_avg10: None,
        }
    }

    #[test]
    fn the_test_memdir_is_read_in_a_debug_build_only() {
        let d = std::env::temp_dir().join(format!("hx-memdir-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(
            d.join("meminfo"),
            "MemTotal: 31510000 kB\nMemAvailable: 1893000 kB\nSwapTotal: 7877000 kB\nSwapFree: 0 kB\n",
        )
        .unwrap();
        std::fs::write(d.join("pressure_memory"), "some avg10=38.50 avg60=20.00 avg300=9.00 total=1\nfull avg10=1.00 avg60=0.00 avg300=0.00 total=0\n").unwrap();
        let v = d.clone().into_os_string();
        assert_eq!(test_memdir(Some(&v), true), Some(d.clone()));
        assert_eq!(
            test_memdir(Some(&v), false),
            None,
            "a release build never looks"
        );
        assert_eq!(test_memdir(None, true), None);
        assert_eq!(
            test_memdir(Some(std::ffi::OsStr::new("relative")), true),
            None
        );
        let h = read_host_mem_from(&d);
        assert_eq!(
            (h.total_mb, h.available_mb, h.swap_free_mb),
            (31510000 / 1024, 1893000 / 1024, 0)
        );
        assert_eq!(h.psi_some_avg10, Some(38.5));
        assert!(plan(Class::Scanner, &h, 0).is_err());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn full_swap_refuses_every_class() {
        for c in [Class::Scanner, Class::Archive, Class::Probe, Class::Convert] {
            assert!(
                matches!(
                    plan(c, &azkaban_at_1_24(), 0),
                    Err(Refusal::SwapFull { .. })
                ),
                "{c:?}"
            );
        }
    }

    #[test]
    fn little_available_memory_refuses_even_with_swap_free() {
        let h = HostMem {
            swap_free_mb: 7000,
            ..azkaban_at_1_24()
        };
        let e = plan(Class::Scanner, &h, 0).unwrap_err();
        assert!(matches!(e, Refusal::LowMemory { .. }), "{e:?}");
        assert!(e.to_string().starts_with("too little memory"));
    }

    #[test]
    fn healthy_host_gets_a_small_share_never_the_whole_spare() {
        let h = HostMem {
            total_mb: 31510,
            available_mb: 20 * GB,
            swap_total_mb: 7877,
            swap_free_mb: 7000,
            psi_some_avg10: Some(0.5),
        };
        let l = plan(Class::Scanner, &h, 0).unwrap();
        assert_eq!(l, 1575, "5% of RAM");
        assert!(l <= 2048);
        let big = HostMem {
            total_mb: 512 * GB,
            available_mb: 400 * GB,
            ..h
        };
        assert_eq!(
            plan(Class::Scanner, &big, 0).unwrap(),
            2048,
            "class ceiling"
        );
    }

    #[test]
    fn operator_cap_only_lowers() {
        let h = HostMem {
            total_mb: 31510,
            available_mb: 20 * GB,
            swap_total_mb: 0,
            swap_free_mb: 0,
            psi_some_avg10: None,
        };
        assert_eq!(plan(Class::Scanner, &h, 1024).unwrap(), 1024);
        assert_eq!(plan(Class::Scanner, &h, 99999).unwrap(), 1575);
        assert!(
            plan(Class::Scanner, &h, 100).is_err(),
            "a cap under the floor cannot run the scanner"
        );
    }

    #[test]
    fn spare_is_halved_and_reserve_is_kept() {
        // 8 GB host: reserve 1 GiB; 3 GiB available -> spare 2 GiB -> limit 1 GiB at most.
        let h = HostMem {
            total_mb: 8 * GB,
            available_mb: 3 * GB,
            swap_total_mb: 0,
            swap_free_mb: 0,
            psi_some_avg10: None,
        };
        assert_eq!(plan(Class::Convert, &h, 0).unwrap(), 245, "3% of 8 GB");
        assert_eq!(reserve_mb(8 * GB), 1024);
        assert_eq!(reserve_mb(64 * GB), 6553);
    }

    #[test]
    fn pressure_refuses() {
        let h = HostMem {
            total_mb: 31510,
            available_mb: 20 * GB,
            swap_total_mb: 0,
            swap_free_mb: 0,
            psi_some_avg10: Some(35.0),
        };
        assert!(matches!(
            plan(Class::Convert, &h, 0),
            Err(Refusal::Pressure { .. })
        ));
    }

    #[test]
    fn parses_proc_files() {
        let m = parse_meminfo("MemTotal: 32266240 kB\nMemFree: 1 kB\nMemAvailable: 1938432 kB\nSwapTotal: 8066660 kB\nSwapFree: 52 kB\n");
        assert_eq!(
            (m.total_mb, m.available_mb, m.swap_total_mb, m.swap_free_mb),
            (31510, 1893, 7877, 0)
        );
        let p = "some avg10=12.50 avg60=3.00 avg300=1.00 total=99\nfull avg10=4.00 avg60=1.00 avg300=0.00 total=9\n";
        assert_eq!(parse_psi_some_avg10(p), Some(12.5));
        assert_eq!(parse_psi_some_avg10(""), None);
    }

    #[test]
    fn class_cgroup_is_built_with_limits_and_reused() {
        let root = tempfile::tempdir().unwrap();
        let h = HostMem {
            total_mb: 31510,
            available_mb: 20 * GB,
            swap_total_mb: 7877,
            swap_free_mb: 7000,
            psi_some_avg10: None,
        };
        let g = admit_with(root.path(), &h, Class::Scanner, 1024).unwrap();
        let d = g.cgroup().expect("cgroup").to_path_buf();
        assert_eq!(d, root.path().join(HELPERS_DIR).join("scanner"));
        assert_eq!(
            std::fs::read_to_string(d.join("memory.max")).unwrap(),
            (1024 * MIB).to_string()
        );
        assert_eq!(
            std::fs::read_to_string(d.join("memory.swap.max")).unwrap(),
            "0"
        );
        assert_eq!(
            std::fs::read_to_string(d.join("memory.oom.group")).unwrap(),
            "1"
        );
        assert_eq!(std::fs::read_to_string(d.join("cpu.weight")).unwrap(), "10");
        assert_eq!(
            std::fs::read_to_string(d.join("io.weight")).unwrap(),
            "default 10"
        );
        let parent = root.path().join(HELPERS_DIR);
        assert_eq!(
            std::fs::read_to_string(parent.join("memory.swap.max")).unwrap(),
            "0"
        );
        assert_eq!(g.limit_mb, 1024);
        drop(g);
        assert!(d.exists(), "the class cgroup stays");
        // A second admit with another limit rewrites it while nothing runs ...
        let g2 = admit_with(root.path(), &h, Class::Scanner, 800).unwrap();
        assert_eq!(
            std::fs::read_to_string(d.join("memory.max")).unwrap(),
            (800 * MIB).to_string()
        );
        // ... and leaves it alone while a helper of the class is inside.
        std::fs::write(d.join("cgroup.procs"), "4242\n").unwrap();
        let _g3 = admit_with(root.path(), &h, Class::Scanner, 768).unwrap();
        assert_eq!(
            std::fs::read_to_string(d.join("memory.max")).unwrap(),
            (800 * MIB).to_string()
        );
        drop(g2);
    }

    #[test]
    fn data_movers_get_a_limit_even_when_the_host_is_short() {
        let root = tempfile::tempdir().unwrap();
        let g = limit_only_with(root.path(), &azkaban_at_1_24(), Class::Archive);
        assert_eq!(g.limit_mb, 1536, "5% of RAM, never refused");
        let d = g.cgroup().unwrap();
        assert_eq!(
            std::fs::read_to_string(d.join("memory.max")).unwrap(),
            (1536 * MIB).to_string()
        );
        assert_eq!(
            std::fs::read_to_string(d.join("memory.swap.max")).unwrap(),
            "0"
        );
        let tiny = HostMem {
            total_mb: 1024,
            ..azkaban_at_1_24()
        };
        assert_eq!(
            limit_only_with(root.path(), &tiny, Class::Archive).limit_mb,
            192,
            "never below the floor"
        );
    }

    #[test]
    fn refusal_builds_no_cgroup() {
        let root = tempfile::tempdir().unwrap();
        assert!(admit_with(root.path(), &azkaban_at_1_24(), Class::Scanner, 0).is_err());
        assert!(!root.path().join(HELPERS_DIR).exists());
    }

    #[test]
    fn a_kill_during_this_run_is_seen() {
        let root = tempfile::tempdir().unwrap();
        let h = HostMem {
            total_mb: 31510,
            available_mb: 20 * GB,
            swap_total_mb: 0,
            swap_free_mb: 0,
            psi_some_avg10: None,
        };
        let dir = root.path().join(HELPERS_DIR).join("scanner");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("memory.events"),
            "low 0\nhigh 0\nmax 9\noom 3\noom_kill 3\n",
        )
        .unwrap();
        let g = admit_with(root.path(), &h, Class::Scanner, 0).unwrap();
        assert!(!g.hit_limit(), "an old kill is not this run's");
        std::fs::write(
            dir.join("memory.events"),
            "low 0\nhigh 7\nmax 12\noom 4\noom_kill 4\n",
        )
        .unwrap();
        assert!(g.hit_limit());
    }

    #[test]
    fn own_cgroup_only_a_dedicated_horcrux_one() {
        assert_eq!(
            own_service_cgroup("0::/openrc.horcrux-api\n").as_deref(),
            Some("openrc.horcrux-api")
        );
        assert_eq!(
            own_service_cgroup("0::/system.slice/horcrux-api.service\n").as_deref(),
            Some("system.slice/horcrux-api.service")
        );
        assert_eq!(own_service_cgroup("0::/\n"), None);
        assert_eq!(
            own_service_cgroup("0::/user.slice/user-1000.slice/session-3.scope\n"),
            None
        );
        assert_eq!(own_service_cgroup("0::/horcrux-vms/dns-alpha\n"), None);
        assert_eq!(own_service_cgroup("0::/horcrux.lxc/weather\n"), None);
        assert_eq!(own_service_cgroup("1:name=x:/a\n"), None);
    }

    #[test]
    fn service_cap_is_a_quarter_with_bounds() {
        assert_eq!(service_cap_mb(31510), 7877);
        assert_eq!(service_cap_mb(4096), 2048);
        assert_eq!(service_cap_mb(512 * GB), 16384);
    }

    #[test]
    fn own_cgroup_limit_is_set_once_and_idempotent() {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(root.path().join("openrc.horcrux-api")).unwrap();
        assert_eq!(
            limit_own_cgroup(root.path(), "openrc.horcrux-api", 31510),
            Some(7877)
        );
        let d = root.path().join("openrc.horcrux-api");
        assert_eq!(
            std::fs::read_to_string(d.join("memory.max")).unwrap(),
            (7877 * MIB).to_string()
        );
        assert_eq!(
            limit_own_cgroup(root.path(), "openrc.horcrux-api", 31510),
            None,
            "already in place"
        );
        assert_eq!(limit_own_cgroup(root.path(), "missing", 31510), None);
    }
}
