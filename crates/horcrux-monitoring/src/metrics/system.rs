//! Real system metrics collection
//! Reads from /proc filesystem for accurate node metrics
use std::fs;
use std::io;

/// CPU statistics from /proc/stat
#[derive(Debug, Clone)]
pub struct CpuStats {
    pub user: u64,
    pub nice: u64,
    pub system: u64,
    pub idle: u64,
    pub iowait: u64,
    pub irq: u64,
    pub softirq: u64,
    pub steal: u64,
}

impl CpuStats {
    /// Calculate total CPU time
    pub fn total(&self) -> u64 {
        self.user
            + self.nice
            + self.system
            + self.idle
            + self.iowait
            + self.irq
            + self.softirq
            + self.steal
    }

    /// Calculate idle time
    pub fn idle_time(&self) -> u64 {
        self.idle + self.iowait
    }

    /// Calculate usage percentage between two samples
    pub fn usage_percent(&self, prev: &CpuStats) -> f64 {
        let total_delta = self.total().saturating_sub(prev.total());
        let idle_delta = self.idle_time().saturating_sub(prev.idle_time());

        if total_delta == 0 {
            return 0.0;
        }

        let used_delta = total_delta - idle_delta;
        (used_delta as f64 / total_delta as f64) * 100.0
    }
}

/// Read CPU stats from /proc/stat
pub fn read_cpu_stats() -> io::Result<CpuStats> {
    let content = fs::read_to_string("/proc/stat")?;

    for line in content.lines() {
        if line.starts_with("cpu ") {
            let parts: Vec<&str> = line.split_whitespace().collect();
            if parts.len() >= 9 {
                return Ok(CpuStats {
                    user: parts[1].parse().unwrap_or(0),
                    nice: parts[2].parse().unwrap_or(0),
                    system: parts[3].parse().unwrap_or(0),
                    idle: parts[4].parse().unwrap_or(0),
                    iowait: parts[5].parse().unwrap_or(0),
                    irq: parts[6].parse().unwrap_or(0),
                    softirq: parts[7].parse().unwrap_or(0),
                    steal: parts[8].parse().unwrap_or(0),
                });
            }
        }
    }

    Err(io::Error::new(
        io::ErrorKind::NotFound,
        "CPU stats not found",
    ))
}

/// Memory statistics from /proc/meminfo
#[derive(Debug, Clone)]
pub struct MemoryStats {
    pub total: u64,
    pub free: u64,
    pub available: u64,
    pub buffers: u64,
    pub cached: u64,
}

impl MemoryStats {
    /// Calculate used memory
    pub fn used(&self) -> u64 {
        self.total
            .saturating_sub(self.free + self.buffers + self.cached)
    }

    /// Calculate usage percentage
    pub fn usage_percent(&self) -> f64 {
        if self.total == 0 {
            return 0.0;
        }
        (self.used() as f64 / self.total as f64) * 100.0
    }
}

/// Read memory stats from /proc/meminfo
pub fn read_memory_stats() -> io::Result<MemoryStats> {
    let content = fs::read_to_string("/proc/meminfo")?;

    let mut total = 0;
    let mut free = 0;
    let mut available = 0;
    let mut buffers = 0;
    let mut cached = 0;

    for line in content.lines() {
        let parts: Vec<&str> = line.split_whitespace().collect();
        if parts.len() >= 2 {
            let value: u64 = parts[1].parse().unwrap_or(0) * 1024; // Convert KB to bytes

            match parts[0] {
                "MemTotal:" => total = value,
                "MemFree:" => free = value,
                "MemAvailable:" => available = value,
                "Buffers:" => buffers = value,
                "Cached:" => cached = value,
                _ => {}
            }
        }
    }

    Ok(MemoryStats {
        total,
        free,
        available,
        buffers,
        cached,
    })
}

/// Memory in use from a /proc/meminfo snapshot: MemTotal - MemAvailable
/// (what the kernel can't hand to a new workload without reclaim/swap).
/// Falls back to total - free - buffers - cached on kernels without
/// MemAvailable.
pub fn memory_in_use(mem: &MemoryStats) -> u64 {
    if mem.available > 0 {
        mem.total.saturating_sub(mem.available)
    } else {
        mem.used()
    }
}

