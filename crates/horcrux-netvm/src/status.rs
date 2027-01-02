//! What the supervisor publishes: `/run/horcrux/occlumency/netvm-status.json` (API, CLI, UI read it) and
//! `/run/horcrux/occlumency/netvm.json` (policy lane's request: present only while the net VM is up).

use serde::{Deserialize, Serialize};
use std::path::Path;

pub const RUN_DIR: &str = "/run/horcrux/occlumency";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "state", rename_all = "kebab-case")]
pub enum State {
    /// no netvm.toml or enabled = false
    Disabled,
    Starting,
    Up,
    /// QEMU runs but the guest stopped answering on vsock 4041
    Hung {
        since: u64,
    },
    /// exited; the restart policy decides
    Backoff {
        until: u64,
        reason: String,
    },
    /// too many crashes in an hour: stays down, domains stay without uplink (fail closed) until `horcrux netvm restart`
    Failed {
        reason: String,
    },
    Stopped,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Port {
    pub ifname: String,
    pub mac: String,
    pub bridge: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Status {
    #[serde(flatten)]
    pub state: State,
    pub since: u64,
    pub restarts_last_hour: u32,
    pub total_restarts: u32,
    pub last_crash: Option<Crash>,
    pub zones: Vec<String>,
    pub isolated: Option<bool>,
    pub qemu_pid: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Crash {
    pub at: u64,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct NetvmJson {
    pub cid: u32,
    pub ports: Vec<Port>,
}

/// Atomic write (temp + rename in the same directory), 0644: nothing secret in here.
pub fn write_atomic(path: &Path, data: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::PermissionsExt;
    let dir = path.parent().unwrap_or(Path::new("."));
    std::fs::create_dir_all(dir)?;
    let tmp = dir.join(format!(
        ".{}.tmp{}",
        path.file_name().unwrap().to_string_lossy(),
        std::process::id()
    ));
    {
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(data)?;
        f.sync_all()?;
    }
    std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o644))?;
    std::fs::rename(&tmp, path)?;
    // the rename itself must be on the disk too
    if let Ok(d) = std::fs::File::open(dir) {
        let _ = d.sync_all();
    }
    Ok(())
}

pub fn publish_status(dir: &Path, s: &Status) -> std::io::Result<()> {
    write_atomic(
        &dir.join("netvm-status.json"),
        serde_json::to_string_pretty(s).unwrap().as_bytes(),
    )
}

pub fn publish_up(dir: &Path, n: &NetvmJson) -> std::io::Result<()> {
    write_atomic(
        &dir.join("netvm.json"),
        serde_json::to_string(n).unwrap().as_bytes(),
    )
}

/// Remove `netvm.json` (the net VM is down). Idempotent.
pub fn retract_up(dir: &Path) {
    let _ = std::fs::remove_file(dir.join("netvm.json"));
}

pub fn read_status(dir: &Path) -> Option<Status> {
    serde_json::from_str(&std::fs::read_to_string(dir.join("netvm-status.json")).ok()?).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn netvm_json_has_exactly_the_shape_the_policy_lane_reads() {
        let d = tempfile::tempdir().unwrap();
        let n = NetvmJson {
            cid: 10,
            ports: vec![Port {
                ifname: "hxn-work".into(),
                mac: "52:54:00:48:58:01".into(),
                bridge: "hxz-work".into(),
            }],
        };
        publish_up(d.path(), &n).unwrap();
        let v: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(d.path().join("netvm.json")).unwrap())
                .unwrap();
        assert_eq!(
            v,
            serde_json::json!({"cid":10,"ports":[{"ifname":"hxn-work","mac":"52:54:00:48:58:01","bridge":"hxz-work"}]})
        );
        retract_up(d.path());
        assert!(!d.path().join("netvm.json").exists());
        retract_up(d.path());
    }

    #[test]
    fn status_round_trips() {
        let d = tempfile::tempdir().unwrap();
        let s = Status {
            state: State::Backoff {
                until: 9,
                reason: "exit 1".into(),
            },
            since: 1,
            restarts_last_hour: 2,
            total_restarts: 3,
            last_crash: Some(Crash {
                at: 5,
                reason: "exit 1".into(),
            }),
            zones: vec!["work".into()],
            isolated: Some(true),
            qemu_pid: None,
        };
        publish_status(d.path(), &s).unwrap();
        assert_eq!(read_status(d.path()).unwrap(), s);
    }
}
