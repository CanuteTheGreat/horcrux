//! The net VM's QEMU command line and the production [`Backend`](crate::supervisor::Backend).
//!
//! The net VM has NO disk: an immutable kernel and initramfs boot it, everything lives in RAM, a restart is a fresh machine, there is no login, no
//! console input (serial is output-only to a file) and no secret to find. Its devices: the claimed uplink card(s) by vfio-pci, one virtio NIC per
//! zone on the net VM's own tap, a vsock device for the update proxy and the status ping. Nothing else (`-nodefaults`).
//!
//! It is started through the existing unprivileged launcher (`horcrux_vm::vm::isolation`: an account of its own, ACLs on exactly the paths named,
//! seccomp `-sandbox on`, empty capability set). Unlike a normal VM, when that is impossible the net VM does NOT start as root unless the operator
//! set `allow_unisolated = true`: fail closed.

use crate::config::{Netvm, NETVM_CID, VSOCK_PORT_STATUS};
use crate::status::RUN_DIR;
use crate::zones;
use std::path::PathBuf;

pub struct Paths {
    pub run: PathBuf,
    pub log: PathBuf,
}
impl Paths {
    pub fn system() -> Paths {
        Paths {
            run: PathBuf::from(RUN_DIR),
            log: PathBuf::from("/var/log/horcrux"),
        }
    }
    pub fn pidfile(&self) -> PathBuf {
        self.run.join("netvm.pid")
    }
    pub fn qmp(&self) -> PathBuf {
        self.run.join("netvm.qmp")
    }
    pub fn console(&self) -> PathBuf {
        self.log.join("netvm-console.log")
    }
    pub fn qemu_log(&self) -> PathBuf {
        self.log.join("netvm-qemu.log")
    }
}

/// The QEMU arguments (without the binary). Pure: unit-tested against what `isolation::scan` must see.
pub fn args(n: &Netvm, p: &Paths) -> Vec<String> {
    let mut a: Vec<String> = Vec::new();
    let mut push = |x: &str| a.push(x.to_string());
    push("-name");
    push("hx-netvm,process=hx-netvm");
    push("-machine");
    push("q35,accel=kvm");
    push("-cpu");
    push("host");
    push("-m");
    push(&n.mem_mb.to_string());
    push("-smp");
    push(&n.cpus.to_string());
    for f in ["-nodefaults", "-no-user-config", "-no-reboot"] {
        push(f);
    }
    push("-display");
    push("none");
    push("-kernel");
    push(&n.kernel.to_string_lossy());
    push("-initrd");
    push(&n.initrd.to_string_lossy());
    let zones: Vec<String> = n
        .zones
        .iter()
        .enumerate()
        .map(|(i, z)| format!("{z}:{}", zones::netvm_mac(i + 1)))
        .collect();
    // no commas anywhere: QEMU option syntax (validated by Config::validate for `append`; zones and MACs have none)
    let admin = n
        .admin_zone
        .as_ref()
        .map(|a| format!("hx_admin={a} "))
        .unwrap_or_default();
    let append = format!(
        "console=ttyS0 quiet panic=-1 hx_zones={} hx_vsock_status={} {admin}{}",
        zones.join(";"),
        VSOCK_PORT_STATUS,
        n.append
    );
    push("-append");
    push(append.trim());
    push("-serial");
    push(&format!("file:{}", p.console().display()));
    push("-qmp");
    push(&format!("unix:{},server,nowait", p.qmp().display()));
    push("-pidfile");
    push(&p.pidfile().to_string_lossy());
    for nic in &n.nics {
        push("-device");
        push(&format!("vfio-pci,host={nic}"));
    }
    for (i, z) in n.zones.iter().enumerate() {
        let tap = zones::netvm_port(z).expect("validated");
        push("-netdev");
        push(&format!("tap,id=z{i},ifname={tap},script=no,downscript=no"));
        push("-device");
        push(&format!(
            "virtio-net-pci,netdev=z{i},mac={}",
            zones::netvm_mac(i + 1)
        ));
    }
    push("-device");
    push(&format!("vhost-vsock-pci,guest-cid={NETVM_CID}"));
    a
}

#[cfg(test)]
mod tests {
    use super::*;

    fn n() -> Netvm {
        Netvm {
            nics: vec!["0000:00:03.0".into()],
            zones: vec!["work".into(), "untrusted".into()],
            ..Netvm::default()
        }
    }

    #[test]
    fn the_admin_zone_is_told_to_the_guest() {
        let p = Paths {
            run: "/run/x".into(),
            log: "/var/log/x".into(),
        };
        let mut c = n();
        assert!(!args(&c, &p).join(" ").contains("hx_admin"));
        c.zones.insert(0, "admin".into());
        c.admin_zone = Some("admin".into());
        assert!(args(&c, &p).join(" ").contains(" hx_admin=admin "));
    }

    #[test]
    fn the_command_line_names_only_what_the_vm_needs() {
        let a = args(
            &n(),
            &Paths {
                run: "/run/x".into(),
                log: "/var/log/x".into(),
            },
        );
        let s = a.join(" ");
        assert!(s.contains("-nodefaults"));
        assert!(s.contains("-device vfio-pci,host=0000:00:03.0"));
        assert!(s.contains("-netdev tap,id=z0,ifname=hxn-work,script=no,downscript=no"));
        assert!(s.contains("virtio-net-pci,netdev=z1,mac=52:54:00:48:58:02"));
        assert!(s.contains("vhost-vsock-pci,guest-cid=10"));
        assert!(
            !s.contains("-drive") && !s.contains("-hda") && !s.contains("-cdrom"),
            "no disk: nothing persists"
        );
        assert!(
            !s.contains("vhost=on"),
            "vhost-net is not used (CVE-2026-137688 guard)"
        );
        assert!(!s.contains("-vnc") && !s.contains("-spice") && !s.contains("-monitor stdio"));
        assert!(
            !s.contains("-daemonize"),
            "isolation::prepare adds what it needs"
        );
        assert!(
            s.contains("-serial file:/var/log/x/netvm-console.log"),
            "serial is output-only to a file, never an input channel"
        );
    }

    #[cfg(feature = "supervisor")]
    #[test]
    fn the_isolation_scanner_sees_the_vfio_card_and_the_taps_and_no_blocker() {
        let a = args(
            &n(),
            &Paths {
                run: "/run/x".into(),
                log: "/var/log/x".into(),
            },
        );
        let needs = horcrux_vm::vm::isolation::scan(&a);
        // The test PCI address does not exist on a CI box, so "has no IOMMU
        // group" is expected there; any other blocker is a real problem.
        let real: Vec<_> = needs
            .blockers
            .iter()
            .filter(|b| !b.contains("has no IOMMU group"))
            .collect();
        assert!(
            real.is_empty(),
            "the net VM must be launchable unprivileged: {:?}",
            needs.blockers
        );
        assert_eq!(
            needs.taps,
            vec!["hxn-work".to_string(), "hxn-untrusted".to_string()]
        );
    }

    #[test]
    fn append_cannot_escape_into_qemu_options() {
        let mut v = n();
        v.append = "quiet".into();
        let a = args(
            &v,
            &Paths {
                run: "/r".into(),
                log: "/l".into(),
            },
        );
        let i = a.iter().position(|x| x == "-append").unwrap();
        assert!(!a[i + 1].contains(','));
    }
}
