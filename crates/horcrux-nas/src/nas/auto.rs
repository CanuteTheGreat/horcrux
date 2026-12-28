//! Scheduled ZFS snapshots with retention, and snapshot replication.
//!
//! This is what the NAS "snapshot policies" and "replication tasks" run:
//!
//! * [`run_snapshot_policy`] snapshots every dataset that matches the policy's
//!   pattern (`zfs snapshot [-r] ds@<prefix>-<date>-<time>`) and then prunes the
//!   policy's own snapshots (only names that start with `<prefix>-<digit>`)
//!   according to the retention rules.
//! * [`run_replication`] takes a new `hxrepl-<task>-<time>` snapshot of the
//!   source and sends it with `zfs send | zfs recv` into a dataset of a second
//!   pool on this node or, over ssh, of a second node. It sends incrementally
//!   from the newest snapshot both sides have, otherwise the full stream.
//!
//! No shell is involved: every command is started with an argument vector, and
//! every dataset, host and user name is checked first.

use chrono::{Datelike, TimeZone, Utc};
use horcrux_common::{Error, Result};
use std::process::Stdio;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::Command;

// ---------------------------------------------------------------------------
// Names
// ---------------------------------------------------------------------------

fn name_char_ok(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | ':' | '-')
}

/// A ZFS dataset path: `pool/child/...`, no empty segment, no `@`, `#`, no leading `-`.
pub fn valid_dataset_name(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 255
        && !s.starts_with('-')
        && s.split('/')
            .all(|seg| !seg.is_empty() && seg.chars().all(name_char_ok))
}

/// A dataset pattern: like a dataset path, with `*` allowed inside a segment
/// (`tank/data`, `tank/*`, `tank/vm-*/disks`). `*` never matches a `/`.
pub fn valid_dataset_pattern(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 255
        && !s.starts_with('-')
        && s.split('/')
            .all(|seg| !seg.is_empty() && seg.chars().all(|c| name_char_ok(c) || c == '*'))
}

/// A snapshot name prefix (`auto`, `daily`, `hx-nightly`).
pub fn valid_prefix(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 32
        && !s.starts_with('-')
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'))
}

fn valid_host(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 253
        && !s.starts_with('-')
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | ':' | '_'))
}

fn valid_user(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 32
        && !s.starts_with('-')
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'))
}

fn valid_key_path(s: &str) -> bool {
    s.starts_with('/')
        && !s.contains("..")
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '/' | '_' | '.' | '-'))
}

/// Does `name` match `pattern`? Same number of `/` segments; inside a segment
/// `*` matches any run of characters.
pub fn glob_match(pattern: &str, name: &str) -> bool {
    let p: Vec<&str> = pattern.split('/').collect();
    let n: Vec<&str> = name.split('/').collect();
    p.len() == n.len() && p.iter().zip(n.iter()).all(|(p, n)| seg_match(p, n))
}