/// "No limit" as cgroup v1 reports it (page-rounded i64::MAX) and anything
/// above it.
const CGROUP_V1_UNLIMITED: u64 = 0x7FFF_FFFF_FFFF_F000;

fn read_u64(p: &std::path::Path) -> Option<u64> {
    std::fs::read_to_string(p).ok()?.trim().parse().ok()
}

fn stat_field(p: &std::path::Path, key: &str) -> u64 {
    std::fs::read_to_string(p)
        .ok()
        .and_then(|s| {
            s.lines().find_map(|l| {
                let (k, v) = l.split_once(' ')?;
                (k == key).then(|| v.trim().parse().ok()).flatten()
            })
        })
        .unwrap_or(0)
}

/// This process's cgroup memory limit and usage (bytes), when it runs
/// under a limit: cgroup v2 `memory.max` (the smallest one up the
/// hierarchy) / `memory.current`, or v1 `memory.limit_in_bytes` /
/// `memory.usage_in_bytes`; usage excludes inactive page cache like
/// MemAvailable does. `root` is the cgroup mount (/sys/fs/cgroup),
/// `self_cgroup` the text of /proc/self/cgroup. `None` = no limit.
pub fn cgroup_memory(root: &std::path::Path, self_cgroup: &str) -> Option<(u64, u64)> {
    // cgroup v2: "0::/path"
    if let Some(path) = self_cgroup.lines().find_map(|l| l.strip_prefix("0::")) {
        let mut dir = root.join(path.trim().trim_start_matches('/'));
        if !dir.join("memory.max").exists() {
            dir = root.to_path_buf(); // cgroup namespace: we are at the root
        }
        let mut limit: Option<u64> = None;
        let mut d = dir.clone();
        loop {
            if let Some(v) = read_u64(&d.join("memory.max")) {
                limit = Some(limit.map_or(v, |l: u64| l.min(v)));
            }
            if d == root || !d.pop() || !d.starts_with(root) {
                break;
            }
        }
        let limit = limit?;
        let current = read_u64(&dir.join("memory.current"))?;
        let inactive = stat_field(&dir.join("memory.stat"), "inactive_file");
        return Some((limit, current.saturating_sub(inactive).min(limit)));
    }
    // cgroup v1: "N:memory:/path" (or "N:...,memory,...:/path")
    let path = self_cgroup.lines().find_map(|l| {
        let mut parts = l.splitn(3, ':');
        let (_, ctrls, path) = (parts.next()?, parts.next()?, parts.next()?);
        ctrls.split(',').any(|c| c == "memory").then_some(path)
    })?;
    let base = root.join("memory");
    let mut dir = base.join(path.trim().trim_start_matches('/'));
    if !dir.join("memory.limit_in_bytes").exists() {
        dir = base;
    }
    let limit = read_u64(&dir.join("memory.limit_in_bytes"))?;
    if limit >= CGROUP_V1_UNLIMITED {
        return None;
    }
    let usage = read_u64(&dir.join("memory.usage_in_bytes"))?;
    let inactive = stat_field(&dir.join("memory.stat"), "total_inactive_file");
    Some((limit, usage.saturating_sub(inactive).min(limit)))
}

/// Host memory (total, in use), narrowed to this process's cgroup limit
/// when that is smaller than the host's RAM (a containerised node can only
/// place workloads within its limit).
pub fn effective_memory(host_total: u64, host_used: u64, cgroup: Option<(u64, u64)>) -> (u64, u64) {
    match cgroup {
        Some((limit, used)) if limit > 0 && limit < host_total => (limit, used.min(limit)),
        _ => (host_total, host_used),
    }
}

