//! Host intrusion detection (Linux audit) and file integrity (AIDE).
//!
//! * The audit rule set is product content, rendered from `audit` settings
//!   into `audit.rules_file` (a /etc/audit/rules.d drop-in that augenrules
//!   merges at boot on OpenRC and systemd alike) and loaded at once. Every
//!   rule carries a `hx-<kind>` key; turning audit off deletes exactly the
//!   rules with those keys and the file, nothing else.
//! * Events are collected with `ausearch --checkpoint ... --format raw` at
//!   low priority, parsed here, deduplicated against a stored watermark
//!   (ausearch repeats the checkpointed event) and kept as JSON lines in
//!   `<data_dir>/security/events.jsonl`, pruned to `events.keep`.
//! * The AIDE configuration is rendered from `integrity` settings into
//!   `<db_dir>/aide.conf` (JSON report on stdout); `init`, `check` and
//!   `accept` (`--update` + database rotation) run one at a time at low CPU
//!   and idle IO priority with a hard timeout.
//!
//! Every file path is read below `HORCRUX_SYSROOT` (tests use a fake root).
use super::super::system_admin::rooted;
use horcrux_common::security::{
    AuditSettings, EventSource, IntegritySettings, SecurityEvent, Severity,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};

// ------------------------------------------------------------ audit rules

/// Built-in watches: path, permissions, kind.
pub const WATCHES: &[(&str, &str, &str)] = &[
    ("/etc/passwd", "wa", "identity"),
    ("/etc/shadow", "wa", "identity"),
    ("/etc/group", "wa", "identity"),
    ("/etc/gshadow", "wa", "identity"),
    ("/etc/sudoers", "wa", "identity"),
    ("/etc/sudoers.d", "wa", "identity"),
    ("/etc/doas.conf", "wa", "identity"),
    ("/etc/ssh/sshd_config", "wa", "sshd"),
    ("/etc/ssh/sshd_config.d", "wa", "sshd"),
    ("/etc/horcrux", "wa", "horcrux"),
    ("/usr/bin/horcrux-api", "wa", "binaries"),
    ("/usr/bin/horcrux", "wa", "binaries"),
    ("/usr/bin/horcrux-cli", "wa", "binaries"),
    ("/usr/bin/horcrux-guests", "wa", "binaries"),
    ("/usr/sbin/horcrux-api", "wa", "binaries"),
    ("/usr/libexec/horcrux", "wa", "binaries"),
    ("/usr/lib/horcrux", "wa", "binaries"),
    ("/usr/bin/su", "x", "sudo"),
    ("/bin/su", "x", "sudo"),
    ("/usr/bin/doas", "x", "sudo"),
];

/// Watches tied to `watch_modules` / `watch_time`.
const MODULE_WATCHES: &[&str] = &[
    "/usr/bin/kmod",
    "/bin/kmod",
    "/sbin/insmod",
    "/sbin/modprobe",
];
const TIME_WATCHES: &[&str] = &["/etc/localtime"];

/// Audit architectures for syscall rules on this build.
fn arches() -> &'static [&'static str] {
    if cfg!(target_arch = "x86_64") {
        &["b64", "b32"]
    } else {
        &["b64"]
    }
}

/// The Horcrux rule set for `s`, typed: the helper loads exactly this and the rule file is this set's text. `exists` decides which
/// watch paths are present (a watch on a missing parent directory makes auditctl refuse the file).
pub fn rule_set(
    s: &AuditSettings,
    exists: &dyn Fn(&str) -> bool,
) -> Result<horcrux_helper::proto::AuditRuleSet, String> {
    use horcrux_helper::proto::{
        AuditArch, AuditKind, AuditPath, AuditPerm, AuditRule, AuditRuleSet, AuditSyscalls,
    };
    let mut rules = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    let mut watch =
        |rules: &mut Vec<AuditRule>, p: &str, perm: &str, kind: &str| -> Result<(), String> {
            if seen.insert(p.to_string()) && exists(p) {
                rules.push(AuditRule::Watch {
                    path: AuditPath::new(p).map_err(|e| e.to_string())?,
                    perms: if perm == "x" {
                        AuditPerm::Exec
                    } else {
                        AuditPerm::WriteAttr
                    },
                    kind: AuditKind::parse(kind)
                        .ok_or_else(|| format!("unknown audit kind {kind}"))?,
                });
            }
            Ok(())
        };
    for (p, perm, kind) in WATCHES {
        // /bin/su and /usr/bin/su are often the same file (merged /usr):
        // one watch is enough and a duplicate rule is an auditctl error.
        if *p == "/bin/su" && exists("/usr/bin/su") {
            continue;
        }
        watch(&mut rules, p, perm, kind)?;
    }
    let syscalls = |rules: &mut Vec<AuditRule>, group: AuditSyscalls| {
        for a in arches() {
            rules.push(AuditRule::Syscalls {
                arch: if *a == "b32" {
                    AuditArch::B32
                } else {
                    AuditArch::B64
                },
                group,
            });
        }
    };
    if s.watch_modules {
        syscalls(&mut rules, AuditSyscalls::Modules);
        for p in MODULE_WATCHES {
            if *p == "/bin/kmod" && exists("/usr/bin/kmod") {
                continue;
            }
            watch(&mut rules, p, "x", "modules")?;
        }
    }
    if s.watch_time {
        syscalls(&mut rules, AuditSyscalls::Time);
        for p in TIME_WATCHES {
            watch(&mut rules, p, "wa", "time")?;
        }
    }
    for p in &s.extra_watch {
        watch(&mut rules, p, "wa", "watch")?;
    }
    Ok(AuditRuleSet {
        backlog: s.backlog,
        rules,
        immutable: s.immutable,
    })
}

