//! Host memory headroom: `GET /api/nodes/memory` and the guard that keeps a hypervisor from being driven into a
//! silent reclaim livelock.
//!
//! The 2026 lesson: a host with no swap, a ZFS ARC allowed to take all of RAM and guests whose configured RAM filled the rest froze
//! with no panic, no OOM kill and no log line. So the manager
//!  * reports committed guest RAM against host RAM, the ARC, zram use and memory PSI, and warns when the host is overcommitted
//!    (`GET /api/nodes/memory`, shown on the host page);
//!  * bounds the ZFS ARC from RAM and the RAM configured for running guests (live through the module parameter, persisted in
//!    `/etc/modprobe.d/horcrux-zfs-arc.conf`; the live write is repeated at every manager start because on a root-on-ZFS host the
//!    initramfs loads zfs before modprobe.d is read);
//!  * makes sure zram is the swap of a server (never a disk swap: the manager creates none) by starting the image's `zram-swap`
//!    service when the host has no swap at all;
//!  * orders every guest for the OOM killer by priority (oom_score_adj): helpers (+1000, see `horcrux_common::helper_guard`),
//!    expendable lab guests (+500), all other guests and containers (+100), host programs (0), critical guests (-900);
//!    router and DNS guests are the last thing the kernel kills. Checked every 30 s, so a guest that just started is covered
//!    within half a minute, also containers;
//!  * puts a hard memory cap on the manager's own service cgroup, so any helper it starts is bounded (backstop).
//!
//! Override file `/etc/horcrux/memory.conf` (KEY=VALUE, `#` comments):
//!   `arc_max_mb=N`            fixed ARC ceiling (0 or absent = derived), `arc_manage=no` leaves the ARC alone,
//!   `zram_manage=no`          never start zram, `oom_manage=no` never touch oom_score_adj,
//!   `critical_guests=a,b`     guest ids or names protected (oom_score_adj -900),
//!   `expendable_guests=c,d`   guest ids or names the OOM killer takes first (+500); every other guest gets +100.
use crate::AppState;
use axum::{extract::State, routing::get, Json, Router};
use serde::Serialize;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

pub const CONF_PATH: &str = "/etc/horcrux/memory.conf";
pub const MODPROBE_PATH: &str = "/etc/modprobe.d/horcrux-zfs-arc.conf";
const MIB: u64 = 1024 * 1024;
const GIB: u64 = 1024 * MIB;
/// Host overhead kept out of the ARC budget: kernel, manager, QEMU's own memory above the guest RAM, page cache.
const HOST_RESERVE: u64 = 3 * GIB;
/// QEMU needs more than `-m`: device models, TCG/KVM structures. Counted per running guest.
const PER_GUEST_OVERHEAD: u64 = 256 * MIB;
const ARC_FLOOR: u64 = GIB;

pub fn routes() -> Router<Arc<AppState>> {
    Router::new().route("/api/nodes/memory", get(memory))
}

#[derive(Serialize, Default, Clone, Debug, PartialEq)]
pub struct Headroom {
    pub ram_total_mb: u64,
    pub ram_available_mb: u64,
    /// RAM configured for the guests that run now (the hard commitment).
    pub guests_committed_mb: u64,
    /// RAM the running guests really use (their resident memory), when metrics know it.
    pub guests_used_mb: Option<u64>,
    pub guests_running: usize,
    /// MemFree and the page cache (Buffers + Cached + reclaimable slab): with the ARC they make "cache".
    pub ram_free_mb: Option<u64>,
    pub page_cache_mb: Option<u64>,
    pub arc_size_mb: Option<u64>,
    /// The ARC's floor: only what is above it is given back.
    pub arc_min_mb: Option<u64>,
    pub arc_max_mb: Option<u64>,
    /// The ARC may grow to (nearly) all of RAM: nothing bounds it.
    pub arc_unbounded: bool,
    pub zram_total_mb: u64,
    pub zram_used_mb: u64,
    /// Swap that is not zram (a server must have none).
    pub disk_swap_mb: u64,
    pub psi_some_avg10: Option<f64>,
    pub psi_full_avg10: Option<f64>,
    /// Memory left after guests, ARC ceiling and reserve; negative = overcommitted.
    pub headroom_mb: i64,
    pub overcommitted: bool,
    pub warnings: Vec<String>,
}

