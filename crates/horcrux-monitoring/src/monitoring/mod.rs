//! Monitoring and metrics collection
//! Provides real-time and historical resource metrics for VMs, containers, and system
pub mod advanced_metrics;
pub mod history_api;
pub mod history_store;
pub mod host_series;

use horcrux_common::Result;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::RwLock;

/// Resource metrics for a VM or container
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResourceMetrics {
    pub id: String,
    pub name: String,
    pub timestamp: i64,
    pub cpu: CpuMetrics,
    pub memory: MemoryMetrics,
    pub disk: DiskMetrics,
    pub network: NetworkMetrics,
}

/// CPU metrics
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CpuMetrics {
    pub usage_percent: f64, // 0-100 per core (can exceed 100 for multi-core)
    pub cores: u32,
    pub load_average: f64,
}

/// Memory metrics
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MemoryMetrics {
    pub total_bytes: u64,
    pub used_bytes: u64,
    pub free_bytes: u64,
    pub usage_percent: f64,
}

/// Disk I/O metrics
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiskMetrics {
    pub read_bytes_per_sec: u64,
    pub write_bytes_per_sec: u64,
    pub read_iops: u64,
    pub write_iops: u64,
    pub total_bytes: u64,
    pub used_bytes: u64,
}

/// Network metrics
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NetworkMetrics {
    pub rx_bytes_per_sec: u64,
    pub tx_bytes_per_sec: u64,
    pub rx_packets_per_sec: u64,
    pub tx_packets_per_sec: u64,
}

/// Storage pool metrics
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StorageMetrics {
    pub name: String,
    pub storage_type: String,
    pub total_bytes: u64,
    pub used_bytes: u64,
    pub available_bytes: u64,
    pub usage_percent: f64,
}

/// Node system metrics
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NodeMetrics {
    pub hostname: String,
    pub timestamp: i64,
    pub cpu: CpuMetrics,
    pub memory: MemoryMetrics,
    pub uptime_seconds: u64,
    pub load_average_1m: f64,
    pub load_average_5m: f64,
    pub load_average_15m: f64,
}

/// Time series data point
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TimeSeriesPoint {
    pub timestamp: i64,
    pub value: f64,
}