#[cfg(test)]
fn render_rules(s: &AuditSettings, exists: &dyn Fn(&str) -> bool) -> String {
    rule_set(s, exists).expect("rule set").render_file()
}

/// Number of loaded rules with a Horcrux key in `auditctl -l` output.
pub fn count_loaded(auditctl_l: &str) -> u32 {
    auditctl_l
        .lines()
        .filter(|l| l.contains("key=hx-") || l.contains("-k hx-"))
        .count() as u32
}

/// `auditctl -s`: the rules are locked until reboot (`enabled 2`).
pub fn is_locked(auditctl_s: &str) -> bool {
    auditctl_s
        .lines()
        .any(|l| l.split_whitespace().collect::<Vec<_>>() == ["enabled", "2"])
}

// ------------------------------------------------------------ audit events

/// One raw audit record: type, time, serial and its fields.
#[derive(Debug, Clone, Default)]
pub struct Record {
    pub rtype: String,
    pub secs: i64,
    pub millis: u32,
    pub serial: u64,
    pub fields: BTreeMap<String, String>,
}

/// Parse `type=X msg=audit(1795700000.123:501): k=v k="v" msg='k=v ...'`.
pub fn parse_record(line: &str) -> Option<Record> {
    let line = line.trim();
    let rest = line.strip_prefix("type=")?;
    let (rtype, rest) = rest.split_once(' ')?;
    let rest = rest.trim_start().strip_prefix("msg=audit(")?;
    let (stamp, rest) = rest.split_once("):")?;
    let (time, serial) = stamp.split_once(':')?;
    let (secs, millis) = time.split_once('.').unwrap_or((time, "0"));
    let mut r = Record {
        rtype: rtype.to_string(),
        secs: secs.parse().ok()?,
        millis: millis.parse().unwrap_or(0),
        serial: serial.parse().ok()?,
        fields: BTreeMap::new(),
    };
    for tok in tokens(rest) {
        let tok = tok.strip_prefix("msg='").unwrap_or(&tok);
        let tok = tok.strip_suffix('\'').unwrap_or(tok);
        if let Some((k, v)) = tok.split_once('=') {
            let v = v.trim_matches('"');
            // Later duplicates (e.g. `uid` inside msg='') do not replace the
            // record's own field.
            r.fields
                .entry(k.to_string())
                .or_insert_with(|| v.to_string());
        }
    }
    Some(r)
}

