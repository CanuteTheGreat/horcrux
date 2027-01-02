//! Bounded on-disk metrics history (`metrics-history.db`, its own SQLite file
//! so a corrupt or large store never harms the main database).
//!
//! Layout: every series (`node.cpu.usage`, `vm.<id>.net.rx`, ...) is kept in
//! fixed-size blob chunks in three tiers:
//!
//! | tier | resolution          | values      | chunk span | default retention |
//! |------|---------------------|-------------|------------|-------------------|
//! | 0    | 1 minute            | avg         | 1 hour     | 48 hours          |
//! | 1    | 5 minutes           | avg + max   | 12 hours   | 14 days           |
//! | 2    | 1 hour              | avg + max   | 5 days     | 90 days           |
//!
//! A missing sample is a NaN slot: nothing is written for a guest that has no
//! metric. Writers only touch the store through [`HistoryStore::record`]
//! (a mutex-guarded in-memory map, never blocks on disk) and a flusher task
//! that writes one transaction per minute. Readers use the pool directly.

use super::TimeSeriesPoint;
use sqlx::sqlite::{
    SqliteAutoVacuum, SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteSynchronous,
};
use sqlx::{Row, SqlitePool};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use tracing::{debug, info, warn};

pub const STORE_FILE: &str = "metrics-history.db";
const MIB: u64 = 1024 * 1024;
const MAX_PENDING: usize = 400_000;

#[derive(Clone, Copy)]
struct Tier {
    slot: i64,
    span: i64,
    width: usize,
}
const TIERS: [Tier; 3] = [
    Tier {
        slot: 60,
        span: 3600,
        width: 1,
    },
    Tier {
        slot: 300,
        span: 43_200,
        width: 2,
    },
    Tier {
        slot: 3600,
        span: 432_000,
        width: 2,
    },
];
impl Tier {
    fn slots(&self) -> usize {
        (self.span / self.slot) as usize
    }
    fn len(&self) -> usize {
        self.slots() * self.width
    }
}

/// Retention and size settings.
#[derive(Debug, Clone)]
pub struct HistoryConfig {
    /// 1-minute tier, hours.
    pub raw_hours: i64,
    /// 5-minute tier (avg+max), days. Never below 7.
    pub m5_days: i64,
    /// 1-hour tier (avg+max), days.
    pub h1_days: i64,
    /// Size cap of the file (db + wal) in bytes.
    pub max_bytes: u64,
}

impl Default for HistoryConfig {
    fn default() -> Self {
        Self {
            raw_hours: 48,
            m5_days: 14,
            h1_days: 90,
            max_bytes: 128 * MIB,
        }
    }
}

impl HistoryConfig {
    /// `HORCRUX_METRICS_HISTORY_DAYS` (5-minute tier, min 7) and
    /// `HORCRUX_METRICS_HISTORY_MAX_MB` (min 1).
    pub fn from_env() -> Self {
        let mut c = Self::default();
        if let Some(d) = std::env::var("HORCRUX_METRICS_HISTORY_DAYS")
            .ok()
            .and_then(|v| v.parse().ok())
        {
            c.m5_days = d;
        }
        if let Some(m) = std::env::var("HORCRUX_METRICS_HISTORY_MAX_MB")
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
        {
            c.max_bytes = m * MIB;
        }
        c.normalized()
    }

    pub fn normalized(mut self) -> Self {
        self.m5_days = self.m5_days.max(7);
        self.raw_hours = self.raw_hours.clamp(2, self.m5_days * 24);
        self.h1_days = self.h1_days.max(self.m5_days);
        self.max_bytes = self.max_bytes.max(MIB / 16);
        self
    }

    fn retention(&self, tier: usize) -> i64 {
        match tier {
            0 => self.raw_hours * 3600,
            1 => self.m5_days * 86_400,
            _ => self.h1_days * 86_400,
        }
    }