#[derive(Default, Clone, Debug, PartialEq)]
pub struct Policy {
    pub arc_max_mb: u64,
    pub arc_manage: bool,
    pub zram_manage: bool,
    pub oom_manage: bool,
    pub critical: Vec<String>,
    pub expendable: Vec<String>,
}

pub fn parse_policy(text: &str) -> Policy {
    let mut p = Policy {
        arc_manage: true,
        zram_manage: true,
        oom_manage: true,
        ..Default::default()
    };
    let no = |v: &str| matches!(v, "no" | "false" | "0" | "off");
    let list = |v: &str| {
        v.split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
    };
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('#') {
            continue;
        }
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        let v = v.trim().trim_matches('"');
        match k.trim() {
            "arc_max_mb" => p.arc_max_mb = v.parse().unwrap_or(0),
            "arc_manage" => p.arc_manage = !no(v),
            "zram_manage" => p.zram_manage = !no(v),
            "oom_manage" => p.oom_manage = !no(v),
            "critical_guests" => p.critical = list(v),
            "expendable_guests" => p.expendable = list(v),
            _ => {}
        }
    }
    p
}

/// ZFS ARC ceiling in bytes: what is left of RAM after the running guests (plus QEMU overhead) and a host reserve, but never
/// above a quarter of RAM and never below 1 GiB. `override_mb` (non-zero) wins. A host with no guests gets the quarter.
pub fn arc_max_bytes(ram: u64, guests_committed: u64, running: usize, override_mb: u64) -> u64 {
    if override_mb > 0 {
        return (override_mb * MIB).max(ARC_FLOOR);
    }
    let used = guests_committed + running as u64 * PER_GUEST_OVERHEAD + HOST_RESERVE;
    let left = ram.saturating_sub(used);
    left.min(ram / 4).max(ARC_FLOOR)
}

pub fn parse_meminfo(text: &str) -> (u64, u64) {
    let get = |key: &str| {
        text.lines()
            .find_map(|l| l.strip_prefix(key))
            .and_then(|r| r.split_whitespace().next())
            .and_then(|n| n.parse::<u64>().ok())
            .unwrap_or(0)
            * 1024
    };
    (get("MemTotal:"), get("MemAvailable:"))
}

/// (size, c_max) of the ARC in bytes.
pub fn parse_arcstats(text: &str) -> Option<(u64, u64)> {
    let f = |name: &str| {
        text.lines().find_map(|l| {
            let mut it = l.split_whitespace();
            (it.next()? == name).then(|| it.nth(1)?.parse::<u64>().ok())?
        })
    };
    Some((f("size")?, f("c_max")?))
}

/// (zram bytes, disk-swap bytes, zram used bytes) from /proc/swaps.
pub fn parse_swaps(text: &str) -> (u64, u64, u64) {
    let (mut zram, mut disk, mut used) = (0, 0, 0);
    for l in text.lines().skip(1) {
        let c: Vec<&str> = l.split_whitespace().collect();
        if c.len() < 4 {
            continue;
        }
        let size = c[2].parse::<u64>().unwrap_or(0) * 1024;
        if c[0].starts_with("/dev/zram") {
            zram += size;
            used += c[3].parse::<u64>().unwrap_or(0) * 1024;
        } else {
            disk += size;
        }
    }
    (zram, disk, used)
}

/// (some avg10, full avg10) of /proc/pressure/memory.
pub fn parse_psi(text: &str) -> (Option<f64>, Option<f64>) {
    let avg = |kind: &str| {
        text.lines()
            .find(|l| l.starts_with(kind))
            .and_then(|l| l.split_whitespace().find_map(|t| t.strip_prefix("avg10=")))
            .and_then(|v| v.parse::<f64>().ok())
    };
    (avg("some"), avg("full"))
}