fn seg_match(p: &str, n: &str) -> bool {
    let p: Vec<char> = p.chars().collect();
    let n: Vec<char> = n.chars().collect();
    // classic iterative wildcard match
    let (mut pi, mut ni) = (0usize, 0usize);
    let (mut star, mut mark) = (None::<usize>, 0usize);
    while ni < n.len() {
        if pi < p.len() && p[pi] == '*' {
            star = Some(pi);
            mark = ni;
            pi += 1;
        } else if pi < p.len() && p[pi] == n[ni] {
            pi += 1;
            ni += 1;
        } else if let Some(s) = star {
            pi = s + 1;
            mark += 1;
            ni = mark;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

// ---------------------------------------------------------------------------
// Retention
// ---------------------------------------------------------------------------

/// What to keep. A rule that is `None` (or 0) is off; with every rule off nothing is pruned.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Retention {
    /// The newest N snapshots
    pub count: Option<u32>,
    /// The newest snapshot of each of the last N hours that have one
    pub hourly: Option<u32>,
    /// ... of each of the last N days
    pub daily: Option<u32>,
    /// ... of each of the last N weeks (Monday based)
    pub weekly: Option<u32>,
    /// ... of each of the last N months
    pub monthly: Option<u32>,
}

impl Retention {
    pub fn is_off(&self) -> bool {
        [
            self.count,
            self.hourly,
            self.daily,
            self.weekly,
            self.monthly,
        ]
        .iter()
        .all(|v| v.unwrap_or(0) == 0)
    }
}

/// A snapshot as retention sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnapInfo {
    /// Short name (after the `@`)
    pub name: String,
    pub created: i64,
    /// Has a user hold: never pruned
    pub held: bool,
}

fn bucket(ts: i64, kind: u8) -> i64 {
    match kind {
        0 => ts.div_euclid(3600),
        1 => ts.div_euclid(86400),
        2 => (ts.div_euclid(86400) + 3).div_euclid(7), // epoch day 0 is a Thursday: Monday based weeks
        _ => {
            let dt = Utc.timestamp_opt(ts, 0).single().unwrap_or_default();
            dt.year() as i64 * 12 + dt.month0() as i64
        }
    }
}

/// Names of the snapshots the retention rules do not keep (held ones are never listed).
pub fn snapshots_to_prune(snaps: &[SnapInfo], r: &Retention) -> Vec<String> {
    if r.is_off() {
        return Vec::new();
    }
    let mut sorted: Vec<&SnapInfo> = snaps.iter().collect();
    // newest first; same second: the later name first (names carry the time)
    sorted.sort_by(|a, b| b.created.cmp(&a.created).then_with(|| b.name.cmp(&a.name)));

    let mut keep = std::collections::HashSet::new();
    if let Some(n) = r.count.filter(|n| *n > 0) {
        for s in sorted.iter().take(n as usize) {
            keep.insert(s.name.as_str());
        }
    }
    for (kind, n) in [(0u8, r.hourly), (1, r.daily), (2, r.weekly), (3, r.monthly)] {
        let Some(n) = n.filter(|n| *n > 0) else {
            continue;
        };
        let mut seen = Vec::<i64>::new();
        for s in &sorted {
            let b = bucket(s.created, kind);
            if seen.contains(&b) {
                continue;
            }
            if seen.len() >= n as usize {
                break;
            }
            seen.push(b);
            keep.insert(s.name.as_str());
        }
    }
    sorted
        .iter()
        .filter(|s| !s.held && !keep.contains(s.name.as_str()))
        .map(|s| s.name.clone())
        .collect()
}

// ---------------------------------------------------------------------------
// Running zfs (here or over ssh)
// ---------------------------------------------------------------------------

/// The node a command runs on.
#[derive(Debug, Clone)]
pub enum Node {
    Local,
    Ssh {
        host: String,
        port: u16,
        user: String,
        key: Option<String>,
    },
}

fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

impl Node {
    fn validate(&self) -> Result<()> {
        if let Node::Ssh {
            host,
            port,
            user,
            key,
        } = self
        {
            if !valid_host(host) {
                return Err(Error::Validation(format!("Invalid target host '{}'", host)));
            }
            if !valid_user(user) {
                return Err(Error::Validation(format!("Invalid ssh user '{}'", user)));
            }
            if *port == 0 {
                return Err(Error::Validation("Invalid ssh port".to_string()));
            }
            if let Some(k) = key {
                if !valid_key_path(k) {
                    return Err(Error::Validation(format!(
                        "Invalid ssh key path '{}' (an absolute path of plain characters)",
                        k
                    )));
                }
            }
        }
        Ok(())
    }

    /// A command that runs `argv` (a program and its arguments) on this node.
    fn command(&self, argv: &[&str]) -> Command {
        match self {
            Node::Local => {
                let mut c = Command::new(argv[0]);
                c.args(&argv[1..]);
                c
            }
            Node::Ssh {
                host,
                port,
                user,
                key,
            } => {
                let mut c = Command::new("ssh");
                c.args(["-p", &port.to_string()])
                    .args(["-o", "BatchMode=yes"])
                    .args(["-o", "StrictHostKeyChecking=accept-new"])
                    .args(["-o", "ConnectTimeout=15"])
                    .args(["-o", "ServerAliveInterval=15"])
                    .args(["-o", "ServerAliveCountMax=4"]);
                if let Some(k) = key {
                    c.args(["-i", k, "-o", "IdentitiesOnly=yes"]);
                }
                let remote = argv
                    .iter()
                    .map(|a| shell_quote(a))
                    .collect::<Vec<_>>()
                    .join(" ");
                c.arg(format!("{}@{}", user, host)).arg("--").arg(remote);
                c
            }
        }
    }

    fn label(&self) -> String {
        match self {
            Node::Local => "this node".to_string(),
            Node::Ssh { host, .. } => host.clone(),
        }
    }
}

/// The message of an error without the "Internal error: " style prefix, for a line the page shows.
pub fn plain(e: &Error) -> String {
    match e {
        Error::Internal(m) | Error::Validation(m) | Error::System(m) => m.clone(),
        other => other.to_string(),
    }
}

fn spawn_err(node: &Node, program: &str, e: std::io::Error) -> Error {
    if e.kind() == std::io::ErrorKind::NotFound {
        Error::Internal(format!(
            "'{}' not found on {}: it is not installed (ZFS userland / ssh)",
            program,
            node.label()
        ))
    } else {
        Error::Internal(format!("cannot start {}: {}", program, e))
    }
}

/// Run `zfs <args>` on a node, return stdout. The error carries zfs's own message.
async fn zfs(node: &Node, args: &[&str]) -> Result<String> {
    let mut argv = vec!["zfs"];
    argv.extend_from_slice(args);
    let mut cmd = node.command(&argv);
    let program = if matches!(node, Node::Local) {
        "zfs"
    } else {
        "ssh"
    };
    let out = cmd
        .stdin(Stdio::null())
        .output()
        .await
        .map_err(|e| spawn_err(node, program, e))?;
    if !out.status.success() {
        return Err(Error::Internal(format!(
            "zfs {} on {}: {}",
            args.first().copied().unwrap_or(""),
            node.label(),
            String::from_utf8_lossy(&out.stderr).trim()
        )));
    }
    Ok(String::from_utf8_lossy(&out.stdout).to_string())
}

async fn list_datasets(node: &Node, root: Option<&str>, recursive: bool) -> Result<Vec<String>> {
    let mut args = vec!["list", "-H", "-o", "name", "-t", "filesystem,volume"];
    if let Some(root) = root {
        if recursive {
            args.push("-r");
        } else {
            args.extend(["-d", "0"]);
        }
        args.push(root);
    }
    Ok(zfs(node, &args)
        .await?
        .lines()
        .map(|l| l.trim().to_string())
        .filter(|l| !l.is_empty())
        .collect())
}

/// `(short name, creation epoch, held)` of the snapshots directly on `ds`.
async fn list_snaps(node: &Node, ds: &str) -> Result<Vec<SnapInfo>> {
    let out = zfs(
        node,
        &[
            "list",
            "-H",
            "-p",
            "-t",
            "snapshot",
            "-d",
            "1",
            "-o",
            "name,creation,userrefs",
            ds,
        ],
    )
    .await?;
    let mut v = Vec::new();
    for line in out.lines() {
        let f: Vec<&str> = line.split('\t').collect();
        if f.len() < 3 {
            continue;
        }
        let Some((d, short)) = f[0].split_once('@') else {
            continue;
        };
        if d != ds {
            continue;
        }
        v.push(SnapInfo {
            name: short.to_string(),
            created: f[1].trim().parse().unwrap_or(0),
            held: f[2].trim().parse::<u64>().unwrap_or(0) > 0,
        });
    }
    Ok(v)
}

// ---------------------------------------------------------------------------
// Snapshot policy
// ---------------------------------------------------------------------------

/// A snapshot policy to run.
#[derive(Debug, Clone)]
pub struct PolicySpec {
    /// Dataset or pattern (`tank/data`, `tank/*`)
    pub pattern: String,
    pub recursive: bool,
    pub prefix: String,
    pub retention: Retention,
}

/// What a policy run did.
#[derive(Debug, Clone, Default)]
pub struct PolicyOutcome {
    /// `dataset@snapshot` created
    pub created: Vec<String>,
    /// `dataset@snapshot` destroyed by retention
    pub pruned: Vec<String>,
    pub errors: Vec<String>,
}

impl PolicyOutcome {
    pub fn ok(&self) -> bool {
        self.errors.is_empty() && !self.created.is_empty()
    }
    /// One line for the page.
    pub fn message(&self) -> String {
        let mut m = format!(
            "{} snapshot(s) created, {} pruned",
            self.created.len(),
            self.pruned.len()
        );
        if !self.errors.is_empty() {
            m.push_str("; errors: ");
            m.push_str(&self.errors.join("; "));
        }
        m
    }
}

/// Is `name` one of the snapshots a policy with this prefix made (`<prefix>-<digit>...`)?
pub fn is_policy_snapshot(prefix: &str, name: &str) -> bool {
    name.strip_prefix(prefix)
        .and_then(|r| r.strip_prefix('-'))
        .and_then(|r| r.chars().next())
        .map(|c| c.is_ascii_digit())
        .unwrap_or(false)
}

/// Make the snapshots of one policy and prune its old ones.
pub async fn run_snapshot_policy(spec: &PolicySpec) -> PolicyOutcome {
    let mut out = PolicyOutcome::default();
    if !valid_dataset_pattern(&spec.pattern) {
        out.errors
            .push(format!("invalid dataset pattern '{}'", spec.pattern));
        return out;
    }
    if !valid_prefix(&spec.prefix) {
        out.errors
            .push(format!("invalid snapshot prefix '{}'", spec.prefix));
        return out;
    }
    let node = Node::Local;
    let all = match list_datasets(&node, None, false).await {
        Ok(a) => a,
        Err(e) => {
            out.errors.push(plain(&e));
            return out;
        }
    };
    let matched: Vec<String> = all
        .iter()
        .filter(|d| glob_match(&spec.pattern, d))
        .cloned()
        .collect();
    if matched.is_empty() {
        out.errors
            .push(format!("no dataset matches '{}'", spec.pattern));
        return out;
    }
    // with -r a matched dataset below another matched one is covered by that one
    let roots: Vec<String> = matched
        .iter()
        .filter(|d| {
            !(spec.recursive
                && matched
                    .iter()
                    .any(|o| o != *d && d.starts_with(&format!("{}/", o))))
        })
        .cloned()
        .collect();

    let base = format!("{}-{}", spec.prefix, Utc::now().format("%Y%m%d-%H%M%S"));
    for root in &roots {
        let mut made = false;
        for attempt in 0..20 {
            let snap = if attempt == 0 {
                base.clone()
            } else {
                format!("{}-{}", base, attempt)
            };
            let full = format!("{}@{}", root, snap);
            let mut args = vec!["snapshot"];
            if spec.recursive {
                args.push("-r");
            }
            args.push(&full);
            match zfs(&node, &args).await {
                Ok(_) => {
                    out.created.push(full);
                    made = true;
                    break;
                }
                Err(e) if plain(&e).contains("already exists") => continue,
                Err(e) => {
                    out.errors
                        .push(format!("snapshot of {}: {}", root, plain(&e)));
                    made = true;
                    break;
                }
            }
        }
        if !made {
            out.errors
                .push(format!("snapshot of {}: no free snapshot name", root));
        }
    }

    // retention, per dataset
    for root in &roots {
        let datasets = if spec.recursive {
            match list_datasets(&node, Some(root), true).await {
                Ok(d) => d,
                Err(e) => {
                    out.errors.push(format!("prune {}: {}", root, plain(&e)));
                    continue;
                }
            }
        } else {
            vec![root.clone()]
        };
        for ds in datasets {
            let snaps = match list_snaps(&node, &ds).await {
                Ok(s) => s,
                Err(e) => {
                    out.errors.push(format!("prune {}: {}", ds, plain(&e)));
                    continue;
                }
            };
            let mine: Vec<SnapInfo> = snaps
                .into_iter()
                .filter(|s| is_policy_snapshot(&spec.prefix, &s.name))
                .collect();
            for old in snapshots_to_prune(&mine, &spec.retention) {
                let full = format!("{}@{}", ds, old);
                match zfs(&node, &["destroy", &full]).await {
                    Ok(_) => out.pruned.push(full),
                    Err(e) => out.errors.push(format!("prune {}: {}", full, plain(&e))),
                }
            }
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Replication
// ---------------------------------------------------------------------------

/// A replication task to run.
#[derive(Debug, Clone)]
pub struct ReplSpec {
    pub task_id: String,
    pub source: String,
    pub dest: String,
    /// `None`: a dataset of another pool on this node
    pub dest_node: Option<Node>,
    pub recursive: bool,
    /// `zfs send -c`: send blocks as they are compressed on disk
    pub compressed: bool,
    pub rate_limit_kbps: Option<u32>,
    /// How many replication snapshots to keep on the destination
    pub keep_dest: u32,
}

/// What a replication run did.
#[derive(Debug, Clone)]
pub struct ReplOutcome {
    pub snapshot: String,
    pub from: Option<String>,
    pub bytes: u64,
}

impl ReplOutcome {
    pub fn message(&self) -> String {
        match &self.from {
            Some(f) => format!(
                "incremental {} -> {}, {} bytes",
                f, self.snapshot, self.bytes
            ),
            None => format!("full {}, {} bytes", self.snapshot, self.bytes),
        }
    }
}

fn task_tag(id: &str) -> String {
    let t: String = id
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .take(8)
        .collect();
    if t.is_empty() {
        "task".to_string()
    } else {
        t
    }
}

/// Replicate once. On failure the new source snapshot is removed again.
pub async fn run_replication(spec: &ReplSpec) -> Result<ReplOutcome> {
    if !valid_dataset_name(&spec.source) {
        return Err(Error::Validation(format!(
            "Invalid source dataset '{}'",
            spec.source
        )));
    }
    if !valid_dataset_name(&spec.dest) || !spec.dest.contains('/') {
        return Err(Error::Validation(format!(
            "Invalid destination dataset '{}' (a dataset below a pool, e.g. backup/tank-copy)",
            spec.dest
        )));
    }
    let local = Node::Local;
    let dest_node = spec.dest_node.clone().unwrap_or(Node::Local);
    dest_node.validate()?;

    // the source must exist
    zfs(
        &local,
        &["list", "-H", "-o", "name", "-d", "0", &spec.source],
    )
    .await
    .map_err(|e| Error::Internal(format!("source dataset '{}': {}", spec.source, plain(&e))))?;

    let tag = format!("hxrepl-{}", task_tag(&spec.task_id));
    let new_name = format!("{}-{}", tag, Utc::now().format("%Y%m%d-%H%M%S"));
    let new_full = format!("{}@{}", spec.source, new_name);

    // the newest replication snapshot both sides have is the base of an incremental send
    let src_snaps: Vec<SnapInfo> = list_snaps(&local, &spec.source)
        .await?
        .into_iter()
        .filter(|s| is_policy_snapshot(&tag, &s.name))
        .collect();
    let dest_names: std::collections::HashSet<String> =
        match list_snaps(&dest_node, &spec.dest).await {
            Ok(v) => v.into_iter().map(|s| s.name).collect(),
            Err(_) => Default::default(), // no such dataset yet: a full send creates it
        };
    let mut common: Vec<&SnapInfo> = src_snaps
        .iter()
        .filter(|s| dest_names.contains(&s.name))
        .collect();
    common.sort_by(|a, b| a.created.cmp(&b.created).then_with(|| a.name.cmp(&b.name)));
    let base = common.last().map(|s| s.name.clone());

    // same-second second run: the name must be free
    let mut new_name = new_name;
    let mut new_full = new_full;
    if src_snaps.iter().any(|s| s.name == new_name) {
        new_name = format!("{}-b", new_name);
        new_full = format!("{}@{}", spec.source, new_name);
    }

    let mut snap_args = vec!["snapshot"];
    if spec.recursive {
        snap_args.push("-r");
    }
    snap_args.push(&new_full);
    zfs(&local, &snap_args).await?;

    let result = send_receive(spec, &dest_node, &new_full, base.as_deref()).await;
    match result {
        Err(e) => {
            // do not leave a snapshot behind that no run can use
            let mut d = vec!["destroy"];
            if spec.recursive {
                d.push("-r");
            }
            d.push(&new_full);
            let _ = zfs(&local, &d).await;
            Err(e)
        }
        Ok(bytes) => {
            // older replication snapshots: the source keeps only the new one, the
            // destination the newest keep_dest
            for s in &src_snaps {
                let full = format!("{}@{}", spec.source, s.name);
                let mut d = vec!["destroy"];
                if spec.recursive {
                    d.push("-r");
                }
                d.push(&full);
                if let Err(e) = zfs(&local, &d).await {
                    tracing::warn!("replication {}: cannot remove old snapshot: {}", tag, e);
                }
            }
            if let Ok(dsnaps) = list_snaps(&dest_node, &spec.dest).await {
                let mine: Vec<SnapInfo> = dsnaps
                    .into_iter()
                    .filter(|s| is_policy_snapshot(&tag, &s.name))
                    .collect();
                let r = Retention {
                    count: Some(spec.keep_dest.max(2)),
                    ..Default::default()
                };
                for old in snapshots_to_prune(&mine, &r) {
                    if old == new_name {
                        continue;
                    }
                    let full = format!("{}@{}", spec.dest, old);
                    let mut d = vec!["destroy"];
                    if spec.recursive {
                        d.push("-r");
                    }
                    d.push(&full);
                    if let Err(e) = zfs(&dest_node, &d).await {
                        tracing::warn!("replication {}: cannot prune destination: {}", tag, e);
                    }
                }
            }
            Ok(ReplOutcome {
                snapshot: new_name,
                from: base,
                bytes,
            })
        }
    }
}

async fn send_receive(
    spec: &ReplSpec,
    dest_node: &Node,
    new_full: &str,
    base: Option<&str>,
) -> Result<u64> {
    // the parent of the destination must exist; its mountpoint is not used
    if let Some((parent, _)) = spec.dest.rsplit_once('/') {
        if zfs(dest_node, &["list", "-H", "-o", "name", "-d", "0", parent])
            .await
            .is_err()
        {
            zfs(dest_node, &["create", "-p", "-u", parent]).await?;
        }
    }

    let base_arg;
    let mut send_args: Vec<&str> = vec!["send"];
    if spec.recursive {
        send_args.push("-R");
    }
    if spec.compressed {
        send_args.push("-c");
    }
    if let Some(b) = base {
        base_arg = format!("@{}", b);
        send_args.extend(["-i", &base_arg]);
    }
    send_args.push(new_full);

    let mut send = Node::Local
        .command(&{
            let mut v = vec!["zfs"];
            v.extend_from_slice(&send_args);
            v
        })
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| spawn_err(&Node::Local, "zfs", e))?;
    let mut recv = dest_node
        .command(&["zfs", "recv", "-F", "-u", &spec.dest])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| {
            spawn_err(
                dest_node,
                if matches!(dest_node, Node::Local) {
                    "zfs"
                } else {
                    "ssh"
                },
                e,
            )
        })?;

    let mut send_out = send.stdout.take().expect("piped");
    let mut recv_in = recv.stdin.take().expect("piped");
    let mut send_err = send.stderr.take().expect("piped");
    let mut recv_err = recv.stderr.take().expect("piped");
    let send_err_task = tokio::spawn(async move {
        let mut s = String::new();
        let _ = send_err.read_to_string(&mut s).await;
        s
    });
    let recv_err_task = tokio::spawn(async move {
        let mut s = String::new();
        let _ = recv_err.read_to_string(&mut s).await;
        s
    });

    let started = std::time::Instant::now();
    let limit_bps = spec
        .rate_limit_kbps
        .filter(|l| *l > 0)
        .map(|l| l as u64 * 1024);
    let mut buf = vec![0u8; 1 << 20];
    let mut total = 0u64;
    let mut copy_err: Option<String> = None;
    loop {
        let n = match send_out.read(&mut buf).await {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) => {
                copy_err = Some(format!("reading zfs send: {}", e));
                break;
            }
        };
        if let Err(e) = recv_in.write_all(&buf[..n]).await {
            copy_err = Some(format!("writing to zfs recv: {}", e));
            break;
        }
        total += n as u64;
        if let Some(l) = limit_bps {
            let due = std::time::Duration::from_secs_f64(total as f64 / l as f64);
            if let Some(wait) = due.checked_sub(started.elapsed()) {
                tokio::time::sleep(wait).await;
            }
        }
    }
    drop(recv_in);
    drop(send_out);
    let send_status = send.wait().await;
    let recv_status = recv.wait().await;
    let send_msg = send_err_task.await.unwrap_or_default();
    let recv_msg = recv_err_task.await.unwrap_or_default();

    let send_ok = send_status.map(|s| s.success()).unwrap_or(false);
    let recv_ok = recv_status.map(|s| s.success()).unwrap_or(false);
    if send_ok && recv_ok && copy_err.is_none() {
        return Ok(total);
    }
    let mut why = Vec::new();
    if !send_ok {
        why.push(format!("zfs send failed: {}", send_msg.trim()));
    }
    if !recv_ok {
        why.push(format!(
            "zfs recv on {} failed: {}",
            dest_node.label(),
            recv_msg.trim()
        ));
    }
    if let Some(c) = copy_err {
        why.push(c);
    }
    Err(Error::Internal(why.join("; ")))
}

// ---------------------------------------------------------------------------
// Schedule
// ---------------------------------------------------------------------------

/// Is a job with this cron expression due at `now`, given when it last ran (or was created)?
/// A run is due when the first matching minute after `since` has passed.
pub fn cron_due(expr: &str, since: i64, now: i64) -> Result<bool> {
    let cron = super::scheduler::CronSchedule::parse(expr)?;
    let from = Utc.timestamp_opt(since, 0).single().unwrap_or_default();
    Ok(cron
        .next_run_after(&from)
        .map(|t| t.timestamp() <= now)
        .unwrap_or(false))
}

/// The next time a cron expression fires after `since`.
pub fn cron_next(expr: &str, since: i64) -> Option<i64> {
    let cron = super::scheduler::CronSchedule::parse(expr).ok()?;
    let from = Utc.timestamp_opt(since, 0).single()?;
    cron.next_run_after(&from).map(|t| t.timestamp())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(name: &str, created: i64) -> SnapInfo {
        SnapInfo {
            name: name.to_string(),
            created,
            held: false,
        }
    }

    #[test]
    fn names() {
        assert!(valid_dataset_name("tank/data/vm-1"));
        assert!(!valid_dataset_name("tank//data"));
        assert!(!valid_dataset_name("tank/data;rm"));
        assert!(!valid_dataset_name("-tank"));
        assert!(!valid_dataset_name("tank@snap"));
        assert!(valid_dataset_pattern("tank/*"));
        assert!(!valid_dataset_pattern("tank/$(x)"));
        assert!(valid_prefix("hx-daily"));
        assert!(!valid_prefix("a b"));
        assert!(valid_key_path("/root/.ssh/id_ed25519"));
        assert!(!valid_key_path("id_rsa"));
        assert!(!valid_key_path("/a/../b"));
    }

    #[test]
    fn globs() {
        assert!(glob_match("tank/*", "tank/data"));
        assert!(!glob_match("tank/*", "tank/data/sub"));
        assert!(glob_match("tank/vm-*", "tank/vm-12"));
        assert!(!glob_match("tank/vm-*", "tank/ct-12"));
        assert!(glob_match("tank/data", "tank/data"));
        assert!(!glob_match("tank/data", "tank/data2"));
        assert!(glob_match("*/data", "tank/data"));
        assert!(glob_match("t*k/d*a", "tank/data"));
    }

    #[test]
    fn policy_snapshot_names() {
        assert!(is_policy_snapshot("auto", "auto-20261227-101500"));
        assert!(!is_policy_snapshot("auto", "autox-20261227-101500"));
        assert!(!is_policy_snapshot("auto", "auto-manual"));
        assert!(!is_policy_snapshot("auto", "manual"));
    }

    #[test]
    fn prune_count() {
        let v: Vec<SnapInfo> = (0..6)
            .map(|i| s(&format!("a-{}", i), 1000 + i * 60))
            .collect();
        let r = Retention {
            count: Some(2),
            ..Default::default()
        };
        let mut p = snapshots_to_prune(&v, &r);
        p.sort();
        assert_eq!(p, vec!["a-0", "a-1", "a-2", "a-3"]);
    }

    #[test]
    fn prune_nothing_when_off() {
        let v = vec![s("a-1", 1), s("a-2", 2)];
        assert!(snapshots_to_prune(&v, &Retention::default()).is_empty());
        let zero = Retention {
            count: Some(0),
            hourly: Some(0),
            ..Default::default()
        };
        assert!(snapshots_to_prune(&v, &zero).is_empty());
    }

    #[test]
    fn prune_daily_keeps_newest_of_each_day() {
        let day = 86400;
        let base = 20000 * day;
        let v = vec![
            s("d1-a", base + 100),
            s("d1-b", base + 5000), // newest of day 1
            s("d2-a", base + day + 100),
            s("d3-a", base + 2 * day + 100),
            s("d3-b", base + 2 * day + 9000), // newest of day 3
        ];
        let r = Retention {
            daily: Some(2),
            ..Default::default()
        };
        let mut p = snapshots_to_prune(&v, &r);
        p.sort();
        // keeps d3-b and d2-a; everything else goes
        assert_eq!(p, vec!["d1-a", "d1-b", "d3-a"]);
    }

    #[test]
    fn prune_never_removes_held_and_unions_rules() {
        let h = 3600;
        let base = 400000 * h;
        let mut v: Vec<SnapInfo> = (0..5)
            .map(|i| s(&format!("h{}", i), base + i * h))
            .collect();
        v[0].held = true;
        let r = Retention {
            count: Some(1),
            hourly: Some(2),
            ..Default::default()
        };
        let mut p = snapshots_to_prune(&v, &r);
        p.sort();
        // h4,h3 kept (hourly 2 / count 1), h0 held
        assert_eq!(p, vec!["h1", "h2"]);
    }

    #[test]
    fn weeks_are_monday_based() {
        // 2026-12-27 is a Sunday, 2026-12-28 a Monday
        let sun = Utc
            .with_ymd_and_hms(2026, 12, 27, 12, 0, 0)
            .unwrap()
            .timestamp();
        let mon = Utc
            .with_ymd_and_hms(2026, 12, 28, 12, 0, 0)
            .unwrap()
            .timestamp();
        assert_ne!(bucket(sun, 2), bucket(mon, 2));
        let sat = Utc
            .with_ymd_and_hms(2026, 12, 26, 12, 0, 0)
            .unwrap()
            .timestamp();
        assert_eq!(bucket(sun, 2), bucket(sat, 2));
    }

    #[test]
    fn due() {
        // every minute: due once a minute boundary has passed since the last run
        assert!(cron_due("* * * * *", 1_000_000, 1_000_000 + 120).unwrap());
        assert!(!cron_due("0 3 * * *", 1_000_000, 1_000_000 + 60).unwrap());
        assert!(cron_due("bogus", 0, 0).is_err());
    }
}