/// The per-VM history series of one sample: `(key below vm.<id>., value)`.
pub fn vm_history_series(m: &ResourceMetrics) -> [(&'static str, f64); 6] {
    [
        ("cpu.usage", m.cpu.usage_percent),
        ("mem.usage", m.memory.usage_percent),
        ("net.rx", m.network.rx_bytes_per_sec as f64),
        ("net.tx", m.network.tx_bytes_per_sec as f64),
        ("disk.read", m.disk.read_bytes_per_sec as f64),
        ("disk.write", m.disk.write_bytes_per_sec as f64),
    ]
}

/// Monitoring manager
pub struct MonitoringManager {
    vm_metrics: Arc<RwLock<HashMap<String, ResourceMetrics>>>,
    container_metrics: Arc<RwLock<HashMap<String, ResourceMetrics>>>,
    storage_metrics: Arc<RwLock<HashMap<String, StorageMetrics>>>,
    node_metrics: Arc<RwLock<Option<NodeMetrics>>>,
    // Simple in-memory time series storage (would use proper TSDB in production)
    history: Arc<RwLock<HashMap<String, Vec<TimeSeriesPoint>>>>,
    max_history_points: usize,
    /// On-disk history (see `history_store`), attached at startup.
    store: history_api::StoreHandle,
    /// MiB of memory of the running VMs, set by the API's VM collector.
    guests_mem_mib: Arc<std::sync::atomic::AtomicU64>,
}

impl Default for MonitoringManager {
    fn default() -> Self {
        Self::new()
    }
}

impl MonitoringManager {
    pub fn new() -> Self {
        Self {
            vm_metrics: Arc::new(RwLock::new(HashMap::new())),
            container_metrics: Arc::new(RwLock::new(HashMap::new())),
            storage_metrics: Arc::new(RwLock::new(HashMap::new())),
            node_metrics: Arc::new(RwLock::new(None)),
            history: Arc::new(RwLock::new(HashMap::new())),
            max_history_points: 1440, // 24 hours at 1-minute intervals
            store: Arc::new(std::sync::OnceLock::new()),
            guests_mem_mib: Arc::new(std::sync::atomic::AtomicU64::new(0)),
        }
    }

    /// Start background metrics collection
    pub async fn start_collection(&self) {
        let container_metrics = self.container_metrics.clone();
        let storage_metrics = self.storage_metrics.clone();
        let node_metrics = self.node_metrics.clone();
        let history = self.history.clone();
        let max_points = self.max_history_points;
        let store = self.store.clone();

        tokio::spawn(async move {
            let mut interval = tokio::time::interval(tokio::time::Duration::from_secs(60));
            let mut host = host_series::HostSampler::default();
            let mut cts = host_series::CtSampler::default();

            loop {
                interval.tick().await;

                // Collect node metrics
                if let Ok(metrics) = Self::collect_node_metrics().await {
                    let mut node = node_metrics.write().await;
                    *node = Some(metrics.clone());

                    // Store in history
                    let mut hist = history.write().await;
                    let ts = metrics.timestamp;
                    let cpu = metrics.cpu.usage_percent;
                    history_api::record(&mut hist, &store, "node.cpu.usage", ts, cpu, max_points);
                    for (key, value) in host.sample() {
                        history_api::record(&mut hist, &store, key, ts, value, max_points);
                    }
                }

                // VM metrics are not collected here: the API's metrics
                // collector knows the real VM ids and configs and pushes
                // them in through `record_vm_metrics`.

                // Collect container metrics (six history series each)
                if let Ok(containers) = Self::discover_containers().await {
                    let total = Self::read_memory_info().await.map_or(0, |m| m.total_bytes);
                    history_api::collect_containers(
                        &containers,
                        &mut cts,
                        total,
                        &container_metrics,
                        &history,
                        &store,
                        max_points,
                    )
                    .await;
                }

                // Collect storage metrics
                if let Ok(pools) = Self::discover_storage_pools().await {
                    for pool_name in pools {
                        if let Ok(metrics) = Self::collect_storage_metrics(&pool_name).await {
                            let mut storage = storage_metrics.write().await;
                            storage.insert(pool_name, metrics);
                        }
                    }
                }
            }
        });
    }

    /// Get current VM metrics
    pub async fn get_vm_metrics(&self, vm_id: &str) -> Option<ResourceMetrics> {
        let metrics = self.vm_metrics.read().await;
        metrics.get(vm_id).cloned()
    }

    /// Get all VM metrics
    pub async fn list_vm_metrics(&self) -> Vec<ResourceMetrics> {
        let metrics = self.vm_metrics.read().await;
        metrics.values().cloned().collect()
    }

    /// Store the latest metrics of a VM (keyed by its Horcrux VM id) and
    /// append its usage to the per-VM histories the VM Summary graphs read:
    /// `vm.<id>.cpu.usage` (%), `vm.<id>.mem.usage` (%), `vm.<id>.net.rx` /
    /// `.net.tx` and `vm.<id>.disk.read` / `.disk.write` (bytes/s).
    pub async fn record_vm_metrics(&self, metrics: ResourceMetrics) {
        {
            let mut hist = self.history.write().await;
            for (key, value) in vm_history_series(&metrics) {
                let key = format!("vm.{}.{key}", metrics.id);
                history_api::record(
                    &mut hist,
                    &self.store,
                    &key,
                    metrics.timestamp,
                    value,
                    self.max_history_points,
                );
            }
        }
        self.vm_metrics
            .write()
            .await
            .insert(metrics.id.clone(), metrics);
    }

    /// Record host series values (keys below `node.`, e.g. `mem.guests`) at `ts`. Same one-point-per-minute rule as the others.
    pub async fn record_node_values(&self, ts: i64, values: &[(&str, f64)]) {
        let mut hist = self.history.write().await;
        for (k, v) in values {
            let key = format!("node.{k}");
            history_api::record(
                &mut hist,
                &self.store,
                &key,
                ts,
                *v,
                self.max_history_points,
            );
        }
    }

    /// Drop the current metrics of every VM `keep` rejects (stopped or
    /// deleted VMs), so they aren't reported as live. History is kept.
    pub async fn retain_vm_metrics(&self, keep: impl Fn(&str) -> bool) {
        self.vm_metrics.write().await.retain(|id, _| keep(id));
    }

    /// Get current container metrics
    pub async fn get_container_metrics(&self, ct_id: &str) -> Option<ResourceMetrics> {
        let metrics = self.container_metrics.read().await;
        metrics.get(ct_id).cloned()
    }

    /// Get all container metrics
    pub async fn list_container_metrics(&self) -> Vec<ResourceMetrics> {
        let metrics = self.container_metrics.read().await;
        metrics.values().cloned().collect()
    }

    /// Get storage metrics
    pub async fn get_storage_metrics(&self, pool_name: &str) -> Option<StorageMetrics> {
        let metrics = self.storage_metrics.read().await;
        metrics.get(pool_name).cloned()
    }

    /// Get all storage metrics
    pub async fn list_storage_metrics(&self) -> Vec<StorageMetrics> {
        let metrics = self.storage_metrics.read().await;
        metrics.values().cloned().collect()
    }

    /// Get node metrics
    pub async fn get_node_metrics(&self) -> Option<NodeMetrics> {
        let metrics = self.node_metrics.read().await;
        metrics.clone()
    }

    /// Get historical data
    pub async fn get_history(&self, metric_key: &str, from: i64, to: i64) -> Vec<TimeSeriesPoint> {
        let history = self.history.read().await;
        if let Some(points) = history.get(metric_key) {
            points
                .iter()
                .filter(|p| p.timestamp >= from && p.timestamp <= to)
                .cloned()
                .collect()
        } else {
            Vec::new()
        }
    }

    // Private collection methods

    async fn collect_node_metrics() -> Result<NodeMetrics> {
        let timestamp = chrono::Utc::now().timestamp();

        // Read /proc/stat for CPU
        let cpu_usage = Self::read_cpu_usage().await?;

        // Read /proc/meminfo for memory
        let memory = Self::read_memory_info().await?;

        // Read /proc/uptime
        let uptime = Self::read_uptime().await?;

        // Read /proc/loadavg
        let (load1, load5, load15) = Self::read_load_average().await?;

        Ok(NodeMetrics {
            hostname: hostname::get()
                .unwrap_or_default()
                .to_string_lossy()
                .to_string(),
            timestamp,
            cpu: CpuMetrics {
                usage_percent: cpu_usage,
                cores: num_cpus::get() as u32,
                load_average: load1,
            },
            memory,
            uptime_seconds: uptime,
            load_average_1m: load1,
            load_average_5m: load5,
            load_average_15m: load15,
        })
    }

    async fn collect_container_metrics(ct_id: &str) -> Result<ResourceMetrics> {
        let timestamp = chrono::Utc::now().timestamp();

        // Try to read from cgroup v2
        let cgroup_path = format!("/sys/fs/cgroup/system.slice/{}", ct_id);

        // Read CPU usage from cgroup
        let cpu_usage = Self::read_cgroup_cpu(&cgroup_path).await.unwrap_or(0.0);

        // Read memory usage from cgroup
        let (memory_current, memory_max) = Self::read_cgroup_memory(&cgroup_path)
            .await
            .unwrap_or((0, 1024 * 1024 * 1024));

        let usage_percent = if memory_max > 0 {
            (memory_current as f64 / memory_max as f64) * 100.0
        } else {
            0.0
        };

        Ok(ResourceMetrics {
            id: ct_id.to_string(),
            name: format!("CT-{}", ct_id),
            timestamp,
            cpu: CpuMetrics {
                usage_percent: cpu_usage,
                cores: 1,
                load_average: cpu_usage / 100.0,
            },
            memory: MemoryMetrics {
                total_bytes: memory_max,
                used_bytes: memory_current,
                free_bytes: memory_max.saturating_sub(memory_current),
                usage_percent,
            },
            disk: DiskMetrics {
                read_bytes_per_sec: 0,
                write_bytes_per_sec: 0,
                read_iops: 0,
                write_iops: 0,
                total_bytes: 20 * 1024 * 1024 * 1024,
                used_bytes: 10 * 1024 * 1024 * 1024,
            },
            network: NetworkMetrics {
                rx_bytes_per_sec: 0,
                tx_bytes_per_sec: 0,
                rx_packets_per_sec: 0,
                tx_packets_per_sec: 0,
            },
        })
    }

    async fn read_cgroup_cpu(cgroup_path: &str) -> Result<f64> {
        // Read cpu.stat file
        let stat_path = format!("{}/cpu.stat", cgroup_path);
        if let Ok(content) = tokio::fs::read_to_string(&stat_path).await {
            for line in content.lines() {
                if line.starts_with("usage_usec ") {
                    if let Some(usec_str) = line.split_whitespace().nth(1) {
                        if let Ok(usec) = usec_str.parse::<u64>() {
                            // Convert microseconds to percentage (simplified)
                            return Ok((usec as f64 / 1_000_000.0).min(100.0));
                        }
                    }
                }
            }
        }
        Ok(0.0)
    }

    async fn read_cgroup_memory(cgroup_path: &str) -> Result<(u64, u64)> {
        // Read memory.current and memory.max
        let current_path = format!("{}/memory.current", cgroup_path);
        let max_path = format!("{}/memory.max", cgroup_path);

        let current = if let Ok(content) = tokio::fs::read_to_string(&current_path).await {
            content.trim().parse::<u64>().unwrap_or(0)
        } else {
            0
        };

        let max = if let Ok(content) = tokio::fs::read_to_string(&max_path).await {
            if content.trim() == "max" {
                // No limit set, use system memory as approximation
                8 * 1024 * 1024 * 1024 // 8GB default
            } else {
                content.trim().parse::<u64>().unwrap_or(1024 * 1024 * 1024)
            }
        } else {
            1024 * 1024 * 1024 // 1GB default
        };

        Ok((current, max))
    }

    async fn collect_storage_metrics(pool_name: &str) -> Result<StorageMetrics> {
        // Try ZFS first
        if let Ok(output) = tokio::process::Command::new("zpool")
            .arg("list")
            .arg("-Hp")
            .arg(pool_name)
            .output()
            .await
        {
            if output.status.success() {
                let stdout = String::from_utf8_lossy(&output.stdout);
                let parts: Vec<&str> = stdout.split('\t').collect();
                if parts.len() >= 4 {
                    let total: u64 = parts[1].parse().unwrap_or(0);
                    let used: u64 = parts[2].parse().unwrap_or(0);
                    let available: u64 = parts[3].parse().unwrap_or(0);

                    let usage_percent = if total > 0 {
                        (used as f64 / total as f64) * 100.0
                    } else {
                        0.0
                    };

                    return Ok(StorageMetrics {
                        name: pool_name.to_string(),
                        storage_type: "zfs".to_string(),
                        total_bytes: total,
                        used_bytes: used,
                        available_bytes: available,
                        usage_percent,
                    });
                }
            }
        }

        // Try LVM
        if let Ok(output) = tokio::process::Command::new("vgs")
            .arg("--noheadings")
            .arg("--units")
            .arg("b")
            .arg("--nosuffix")
            .arg("-o")
            .arg("vg_name,vg_size,vg_free")
            .arg(pool_name)
            .output()
            .await
        {
            if output.status.success() {
                let stdout = String::from_utf8_lossy(&output.stdout);
                let parts: Vec<&str> = stdout.split_whitespace().collect();
                if parts.len() >= 3 {
                    let total: u64 = parts[1].parse().unwrap_or(0);
                    let available: u64 = parts[2].parse().unwrap_or(0);
                    let used = total.saturating_sub(available);

                    let usage_percent = if total > 0 {
                        (used as f64 / total as f64) * 100.0
                    } else {
                        0.0
                    };

                    return Ok(StorageMetrics {
                        name: pool_name.to_string(),
                        storage_type: "lvm".to_string(),
                        total_bytes: total,
                        used_bytes: used,
                        available_bytes: available,
                        usage_percent,
                    });
                }
            }
        }

        // Fallback: assume directory storage, use df
        if let Ok(output) = tokio::process::Command::new("df")
            .arg("-B1")
            .arg(pool_name)
            .output()
            .await
        {
            if output.status.success() {
                let stdout = String::from_utf8_lossy(&output.stdout);
                if let Some(line) = stdout.lines().nth(1) {
                    let parts: Vec<&str> = line.split_whitespace().collect();
                    if parts.len() >= 4 {
                        let total: u64 = parts[1].parse().unwrap_or(0);
                        let used: u64 = parts[2].parse().unwrap_or(0);
                        let available: u64 = parts[3].parse().unwrap_or(0);

                        let usage_percent = if total > 0 {
                            (used as f64 / total as f64) * 100.0
                        } else {
                            0.0
                        };

                        return Ok(StorageMetrics {
                            name: pool_name.to_string(),
                            storage_type: "directory".to_string(),
                            total_bytes: total,
                            used_bytes: used,
                            available_bytes: available,
                            usage_percent,
                        });
                    }
                }
            }
        }

        // Fallback to placeholder
        Ok(StorageMetrics {
            name: pool_name.to_string(),
            storage_type: "unknown".to_string(),
            total_bytes: 0,
            used_bytes: 0,
            available_bytes: 0,
            usage_percent: 0.0,
        })
    }

    async fn discover_containers() -> Result<Vec<String>> {
        // Podman first (preferred OCI runtime), then Docker
        for bin in ["podman", "docker"] {
            if let Ok(output) = tokio::process::Command::new(bin)
                .arg("ps")
                .arg("--format")
                .arg("{{.ID}}")
                .output()
                .await
            {
                if output.status.success() {
                    let stdout = String::from_utf8_lossy(&output.stdout);
                    let ids: Vec<String> = stdout.lines().map(|s| s.trim().to_string()).collect();
                    if !ids.is_empty() {
                        return Ok(ids);
                    }
                }
            }
        }

        // Try LXC
        if let Ok(output) = tokio::process::Command::new("lxc-ls").output().await {
            if output.status.success() {
                let stdout = String::from_utf8_lossy(&output.stdout);
                let ids: Vec<String> = stdout.lines().map(|s| s.trim().to_string()).collect();
                if !ids.is_empty() {
                    return Ok(ids);
                }
            }
        }

        Ok(vec![])
    }

    async fn discover_storage_pools() -> Result<Vec<String>> {
        let mut pools = Vec::new();

        // Discover ZFS pools
        if let Ok(output) = tokio::process::Command::new("zpool")
            .arg("list")
            .arg("-H")
            .arg("-o")
            .arg("name")
            .output()
            .await
        {
            if output.status.success() {
                let stdout = String::from_utf8_lossy(&output.stdout);
                pools.extend(stdout.lines().map(|s| s.trim().to_string()));
            }
        }

        // Discover LVM volume groups
        if let Ok(output) = tokio::process::Command::new("vgs")
            .arg("--noheadings")
            .arg("-o")
            .arg("vg_name")
            .output()
            .await
        {
            if output.status.success() {
                let stdout = String::from_utf8_lossy(&output.stdout);
                pools.extend(stdout.lines().map(|s| s.trim().to_string()));
            }
        }

        Ok(pools)
    }

    /// Node CPU utilisation in percent over the interval since the previous
    /// call (two /proc/stat reads 250 ms apart on the first one) - a
    /// single read only gives the since-boot average.
    async fn read_cpu_usage() -> Result<f64> {
        use crate::metrics::system::{read_cpu_stats, CpuStats};
        static PREV: std::sync::Mutex<Option<CpuStats>> = std::sync::Mutex::new(None);
        let prev = PREV.lock().ok().and_then(|mut p| p.take());
        let prev = match prev {
            Some(p) => p,
            None => {
                let first = read_cpu_stats()?;
                tokio::time::sleep(std::time::Duration::from_millis(250)).await;
                first
            }
        };
        let current = read_cpu_stats()?;
        let usage = current.usage_percent(&prev).clamp(0.0, 100.0);
        if let Ok(mut p) = PREV.lock() {
            *p = Some(current);
        }
        Ok(usage)
    }

    async fn read_memory_info() -> Result<MemoryMetrics> {
        let meminfo = tokio::fs::read_to_string("/proc/meminfo").await?;

        let mut total = 0u64;
        let mut available = 0u64;

        for line in meminfo.lines() {
            if line.starts_with("MemTotal:") {
                total = line
                    .split_whitespace()
                    .nth(1)
                    .and_then(|s| s.parse().ok())
                    .unwrap_or(0)
                    * 1024; // Convert from KB to bytes
            } else if line.starts_with("MemAvailable:") {
                available = line
                    .split_whitespace()
                    .nth(1)
                    .and_then(|s| s.parse().ok())
                    .unwrap_or(0)
                    * 1024;
            }
        }

        // ZFS ARC above its floor is cache the kernel does not count as available: not use
        let arc_freeable = horcrux_common::memory::read_arc().map_or(0, |a| a.freeable());
        let used = horcrux_common::memory::used_without_cache(total, available, arc_freeable);
        let usage_percent = if total > 0 {
            (used as f64 / total as f64) * 100.0
        } else {
            0.0
        };

        Ok(MemoryMetrics {
            total_bytes: total,
            used_bytes: used,
            free_bytes: available,
            usage_percent,
        })
    }

    async fn read_uptime() -> Result<u64> {
        let uptime_str = tokio::fs::read_to_string("/proc/uptime").await?;
        let uptime = uptime_str
            .split_whitespace()
            .next()
            .and_then(|s| s.parse::<f64>().ok())
            .unwrap_or(0.0);
        Ok(uptime as u64)
    }

    async fn read_load_average() -> Result<(f64, f64, f64)> {
        let loadavg = tokio::fs::read_to_string("/proc/loadavg").await?;
        let parts: Vec<&str> = loadavg.split_whitespace().collect();

        let load1 = parts.first().and_then(|s| s.parse().ok()).unwrap_or(0.0);
        let load5 = parts.get(1).and_then(|s| s.parse().ok()).unwrap_or(0.0);
        let load15 = parts.get(2).and_then(|s| s.parse().ok()).unwrap_or(0.0);

        Ok((load1, load5, load15))
    }

    /// Collect resource metrics for health check
    pub async fn collect_resource_metrics(&self) -> Result<NodeMetrics> {
        Self::collect_node_metrics().await
    }

    /// Stop metrics collection (cleanup for graceful shutdown)
    pub async fn stop_collection(&self) {
        self.flush_history().await;
        // Clear all cached metrics
        self.vm_metrics.write().await.clear();
        self.container_metrics.write().await.clear();
        self.storage_metrics.write().await.clear();
        *self.node_metrics.write().await = None;
        tracing::info!("Monitoring collection stopped");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_monitoring_manager() {
        let manager = MonitoringManager::new();
        assert!(manager.get_node_metrics().await.is_none());
    }

    fn vm_sample(id: &str, timestamp: i64, cpu: f64) -> ResourceMetrics {
        ResourceMetrics {
            id: id.to_string(),
            name: id.to_string(),
            timestamp,
            cpu: CpuMetrics {
                usage_percent: cpu,
                cores: 2,
                load_average: 0.0,
            },
            memory: MemoryMetrics {
                total_bytes: 0,
                used_bytes: 0,
                free_bytes: 0,
                usage_percent: 0.0,
            },
            disk: DiskMetrics {
                read_bytes_per_sec: 0,
                write_bytes_per_sec: 0,
                read_iops: 0,
                write_iops: 0,
                total_bytes: 0,
                used_bytes: 0,
            },
            network: NetworkMetrics {
                rx_bytes_per_sec: 0,
                tx_bytes_per_sec: 0,
                rx_packets_per_sec: 0,
                tx_packets_per_sec: 0,
            },
        }
    }

    #[tokio::test]
    async fn node_values_are_stored_under_the_node_prefix() {
        let manager = MonitoringManager::new();
        manager
            .record_node_values(120, &[("mem.guests", 512.0), ("mem.free", 4096.0)])
            .await;
        manager
            .record_node_values(180, &[("mem.guests", 640.0)])
            .await;
        let g = manager.get_history("node.mem.guests", 0, 1000).await;
        assert_eq!(
            g.iter().map(|p| p.value).collect::<Vec<_>>(),
            vec![512.0, 640.0]
        );
        assert_eq!(manager.get_history("node.mem.free", 0, 1000).await.len(), 1);
    }

    #[tokio::test]
    async fn recorded_vm_metrics_are_keyed_by_vm_id_with_capped_history() {
        let mut manager = MonitoringManager::new();
        manager.max_history_points = 3;
        for t in 1..=5 {
            manager
                .record_vm_metrics(vm_sample("web-1", t * 60, t as f64 * 10.0))
                .await;
        }
        let latest = manager.get_vm_metrics("web-1").await.unwrap();
        assert_eq!(latest.timestamp, 300);
        assert_eq!(latest.cpu.usage_percent, 50.0);
        assert_eq!(manager.list_vm_metrics().await.len(), 1);
        let hist = manager.get_history("vm.web-1.cpu.usage", 0, i64::MAX).await;
        let values: Vec<f64> = hist.iter().map(|p| p.value).collect();
        assert_eq!(values, vec![30.0, 40.0, 50.0]);
        // the Summary graphs' other series are kept the same way
        for key in ["mem.usage", "net.rx", "net.tx", "disk.read", "disk.write"] {
            let h = manager
                .get_history(&format!("vm.web-1.{key}"), 0, i64::MAX)
                .await;
            assert_eq!(h.len(), 3, "{key}");
        }
    }

    #[tokio::test]
    async fn retain_vm_metrics_drops_vms_that_are_no_longer_running() {
        let manager = MonitoringManager::new();
        manager.record_vm_metrics(vm_sample("a", 1, 1.0)).await;
        manager.record_vm_metrics(vm_sample("b", 1, 2.0)).await;
        manager.retain_vm_metrics(|id| id == "a").await;
        assert!(manager.get_vm_metrics("a").await.is_some());
        assert!(manager.get_vm_metrics("b").await.is_none());
        // History of the stopped VM is kept for the history endpoint.
        assert_eq!(manager.get_history("vm.b.cpu.usage", 0, 10).await.len(), 1);
    }

    #[tokio::test]
    async fn test_read_memory_info() {
        let result = MonitoringManager::read_memory_info().await;
        assert!(result.is_ok());
        let mem = result.unwrap();
        assert!(mem.total_bytes > 0);
    }
}
