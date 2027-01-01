//! Container runtime threat detection with Falco (Apache-2.0), optional and
//! off by default (`security.runtime.enabled`).
//!
//! Horcrux supervises one `falco` process with the modern eBPF probe (no
//! kernel module) and a curated rule set (`falco-rules.yaml` of the helper:
//! interactive shell in a container, writes below /etc, privileged container
//! start, crypto-miner patterns). The process is started and supervised by the
//! privileged helper (`sensor_start`, `sensor_stop`, `sensor_status`): low CPU
//! priority, its own cgroup v2 group with CPU and memory limits, the
//! configuration rendered by the helper. It writes JSON lines to a file the
//! API group can read; this module tails that file, parses the lines into
//! events kept under `<data_dir>/security/runtime/` and sends them through the
//! notification system as source `security`.
//!
//! Spike numbers that set the defaults are in docs/design/security-suite.md.
use super::runtime_reader::{Attach, Followed, Follower};
use super::{load_settings, notify};
use crate::AppState;
use horcrux_common::security::{
    runtime_priority_rank, RuntimeEvent, RuntimeSettings, RuntimeStatus, RUNTIME_PRIORITIES,
};
use serde_json::Value;
use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

/// The curated Horcrux rules (product content; the helper writes them at every start).
pub use horcrux_helper::ops::falco::CURATED_RULES;

fn dir() -> PathBuf {
    super::super::system_admin::data_dir()
        .join("security")
        .join("runtime")
}

/// Names of the curated rules.
pub fn curated_rule_names() -> Vec<String> {
    serde_yaml::from_str::<Vec<Value>>(CURATED_RULES)
        .unwrap_or_default()
        .iter()
        .filter_map(|r| r["rule"].as_str().map(String::from))
        .collect()
}

/// What a restart is needed for (everything else applies live).
pub fn fingerprint(s: &RuntimeSettings) -> String {
    format!(
        "{}|{}|{:?}|{:?}|{}|{}|{}",
        s.falco_path,
        s.plugin_dir,
        s.extra_rules_files,
        s.disabled_rules,
        s.cpu_limit_percent,
        s.memory_limit_mb,
        s.nice
    )
}

/// One line of Falco's JSON output.
#[derive(Debug, PartialEq)]
pub enum Line {
    Event(RuntimeEvent),
    Metrics {
        events_per_sec: f64,
        drops: u64,
        cpu_percent: f64,
        memory_mb: f64,
    },
    Other,
}

fn field<'a>(f: &'a Value, k: &str) -> &'a str {
    f[k].as_str().unwrap_or("")
}

fn parse_time(v: &Value) -> i64 {
    v.as_str()
        .and_then(|t| chrono::DateTime::parse_from_rfc3339(t).ok())
        .map(|t| t.timestamp())
        .unwrap_or_else(|| chrono::Utc::now().timestamp())
}

/// Parse one stdout line of `falco -o json_output=true`.
pub fn parse_line(line: &str) -> Line {
    let Ok(v) = serde_json::from_str::<Value>(line) else {
        return Line::Other;
    };
    let rule = v["rule"].as_str().unwrap_or("");
    let f = &v["output_fields"];
    if rule == "Falco internal: metrics snapshot" {
        let n = |k: &str| f[k].as_f64().unwrap_or(0.0);
        return Line::Metrics {
            events_per_sec: n("scap.evts_rate_sec"),
            drops: f["scap.n_drops"].as_u64().unwrap_or(0),
            cpu_percent: n("falco.cpu_usage_perc"),
            memory_mb: n("falco.memory_rss_mb"),
        };
    }
    if rule.is_empty() || v["source"].as_str() == Some("internal") {
        return Line::Other;
    }
    let prio = match runtime_priority_rank(v["priority"].as_str().unwrap_or("")) {
        3 => RUNTIME_PRIORITIES[3],
        2 => RUNTIME_PRIORITIES[2],
        1 => RUNTIME_PRIORITIES[1],
        _ => RUNTIME_PRIORITIES[0],
    };
    let image = {
        let r = field(f, "container.image.repository");
        let t = field(f, "container.image.tag");
        if t.is_empty() {
            r.to_string()
        } else {
            format!("{r}:{t}")
        }
    };
    // The `output` text starts with "<time>: <Priority> "; keep the rest.
    let out = v["output"].as_str().unwrap_or("");
    let rest = out.split_once(": ").map(|x| x.1).unwrap_or(out);
    let message = match rest.split_once(' ') {
        Some((w, tail))
            if [
                "emergency",
                "alert",
                "critical",
                "error",
                "warning",
                "notice",
                "informational",
                "debug",
            ]
            .contains(&w.to_ascii_lowercase().as_str()) =>
        {
            tail.to_string()
        }
        _ => rest.to_string(),
    };
    Line::Event(RuntimeEvent {
        id: 0,
        time: parse_time(&v["time"]),
        rule: rule.to_string(),
        priority: prio.to_string(),
        container: field(f, "container.name").to_string(),
        image,
        process: field(f, "proc.name").to_string(),
        cmdline: field(f, "proc.cmdline").to_string(),
        user: field(f, "user.name").to_string(),
        message,
    })
}