/// Whitespace-separated tokens; double quotes keep spaces.
fn tokens(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut q = false;
    for c in s.chars() {
        match c {
            '"' => {
                q = !q;
                cur.push(c);
            }
            c if c.is_whitespace() && !q => {
                if !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                }
            }
            c => cur.push(c),
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

/// Audit hex-encodes values with spaces or control characters (proctitle,
/// cmd, a multi-key `key`).
pub fn unhex(v: &str) -> String {
    if v.len() >= 2 && v.len().is_multiple_of(2) && v.chars().all(|c| c.is_ascii_hexdigit()) {
        let bytes: Option<Vec<u8>> = (0..v.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&v[i..i + 2], 16).ok())
            .collect();
        if let Some(b) = bytes {
            let s = String::from_utf8_lossy(&b).replace('\0', " ");
            if s.chars().all(|c| !c.is_control() || c == '\u{1}') {
                return s.trim().to_string();
            }
        }
    }
    v.to_string()
}

/// uid -> account name from `<sysroot>/etc/passwd`.
pub fn passwd_names() -> BTreeMap<String, String> {
    std::fs::read_to_string(rooted("/etc/passwd"))
        .unwrap_or_default()
        .lines()
        .filter_map(|l| {
            let f: Vec<&str> = l.split(':').collect();
            (f.len() > 2).then(|| (f[2].to_string(), f[0].to_string()))
        })
        .collect()
}

fn user_name(uid: &str, names: &BTreeMap<String, String>) -> String {
    match uid {
        "" => String::new(),
        "4294967295" | "-1" | "unset" => "unset".into(),
        u => names.get(u).cloned().unwrap_or_else(|| format!("uid {u}")),
    }
}

/// Record types turned into events without a rule key.
const USER_TYPES: &[&str] = &[
    "USER_LOGIN",
    "USER_AUTH",
    "USER_CMD",
    "ADD_USER",
    "DEL_USER",
    "ADD_GROUP",
    "DEL_GROUP",
    "USER_CHAUTHTOK",
    "USER_MGMT",
    "GRP_MGMT",
];

fn kind_severity(kind: &str, failed: bool) -> Severity {
    match kind {
        "identity" | "binaries" | "modules" => Severity::High,
        "sshd" | "horcrux" | "time" | "watch" => Severity::Medium,
        "auth" => Severity::Medium,
        "login" if failed => Severity::Medium,
        _ => Severity::Low,
    }
}

fn hx_keys(fields: &BTreeMap<String, String>) -> Vec<String> {
    let Some(k) = fields.get("key") else {
        return vec![];
    };
    unhex(k)
        .split('\u{1}')
        .filter_map(|k| k.strip_prefix("hx-").map(|k| k.to_string()))
        .collect()
}

/// Turn raw `ausearch --format raw` output into events (one per audit
/// event that matches a Horcrux key or a login/account record type).
pub fn parse_events(raw: &str, names: &BTreeMap<String, String>) -> Vec<SecurityEvent> {
    let mut groups: BTreeMap<(i64, u32, u64), Vec<Record>> = BTreeMap::new();
    for l in raw.lines() {
        if let Some(r) = parse_record(l) {
            groups
                .entry((r.secs, r.millis, r.serial))
                .or_default()
                .push(r);
        }
    }
    let mut out = Vec::new();
    for ((secs, millis, serial), recs) in groups {
        if let Some(e) = event_of(secs, millis, serial, &recs, names) {
            out.push(e);
        }
    }
    out
}

fn event_of(
    secs: i64,
    millis: u32,
    serial: u64,
    recs: &[Record],
    names: &BTreeMap<String, String>,
) -> Option<SecurityEvent> {
    let id = format!("a-{secs}{millis:03}-{serial}");
    let mut e = SecurityEvent {
        id,
        at: secs,
        source: Some(EventSource::Audit),
        ..Default::default()
    };
    if let Some(sc) = recs.iter().find(|r| r.rtype == "SYSCALL") {
        let keys = hx_keys(&sc.fields);
        let kind = keys.first()?.clone();
        let f = &sc.fields;
        let failed = f.get("success").map(|s| s == "no").unwrap_or(false);
        let cwd = recs
            .iter()
            .find(|r| r.rtype == "CWD")
            .and_then(|r| r.fields.get("cwd").cloned())
            .unwrap_or_default();
        let mut path_recs: Vec<&Record> = recs
            .iter()
            .filter(|r| r.rtype == "PATH")
            .filter(|r| {
                r.fields
                    .get("nametype")
                    .map(|n| n != "PARENT")
                    .unwrap_or(true)
            })
            .collect();
        // A replace-by-rename (useradd, sed -i, editors) logs the temporary
        // name as DELETE and the watched file as CREATE: show the file.
        path_recs.sort_by_key(|r| match r.fields.get("nametype").map(|s| s.as_str()) {
            Some("NORMAL") | None => 0,
            Some("CREATE") => 1,
            _ => 2,
        });
        let paths: Vec<String> = path_recs
            .into_iter()
            .filter_map(|r| r.fields.get("name").map(|n| unhex(n)))
            .filter(|n| n != "(null)")
            .map(|n| {
                if n.starts_with('/') || cwd.is_empty() {
                    n
                } else {
                    format!("{}/{}", cwd.trim_end_matches('/'), n)
                }
            })
            .collect();
        e.kind = kind.clone();
        e.user = user_name(f.get("auid").map(|s| s.as_str()).unwrap_or(""), names);
        e.exe = f.get("exe").cloned().unwrap_or_default();
        e.path = paths.first().cloned().unwrap_or_default();
        e.result = if failed { "failed" } else { "success" }.into();
        e.severity = Some(kind_severity(&kind, failed));
        let by = if e.user.is_empty() || e.user == "unset" {
            e.exe.clone()
        } else {
            format!("{} (user {})", e.exe, e.user)
        };
        let what = if e.path.is_empty() {
            f.get("syscall")
                .map(|s| format!("syscall {s}"))
                .unwrap_or_default()
        } else {
            e.path.clone()
        };
        let verb = match kind.as_str() {
            "sudo" => "ran",
            "modules" => "kernel module change:",
            "time" => "clock change:",
            _ => "changed",
        };
        e.summary = match kind.as_str() {
            "sudo" => format!("{} ran {}", nonempty(&e.user, "someone"), what),
            "modules" | "time" => format!("{verb} {what} by {by}"),
            _ => format!("{what} {verb} by {by}"),
        };
        if failed {
            e.summary.push_str(" (denied)");
        }
        let proctitle = recs
            .iter()
            .find(|r| r.rtype == "PROCTITLE")
            .and_then(|r| r.fields.get("proctitle").map(|p| unhex(p)))
            .unwrap_or_default();
        e.detail = format!(
            "audit serial {serial}, keys {}{}",
            keys.iter()
                .map(|k| format!("hx-{k}"))
                .collect::<Vec<_>>()
                .join(","),
            if proctitle.is_empty() {
                String::new()
            } else {
                format!(", command: {proctitle}")
            }
        );
        return Some(e);
    }
    let r = recs
        .iter()
        .find(|r| USER_TYPES.contains(&r.rtype.as_str()))?;
    let f = &r.fields;
    let res = f.get("res").cloned().unwrap_or_default();
    let failed = res == "failed" || res == "no";
    let acct = f
        .get("acct")
        .map(|a| unhex(a))
        .filter(|a| !a.is_empty() && a != "?")
        .or_else(|| f.get("id").map(|i| user_name(i, names)))
        .unwrap_or_else(|| user_name(f.get("auid").map(|s| s.as_str()).unwrap_or(""), names));
    e.user = acct.clone();
    e.exe = f.get("exe").cloned().unwrap_or_default();
    e.addr = f
        .get("addr")
        .filter(|a| a.as_str() != "?")
        .cloned()
        .unwrap_or_default();
    e.result = if failed { "failed" } else { "success" }.into();
    let from = if e.addr.is_empty() {
        String::new()
    } else {
        format!(" from {}", e.addr)
    };
    match r.rtype.as_str() {
        "USER_LOGIN" => {
            e.kind = "login".into();
            e.summary = format!(
                "{} login of {}{from} ({})",
                if failed { "Failed" } else { "Successful" },
                nonempty(&acct, "unknown account"),
                e.exe
            );
        }
        "USER_AUTH" => {
            // Successful authentications repeat what USER_LOGIN / USER_CMD
            // already say.
            if !failed {
                return None;
            }
            e.kind = "auth".into();
            e.summary = format!(
                "Failed authentication for {}{from} ({})",
                nonempty(&acct, "unknown account"),
                e.exe
            );
        }
        "USER_CMD" => {
            e.kind = "sudo".into();
            let cmd = f.get("cmd").map(|c| unhex(c)).unwrap_or_default();
            e.user = user_name(f.get("auid").map(|s| s.as_str()).unwrap_or(""), names);
            e.path = cmd.clone();
            e.summary = format!(
                "{} ran '{}' with {}{}",
                nonempty(&e.user, "someone"),
                cmd,
                e.exe.rsplit('/').next().unwrap_or("sudo"),
                if failed { " (refused)" } else { "" }
            );
        }
        t => {
            e.kind = "identity".into();
            let op = f.get("op").map(|o| unhex(o)).unwrap_or_default();
            e.summary = format!(
                "Account change {t}{}: {} by {}",
                if op.is_empty() {
                    String::new()
                } else {
                    format!(" ({op})")
                },
                nonempty(&acct, "?"),
                nonempty(&e.exe, "?")
            );
        }
    }
    e.severity = Some(kind_severity(&e.kind, failed));
    e.detail = format!("audit serial {serial}, record {}", r.rtype);
    Some(e)
}

fn nonempty<'a>(s: &'a str, d: &'a str) -> &'a str {
    if s.is_empty() {
        d
    } else {
        s
    }
}

/// Events after `watermark` (secs, millis, serial).
pub fn after_watermark(
    events: Vec<SecurityEvent>,
    watermark: (i64, u32, u64),
) -> Vec<SecurityEvent> {
    events
        .into_iter()
        .filter(|e| event_key(e).is_some_and(|k| k > watermark))
        .collect()
}

/// (secs, millis, serial) of an audit event id `a-<secs><ms>-<serial>`.
pub fn event_key(e: &SecurityEvent) -> Option<(i64, u32, u64)> {
    let rest = e.id.strip_prefix("a-")?;
    let (t, s) = rest.split_once('-')?;
    if t.len() < 4 {
        return None;
    }
    let (secs, ms) = t.split_at(t.len() - 3);
    Some((secs.parse().ok()?, ms.parse().ok()?, s.parse().ok()?))
}

// ------------------------------------------------------------ AIDE

/// The typed parameters of an AIDE run for `s`: what the helper renders its configuration from.
pub fn integrity_params(
    s: &IntegritySettings,
    db_dir: &Path,
) -> Result<horcrux_helper::proto::IntegrityParams, String> {
    use horcrux_helper::proto::{AbsPath, IntegrityParams, IntegrityPath};
    let paths = |v: &[String]| -> Result<Vec<IntegrityPath>, String> {
        v.iter()
            .map(|p| IntegrityPath::new(p).map_err(|e| e.to_string()))
            .collect()
    };
    Ok(IntegrityParams {
        paths: paths(&s.paths)?,
        exclude: paths(&s.exclude)?,
        db_dir: Some(AbsPath::new(&db_dir.to_string_lossy()).map_err(|e| e.to_string())?),
        nice: s.nice,
        timeout_secs: s.timeout_secs,
    })
}

/// The AIDE configuration of `s` (the helper writes this very text).
#[cfg(test)]
pub fn render_aide_conf(s: &IntegritySettings, db_dir: &Path) -> String {
    integrity_params(s, db_dir)
        .expect("params")
        .render_conf(&db_dir.to_string_lossy())
}

/// Differences in one `aide --check` JSON report.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct AideReport {
    pub added: Vec<(String, String)>,
    pub removed: Vec<(String, String)>,
    /// path, summary flags, attribute diff text
    pub changed: Vec<(String, String, String)>,
    pub total_entries: u64,
}