/// Pure evaluation: fills headroom, overcommit and the warnings.
pub fn evaluate(mut h: Headroom, is_server: bool) -> Headroom {
    let arc_ceiling = h.arc_max_mb.unwrap_or(0).min(h.ram_total_mb);
    h.headroom_mb = h.ram_total_mb as i64
        - h.guests_committed_mb as i64
        - (h.guests_running as u64 * PER_GUEST_OVERHEAD / MIB) as i64
        - arc_ceiling as i64
        - (HOST_RESERVE / MIB) as i64;
    h.overcommitted = h.headroom_mb < 0;
    if h.overcommitted {
        h.warnings.push(format!(
            "memory overcommitted: running guests {} MB + ARC ceiling {} MB + host reserve exceed {} MB RAM by {} MB",
            h.guests_committed_mb, arc_ceiling, h.ram_total_mb, -h.headroom_mb
        ));
    }
    if h.arc_unbounded {
        h.warnings
            .push("ZFS ARC is unbounded (zfs_arc_max covers nearly all of RAM)".into());
    }
    if is_server && h.zram_total_mb == 0 {
        h.warnings
            .push("no zram swap on a server (the only swap a server may have)".into());
    }
    if is_server && h.disk_swap_mb > 0 {
        h.warnings.push(
            "disk swap is active on a server (heavy disk I/O stalls the host); use zram only"
                .into(),
        );
    }
    // MemAvailable does not count the ZFS ARC, which is given back on demand: it is not a shortage.
    let can_give = h.ram_available_mb
        + h.arc_size_mb
            .unwrap_or(0)
            .saturating_sub(h.arc_min_mb.unwrap_or(0));
    if h.ram_total_mb > 0 && can_give * 100 / h.ram_total_mb < 10 {
        h.warnings.push(format!(
            "available memory is {} MB (under 10% of RAM)",
            can_give
        ));
    }
    if h.psi_some_avg10.unwrap_or(0.0) >= 10.0 || h.psi_full_avg10.unwrap_or(0.0) >= 1.0 {
        h.warnings
            .push("memory pressure (PSI) is high: the host is stalling on reclaim".into());
    }
    h
}

fn read(p: &str) -> String {
    std::fs::read_to_string(p).unwrap_or_default()
}

fn policy() -> Policy {
    parse_policy(&read(CONF_PATH))
}

/// RAM (MB) configured for the running guests: (sum, count).
async fn committed(state: &Arc<AppState>) -> (u64, usize) {
    use horcrux_common::VmStatus;
    let mut sum = 0;
    let mut n = 0;
    for vm in state.vm_manager.list_vms().await {
        if vm.status == VmStatus::Running {
            sum += vm.memory;
            n += 1;
        }
    }
    (sum, n)
}

/// (MemFree, Buffers + Cached + SReclaimable) in bytes.
pub fn parse_free_and_cache(text: &str) -> (u64, u64) {
    let get = |key: &str| {
        text.lines()
            .find_map(|l| l.strip_prefix(key))
            .and_then(|r| r.split_whitespace().next())
            .and_then(|n| n.parse::<u64>().ok())
            .unwrap_or(0)
            * 1024
    };
    (
        get("MemFree:"),
        get("Buffers:") + get("Cached:") + get("SReclaimable:"),
    )
}

pub fn snapshot(guests_mb: u64, running: usize) -> Headroom {
    let meminfo = read("/proc/meminfo");
    let (ram, avail) = parse_meminfo(&meminfo);
    let (free, page_cache) = parse_free_and_cache(&meminfo);
    let arc = parse_arcstats(&read("/proc/spl/kstat/zfs/arcstats"));
    let arc_min =
        horcrux_common::memory::parse_arc(&read("/proc/spl/kstat/zfs/arcstats")).map(|a| a.c_min);
    let (zram, disk, zused) = parse_swaps(&read("/proc/swaps"));
    let (some, full) = parse_psi(&read("/proc/pressure/memory"));
    let h = Headroom {
        ram_total_mb: ram / MIB,
        ram_available_mb: avail / MIB,
        guests_committed_mb: guests_mb,
        guests_running: running,
        ram_free_mb: Some(free / MIB),
        page_cache_mb: Some(page_cache / MIB),
        arc_size_mb: arc.map(|a| a.0 / MIB),
        arc_min_mb: arc_min.map(|m| m / MIB),
        arc_max_mb: arc.map(|a| a.1 / MIB),
        arc_unbounded: arc.is_some_and(|a| ram > 0 && a.1 >= ram / 10 * 9),
        zram_total_mb: zram / MIB,
        zram_used_mb: zused / MIB,
        disk_swap_mb: disk / MIB,
        psi_some_avg10: some,
        psi_full_avg10: full,
        ..Default::default()
    };
    // a Horcrux host is a server: zram is its only swap
    evaluate(h, true)
}

