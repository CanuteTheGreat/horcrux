//! Host and container series for the history store: network and disk rates
//! read from /proc and cgroup v2 counters. Parsers are pure so they can be
//! tested with fixture text.

use std::collections::HashMap;
use std::time::Instant;

/// Interfaces that are never a physical NIC by name.
pub fn nic_name_skipped(name: &str) -> bool {
    name == "lo"
        || [
            "veth", "tap", "fw", "docker", "br-", "virbr", "vnet", "tun", "lxc", "lxd",
        ]
        .iter()
        .any(|p| name.starts_with(p))
}

/// Block devices that are not a whole physical disk by name (partitions are
/// told apart by `/sys/block`).
pub fn disk_name_skipped(name: &str) -> bool {
    ["loop", "ram", "dm-", "md", "zd", "zram", "nbd", "sr", "fd"]
        .iter()
        .any(|p| name.starts_with(p))
}

fn is_physical_nic(name: &str) -> bool {
    !nic_name_skipped(name)
        && std::path::Path::new(&format!("/sys/class/net/{name}/device")).exists()
}

fn is_whole_disk(name: &str) -> bool {
    !disk_name_skipped(name) && std::path::Path::new(&format!("/sys/block/{name}")).exists()
}

/// (rx bytes, tx bytes) summed over the interfaces `keep` accepts.
pub fn parse_net_dev(text: &str, keep: impl Fn(&str) -> bool) -> (u64, u64) {
    let (mut rx, mut tx) = (0u64, 0u64);
    for line in text.lines() {
        let Some((name, rest)) = line.split_once(':') else {
            continue;
        };
        let name = name.trim();
        if !keep(name) {
            continue;
        }
        let f: Vec<&str> = rest.split_whitespace().collect();
        rx += f.first().and_then(|v| v.parse::<u64>().ok()).unwrap_or(0);
        tx += f.get(8).and_then(|v| v.parse::<u64>().ok()).unwrap_or(0);
    }
    (rx, tx)
}

/// (bytes read, bytes written) summed over the devices `keep` accepts
/// (512-byte sectors).
pub fn parse_diskstats(text: &str, keep: impl Fn(&str) -> bool) -> (u64, u64) {
    let (mut r, mut w) = (0u64, 0u64);
    for line in text.lines() {
        let f: Vec<&str> = line.split_whitespace().collect();
        if f.len() < 10 || !keep(f[2]) {
            continue;
        }
        r += f[5].parse::<u64>().unwrap_or(0) * 512;
        w += f[9].parse::<u64>().unwrap_or(0) * 512;
    }
    (r, w)
}

/// Per-second rate between two counter readings; None when the counter went
/// backwards (reset) or no time passed.
pub fn rate(prev: u64, cur: u64, secs: f64) -> Option<f64> {
    (secs > 0.0 && cur >= prev).then(|| (cur - prev) as f64 / secs)
}

/// Keeps the previous counters of the host between ticks.
#[derive(Default)]
pub struct HostSampler {
    prev: Option<(Instant, [u64; 4])>,
}

impl HostSampler {
    /// `[(series key, value)]` for `node.net.*` and `node.disk.*`; empty on
    /// the first call (no rate yet) and for counters that are unavailable.
    pub fn sample(&mut self) -> Vec<(&'static str, f64)> {
        let net = std::fs::read_to_string("/proc/net/dev").ok();
        let disk = std::fs::read_to_string("/proc/diskstats").ok();
        let (rx, tx) = net
            .as_deref()
            .map(|t| parse_net_dev(t, is_physical_nic))
            .unwrap_or((0, 0));
        let (dr, dw) = disk
            .as_deref()
            .map(|t| parse_diskstats(t, is_whole_disk))
            .unwrap_or((0, 0));
        self.rates(
            Instant::now(),
            [rx, tx, dr, dw],
            net.is_some(),
            disk.is_some(),
        )
    }

