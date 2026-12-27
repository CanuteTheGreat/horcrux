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
    pub fn domains_json(&self) -> PathBuf {
        self.run.join("domains.json")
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

/// The domain list: `domains.json` (written by the domains side) plus the net VM from `netvm.json`, when it is up.
/// A missing file is an empty list (nothing to enforce); a file that does not parse is an error (never silently "no domains").
pub fn load_domains(p: &Paths) -> Result<Vec<DomainView>, String> {
    let mut v: Vec<DomainView> = match std::fs::read(p.domains_json()) {
        Ok(b) if b.len() <= 4 << 20 => serde_json::from_slice(&b)
            .map_err(|e| format!("{}: {e}", p.domains_json().display()))?,
        Ok(_) => return Err(format!("{} is too large", p.domains_json().display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => vec![],
        Err(e) => return Err(format!("{}: {e}", p.domains_json().display())),
    };
    v.retain(|d| !d.is_netvm && d.id != NET);
    match std::fs::read(p.netvm_json()) {
        Ok(b) => {
            let n: NetVmFile = serde_json::from_slice(&b)
                .map_err(|e| format!("{}: {e}", p.netvm_json().display()))?;
            v.push(DomainView {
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
            });
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(format!("{}: {e}", p.netvm_json().display())),
    }
    Ok(v)
}