/// This node's memory (total, in use): MemTotal - MemAvailable, narrowed to
/// this process's cgroup limit when it runs under one. Every view of node
/// memory (the dashboard gauge, the cluster node list, placement) uses this,
/// so they never disagree about the same node.
pub fn effective_node_memory(mem: &MemoryStats) -> (u64, u64) {
    let cgroup = fs::read_to_string("/proc/self/cgroup")
        .ok()
        .and_then(|c| cgroup_memory(std::path::Path::new("/sys/fs/cgroup"), &c));
    effective_memory(mem.total, memory_in_use(mem), cgroup)
}

/// Load average from /proc/loadavg
#[derive(Debug, Clone)]
pub struct LoadAverage {
    pub one_min: f64,
    pub five_min: f64,
    pub fifteen_min: f64,
}

/// Read load average from /proc/loadavg
pub fn read_load_average() -> io::Result<LoadAverage> {
    let content = fs::read_to_string("/proc/loadavg")?;
    let parts: Vec<&str> = content.split_whitespace().collect();

    if parts.len() >= 3 {
        Ok(LoadAverage {
            one_min: parts[0].parse().unwrap_or(0.0),
            five_min: parts[1].parse().unwrap_or(0.0),
            fifteen_min: parts[2].parse().unwrap_or(0.0),
        })
    } else {
        Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Invalid loadavg format",
        ))
    }
}

/// Get number of CPU cores
pub fn get_cpu_count() -> usize {
    num_cpus::get()
}

/// Uptime from /proc/uptime
pub fn read_uptime() -> io::Result<u64> {
    let content = fs::read_to_string("/proc/uptime")?;
    let parts: Vec<&str> = content.split_whitespace().collect();

    if !parts.is_empty() {
        let uptime: f64 = parts[0].parse().unwrap_or(0.0);
        Ok(uptime as u64)
    } else {
        Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Invalid uptime format",
        ))
    }
}

/// Disk statistics from /proc/diskstats
#[derive(Debug, Clone)]
pub struct DiskStats {
    pub read_bytes: u64,
    pub write_bytes: u64,
}

/// Read disk stats for a device from /proc/diskstats
pub fn read_disk_stats(device: &str) -> io::Result<DiskStats> {
    let content = fs::read_to_string("/proc/diskstats")?;

    for line in content.lines() {
        let parts: Vec<&str> = line.split_whitespace().collect();
        if parts.len() >= 14 && parts[2] == device {
            // Sectors read/written (multiply by 512 to get bytes)
            let read_sectors: u64 = parts[5].parse().unwrap_or(0);
            let write_sectors: u64 = parts[9].parse().unwrap_or(0);

            return Ok(DiskStats {
                read_bytes: read_sectors * 512,
                write_bytes: write_sectors * 512,
            });
        }
    }

    Err(io::Error::new(
        io::ErrorKind::NotFound,
        format!("Device {} not found", device),
    ))
}

/// Read disk usage percentage for a mount point using statvfs(2).
///
/// Returns the percentage of total blocks currently in use (0.0-100.0),
/// computed from real filesystem statistics rather than a hardcoded
/// placeholder. Uses `f_bavail` (blocks available to unprivileged users)
/// against `f_blocks` (total blocks) so the reported "used" figure matches
/// what a normal user/df would see (i.e. it accounts for the
/// root-reserved-blocks margin most filesystems carve out).
pub fn read_disk_usage_percent(mount_point: &str) -> io::Result<f64> {
    let stat = nix::sys::statvfs::statvfs(mount_point)
        .map_err(|e| io::Error::other(format!("statvfs({}) failed: {}", mount_point, e)))?;

    let total_blocks = stat.blocks();
    if total_blocks == 0 {
        return Ok(0.0);
    }

    let available_blocks = stat.blocks_available();
    let used_blocks = total_blocks.saturating_sub(available_blocks);

    Ok((used_blocks as f64 / total_blocks as f64) * 100.0)
}

/// Network statistics from /proc/net/dev
#[derive(Debug, Clone)]
pub struct NetworkStats {
    pub rx_bytes: u64,
    pub tx_bytes: u64,
}