impl AideReport {
    pub fn differences(&self) -> u32 {
        (self.added.len() + self.removed.len() + self.changed.len()) as u32
    }
}

/// Parse AIDE's `report_format=json` output (0.18+). Some versions print a
/// plain line before the JSON; the first `{` starts it.
pub fn parse_aide_json(out: &str) -> Result<AideReport, String> {
    let start = out.find('{').ok_or("AIDE printed no JSON report")?;
    let v: Value = serde_json::from_str(&out[start..])
        .or_else(|_| {
            // Several JSON documents (one per report_url): take the first.
            let mut de = serde_json::Deserializer::from_str(&out[start..]).into_iter::<Value>();
            de.next().unwrap_or(Ok(Value::Null))
        })
        .map_err(|e| format!("AIDE report: {e}"))?;
    let map = |k: &str| -> Vec<(String, String)> {
        v[k].as_object()
            .map(|m| {
                m.iter()
                    .map(|(p, f)| (p.clone(), f.as_str().unwrap_or("").trim_end().to_string()))
                    .collect()
            })
            .unwrap_or_default()
    };
    let changed = map("changed")
        .into_iter()
        .map(|(p, f)| {
            let d = v["details"][&p]
                .as_object()
                .map(|m| {
                    m.iter()
                        .map(|(attr, ch)| {
                            format!("{attr}: {} -> {}", short(&ch["old"]), short(&ch["new"]))
                        })
                        .collect::<Vec<_>>()
                        .join("; ")
                })
                .unwrap_or_default();
            (p, f, d)
        })
        .collect();
    Ok(AideReport {
        added: map("added"),
        removed: map("removed"),
        changed,
        total_entries: v["number_of_entries"]["total"].as_u64().unwrap_or(0),
    })
}