async fn memory(State(state): State<Arc<AppState>>) -> Json<Headroom> {
    let (mb, n) = committed(&state).await;
    let mut h = snapshot(mb, n);
    h.guests_used_mb = guests_used_mb(&state).await;
    Json(h)
}

/// RAM the running guests really use: the sum of their last measured memory use. `None` when no running guest
/// has been measured yet (then the page falls back to the configured RAM).
async fn guests_used_mb(state: &Arc<AppState>) -> Option<u64> {
    use horcrux_common::VmStatus;
    let running: std::collections::HashSet<String> = state
        .vm_manager
        .list_vms()
        .await
        .into_iter()
        .filter(|v| v.status == VmStatus::Running)
        .map(|v| v.id)
        .collect();
    if running.is_empty() {
        return Some(0);
    }
    let mut sum = 0u64;
    let mut seen = 0usize;
    for m in state.monitoring_manager.list_vm_metrics().await {
        if running.contains(&m.id) {
            sum += m.memory.used_bytes;
            seen += 1;
        }
    }
    (seen == running.len()).then_some(sum / MIB)
}

fn zfs_param(name: &str) -> String {
    format!("/sys/module/zfs/parameters/{name}")
}

/// Bound the ARC live and persist the module option. Returns the ceiling applied (bytes).
pub fn apply_arc(guests_mb: u64, running: usize, pol: &Policy) -> Option<u64> {
    if !pol.arc_manage || !Path::new(&zfs_param("zfs_arc_max")).exists() {
        return None;
    }
    let (ram, _) = parse_meminfo(&read("/proc/meminfo"));
    let max = arc_max_bytes(ram, guests_mb * MIB, running, pol.arc_max_mb);
    let min = (max / 3).min(2 * GIB);
    let cur_max: u64 = read(&zfs_param("zfs_arc_max")).trim().parse().unwrap_or(0);
    let cur_eff = parse_arcstats(&read("/proc/spl/kstat/zfs/arcstats")).map(|a| a.1);
    if cur_max != max || cur_eff != Some(max) {
        // min first when lowering, max first when raising: the kernel refuses min > max
        let _ = std::fs::write(zfs_param("zfs_arc_min"), min.to_string());
        let _ = std::fs::write(zfs_param("zfs_arc_max"), max.to_string());
        let _ = std::fs::write(zfs_param("zfs_arc_min"), min.to_string());
    }
    let want = format!(
        "# written by horcrux-api (memory guard); override in {CONF_PATH}\noptions zfs zfs_arc_max={max}\noptions zfs zfs_arc_min={min}\n"
    );
    if read(MODPROBE_PATH) != want && Path::new("/etc/modprobe.d").is_dir() {
        let _ = std::fs::write(MODPROBE_PATH, want);
    }
    Some(max)
}

/// Server with no swap at all: start the image's zram-swap service (OpenRC or systemd). Never creates disk swap.
pub fn ensure_zram(pol: &Policy) -> bool {
    if !pol.zram_manage
        || !read("/proc/swaps")
            .lines()
            .nth(1)
            .is_none_or(|l| l.is_empty())
    {
        return false;
    }
    let ok = |c: &str, a: &[&str]| {
        std::process::Command::new(c)
            .args(a)
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
    };
    if Path::new("/run/systemd/system").exists() {
        ok("systemctl", &["start", "zram-swap.service"])
    } else {
        ok("rc-service", &["zram-swap", "start"])
    }
}

