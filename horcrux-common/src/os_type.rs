//! The guest OS type chosen when a VM is created (`os_type` of `POST /api/vms`).
//!
//! It sets the machine, firmware, TPM, disk and network models the OS needs,
//! so a default install works: Windows has no virtio drivers on its install
//! media, so Windows VMs get a SATA disk and an Intel e1000e card (both known
//! to Windows Setup) and the virtio-win driver disc as an extra CD-ROM to
//! switch to virtio later. `other` changes nothing.
use crate::{Firmware, MachineType, NicModel, TpmModel, VmArchitecture, VmConfig, VmHypervisor};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum OsKind {
    Linux,
    Windows11,
    WindowsServer,
    Other,
}

impl OsKind {
    pub const ALL: [OsKind; 4] = [
        OsKind::Linux,
        OsKind::Windows11,
        OsKind::WindowsServer,
        OsKind::Other,
    ];

    pub fn is_windows(self) -> bool {
        matches!(self, OsKind::Windows11 | OsKind::WindowsServer)
    }

    pub fn id(self) -> &'static str {
        match self {
            OsKind::Linux => "linux",
            OsKind::Windows11 => "windows11",
            OsKind::WindowsServer => "windows_server",
            OsKind::Other => "other",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            OsKind::Linux => "Linux",
            OsKind::Windows11 => "Windows 11",
            OsKind::WindowsServer => "Windows Server",
            OsKind::Other => "Other",
        }
    }

    /// What choosing it does, in plain words (shown before creating).
    pub fn summary(self) -> &'static str {
        match self {
            OsKind::Linux => "Modern PC (Q35), virtio disk and network card, guest agent. Linux installers know these.",
            OsKind::Windows11 => "UEFI with Secure Boot, TPM 2.0, SATA disk and Intel e1000e network card, so Windows Setup sees both without extra drivers. The virtio-win driver disc is attached as a second CD-ROM when it is in the ISO library.",
            OsKind::WindowsServer => "UEFI, SATA disk and Intel e1000e network card, so Windows Setup sees both without extra drivers. The virtio-win driver disc is attached as a second CD-ROM when it is in the ISO library.",
            OsKind::Other => "Nothing is changed: the machine, firmware and device models you choose are used as they are.",
        }
    }

    /// Smallest memory (MB) and system disk (GB) the OS installs with.
    pub fn minimum(self) -> (u64, u64) {
        match self {
            OsKind::Windows11 => (4096, 64),
            OsKind::WindowsServer => (2048, 32),
            _ => (0, 0),
        }
    }
}

/// Room to grow a running VM: CPUs and memory hot-plug need limits fixed at start.
const DEFAULT_MAX_CPUS: u32 = 16;
const HOTPLUG_SLOTS: u32 = 8;

