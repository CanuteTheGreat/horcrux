//! Host role files and status (design sections 2, 3 and 11): `/etc/horcrux/role.toml`, the claim list
//! `/etc/horcrux/occlumency/devices.toml` (+ `devices.list` for the initramfs hook), and the status the CLI and the UI card show.
//!
//! Everything resolves under a [`Probe`] root, so the same code runs on `/` and on a temp directory in tests.

use crate::preflight::{self, Check, DeviceClass, Options, Status};
use crate::probe::{PciDev, Probe};
use serde::{Deserialize, Serialize};

pub const ROLE_FILE: &str = "/etc/horcrux/role.toml";
pub const DEVICES_TOML: &str = "/etc/horcrux/occlumency/devices.toml";
pub const DEVICES_LIST: &str = "/etc/horcrux/occlumency/devices.list";
pub const BLOCKED_FILE: &str = "/etc/horcrux/occlumency/blocked";
pub const CMDLINE_FILE: &str = "/etc/horcrux/cmdline.d/90-occlumency.cmdline";
pub const DRACUT_CONF: &str = "/etc/dracut.conf.d/90-horcrux-vfio.conf";
pub const DRACUT_MODULE: &str = "/usr/lib/dracut/modules.d/90horcrux-vfio/module-setup.sh";
pub const STATE_DIR: &str = "/var/lib/horcrux/convert";
/// Kernel config fragment of the role: the single source is the overlay package that installs it.
pub const KCONFIG_FRAGMENT: &str =
    include_str!("../../../gentoo/sys-kernel/horcrux-occlumency-kconfig/files/occlumency.config");
/// Kernel command line of the strict profile (design section 2): IOMMU on and strict, no passthrough mode.
pub const STRICT_CMDLINE: &str =
    "intel_iommu=on amd_iommu=force_isolation iommu=force iommu.strict=1 iommu.passthrough=0";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    Server,
    Occlumency,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoleConfig {
    pub role: Role,
    /// Who wrote the file: `installer` (answer file or guided install) or `cli`.
    #[serde(default)]
    pub source: String,
    #[serde(default = "default_claim")]
    pub claim: Vec<DeviceClass>,
    /// PCI addresses that stay with the host (stated in the dry-run).
    #[serde(default)]
    pub host_owned: Vec<String>,
    /// A claimed NIC leaves the host without network. The net service VM (`horcrux netvm setup`) gives the domains their network again, never the host: the owner must say so.
    #[serde(default)]
    pub accept_network_loss: bool,
    /// `kernel.modules_disabled=1` after boot. Off by default: it is only safe once the service VMs the machine needs are up and tested on it.
    #[serde(default)]
    pub lock_modules: bool,
}

fn default_claim() -> Vec<DeviceClass> {
    vec![DeviceClass::Net, DeviceClass::Usb, DeviceClass::Audio]
}

impl RoleConfig {
    pub fn occlumency(source: &str) -> Self {
        RoleConfig {
            role: Role::Occlumency,
            source: source.into(),
            claim: default_claim(),
            host_owned: vec![],
            accept_network_loss: false,
            lock_modules: false,
        }
    }
    pub fn to_toml(&self) -> String {
        let mut s = String::from("# Horcrux host role (docs/OCCLUMENCY.md). `horcrux role status` shows what is in effect.\n");
        s += &toml::to_string(self).unwrap_or_default();
        s
    }
    /// Preflight options for this role. Without `accept_network_loss` the NIC class is not claimed.
    pub fn options(&self) -> Options {
        let claim: Vec<DeviceClass> = self
            .claim
            .iter()
            .copied()
            .filter(|c| *c != DeviceClass::Net || self.accept_network_loss)
            .collect();
        Options {
            claim,
            host_owned: self.host_owned.clone(),
            fragment: Some(KCONFIG_FRAGMENT.to_string()),
            ..Options::default()
        }
    }
}