/// Scheduler directories for one guest: its cgroup (OpenRC `horcrux-vms/<id>`, systemd `horcrux-vms.slice/horcrux-vm-<id>-*.scope`).
fn guest_dirs(id: &str) -> Vec<std::path::PathBuf> {
    if id.is_empty() || id.contains('/') || id == "." || id == ".." {
        return Vec::new();
    }
    let root = Path::new("/sys/fs/cgroup");
    let mut dirs = vec![root.join("horcrux-vms").join(id)];
    if let Ok(rd) = std::fs::read_dir(root.join("horcrux-vms.slice")) {
        for e in rd.flatten() {
            let n = e.file_name().to_string_lossy().to_string();
            if n.starts_with(&format!("horcrux-vm-{id}-")) {
                dirs.push(e.path());
            }
        }
    }
    dirs
}

// Host scheduler weights only. Never change the guest or its disk configuration.
fn prioritize_critical(dir: &Path) {
    for (file, target) in [("cpu.weight", "10000"), ("io.weight", "default 10000")] {
        let path = dir.join(file);
        let Ok(current) = std::fs::read_to_string(&path) else {
            continue;
        };
        if current.lines().next() == Some(target) {
            continue;
        }
        if let Err(err) = std::fs::write(&path, target) {
            tracing::warn!(?path, %err, "cannot prioritize critical guest");
        }
    }
}

fn guest_pids(id: &str) -> Vec<u32> {
    guest_dirs(id)
        .iter()
        .flat_map(|d| {
            read(&d.join("cgroup.procs").to_string_lossy())
                .lines()
                .filter_map(|l| l.parse().ok())
                .collect::<Vec<u32>>()
        })
        .collect()
}

pub const ADJ_CRITICAL: i32 = -900;
pub const ADJ_EXPENDABLE: i32 = 500;
/// Guests and containers nobody named: after the helpers and lab guests, before the host's own programs.
pub const ADJ_NORMAL: i32 = 100;

/// The OOM priority of one guest: critical (router, DNS) -900, expendable 500, everything else 100.
pub fn adj_for(id: &str, name: &str, pol: &Policy) -> i32 {
    let hit = |l: &[String]| l.iter().any(|x| x == id || x == name);
    if hit(&pol.critical) {
        ADJ_CRITICAL
    } else if hit(&pol.expendable) {
        ADJ_EXPENDABLE
    } else {
        ADJ_NORMAL
    }
}

/// Every process below a cgroup directory (LXC keeps the payload in a sub-cgroup).
fn procs_below(dir: &Path, depth: u8) -> Vec<u32> {
    let mut v: Vec<u32> = read(&dir.join("cgroup.procs").to_string_lossy())
        .lines()
        .filter_map(|l| l.parse().ok())
        .collect();
    if depth > 0 {
        if let Ok(rd) = std::fs::read_dir(dir) {
            for e in rd.flatten() {
                if e.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                    v.extend(procs_below(&e.path(), depth - 1));
                }
            }
        }
    }
    v
}

/// Containers kept by the manager: `<cgroup root>/horcrux.lxc/<name>` -> (name, processes).
fn container_procs(root: &Path) -> Vec<(String, Vec<u32>)> {
    let Ok(rd) = std::fs::read_dir(root.join("horcrux.lxc")) else {
        return Vec::new();
    };
    rd.flatten()
        .filter(|e| e.file_type().map(|t| t.is_dir()).unwrap_or(false))
        .map(|e| {
            (
                e.file_name().to_string_lossy().to_string(),
                procs_below(&e.path(), 4),
            )
        })
        .collect()
}

fn set_adj(pid: u32, adj: i32) -> bool {
    let p = format!("/proc/{pid}/oom_score_adj");
    read(&p).trim() != adj.to_string() && std::fs::write(&p, adj.to_string()).is_ok()
}