/// Apply `kind` to a VM about to be created. Only x86 QEMU VMs are changed;
/// others keep what was asked for. Returns problems the caller should refuse
/// with (too little memory or disk for the OS).
pub fn apply_os_preset(
    cfg: &mut VmConfig,
    kind: OsKind,
    drivers_iso: Option<&str>,
) -> Result<(), String> {
    cfg.hardware.os_type = Some(kind);
    if cfg.hypervisor != VmHypervisor::Qemu || cfg.architecture != VmArchitecture::X86_64 {
        return Ok(());
    }
    let (min_mem, min_disk) = kind.minimum();
    if cfg.memory < min_mem {
        return Err(format!(
            "{} needs at least {} MB of memory (this VM has {} MB): raise memory, or choose OS type \"Other\" to set everything yourself",
            kind.label(), min_mem, cfg.memory
        ));
    }
    let disk_gb = cfg
        .disks
        .first()
        .map(|d| d.size_gb)
        .filter(|s| *s > 0)
        .unwrap_or(cfg.disk_size);
    if disk_gb < min_disk {
        return Err(format!(
            "{} needs a system disk of at least {} GB (this VM has {} GB): raise the disk size, or choose OS type \"Other\" to set everything yourself",
            kind.label(), min_disk, disk_gb
        ));
    }
    if kind == OsKind::Other {
        return Ok(());
    }
    let hw = &mut cfg.hardware;
    hw.machine = MachineType::Q35;
    let bus = if kind.is_windows() { "sata" } else { "virtio" };
    // A request with only `disk_size` gets its one disk on the OS's bus.
    if cfg.disks.is_empty() && cfg.disk_size > 0 {
        cfg.disks.push(crate::VmDisk {
            size_gb: cfg.disk_size,
            ..Default::default()
        });
    }
    // The preset replaces the generic default (virtio) only where the OS needs something
    // else (Windows has no virtio driver at install time). A bus or card the user picked
    // (scsi, nvme, ide, rtl8139, ...) is never overridden.
    if kind.is_windows() {
        for d in &mut cfg.disks {
            if d.disk_type.is_empty() || d.disk_type == "virtio" {
                d.disk_type = bus.into();
            }
        }
        for n in &mut hw.nets {
            if n.model == NicModel::Virtio {
                n.model = NicModel::E1000e;
            }
        }
    } else {
        for d in &mut cfg.disks {
            if d.disk_type.is_empty() {
                d.disk_type = bus.into();
            }
        }
    }
    hw.guest_agent = true;
    match kind {
        OsKind::Windows11 => {
            hw.firmware = Firmware::Ovmf;
            hw.secure_boot = true;
            hw.tpm = true;
            hw.tpm_model = Some(TpmModel::Crb);
        }
        OsKind::WindowsServer => {
            hw.firmware = Firmware::Ovmf;
        }
        _ => {}
    }
    if kind.is_windows() {
        // Windows 11 needs SSE4.2, POPCNT and more that the default CPU (qemu64) lacks; `max` is the host CPU under KVM and works on every QEMU (the x86-64-v2 names are not upstream).
        if hw.cpu_type.is_none() {
            hw.cpu_type = Some("max".into());
        }
        hw.adv.hyperv = true;
        if let Some(iso) = drivers_iso {
            if !hw.extra_cdroms.iter().any(|c| c == iso) {
                hw.extra_cdroms.push(iso.to_string());
            }
        }
    } else {
        hw.balloon = true;
    }
    if hw.adv.max_cpus.is_none() {
        hw.adv.max_cpus = Some(DEFAULT_MAX_CPUS.max(cfg.cpus));
    }
    if hw.adv.max_memory_mb.is_none() {
        hw.adv.max_memory_mb = Some((cfg.memory * 4).max(16384));
    }
    if hw.adv.hotplug_slots.is_none() {
        hw.adv.hotplug_slots = Some(HOTPLUG_SLOTS);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg(mem: u64, disk: u64) -> VmConfig {
        serde_json::from_value(serde_json::json!({
            "id": "vm-1", "name": "t", "hypervisor": "qemu", "memory": mem, "cpus": 2,
            "architecture": "x86_64",
            "disk_size": disk, "status": "stopped",
            "disks": [{"path": "/x.qcow2", "size_gb": disk, "disk_type": "virtio", "cache": ""}],
            "hardware": {"nets": [{"model": "virtio", "bridge": "br0"}]}
        }))
        .unwrap()
    }

    #[test]
    fn windows_11_gets_uefi_tpm_and_driverless_models() {
        let mut c = cfg(8192, 80);
        apply_os_preset(&mut c, OsKind::Windows11, Some("/i/virtio-win.iso")).unwrap();
        assert_eq!(c.hardware.machine, MachineType::Q35);
        assert_eq!(c.hardware.firmware, Firmware::Ovmf);
        assert!(c.hardware.secure_boot && c.hardware.tpm);
        assert_eq!(c.disks[0].disk_type, "sata");
        assert_eq!(c.hardware.nets[0].model, NicModel::E1000e);
        assert_eq!(c.hardware.extra_cdroms, vec!["/i/virtio-win.iso"]);
        assert_eq!(c.hardware.cpu_type.as_deref(), Some("max"));
        assert_eq!(c.hardware.adv.hotplug_slots, Some(8));
    }

    #[test]
    fn a_bus_or_card_the_user_picked_is_kept() {
        for kind in [OsKind::Linux, OsKind::Windows11, OsKind::WindowsServer] {
            let mut c = cfg(8192, 80);
            c.disks[0].disk_type = "scsi".into();
            c.hardware.nets[0].model = NicModel::Rtl8139;
            apply_os_preset(&mut c, kind, None).unwrap();
            assert_eq!(c.disks[0].disk_type, "scsi", "{kind:?}");
            assert_eq!(c.hardware.nets[0].model, NicModel::Rtl8139, "{kind:?}");
        }
    }

    #[test]
    fn too_little_memory_or_disk_says_what_to_do() {
        let e = apply_os_preset(&mut cfg(2048, 80), OsKind::Windows11, None).unwrap_err();
        assert!(e.contains("4096 MB") && e.contains("Other"), "{e}");
        let e = apply_os_preset(&mut cfg(8192, 20), OsKind::Windows11, None).unwrap_err();
        assert!(e.contains("64 GB"), "{e}");
    }

    #[test]
    fn linux_is_virtio_and_other_changes_nothing() {
        let mut c = cfg(1024, 10);
        apply_os_preset(&mut c, OsKind::Linux, None).unwrap();
        assert_eq!(c.disks[0].disk_type, "virtio");
        assert_eq!(c.hardware.machine, MachineType::Q35);
        let mut o = cfg(1024, 10);
        apply_os_preset(&mut o, OsKind::Other, None).unwrap();
        assert_eq!(o.hardware.machine, MachineType::I440fx);
        assert_eq!(o.hardware.adv.hotplug_slots, None);
    }
}
