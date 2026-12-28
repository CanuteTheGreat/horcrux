//! The record of a migration: what every guest was, what the owner chose, what the way back needs.
//! `/var/lib/horcrux/migrate/manifest.json` on its own (shared, non-boot-environment) dataset; versioned; written atomically.

use super::inventory::{GuestKind, Inventory};
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const SCHEMA: u32 = 1;
pub const SHARED_DIR: &str = "/var/lib/horcrux/migrate";
pub const MANIFEST: &str = "/var/lib/horcrux/migrate/manifest.json";
pub const RESTORE_DIR: &str = "/var/lib/horcrux/migrate/restore";

/// Class defaults, the same table as the domains lane (docs: occlumency-shared/domains.md). Never trusted by default.
pub fn class_defaults(class: &str) -> Option<(&'static str, &'static str, &'static str)> {
    // (trust colour, label text, zone)
    match class {
        "work" => Some(("blue", "WORK", "work")),
        "personal" => Some(("green", "PERSONAL", "personal")),
        "vault" => Some(("black", "VAULT", "none")),
        "untrusted" => Some(("red", "UNTRUSTED", "untrusted")),
        _ => None,
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Choice {
    pub guest: String,
    pub class: String,
    pub trust: String,
    pub text: String,
    pub zone: String,
    /// Stays an ordinary server workload: not adopted.
    pub keep_server: bool,
}

/// `--label name=class` (repeatable) and `--keep-server name`. A guest with no choice gets `untrusted`.
/// A trusted class is only ever the owner's explicit word. Unknown guests and classes are refused.
pub fn choices(inv: &Inventory, labels: &[String], keep: &[String]) -> Result<Vec<Choice>, String> {
    let find = |w: &str| {
        inv.guests
            .iter()
            .find(|g| g.name == w || g.id == w)
            .map(|g| g.id.clone())
            .ok_or_else(|| format!("no guest \"{w}\" on this machine"))
    };
    let mut chosen: Vec<(String, String)> = vec![];
    for l in labels {
        let (n, c) = l
            .split_once('=')
            .ok_or_else(|| format!("--label wants guest=class, got \"{l}\""))?;
        if class_defaults(c).is_none() {
            return Err(format!(
                "\"{c}\" is not a class for an adopted guest (work, personal, vault, untrusted)"
            ));
        }
        chosen.push((find(n)?, c.to_string()));
    }
    let mut keeps = vec![];
    for k in keep {
        keeps.push(find(k)?);
    }
    let mut v = vec![];
    for g in &inv.guests {
        let keep_server = keeps.contains(&g.id) || g.kind == GuestKind::Container;
        let class = chosen
            .iter()
            .rev()
            .find(|(i, _)| *i == g.id)
            .map(|(_, c)| c.as_str())
            .unwrap_or("untrusted");
        if keep_server && chosen.iter().any(|(i, _)| *i == g.id) {
            return Err(format!(
                "\"{}\" is kept as a server workload: it cannot also get a label",
                g.name
            ));
        }
        let (trust, text, zone) = class_defaults(class).unwrap();
        v.push(Choice {
            guest: g.id.clone(),
            class: class.into(),
            trust: trust.into(),
            text: text.into(),
            zone: zone.into(),
            keep_server,
        });
    }
    Ok(v)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MGuest {
    pub id: String,
    pub name: String,
    pub becomes: String,
    pub class: String,
    pub trust: String,
    pub text: String,
    pub zone: String,
    #[serde(default)]
    pub adopted: bool,
    /// Id of the Domain record, once the domain code made one.
    #[serde(default)]
    pub domain_id: Option<String>,
    /// `hardware.nets` exactly as it was, for the way back.
    pub orig_nets: Value,
    /// The tool rewrote this guest's NICs (cut-over); the way back puts `orig_nets` back.
    #[serde(default)]
    pub nics_moved: bool,
    /// `hardware.nets` as the tool wrote them at the cut-over (so a failed way back can put them back).
    #[serde(default)]
    pub moved_nets: Option<Value>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Counts {
    pub guests: u32,
    pub backup_jobs: u32,
    pub snapshot_schedules: u32,
    pub firewall_rules: u32,
    pub users: u32,
    /// sha256 over every guest row's identity, disks and memory/cpus (NICs excluded: they may be moved on purpose).
    pub guest_digest: String,
}

/// The network card this migration handed to the network VM and the owner confirmed from the new path (absent: the card is still the host's).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CardMove {
    pub nic: String,
    #[serde(default)]
    pub vlan: Option<u16>,
    pub kept_at: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Manifest {
    pub schema_version: u32,
    pub id: String,
    pub created: u64,
    pub updated: u64,
    pub host: String,
    /// prepared | adopted | back
    pub phase: String,
    /// Boot environment taken before anything changed (pinned).
    #[serde(default)]
    pub be_before: Option<String>,
    pub counts: Counts,
    pub guests: Vec<MGuest>,
    #[serde(default)]
    pub notes: Vec<String>,
    #[serde(default)]
    pub card: Option<CardMove>,
}

impl Counts {
    pub fn of(inv: &Inventory, digest: String) -> Counts {
        Counts {
            guests: inv.guests.len() as u32,
            backup_jobs: inv.backup_jobs,
            snapshot_schedules: inv.snapshot_schedules,
            firewall_rules: inv.firewall_rules,
            users: inv.users,
            guest_digest: digest,
        }
    }
}

pub fn load(p: &crate::probe::Probe) -> Option<Result<Manifest, String>> {
    let t = p.read(MANIFEST)?;
    Some(
        serde_json::from_str::<Manifest>(&t)
            .map_err(|e| format!("{MANIFEST}: {e}"))
            .and_then(|m| {
                if m.schema_version > SCHEMA {
                    Err(format!(
                        "{MANIFEST} has schema {} but this version reads {SCHEMA}: update first",
                        m.schema_version
                    ))
                } else {
                    Ok(m)
                }
            }),
    )
}

pub fn save(p: &crate::probe::Probe, m: &Manifest) -> Result<(), String> {
    let mut m = m.clone();
    m.updated = crate::state::now();
    crate::state::write_atomic(
        &p.path(MANIFEST),
        serde_json::to_string_pretty(&m).unwrap().as_bytes(),
    )
    .map_err(|e| format!("{MANIFEST}: {e}"))
}