fn short(v: &Value) -> String {
    let s = match v {
        Value::String(s) => s.clone(),
        Value::Null => "-".into(),
        o => o.to_string(),
    };
    if s.chars().count() > 24 {
        format!("{}…", s.chars().take(22).collect::<String>())
    } else {
        s
    }
}

fn path_severity(p: &str) -> Severity {
    const HIGH: &[&str] = &[
        "/boot",
        "/usr/bin",
        "/usr/sbin",
        "/bin",
        "/sbin",
        "/usr/lib",
        "/usr/lib64",
        "/lib",
        "/lib64",
        "/usr/libexec",
        "/etc/pam.d",
        "/etc/sudoers",
        "/etc/shadow",
        "/etc/passwd",
        "/etc/ssh",
    ];
    if HIGH
        .iter()
        .any(|h| p == *h || p.starts_with(&format!("{h}/")))
    {
        Severity::High
    } else if p.starts_with("/etc/") {
        Severity::Medium
    } else {
        Severity::Low
    }
}

/// Events for one check: a summary plus up to `max_files` per-file events
/// (highest severity first).
pub fn integrity_events(r: &AideReport, at: i64, max_files: usize) -> Vec<SecurityEvent> {
    let mut files: Vec<SecurityEvent> = Vec::new();
    let mk = |kind: &str, p: &str, flags: &str, detail: &str| SecurityEvent {
        id: String::new(),
        at,
        source: Some(EventSource::Integrity),
        kind: kind.into(),
        severity: Some(path_severity(p)),
        summary: format!("{p} {kind}"),
        path: p.to_string(),
        detail: if detail.is_empty() {
            flags.trim().to_string()
        } else {
            format!("{} {detail}", flags.trim())
        },
        ..Default::default()
    };
    for (p, f) in &r.added {
        files.push(mk("added", p, f, ""));
    }
    for (p, f) in &r.removed {
        files.push(mk("removed", p, f, ""));
    }
    for (p, f, d) in &r.changed {
        files.push(mk("changed", p, f, d));
    }
    files.sort_by(|a, b| b.severity.cmp(&a.severity).then(a.path.cmp(&b.path)));
    let worst = files.first().and_then(|e| e.severity);
    let n = files.len();
    files.truncate(max_files);
    let mut out = vec![SecurityEvent {
        id: String::new(),
        at,
        source: Some(EventSource::Integrity),
        kind: "summary".into(),
        severity: worst.or(Some(Severity::Negligible)),
        summary: if n == 0 {
            format!(
                "Integrity check: no differences in {} entries",
                r.total_entries
            )
        } else {
            format!(
                "Integrity check: {} added, {} removed, {} changed",
                r.added.len(),
                r.removed.len(),
                r.changed.len()
            )
        },
        detail: if n > max_files {
            format!(
                "{} per-file events recorded, {} more not listed",
                max_files,
                n - max_files
            )
        } else {
            format!("{} entries checked", r.total_entries)
        },
        ..Default::default()
    }];
    out.extend(files);
    for (i, e) in out.iter_mut().enumerate() {
        e.id = format!("i-{at}-{i}");
    }
    out
}

// ------------------------------------------------------------ store

/// JSON-lines event store, newest last on disk.
pub struct EventStore {
    path: PathBuf,
}

impl EventStore {
    pub fn new(data_dir: &Path) -> Self {
        Self {
            path: data_dir.join("security").join("events.jsonl"),
        }
    }

