//! The stored state of the sealed unlock. Versioned. It lives in `/var/lib/horcrux/m7/measured`, deliberately NOT under `/var/lib/horcrux/migrate`: the
//! migrate lane mounts a dataset of its own there at `migrate start`, and ZFS will not mount over a directory that already holds files. A boot-environment
//! rollback can bring back an older sealed generation of the SAME vault key; that is safe (it still unseals, or the recovery key opens the vault).
use crate::{err, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

pub const SCHEMA: u32 = 2;
pub const DEFAULT_DIR: &str = "/var/lib/horcrux/m7/measured";

pub fn dir() -> PathBuf {
    PathBuf::from(std::env::var("HORCRUX_MEASURED_DIR").unwrap_or_else(|_| DEFAULT_DIR.into()))
}

/// What attestation compares against: taken at enrolment and whenever the owner accepts a changed boot chain.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Golden {
    pub taken_at: i64,
    /// the attestation key's public point (65 bytes, hex): pinned here, trust on first use (an owner-seed key is not EK-certified)
    pub ak_pub: String,
    pub pcrs: BTreeMap<String, String>,
}

/// A short-lived second sealed copy of the vault key, sealed to the PCR 7 value PREDICTED for the next boot (boot files changed on disk, not yet booted).
/// It is used only if the normal copy does not unseal, and everything here is removed after the first good unlock (src/predict.rs).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct NextBoot {
    pub label: String,
    pub pcr7: String,
    /// directory under `blobs/`
    pub dir: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct State {
    pub schema_version: u32,
    pub enabled: bool,
    /// "vault": an encrypted ZFS dataset created by `seal enable`
    pub mode: String,
    pub dataset: String,
    pub mountpoint: String,
    /// `sha256:7`
    pub pcr: String,
    pub secureboot_bound: bool,
    pub weak_reason: String,
    pub sealed_at: i64,
    pub resealed_at: i64,
    pub reseals: u32,
    /// which `blobs/<n>/` directory holds the current sealed key; flipped by the atomic state write, so a power cut never leaves a mismatched pair
    #[serde(default = "one")]
    pub generation: u32,
    /// true between sealing and the dataset being created and proven: `seal enable` is resumable
    #[serde(default)]
    pub pending: bool,
    pub golden: Option<Golden>,
    /// prepared copies for the next boot (empty almost always)
    #[serde(default)]
    pub next_boot: Vec<NextBoot>,
    /// fingerprint of the boot files the copies were prepared for
    #[serde(default)]
    pub next_boot_for: String,
}

fn one() -> u32 {
    1
}

impl State {
    pub fn blob_dir(&self, d: &Path) -> PathBuf {
        d.join("blobs").join(self.generation.to_string())
    }
}

fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

pub fn unix_now() -> i64 {
    now()
}

/// Read and migrate (v1 -> v2) in memory; a newer schema than this build knows is refused, never guessed at.
pub fn load(d: &Path) -> Result<Option<State>> {
    let p = d.join("state.json");
    let txt = match std::fs::read_to_string(&p) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    let mut v: serde_json::Value = serde_json::from_str(&txt)?;
    let ver = v
        .get("schema_version")
        .and_then(|x| x.as_u64())
        .unwrap_or(0) as u32;
    if ver > SCHEMA {
        return err(format!("{} has schema_version {ver}, newer than this build understands ({SCHEMA}): update the package instead of editing the file", p.display()));
    }
    if ver == 0 {
        return err(format!("{} has no schema_version", p.display()));
    }
    if ver == 1 {
        // v1 (first M7 builds) had `pcrs` as a list and no golden/reseal counters
        let o = v.as_object_mut().unwrap();
        if let Some(l) = o.remove("pcrs").and_then(|x| x.as_array().cloned()) {
            let n: Vec<String> = l
                .iter()
                .filter_map(|x| x.as_u64())
                .map(|x| x.to_string())
                .collect();
            o.insert("pcr".into(), format!("sha256:{}", n.join(",")).into());
        }
        o.insert("schema_version".into(), SCHEMA.into());
    }
    Ok(Some(serde_json::from_value(v)?))
}

pub fn save(d: &Path, s: &State) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::create_dir_all(d)?;
    std::fs::set_permissions(d, std::fs::Permissions::from_mode(0o700))?;
    let mut s = s.clone();
    s.schema_version = SCHEMA;
    write_atomic(
        &d.join("state.json"),
        serde_json::to_string_pretty(&s)?.as_bytes(),
        0o600,
    )
}

pub fn write_atomic(p: &Path, data: &[u8], mode: u32) -> Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let tmp = p.with_extension("tmp");
    {
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(mode)
            .open(&tmp)?;
        f.write_all(data)?;
        f.sync_all()?;
    }
    std::fs::rename(&tmp, p)?;
    if let Some(parent) = p.parent() {
        if let Ok(dir) = std::fs::File::open(parent) {
            let _ = dir.sync_all();
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_and_version() {
        let t = tempfile::tempdir().unwrap();
        assert!(load(t.path()).unwrap().is_none());
        let s = State {
            enabled: true,
            mode: "vault".into(),
            dataset: "rpool/v".into(),
            pcr: "sha256:7".into(),
            ..Default::default()
        };
        save(t.path(), &s).unwrap();
        let l = load(t.path()).unwrap().unwrap();
        assert_eq!(l.schema_version, SCHEMA);
        assert_eq!(l.dataset, "rpool/v");
        let raw = std::fs::read_to_string(t.path().join("state.json")).unwrap();
        assert!(raw.contains("\"schema_version\": 2"));
    }

    #[test]
    fn v1_is_migrated_and_future_refused() {
        let t = tempfile::tempdir().unwrap();
        std::fs::write(t.path().join("state.json"), r#"{"schema_version":1,"enabled":true,"mode":"vault","dataset":"rpool/v","mountpoint":"/v","pcrs":[7,11],"secureboot_bound":true,"weak_reason":"","sealed_at":5,"resealed_at":0,"reseals":0}"#).unwrap();
        let l = load(t.path()).unwrap().unwrap();
        assert_eq!(l.pcr, "sha256:7,11");
        assert_eq!(l.schema_version, SCHEMA);
        std::fs::write(t.path().join("state.json"), r#"{"schema_version":99}"#).unwrap();
        assert!(load(t.path())
            .unwrap_err()
            .to_string()
            .contains("newer than this build"));
        std::fs::write(t.path().join("state.json"), r#"{"enabled":true}"#).unwrap();
        assert!(load(t.path()).is_err());
    }

    #[test]
    fn state_file_is_private() {
        use std::os::unix::fs::PermissionsExt;
        let t = tempfile::tempdir().unwrap();
        save(t.path(), &State::default()).unwrap();
        assert_eq!(
            std::fs::metadata(t.path().join("state.json"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
        assert_eq!(
            std::fs::metadata(t.path()).unwrap().permissions().mode() & 0o777,
            0o700
        );
    }
}