    fn rates(
        &mut self,
        now: Instant,
        cur: [u64; 4],
        have_net: bool,
        have_disk: bool,
    ) -> Vec<(&'static str, f64)> {
        let prev = self.prev.replace((now, cur));
        let Some((at, p)) = prev else {
            return Vec::new();
        };
        let secs = now.duration_since(at).as_secs_f64();
        let names = [
            "node.net.rx",
            "node.net.tx",
            "node.disk.read",
            "node.disk.write",
        ];
        let mut out = Vec::new();
        for i in 0..4 {
            if (i < 2 && !have_net) || (i >= 2 && !have_disk) {
                continue;
            }
            if let Some(v) = rate(p[i], cur[i], secs) {
                out.push((names[i], v));
            }
        }
        out
    }
}

/// One container's values for a tick.
#[derive(Default, Debug)]
pub struct CtSample {
    /// (series suffix, value): cpu.usage, mem.usage, net.*, disk.*
    pub series: Vec<(&'static str, f64)>,
    pub mem_current_bytes: u64,
}

#[derive(Clone, Copy, Default)]
struct CtCounters {
    cpu_usec: u64,
    io_r: u64,
    io_w: u64,
    net: Option<(u64, u64)>,
    io: bool,
}

/// Rates for containers from cgroup v2 counters (and the network namespace
/// of the container's first process).
#[derive(Default)]
pub struct CtSampler {
    prev: HashMap<String, (Instant, CtCounters)>,
}

pub fn parse_io_stat(text: &str) -> (u64, u64) {
    let (mut r, mut w) = (0, 0);
    for line in text.lines() {
        for tok in line.split_whitespace() {
            if let Some(v) = tok.strip_prefix("rbytes=") {
                r += v.parse::<u64>().unwrap_or(0);
            } else if let Some(v) = tok.strip_prefix("wbytes=") {
                w += v.parse::<u64>().unwrap_or(0);
            }
        }
    }
    (r, w)
}

fn find_cgroup(id: &str) -> Option<std::path::PathBuf> {
    let root = std::path::Path::new("/sys/fs/cgroup");
    for (dir, prefix, suffix) in [
        ("system.slice", "docker-", ".scope"),
        ("machine.slice", "libpod-", ".scope"),
        ("system.slice", "", ""),
        ("", "lxc.payload.", ""),
    ] {
        let want = format!("{prefix}{id}");
        if let Ok(rd) = std::fs::read_dir(root.join(dir)) {
            for e in rd.flatten() {
                let n = e.file_name().to_string_lossy().to_string();
                if n.starts_with(&want) && n.ends_with(suffix) && e.path().is_dir() {
                    return Some(e.path());
                }
            }
        }
    }
    None
}

impl CtSampler {
    /// None when the container's cgroup is not found (nothing is invented).
    pub fn sample(&mut self, id: &str, host_mem_total: u64) -> Option<CtSample> {
        let cg = find_cgroup(id)?;
        let rd = |f: &str| std::fs::read_to_string(cg.join(f)).ok();
        let current: u64 = rd("memory.current")?.trim().parse().ok()?;
        let max = rd("memory.max")
            .and_then(|m| m.trim().parse::<u64>().ok())
            .filter(|m| *m > 0)
            .unwrap_or(host_mem_total);
        let mut out = CtSample {
            mem_current_bytes: current,
            ..Default::default()
        };
        if max > 0 {
            out.series
                .push(("mem.usage", current as f64 / max as f64 * 100.0));
        }
        let mut c = CtCounters::default();
        if let Some(t) = rd("cpu.stat") {
            c.cpu_usec = t
                .lines()
                .find_map(|l| l.strip_prefix("usage_usec "))
                .and_then(|v| v.trim().parse().ok())
                .unwrap_or(0);
        }
        if let Some(t) = rd("io.stat") {
            let (r, w) = parse_io_stat(&t);
            c.io_r = r;
            c.io_w = w;
            c.io = true;
        }
        c.net = rd("cgroup.procs")
            .and_then(|p| p.lines().next().and_then(|l| l.trim().parse::<u32>().ok()))
            .and_then(|pid| std::fs::read_to_string(format!("/proc/{pid}/net/dev")).ok())
            .map(|t| parse_net_dev(&t, |n| n != "lo"));
        let now = Instant::now();
        if let Some((at, p)) = self.prev.insert(id.to_string(), (now, c)) {
            let secs = now.duration_since(at).as_secs_f64();
            if let Some(v) = rate(p.cpu_usec, c.cpu_usec, secs) {
                out.series.push(("cpu.usage", v / 1e6 * 100.0));
            }
            if c.io && p.io {
                if let Some(v) = rate(p.io_r, c.io_r, secs) {
                    out.series.push(("disk.read", v));
                }
                if let Some(v) = rate(p.io_w, c.io_w, secs) {
                    out.series.push(("disk.write", v));
                }
            }
            if let (Some(n), Some(pn)) = (c.net, p.net) {
                if let Some(v) = rate(pn.0, n.0, secs) {
                    out.series.push(("net.rx", v));
                }
                if let Some(v) = rate(pn.1, n.1, secs) {
                    out.series.push(("net.tx", v));
                }
            }
        }
        Some(out)
    }

