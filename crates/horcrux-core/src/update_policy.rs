//! Update tracks and update policy (docs/UPDATE-POLICY.md, SPEC `update-policy-20261223`).
//!
//! Two independent node settings, kept in the database (`config_objects`, kind `update_policy`):
//!
//! * [`Track`]: which builds are offered: `stable` (releases), `testing` (release candidates), `daily` (main). The tracks a machine can
//!   really follow are read from the synced Horcrux overlay by `horcrux-update-policy`; this module only holds the choice.
//! * [`Updates`]: what may be installed: `none` (nothing, nothing is checked automatically), `in-series` (only inside the installed
//!   series), `all` (also a new series).
//!
//! Series = the major number from 1.0 on (1.2 -> 1.5, not 2.0), `0.MINOR` before 1.0 (0.3.1 -> 0.3.4, not 0.4.0).
//!
//! The old `/etc/horcrux/autoupdate.conf` keys keep working: `ENABLED=no` (= None), `UPDATES=`, `TRACK=`. A system that has no stored
//! setting yet is migrated from them ([`migrate_from_conf`]: ENABLED=no -> None, else All, track Daily: what it does today), and a key that
//! is edited by hand later is imported once into the database ([`reconcile`]): a hand-set value is never lost and never fights the page.
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub const KIND: &str = "update_policy";
pub const ID: &str = "node";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Track {
    Stable,
    Testing,
    Daily,
}

impl Track {
    pub fn as_str(self) -> &'static str {
        match self {
            Track::Stable => "stable",
            Track::Testing => "testing",
            Track::Daily => "daily",
        }
    }
    pub fn parse(s: &str) -> Result<Track, String> {
        match s.trim().to_ascii_lowercase().as_str() {
            "stable" | "release" | "releases" => Ok(Track::Stable),
            "testing" => Ok(Track::Testing),
            // the Patronus channel `development` became Daily
            "daily" | "development" | "main" => Ok(Track::Daily),
            o => Err(format!("unknown track {o:?} (stable, testing or daily)")),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Updates {
    #[serde(rename = "none")]
    None,
    #[serde(rename = "in-series")]
    InSeries,
    #[serde(rename = "all")]
    All,
}

impl Updates {
    pub fn as_str(self) -> &'static str {
        match self {
            Updates::None => "none",
            Updates::InSeries => "in-series",
            Updates::All => "all",
        }
    }
    pub fn parse(s: &str) -> Result<Updates, String> {
        match s.trim().to_ascii_lowercase().replace('_', "-").as_str() {
            "none" | "off" => Ok(Updates::None),
            "in-series" | "inseries" | "series" | "minor" => Ok(Updates::InSeries),
            "all" => Ok(Updates::All),
            o => Err(format!(
                "unknown updates value {o:?} (none, in-series or all)"
            )),
        }
    }
}

/// What `autoupdate.conf` said when the setting last took it over: a later difference is a hand edit.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfSeen {
    pub enabled: Option<String>,
    pub track: Option<String>,
    pub updates: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct UpdatePolicy {
    pub track: Track,
    pub updates: Updates,
    /// `default` (new install), `migrated` (existing system), `conf` (hand-edited key imported), `user` (this setting)
    pub source: String,
    pub updated_at: i64,
    pub updated_by: String,
    pub conf_seen: ConfSeen,
}

impl Default for UpdatePolicy {
    /// New installs: Stable, In-series
    fn default() -> Self {
        UpdatePolicy {
            track: Track::Stable,
            updates: Updates::InSeries,
            source: "default".into(),
            updated_at: 0,
            updated_by: "system".into(),
            conf_seen: ConfSeen::default(),
        }
    }
}

/// The keys of `autoupdate.conf` (and its `.d` drop-ins) the policy cares about; lower-cased values, empty = not set.
pub fn conf_keys(text_files: &[String]) -> ConfSeen {
    let mut m: BTreeMap<String, String> = BTreeMap::new();
    for text in text_files {
        for line in text.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            if let Some((k, v)) = line.split_once('=') {
                let v = v.trim().trim_matches(|c| c == '"' || c == '\'').trim();
                m.insert(k.trim().to_string(), v.to_ascii_lowercase());
            }
        }
    }
    let get = |k: &str| m.get(k).filter(|v| !v.is_empty()).cloned();
    ConfSeen {
        enabled: get("ENABLED"),
        track: get("TRACK"),
        updates: get("UPDATES"),
    }
}

