//! The history side of `MonitoringManager`: attaching the on-disk store,
//! recording points into memory and store, and the read API used by the
//! `/api/monitoring/history*` routes. Child module of `monitoring`, so it
//! reaches the manager's private fields.

use super::history_store::{Agg, HistoryConfig, HistoryStore, SeriesInfo};
use super::host_series::{CtSample, CtSampler};
use super::{
    CpuMetrics, DiskMetrics, MemoryMetrics, MonitoringManager, NetworkMetrics, ResourceMetrics,
    TimeSeriesPoint,
};
use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::sync::atomic::Ordering;
use std::sync::{Arc, OnceLock};

pub type StoreHandle = Arc<OnceLock<Arc<HistoryStore>>>;

/// Memory points seeded after a restart cover this long.
const SEED_SECS: i64 = 24 * 3600;

/// Append to the in-memory series (one point per minute: a newer sample of
/// the same minute replaces the older) and queue it for the store.
pub(super) fn record(
    hist: &mut HashMap<String, Vec<TimeSeriesPoint>>,
    store: &StoreHandle,
    key: &str,
    ts: i64,
    value: f64,
    cap: usize,
) {
    let points = hist.entry(key.to_string()).or_default();
    match points.last_mut() {
        Some(l) if l.timestamp.div_euclid(60) == ts.div_euclid(60) => {
            l.timestamp = ts;
            l.value = value;
        }
        _ => points.push(TimeSeriesPoint {
            timestamp: ts,
            value,
        }),
    }
    if points.len() > cap {
        let excess = points.len() - cap;
        points.drain(..excess);
    }
    if let Some(s) = store.get() {
        s.record(key, ts, value);
    }
}

/// Sample every container for one tick: current metrics plus its six history
/// series. A container without a readable cgroup records nothing.
pub(super) async fn collect_containers(
    ids: &[String],
    sampler: &mut CtSampler,
    host_mem_total: u64,
    container_metrics: &tokio::sync::RwLock<HashMap<String, ResourceMetrics>>,
    history: &tokio::sync::RwLock<HashMap<String, Vec<TimeSeriesPoint>>>,
    store: &StoreHandle,
    cap: usize,
) -> u64 {
    let ts = chrono::Utc::now().timestamp();
    sampler.retain(ids);
    let mut mem_sum = 0;
    let mut live = HashMap::new();
    for id in ids {
        let Some(s) = sampler.sample(id, host_mem_total) else {
            continue;
        };
        mem_sum += s.mem_current_bytes;
        let mut hist = history.write().await;
        for (k, v) in &s.series {
            record(
                &mut hist,
                store,
                &format!("container.{id}.{k}"),
                ts,
                *v,
                cap,
            );
        }
        drop(hist);
        live.insert(id.clone(), ct_metrics(id, ts, &s, host_mem_total));
    }
    *container_metrics.write().await = live;
    mem_sum
}

fn ct_metrics(id: &str, ts: i64, s: &CtSample, host_total: u64) -> ResourceMetrics {
    let get = |k: &str| s.series.iter().find(|x| x.0 == k).map_or(0.0, |x| x.1);
    ResourceMetrics {
        id: id.to_string(),
        name: format!("CT-{id}"),
        timestamp: ts,
        cpu: CpuMetrics {
            usage_percent: get("cpu.usage"),
            cores: 1,
            load_average: get("cpu.usage") / 100.0,
        },
        memory: MemoryMetrics {
            total_bytes: host_total,
            used_bytes: s.mem_current_bytes,
            free_bytes: host_total.saturating_sub(s.mem_current_bytes),
            usage_percent: get("mem.usage"),
        },
        disk: DiskMetrics {
            read_bytes_per_sec: get("disk.read") as u64,
            write_bytes_per_sec: get("disk.write") as u64,
            read_iops: 0,
            write_iops: 0,
            total_bytes: 0,
            used_bytes: 0,
        },
        network: NetworkMetrics {
            rx_bytes_per_sec: get("net.rx") as u64,
            tx_bytes_per_sec: get("net.tx") as u64,
            rx_packets_per_sec: 0,
            tx_packets_per_sec: 0,
        },
    }
}

/// What `GET /api/monitoring/history` answers.
#[derive(Debug, Clone, serde::Serialize)]
pub struct HistoryIndex {
    /// Days of history at 5-minute resolution or finer (7 minimum).
    pub history_days: i64,
    /// Longest retention (hourly resolution).
    pub max_days: i64,
    pub persistent: bool,
    pub series: Vec<SeriesInfo>,
}

impl MonitoringManager {
    /// Open the on-disk store in `dir`, seed the in-memory history from its
    /// last 24 hours and start its flusher and pruning tasks. A store that
    /// cannot be opened leaves the manager memory-only.
    pub async fn attach_store(&self, dir: &Path, cfg: HistoryConfig) {
        let store = match HistoryStore::open(dir, cfg).await {
            Ok(s) => s,
            Err(e) => {
                tracing::warn!("metrics history store unavailable, keeping memory only: {e}");
                return;
            }
        };
        if let Err(e) = store.prune().await {
            tracing::warn!("metrics history prune on start failed: {e}");
        }
        let now = chrono::Utc::now().timestamp();
        match store.load_recent(now - SEED_SECS).await {
            Ok(seed) => {
                let mut hist = self.history.write().await;
                for (key, mut pts) in seed {
                    let mem = hist.entry(key).or_default();
                    pts.retain(|p| mem.last().is_none_or(|l| p.timestamp > l.timestamp));
                    mem.extend(pts);
                    if mem.len() > self.max_history_points {
                        let excess = mem.len() - self.max_history_points;
                        mem.drain(..excess);
                    }
                }
            }
            Err(e) => tracing::warn!("seeding metrics history failed: {e}"),
        }
        store.spawn_background();
        let _ = self.store.set(store);
    }

