//! Build identity of this binary: version, commit, build time, channel.
//!
//! ONE source for the CLI (`horcrux --version`, `horcrux version`), the API (`GET /api/system/version`,
//! `/api/health/detailed`, support bundles) and the web UI (About). The values are baked in by
//! `build.rs` from `HORCRUX_BUILD_COMMIT`, `HORCRUX_BUILD_EPOCH` and `HORCRUX_BUILD_CHANNEL`;
//! a build that was not given them says `unknown`, never a guess.
//!
//! Times are kept as UTC epoch seconds. Our own text output (CLI, reports, support bundles) shows
//! Pacific time next to UTC ([`format_pacific`]); the web UI formats the epoch in the browser's zone.
use serde::{Deserialize, Serialize};

/// The workspace version: `X.Y.Z` for a release build, `X.Y.Z-dev` between releases (daily builds).
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
const COMMIT: &str = env!("HORCRUX_BUILD_COMMIT");
const EPOCH: &str = env!("HORCRUX_BUILD_EPOCH");
const CHANNEL: &str = env!("HORCRUX_BUILD_CHANNEL");
const UNKNOWN: &str = "unknown";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BuildInfo {
    /// Workspace version, e.g. `0.2.0` or `0.2.1-dev`.
    pub version: String,
    /// Full commit hash, or `unknown`.
    pub commit: String,
    /// First 9 characters of the commit, or `unknown`.
    pub commit_short: String,
    /// Commit time of the built source, UTC epoch seconds; `None` when unknown.
    pub build_epoch: Option<i64>,
    /// The same moment as `YYYY-MM-DDTHH:MM:SSZ`; `None` when unknown.
    pub build_utc: Option<String>,
    /// `release`, `daily` or `unknown`.
    pub channel: String,
}

impl BuildInfo {
    /// Build info from raw values (the compile-time ones go through [`current`]); anything malformed becomes unknown.
    pub fn new(version: &str, commit: &str, epoch: &str, channel: &str) -> Self {
        let commit = if (7..=40).contains(&commit.len())
            && commit
                .bytes()
                .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        {
            commit.to_string()
        } else {
            UNKNOWN.to_string()
        };
        let build_epoch = epoch.parse::<i64>().ok().filter(|e| *e > 0);
        let channel = match channel {
            "release" | "daily" => channel.to_string(),
            _ => UNKNOWN.to_string(),
        };
        BuildInfo {
            version: version.to_string(),
            commit_short: commit.chars().take(9).collect(),
            commit,
            build_epoch,
            build_utc: build_epoch.map(format_utc),
            channel,
        }
    }

    /// One line for `--version` and logs: `0.2.1-dev daily 3f2a9c1d4 (built 2026-12-23 13:10 UTC)`.
    pub fn one_line(&self) -> String {
        let mut s = self.version.clone();
        if self.channel != UNKNOWN {
            s.push(' ');
            s.push_str(&self.channel);
        }
        if self.commit != UNKNOWN {
            s.push(' ');
            s.push_str(&self.commit_short);
        }
        if let Some(e) = self.build_epoch {
            s.push_str(&format!(" (built {})", format_utc_minutes(e)));
        }
        s
    }

    /// Compact form for machine readers that only have one version string (Rustinion reads
    /// `version` of `/api/health/detailed`): `0.2.1-dev+3f2a9c1d4.daily`.
    pub fn compact(&self) -> String {
        let mut s = self.version.clone();
        if self.commit != UNKNOWN {
            s.push('+');
            s.push_str(&self.commit_short);
        }
        if self.channel != UNKNOWN {
            s.push('.');
            s.push_str(&self.channel);
        }
        s
    }

    /// Multi-line report for our own text output: Pacific time first, UTC next to it.
    pub fn report(&self) -> String {
        let when = match self.build_epoch {
            Some(e) => format!("{} / {}", format_pacific(e), format_utc_minutes(e)),
            None => UNKNOWN.to_string(),
        };
        format!(
            "Horcrux {}\n  channel:  {}\n  commit:   {}\n  built:    {}\n",
            self.version, self.channel, self.commit, when
        )
    }
}

/// The identity compiled into this binary.
pub fn current() -> BuildInfo {
    BuildInfo::new(VERSION, COMMIT, EPOCH, CHANNEL)
}

/// How a running service compares with a build we hold (this CLI, or the installed package).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Age {
    /// The same build.
    Same,
    /// The service is older than the reference.
    Older,
    /// The service is newer than the reference.
    Newer,
    /// Cannot tell (no commit and no build time on one side).
    Unknown,
}