fn enabled_no(v: &Option<String>) -> bool {
    matches!(v.as_deref(), Some("no" | "false" | "0" | "off"))
}

/// A system with no stored setting: what it does today. Automatic updates on (the default of the package) = All, `ENABLED=no` = None;
/// the builds it follows are the dailies (every package version today is a daily). A hand-set TRACK / UPDATES wins.
pub fn migrate_from_conf(seen: &ConfSeen, now: i64) -> UpdatePolicy {
    let updates = match seen.updates.as_deref().map(Updates::parse) {
        Some(Ok(u)) => u,
        _ if enabled_no(&seen.enabled) => Updates::None,
        _ => Updates::All,
    };
    let track = seen
        .track
        .as_deref()
        .and_then(|t| Track::parse(t).ok())
        .unwrap_or(Track::Daily);
    UpdatePolicy {
        track,
        updates,
        source: "migrated".into(),
        updated_at: now,
        updated_by: "autoupdate.conf".into(),
        conf_seen: seen.clone(),
    }
}

/// The stored setting after looking at the conf: a key edited by hand since the last look is imported once (and said so).
/// Returns the policy and, when it changed, the sentence for the audit log.
pub fn reconcile(
    stored: UpdatePolicy,
    seen: &ConfSeen,
    now: i64,
) -> (UpdatePolicy, Option<String>) {
    if &stored.conf_seen == seen {
        return (stored, None);
    }
    let mut p = stored.clone();
    let mut said = Vec::new();
    if seen.enabled != stored.conf_seen.enabled {
        if enabled_no(&seen.enabled) {
            p.updates = Updates::None;
            said.push("ENABLED=no: updates none".to_string());
        } else if stored.updates == Updates::None && seen.updates == stored.conf_seen.updates {
            // re-enabled by hand: back to what the service did before the setting existed
            p.updates = Updates::All;
            said.push("ENABLED=yes: updates all".to_string());
        }
    }
    if seen.updates != stored.conf_seen.updates {
        if let Some(Ok(u)) = seen.updates.as_deref().map(Updates::parse) {
            p.updates = u;
            said.push(format!("UPDATES={}", u.as_str()));
        }
    }
    if seen.track != stored.conf_seen.track {
        if let Some(Ok(t)) = seen.track.as_deref().map(Track::parse) {
            p.track = t;
            said.push(format!("TRACK={}", t.as_str()));
        }
    }
    p.conf_seen = seen.clone();
    if p.track == stored.track && p.updates == stored.updates {
        return (
            p,
            Some("autoupdate.conf changed; no effect on the setting".into()),
        );
    }
    p.source = "conf".into();
    p.updated_at = now;
    p.updated_by = "autoupdate.conf".into();
    (
        p,
        Some(format!(
            "imported from autoupdate.conf: {}",
            said.join(", ")
        )),
    )
}

