//! Start-time enforcement for domain VMs. Pure checks here; `vm::domain_gate`
//! calls them from the VM start path, so every route that starts a VM
//! (API, guest-power autostart, HA, console) goes through them.
use horcrux_common::domain::{bridge_for_zone, Domain};
use horcrux_common::{Error, Result, VmHardware};
use std::sync::atomic::{AtomicBool, Ordering};

static ANY: AtomicBool = AtomicBool::new(false);

/// A host that never created a domain keeps this false: the start path then
/// does not even read the database for it.
pub fn note_domains_exist(yes: bool) {
    ANY.store(yes, Ordering::Relaxed);
}
pub fn any() -> bool {
    ANY.load(Ordering::Relaxed)
}

static TICKETS: std::sync::Mutex<Vec<(String, Option<u32>)>> = std::sync::Mutex::new(Vec::new());

/// Permission to start one domain VM, held by the domain service while it
/// starts it. A domain's root is rebuilt from its template by that start; any
/// other route (VM API, HA, autostart) would boot the previous session's root,
/// so the VM start path refuses a domain VM that has no ticket.
pub struct StartTicket(String);

impl StartTicket {
    pub fn grant(id: &str) -> Self {
        Self::grant_with(id, None)
    }
    /// A ticket that also says which vsock CID the VM gets a `vhost-vsock-pci` device for (the CID is the one in the
    /// host-signed domain record, never a guest's choice). `None` = no vsock device at all.
    pub fn grant_with(id: &str, vsock_cid: Option<u32>) -> Self {
        TICKETS.lock().unwrap().push((id.to_string(), vsock_cid));
        StartTicket(id.to_string())
    }
}
impl Drop for StartTicket {
    fn drop(&mut self) {
        let mut t = TICKETS.lock().unwrap();
        if let Some(i) = t.iter().position(|x| x.0 == self.0) {
            t.remove(i);
        }
    }
}
pub fn has_ticket(id: &str) -> bool {
    TICKETS.lock().unwrap().iter().any(|x| x.0 == id)
}
/// The vsock CID the QEMU command line of this start gets a device for (only while the start ticket is held).
pub fn vsock_for(id: &str) -> Option<u32> {
    TICKETS
        .lock()
        .unwrap()
        .iter()
        .find(|x| x.0 == id)
        .and_then(|x| x.1)
}

/// What the stored VM config may look like for `d`.
pub fn check_config(d: &Domain, hw: &VmHardware) -> Result<()> {
    if d.no_network() {
        if !hw.nets.is_empty() {
            return Err(Error::Conflict(format!(
                "domain {} has no network by definition (class {}, zone {}) but its VM has {} network card(s)",
                d.name,
                d.class.as_str(),
                d.zone,
                hw.nets.len()
            )));
        }
        if !hw.hostpci.is_empty() || !hw.usb.is_empty() {
            return Err(Error::Conflict(format!(
                "domain {} has no network by definition: PCI and USB passthrough could hide a network device",
                d.name
            )));
        }
    } else {
        let want = bridge_for_zone(&d.zone);
        if hw.nets.len() != 1 || hw.nets[0].bridge != want || !hw.nets[0].attach.is_bridge() {
            return Err(Error::Conflict(format!(
                "domain {} must have exactly one network card on bridge {want}",
                d.name
            )));
        }
    }
    Ok(())
}

const NIC_DRIVERS: &[&str] = &[
    "virtio-net",
    "e1000",
    "e1000e",
    "rtl8139",
    "vmxnet3",
    "ne2k",
    "pcnet",
    "i82551",
    "i82557",
    "i82559",
    "igb",
    "igc",
    "tulip",
    "usb-net",
    "rocker",
    "sungem",
    "lan9118",
    "smc91c111",
    "xen-net",
    "tx-net",
    "cadence_gem",
    "vfio-pci",
    "usb-host",
    "pci-assign",
    "virtio-bluetooth",
];