pub fn load_config(p: &Probe) -> Option<Result<RoleConfig, String>> {
    let t = p.read(ROLE_FILE)?;
    Some(toml::from_str(&t).map_err(|e| format!("{ROLE_FILE}: {e}")))
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceEntry {
    pub addr: String,
    pub id: String,
    pub class: DeviceClass,
    pub group: Option<u32>,
    /// The service VM that will own it (M2 creates them); named now so the claim list is stable.
    pub service: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Devices {
    #[serde(default, rename = "device")]
    pub device: Vec<DeviceEntry>,
}

pub fn class_of(d: &PciDev, wanted: &[DeviceClass]) -> Option<DeviceClass> {
    wanted.iter().copied().find(|c| c.matches(d.class))
}

fn service_for(c: DeviceClass) -> &'static str {
    match c {
        DeviceClass::Net => "net",
        DeviceClass::Usb => "usb",
        DeviceClass::Audio => "audio",
    }
}

/// The devices the role claims on this machine (what the dry-run lists and `devices.toml` records).
pub fn plan_claims(p: &Probe, cfg: &RoleConfig) -> Devices {
    let o = cfg.options();
    let devs = preflight::claim_candidates(&p.pci_devices(), &o);
    Devices {
        device: devs
            .iter()
            .filter_map(|d| {
                let class = class_of(d, &o.claim)?;
                Some(DeviceEntry {
                    addr: d.addr.clone(),
                    id: d.id(),
                    class,
                    group: d.iommu_group,
                    service: service_for(class).into(),
                })
            })
            .collect(),
    }
}

pub fn render_devices_toml(d: &Devices) -> String {
    let mut s = String::from("# Devices claimed by vfio-pci at boot (written by `horcrux role apply`; read by the initramfs hook through devices.list)\n");
    s += &toml::to_string(d).unwrap_or_default();
    s
}

/// One PCI address per line: the only file the initramfs hook parses (a shell loop, no TOML in early boot).
pub fn render_devices_list(d: &Devices) -> String {
    d.device.iter().map(|e| format!("{}\n", e.addr)).collect()
}

pub fn render_dracut_conf() -> String {
    "# written by horcrux role apply: bind the claimed devices to vfio-pci before any host driver loads\nadd_dracutmodules+=\" horcrux-vfio \"\n# the module-setup installkernel hook does not put these into the initramfs on current dracut, and vfio-pci is a module on the dist kernel: without them the early claim cannot bind\nadd_drivers+=\" vfio vfio_pci vfio_pci_core vfio_iommu_type1 \"\n".into()
}

pub fn render_cmdline() -> String {
    format!("{STRICT_CMDLINE}\n")
}

pub fn load_devices(p: &Probe) -> Option<Devices> {
    toml::from_str(&p.read(DEVICES_TOML)?).ok()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClaimStatus {
    pub addr: String,
    pub id: String,
    pub class: DeviceClass,
    pub service: String,
    pub driver: Option<String>,
    /// bound to vfio-pci right now
    pub claimed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoleStatus {
    /// `server` or `occlumency` (as configured)
    pub configured: String,
    /// `server` | `pending-apply` | `awaiting-reboot` | `active` | `blocked` | `invalid`
    pub state: String,
    pub claims: Vec<ClaimStatus>,
    /// The honest statement the UI shows next to the role (design section 1).
    pub isolation: String,
    pub notes: Vec<String>,
    pub source: String,
    pub conversion: Option<String>,
}

pub const ISOLATION_STATEMENT: &str = "isolation: KVM, host kernel in TCB";

pub fn status(p: &Probe) -> RoleStatus {
    let mut notes = vec![];
    let mut st = RoleStatus {
        configured: "server".into(),
        state: "server".into(),
        claims: vec![],
        isolation: String::new(),
        notes: vec![],
        source: String::new(),
        conversion: None,
    };
    let cfg = match load_config(p) {
        None => return st,
        Some(Err(e)) => {
            st.state = "invalid".into();
            st.notes.push(e);
            return st;
        }
        Some(Ok(c)) => c,
    };
    st.source = cfg.source.clone();
    if cfg.role == Role::Server {
        return st;
    }
    st.configured = "occlumency".into();
    st.isolation = ISOLATION_STATEMENT.into();
    if let Some(r) = p.read(BLOCKED_FILE) {
        st.state = "blocked".into();
        notes.push(r.trim().to_string());
    }
    let all = p.pci_devices();
    if let Some(d) = load_devices(p) {
        for e in d.device {
            let driver = all
                .iter()
                .find(|x| x.addr == e.addr)
                .and_then(|x| x.driver.clone());
            st.claims.push(ClaimStatus {
                claimed: driver.as_deref() == Some("vfio-pci"),
                addr: e.addr,
                id: e.id,
                class: e.class,
                service: e.service,
                driver,
            });
        }
        if st.state != "blocked" {
            st.state = if st.claims.iter().all(|c| c.claimed) {
                "active"
            } else {
                "awaiting-reboot"
            }
            .into();
        }
    } else if st.state != "blocked" {
        st.state = "pending-apply".into();
    }
    if let Ok(Some(a)) = crate::state::find_active(&p.path(STATE_DIR)) {
        st.conversion = Some(format!("{} ({:?})", a.id, a.phase));
    }
    st.notes = notes;
    st
}

/// A NO-GO at apply time (installer request, first boot): the host stays a normal server and `status` says why.
pub fn mark_blocked(p: &Probe, reasons: &[String]) -> std::io::Result<()> {
    crate::state::write_atomic(
        &p.path(BLOCKED_FILE),
        format!(
            "Occlumency role not applied (NO-GO): {}\n",
            reasons.join("; ")
        )
        .as_bytes(),
    )
}

/// The preflight list for the role, plus the role-specific fresh-install guard.
pub fn preflight_checks(p: &Probe, cfg: &RoleConfig) -> Vec<Check> {
    let mut v = preflight::run_all(p, &cfg.options());
    v.push(fresh_install_guard(p));
    if !cfg.accept_network_loss && cfg.claim.contains(&DeviceClass::Net) {
        v.push(Check::new(
            "role.network_loss",
            Status::Warn,
            "network devices are NOT claimed: accept_network_loss is false",
            "a claimed NIC leaves the host itself with no network (the net service VM serves the domains only); set accept_network_loss only on a machine you reach by console",
        ));
    }
    v.sort_by(|a, b| a.id.cmp(&b.id));
    v
}

/// M1 only applies the role to a machine without guests of its own: an installed host with guests converts through `role convert` (M3).
pub fn fresh_install_guard(p: &Probe) -> Check {
    let mut n = 0;
    for d in [
        "/var/lib/horcrux/vms",
        "/etc/libvirt/qemu",
        "/var/lib/libvirt/images",
    ] {
        n += p
            .list(d)
            .into_iter()
            .filter(|f| !f.starts_with('.') && *f != "networks" && *f != "autostart")
            .count();
    }
    if n == 0 {
        Check::new(
            "role.fresh_install",
            Status::Ok,
            "no guests defined: fresh install",
            "",
        )
    } else {
        Check::new(
            "role.fresh_install",
            Status::Block,
            format!("{n} guest definition(s)/image(s) found: this is not a fresh install"),
            "in-place conversion of a host with guests arrives with milestone M3 (`horcrux role convert`); M1 applies the role only to fresh installs",
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_roundtrip() {
        let mut c = RoleConfig::occlumency("installer");
        c.host_owned.push("0000:00:1f.6".into());
        c.accept_network_loss = true;
        let back: RoleConfig = toml::from_str(&c.to_toml()).unwrap();
        assert_eq!(back, c);
        let min: RoleConfig = toml::from_str("role = \"occlumency\"\n").unwrap();
        assert_eq!(min.claim.len(), 3);
        assert!(!min.accept_network_loss);
    }

    #[test]
    fn fragment_is_embedded_and_parses() {
        let cfg = preflight::parse_config(KCONFIG_FRAGMENT);
        assert!(cfg.iter().any(|(k, v)| k == "CONFIG_VFIO_PCI" && v == "y"));
        assert!(cfg.iter().any(|(k, v)| k == "CONFIG_KEXEC" && v == "n"));
    }

    #[test]
    fn list_has_one_address_per_line() {
        let d = Devices {
            device: vec![DeviceEntry {
                addr: "0000:00:14.0".into(),
                id: "8086:a36d".into(),
                class: DeviceClass::Usb,
                group: Some(2),
                service: "usb".into(),
            }],
        };
        assert_eq!(render_devices_list(&d), "0000:00:14.0\n");
        let back: Devices = toml::from_str(&render_devices_toml(&d)).unwrap();
        assert_eq!(back, d);
    }
}
