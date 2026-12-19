//! The conversion state file (design section 12):
//! `/var/lib/<product>/convert/<id>/state.json` with `schema_version, from, to, host, inputs_hash,
//! stages[{name,status,ts}], be_names, claims, reboot_needed`.

use serde::{Deserialize, Serialize};
use std::io::Write;
use std::path::{Path, PathBuf};

pub const SCHEMA_VERSION: u32 = 1;
/// Nothing deletes the old boot environment for this long (design section 12 rollback contract).
pub const BE_RETENTION_SECS: u64 = 7 * 24 * 3600;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Phase {
    Planned,
    Snapshot,
    Stage,
    Apply,
    AwaitingReboot,
    Verify,
    Done,
    RollingBack,
    RolledBack,
    /// A stage failed; `rollback` is available.
    Failed,
}

impl Phase {
    /// `rollback` is available at every phase except before anything ran, and after `done`/`rolled-back`.
    pub fn rollback_available(self) -> bool {
        !matches!(self, Phase::Planned | Phase::Done | Phase::RolledBack)
    }
    pub fn is_final(self) -> bool {
        matches!(self, Phase::Done | Phase::RolledBack)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum StageStatus {
    Pending,
    /// Marker written BEFORE the stage runs: a crash leaves it here, and rollback treats it as possibly applied.
    Running,
    Done,
    Failed,
    RolledBack,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StageRec {
    pub name: String,
    pub status: StageStatus,
    pub ts: u64,
}

/// A device claimed for a service VM (filled by adapters; the framework only stores it).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Claim {
    pub device: String,
    pub service: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct State {
    pub schema_version: u32,
    pub id: String,
    pub product: String,
    pub from: String,
    pub to: String,
    pub host: String,
    pub inputs_hash: String,
    pub phase: Phase,
    pub stages: Vec<StageRec>,
    pub be_names: Vec<String>,
    pub claims: Vec<Claim>,
    pub reboot_needed: bool,
    pub created: u64,
    pub updated: u64,
    /// Last error text (set on `failed`).
    #[serde(default)]
    pub error: Option<String>,
}

impl State {
    pub fn stage_mut(&mut self, name: &str) -> Option<&mut StageRec> {
        self.stages.iter_mut().find(|s| s.name == name)
    }
}

pub fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// `<base>/<id>`: one directory per conversion holding state.json, report.json and logs.
pub fn dir_for(base: &Path, id: &str) -> PathBuf {
    base.join(id)
}

/// Atomic write: temp file in the same directory, fsync, rename, fsync the directory.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let dir = path.parent().unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(dir)?;
    let tmp = dir.join(format!(
        ".{}.tmp",
        path.file_name().and_then(|n| n.to_str()).unwrap_or("x")
    ));
    {
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
    }
    std::fs::rename(&tmp, path)?;
    if let Ok(d) = std::fs::File::open(dir) {
        let _ = d.sync_all();
    }
    Ok(())
}

pub fn save(base: &Path, st: &State) -> std::io::Result<()> {
    let p = dir_for(base, &st.id).join("state.json");
    write_atomic(
        &p,
        &serde_json::to_vec_pretty(st).map_err(std::io::Error::other)?,
    )
}

pub fn load(base: &Path, id: &str) -> std::io::Result<State> {
    let raw = std::fs::read(dir_for(base, id).join("state.json"))?;
    let st: State = serde_json::from_slice(&raw).map_err(std::io::Error::other)?;
    if st.schema_version > SCHEMA_VERSION {
        return Err(std::io::Error::other(format!(
            "state schema_version {} is newer than this tool understands ({})",
            st.schema_version, SCHEMA_VERSION
        )));
    }
    Ok(st)
}

/// The conversion that has started and is not final yet (at most one may exist per host), if any. A merely `planned` one is only a report.
pub fn find_active(base: &Path) -> std::io::Result<Option<State>> {
    let rd = match std::fs::read_dir(base) {
        Ok(r) => r,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let mut best: Option<State> = None;
    for e in rd.flatten() {
        if let Ok(st) = load(base, &e.file_name().to_string_lossy()) {
            if !st.phase.is_final()
                && st.phase != Phase::Planned
                && best.as_ref().is_none_or(|b| st.created > b.created)
            {
                best = Some(st);
            }
        }
    }
    Ok(best)
}

/// True when the old boot environment named in `st` may be deleted at `at` (seven days after the conversion ended).
pub fn be_deletable(st: &State, at: u64) -> bool {
    st.phase.is_final() && at >= st.updated.saturating_add(BE_RETENTION_SECS)
}
