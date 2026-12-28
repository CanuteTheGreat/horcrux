//! `/etc/horcrux/occlumency/netvm.toml`. Absent file or `enabled = false`: the crate does nothing.

use crate::zones::valid_zone;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

pub const CONFIG_PATH: &str = "/etc/horcrux/occlumency/netvm.toml";
/// Fixed vsock CID of the net VM (domains get 1000 and up).
pub const NETVM_CID: u32 = 10;
pub const VSOCK_PORT_UPDATE: u32 = 4040;
pub const VSOCK_PORT_STATUS: u32 = 4041;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Restart {
    /// more crashes than this in one hour: stop restarting and stay down (fail closed) until an operator restarts it
    #[serde(default = "d_max")]
    pub max_per_hour: u32,
    #[serde(default = "d_backoff")]
    pub backoff_secs: Vec<u64>,
}
fn d_max() -> u32 {
    6
}
fn d_backoff() -> Vec<u64> {
    vec![1, 2, 5, 15, 30]
}
impl Default for Restart {
    fn default() -> Self {
        Restart {
            max_per_hour: d_max(),
            backoff_secs: d_backoff(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Netvm {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default = "d_id")]
    pub vm_id: String,
    /// PCI addresses of the uplink NIC(s): they must already be claimed by vfio-pci (M1 devices.list)
    #[serde(default)]
    pub nics: Vec<String>,
    #[serde(default = "d_zones")]
    pub zones: Vec<String>,
    /// A zone (one of `zones`) that is the way INTO the host: the host's own address lives on its bridge (10.99.<n>.2, n = the zone's position),
    /// the net VM forwards the uplink's tcp 22 and 8006 to it, and the host answers only those two ports and ping there. Set by the
    /// migration when it moves the network card (the owner's new path to the machine); empty on a host that keeps its own network.
    #[serde(default)]
    pub admin_zone: Option<String>,
    #[serde(default = "d_mem")]
    pub mem_mb: u32,
    #[serde(default = "d_cpus")]
    pub cpus: u32,
    /// immutable kernel + initramfs of the net VM: it has no disk, nothing persists, a restart is a fresh machine
    #[serde(default = "d_kernel")]
    pub kernel: PathBuf,
    #[serde(default = "d_initrd")]
    pub initrd: PathBuf,
    /// extra kernel command line of the guest (no `init=`, `root=` or `console=` allowed: refused by `validate`)
    #[serde(default)]
    pub append: String,
    /// where the net VM image comes from: `files` = the `kernel`/`initrd` paths above as they are (lab, hand-made); `package` = the image the
    /// `sys-apps/horcrux-netvm-image` package installs in `image_dir`, which the HOST verifies (signature, hashes, age) before it boots
    #[serde(default)]
    pub image_source: ImageSource,
    #[serde(default = "d_image_dir")]
    pub image_dir: PathBuf,
    /// the host's own copy of the verified images (active + previous)
    #[serde(default = "d_image_store")]
    pub image_store: PathBuf,
    /// `true` lets the net VM start as root without the seccomp sandbox when the unprivileged launch is impossible. Default false: fail closed.
    #[serde(default)]
    pub allow_unisolated: bool,
    #[serde(default)]
    pub restart: Restart,
    /// seconds the guest may stay silent on vsock 4041 before it counts as hung and is killed (then restarted by the policy)
    #[serde(default = "d_hang")]
    pub hang_secs: u64,
    /// seconds a freshly started guest has to answer for the FIRST time (kernel, DHCP on the uplink, firewall); only after that `hang_secs` applies
    #[serde(default = "d_boot")]
    pub boot_secs: u64,
}
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum ImageSource {
    #[default]
    Files,
    Package,
}
fn d_image_dir() -> PathBuf {
    "/usr/share/horcrux/netvm".into()
}
fn d_image_store() -> PathBuf {
    "/var/lib/horcrux/occlumency/netvm/images".into()
}
fn d_id() -> String {
    "hx-netvm".into()
}
fn d_zones() -> Vec<String> {
    vec!["work".into(), "personal".into(), "untrusted".into()]
}
fn d_mem() -> u32 {
    512
}
fn d_cpus() -> u32 {
    1
}
fn d_kernel() -> PathBuf {
    "/var/lib/horcrux/occlumency/netvm/vmlinuz".into()
}
fn d_initrd() -> PathBuf {
    "/var/lib/horcrux/occlumency/netvm/initrd.img".into()
}
fn d_boot() -> u64 {
    120
}
fn d_hang() -> u64 {
    45
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct UpdateProxy {
    #[serde(default)]
    pub enabled: bool,
    /// what the net VM fetches; the host never connects to it
    #[serde(default = "d_up")]
    pub upstream: String,
    #[serde(default = "d_key")]
    pub trust_key: PathBuf,
    #[serde(default = "d_spool")]
    pub spool: PathBuf,
    #[serde(default = "d_chan")]
    pub channel: String,
    #[serde(default = "d_maxb")]
    pub max_bundle_bytes: u64,
    #[serde(default = "d_maxf")]
    pub max_files: usize,
    /// verified bundles kept (oldest removed)
    #[serde(default = "d_keep")]
    pub keep: usize,
}
fn d_up() -> String {
    "https://binhost.horcrux.errant.solutions".into()
}
fn d_key() -> PathBuf {
    "/usr/share/horcrux/keys/release-signing.asc".into()
}
fn d_spool() -> PathBuf {
    "/var/spool/horcrux-update".into()
}
fn d_chan() -> String {
    "binpkg".into()
}
fn d_maxb() -> u64 {
    4 << 30
}
fn d_maxf() -> usize {
    5000
}
fn d_keep() -> usize {
    2
}
impl Default for UpdateProxy {
    fn default() -> Self {
        UpdateProxy {
            enabled: false,
            upstream: d_up(),
            trust_key: d_key(),
            spool: d_spool(),
            channel: d_chan(),
            max_bundle_bytes: d_maxb(),
            max_files: d_maxf(),
            keep: d_keep(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(deny_unknown_fields)]
pub struct Config {
    #[serde(default = "default_netvm")]
    pub netvm: Netvm,
    #[serde(default)]
    pub update_proxy: UpdateProxy,
}
fn default_netvm() -> Netvm {
    toml::from_str("").expect("defaults")
}
impl Default for Netvm {
    fn default() -> Self {
        default_netvm()
    }
}

impl Config {
    pub fn parse(text: &str) -> Result<Config, String> {
        let c: Config = toml::from_str(text).map_err(|e| e.to_string())?;
        c.validate()?;
        Ok(c)
    }

    /// `Ok(None)` when the file is absent (the role has no net VM): not an error.
    pub fn load(path: &str) -> Result<Option<Config>, String> {
        match std::fs::read_to_string(path) {
            Ok(t) => Config::parse(&t).map(Some),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(format!("{path}: {e}")),
        }
    }

    pub fn validate(&self) -> Result<(), String> {
        let n = &self.netvm;
        if !(n.vm_id.len() <= 24
            && !n.vm_id.is_empty()
            && n.vm_id
                .bytes()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-'))
        {
            return Err(format!(
                "netvm.vm_id {:?} must be [a-z0-9-]{{1,24}}",
                n.vm_id
            ));
        }
        if n.zones.is_empty() || n.zones.len() > 32 {
            return Err("netvm.zones needs 1 to 32 zones".into());
        }
        let mut seen = std::collections::BTreeSet::new();
        for z in &n.zones {
            if !valid_zone(z) {
                return Err(format!(
                    "zone {z:?} is not valid (^[a-z][a-z0-9-]{{0,10}}$, not \"none\")"
                ));
            }
            if !seen.insert(z) {
                return Err(format!("zone {z:?} listed twice"));
            }
        }
        if let Some(a) = &n.admin_zone {
            if !n.zones.contains(a) {
                return Err(format!("netvm.admin_zone {a:?} must be one of netvm.zones"));
            }
        }
        // the netvm has one virtio NIC per zone plus the uplinks: PCI slots are limited
        if n.nics.len() > 4 {
            return Err("netvm.nics: at most 4 uplink cards".into());
        }
        for a in &n.nics {
            if !is_pci_addr(a) {
                return Err(format!(
                    "netvm.nics: {a:?} is not a PCI address (0000:00:00.0)"
                ));
            }
        }
        if !(128..=8192).contains(&n.mem_mb) {
            return Err("netvm.mem_mb must be 128..8192".into());
        }
        if !(1..=8).contains(&n.cpus) {
            return Err("netvm.cpus must be 1..8".into());
        }
        for bad in ["init=", "root=", "console=", "rdinit="] {
            if n.append.split_whitespace().any(|w| w.starts_with(bad)) {
                return Err(format!("netvm.append may not set {bad}"));
            }
        }
        if n.append.contains(',') || n.append.contains('\n') {
            return Err(
                "netvm.append may not contain commas or newlines (QEMU option syntax)".into(),
            );
        }
        if n.restart.max_per_hour == 0 || n.restart.backoff_secs.is_empty() {
            return Err("netvm.restart needs max_per_hour >= 1 and a backoff list".into());
        }
        let up = &self.update_proxy;
        if !up.upstream.starts_with("https://") {
            return Err("update_proxy.upstream must be https://".into());
        }
        if self.update_proxy.keep == 0 {
            return Err("update_proxy.keep must be >= 1".into());
        }
        Ok(())
    }
}

pub fn is_pci_addr(a: &str) -> bool {
    let b = a.as_bytes();
    // dddd:bb:ss.f
    b.len() == 12
        && b[4] == b':'
        && b[7] == b':'
        && b[10] == b'.'
        && b.iter()
            .enumerate()
            .all(|(i, c)| matches!(i, 4 | 7 | 10) || c.is_ascii_hexdigit())
        && (b'0'..=b'7').contains(&b[11])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_admin_zone_must_be_one_of_the_zones() {
        assert!(
            Config::parse("[netvm]\nzones=[\"admin\",\"work\"]\nadmin_zone=\"admin\"\n").is_ok()
        );
        assert!(Config::parse("[netvm]\nzones=[\"work\"]\nadmin_zone=\"admin\"\n").is_err());
        assert_eq!(Config::parse("").unwrap().netvm.admin_zone, None);
    }

    #[test]
    fn defaults_are_a_disabled_netvm() {
        let c = Config::parse("").unwrap();
        assert!(!c.netvm.enabled && !c.update_proxy.enabled);
        assert_eq!(c.netvm.zones, ["work", "personal", "untrusted"]);
        assert!(!c.netvm.allow_unisolated, "fail closed by default");
    }

    #[test]
    fn unknown_keys_and_bad_values_are_refused() {
        assert!(Config::parse("[netvm]\nbogus = 1").is_err());
        assert!(Config::parse("[netvm]\nzones = [\"none\"]").is_err());
        assert!(Config::parse("[netvm]\nzones = [\"a\",\"a\"]").is_err());
        assert!(Config::parse("[netvm]\nnics = [\"eth0\"]").is_err());
        assert!(Config::parse("[netvm]\nappend = \"init=/bin/sh\"").is_err());
        assert!(Config::parse("[netvm]\nappend = \"quiet,id=x\"").is_err());
        assert!(Config::parse("[update_proxy]\nupstream = \"http://x\"").is_err());
        // the lab-only plain-http switch is gone: the key is an unknown key now
        assert!(Config::parse(
            "[update_proxy]
upstream = \"https://x\"
lab_allow_plain_http = true"
        )
        .is_err());
        assert!(Config::parse("[update_proxy]\nupstream = \"ftp://x\"").is_err());
        assert!(Config::parse("[netvm]\nnics = [\"0000:00:03.0\"]\nzones=[\"work\"]").is_ok());
    }

    #[test]
    fn pci_addresses() {
        assert!(is_pci_addr("0000:ad:00.0"));
        assert!(!is_pci_addr("0000:ad:00.8"));
        assert!(!is_pci_addr("ad:00.0"));
        assert!(!is_pci_addr("0000:ad:00.0,x"));
    }

    #[test]
    fn a_missing_file_is_not_an_error() {
        assert_eq!(Config::load("/nonexistent/netvm.toml").unwrap(), None);
    }
}