    /// Days of history at 5-minute resolution or finer (what the UI shows).
    pub fn history_days(&self) -> i64 {
        self.m5_days
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Agg {
    Avg,
    Max,
}

impl Agg {
    pub fn parse(s: &str) -> Option<Agg> {
        match s.to_ascii_lowercase().as_str() {
            "avg" | "mean" => Some(Agg::Avg),
            "max" => Some(Agg::Max),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct SeriesInfo {
    pub key: String,
    pub first: Option<i64>,
    pub last: Option<i64>,
}

#[derive(Clone, Copy)]
struct Acc {
    sum: f64,
    n: u32,
}

pub struct HistoryStore {
    pool: SqlitePool,
    path: PathBuf,
    cfg: HistoryConfig,
    pending: Mutex<HashMap<(String, i64), Acc>>,
    ids: Mutex<HashMap<String, i64>>,
    write_lock: tokio::sync::Mutex<()>,
}

fn now_ts() -> i64 {
    chrono::Utc::now().timestamp()
}

fn encode(v: &[f32]) -> Vec<u8> {
    let mut out = Vec::with_capacity(v.len() * 4);
    for x in v {
        out.extend_from_slice(&x.to_le_bytes());
    }
    out
}

fn decode(bytes: &[u8], tier: Tier) -> Vec<f32> {
    if bytes.len() != tier.len() * 4 {
        return vec![f32::NAN; tier.len()];
    }
    (0..tier.len())
        .map(|i| {
            f32::from_le_bytes([
                bytes[4 * i],
                bytes[4 * i + 1],
                bytes[4 * i + 2],
                bytes[4 * i + 3],
            ])
        })
        .collect()
}

/// (avg, max) of the non-NaN values.
fn avg_max(vals: impl Iterator<Item = f32>) -> Option<(f32, f32)> {
    let (mut s, mut n, mut m) = (0f64, 0u32, f32::MIN);
    for v in vals.filter(|v| !v.is_nan()) {
        s += v as f64;
        n += 1;
        m = m.max(v);
    }
    (n > 0).then_some(((s / n as f64) as f32, m))
}

/// Steps the automatic choice picks from.
const NICE_STEPS: [i64; 13] = [
    60, 120, 300, 600, 900, 1800, 3600, 7200, 14_400, 21_600, 43_200, 86_400, 172_800,
];

/// Smallest nice step that keeps `span` under about `target` points.
pub fn auto_step(span: i64, target: i64) -> i64 {
    let ideal = (span / target.max(1)).max(1);
    NICE_STEPS
        .iter()
        .copied()
        .find(|s| *s >= ideal)
        .unwrap_or(172_800)
}

impl HistoryStore {
    /// Open (or create) the store in `dir`. A file that cannot be opened is
    /// moved aside and replaced by a fresh one.
    pub async fn open(dir: &Path, cfg: HistoryConfig) -> Result<Arc<Self>, sqlx::Error> {
        std::fs::create_dir_all(dir).ok();
        let path = dir.join(STORE_FILE);
        match Self::open_path(&path, cfg.clone()).await {
            Ok(s) => Ok(s),
            Err(e) => {
                warn!("metrics history store unusable ({e}); starting a new one");
                let aside = dir.join(format!("{STORE_FILE}.corrupt-{}", now_ts()));
                std::fs::rename(&path, aside).ok();
                std::fs::remove_file(dir.join(format!("{STORE_FILE}-wal"))).ok();
                std::fs::remove_file(dir.join(format!("{STORE_FILE}-shm"))).ok();
                Self::open_path(&path, cfg).await
            }
        }
    }

    async fn open_path(path: &Path, cfg: HistoryConfig) -> Result<Arc<Self>, sqlx::Error> {
        let opts = SqliteConnectOptions::new()
            .filename(path)
            .create_if_missing(true)
            .journal_mode(SqliteJournalMode::Wal)
            // durability-allow: metrics history only. A power cut may lose the last seconds to minutes of graph points (they are
            // sampled again right after the boot); nothing in this file is a setting, a user, a secret, a licence, an audit row or cluster state.
            .synchronous(SqliteSynchronous::Normal)
            .auto_vacuum(SqliteAutoVacuum::Incremental)
            .busy_timeout(std::time::Duration::from_secs(10));
        let pool = SqlitePoolOptions::new()
            .max_connections(4)
            .connect_with(opts)
            .await?;
        // sqlx applies journal_mode first, which fixes the file's vacuum mode
        // at 'none': set incremental (and rebuild) when it is not.
        let av: i64 = sqlx::query_scalar("PRAGMA auto_vacuum")
            .fetch_one(&pool)
            .await?;
        if av != 2 {
            sqlx::query("PRAGMA auto_vacuum = INCREMENTAL")
                .execute(&pool)
                .await?;
            sqlx::query("VACUUM").execute(&pool).await?;
        }
        sqlx::query(
            "CREATE TABLE IF NOT EXISTS series(
                id INTEGER PRIMARY KEY,
                key TEXT NOT NULL UNIQUE,
                first_ts INTEGER,
                last_ts INTEGER)",
        )
        .execute(&pool)
        .await?;
        sqlx::query(
            "CREATE TABLE IF NOT EXISTS chunk(
                id INTEGER PRIMARY KEY,
                series INTEGER NOT NULL,
                tier INTEGER NOT NULL,
                bucket INTEGER NOT NULL,
                data BLOB NOT NULL,
                UNIQUE(series, tier, bucket))",
        )
        .execute(&pool)
        .await?;
        // Fails on a damaged file, which is what `open` falls back on.
        let ok: String = sqlx::query_scalar("PRAGMA quick_check(1)")
            .fetch_one(&pool)
            .await?;
        if ok != "ok" {
            return Err(sqlx::Error::Protocol(format!("quick_check: {ok}")));
        }
        Ok(Arc::new(Self {
            pool,
            path: path.to_path_buf(),
            cfg: cfg.normalized(),
            pending: Mutex::new(HashMap::new()),
            ids: Mutex::new(HashMap::new()),
            write_lock: tokio::sync::Mutex::new(()),
        }))
    }

    pub fn config(&self) -> &HistoryConfig {
        &self.cfg
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Queue one sample. Never touches the disk; samples of the same minute
    /// are averaged. Called from the request/collector paths.
    pub fn record(&self, key: &str, ts: i64, value: f64) {
        // a disposable domain leaves nothing behind: no history is kept under its id (docs/DOMAINS.md)
        if !value.is_finite() || horcrux_common::redact::contains(key) {
            return;
        }
        let minute = ts - ts.rem_euclid(60);
        if let Ok(mut p) = self.pending.lock() {
            if p.len() >= MAX_PENDING && !p.contains_key(&(key.to_string(), minute)) {
                return;
            }
            let a = p
                .entry((key.to_string(), minute))
                .or_insert(Acc { sum: 0.0, n: 0 });
            a.sum += value;
            a.n += 1;
        }
    }

    /// Write every queued minute that is complete (`all`: also the current
    /// one) in one transaction. Returns the number of points written.
    pub async fn flush(&self, all: bool) -> Result<usize, sqlx::Error> {
        // A final flush must join a background transaction even when that
        // writer has already drained the entire pending map.
        let _g = self.write_lock.lock().await;
        let cutoff = if all {
            i64::MAX
        } else {
            now_ts() - now_ts().rem_euclid(60)
        };
        let drained: Vec<(String, i64, f64)> = {
            let mut p = match self.pending.lock() {
                Ok(p) => p,
                Err(_) => return Ok(0),
            };
            let keys: Vec<(String, i64)> = p.keys().filter(|(_, m)| *m < cutoff).cloned().collect();
            keys.into_iter()
                .filter_map(|k| p.remove(&k).map(|a| (k.0, k.1, a.sum / a.n as f64)))
                .collect()
        };
        if drained.is_empty() {
            return Ok(0);
        }
        let refs: Vec<(&str, i64, f64)> = drained.iter().map(|(k, t, v)| (&**k, *t, *v)).collect();
        match self.write_points(&refs).await {
            Ok(n) => {
                // Keep the WAL (and so the file) small.
                sqlx::query("PRAGMA wal_checkpoint(TRUNCATE)")
                    .execute(&self.pool)
                    .await
                    .ok();
                Ok(n)
            }
            Err(e) => {
                if let Ok(mut ids) = self.ids.lock() {
                    ids.clear();
                }
                if let Ok(mut p) = self.pending.lock() {
                    for (k, t, v) in drained {
                        let a = p.entry((k, t)).or_insert(Acc { sum: 0.0, n: 0 });
                        a.sum += v;
                        a.n += 1;
                    }
                }
                Err(e)
            }
        }
    }

    async fn series_id(
        &self,
        tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
        key: &str,
    ) -> Result<i64, sqlx::Error> {
        if let Some(id) = self.ids.lock().ok().and_then(|m| m.get(key).copied()) {
            return Ok(id);
        }
        sqlx::query("INSERT INTO series(key) VALUES(?) ON CONFLICT(key) DO NOTHING")
            .bind(key)
            .execute(&mut **tx)
            .await?;
        let id: i64 = sqlx::query_scalar("SELECT id FROM series WHERE key = ?")
            .bind(key)
            .fetch_one(&mut **tx)
            .await?;
        if let Ok(mut m) = self.ids.lock() {
            m.insert(key.to_string(), id);
        }
        Ok(id)
    }

    /// Write minute averages `(key, minute timestamp, value)` in one
    /// transaction and refresh the 5-minute and hourly tiers they touch.
    /// Callers serialise through `write_lock` (see `flush`).
    pub async fn write_points(&self, points: &[(&str, i64, f64)]) -> Result<usize, sqlx::Error> {
        let mut by_key: BTreeMap<&str, Vec<(i64, f32)>> = BTreeMap::new();
        for (k, t, v) in points {
            if v.is_finite() && !horcrux_common::redact::contains(k) {
                by_key.entry(k).or_default().push((*t, *v as f32));
            }
        }
        let mut tx = self.pool.begin().await?;
        let mut written = 0;
        for (key, pts) in by_key {
            let sid = self.series_id(&mut tx, key).await?;
            let mut cache: HashMap<(usize, i64), (Vec<f32>, bool)> = HashMap::new();
            let mut t1_slots: HashSet<i64> = HashSet::new();
            let mut hours: HashSet<i64> = HashSet::new();
            let (mut lo, mut hi) = (i64::MAX, i64::MIN);
            for (ts, v) in &pts {
                let minute = ts - ts.rem_euclid(60);
                load(&mut tx, &mut cache, sid, 0, minute.div_euclid(3600)).await?;
                let e = cache.get_mut(&(0, minute.div_euclid(3600))).unwrap();
                e.0[(minute.rem_euclid(3600) / 60) as usize] = *v;
                e.1 = true;
                t1_slots.insert(minute.div_euclid(300));
                hours.insert(minute.div_euclid(3600));
                lo = lo.min(minute);
                hi = hi.max(minute);
                written += 1;
            }
            for s5 in t1_slots {
                let ts5 = s5 * 300;
                let b0 = ts5.div_euclid(3600);
                let first = (ts5.rem_euclid(3600) / 60) as usize;
                let vals: Vec<f32> = cache[&(0, b0)].0[first..first + 5].to_vec();
                if let Some((a, m)) = avg_max(vals.into_iter()) {
                    let b1 = ts5.div_euclid(43_200);
                    load(&mut tx, &mut cache, sid, 1, b1).await?;
                    let e = cache.get_mut(&(1, b1)).unwrap();
                    let i = (ts5.rem_euclid(43_200) / 300) as usize * 2;
                    e.0[i] = a;
                    e.0[i + 1] = m;
                    e.1 = true;
                }
            }
            for h in hours {
                let tsh = h * 3600;
                let (a, m) = match avg_max(cache[&(0, h)].0.iter().copied()) {
                    Some(x) => x,
                    None => continue,
                };
                let b2 = tsh.div_euclid(432_000);
                load(&mut tx, &mut cache, sid, 2, b2).await?;
                let e = cache.get_mut(&(2, b2)).unwrap();
                let i = (tsh.rem_euclid(432_000) / 3600) as usize * 2;
                e.0[i] = a;
                e.0[i + 1] = m;
                e.1 = true;
            }
            for ((tier, bucket), (data, dirty)) in &cache {
                if !*dirty {
                    continue;
                }
                sqlx::query(
                    "INSERT INTO chunk(series, tier, bucket, data) VALUES(?,?,?,?)
                     ON CONFLICT(series, tier, bucket) DO UPDATE SET data = excluded.data",
                )
                .bind(sid)
                .bind(*tier as i64)
                .bind(bucket)
                .bind(encode(data))
                .execute(&mut *tx)
                .await?;
            }
            sqlx::query(
                "UPDATE series SET first_ts = MIN(COALESCE(first_ts, ?1), ?1),
                                   last_ts = MAX(COALESCE(last_ts, ?2), ?2) WHERE id = ?3",
            )
            .bind(lo)
            .bind(hi)
            .bind(sid)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(written)
    }

    /// Native-resolution rows `(ts, avg, max)` of one tier.
    async fn read_tier(
        &self,
        key: &str,
        tier: usize,
        from: i64,
        to: i64,
    ) -> Result<BTreeMap<i64, (f64, f64)>, sqlx::Error> {
        let t = TIERS[tier];
        let rows = sqlx::query(
            "SELECT c.bucket, c.data FROM chunk c JOIN series s ON s.id = c.series
             WHERE s.key = ? AND c.tier = ? AND c.bucket BETWEEN ? AND ? ORDER BY c.bucket",
        )
        .bind(key)
        .bind(tier as i64)
        .bind(from.div_euclid(t.span))
        .bind(to.div_euclid(t.span))
        .fetch_all(&self.pool)
        .await?;
        let mut out = BTreeMap::new();
        for r in rows {
            let bucket: i64 = r.get(0);
            let data = decode(r.get::<Vec<u8>, _>(1).as_slice(), t);
            for i in 0..t.slots() {
                let ts = bucket * t.span + i as i64 * t.slot;
                if ts < from - (from.rem_euclid(t.slot)) || ts > to {
                    continue;
                }
                let a = data[i * t.width];
                if a.is_nan() {
                    continue;
                }
                let m = if t.width == 2 { data[i * 2 + 1] } else { a };
                out.insert(ts, (a as f64, m as f64));
            }
        }
        Ok(out)
    }

    /// Points of `key` in `[from, to]` (unix seconds). `step` in seconds
    /// (None = automatic, about 720 points), `agg` picks avg or max per bin.
    pub async fn query(
        &self,
        key: &str,
        from: i64,
        to: i64,
        step: Option<i64>,
        agg: Agg,
    ) -> Result<Vec<TimeSeriesPoint>, sqlx::Error> {
        self.query_at(now_ts(), key, from, to, step, agg).await
    }

    pub async fn query_at(
        &self,
        now: i64,
        key: &str,
        from: i64,
        to: i64,
        step: Option<i64>,
        agg: Agg,
    ) -> Result<Vec<TimeSeriesPoint>, sqlx::Error> {
        let from = from.max(now - self.cfg.retention(2));
        let to = to.min(now + 60);
        if to < from {
            return Ok(Vec::new());
        }
        let step0 = match step {
            Some(s) => s.max(60),
            None => auto_step(to - from, 720),
        };
        let age = now - from;
        let tier = if age > self.cfg.retention(1) {
            2
        } else if age > self.cfg.retention(0) || (agg == Agg::Max && step0 >= 300) {
            1
        } else {
            0
        };
        let slot = TIERS[tier].slot;
        let step = step0.max(slot);
        let mut native = self.read_tier(key, tier, from, to).await?;
        if tier == 0 {
            // Minutes not flushed yet.
            if let Ok(p) = self.pending.lock() {
                for ((k, m), a) in p.iter() {
                    if k == key && *m >= from - from.rem_euclid(60) && *m <= to {
                        let v = a.sum / a.n as f64;
                        native.insert(*m, (v, v));
                    }
                }
            }
        }
        let mut bins: BTreeMap<i64, (f64, u32, f64)> = BTreeMap::new();
        for (ts, (a, m)) in native {
            let b = bins
                .entry(ts.div_euclid(step) * step)
                .or_insert((0.0, 0, f64::MIN));
            b.0 += a;
            b.1 += 1;
            b.2 = b.2.max(m);
        }
        Ok(bins
            .into_iter()
            .map(|(timestamp, (s, n, m))| TimeSeriesPoint {
                timestamp,
                value: match agg {
                    Agg::Avg => s / n as f64,
                    Agg::Max => m,
                },
            })
            .collect())
    }

    /// All known series with first and last timestamp.
    pub async fn list_series(&self) -> Result<Vec<SeriesInfo>, sqlx::Error> {
        let rows = sqlx::query("SELECT key, first_ts, last_ts FROM series ORDER BY key")
            .fetch_all(&self.pool)
            .await?;
        let mut out: Vec<SeriesInfo> = rows
            .iter()
            .map(|r| SeriesInfo {
                key: r.get(0),
                first: r.get(1),
                last: r.get(2),
            })
            .collect();
        if let Ok(p) = self.pending.lock() {
            for (k, m) in p.keys() {
                match out.iter_mut().find(|s| &s.key == k) {
                    Some(s) => {
                        s.last = Some(s.last.map_or(*m, |l| l.max(*m)));
                        s.first = Some(s.first.map_or(*m, |f| f.min(*m)));
                    }
                    None => out.push(SeriesInfo {
                        key: k.clone(),
                        first: Some(*m),
                        last: Some(*m),
                    }),
                }
            }
        }
        out.sort_by(|a, b| a.key.cmp(&b.key));
        Ok(out)
    }

    /// Minute points of every series since `since` (seeds the in-memory
    /// history after a restart).
    pub async fn load_recent(
        &self,
        since: i64,
    ) -> Result<Vec<(String, Vec<TimeSeriesPoint>)>, sqlx::Error> {
        let t = TIERS[0];
        let rows = sqlx::query(
            "SELECT s.key, c.bucket, c.data FROM chunk c JOIN series s ON s.id = c.series
             WHERE c.tier = 0 AND c.bucket >= ? ORDER BY s.key, c.bucket",
        )
        .bind(since.div_euclid(t.span))
        .fetch_all(&self.pool)
        .await?;
        let mut out: Vec<(String, Vec<TimeSeriesPoint>)> = Vec::new();
        for r in rows {
            let key: String = r.get(0);
            let bucket: i64 = r.get(1);
            let data = decode(r.get::<Vec<u8>, _>(2).as_slice(), t);
            if out.last().map(|l| l.0 != key).unwrap_or(true) {
                out.push((key, Vec::new()));
            }
            let pts = &mut out.last_mut().unwrap().1;
            for (i, v) in data.iter().enumerate() {
                let ts = bucket * t.span + i as i64 * 60;
                if !v.is_nan() && ts >= since {
                    pts.push(TimeSeriesPoint {
                        timestamp: ts,
                        value: *v as f64,
                    });
                }
            }
        }
        out.retain(|(_, p)| !p.is_empty());
        Ok(out)
    }

    /// Size of db + wal on disk.
    pub fn file_bytes(&self) -> u64 {
        let p = self.path.to_string_lossy();
        [p.to_string(), format!("{p}-wal")]
            .iter()
            .filter_map(|f| std::fs::metadata(f).ok())
            .map(|m| m.len())
            .sum()
    }

    async fn used_bytes(&self) -> Result<u64, sqlx::Error> {
        let pc: i64 = sqlx::query_scalar("PRAGMA page_count")
            .fetch_one(&self.pool)
            .await?;
        let fl: i64 = sqlx::query_scalar("PRAGMA freelist_count")
            .fetch_one(&self.pool)
            .await?;
        let ps: i64 = sqlx::query_scalar("PRAGMA page_size")
            .fetch_one(&self.pool)
            .await?;
        Ok((pc - fl).max(0) as u64 * ps as u64)
    }

    /// Drop expired chunks and series without data, then enforce the size
    /// cap. Run on start and hourly.
    pub async fn prune(&self) -> Result<(), sqlx::Error> {
        self.prune_at(now_ts()).await
    }

    pub async fn prune_at(&self, now: i64) -> Result<(), sqlx::Error> {
        let _g = self.write_lock.lock().await;
        let mut tx = self.pool.begin().await?;
        for (i, t) in TIERS.iter().enumerate() {
            let min_bucket = (now - self.cfg.retention(i)).div_euclid(t.span);
            sqlx::query("DELETE FROM chunk WHERE tier = ? AND bucket < ?")
                .bind(i as i64)
                .bind(min_bucket)
                .execute(&mut *tx)
                .await?;
        }
        sqlx::query("DELETE FROM series WHERE id NOT IN (SELECT DISTINCT series FROM chunk)")
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        if let Ok(mut ids) = self.ids.lock() {
            ids.clear();
        }
        self.refresh_first_ts().await?;
        self.shrink().await?;
        self.enforce_cap().await?;
        Ok(())
    }

    /// Give free pages back to the filesystem (vacuum, then fold the WAL).
    async fn shrink(&self) -> Result<(), sqlx::Error> {
        sqlx::query("PRAGMA incremental_vacuum")
            .execute(&self.pool)
            .await?;
        sqlx::query("PRAGMA wal_checkpoint(TRUNCATE)")
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    async fn refresh_first_ts(&self) -> Result<(), sqlx::Error> {
        let rows = sqlx::query("SELECT series, tier, MIN(bucket) FROM chunk GROUP BY series, tier")
            .fetch_all(&self.pool)
            .await?;
        let mut first: HashMap<i64, i64> = HashMap::new();
        for r in rows {
            let (sid, tier, bucket): (i64, i64, i64) = (r.get(0), r.get(1), r.get(2));
            let t = TIERS[tier as usize];
            let data: Option<Vec<u8>> = sqlx::query_scalar(
                "SELECT data FROM chunk WHERE series = ? AND tier = ? AND bucket = ?",
            )
            .bind(sid)
            .bind(tier)
            .bind(bucket)
            .fetch_optional(&self.pool)
            .await?;
            let Some(data) = data else { continue };
            let d = decode(&data, t);
            if let Some(i) = (0..t.slots()).find(|i| !d[i * t.width].is_nan()) {
                let ts = bucket * t.span + i as i64 * t.slot;
                first
                    .entry(sid)
                    .and_modify(|f| *f = (*f).min(ts))
                    .or_insert(ts);
            }
        }
        let mut tx = self.pool.begin().await?;
        for (sid, ts) in first {
            sqlx::query("UPDATE series SET first_ts = ? WHERE id = ?")
                .bind(ts)
                .bind(sid)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await
    }

    /// While the file is over the cap, drop the oldest chunks of the series
    /// holding the most data.
    async fn enforce_cap(&self) -> Result<(), sqlx::Error> {
        let cap = self.cfg.max_bytes;
        if self.file_bytes() <= cap {
            return Ok(());
        }
        self.shrink().await?;
        if self.file_bytes() <= cap {
            return Ok(());
        }
        warn!(
            "metrics history over its cap ({} bytes): dropping oldest rows",
            cap
        );
        let target = cap / 10 * 9;
        for _ in 0..10_000 {
            if self.used_bytes().await? <= target {
                break;
            }
            let big: Option<i64> = sqlx::query_scalar(
                "SELECT series FROM chunk GROUP BY series ORDER BY SUM(LENGTH(data)) DESC LIMIT 1",
            )
            .fetch_optional(&self.pool)
            .await?;
            let Some(sid) = big else { break };
            let rows = sqlx::query("SELECT id, tier, bucket FROM chunk WHERE series = ?")
                .bind(sid)
                .fetch_all(&self.pool)
                .await?;
            let mut chunks: Vec<(i64, i64)> = rows
                .iter()
                .map(|r| {
                    let (id, tier, bucket): (i64, i64, i64) = (r.get(0), r.get(1), r.get(2));
                    (bucket * TIERS[tier as usize].span, id)
                })
                .collect();
            chunks.sort();
            let n = (chunks.len() / 10).max(1);
            let mut tx = self.pool.begin().await?;
            for (_, id) in chunks.into_iter().take(n) {
                sqlx::query("DELETE FROM chunk WHERE id = ?")
                    .bind(id)
                    .execute(&mut *tx)
                    .await?;
            }
            tx.commit().await?;
        }
        sqlx::query("DELETE FROM series WHERE id NOT IN (SELECT DISTINCT series FROM chunk)")
            .execute(&self.pool)
            .await?;
        if let Ok(mut ids) = self.ids.lock() {
            ids.clear();
        }
        self.refresh_first_ts().await?;
        self.shrink().await?;
        Ok(())
    }

    /// Flush everything queued and close the pool.
    pub async fn close(&self) {
        if let Err(e) = self.flush(true).await {
            warn!("metrics history final flush failed: {e}");
        }
        self.pool.close().await;
    }

    /// Start the minute flusher and the hourly pruning pass. The tasks hold
    /// only a weak reference: dropping the store ends them.
    pub fn spawn_background(self: &Arc<Self>) {
        let weak = Arc::downgrade(self);
        tokio::spawn(async move {
            let mut flush_tick = tokio::time::interval(std::time::Duration::from_secs(60));
            let mut prune_tick = tokio::time::interval(std::time::Duration::from_secs(3600));
            loop {
                tokio::select! {
                    _ = flush_tick.tick() => {
                        let Some(s) = weak.upgrade() else { break };
                        match s.flush(false).await {
                            Ok(n) => debug!("metrics history: wrote {n} points"),
                            Err(e) => warn!("metrics history flush failed: {e}"),
                        }
                    }
                    _ = prune_tick.tick() => {
                        let Some(s) = weak.upgrade() else { break };
                        match s.prune().await {
                            Ok(()) => info!("metrics history pruned ({} bytes)", s.file_bytes()),
                            Err(e) => warn!("metrics history prune failed: {e}"),
                        }
                    }
                }
            }
        });
    }
}

async fn load(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    cache: &mut HashMap<(usize, i64), (Vec<f32>, bool)>,
    sid: i64,
    tier: usize,
    bucket: i64,
) -> Result<(), sqlx::Error> {
    if cache.contains_key(&(tier, bucket)) {
        return Ok(());
    }
    let row: Option<Vec<u8>> =
        sqlx::query_scalar("SELECT data FROM chunk WHERE series = ? AND tier = ? AND bucket = ?")
            .bind(sid)
            .bind(tier as i64)
            .bind(bucket)
            .fetch_optional(&mut **tx)
            .await?;
    let data = match row {
        Some(b) => decode(&b, TIERS[tier]),
        None => vec![f32::NAN; TIERS[tier].len()],
    };
    cache.insert((tier, bucket), (data, false));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const T0: i64 = 1_800_000_000 - 1_800_000_000 % 432_000; // bucket aligned

    async fn open(dir: &Path, cfg: HistoryConfig) -> Arc<HistoryStore> {
        HistoryStore::open(dir, cfg).await.unwrap()
    }

    #[test]
    fn auto_step_targets_about_720_points() {
        assert_eq!(auto_step(3600, 720), 60);
        assert_eq!(auto_step(86_400, 720), 120);
        assert_eq!(auto_step(7 * 86_400, 720), 900);
        assert_eq!(auto_step(90 * 86_400, 720), 14_400);
    }

    #[test]
    fn config_never_goes_below_seven_days() {
        let c = HistoryConfig {
            m5_days: 1,
            h1_days: 2,
            ..Default::default()
        }
        .normalized();
        assert_eq!(c.history_days(), 7);
        assert!(c.h1_days >= 7);
    }

    #[tokio::test]
    async fn downsampling_keeps_avg_and_max() {
        let d = tempfile::tempdir().unwrap();
        let s = open(d.path(), HistoryConfig::default()).await;
        // 10 minutes of 1..=10 starting on a 5-minute boundary.
        let pts: Vec<(&str, i64, f64)> = (0..10)
            .map(|i| ("a", T0 + i * 60, (i + 1) as f64))
            .collect();
        s.write_points(&pts).await.unwrap();
        let now = T0 + 3 * 86_400; // old enough to be read from tier 1
        let avg = s
            .query_at(now, "a", T0, T0 + 600, Some(300), Agg::Avg)
            .await
            .unwrap();
        assert_eq!(avg.len(), 2);
        assert_eq!((avg[0].timestamp, avg[0].value), (T0, 3.0));
        assert_eq!(avg[1].value, 8.0);
        let max = s
            .query_at(now, "a", T0, T0 + 600, Some(300), Agg::Max)
            .await
            .unwrap();
        assert_eq!((max[0].value, max[1].value), (5.0, 10.0));
        // hourly bin over the same data
        let hour = s
            .query_at(now, "a", T0, T0 + 600, Some(3600), Agg::Avg)
            .await
            .unwrap();
        assert_eq!(hour.len(), 1);
        assert_eq!(hour[0].value, 5.5);
        // recent query: the raw tier, one point per minute
        let raw = s
            .query_at(T0 + 700, "a", T0, T0 + 600, Some(60), Agg::Avg)
            .await
            .unwrap();
        assert_eq!(raw.len(), 10);
        assert_eq!(raw[9].value, 10.0);
        s.close().await;
    }

    #[tokio::test]
    async fn gaps_are_gaps() {
        let d = tempfile::tempdir().unwrap();
        let s = open(d.path(), HistoryConfig::default()).await;
        s.write_points(&[("g", T0, 1.0), ("g", T0 + 300, 2.0)])
            .await
            .unwrap();
        let r = s
            .query_at(T0 + 400, "g", T0, T0 + 400, Some(60), Agg::Avg)
            .await
            .unwrap();
        assert_eq!(r.len(), 2);
        assert_eq!(r[1].timestamp, T0 + 300);
        s.close().await;
    }

    #[tokio::test]
    async fn prune_drops_expired_rows_and_dead_series() {
        let d = tempfile::tempdir().unwrap();
        let s = open(d.path(), HistoryConfig::default()).await;
        let old = T0;
        let fresh = T0 + 100 * 86_400;
        s.write_points(&[
            ("dead.guest", old, 5.0),
            ("live", old, 1.0),
            ("live", fresh, 2.0),
        ])
        .await
        .unwrap();
        s.prune_at(fresh + 60).await.unwrap();
        let list = s.list_series().await.unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].key, "live");
        assert_eq!(list[0].first, Some(fresh));
        s.close().await;
    }

    #[tokio::test]
    async fn raw_tier_expires_before_the_5_minute_tier() {
        let d = tempfile::tempdir().unwrap();
        let s = open(d.path(), HistoryConfig::default()).await;
        s.write_points(&[("k", T0, 4.0)]).await.unwrap();
        let now = T0 + 5 * 86_400; // raw (48h) gone, 5-minute (14d) kept
        s.prune_at(now).await.unwrap();
        assert!(s.load_recent(T0).await.unwrap().is_empty());
        let r = s
            .query_at(now, "k", T0, T0 + 3600, Some(300), Agg::Max)
            .await
            .unwrap();
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].value, 4.0);
        s.close().await;
    }

    #[tokio::test]
    async fn size_cap_drops_oldest_rows_of_the_biggest_series() {
        let d = tempfile::tempdir().unwrap();
        let cfg = HistoryConfig {
            max_bytes: 100 * 1024,
            ..Default::default()
        };
        let s = open(d.path(), cfg).await;
        let now = T0 + 20 * 86_400;
        // one big series (14 days of minutes) and a small one
        let mut pts = Vec::new();
        for m in 0..(14 * 24 * 60) {
            pts.push(("big", now - m * 60, m as f64));
        }
        for k in ["b2", "b3", "b4"] {
            for m in 0..(7 * 24 * 60) {
                pts.push((k, now - m * 60, m as f64));
            }
        }
        for m in 0..10 {
            pts.push(("small", now - m * 60, 1.0));
        }
        s.write_points(&pts).await.unwrap();
        s.prune_at(now).await.unwrap();
        assert!(s.file_bytes() <= 100 * 1024, "size {}", s.file_bytes());
        let small = s
            .query_at(now, "small", now - 3600, now, Some(60), Agg::Avg)
            .await
            .unwrap();
        assert_eq!(small.len(), 10, "small series must survive");
        let big = s.list_series().await.unwrap();
        let big = big.iter().find(|i| i.key == "big").unwrap();
        // newest data is kept, the oldest was dropped
        assert!(big.last.unwrap() >= now - 60);
        assert!(big.first.unwrap() > now - 14 * 86_400 + 3600);
        s.close().await;
    }

    #[tokio::test]
    async fn final_flush_joins_a_writer_that_already_drained_the_queue() {
        let d = tempfile::tempdir().unwrap();
        let s = open(d.path(), HistoryConfig::default()).await;
        let writer = s.write_lock.lock().await;
        let mut flush = Box::pin(s.flush(true));
        assert!(futures::poll!(&mut flush).is_pending());
        drop(writer);
        assert_eq!(flush.await.unwrap(), 0);
    }

    #[tokio::test]
    async fn restart_returns_what_was_written() {
        let d = tempfile::tempdir().unwrap();
        let now = now_ts();
        {
            let s = open(d.path(), HistoryConfig::default()).await;
            for i in 0..30 {
                s.record("node.cpu.usage", now - i * 60, i as f64);
            }
            s.record("node.cpu.usage", now - 60, 100.0); // same minute: averaged
            s.close().await; // flushes the queue
        }
        let s = open(d.path(), HistoryConfig::default()).await;
        let seeded = s.load_recent(now - 86_400).await.unwrap();
        assert_eq!(seeded.len(), 1);
        assert_eq!(seeded[0].0, "node.cpu.usage");
        assert_eq!(seeded[0].1.len(), 30);
        let r = s
            .query("node.cpu.usage", now - 7 * 86_400, now, None, Agg::Avg)
            .await
            .unwrap();
        assert!(!r.is_empty());
        let info = s.list_series().await.unwrap();
        assert_eq!(info[0].key, "node.cpu.usage");
        assert!(info[0].last.unwrap() >= now - 120);
        s.close().await;
    }

    #[tokio::test]
    async fn queued_minutes_are_readable_before_the_flush() {
        let d = tempfile::tempdir().unwrap();
        let s = open(d.path(), HistoryConfig::default()).await;
        let now = now_ts();
        s.record("x", now, 7.0);
        let r = s
            .query("x", now - 600, now, Some(60), Agg::Avg)
            .await
            .unwrap();
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].value, 7.0);
        s.close().await;
    }

    #[tokio::test]
    async fn corrupt_file_is_replaced() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join(STORE_FILE), b"this is not a database at all").unwrap();
        let s = open(d.path(), HistoryConfig::default()).await;
        s.write_points(&[("a", T0, 1.0)]).await.unwrap();
        assert_eq!(s.list_series().await.unwrap().len(), 1);
        s.close().await;
    }

    /// 100 guests x 6 series x 7 days of minutes: file size and a reopen.
    #[tokio::test]
    async fn seven_days_for_100_guests_is_small_and_survives_reopen() {
        let d = tempfile::tempdir().unwrap();
        let cfg = HistoryConfig::default();
        let now = T0 + 7 * 86_400;
        let mut keys: Vec<String> = Vec::new();
        for g in 0..100 {
            for m in [
                "cpu.usage",
                "mem.usage",
                "net.rx",
                "net.tx",
                "disk.read",
                "disk.write",
            ] {
                keys.push(format!("vm.{g}.{m}"));
            }
        }
        for m in [
            "cpu.usage",
            "mem.guests",
            "mem.programs",
            "mem.cache",
            "mem.free",
            "net.rx",
            "net.tx",
            "disk.read",
            "disk.write",
        ] {
            keys.push(format!("node.{m}"));
        }
        {
            let s = open(d.path(), cfg.clone()).await;
            let start = now - 7 * 86_400;
            // one transaction per simulated hour keeps the test quick
            for hour in 0..(7 * 24) {
                let mut pts: Vec<(&str, i64, f64)> = Vec::new();
                for (ki, k) in keys.iter().enumerate() {
                    for min in 0..60 {
                        let ts = start + hour * 3600 + min * 60;
                        let v = ((ts / 60 + ki as i64 * 7) % 997) as f64 * 1234.567 / 7.0;
                        pts.push((k, ts, v));
                    }
                }
                s.write_points(&pts).await.unwrap();
            }
            s.prune_at(now).await.unwrap();
            s.close().await;
        }
        let size: u64 = std::fs::read_dir(d.path())
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.metadata().map(|m| m.len()).unwrap_or(0))
            .sum();
        println!(
            "HISTORY-SIZE series={} days=7 bytes={} mib={:.2}",
            keys.len(),
            size,
            size as f64 / MIB as f64
        );
        assert!(size < 64 * MIB, "store is {size} bytes");
        let s = open(d.path(), cfg).await;
        assert_eq!(s.list_series().await.unwrap().len(), keys.len());
        let r = s
            .query_at(now, "vm.42.net.rx", now - 7 * 86_400, now, None, Agg::Avg)
            .await
            .unwrap();
        assert!(r.len() > 600, "got {}", r.len());
        let raw = s
            .query_at(now, "vm.42.net.rx", now - 3600, now, Some(60), Agg::Avg)
            .await
            .unwrap();
        assert_eq!(raw.len(), 60);
        s.close().await;
    }
}