/// Is this event kept under the settings?
pub fn keep(s: &RuntimeSettings, e: &RuntimeEvent) -> bool {
    runtime_priority_rank(&e.priority) >= runtime_priority_rank(&s.min_priority)
        && !s.ignore_containers.iter().any(|c| c == &e.container)
        && !s.disabled_rules.iter().any(|r| r == &e.rule)
}

// ------------------------------------------------------------- events

/// Newest events in memory and in `events.jsonl`.
pub struct EventStore {
    path: PathBuf,
    ring: VecDeque<RuntimeEvent>,
    next_id: u64,
    total: u64,
    lines_on_disk: usize,
    /// The keys (generation, inode, offset) of the lines taken from the sensor's file: a line is kept once.
    seen: VecDeque<(u64, u64, u64)>,
}

impl EventStore {
    pub fn open(dir: &Path, keep: usize) -> Self {
        let path = dir.join("events.jsonl");
        let mut ring: VecDeque<RuntimeEvent> = VecDeque::new();
        let mut lines = 0;
        if let Ok(text) = std::fs::read_to_string(&path) {
            for l in text.lines() {
                lines += 1;
                if let Ok(e) = serde_json::from_str::<RuntimeEvent>(l) {
                    ring.push_back(e);
                    if ring.len() > keep {
                        ring.pop_front();
                    }
                }
            }
        }
        let next_id = ring.back().map(|e| e.id + 1).unwrap_or(1);
        let total = ring.len() as u64;
        Self {
            path,
            ring,
            next_id,
            total,
            lines_on_disk: lines,
            seen: VecDeque::new(),
        }
    }

    /// Keep an event read from the sensor's file at `key`: `None` when that line was kept already.
    pub fn push_keyed(
        &mut self,
        e: RuntimeEvent,
        key: Option<(u64, u64, u64)>,
        keep: usize,
    ) -> Option<RuntimeEvent> {
        if let Some(k) = key {
            if self.seen.contains(&k) {
                return None;
            }
            self.seen.push_back(k);
            while self.seen.len() > 8192 {
                self.seen.pop_front();
            }
        }
        Some(self.push(e, keep))
    }

    pub fn push(&mut self, mut e: RuntimeEvent, keep: usize) -> RuntimeEvent {
        e.id = self.next_id;
        self.next_id += 1;
        self.total += 1;
        if let Some(p) = self.path.parent() {
            let _ = std::fs::create_dir_all(p);
        }
        if let Ok(line) = serde_json::to_string(&e) {
            use std::io::Write;
            if let Ok(mut f) = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&self.path)
            {
                let _ = writeln!(f, "{line}");
                self.lines_on_disk += 1;
            }
        }
        self.ring.push_back(e.clone());
        while self.ring.len() > keep {
            self.ring.pop_front();
        }
        // Rewrite the file once it holds twice what is kept.
        if self.lines_on_disk > keep * 2 {
            let text: String = self
                .ring
                .iter()
                .filter_map(|x| serde_json::to_string(x).ok())
                .map(|l| l + "\n")
                .collect();
            let tmp = self.path.with_extension("jsonl.tmp");
            if std::fs::write(&tmp, text).is_ok() && std::fs::rename(&tmp, &self.path).is_ok() {
                self.lines_on_disk = self.ring.len();
            }
        }
        e
    }

    pub fn list(&self) -> Vec<RuntimeEvent> {
        self.ring.iter().rev().cloned().collect()
    }

    pub fn clear(&mut self) {
        self.ring.clear();
        self.lines_on_disk = 0;
        let _ = std::fs::remove_file(&self.path);
    }
}