// Only the OpenRC subtree belongs to Horcrux. The root and systemd
// hierarchy are administered by the init system.
fn delegate_guest_weights(root: &Path) {
    let control = root.join("cgroup.subtree_control");
    let Ok(enabled) = std::fs::read_to_string(&control) else {
        return;
    };
    let available = std::fs::read_to_string(root.join("cgroup.controllers")).unwrap_or_default();
    for controller in ["cpu", "io"] {
        if !available.split_whitespace().any(|c| c == controller)
            || enabled.split_whitespace().any(|c| c == controller)
        {
            continue;
        }
        if let Err(error) = std::fs::write(&control, format!("+{controller}")) {
            tracing::warn!(controller, %error, "cannot delegate guest scheduling controller");
        }
    }
}

pub async fn apply_oom(state: &Arc<AppState>, pol: &Policy) -> usize {
    if !pol.oom_manage {
        return 0;
    }
    if !pol.critical.is_empty() {
        delegate_guest_weights(Path::new("/sys/fs/cgroup/horcrux-vms"));
    }
    let mut n = 0;
    for vm in state.vm_manager.list_vms().await {
        if vm.status != horcrux_common::VmStatus::Running {
            continue;
        }
        let adj = adj_for(&vm.id, &vm.name, pol);
        if adj == ADJ_CRITICAL {
            for dir in guest_dirs(&vm.id) {
                prioritize_critical(&dir);
            }
        }
        for pid in guest_pids(&vm.id) {
            if set_adj(pid, adj) {
                n += 1;
            }
        }
    }
    for (name, pids) in container_procs(Path::new("/sys/fs/cgroup")) {
        let adj = adj_for(&name, &name, pol);
        for pid in pids {
            if set_adj(pid, adj) {
                n += 1;
            }
        }
    }
    n
}

/// Start-up and every five minutes: the guard. Idempotent, never fails the manager.
pub fn spawn(state: Arc<AppState>) {
    tokio::spawn(async move {
        loop {
            let pol = policy();
            let (mb, n) = committed(&state).await;
            let st = state.clone();
            let _ = tokio::task::spawn_blocking(move || {
                let _ = &st;
                if ensure_zram(&pol) {
                    tracing::info!("memory guard: started zram swap (host had no swap)");
                }
                if let Some(m) = apply_arc(mb, n, &pol) {
                    tracing::debug!("memory guard: ZFS ARC ceiling {} MB", m / MIB);
                }
            })
            .await;
            let h = snapshot(mb, n);
            for w in &h.warnings {
                tracing::warn!("memory headroom: {w}");
            }
            tokio::time::sleep(Duration::from_secs(300)).await;
        }
    });
}

/// Every 30 s: OOM priorities of guests and containers (a guest that has just started is covered within half a minute) and
/// the manager's own cgroup cap. Idempotent, never fails the manager.
pub fn spawn_oom_guard(state: Arc<AppState>) {
    tokio::spawn(async move {
        let mut capped = false;
        loop {
            let pol = policy();
            let changed = apply_oom(&state, &pol).await;
            if changed > 0 {
                tracing::info!("memory guard: set oom_score_adj on {changed} guest process(es)");
            }
            if pol.oom_manage {
                let total_mb = parse_meminfo(&read("/proc/meminfo")).0 / MIB;
                let own =
                    horcrux_common::helper_guard::own_service_cgroup(&read("/proc/self/cgroup"));
                if let Some(own) = own {
                    if let Some(cap) = horcrux_common::helper_guard::limit_own_cgroup(
                        Path::new("/sys/fs/cgroup"),
                        &own,
                        total_mb,
                    ) {
                        tracing::info!("memory guard: manager cgroup {own} limited to {cap} MB (backstop for helper programs)");
                        capped = true;
                    }
                } else if !capped {
                    tracing::debug!(
                        "memory guard: manager is not in a cgroup of its own; no service cap"
                    );
                    capped = true;
                }
            }
            tokio::time::sleep(Duration::from_secs(30)).await;
        }
    });
}

