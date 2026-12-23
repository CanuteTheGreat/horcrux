//! Stored history from the node (`GET /api/monitoring/history-multi`): CPU, memory, network and disk of the host and of
//! every guest, kept on disk by the node (7 days or more, surviving restarts). Series are put on one shared time axis;
//! a missing minute is a gap (NaN), never an invented value.

use crate::api;
use serde::Deserialize;
use std::collections::BTreeMap;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Range {
    Hour,
    Day,
    Week,
}

impl Range {
    pub fn secs(self) -> i64 {
        match self {
            Range::Hour => 3600,
            Range::Day => 86_400,
            Range::Week => 7 * 86_400,
        }
    }
    /// Bin size: about 60 to 340 points, readable at any width.
    pub fn step(self) -> i64 {
        match self {
            Range::Hour => 60,
            Range::Day => 300,
            Range::Week => 1800,
        }
    }
    pub fn key(self) -> &'static str {
        match self {
            Range::Hour => "1h",
            Range::Day => "24h",
            Range::Week => "7d",
        }
    }
    pub fn from_key(k: &str) -> Range {
        match k {
            "1h" => Range::Hour,
            "7d" => Range::Week,
            _ => Range::Day,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Default)]
pub struct Hist {
    pub times: Vec<i64>,
    /// One vector per requested key, same length as `times`; NaN = no sample.
    pub series: Vec<Vec<f64>>,
}

/// Put `{key: [[ts, v], ..]}` on the axis `from, from+step, ...` up to `to`.
pub fn align(
    raw: &BTreeMap<String, Vec<(i64, f64)>>,
    keys: &[&str],
    from: i64,
    to: i64,
    step: i64,
) -> Hist {
    let step = step.max(1);
    let t0 = from - from.rem_euclid(step);
    let n = ((to - t0) / step + 1).max(0) as usize;
    let times: Vec<i64> = (0..n as i64).map(|i| t0 + i * step).collect();
    let series = keys
        .iter()
        .map(|k| {
            let mut v = vec![f64::NAN; n];
            for (ts, val) in raw.get(*k).map(|p| p.as_slice()).unwrap_or(&[]) {
                let i = ((*ts - t0) as f64 / step as f64).round() as i64;
                if i >= 0 && (i as usize) < n && val.is_finite() {
                    v[i as usize] = *val;
                }
            }
            v
        })
        .collect();
    Hist { times, series }
}

impl Hist {
    pub fn has_data(&self) -> bool {
        self.series.iter().any(|s| s.iter().any(|v| !v.is_nan()))
    }
    /// Highest value of series `i` and when it happened.
    pub fn peak(&self, i: usize) -> Option<(i64, f64)> {
        let s = self.series.get(i)?;
        s.iter()
            .enumerate()
            .filter(|(_, v)| !v.is_nan())
            .max_by(|a, b| a.1.partial_cmp(b.1).unwrap_or(std::cmp::Ordering::Equal))
            .map(|(k, v)| (self.times[k], *v))
    }
}

pub async fn fetch(keys: &[&str], range: Range, now: i64) -> Result<Hist, api::ApiError> {
    let from = now - range.secs();
    let raw: BTreeMap<String, Vec<(i64, f64)>> = api::fetch_json(&format!(
        "/monitoring/history-multi?keys={}&from={from}&to={now}&step={}",
        keys.join(","),
        range.step()
    ))
    .await?;
    Ok(align(&raw, keys, from, now, range.step()))
}

#[derive(Deserialize, Clone, Debug, Default)]
pub struct Index {
    #[serde(default)]
    pub history_days: u32,
    #[serde(default)]
    pub persistent: bool,
}

pub async fn index() -> Option<Index> {
    api::fetch_json::<Index>("/monitoring/history").await.ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn samples_land_on_their_bin_and_gaps_stay_gaps() {
        let mut raw = BTreeMap::new();
        raw.insert("a".to_string(), vec![(600, 10.0), (660, 20.0), (780, 40.0)]);
        let h = align(&raw, &["a", "missing"], 600, 840, 60);
        assert_eq!(h.times, vec![600, 660, 720, 780, 840]);
        assert_eq!(h.series[0][0], 10.0);
        assert_eq!(h.series[0][1], 20.0);
        assert!(h.series[0][2].is_nan(), "no sample at 720: a gap");
        assert_eq!(h.series[0][3], 40.0);
        assert!(h.series[0][4].is_nan());
        assert!(h.series[1].iter().all(|v| v.is_nan()));
        assert!(h.has_data());
        assert_eq!(h.peak(0), Some((780, 40.0)));
        assert_eq!(h.peak(1), None);
    }

    #[test]
    fn ranges() {
        assert_eq!(Range::from_key("1h").secs(), 3600);
        assert_eq!(Range::from_key("7d").secs(), 604_800);
        assert_eq!(Range::from_key("x"), Range::Day);
        assert!(Range::Week.secs() / Range::Week.step() < 400);
    }
}