    pub fn append(&self, events: &[SecurityEvent], keep: usize) -> Result<(), String> {
        if events.is_empty() {
            return Ok(());
        }
        if let Some(d) = self.path.parent() {
            std::fs::create_dir_all(d).map_err(|e| format!("{}: {e}", d.display()))?;
        }
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)
            .map_err(|e| format!("{}: {e}", self.path.display()))?;
        for e in events {
            let mut l = serde_json::to_vec(e).unwrap_or_default();
            l.push(b'\n');
            f.write_all(&l)
                .map_err(|e| format!("{}: {e}", self.path.display()))?;
        }
        drop(f);
        self.prune(keep);
        Ok(())
    }

    /// Every event, oldest first.
    pub fn all(&self) -> Vec<SecurityEvent> {
        let Ok(f) = std::fs::File::open(&self.path) else {
            return vec![];
        };
        std::io::BufReader::new(f)
            .lines()
            .map_while(Result::ok)
            .filter_map(|l| serde_json::from_str(&l).ok())
            .collect()
    }

    /// Keep the newest `keep` (rewrites only when 10 % over, so appends stay cheap).
    pub fn prune(&self, keep: usize) {
        let all = self.all();
        if all.len() <= keep + keep / 10 {
            return;
        }
        let tmp = self.path.with_extension("jsonl.tmp");
        let mut buf = Vec::new();
        for e in &all[all.len() - keep..] {
            buf.extend(serde_json::to_vec(e).unwrap_or_default());
            buf.push(b'\n');
        }
        if std::fs::write(&tmp, buf).is_ok() {
            let _ = std::fs::rename(&tmp, &self.path);
        }
    }
}

/// `GET /api/security/events` filters.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct EventQuery {
    pub source: Option<String>,
    pub kind: Option<String>,
    /// Minimum severity.
    pub severity: Option<String>,
    pub user: Option<String>,
    /// Text search over summary, path, exe, user, address and detail.
    pub q: Option<String>,
    /// Unix seconds, inclusive.
    pub since: Option<i64>,
    pub until: Option<i64>,
    pub limit: Option<usize>,
    pub offset: Option<usize>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct EventPage {
    pub total: usize,
    pub events: Vec<SecurityEvent>,
}

/// Newest first, filtered and paged.
pub fn query(all: Vec<SecurityEvent>, q: &EventQuery) -> EventPage {
    let nz = |o: &Option<String>| {
        o.as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    };
    let source = nz(&q.source);
    let kind = nz(&q.kind);
    let min = nz(&q.severity).map(|s| Severity::parse(&s));
    let user = nz(&q.user);
    let text = nz(&q.q).map(|s| s.to_lowercase());
    let mut v: Vec<SecurityEvent> = all
        .into_iter()
        .rev()
        .filter(|e| {
            source
                .as_deref()
                .is_none_or(|s| e.source.map(|x| x.as_str()) == Some(s))
        })
        .filter(|e| kind.as_deref().is_none_or(|k| e.kind == k))
        .filter(|e| min.is_none_or(|m| e.severity.is_some_and(|s| s >= m)))
        .filter(|e| user.as_deref().is_none_or(|u| e.user == u))
        .filter(|e| q.since.is_none_or(|s| e.at >= s))
        .filter(|e| q.until.is_none_or(|u| e.at <= u))
        .filter(|e| {
            text.as_deref().is_none_or(|t| {
                [&e.summary, &e.path, &e.exe, &e.user, &e.addr, &e.detail]
                    .iter()
                    .any(|f| f.to_lowercase().contains(t))
            })
        })
        .collect();
    // Stable order within one second (integrity summary first).
    v.sort_by_key(|a| std::cmp::Reverse(a.at));
    let total = v.len();
    let off = q.offset.unwrap_or(0).min(total);
    let lim = q.limit.unwrap_or(100).clamp(1, 1000);
    EventPage {
        total,
        events: v.into_iter().skip(off).take(lim).collect(),
    }
}

// ------------------------------------------------------------ state

/// `<data_dir>/security/ids-state.json`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct IdsState {
    /// Newest audit event taken in (secs, millis, serial).
    pub audit_watermark: (i64, u32, u64),
    pub audit_last_collect: Option<i64>,
    pub audit_error: Option<String>,
    pub integrity_initialized_at: Option<i64>,
    pub integrity_last_check: Option<i64>,
    pub integrity_last_differences: Option<u32>,
    pub integrity_error: Option<String>,
}

pub fn state_path(dd: &Path) -> PathBuf {
    dd.join("security").join("ids-state.json")
}