/// Once a minute: the four parts of the memory card (`node.mem.guests|programs|cache|free`, MiB) go into the metrics history,
/// so the overview can draw them over 1 h, 24 h and 7 d. Uses the same split as the card.
pub fn spawn_history(state: Arc<AppState>) {
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_secs(60));
        loop {
            tick.tick().await;
            let (mb, n) = committed(&state).await;
            let h = snapshot(mb, n);
            let used = guests_used_mb(&state).await;
            let s = history_split(&h, used);
            state
                .monitoring_manager
                .record_node_values(
                    chrono::Utc::now().timestamp(),
                    &[
                        ("mem.guests", s.guests_mb as f64),
                        ("mem.programs", s.programs_mb as f64),
                        ("mem.cache", s.cache_mb as f64),
                        ("mem.free", s.free_mb as f64),
                    ],
                )
                .await;
        }
    });
}

/// The card's split for a snapshot (guests = their resident memory when known, else their configured RAM).
fn history_split(h: &Headroom, used: Option<u64>) -> horcrux_common::memory::MemSplit {
    horcrux_common::memory::split(horcrux_common::memory::MemInput {
        total_mb: h.ram_total_mb,
        available_mb: h.ram_available_mb,
        free_mb: h.ram_free_mb,
        arc_size_mb: h.arc_size_mb,
        arc_min_mb: h.arc_min_mb.unwrap_or(0),
        page_cache_mb: h.page_cache_mb,
        guests_mb: used.unwrap_or(h.guests_committed_mb),
        refused: false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn history_split_adds_up_to_the_total() {
        let h = Headroom {
            ram_total_mb: 31_466,
            ram_available_mb: 22_080,
            guests_committed_mb: 1_536,
            ram_free_mb: Some(13_253),
            page_cache_mb: Some(10_206),
            ..Default::default()
        };
        let s = history_split(&h, Some(306));
        assert_eq!(s.guests_mb + s.programs_mb + s.cache_mb + s.free_mb, 31_466);
        assert_eq!(s.guests_mb, 306);
        assert_eq!(s.free_mb, 13_253);
        assert_eq!(s.cache_mb, 10_206);
        // no resident figure known: the configured RAM stands in
        assert_eq!(history_split(&h, None).guests_mb, 1_536);
    }

    #[test]
    fn arc_is_bounded_by_guests_and_a_quarter_of_ram() {
        // 31.5 GiB host, 18 GiB of guests in 7 VMs: ~8 GiB left of which the quarter cap (7.9) is the ceiling
        let a = arc_max_bytes(31_500 * MIB, 18 * GIB, 7, 0);
        assert!((6 * GIB..=8 * GIB).contains(&a), "{a}");
        // guests fill the host: floor of 1 GiB
        assert_eq!(arc_max_bytes(16 * GIB, 15 * GIB, 3, 0), GIB);
        // no guests: a quarter of RAM
        assert_eq!(arc_max_bytes(32 * GIB, 0, 0, 0), 8 * GIB);
        // operator override wins (and keeps the floor)
        assert_eq!(arc_max_bytes(32 * GIB, 0, 0, 12288), 12 * GIB);
        assert_eq!(arc_max_bytes(32 * GIB, 0, 0, 100), GIB);
    }

    #[test]
    fn policy_file_parses() {
        let p = parse_policy(
            "# c\narc_max_mb=6144\narc_manage=no\ncritical_guests=r1, dns-a\nexpendable_guests=lab\nbogus\n",
        );
        assert_eq!(p.arc_max_mb, 6144);
        assert!(!p.arc_manage && p.zram_manage && p.oom_manage);
        assert_eq!(p.critical, vec!["r1", "dns-a"]);
        assert_eq!(adj_for("x", "dns-a", &p), -900);
        assert_eq!(adj_for("lab", "y", &p), 500);
        assert_eq!(
            adj_for("o", "o", &p),
            100,
            "unlisted guests are ordinary, ahead of host programs"
        );
        assert!(parse_policy("").arc_manage);
    }

    #[test]
    fn zfs_cache_is_not_a_shortage() {
        // 62 GiB host; MemAvailable says 5 GiB (the ARC is not in it) but 12.2 GiB of ARC is freeable
        let h = evaluate(
            Headroom {
                ram_total_mb: 62 * 1024,
                ram_available_mb: 5 * 1024,
                arc_size_mb: Some(12_493),
                arc_min_mb: Some(1024),
                arc_max_mb: Some(12_493),
                zram_total_mb: 100,
                ..Default::default()
            },
            true,
        );
        assert!(
            !h.warnings.iter().any(|w| w.contains("under 10%")),
            "{:?}",
            h.warnings
        );
        let no_zfs = evaluate(
            Headroom {
                ram_total_mb: 62 * 1024,
                ram_available_mb: 5 * 1024,
                zram_total_mb: 100,
                ..Default::default()
            },
            true,
        );
        assert!(no_zfs.warnings.iter().any(|w| w.contains("under 10%")));
    }

    #[test]
    fn free_and_cache_parse() {
        let t = "MemTotal: 100 kB\nMemFree: 10 kB\nMemAvailable: 40 kB\nBuffers: 2 kB\nCached: 20 kB\nSReclaimable: 3 kB\n";
        assert_eq!(parse_free_and_cache(t), (10 * 1024, 25 * 1024));
    }

    #[test]
    fn kernel_files_parse() {
        assert_eq!(
            parse_meminfo("MemTotal:  1000 kB\nMemFree: 1 kB\nMemAvailable: 400 kB\n"),
            (1000 * 1024, 400 * 1024)
        );
        let arc = "c_min 4 100\nc_max 4 31967342592\nsize 4 6891731312\n";
        assert_eq!(parse_arcstats(arc), Some((6891731312, 31967342592)));
        let sw = "Filename Type Size Used Priority\n/dev/zram0 partition 8066048 1024 100\n/dev/dm-0 partition 2048 0 1\n";
        assert_eq!(parse_swaps(sw), (8066048 * 1024, 2048 * 1024, 1024 * 1024));
        let psi = "some avg10=12.50 avg60=1.00 avg300=0.10 total=5\nfull avg10=0.00 avg60=0.00 avg300=0.00 total=0\n";
        assert_eq!(parse_psi(psi), (Some(12.5), Some(0.0)));
    }

    #[test]
    fn the_frozen_host_shape_warns() {
        // 31.5 GiB, ARC allowed 100%, 18 GiB guests (7 running), no swap: every warning that would have flagged it
        let h = evaluate(
            Headroom {
                ram_total_mb: 31_500,
                ram_available_mb: 2_000,
                guests_committed_mb: 18_432,
                guests_running: 7,
                arc_size_mb: Some(6_900),
                arc_max_mb: Some(31_500),
                arc_unbounded: true,
                psi_some_avg10: Some(40.0),
                ..Default::default()
            },
            true,
        );
        assert!(h.overcommitted && h.headroom_mb < 0);
        let all = h.warnings.join("|");
        // "under 10%" is not expected: 6.9 GiB of that host's ARC is freeable, so it is not counted as short
        // (the overcommit, unbounded-ARC and PSI warnings are what flag this host)
        for k in ["overcommitted", "unbounded", "no zram", "PSI"] {
            assert!(all.contains(k), "{k} missing in {all}");
        }
    }

    #[test]
    fn a_healthy_host_is_quiet() {
        let h = evaluate(
            Headroom {
                ram_total_mb: 31_500,
                ram_available_mb: 9_000,
                guests_committed_mb: 18_432,
                guests_running: 7,
                arc_max_mb: Some(6_144),
                zram_total_mb: 7_877,
                psi_some_avg10: Some(0.0),
                psi_full_avg10: Some(0.0),
                ..Default::default()
            },
            true,
        );
        assert!(!h.overcommitted, "{h:?}");
        assert!(h.warnings.is_empty(), "{:?}", h.warnings);
    }

    #[test]
    fn disk_swap_on_a_server_warns() {
        let h = evaluate(
            Headroom {
                ram_total_mb: 8000,
                ram_available_mb: 4000,
                arc_max_mb: None,
                zram_total_mb: 100,
                disk_swap_mb: 4096,
                ..Default::default()
            },
            true,
        );
        assert!(h.warnings.iter().any(|w| w.contains("disk swap")));
    }
}