    /// Forget containers that are gone.
    pub fn retain(&mut self, live: &[String]) {
        self.prev.retain(|k, _| live.contains(k));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NETDEV: &str = "Inter-|   Receive                                                |  Transmit
 face |bytes    packets errs drop fifo frame compressed multicast|bytes    packets errs drop fifo colls carrier compressed
    lo: 1000 10 0 0 0 0 0 0 1000 10 0 0 0 0 0 0
  eno1: 5000 50 0 0 0 0 0 0 7000 70 0 0 0 0 0 0
  eno2: 100 1 0 0 0 0 0 0 200 2 0 0 0 0 0 0
veth1a: 9999 1 0 0 0 0 0 0 8888 1 0 0 0 0 0 0
 tap100i0: 4 1 0 0 0 0 0 0 4 1 0 0 0 0 0 0
";

    #[test]
    fn net_dev_sums_physical_nics_only() {
        let keep = |n: &str| !nic_name_skipped(n);
        assert_eq!(parse_net_dev(NETDEV, keep), (5100, 7200));
    }

    #[test]
    fn diskstats_sums_whole_disks_only() {
        let t = "   8  0 sda 100 0 2000 5 50 0 1000 3 0 0 0\n   8  1 sda1 90 0 1900 5 40 0 900 3 0 0 0\n   7  0 loop0 5 0 80 0 0 0 0 0 0 0 0\n 259 0 nvme0n1 1 0 10 0 1 0 20 0 0 0 0\n 252 0 dm-0 1 0 999 0 1 0 999 0 0 0 0\n";
        let whole = ["sda", "nvme0n1"];
        let keep = |n: &str| !disk_name_skipped(n) && whole.contains(&n);
        assert_eq!(
            parse_diskstats(t, keep),
            ((2000 + 10) * 512, (1000 + 20) * 512)
        );
        assert!(
            disk_name_skipped("dm-0") && disk_name_skipped("loop3") && disk_name_skipped("md127")
        );
    }

    #[test]
    fn rates_skip_the_first_sample_and_counter_resets() {
        let mut s = HostSampler::default();
        let t0 = Instant::now();
        assert!(s.rates(t0, [100, 200, 0, 0], true, true).is_empty());
        let out = s.rates(
            t0 + std::time::Duration::from_secs(10),
            [1100, 100, 10, 20],
            true,
            true,
        );
        let get = |k: &str| out.iter().find(|x| x.0 == k).map(|x| x.1);
        assert_eq!(get("node.net.rx"), Some(100.0));
        assert_eq!(get("node.net.tx"), None); // went backwards
        assert_eq!(get("node.disk.write"), Some(2.0));
    }

    #[test]
    fn io_stat_parses() {
        let t = "8:0 rbytes=100 wbytes=200 rios=1 wios=2\n8:16 rbytes=1 wbytes=2 rios=0 wios=0\n";
        assert_eq!(parse_io_stat(t), (101, 202));
    }
}