fn store() -> &'static Mutex<Option<EventStore>> {
    static S: OnceLock<Mutex<Option<EventStore>>> = OnceLock::new();
    S.get_or_init(|| Mutex::new(None))
}

fn with_store<R>(keep: usize, f: impl FnOnce(&mut EventStore) -> R) -> R {
    let mut g = store().lock().unwrap_or_else(|e| e.into_inner());
    let s = g.get_or_insert_with(|| EventStore::open(&dir(), keep));
    f(s)
}

pub fn events(keep_n: usize) -> Vec<RuntimeEvent> {
    with_store(keep_n, |s| s.list())
}

pub fn clear_events(keep_n: usize) {
    with_store(keep_n, |s| s.clear())
}

pub fn events_since(keep_n: usize, since: i64) -> u32 {
    with_store(keep_n, |s| {
        s.ring.iter().filter(|e| e.time >= since).count() as u32
    })
}

// ------------------------------------------------------------- status

#[derive(Default)]
struct Live {
    running: bool,
    pid: Option<u32>,
    since: Option<i64>,
    restarts: u32,
    events_per_sec: f64,
    drops: u64,
    cpu: f64,
    mem: f64,
    limits_applied: bool,
    last_error: Option<String>,
    version: String,
}

fn live() -> &'static Mutex<Live> {
    static L: OnceLock<Mutex<Live>> = OnceLock::new();
    L.get_or_init(|| Mutex::new(Live::default()))
}

fn set_live(f: impl FnOnce(&mut Live)) {
    f(&mut live().lock().unwrap_or_else(|e| e.into_inner()));
}

pub fn is_running() -> bool {
    live().lock().map(|l| l.running).unwrap_or(false)
}

pub fn falco_bin(s: &RuntimeSettings) -> Option<PathBuf> {
    if s.falco_path.starts_with('/') {
        let p = PathBuf::from(&s.falco_path);
        p.is_file().then_some(p)
    } else {
        super::super::system_admin::which(&s.falco_path)
    }
}

pub async fn status(state: &AppState) -> RuntimeStatus {
    let s = load_settings(state).await.runtime;
    let bin = falco_bin(&s);
    let l = live().lock().unwrap_or_else(|e| e.into_inner());
    let (total, kept) = with_store(s.keep_events as usize, |st| {
        (st.total, st.ring.len() as u32)
    });
    RuntimeStatus {
        enabled: s.enabled,
        available: bin.is_some(),
        version: l.version.clone(),
        running: l.running,
        pid: l.pid,
        since: l.since,
        restarts: l.restarts,
        events_per_sec: l.events_per_sec,
        kernel_drops: l.drops,
        cpu_percent: l.cpu,
        memory_mb: l.mem,
        limits_applied: l.limits_applied,
        last_error: l.last_error.clone().or_else(|| {
            (s.enabled && bin.is_none()).then(|| format!("'{}' is not installed", s.falco_path))
        }),
        events_total: total,
        events_kept: kept,
        rules: curated_rule_names(),
    }
}

// ------------------------------------------------------------- supervisor