    /// Write every queued sample to disk (graceful shutdown, tests).
    pub async fn flush_history(&self) {
        if let Some(s) = self.store.get() {
            if let Err(e) = s.flush(true).await {
                tracing::warn!("metrics history flush failed: {e}");
            }
        }
    }

    /// Flush and close the store.
    pub async fn close_history(&self) {
        if let Some(s) = self.store.get() {
            s.close().await;
        }
    }

    /// Running guests' memory in MiB, set by the VM collector.
    pub fn set_vm_guests_memory_mib(&self, mib: u64) {
        self.guests_mem_mib.store(mib, Ordering::Relaxed);
    }

    pub fn vm_guests_memory_mib(&self) -> u64 {
        self.guests_mem_mib.load(Ordering::Relaxed)
    }

    /// History of one series. Without `step`/`agg` and for ranges the memory
    /// copy covers (from within the last 24 h, or no `from`) this is the
    /// same as `get_history`; wider ranges, an explicit `step` or `agg` read
    /// the store with an automatic step.
    pub async fn get_history_ex(
        &self,
        key: &str,
        from: i64,
        to: i64,
        step: Option<i64>,
        agg: Option<Agg>,
    ) -> Vec<TimeSeriesPoint> {
        let now = chrono::Utc::now().timestamp();
        let memory_ok = step.is_none() && agg.is_none() && (from <= 0 || from >= now - SEED_SECS);
        if !memory_ok {
            if let Some(s) = self.store.get() {
                match s.query(key, from, to, step, agg.unwrap_or(Agg::Avg)).await {
                    Ok(p) if !p.is_empty() => return p,
                    Ok(_) => {}
                    Err(e) => tracing::warn!("history read failed: {e}"),
                }
            }
        }
        self.get_history(key, from, to).await
    }

    /// Several series in one call.
    pub async fn get_history_multi(
        &self,
        keys: &[String],
        from: i64,
        to: i64,
        step: Option<i64>,
        agg: Option<Agg>,
    ) -> BTreeMap<String, Vec<TimeSeriesPoint>> {
        let mut out = BTreeMap::new();
        for k in keys {
            out.insert(k.clone(), self.get_history_ex(k, from, to, step, agg).await);
        }
        out
    }

    /// Known series (store plus memory) and the retention.
    pub async fn history_index(&self) -> HistoryIndex {
        let mut by_key: BTreeMap<String, SeriesInfo> = BTreeMap::new();
        let (days, max_days, persistent) = match self.store.get() {
            Some(s) => {
                if let Ok(list) = s.list_series().await {
                    for i in list {
                        by_key.insert(i.key.clone(), i);
                    }
                }
                let c = s.config();
                (c.history_days(), c.h1_days, true)
            }
            None => (1, 1, false),
        };
        for (k, pts) in self.history.read().await.iter() {
            let (Some(f), Some(l)) = (pts.first(), pts.last()) else {
                continue;
            };
            let e = by_key.entry(k.clone()).or_insert(SeriesInfo {
                key: k.clone(),
                first: Some(f.timestamp),
                last: Some(l.timestamp),
            });
            e.first = Some(e.first.map_or(f.timestamp, |x| x.min(f.timestamp)));
            e.last = Some(e.last.map_or(l.timestamp, |x| x.max(l.timestamp)));
        }
        HistoryIndex {
            history_days: days,
            max_days,
            persistent,
            series: by_key.into_values().collect(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(id: &str, ts: i64, v: f64) -> ResourceMetrics {
        let mut m = ct_metrics(id, ts, &CtSample::default(), 0);
        m.cpu.usage_percent = v;
        m
    }

    #[tokio::test]
    async fn samples_of_one_minute_collapse_in_memory() {
        let m = MonitoringManager::new();
        let base = 1_700_000_040; // on a minute
        for i in 0..6 {
            m.record_vm_metrics(sample("v", base + i * 10, i as f64))
                .await;
        }
        let h = m.get_history("vm.v.cpu.usage", 0, i64::MAX).await;
        assert_eq!(h.len(), 1);
        assert_eq!(h[0].value, 5.0);
    }

    #[tokio::test]
    async fn manager_history_survives_a_restart() {
        let dir = tempfile::tempdir().unwrap();
        let now = chrono::Utc::now().timestamp();
        {
            let m = MonitoringManager::new();
            m.attach_store(dir.path(), HistoryConfig::default()).await;
            for i in 0..20 {
                m.record_vm_metrics(sample("web", now - 3600 + i * 60, i as f64))
                    .await;
            }
            m.close_history().await;
        }
        let m = MonitoringManager::new();
        m.attach_store(dir.path(), HistoryConfig::default()).await;
        // seeded into memory
        let h = m.get_history("vm.web.cpu.usage", 0, i64::MAX).await;
        assert_eq!(h.len(), 20);
        assert_eq!(h[19].value, 19.0);
        // 7 day read goes to the store
        let week = m
            .get_history_ex("vm.web.cpu.usage", now - 7 * 86_400, now, None, None)
            .await;
        assert!(!week.is_empty());
        let idx = m.history_index().await;
        assert!(idx.persistent && idx.history_days >= 7);
        assert!(idx.series.iter().any(|s| s.key == "vm.web.net.rx"));
        let multi = m
            .get_history_multi(
                &["vm.web.cpu.usage".into(), "nope".into()],
                now - 7 * 86_400,
                now,
                Some(300),
                Some(Agg::Max),
            )
            .await;
        assert!(multi["nope"].is_empty());
        assert!(!multi["vm.web.cpu.usage"].is_empty());
        m.close_history().await;
    }
}
