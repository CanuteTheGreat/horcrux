//! The dry-run report with go/no-go (design section 11.2). Saved in the state directory; `apply` refuses when the
//! machine changed since, using the hash of the inputs (the preflight evidence).

use crate::preflight::{Check, Status};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Verdict {
    #[serde(rename = "GO")]
    Go,
    #[serde(rename = "GO-WITH-WARNINGS")]
    GoWithWarnings,
    #[serde(rename = "NO-GO")]
    NoGo,
}

impl Verdict {
    pub fn as_str(self) -> &'static str {
        match self {
            Verdict::Go => "GO",
            Verdict::GoWithWarnings => "GO-WITH-WARNINGS",
            Verdict::NoGo => "NO-GO",
        }
    }
}

/// One entry of the exact change list: packages, files, kernel fragment, devices claimed, guests adopted, services stopped, reboots.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Change {
    pub kind: String,
    pub target: String,
    pub detail: String,
}

impl Change {
    pub fn new(kind: &str, target: impl Into<String>, detail: impl Into<String>) -> Self {
        Change {
            kind: kind.into(),
            target: target.into(),
            detail: detail.into(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Report {
    pub schema_version: u32,
    pub id: String,
    pub product: String,
    pub from: String,
    pub to: String,
    pub host: String,
    pub created: u64,
    pub verdict: Verdict,
    pub blockers: Vec<String>,
    pub checks: Vec<Check>,
    pub changes: Vec<Change>,
    pub downtime: Vec<String>,
    pub reboots_needed: u32,
    pub rollback: String,
    pub inputs_hash: String,
}

pub fn verdict_of(checks: &[Check]) -> Verdict {
    match checks.iter().map(|c| c.status).max() {
        Some(Status::Block) => Verdict::NoGo,
        Some(Status::Warn) => Verdict::GoWithWarnings,
        _ => Verdict::Go,
    }
}

/// Hash over the preflight inputs (sorted by id): changes when anything the plan depends on changed.
pub fn inputs_hash(checks: &[Check]) -> String {
    let mut c: Vec<&Check> = checks.iter().collect();
    c.sort_by(|a, b| a.id.cmp(&b.id));
    let mut h = Sha256::new();
    for k in c {
        h.update(format!("{}|{:?}|{}\n", k.id, k.status, k.evidence));
    }
    hex::encode(h.finalize())
}

/// Text form of the report: verdict, blockers, change list, downtime, rollback.
pub fn render_text(r: &Report) -> String {
    let mut s = format!(
        "{} convert {} -> {} on {}\nVERDICT: {}\n",
        r.product,
        r.from,
        r.to,
        r.host,
        r.verdict.as_str()
    );
    if !r.blockers.is_empty() {
        s += "\nBlocking:\n";
        for b in &r.blockers {
            s += &format!("  - {b}\n");
        }
    }
    s += "\nChecks:\n";
    for c in &r.checks {
        let tag = match c.status {
            Status::Ok => "ok   ",
            Status::Warn => "warn ",
            Status::Block => "BLOCK",
        };
        s += &format!("  [{tag}] {}: {}\n", c.id, c.evidence);
        if c.status != Status::Ok && !c.fix_hint.is_empty() {
            s += &format!("          fix: {}\n", c.fix_hint);
        }
    }
    s += "\nChange list:\n";
    if r.changes.is_empty() {
        s += "  (none)\n";
    }
    for c in &r.changes {
        s += &format!("  {:<10} {}  {}\n", c.kind, c.target, c.detail);
    }
    if !r.downtime.is_empty() {
        s += "\nExpected downtime:\n";
        for d in &r.downtime {
            s += &format!("  - {d}\n");
        }
    }
    s += &format!(
        "\nReboots needed: {} (the tool never reboots itself)\nRollback: {}\nInputs hash: {}\n",
        r.reboots_needed, r.rollback, r.inputs_hash
    );
    s
}

pub fn save(base: &std::path::Path, r: &Report) -> std::io::Result<()> {
    crate::state::write_atomic(
        &crate::state::dir_for(base, &r.id).join("report.json"),
        &serde_json::to_vec_pretty(r).map_err(std::io::Error::other)?,
    )
}

pub fn load(base: &std::path::Path, id: &str) -> std::io::Result<Report> {
    serde_json::from_slice(&std::fs::read(
        crate::state::dir_for(base, id).join("report.json"),
    )?)
    .map_err(std::io::Error::other)
}