/// The same series? `0.3.1` and `0.3.4` yes, `0.3.4` and `0.4.0` no; from 1.0 on the major number: `1.2` and `1.5` yes, `1.9` and `2.0` no.
pub fn same_series(a: &str, b: &str) -> bool {
    fn key(v: &str) -> Option<(u64, u64)> {
        let nums: Vec<u64> = v
            .split(|c: char| !(c.is_ascii_digit() || c == '.'))
            .next()?
            .split('.')
            .map(|x| x.parse().ok())
            .collect::<Option<_>>()?;
        let major = *nums.first()?;
        Some((
            major,
            if major == 0 {
                *nums.get(1).unwrap_or(&0)
            } else {
                0
            },
        ))
    }
    matches!((key(a), key(b)), (Some(x), Some(y)) if x == y)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seen(e: Option<&str>, t: Option<&str>, u: Option<&str>) -> ConfSeen {
        ConfSeen {
            enabled: e.map(Into::into),
            track: t.map(Into::into),
            updates: u.map(Into::into),
        }
    }

    #[test]
    fn names_parse_and_the_patronus_channel_becomes_daily() {
        assert_eq!(Track::parse("Development").unwrap(), Track::Daily);
        assert_eq!(Track::parse("stable").unwrap(), Track::Stable);
        assert_eq!(Updates::parse("In_Series").unwrap(), Updates::InSeries);
        assert!(Track::parse("nightly").is_err());
        assert!(Updates::parse("minor-ish").is_err());
        assert_eq!(
            serde_json::to_string(&Updates::InSeries).unwrap(),
            "\"in-series\""
        );
    }

    #[test]
    fn new_install_default_is_stable_in_series() {
        let d = UpdatePolicy::default();
        assert_eq!((d.track, d.updates), (Track::Stable, Updates::InSeries));
    }

    #[test]
    fn existing_systems_keep_what_they_do_today() {
        let on = migrate_from_conf(&ConfSeen::default(), 5);
        assert_eq!((on.track, on.updates), (Track::Daily, Updates::All));
        let off = migrate_from_conf(&seen(Some("no"), None, None), 5);
        assert_eq!((off.track, off.updates), (Track::Daily, Updates::None));
        assert_eq!(off.conf_seen.enabled.as_deref(), Some("no"));
        // a hand-set UPDATES / TRACK is kept, whatever ENABLED says
        let hand = migrate_from_conf(&seen(Some("no"), Some("stable"), Some("in-series")), 5);
        assert_eq!(
            (hand.track, hand.updates),
            (Track::Stable, Updates::InSeries)
        );
    }

    #[test]
    fn conf_keys_read_values_and_ignore_comments() {
        let k = conf_keys(&[
            "# ENABLED=no\nENABLED=\"No\"\nTRACK=daily # x\n".into(),
            "UPDATES=in-series\n".into(),
        ]);
        assert_eq!(k.enabled.as_deref(), Some("no"));
        assert_eq!(k.updates.as_deref(), Some("in-series"));
        // an inline comment is not part of the value for the keys we parse: the python reader treats it the same way (the whole line)
        assert_eq!(k.track.as_deref(), Some("daily # x"));
        assert!(
            Track::parse(k.track.as_deref().unwrap()).is_err(),
            "an unreadable value is ignored, not guessed"
        );
    }

    #[test]
    fn a_hand_edit_is_imported_once_and_never_fights_the_page() {
        let mut p = migrate_from_conf(&ConfSeen::default(), 1);
        p.source = "user".into();
        p.updates = Updates::InSeries; // chosen on the page
                                       // nothing changed in the conf: the page's value stays
        let (q, said) = reconcile(p.clone(), &ConfSeen::default(), 2);
        assert_eq!((q.updates, said), (Updates::InSeries, None));
        // the owner types ENABLED=no into the file
        let (q, said) = reconcile(p.clone(), &seen(Some("no"), None, None), 3);
        assert_eq!(q.updates, Updates::None);
        assert!(said.unwrap().contains("ENABLED=no"));
        assert_eq!(
            (q.source.as_str(), q.updated_by.as_str()),
            ("conf", "autoupdate.conf")
        );
        // later the page picks All again: the same conf line is no news
        let mut r = q.clone();
        r.updates = Updates::All;
        let (r2, said) = reconcile(r, &seen(Some("no"), None, None), 4);
        assert_eq!((r2.updates, said), (Updates::All, None));
        // and ENABLED=yes by hand re-enables what None switched off
        let (s, _) = reconcile(q, &seen(Some("yes"), None, None), 5);
        assert_eq!(s.updates, Updates::All);
    }

    #[test]
    fn series_edges() {
        assert!(same_series("0.2.4", "0.2.9"));
        assert!(!same_series("0.2.4", "0.3.0"));
        assert!(same_series("1.2.0", "1.5.3"));
        assert!(!same_series("1.9", "2.0"));
        assert!(same_series("0.3.0_pre202612230000", "0.3.4"));
        assert!(!same_series("x", "1.0"));
    }
}