fn last_notified() -> &'static Mutex<HashMap<(String, String), i64>> {
    static L: OnceLock<Mutex<HashMap<(String, String), i64>>> = OnceLock::new();
    L.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Whether this event may notify now (same rule + container at most once per
/// `notify_dedupe_secs`).
pub fn notify_due(s: &RuntimeSettings, e: &RuntimeEvent, now: i64) -> bool {
    if runtime_priority_rank(&e.priority) < runtime_priority_rank(&s.notify_min_priority) {
        return false;
    }
    let mut m = last_notified().lock().unwrap_or_else(|x| x.into_inner());
    let k = (e.rule.clone(), e.container.clone());
    if let Some(t) = m.get(&k) {
        if now - *t < s.notify_dedupe_secs as i64 {
            return false;
        }
    }
    m.insert(k, now);
    if m.len() > 4096 {
        m.retain(|_, t| now - *t < s.notify_dedupe_secs as i64);
    }
    true
}

async fn handle_line(state: &Arc<AppState>, key: Option<(u64, u64, u64)>, line: &str) {
    match parse_line(line) {
        Line::Metrics {
            events_per_sec,
            drops,
            cpu_percent,
            memory_mb,
        } => set_live(|l| {
            l.events_per_sec = events_per_sec;
            l.drops = drops;
            l.cpu = cpu_percent;
            l.mem = memory_mb;
        }),
        Line::Event(e) => {
            let s = load_settings(state).await.runtime;
            if !keep(&s, &e) {
                return;
            }
            let Some(e) = with_store(s.keep_events as usize, |st| {
                st.push_keyed(e, key, s.keep_events as usize)
            }) else {
                tracing::debug!(target: "runtime_reader", "a second copy of line {key:?} is refused");
                return;
            };
            let now = chrono::Utc::now().timestamp();
            if notify_due(&s, &e, now) {
                let sev = if runtime_priority_rank(&e.priority) >= 3 {
                    "critical"
                } else {
                    "warning"
                };
                let who = if e.container.is_empty() {
                    "host"
                } else {
                    &e.container
                };
                notify(
                    state,
                    sev,
                    format!("{} ({who})", e.rule),
                    format!("{} Open Security > Runtime on this node.", e.message),
                )
                .await;
            }
        }
        Line::Other => {}
    }
}

async fn version_of(bin: &Path) -> String {
    let out = tokio::time::timeout(
        Duration::from_secs(10),
        super::super::probes::unprivileged_probe(super::super::probes::Probe::Version(
            super::super::probes::VersionTool::Falco,
            &bin.display().to_string(),
        )),
    )
    .await;
    match out {
        Ok(Ok(o)) => String::from_utf8_lossy(&o.stdout)
            .lines()
            .find_map(|l| {
                l.strip_prefix("Falco version:")
                    .map(|v| v.trim().to_string())
            })
            .unwrap_or_default(),
        _ => String::new(),
    }
}

/// The settings as the helper takes them: typed, with the program the API resolved (the helper's policy decides whether it may run).
fn sensor_settings(
    s: &RuntimeSettings,
    bin: &Path,
) -> Result<horcrux_helper::proto::SensorSettings, String> {
    use horcrux_helper::proto::{AbsPath, SensorRule, SensorSettings, SensorTag};
    let abs = |p: &str| AbsPath::new(p).map_err(|e| e.to_string());
    Ok(SensorSettings {
        binary: abs(&bin.to_string_lossy())?,
        plugin_dir: abs(s.plugin_dir.trim_end_matches('/'))?,
        extra_rules_files: s
            .extra_rules_files
            .iter()
            .map(|f| abs(f))
            .collect::<Result<_, _>>()?,
        disabled_rules: s
            .disabled_rules
            .iter()
            .map(|r| SensorRule::new(r).map_err(|e| e.to_string()))
            .collect::<Result<_, _>>()?,
        cpu_limit_percent: s.cpu_limit_percent,
        memory_limit_mb: s.memory_limit_mb,
        nice: s.nice,
        tag: SensorTag::new(&tag_of(s)).map_err(|e| e.to_string())?,
        // the helper daemon keeps the files in the directory of its own policy; a root API that runs the operation in-process keeps
        // them where they always were
        dir: if horcrux_helper::client::is_remote() {
            None
        } else {
            // never the directory of the event store: its own `events.jsonl` must not be what the reader reads
            Some(abs(&dir().join("sensor").to_string_lossy())?)
        },
    })
}

/// What the running sensor is compared with: the restart-relevant settings as printable text.
fn tag_of(s: &RuntimeSettings) -> String {
    fingerprint(s)
        .chars()
        .map(|c| {
            if c.is_ascii_graphic() || c == ' ' {
                c
            } else {
                '?'
            }
        })
        .take(1000)
        .collect()
}

async fn helper(
    op: horcrux_helper::proto::Op,
) -> Result<serde_json::Value, horcrux_helper::client::HelperError> {
    tokio::task::spawn_blocking(move || horcrux_helper::client::backend().call(op))
        .await
        .unwrap_or_else(|e| {
            Err(horcrux_helper::client::HelperError {
                code: horcrux_helper::proto::Code::Failed,
                message: e.to_string(),
                unreachable: true,
            })
        })
}

async fn sensor_report() -> Result<horcrux_helper::proto::SensorReport, String> {
    let v = helper(horcrux_helper::proto::Op::SensorStatus {})
        .await
        .map_err(|e| e.message)?;
    serde_json::from_value(v).map_err(|e| e.to_string())
}

/// Start/stop/restart the detector to match the settings. Runs for the life
/// of the node; with `security.runtime.enabled` false it does nothing. The
/// process itself lives in the helper; this only asks for it and reads its file.
pub fn spawn_supervisor(state: Arc<AppState>) {
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(5)).await;
        let mut reader = Follower::new(Some(dir().join("reader.json")));
        let mut hold_until: i64 = 0;
        let mut noted_exit: u64 = 0;
        let mut tick: u64 = 0;
        loop {
            tick += 1;
            if tick % 3 == 1 {
                let s = load_settings(&state).await.runtime;
                let bin = falco_bin(&s);
                let now = chrono::Utc::now().timestamp();
                let want = s.enabled && bin.is_some();
                let rep = sensor_report().await;
                let mut running = false;
                match &rep {
                    Ok(r) => {
                        running = r.running;
                        // exited by itself?
                        if !r.running && r.exited.is_some() && noted_exit != r.generation {
                            noted_exit = r.generation;
                            set_live(|l| {
                                l.running = false;
                                l.pid = None;
                                l.restarts += 1;
                                l.last_error = r.exited.clone();
                            });
                            drain(&state, &mut reader).await;
                            hold_until = now + s.restart_delay_secs as i64;
                        }
                    }
                    Err(e) => {
                        if want {
                            set_live(|l| {
                                l.last_error = Some(format!("the privileged helper: {e}"))
                            });
                        }
                    }
                }
                let tag = tag_of(&s);
                if let Ok(r) = &rep {
                    if running && (!want || r.tag.as_deref() != Some(tag.as_str())) {
                        let _ = helper(horcrux_helper::proto::Op::SensorStop {}).await;
                        running = false;
                        drain(&state, &mut reader).await;
                        set_live(|l| {
                            l.running = false;
                            l.pid = None;
                            l.events_per_sec = 0.0;
                            l.cpu = 0.0;
                            l.mem = 0.0;
                        });
                    }
                }
                if want && !running && rep.is_ok() && now >= hold_until {
                    if let Some(b) = &bin {
                        match start_sensor(&s, b).await {
                            Ok(r) => {
                                // the same generation again (the sensor was running already) keeps the position
                                follow(&state, &mut reader, r.generation, &r.output, Attach::Begin)
                                    .await;
                                let version = version_of(b).await;
                                set_live(|l| {
                                    l.running = true;
                                    l.pid = r.pid;
                                    l.since = r.since;
                                    l.limits_applied = r.limits_applied;
                                    l.version = version;
                                    l.last_error = r
                                        .limits_note
                                        .as_ref()
                                        .map(|n| format!("running without resource limits: {n}"));
                                });
                                running = true;
                            }
                            Err(e) => {
                                set_live(|l| l.last_error = Some(e));
                                hold_until = now + s.restart_delay_secs as i64;
                            }
                        }
                    }
                } else if running {
                    // a sensor that runs with the current settings: one this process did not start (the API restarted) is adopted,
                    // from the end of its file
                    if let Ok(r) = &rep {
                        follow(&state, &mut reader, r.generation, &r.output, Attach::Adopt).await;
                        let version = match &bin {
                            Some(b)
                                if live().lock().map(|l| l.version.is_empty()).unwrap_or(false) =>
                            {
                                Some(version_of(b).await)
                            }
                            _ => None,
                        };
                        set_live(|l| {
                            l.running = true;
                            l.pid = r.pid;
                            l.since = r.since;
                            l.limits_applied = r.limits_applied;
                            if let Some(v) = version {
                                l.version = v;
                            }
                            l.last_error = r
                                .limits_note
                                .as_ref()
                                .map(|n| format!("running without resource limits: {n}"));
                        });
                    }
                }
                if !want && !running {
                    set_live(|l| {
                        if !s.enabled {
                            l.last_error = None;
                        }
                    });
                }
            }
            let mut got = Vec::new();
            reader.poll(&mut got);
            handle_all(&state, got).await;
            reader.save();
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    });
}

