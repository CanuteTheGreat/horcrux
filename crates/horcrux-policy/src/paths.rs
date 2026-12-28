//! Where things live, and the two files the other lanes write for us.
use crate::model::*;
use serde::Deserialize;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone)]
pub struct Paths {
    pub policy_file: PathBuf,
    pub state: PathBuf,
    pub audit: PathBuf,
    pub run: PathBuf,
}

impl Paths {
    /// `root` is `/` on a real host; tests and CI evidence use a synthetic root.
    pub fn under(root: &Path) -> Paths {
        let j = |p: &str| root.join(p.trim_start_matches('/'));
        Paths {
            policy_file: j("/etc/horcrux/occlumency/policy.toml"),
            state: j("/var/lib/horcrux/occlumency/policy"),
            audit: j("/var/log/horcrux/occlumency-policy.audit.jsonl"),
            run: j("/run/horcrux/occlumency"),
        }
    }
    pub fn netvm_json(&self) -> PathBuf {
        self.run.join("netvm.json")
    }
}

#[derive(Deserialize)]
struct NetVmFile {
    cid: u32,
    ports: Vec<NetVmPort>,
}
#[derive(Deserialize)]
struct NetVmPort {
    ifname: String,
    mac: String,
    bridge: String,
}

/// The network VM as a pseudo-domain, from `netvm.json` (written by the net VM lane while its VM is up). Absent = `None`.
/// A file that does not parse is an error (never silently "no net VM"; the caller keeps the old rules).
///
/// There is NO file for the other domains: their list is built from the domains component's own records
/// (`horcrux_core::occ_domains`), the one source, for the API, the CLI and the start gate alike.
pub fn load_netvm(p: &Paths) -> Result<Option<DomainView>, String> {
    match std::fs::read(p.netvm_json()) {
        Ok(b) if b.len() <= 1 << 20 => {
            let n: NetVmFile = serde_json::from_slice(&b)
                .map_err(|e| format!("{}: {e}", p.netvm_json().display()))?;
            Ok(Some(DomainView {
                id: NET.into(),
                label: "net".into(),
                taps: n
                    .ports
                    .into_iter()
                    .map(|x| TapView {
                        ifname: x.ifname,
                        mac: x.mac,
                        ipv4: None,
                        bridge: x.bridge,
                    })
                    .collect(),
                vsock_cid: Some(n.cid),
                is_netvm: true,
                vm_id: None,
            }))
        }
        Ok(_) => Err(format!("{} is too large", p.netvm_json().display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("{}: {e}", p.netvm_json().display())),
    }
}

/// `domains` (from the domains component) plus the net VM when it is up.
pub fn with_netvm(p: &Paths, mut domains: Vec<DomainView>) -> Result<Vec<DomainView>, String> {
    domains.retain(|d| !d.is_netvm && d.id != NET);
    domains.extend(load_netvm(p)?);
    Ok(domains)
}
