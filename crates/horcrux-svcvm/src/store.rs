//! The state of the service VMs' policy: one JSON file with a `schema_version`, an audit log, and a lock so the daemon, the CLI and the API can all write.
//!
//! It lives under `/var/lib/horcrux/migrate/m7/svcvm/`: the separate dataset of the migrate lane, so a boot-environment rollback does not take the
//! owner's decisions (and with them every approved keyboard) away. A state file written by a NEWER version is refused, never half-read.

use crate::usb::{Class, Device};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::path::{Path, PathBuf};

pub const SCHEMA_VERSION: u32 = 1;
pub const DIR: &str = "/var/lib/horcrux/migrate/m7/svcvm";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum Verdict {
    Approved,
    Denied,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Known {
    pub verdict: Verdict,
    pub classes: BTreeSet<Class>,
    pub product: String,
    pub first_seen: u64,
    pub decided_at: u64,
    #[serde(default)]
    pub flags: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum PendingKind {
    /// a keyboard or pointer this host never saw
    NewInput,
    /// an approved device that now presents other interface classes (BadUSB)
    ClassChanged,
    /// storage that also presents HID (BadUSB)
    Composite,
    /// storage: which domain gets it?
    Storage,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Pending {
    pub id: String,
    pub key: String,
    pub kind: PendingKind,
    pub device: Device,
    pub flags: Vec<String>,
    pub since: u64,
    pub expires: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Grant {
    /// the ONE domain that may get this device
    pub domain: String,
    pub read_only: bool,
    /// composite device: only these interface numbers are ever authorized (the HID interface stays dead)
    #[serde(default)]
    pub only_ifaces: Option<Vec<u8>>,
    pub at: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AudioRule {
    pub play: bool,
    /// always false in this version: the microphone path does not exist, the API refuses `true`
    pub capture: bool,
}

/// What the owner asked for, waiting for the daemon (the daemon alone holds the forwardings; the CLI and the API only queue a wish and read the answer).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "cmd", rename_all = "kebab-case")]
pub enum FwdCmd {
    Request {
        id: u64,
        key: String,
        domain: String,
        by: String,
        at: u64,
    },
    Answer {
        id: u64,
        ask: String,
        yes: bool,
        by: String,
        at: u64,
    },
    Stop {
        id: u64,
        key: String,
        by: String,
        at: u64,
    },
    /// the owner stops a microphone recording (taken by the microphone relay, not by the forwarder)
    MicStop {
        id: u64,
        domain: String,
        by: String,
        at: u64,
    },
}
impl FwdCmd {
    pub fn id(&self) -> u64 {
        match self {
            FwdCmd::Request { id, .. }
            | FwdCmd::Answer { id, .. }
            | FwdCmd::Stop { id, .. }
            | FwdCmd::MicStop { id, .. } => *id,
        }
    }
    /// Questions of the microphone have ids `m1`, `m2`, ...; those (and `MicStop`) belong to the microphone relay, everything else to the forwarder.
    pub fn is_mic(&self) -> bool {
        match self {
            FwdCmd::Answer { ask, .. } => ask.starts_with('m'),
            FwdCmd::MicStop { .. } => true,
            _ => false,
        }
    }
}
pub const MAX_CMDS: usize = 64;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct State {
    #[serde(default)]
    pub schema_version: u32,
    #[serde(default)]
    pub known: BTreeMap<String, Known>,
    #[serde(default)]
    pub pending: BTreeMap<String, Pending>,
    #[serde(default)]
    pub grants: BTreeMap<String, Grant>,
    /// the owner's explicit audio choice per domain id; a domain without an entry gets the default of its label (see audio::default_rule)
    #[serde(default)]
    pub audio: BTreeMap<String, AudioRule>,
    #[serde(default)]
    pub next_id: u64,
    /// the owner's forwarding wishes not yet taken by the daemon
    #[serde(default)]
    pub cmds: Vec<FwdCmd>,
}

impl Default for State {
    fn default() -> Self {
        State {
            schema_version: SCHEMA_VERSION,
            known: BTreeMap::new(),
            pending: BTreeMap::new(),
            grants: BTreeMap::new(),
            audio: BTreeMap::new(),
            next_id: 1,
            cmds: vec![],
        }
    }
}

impl State {
    pub fn parse(bytes: &[u8]) -> Result<State, String> {
        let v: serde_json::Value = serde_json::from_slice(bytes).map_err(|e| e.to_string())?;
        let ver = v
            .get("schema_version")
            .and_then(|x| x.as_u64())
            .unwrap_or(0);
        if ver > SCHEMA_VERSION as u64 {
            return Err(format!(
                "state file has schema_version {ver}, this version knows {SCHEMA_VERSION}: not touching it (update the package)"
            ));
        }
        // version 0 (no field) never shipped; treat a missing field as the first format
        let mut s: State = serde_json::from_value(v).map_err(|e| e.to_string())?;
        s.schema_version = SCHEMA_VERSION;
        Ok(s)
    }
}

#[derive(Debug, Clone)]
pub struct Store {
    pub dir: PathBuf,
}

/// Held while a writer works; released on drop.
pub struct Lock(std::fs::File);
impl Drop for Lock {
    fn drop(&mut self) {
        use std::os::fd::AsRawFd;
        // SAFETY: unlocking a descriptor we own
        unsafe { libc::flock(self.0.as_raw_fd(), libc::LOCK_UN) };
    }
}

impl Store {
    pub fn system() -> Store {
        Store { dir: DIR.into() }
    }
    pub fn at(dir: &Path) -> Store {
        Store { dir: dir.into() }
    }
    fn state_path(&self) -> PathBuf {
        self.dir.join("state.json")
    }
    pub fn audit_path(&self) -> PathBuf {
        self.dir.join("audit.jsonl")
    }
    pub fn lock(&self) -> std::io::Result<Lock> {
        use std::os::fd::AsRawFd;
        std::fs::create_dir_all(&self.dir)?;
        let f = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(self.dir.join("lock"))?;
        // SAFETY: blocking exclusive lock on a descriptor we own
        if unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX) } != 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(Lock(f))
    }
    /// A missing file is a fresh state; a file that does not parse (or is from a newer version) is an ERROR, never silently "no decisions".
    pub fn load(&self) -> Result<State, String> {
        match std::fs::read(self.state_path()) {
            Ok(b) if b.len() <= 4 << 20 => State::parse(&b),
            Ok(_) => Err("state file too large".into()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(State::default()),
            Err(e) => Err(format!("{}: {e}", self.state_path().display())),
        }
    }
    pub fn save(&self, s: &State) -> Result<(), String> {
        std::fs::create_dir_all(&self.dir).map_err(|e| e.to_string())?;
        let data = serde_json::to_vec_pretty(s).map_err(|e| e.to_string())?;
        // a temporary file of its own (two savers never share one), fsync, rename
        horcrux_private_tmp::write_atomic(&self.state_path(), &data, Some(0o644))
            .map_err(|e| e.to_string())
    }
    /// Load, change, save under the lock.
    pub fn update<T>(&self, f: impl FnOnce(&mut State) -> Result<T, String>) -> Result<T, String> {
        let _l = self.lock().map_err(|e| e.to_string())?;
        let mut s = self.load()?;
        let r = f(&mut s)?;
        self.save(&s)?;
        Ok(r)
    }
    /// One JSON line per decision. The file is append-only and capped (rotated once at 4 MiB).
    pub fn audit(&self, who: &str, what: &str, detail: serde_json::Value) {
        let _ = std::fs::create_dir_all(&self.dir);
        let p = self.audit_path();
        if std::fs::metadata(&p)
            .map(|m| m.len() > 4 << 20)
            .unwrap_or(false)
        {
            let _ = std::fs::rename(&p, self.dir.join("audit.jsonl.1"));
        }
        let at = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&p)
        {
            let _ = writeln!(
                f,
                "{}",
                serde_json::json!({"at": at, "who": who, "what": what, "detail": detail})
            );
        }
    }
}

/// Which classes a device presents, for display (kept here so the API/CLI need no engine)
pub fn class_names(c: &BTreeSet<Class>) -> Vec<&'static str> {
    c.iter().map(|x| x.as_str()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_missing_file_is_a_fresh_state_and_a_broken_one_is_an_error() {
        let d = tempfile::tempdir().unwrap();
        let s = Store::at(d.path());
        assert_eq!(s.load().unwrap(), State::default());
        std::fs::write(d.path().join("state.json"), b"{nope").unwrap();
        assert!(s.load().is_err());
    }
    #[test]
    fn a_newer_schema_is_refused_not_half_read() {
        let e = State::parse(br#"{"schema_version": 99}"#).unwrap_err();
        assert!(e.contains("99"), "{e}");
    }
    #[test]
    fn an_old_file_without_a_version_still_loads() {
        let s = State::parse(br#"{"known": {}}"#).unwrap();
        assert_eq!(s.schema_version, SCHEMA_VERSION);
    }
    #[test]
    fn update_is_atomic_and_persists() {
        let d = tempfile::tempdir().unwrap();
        let s = Store::at(d.path());
        s.update(|st| {
            st.next_id = 7;
            Ok(())
        })
        .unwrap();
        assert_eq!(s.load().unwrap().next_id, 7);
        // a failing closure saves nothing
        let r: Result<(), String> = s.update(|st| {
            st.next_id = 99;
            Err("no".into())
        });
        assert!(r.is_err());
        assert_eq!(s.load().unwrap().next_id, 7);
    }
    #[test]
    fn audit_lines_are_json_and_append_only() {
        let d = tempfile::tempdir().unwrap();
        let s = Store::at(d.path());
        s.audit("cli", "approve", serde_json::json!({"key": "a"}));
        s.audit("cli", "deny", serde_json::json!({"key": "b"}));
        let t = std::fs::read_to_string(s.audit_path()).unwrap();
        assert_eq!(t.lines().count(), 2);
        for l in t.lines() {
            let v: serde_json::Value = serde_json::from_str(l).unwrap();
            assert!(v["who"] == "cli");
        }
    }
}