/// Compare the service's build with a reference build (`reference` is what the CLI is, or what the package
/// installed). `None` for the service means it does not report a build at all: such a service predates the
/// build record, so it is older than any build that has one.
pub fn compare(reference: &BuildInfo, service: Option<&BuildInfo>) -> Age {
    let Some(svc) = service else {
        return Age::Older;
    };
    if reference.commit != UNKNOWN && svc.commit != UNKNOWN && reference.commit == svc.commit {
        return Age::Same;
    }
    match (reference.build_epoch, svc.build_epoch) {
        (Some(r), Some(s)) if s < r => Age::Older,
        (Some(r), Some(s)) if s > r => Age::Newer,
        (Some(_), Some(_)) if reference.commit == UNKNOWN || svc.commit == UNKNOWN => Age::Same,
        (Some(_), Some(_)) => Age::Unknown, // same second, different commits
        _ if reference.version == svc.version
            && reference.commit == UNKNOWN
            && svc.commit == UNKNOWN =>
        {
            Age::Same
        }
        _ => Age::Unknown,
    }
}

static STARTED: std::sync::OnceLock<i64> = std::sync::OnceLock::new();

/// Remember that this process started now (call once, first thing in `main`); later calls change nothing.
pub fn mark_started() {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let _ = STARTED.set(now);
}

/// When this process started, UTC epoch seconds (the first call counts as the start when `mark_started` was not called).
pub fn started_epoch() -> i64 {
    mark_started();
    STARTED.get().copied().unwrap_or(0)
}

/// `3 days 4 h`, `2 h 5 min`, `7 min`: how long ago an epoch was (`now` is passed in, so it can be tested).
pub fn format_ago(epoch: i64, now: i64) -> String {
    let secs = (now - epoch).max(0);
    let (d, h, m) = (secs / 86_400, (secs % 86_400) / 3600, (secs % 3600) / 60);
    if d > 0 {
        format!("{d} day{} {h} h", if d == 1 { "" } else { "s" })
    } else if h > 0 {
        format!("{h} h {m} min")
    } else {
        format!("{m} min")
    }
}

fn civil(epoch: i64) -> (i64, u32, u32, u32, u32) {
    let days = epoch.div_euclid(86_400);
    let secs = epoch.rem_euclid(86_400);
    // Howard Hinnant's civil-from-days
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = if m <= 2 { y + 1 } else { y };
    (y, m, d, (secs / 3600) as u32, ((secs % 3600) / 60) as u32)
}

fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let mp = if m > 2 { m - 3 } else { m + 9 } as i64;
    let doy = (153 * mp + 2) / 5 + d as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// `2026-12-23T13:10:00Z`.
pub fn format_utc(epoch: i64) -> String {
    let (y, m, d, h, mi) = civil(epoch);
    format!(
        "{y:04}-{m:02}-{d:02}T{h:02}:{mi:02}:{:02}Z",
        epoch.rem_euclid(60)
    )
}

/// `2026-12-23 13:10 UTC`.
pub fn format_utc_minutes(epoch: i64) -> String {
    let (y, m, d, h, mi) = civil(epoch);
    format!("{y:04}-{m:02}-{d:02} {h:02}:{mi:02} UTC")
}

/// Offset of US Pacific time from UTC in hours at this instant: -7 (PDT) from the second Sunday of March
/// 02:00 local to the first Sunday of November 02:00 local, else -8 (PST). No time zone database needed.
pub fn pacific_offset_hours(epoch: i64) -> i64 {
    let (year, ..) = civil(epoch - 8 * 3600);
    let nth_sunday = |month: u32, n: i64| -> i64 {
        let first = days_from_civil(year, month, 1);
        let dow = (first + 4).rem_euclid(7); // 1970-01-01 was a Thursday; 0 = Sunday
        first + (7 - dow).rem_euclid(7) + 7 * (n - 1)
    };
    let start = nth_sunday(3, 2) * 86_400 + 2 * 3600 + 8 * 3600; // 02:00 PST in UTC
    let end = nth_sunday(11, 1) * 86_400 + 2 * 3600 + 7 * 3600; // 02:00 PDT in UTC
    if epoch >= start && epoch < end {
        -7
    } else {
        -8
    }
}