/// Reasons a QEMU command line of a no-network domain is not allowed. Empty = fine.
pub fn network_paths(argv: &[String]) -> Vec<String> {
    let mut out = vec![];
    let mut i = 0;
    while i < argv.len() {
        let a = argv[i].as_str();
        let next = argv.get(i + 1).map(String::as_str).unwrap_or("");
        match a {
            "-netdev" | "-net" => out.push(format!("{a} {next}")),
            "-nic" if next.trim() != "none" => out.push(format!("-nic {next}")),
            "-device" | "-usbdevice" => {
                let driver = next.split(',').next().unwrap_or("");
                if NIC_DRIVERS.iter().any(|n| driver.starts_with(n)) {
                    out.push(format!("-device {driver}"));
                }
            }
            "-chardev" | "-serial" | "-monitor" | "-parallel" => {
                let lower = next.to_ascii_lowercase();
                if lower.starts_with("tcp:")
                    || lower.starts_with("udp:")
                    || lower.starts_with("telnet:")
                    || lower.contains("host=")
                    || lower.contains("port=")
                    || lower.contains("udp")
                {
                    out.push(format!("{a} {next}"));
                }
            }
            _ => {}
        }
        i += 1;
    }
    out
}

pub fn parse_cmdline(raw: &[u8]) -> Vec<String> {
    raw.split(|b| *b == 0)
        .filter(|s| !s.is_empty())
        .map(|s| String::from_utf8_lossy(s).into_owned())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use horcrux_common::domain::Class;
    use horcrux_common::VmNic;

    fn dom(class: Class, zone: &str) -> Domain {
        Domain {
            id: "dom1".into(),
            name: "n".into(),
            class,
            label: class.default_label(),
            zone: zone.into(),
            template: "t".into(),
            template_version: 1,
            disposable: false,
            vm_id: "dom1".into(),
            memory_mb: 1,
            cpus: 1,
            vsock_cid: 1000,
            created_at: 0,
            home_encryption: Default::default(),
            sig: String::new(),
        }
    }
    fn nic(bridge: &str) -> VmNic {
        serde_json::from_value(serde_json::json!({ "bridge": bridge })).unwrap()
    }
    fn argv(s: &str) -> Vec<String> {
        s.split_whitespace().map(String::from).collect()
    }

    #[test]
    fn vault_config_with_a_nic_is_refused() {
        let v = dom(Class::Vault, "work");
        let mut hw = VmHardware::default();
        assert!(check_config(&v, &hw).is_ok());
        hw.nets.push(nic("hxz-work"));
        assert!(check_config(&v, &hw).is_err());
    }

    #[test]
    fn zone_none_is_also_networkless_for_other_classes() {
        let d = dom(Class::Work, "none");
        let mut hw = VmHardware::default();
        assert!(check_config(&d, &hw).is_ok());
        hw.nets.push(nic("vmbr0"));
        assert!(check_config(&d, &hw).is_err());
    }

    #[test]
    fn networked_domain_must_sit_on_its_zone_bridge_only() {
        let d = dom(Class::Work, "work");
        let mut hw = VmHardware::default();
        assert!(check_config(&d, &hw).is_err());
        hw.nets.push(nic("vmbr0"));
        assert!(check_config(&d, &hw).is_err());
        hw.nets[0].bridge = "hxz-work".into();
        assert!(check_config(&d, &hw).is_ok());
        hw.nets.push(nic("hxz-work"));
        assert!(check_config(&d, &hw).is_err());
    }

    #[test]
    fn argv_scan_finds_every_way_to_a_network() {
        assert!(network_paths(&argv(
            "-machine pc -nic none -device virtio-blk-pci,drive=a"
        ))
        .is_empty());
        assert!(!network_paths(&argv("-nic user")).is_empty());
        assert!(
            !network_paths(&argv("-netdev tap,id=n0 -device virtio-net-pci,netdev=n0")).is_empty()
        );
        assert!(!network_paths(&argv("-device e1000e,netdev=x")).is_empty());
        assert!(!network_paths(&argv("-device vfio-pci,host=0000:00:19.0")).is_empty());
        assert!(!network_paths(&argv("-chardev socket,id=c,host=10.0.0.1,port=1")).is_empty());
        assert!(!network_paths(&argv("-serial tcp:1.2.3.4:5")).is_empty());
        // local unix sockets are what every VM has
        assert!(
            network_paths(&argv("-chardev socket,id=qmp,path=/run/x.sock,server=on")).is_empty()
        );
    }

    #[test]
    fn start_needs_the_services_ticket() {
        assert!(!has_ticket("domx"));
        {
            let _t = StartTicket::grant("domx");
            assert!(has_ticket("domx") && !has_ticket("domy"));
        }
        assert!(!has_ticket("domx"));
    }

    #[test]
    fn cmdline_is_split_on_nul() {
        assert_eq!(
            parse_cmdline(b"qemu\0-nic\0none\0"),
            vec!["qemu", "-nic", "none"]
        );
    }
}
