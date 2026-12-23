//! Host memory accounting shared by the API (alerts, node metrics, health, `/api/nodes/memory`) and the web UI.
//!
//! The old figure was `MemTotal - MemAvailable`. The kernel does not count the ZFS ARC as available, so a
//! ZFS host showed "57 of 62 GB used" while 12 GB of it was cache that is given back the moment a guest or
//! program asks for it, and nothing was short. Everything that says "used" now goes through here.
//!
//! All sizes are bytes unless a name says `_mb`. Pure functions; reading `/proc` stays with the callers
//! (see [`read_arc`], native builds only).

use serde::{Deserialize, Serialize};

pub const MIB: u64 = 1024 * 1024;
pub const GIB: u64 = 1024 * MIB;

/// "Nothing is short" needs at least this share of RAM that can be handed out at once.
pub const SHORT_BELOW_PERCENT: u64 = 10;

/// ZFS ARC figures from `/proc/spl/kstat/zfs/arcstats`, bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Arc {
    pub size: u64,
    pub c_min: u64,
    pub c_max: u64,
}

impl Arc {
    /// What the ARC gives back under memory pressure: everything above its floor `c_min`.
    pub fn freeable(&self) -> u64 {
        self.size.saturating_sub(self.c_min)
    }
}

/// Parse the arcstats kstat text (`name type data` rows). `None` when the file has no `size`.
pub fn parse_arc(text: &str) -> Option<Arc> {
    let field = |name: &str| -> Option<u64> {
        text.lines().find_map(|l| {
            let mut it = l.split_whitespace();
            (it.next()? == name).then(|| it.nth(1)?.parse::<u64>().ok())?
        })
    };
    Some(Arc {
        size: field("size")?,
        c_min: field("c_min").unwrap_or(0),
        c_max: field("c_max").unwrap_or(0),
    })
}

/// Read the live ARC (native only; the browser never has `/proc`).
#[cfg(not(target_arch = "wasm32"))]
pub fn read_arc() -> Option<Arc> {
    parse_arc(&std::fs::read_to_string("/proc/spl/kstat/zfs/arcstats").ok()?)
}

/// RAM in use by programs and guests, without cache that is handed back on demand.
/// `available` is the kernel's MemAvailable (page cache is already in it, the ARC is not).
pub fn used_without_cache(total: u64, available: u64, arc_freeable: u64) -> u64 {
    total.saturating_sub(available).saturating_sub(arc_freeable)
}

/// What the host reports, in MiB as the API sends it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct MemInput {
    pub total_mb: u64,
    /// Kernel MemAvailable (page cache included, ARC not).
    pub available_mb: u64,
    /// MemFree; `None` when the API does not send it (older node): then free = available.
    pub free_mb: Option<u64>,
    /// ARC size and floor, when ZFS is there.
    pub arc_size_mb: Option<u64>,
    pub arc_min_mb: u64,
    /// Buffers + Cached + reclaimable slab, when the API sends it.
    pub page_cache_mb: Option<u64>,
    /// RAM of the running guests (what they use; configured RAM when use is unknown).
    pub guests_mb: u64,
    /// A guest was refused memory, or the host swapped/OOM-killed lately.
    pub refused: bool,
}

/// The four parts that add up to the total.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct MemSplit {
    pub total_mb: u64,
    pub guests_mb: u64,
    pub programs_mb: u64,
    /// Freeable cache: ARC above its floor plus page cache.
    pub cache_mb: u64,
    pub free_mb: u64,
    /// Can be handed to a new guest at once: free + cache.
    pub can_give_mb: u64,
    pub short: Option<String>,
}

impl MemSplit {
    pub fn is_short(&self) -> bool {
        self.short.is_some()
    }
    /// Share of the total in use by programs and guests (0..=100), the figure alerts compare with a threshold.
    pub fn used_percent(&self) -> f64 {
        if self.total_mb == 0 {
            0.0
        } else {
            (self.guests_mb + self.programs_mb) as f64 * 100.0 / self.total_mb as f64
        }
    }
}

/// guests + programs + cache + free = total, with programs never below 0.
pub fn split(i: MemInput) -> MemSplit {
    let total = i.total_mb;
    let arc_freeable = i.arc_size_mb.unwrap_or(0).saturating_sub(i.arc_min_mb);
    // Page cache is already part of MemAvailable; when the node did not send it, derive it as what is
    // available beyond MemFree (never negative).
    let free = i.free_mb.unwrap_or(i.available_mb).min(total);
    let page_cache = i
        .page_cache_mb
        .unwrap_or_else(|| i.available_mb.saturating_sub(free));
    let cache = (arc_freeable + page_cache).min(total.saturating_sub(free));
    let used = total.saturating_sub(free).saturating_sub(cache);
    let guests = i.guests_mb.min(used);
    let programs = used - guests;
    let can_give = free + cache;
    let enough = total > 0 && can_give * 100 > total * SHORT_BELOW_PERCENT;
    let short = if !enough {
        Some(format!(
            "Only {:.1} GiB can be given out at once ({:.0}% of {:.1} GiB).",
            gib(can_give),
            100.0 * can_give as f64 / total.max(1) as f64,
            gib(total)
        ))
    } else if i.refused {
        Some("A guest was refused memory.".to_string())
    } else {
        None
    };
    MemSplit {
        total_mb: total,
        guests_mb: guests,
        programs_mb: programs,
        cache_mb: cache,
        free_mb: free,
        can_give_mb: can_give,
        short,
    }
}