/// Read network stats for an interface from /proc/net/dev
pub fn read_network_stats(interface: &str) -> io::Result<NetworkStats> {
    let content = fs::read_to_string("/proc/net/dev")?;

    for line in content.lines() {
        if line.contains(interface) {
            let parts: Vec<&str> = line.split_whitespace().collect();
            if parts.len() >= 10 {
                return Ok(NetworkStats {
                    rx_bytes: parts[1].parse().unwrap_or(0),
                    tx_bytes: parts[9].parse().unwrap_or(0),
                });
            }
        }
    }

    Err(io::Error::new(
        io::ErrorKind::NotFound,
        format!("Interface {} not found", interface),
    ))
}

/// Process statistics from /proc/[pid]/stat
#[derive(Debug, Clone)]
pub struct ProcessStats {
    pub pid: u32,
    pub utime: u64, // User mode time
    pub stime: u64, // Kernel mode time
    pub rss: u64,   // Resident Set Size (pages)
}

/// Read process stats from /proc/[pid]/stat
pub fn read_process_stats(pid: u32) -> io::Result<ProcessStats> {
    let path = format!("/proc/{}/stat", pid);
    let content = fs::read_to_string(&path)?;

    // Parse stat file (format is complex due to process name with spaces)
    let parts: Vec<&str> = content.split_whitespace().collect();

    if parts.len() >= 24 {
        Ok(ProcessStats {
            pid,
            utime: parts[13].parse().unwrap_or(0),
            stime: parts[14].parse().unwrap_or(0),
            rss: parts[23].parse().unwrap_or(0),
        })
    } else {
        Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Invalid stat format",
        ))
    }
}

/// Process I/O stats from /proc/[pid]/io
#[derive(Debug, Clone)]
pub struct ProcessIoStats {
    pub read_bytes: u64,
    pub write_bytes: u64,
}

/// Read process I/O stats from /proc/[pid]/io
pub fn read_process_io_stats(pid: u32) -> io::Result<ProcessIoStats> {
    let path = format!("/proc/{}/io", pid);
    let content = fs::read_to_string(&path)?;

    let mut read_bytes = 0;
    let mut write_bytes = 0;

    for line in content.lines() {
        let parts: Vec<&str> = line.split_whitespace().collect();
        if parts.len() >= 2 {
            let value: u64 = parts[1].parse().unwrap_or(0);
            match parts[0] {
                "read_bytes:" => read_bytes = value,
                "write_bytes:" => write_bytes = value,
                _ => {}
            }
        }
    }

    Ok(ProcessIoStats {
        read_bytes,
        write_bytes,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_read_cpu_stats() {
        let stats = read_cpu_stats();
        assert!(stats.is_ok());
        let stats = stats.unwrap();
        assert!(stats.total() > 0);
    }

    #[test]
    fn test_read_memory_stats() {
        let stats = read_memory_stats();
        assert!(stats.is_ok());
        let stats = stats.unwrap();
        assert!(stats.total > 0);
        assert!(stats.usage_percent() >= 0.0);
        assert!(stats.usage_percent() <= 100.0);
    }

    #[test]
    fn test_read_load_average() {
        let load = read_load_average();
        assert!(load.is_ok());
        let load = load.unwrap();
        assert!(load.one_min >= 0.0);
    }

    #[test]
    fn test_get_cpu_count() {
        let count = get_cpu_count();
        assert!(count > 0);
    }

    #[test]
    fn test_read_uptime() {
        let uptime = read_uptime();
        assert!(uptime.is_ok());
        assert!(uptime.unwrap() > 0);
    }

    #[test]
    fn test_cpu_usage_calculation() {
        let prev = CpuStats {
            user: 1000,
            nice: 0,
            system: 500,
            idle: 5000,
            iowait: 100,
            irq: 0,
            softirq: 0,
            steal: 0,
        };

        let curr = CpuStats {
            user: 1500,
            nice: 0,
            system: 700,
            idle: 5500,
            iowait: 150,
            irq: 0,
            softirq: 0,
            steal: 0,
        };

        let usage = curr.usage_percent(&prev);
        assert!(usage > 0.0);
        assert!(usage <= 100.0);
    }
}