async fn handle_all(state: &Arc<AppState>, got: Vec<Followed>) {
    for l in got {
        handle_line(state, Some(l.key), &l.text).await;
    }
}

async fn follow(
    state: &Arc<AppState>,
    reader: &mut Follower,
    generation: u64,
    output: &str,
    how: Attach,
) {
    if Path::new(output) == dir().join("events.jsonl") {
        tracing::warn!("the sensor's output is the event store's own file; not read");
        return;
    }
    let mut got = Vec::new();
    reader.follow(generation, output, how, &mut got);
    handle_all(state, got).await;
    reader.save();
}

/// The sensor is gone: what it wrote is read to its end, then the reader lets go.
async fn drain(state: &Arc<AppState>, reader: &mut Follower) {
    let mut got = Vec::new();
    reader.poll(&mut got);
    reader.finish(&mut got);
    handle_all(state, got).await;
}

async fn start_sensor(
    s: &RuntimeSettings,
    bin: &Path,
) -> Result<horcrux_helper::proto::SensorReport, String> {
    let settings = sensor_settings(s, bin)?;
    let v = helper(horcrux_helper::proto::Op::SensorStart { settings })
        .await
        .map_err(|e| e.message)?;
    serde_json::from_value(v).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ev(rule: &str, prio: &str, container: &str) -> RuntimeEvent {
        RuntimeEvent {
            rule: rule.into(),
            priority: prio.into(),
            container: container.into(),
            ..Default::default()
        }
    }

    #[test]
    fn curated_rules_parse_and_follow_the_naming_rules() {
        let v: Vec<Value> = serde_yaml::from_str(CURATED_RULES).unwrap();
        let rules: Vec<&Value> = v.iter().filter(|r| r.get("rule").is_some()).collect();
        let names = curated_rule_names();
        assert_eq!(names.len(), rules.len());
        for want in [
            "HX shell in container",
            "HX write below /etc in container",
            "HX privileged container started",
            "HX crypto miner process in container",
        ] {
            assert!(names.iter().any(|n| n == want), "missing {want}");
        }
        for r in rules {
            for k in ["desc", "condition", "output", "priority"] {
                assert!(r.get(k).is_some(), "{r:?} lacks {k}");
            }
            assert!(r["rule"].as_str().unwrap().starts_with("HX "));
        }
    }

    #[test]
    fn generated_config_is_valid_yaml_with_the_settings() {
        let s = RuntimeSettings {
            extra_rules_files: vec!["/etc/horcrux/mine.yaml".into()],
            disabled_rules: vec!["HX shell in container".into()],
            ..Default::default()
        };
        let set = sensor_settings(&s, Path::new("/usr/bin/falco")).unwrap();
        let y = horcrux_helper::ops::falco::render_config(
            &set,
            Path::new("/d/rules.yaml"),
            Path::new("/d/events.jsonl"),
        );
        let v: Value = serde_yaml::from_str(&y).unwrap();
        assert_eq!(v["engine"]["kind"], "modern_ebpf");
        assert_eq!(v["rules_files"][0], "/d/rules.yaml");
        assert_eq!(v["rules_files"][1], "/etc/horcrux/mine.yaml");
        assert_eq!(v["rules"][0]["disable"]["rule"], "HX shell in container");
        assert_eq!(
            v["plugins"][0]["library_path"],
            "/usr/share/falco/plugins/libcontainer.so"
        );
        assert_eq!(v["json_output"], true);
        assert_eq!(v["webserver"]["enabled"], false);
        // the only output is the file the helper names
        assert_eq!(v["file_output"]["enabled"], true);
        assert_eq!(v["file_output"]["filename"], "/d/events.jsonl");
        assert_eq!(v["stdout_output"]["enabled"], false);
        assert_eq!(v["syslog_output"]["enabled"], false);
    }

    #[test]
    fn the_store_refuses_a_second_copy_of_the_same_line() {
        let d = std::env::temp_dir().join(format!("hx-store-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let mut st = EventStore::open(&d, 100);
        assert!(st
            .push_keyed(ev("r", "error", "c"), Some((1, 2, 0)), 100)
            .is_some());
        assert!(st
            .push_keyed(ev("r", "error", "c"), Some((1, 2, 0)), 100)
            .is_none());
        // another offset, generation or file is another line
        assert!(st
            .push_keyed(ev("r", "error", "c"), Some((1, 2, 90)), 100)
            .is_some());
        assert!(st
            .push_keyed(ev("r", "error", "c"), Some((2, 2, 0)), 100)
            .is_some());
        assert!(st
            .push_keyed(ev("r", "error", "c"), Some((1, 3, 0)), 100)
            .is_some());
        assert_eq!(st.list().len(), 4);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn falco_json_lines_become_events_and_metrics() {
        let l = r#"{"hostname":"h","output":"2026-11-27T12:08:50.7+0000: Error File below /etc opened for writing in container (file=/etc/x proc=sh) container_id=1","output_fields":{"container.name":"web","container.image.repository":"alpine","container.image.tag":"3.24","proc.name":"sh","proc.cmdline":"sh -c echo","user.name":"root"},"priority":"Error","rule":"HX write below /etc in container","source":"syscall","time":"2026-11-27T12:08:50.786359883Z"}"#;
        match parse_line(l) {
            Line::Event(e) => {
                assert_eq!(e.rule, "HX write below /etc in container");
                assert_eq!(e.priority, "error");
                assert_eq!(e.container, "web");
                assert_eq!(e.image, "alpine:3.24");
                assert_eq!(e.user, "root");
                assert!(
                    e.message.starts_with("File below /etc opened"),
                    "{}",
                    e.message
                );
                assert_eq!(e.time, 1795781330);
            }
            x => panic!("{x:?}"),
        }
        let m = r#"{"output":"Falco metrics snapshot","output_fields":{"falco.cpu_usage_perc":12.5,"falco.memory_rss_mb":133.3,"scap.evts_rate_sec":26423.9,"scap.n_drops":4},"priority":"Informational","rule":"Falco internal: metrics snapshot","source":"internal","time":"2026-11-27T12:08:54Z"}"#;
        assert_eq!(
            parse_line(m),
            Line::Metrics {
                events_per_sec: 26423.9,
                drops: 4,
                cpu_percent: 12.5,
                memory_mb: 133.3
            }
        );
        assert_eq!(parse_line("not json"), Line::Other);
        assert_eq!(
            parse_line("{\"rule\":\"x\",\"source\":\"internal\"}"),
            Line::Other
        );
    }

    #[test]
    fn filters_by_priority_container_and_disabled_rule() {
        let mut s = RuntimeSettings::default(); // min warning
        assert!(!keep(&s, &ev("r", "notice", "a")));
        assert!(keep(&s, &ev("r", "warning", "a")));
        s.ignore_containers = vec!["ci".into()];
        assert!(!keep(&s, &ev("r", "critical", "ci")));
        s.disabled_rules = vec!["r".into()];
        assert!(!keep(&s, &ev("r", "critical", "a")));
    }

    #[test]
    fn notifications_dedupe_per_rule_and_container() {
        let s = RuntimeSettings {
            notify_dedupe_secs: 100,
            ..Default::default()
        };
        let a = ev("dedupe-rule", "critical", "c1");
        assert!(!notify_due(&s, &ev("dedupe-rule", "warning", "c1"), 1000));
        assert!(notify_due(&s, &a, 1000));
        assert!(!notify_due(&s, &a, 1050));
        assert!(notify_due(&s, &ev("dedupe-rule", "critical", "c2"), 1050));
        assert!(notify_due(&s, &a, 1101));
    }

    #[test]
    fn event_store_keeps_the_newest_and_survives_a_reopen() {
        let d = std::env::temp_dir().join(format!("hx-rt-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let mut st = EventStore::open(&d, 3);
        for i in 0..8 {
            st.push(ev(&format!("r{i}"), "error", "c"), 3);
        }
        let l = st.list();
        assert_eq!(l.len(), 3);
        assert_eq!(l[0].rule, "r7");
        assert_eq!(l[0].id, 8);
        let st2 = EventStore::open(&d, 3);
        assert_eq!(st2.list().len(), 3);
        assert_eq!(st2.next_id, 9);
        let mut st2 = st2;
        st2.clear();
        assert!(st2.list().is_empty());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn restart_only_for_settings_that_need_it() {
        let a = RuntimeSettings::default();
        let mut b = a.clone();
        b.min_priority = "critical".into();
        b.ignore_containers = vec!["x".into()];
        b.keep_events = 200;
        assert_eq!(fingerprint(&a), fingerprint(&b));
        b.memory_limit_mb = 2048;
        assert_ne!(fingerprint(&a), fingerprint(&b));
    }

    #[test]
    fn settings_validation() {
        let ok = RuntimeSettings::default();
        assert!(ok.validate().is_ok());
        let mut b = ok.clone();
        b.memory_limit_mb = 512;
        assert!(b.validate().is_err(), "512 MiB was OOM-killed in the spike");
        let mut b = ok.clone();
        b.min_priority = "info".into();
        assert!(b.validate().is_err());
        let mut b = ok.clone();
        b.extra_rules_files = vec!["rel.yaml".into()];
        assert!(b.validate().is_err());
        let mut b = ok.clone();
        b.falco_path = "a b".into();
        assert!(b.validate().is_err());
    }
}