/// MiB as GiB for display.
pub fn gib(mb: u64) -> f64 {
    mb as f64 / 1024.0
}

/// "12.2 GiB": one decimal, real unit.
pub fn fmt_gib(mb: u64) -> String {
    format!("{:.1} GiB", gib(mb))
}

/// The one line under the memory card.
pub fn verdict(s: &MemSplit) -> String {
    match &s.short {
        None => "Nothing is short".to_string(),
        Some(why) => why.clone(),
    }
}

/// Wire shape sent by `GET /api/nodes/memory` that this module needs (additive fields have defaults).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct HostMemory {
    pub ram_total_mb: u64,
    pub ram_available_mb: u64,
    #[serde(default)]
    pub ram_free_mb: Option<u64>,
    #[serde(default)]
    pub page_cache_mb: Option<u64>,
    #[serde(default)]
    pub arc_size_mb: Option<u64>,
    #[serde(default)]
    pub arc_min_mb: Option<u64>,
    #[serde(default)]
    pub guests_committed_mb: u64,
    /// RAM the running guests really use, when the node knows it (sum of their resident memory).
    #[serde(default)]
    pub guests_used_mb: Option<u64>,
}

impl HostMemory {
    pub fn to_input(&self, refused: bool) -> MemInput {
        MemInput {
            total_mb: self.ram_total_mb,
            available_mb: self.ram_available_mb,
            free_mb: self.ram_free_mb,
            arc_size_mb: self.arc_size_mb,
            arc_min_mb: self.arc_min_mb.unwrap_or(0),
            page_cache_mb: self.page_cache_mb,
            guests_mb: self.guests_used_mb.unwrap_or(self.guests_committed_mb),
            refused,
        }
    }
    pub fn split(&self, refused: bool) -> MemSplit {
        split(self.to_input(refused))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ARC: &str =
        "name type data\nhits 4 100\nsize 4 13421772800\nc_min 4 1073741824\nc_max 4 31967342592\n";

    #[test]
    fn parses_arc() {
        let a = parse_arc(ARC).unwrap();
        assert_eq!(a.size, 13421772800);
        assert_eq!(a.c_min, 1073741824);
        assert_eq!(a.freeable(), 13421772800 - 1073741824);
        assert!(parse_arc("nothing here").is_none());
    }

    /// The reported case: 62 GiB host, the old formula said 57 used, 12.2 GiB of that was ARC.
    #[test]
    fn zfs_cache_is_not_short() {
        let total = 62 * 1024;
        let old_used = 57 * 1024;
        let arc = (12.2 * 1024.0) as u64;
        let s = split(MemInput {
            total_mb: total,
            available_mb: total - old_used,
            free_mb: Some(total - old_used),
            arc_size_mb: Some(arc),
            arc_min_mb: 0,
            page_cache_mb: Some(0),
            guests_mb: 30 * 1024,
            refused: false,
        });
        assert_eq!(s.cache_mb, arc);
        assert_eq!(s.guests_mb + s.programs_mb + s.cache_mb + s.free_mb, total);
        assert!(!s.is_short(), "{:?}", s.short);
        assert_eq!(verdict(&s), "Nothing is short");
        assert_eq!(fmt_gib(s.cache_mb), "12.2 GiB");
        assert!(s.used_percent() < 80.0, "{}", s.used_percent());
        assert_eq!(
            used_without_cache(total * MIB, (total - old_used) * MIB, arc * MIB) / MIB,
            old_used - arc
        );
    }

    #[test]
    fn really_short_is_named() {
        let s = split(MemInput {
            total_mb: 16384,
            available_mb: 800,
            free_mb: Some(300),
            arc_size_mb: None,
            guests_mb: 12000,
            ..Default::default()
        });
        assert!(s.is_short());
        assert!(verdict(&s).contains("Only 0.8 GiB"), "{}", verdict(&s));
    }

    #[test]
    fn refused_guest_is_short_even_with_room() {
        let s = split(MemInput {
            total_mb: 16384,
            available_mb: 8000,
            free_mb: Some(8000),
            guests_mb: 4000,
            refused: true,
            ..Default::default()
        });
        assert_eq!(verdict(&s), "A guest was refused memory.");
    }

    #[test]
    fn programs_never_negative_and_parts_add_up() {
        // guests claim more than the host uses at all
        let s = split(MemInput {
            total_mb: 8192,
            available_mb: 6000,
            free_mb: Some(5000),
            page_cache_mb: Some(1000),
            guests_mb: 7000,
            ..Default::default()
        });
        assert_eq!(s.programs_mb, 0);
        assert_eq!(s.guests_mb + s.programs_mb + s.cache_mb + s.free_mb, 8192);
        // old node: only total and available
        let o = split(MemInput {
            total_mb: 1000,
            available_mb: 400,
            guests_mb: 100,
            ..Default::default()
        });
        assert_eq!(o.guests_mb + o.programs_mb + o.cache_mb + o.free_mb, 1000);
        assert_eq!(o.free_mb, 400);
        // zero host
        assert_eq!(split(MemInput::default()).used_percent(), 0.0);
    }

    #[test]
    fn page_cache_counts_as_cache_not_use() {
        let s = split(MemInput {
            total_mb: 10000,
            available_mb: 6000,
            free_mb: Some(1000),
            page_cache_mb: Some(5000),
            guests_mb: 2000,
            ..Default::default()
        });
        assert_eq!(
            (s.free_mb, s.cache_mb, s.guests_mb, s.programs_mb),
            (1000, 5000, 2000, 2000)
        );
    }
}