/// `2026-12-23 05:10 PST` (or PDT in summer).
pub fn format_pacific(epoch: i64) -> String {
    let off = pacific_offset_hours(epoch);
    let (y, m, d, h, mi) = civil(epoch + off * 3600);
    let zone = if off == -7 { "PDT" } else { "PST" };
    format!("{y:04}-{m:02}-{d:02} {h:02}:{mi:02} {zone}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn b(commit: &str, epoch: &str) -> BuildInfo {
        BuildInfo::new("0.2.0", commit, epoch, "daily")
    }

    #[test]
    fn equal_builds_are_the_same() {
        let a = b("3f2a9c1d4e5f60718293a4b5c6d7e8f901234567", "1798031400");
        assert_eq!(compare(&a, Some(&a.clone())), Age::Same);
    }

    #[test]
    fn an_older_build_time_is_an_older_service() {
        let cli = b("3f2a9c1d4e5f60718293a4b5c6d7e8f901234567", "1798700000");
        let svc = b("1111111111111111111111111111111111111111", "1798031400");
        assert_eq!(compare(&cli, Some(&svc)), Age::Older);
        assert_eq!(compare(&svc, Some(&cli)), Age::Newer);
    }

    #[test]
    fn a_service_without_a_build_record_is_older() {
        assert_eq!(
            compare(&b("3f2a9c1d4e5f6071", "1798031400"), None),
            Age::Older
        );
    }

    #[test]
    fn unknown_commits_fall_back_to_the_build_time() {
        let a = b("unknown", "1798031400");
        assert_eq!(compare(&a, Some(&a.clone())), Age::Same);
        assert_eq!(
            compare(&b("unknown", "unknown"), Some(&b("unknown", "unknown"))),
            Age::Same
        );
        assert_eq!(
            compare(
                &b("unknown", "unknown"),
                Some(&b("3f2a9c1d4e5f6071", "unknown"))
            ),
            Age::Unknown
        );
    }

    #[test]
    fn ago_reads_plainly() {
        assert_eq!(format_ago(0, 5 * 86_400 + 3 * 3600 + 59), "5 days 3 h");
        assert_eq!(format_ago(0, 86_400), "1 day 0 h");
        assert_eq!(format_ago(0, 2 * 3600 + 5 * 60), "2 h 5 min");
        assert_eq!(format_ago(100, 40), "0 min");
    }

    #[test]
    fn the_start_time_is_set_once() {
        mark_started();
        let a = started_epoch();
        assert!(a > 1_700_000_000);
        assert_eq!(started_epoch(), a);
    }

    #[test]
    fn utc_and_pacific_formats() {
        // 2026-12-23 13:10:00 UTC
        let e = 1_798_031_400;
        assert_eq!(format_utc(e), "2026-12-23T13:10:00Z");
        assert_eq!(format_utc_minutes(e), "2026-12-23 13:10 UTC");
        assert_eq!(format_pacific(e), "2026-12-23 05:10 PST");
        // summer: 2026-07-01 12:00:00 UTC = 05:00 PDT
        assert_eq!(format_pacific(1_782_907_200), "2026-07-01 05:00 PDT");
    }

    #[test]
    fn dst_switch_instants() {
        // 2026-03-08 10:00 UTC = 02:00 PST -> becomes PDT; 2026-11-01 09:00 UTC = 02:00 PDT -> PST
        assert_eq!(pacific_offset_hours(1_772_964_000 - 1), -8);
        assert_eq!(pacific_offset_hours(1_772_964_000), -7);
        assert_eq!(pacific_offset_hours(1_793_523_600 - 1), -7);
        assert_eq!(pacific_offset_hours(1_793_523_600), -8);
    }

    #[test]
    fn unknown_when_not_given() {
        let b = BuildInfo::new("0.2.0", "unknown", "unknown", "unknown");
        assert_eq!(b.commit, "unknown");
        assert_eq!(b.build_epoch, None);
        assert_eq!(b.one_line(), "0.2.0");
        assert_eq!(b.compact(), "0.2.0");
        assert!(b.report().contains("built:    unknown"));
    }

    #[test]
    fn full_info() {
        let b = BuildInfo::new(
            "0.2.1-dev",
            "3f2a9c1d4e5b6a7988c0d1e2f3a4b5c6d7e8f901",
            "1798031400",
            "daily",
        );
        assert_eq!(b.commit_short, "3f2a9c1d4");
        assert_eq!(
            b.one_line(),
            "0.2.1-dev daily 3f2a9c1d4 (built 2026-12-23 13:10 UTC)"
        );
        assert_eq!(b.compact(), "0.2.1-dev+3f2a9c1d4.daily");
        assert!(b
            .report()
            .contains("2026-12-23 05:10 PST / 2026-12-23 13:10 UTC"));
    }

    #[test]
    fn malformed_values_are_unknown() {
        let b = BuildInfo::new("0.2.0", "not-a-hash", "-5", "nightly");
        assert_eq!(
            (b.commit.as_str(), b.channel.as_str()),
            ("unknown", "unknown")
        );
        assert_eq!(b.build_epoch, None);
    }

    #[test]
    fn current_is_consistent() {
        let c = current();
        assert_eq!(c.version, VERSION);
    }
}
