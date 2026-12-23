//! Number and size formatting for the v2 screens. Pure; one decimal and the real (binary) unit.

const KIB: f64 = 1024.0;

/// Bytes as "812 MiB", "1.8 TiB". One decimal above 10, none below... always real units.
pub fn bytes(b: u64) -> String {
    let b = b as f64;
    let (v, u) = if b >= KIB.powi(4) {
        (b / KIB.powi(4), "TiB")
    } else if b >= KIB.powi(3) {
        (b / KIB.powi(3), "GiB")
    } else if b >= KIB.powi(2) {
        (b / KIB.powi(2), "MiB")
    } else if b >= KIB {
        (b / KIB, "KiB")
    } else {
        return format!("{} B", b as u64);
    };
    if v >= 100.0 {
        format!("{v:.0} {u}")
    } else {
        format!("{v:.1} {u}")
    }
}

/// MiB (what guest configs use) in the same style.
pub fn mib(mb: u64) -> String {
    bytes(mb.saturating_mul(1024 * 1024))
}

/// "41.2 GiB" from MiB, always GiB (host memory rows line up).
pub fn gib_from_mib(mb: u64) -> String {
    format!("{:.1} GiB", mb as f64 / 1024.0)
}

/// Rate in bytes per second: "3.2 MiB/s".
pub fn rate(bps: f64) -> String {
    format!("{}/s", bytes(bps.max(0.0) as u64))
}

/// Whole percent with the space the mockup uses: "18 %".
pub fn pct(v: f64) -> String {
    format!("{} %", v.round() as i64)
}

/// Percent of `part` in `whole`, 0 when `whole` is 0.
pub fn share(part: u64, whole: u64) -> f64 {
    if whole == 0 {
        0.0
    } else {
        part as f64 * 100.0 / whole as f64
    }
}

/// Uptime seconds as "2 d 17 h", "9 h 12 m", "5 m".
pub fn uptime(secs: u64) -> String {
    let (d, h, m) = (secs / 86400, secs % 86400 / 3600, secs % 3600 / 60);
    if d > 0 {
        format!("{d} d {h} h")
    } else if h > 0 {
        format!("{h} h {m} m")
    } else {
        format!("{} m", m.max(1))
    }
}

/// "just now", "3 min ago", "2 h ago", "4 d ago".
pub fn ago(now: i64, then: i64) -> String {
    let d = (now - then).max(0);
    match d {
        0..=44 => "just now".into(),
        45..=3599 => format!("{} min ago", (d + 30) / 60),
        3600..=86399 => format!("{} h ago", d / 3600),
        _ => format!("{} d ago", d / 86400),
    }
}

/// Count with a noun: `plural(1, "guest")` = "1 guest", `plural(3, "guest")` = "3 guests".
pub fn plural(n: usize, noun: &str) -> String {
    if n == 1 {
        format!("1 {noun}")
    } else {
        format!("{n} {noun}s")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_use_real_units() {
        assert_eq!(bytes(512), "512 B");
        assert_eq!(bytes(1536), "1.5 KiB");
        assert_eq!(bytes(5 * 1024 * 1024 * 1024), "5.0 GiB");
        assert_eq!(bytes(1_990_000_000_000), "1.8 TiB");
        assert_eq!(mib(318 * 1024), "318 GiB");
        assert_eq!(gib_from_mib(12_493), "12.2 GiB");
    }

    #[test]
    fn small_helpers() {
        assert_eq!(pct(17.6), "18 %");
        assert_eq!(share(1, 4), 25.0);
        assert_eq!(share(1, 0), 0.0);
        assert_eq!(uptime(2 * 86400 + 17 * 3600 + 5), "2 d 17 h");
        assert_eq!(uptime(9 * 3600 + 12 * 60), "9 h 12 m");
        assert_eq!(uptime(10), "1 m");
        assert_eq!(ago(1000, 990), "just now");
        assert_eq!(ago(1000, 1000 - 180), "3 min ago");
        assert_eq!(ago(10_000, 10_000 - 7300), "2 h ago");
        assert_eq!(plural(1, "guest"), "1 guest");
        assert_eq!(plural(0, "guest"), "0 guests");
    }
}