pub fn load_state(dd: &Path) -> IdsState {
    std::fs::read(state_path(dd))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

pub fn save_state(dd: &Path, s: &IdsState) -> Result<(), String> {
    let p = state_path(dd);
    if let Some(d) = p.parent() {
        std::fs::create_dir_all(d).map_err(|e| format!("{}: {e}", d.display()))?;
    }
    let tmp = p.with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_vec_pretty(s).unwrap_or_default())
        .map_err(|e| format!("{}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, &p).map_err(|e| format!("{}: {e}", p.display()))
}

pub fn aide_db_dir(s: &IntegritySettings, dd: &Path) -> PathBuf {
    if s.db_dir.trim().is_empty() {
        dd.join("security").join("aide")
    } else {
        PathBuf::from(s.db_dir.trim())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RAW: &str = r#"type=SYSCALL msg=audit(1795700000.123:501): arch=c000003e syscall=257 success=yes exit=3 items=2 ppid=100 pid=200 auid=1000 uid=0 tty=pts0 ses=3 comm="vi" exe="/usr/bin/vim.basic" key="hx-identity"
type=CWD msg=audit(1795700000.123:501): cwd="/etc"
type=PATH msg=audit(1795700000.123:501): item=0 name="/etc/" inode=2 nametype=PARENT
type=PATH msg=audit(1795700000.123:501): item=1 name="passwd" inode=3 nametype=NORMAL
type=PROCTITLE msg=audit(1795700000.123:501): proctitle=7669002F6574632F706173737764
type=USER_LOGIN msg=audit(1795700100.000:502): pid=300 uid=0 auid=1000 ses=4 msg='op=login id=1000 exe="/usr/sbin/sshd" hostname=10.0.0.5 addr=10.0.0.5 terminal=/dev/pts/1 res=success'
type=USER_AUTH msg=audit(1795700101.000:503): pid=301 uid=0 auid=4294967295 ses=4294967295 msg='op=PAM:authentication grantors=? acct="bob" exe="/usr/sbin/sshd" hostname=10.0.0.9 addr=10.0.0.9 terminal=ssh res=failed'
type=USER_AUTH msg=audit(1795700101.500:504): pid=301 uid=0 auid=1000 msg='op=PAM:authentication acct="alice" exe="/usr/bin/sudo" res=success'
type=USER_CMD msg=audit(1795700102.000:505): pid=302 uid=1000 auid=1000 ses=4 msg='cwd="/home/u" cmd=6C73202F726F6F74 exe="/usr/bin/sudo" terminal=pts/1 res=success'
type=SYSCALL msg=audit(1795700103.000:506): arch=c000003e syscall=313 success=yes auid=1000 exe="/usr/bin/kmod" key="hx-modules"
type=SYSCALL msg=audit(1795700104.000:507): arch=c000003e syscall=59 success=yes auid=1000 exe="/usr/bin/ls" key=(null)
"#;

    fn names() -> BTreeMap<String, String> {
        [("1000".to_string(), "alice".to_string())]
            .into_iter()
            .collect()
    }

    #[test]
    fn audit_raw_becomes_events() {
        let ev = parse_events(RAW, &names());
        let kinds: Vec<&str> = ev.iter().map(|e| e.kind.as_str()).collect();
        assert_eq!(kinds, ["identity", "login", "auth", "sudo", "modules"]);
        let id = &ev[0];
        assert_eq!(id.path, "/etc/passwd");
        assert_eq!(id.user, "alice");
        assert_eq!(id.severity, Some(Severity::High));
        assert!(
            id.summary
                .contains("/etc/passwd changed by /usr/bin/vim.basic"),
            "{}",
            id.summary
        );
        assert!(
            id.detail.contains("command: vi /etc/passwd"),
            "{}",
            id.detail
        );
        assert_eq!(ev[1].addr, "10.0.0.5");
        assert_eq!(ev[1].user, "alice");
        assert_eq!(
            (ev[2].user.as_str(), ev[2].result.as_str()),
            ("bob", "failed")
        );
        assert!(ev[3].summary.contains("'ls /root'"), "{}", ev[3].summary);
        assert_eq!(event_key(&ev[0]), Some((1795700000, 123, 501)));
        let later = after_watermark(ev, (1795700100, 0, 502));
        assert_eq!(later.len(), 3);
    }

    #[test]
    fn rename_shows_the_watched_file() {
        let raw = r#"type=SYSCALL msg=audit(1795700200.000:601): syscall=82 success=yes auid=0 exe="/usr/sbin/useradd" key="hx-identity"
type=PATH msg=audit(1795700200.000:601): item=0 name="/etc/" nametype=PARENT
type=PATH msg=audit(1795700200.000:601): item=1 name="/etc/" nametype=PARENT
type=PATH msg=audit(1795700200.000:601): item=2 name="/etc/passwd+" nametype=DELETE
type=PATH msg=audit(1795700200.000:601): item=3 name="/etc/passwd" nametype=CREATE
"#;
        let ev = parse_events(raw, &BTreeMap::new());
        assert_eq!(ev[0].path, "/etc/passwd");
        assert_eq!(ev[0].user, "uid 0");
    }

    #[test]
    fn multi_key_and_hex() {
        assert_eq!(unhex("6C73202F726F6F74"), "ls /root");
        assert_eq!(unhex("abc"), "abc");
        let mut f = BTreeMap::new();
        // "hx-sshd\x01other" hex-encoded
        f.insert("key".into(), "68782D73736864016F74686572".into());
        assert_eq!(hx_keys(&f), ["sshd"]);
    }

    #[test]
    fn rules_cover_the_task_list_and_skip_missing_paths() {
        let s = AuditSettings {
            extra_watch: vec!["/srv/secret".into()],
            ..Default::default()
        };
        let have =
            |p: &str| p != "/etc/doas.conf" && p != "/usr/bin/doas" && !p.contains("horcrux-cli");
        let r = render_rules(&s, &have);
        for want in [
            "-w /etc/passwd -p wa -k hx-identity",
            "-w /etc/shadow -p wa -k hx-identity",
            "-w /etc/group -p wa -k hx-identity",
            "-w /etc/sudoers -p wa -k hx-identity",
            "-w /etc/ssh/sshd_config -p wa -k hx-sshd",
            "-w /etc/horcrux -p wa -k hx-horcrux",
            "-w /usr/bin/horcrux-api -p wa -k hx-binaries",
            "-w /usr/bin/su -p x -k hx-sudo",
            "-S init_module,finit_module,delete_module -k hx-modules",
            "-S adjtimex,settimeofday,clock_settime -k hx-time",
            "-w /srv/secret -p wa -k hx-watch",
            "-b 8192",
        ] {
            assert!(r.contains(want), "missing {want}:\n{r}");
        }
        assert!(!r.contains("doas"));
        assert!(!r.contains("-w /bin/su "), "duplicate su watch:\n{r}");
        assert!(!r.contains("-e 2"));
        assert!(!r.contains("\n-D"), "never deletes other tools' rules");
        let mut s2 = s.clone();
        s2.watch_modules = false;
        s2.watch_time = false;
        s2.immutable = true;
        let r2 = render_rules(&s2, &have);
        assert!(!r2.contains("hx-modules") && !r2.contains("hx-time") && r2.ends_with("-e 2\n"));
        assert_eq!(
            count_loaded("-w /etc/passwd -p wa -k hx-identity\n-a always,exit -S all -k other\n"),
            1
        );
        assert!(is_locked("enabled 2\nfailure 1\n") && !is_locked("enabled 1\n"));
    }

    #[test]
    fn aide_conf_and_report() {
        let s = IntegritySettings::default();
        let c = render_aide_conf(&s, Path::new("/var/lib/horcrux/security/aide"));
        assert!(c.contains("database_in=file:/var/lib/horcrux/security/aide/aide.db"));
        assert!(c.find("report_format=json").unwrap() < c.find("report_url=stdout").unwrap());
        assert!(c.contains("\n/usr(/|$) HXRULE\n") && c.contains("\n/boot(/|$) HXRULE\n"));
        assert!(c.contains("\n!/var/lib/horcrux(/|$)\n"));
        assert!(c.contains("\n!/etc/ld\\.so\\.cache(/|$)\n"));
        let out = r#"Start timestamp: x
{
  "outline": "AIDE found differences between database and filesystem!!",
  "number_of_entries": { "total": 4, "added": 1, "removed": 1, "changed": 2 },
  "added": { "/usr/bin/c": "f++++++++++++++++++" },
  "removed": { "/etc/b": "f------------------" },
  "changed": { "/p/t": "d = ... ...n       ", "/usr/bin/a": "f > ... ....H      " },
  "details": { "/usr/bin/a": { "size": { "old": 6, "new": 14 },
     "sha256": { "old": "WJG1tSLV3whtD/CxEPvZ0hu0/HFjrzTQgoai6Eb2vgM=", "new": "dezDO90ItrpyI+GS9TD/wjrwgRmaEUA628RV5i+lrnM=" } } }
}"#;
        let r = parse_aide_json(out).unwrap();
        assert_eq!(r.differences(), 4);
        assert_eq!(r.total_entries, 4);
        let ev = integrity_events(&r, 100, 2);
        assert_eq!(ev.len(), 3);
        assert_eq!(ev[0].kind, "summary");
        assert_eq!(ev[0].severity, Some(Severity::High));
        assert!(ev[0].detail.contains("2 more not listed"));
        assert_eq!(ev[1].path, "/usr/bin/a");
        assert!(ev[1].detail.contains("size: 6 -> 14"), "{}", ev[1].detail);
        assert_ne!(ev[1].id, ev[2].id);
        let clean = parse_aide_json(r#"{"number_of_entries":{"total":9}}"#).unwrap();
        assert_eq!(
            integrity_events(&clean, 1, 10)[0].summary,
            "Integrity check: no differences in 9 entries"
        );
        assert!(parse_aide_json("AIDE: no database").is_err());
    }

    #[test]
    fn store_query_and_prune() {
        let d = tempfile::tempdir().unwrap();
        let st = EventStore::new(d.path());
        let mut evs = Vec::new();
        for i in 0..30 {
            evs.push(SecurityEvent {
                id: format!("x{i}"),
                at: i,
                source: Some(if i % 2 == 0 {
                    EventSource::Audit
                } else {
                    EventSource::Integrity
                }),
                kind: "changed".into(),
                severity: Some(if i % 3 == 0 {
                    Severity::High
                } else {
                    Severity::Low
                }),
                summary: format!("event {i}"),
                user: if i == 7 {
                    "alice".into()
                } else {
                    String::new()
                },
                ..Default::default()
            });
        }
        st.append(&evs, 20).unwrap();
        assert_eq!(st.all().len(), 20);
        let p = query(st.all(), &EventQuery::default());
        assert_eq!(p.total, 20);
        assert_eq!(p.events[0].id, "x29");
        let p = query(
            st.all(),
            &EventQuery {
                source: Some("audit".into()),
                severity: Some("high".into()),
                ..Default::default()
            },
        );
        assert!(p.events.iter().all(|e| e.at % 6 == 0));
        let p = query(
            st.all(),
            &EventQuery {
                q: Some("EVENT 1".into()),
                limit: Some(2),
                ..Default::default()
            },
        );
        assert_eq!((p.total, p.events.len()), (10, 2));
        let p = query(
            st.all(),
            &EventQuery {
                since: Some(25),
                ..Default::default()
            },
        );
        assert_eq!(p.total, 5);
    }
}
