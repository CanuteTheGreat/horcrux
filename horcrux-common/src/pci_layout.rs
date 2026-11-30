//! Guest PCI layout: which buses (PCI bridges, PCIe root ports) a VM gets
//! and where its cards sit on them.
//!
//! A guest names its devices after their PCI path: predictable interface
//! names (`ens18`, `enp6s18`), `/dev/disk/by-path` links, a systemd-networkd
//! DHCP client-id (its IAID is a hash of the interface name). A VM moved from
//! another hypervisor keeps those names only when its cards sit at the same
//! positions behind the same bridge tree, so the layout is part of the VM:
//!
//! - [`PciLayout::Horcrux`] (default): QEMU's own machine, cards on the root
//!   bus at the next free slot.
//! - [`PciLayout::ProxmoxQ35`] / [`PciLayout::ProxmoxI440fx`]: the bus tree
//!   Proxmox VE (qemu-server) builds, and the positions it gives each card
//!   (qemu-server `PCI.pm` `get_pci_addr_map` / `get_pcie_addr_map` /
//!   `get_pci_bridges`, and `pve-q35-4.0.cfg`): net0 = `pci.0` slot 0x12,
//!   virtio-scsi-single controller N = `pci.3` slot N+1, hostpci with
//!   `pcie=1` = root port `ich9-pcie-port-(N+1)`, ... A card with an explicit
//!   position (`pci_slot`/`pci_bus`) keeps it; the others get Proxmox's
//!   position for their index.

use crate::{MachineType, PciLayout, VmDisk, VmHardware};

/// One position: the PCI bus id QEMU knows (`pci.0`, `pcie.0`,
/// `ich9-pcie-port-1`) and the slot on it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PciPos {
    pub bus: String,
    pub slot: u8,
}

impl PciPos {
    fn new(bus: impl Into<String>, slot: u8) -> Self {
        PciPos {
            bus: bus.into(),
            slot,
        }
    }
    /// The `,bus=...,addr=...` suffix of a `-device` argument.
    pub fn qemu(&self) -> String {
        format!(",bus={},addr=0x{:02x}", self.bus, self.slot)
    }
    /// Human-readable, as the UI and the import plan show it.
    pub fn label(&self) -> String {
        format!("{}:0x{:02x}", self.bus, self.slot)
    }
}

/// Everything the QEMU command line needs to lay the VM's PCI tree out.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PciPlan {
    /// The layout in effect (see [`VmHardware::effective_pci_layout`]).
    pub layout: PciLayout,
    /// Bridges and root ports, as `-device` values, in creation order (put
    /// them before every other device so no automatically placed card can
    /// take one of their slots).
    pub buses: Vec<String>,
    /// Position of each NIC (`None` = QEMU picks).
    pub nets: Vec<Option<PciPos>>,
    /// Position of each disk's PCI function: the virtio-blk device or the
    /// disk's own virtio-scsi controller; `None` for IDE/SATA disks and
    /// unplaced ones.
    pub disks: Vec<Option<PciPos>>,
    /// The shared AHCI controller of SATA disks.
    pub ahci: Option<PciPos>,
    /// Each passed-through host device.
    pub hostpci: Vec<Option<PciPos>>,
    pub balloon: Option<PciPos>,
    /// virtio-serial controller of the guest agent channel.
    pub agent_serial: Option<PciPos>,
}

/// Highest Proxmox PCI bridge (`pci.N`) a card can be pinned behind.
pub const PROXMOX_PCI_BUS_MAX: u8 = 4;

/// Proxmox position of virtio-blk disk `virtioN`: (bridge, slot).
pub fn proxmox_virtio_blk_addr(n: u32) -> Option<(u8, u8)> {
    match n {
        0..=5 => Some((0, 10 + n as u8)),
        6..=15 => Some((2, (n - 5) as u8)),
        _ => None,
    }
}

/// Proxmox position of the per-disk virtio-scsi controller `virtioscsiN`
/// (`scsihw: virtio-scsi-single`).
pub fn proxmox_virtio_scsi_single_addr(n: u32) -> Option<(u8, u8)> {
    (n <= 30).then(|| (3, n as u8 + 1))
}

/// Proxmox position of the shared SCSI controller `scsihw0`
/// (`virtio-scsi-pci`, `lsi`, ...).
pub const PROXMOX_SCSIHW0_ADDR: (u8, u8) = (0, 5);
/// Proxmox position of the AHCI controller `ahci0`.
pub const PROXMOX_AHCI0_ADDR: (u8, u8) = (0, 7);
const PROXMOX_BALLOON_ADDR: (u8, u8) = (0, 3);
const PROXMOX_QGA_ADDR: (u8, u8) = (0, 8);

/// Proxmox position of `hostpciN` without `pcie=1` (and on i440FX).
fn proxmox_hostpci_pci_addr(n: usize) -> Option<(u8, u8)> {
    match n {
        0 => Some((0, 16)),
        1 => Some((0, 17)),
        2 => Some((0, 27)),
        3 => Some((0, 28)),
        4..=15 => Some((2, 13 + (n - 4) as u8)),
        _ => None,
    }
}

/// q35 root port of `hostpciN` with `pcie=1`: `ich9-pcie-port-(N+1)`. Ports
/// 1-4 come with the machine config (0x1c.0-3); qemu-server adds ports 5-16
/// at 0x10.0-0x11.3 when a device needs them. Returns (port number, the
/// port's own `addr=` when it must be added).
fn proxmox_root_port(n: usize) -> Option<(usize, Option<String>)> {
    match n {
        0..=3 => Some((n + 1, None)),
        4..=11 => Some((n + 1, Some(format!("0x10.{}", n - 4)))),
        12..=15 => Some((n + 1, Some(format!("0x11.{}", n - 12)))),
        _ => None,
    }
}

fn bus_name(b: u8) -> String {
    format!("pci.{b}")
}

/// Proxmox position of the Nth card of one kind: (bridge, slot).
type AddrFn = fn(u32) -> Option<(u8, u8)>;

impl VmHardware {
    /// The layout a start uses. Non-x86 machines have only Horcrux's. A VM
    /// that pins a card position without naming a layout gets the Proxmox
    /// tree of its machine type, because pinned positions are Proxmox bridge
    /// positions (VMs imported before `pci_layout` existed).
    pub fn effective_pci_layout(&self, x86: bool, disks: &[VmDisk]) -> PciLayout {
        if !x86 {
            return PciLayout::Horcrux;
        }
        if self.pci_layout != PciLayout::Horcrux {
            return self.pci_layout;
        }
        let pinned = self.nets.iter().any(|n| n.pci_slot.is_some())
            || disks.iter().any(|d| d.pci_slot.is_some());
        match (pinned, self.machine) {
            (false, _) => PciLayout::Horcrux,
            (true, MachineType::Q35) => PciLayout::ProxmoxQ35,
            (true, MachineType::I440fx) => PciLayout::ProxmoxI440fx,
        }
    }
}

/// Lay out `hw` (+ its `disks`, in `all_disks` order). Pure: the QEMU
/// command line, the import plan, the UI and the tests all use it.
pub fn plan(hw: &VmHardware, disks: &[VmDisk], x86: bool) -> PciPlan {
    let layout = hw.effective_pci_layout(x86, disks);
    let mut p = PciPlan {
        layout,
        ..Default::default()
    };
    if layout == PciLayout::Horcrux {
        horcrux_plan(hw, disks, x86, &mut p);
        return p;
    }
    let q35 = layout == PciLayout::ProxmoxQ35;
    let pos = |(b, s): (u8, u8)| PciPos::new(bus_name(b), s);
    let explicit = |bus: Option<u8>, slot: Option<u8>| slot.map(|s| pos((bus.unwrap_or(0), s)));

    // Bus tree. q35: pve-q35-4.0.cfg (root ports 1-4, the DMI-to-PCI bridge
    // pcidmi with the PCI bridges pci.0-pci.3 behind it); then pci.4 behind
    // pci.1 (qemu-server >= 9 on machine version >= 11.1 always adds it).
    // i440FX: pci.0 is the root bus; pci.1/pci.2 at 0x1e/0x1f, pci.3 at 0x5
    // when virtio-scsi-single controllers need it, pci.4 behind pci.1.
    if q35 {
        for n in 1..=4u32 {
            p.buses.push(format!(
                "pcie-root-port,id=ich9-pcie-port-{n},x-speed=16,x-width=32,multifunction=on,bus=pcie.0,addr=0x1c.{},port={n},chassis={n}",
                n - 1
            ));
        }
        p.buses
            .push("i82801b11-bridge,id=pcidmi,bus=pcie.0,addr=0x1e".into());
        for n in 0..=3u32 {
            p.buses.push(format!(
                "pci-bridge,id=pci.{n},chassis_nr={},bus=pcidmi,addr=0x{}",
                n + 1,
                n + 1
            ));
        }
    } else {
        p.buses
            .push("pci-bridge,id=pci.1,chassis_nr=1,bus=pci.0,addr=0x1e".into());
        p.buses
            .push("pci-bridge,id=pci.2,chassis_nr=2,bus=pci.0,addr=0x1f".into());
    }
    p.buses
        .push("pci-bridge,id=pci.4,chassis_nr=4,bus=pci.1,addr=0x1c".into());

    // Unpinned cards take Proxmox's position for their index, or the next
    // free one of their kind when a pinned card already sits there.
    let mut taken: Vec<PciPos> = hw
        .nets
        .iter()
        .filter_map(|n| explicit(n.pci_bus, n.pci_slot))
        .collect();
    p.nets = hw
        .nets
        .iter()
        .enumerate()
        .map(|(i, n)| {
            explicit(n.pci_bus, n.pci_slot).or_else(|| {
                let free = (i as u32..32)
                    .filter_map(crate::proxmox_nic_pci_addr)
                    .map(pos)
                    .find(|c| !taken.contains(c))?;
                taken.push(free.clone());
                Some(free)
            })
        })
        .collect();

    let mut taken: Vec<PciPos> = disks
        .iter()
        .filter_map(|d| explicit(d.pci_bus, d.pci_slot))
        .collect();
    let (mut virtio, mut scsi_n) = (0u32, 0u32);
    for d in disks {
        let placed = matches!(d.disk_type.as_str(), "virtio" | "scsi");
        if !placed {
            p.disks.push(None);
            continue;
        }
        if let Some(x) = explicit(d.pci_bus, d.pci_slot) {
            p.disks.push(Some(x));
            continue;
        }
        let (counter, max, f): (&mut u32, u32, AddrFn) = if d.disk_type == "virtio" {
            (&mut virtio, 16, proxmox_virtio_blk_addr)
        } else {
            (&mut scsi_n, 31, proxmox_virtio_scsi_single_addr)
        };
        let free = (*counter..max)
            .filter_map(f)
            .map(pos)
            .find(|c| !taken.contains(c));
        *counter += 1;
        if let Some(x) = &free {
            taken.push(x.clone());
        }
        p.disks.push(free);
    }
    // i440FX has pci.3 (at 0x5) only for cards behind it: qemu-server adds
    // it for virtio-scsi-single, where 0x5 would otherwise hold the shared
    // controller
    if !q35
        && p.disks
            .iter()
            .flatten()
            .chain(p.nets.iter().flatten())
            .any(|x| x.bus == "pci.3")
    {
        let at = p.buses.len() - 1; // before pci.4
        p.buses.insert(
            at,
            "pci-bridge,id=pci.3,chassis_nr=3,bus=pci.0,addr=0x05".into(),
        );
    }
    if disks.iter().any(|d| d.disk_type == "sata") {
        p.ahci = Some(pos(PROXMOX_AHCI0_ADDR));
    }
    if hw.balloon {
        p.balloon = Some(pos(PROXMOX_BALLOON_ADDR));
    }
    if hw.guest_agent {
        p.agent_serial = Some(pos(PROXMOX_QGA_ADDR));
    }
    for (i, h) in hw.hostpci.iter().enumerate() {
        if q35 && h.pcie {
            match proxmox_root_port(i) {
                Some((port, add)) => {
                    if let Some(addr) = add {
                        p.buses.push(format!(
                            "pcie-root-port,id=ich9-pcie-port-{port},addr={addr},x-speed=16,x-width=32,multifunction=on,bus=pcie.0,port={port},chassis={port}"
                        ));
                    }
                    p.hostpci
                        .push(Some(PciPos::new(format!("ich9-pcie-port-{port}"), 0)));
                }
                None => p.hostpci.push(None),
            }
        } else {
            p.hostpci.push(proxmox_hostpci_pci_addr(i).map(pos));
        }
    }
    p
}

/// Horcrux's own layout: nothing is placed except pinned NICs, which go on
/// the root bus (`pci.1` at slot 0x1e for `pci_bus` 1). Only non-x86 VMs
/// reach this with a pinned card (x86 ones get the Proxmox tree).
fn horcrux_plan(hw: &VmHardware, disks: &[VmDisk], x86: bool, p: &mut PciPlan) {
    let root = if x86 && hw.machine == MachineType::I440fx {
        "pci.0"
    } else {
        "pcie.0"
    };
    if hw.nets.iter().any(|n| n.pci_bus.unwrap_or(0) == 1) {
        p.buses.push(format!(
            "pci-bridge,id=pci.1,chassis_nr=1,bus={root},addr=0x1e"
        ));
    }
    p.nets = hw
        .nets
        .iter()
        .map(|n| {
            n.pci_slot.map(|s| match n.pci_bus.unwrap_or(0) {
                0 => PciPos::new(root, s),
                b => PciPos::new(bus_name(b), s),
            })
        })
        .collect();
    p.disks = vec![None; disks.len()];
    p.hostpci = vec![None; hw.hostpci.len()];
}

/// Two things at one position, or a position on a bus the layout lacks.
/// Checked when the VM's hardware or disks change and before it starts.
pub fn check(hw: &VmHardware, disks: &[VmDisk], x86: bool) -> Result<(), String> {
    if hw.pci_layout != PciLayout::Horcrux {
        if !x86 {
            return Err("pci_layout: the Proxmox layouts are x86 machines only".into());
        }
        let want = match hw.pci_layout {
            PciLayout::ProxmoxQ35 => MachineType::Q35,
            _ => MachineType::I440fx,
        };
        if hw.machine != want {
            return Err(format!(
                "pci_layout {}: needs machine type {}",
                hw.pci_layout.as_str(),
                want.qemu_name()
            ));
        }
    }
    let p = plan(hw, disks, x86);
    let proxmox = p.layout != PciLayout::Horcrux;
    for (i, d) in disks.iter().enumerate() {
        if d.pci_slot.is_none() && d.pci_bus.is_some() {
            return Err(format!("disk {i}: pci_bus needs a pci_slot"));
        }
        if d.pci_slot.is_some() && !matches!(d.disk_type.as_str(), "virtio" | "scsi") {
            return Err(format!(
                "disk {i}: only virtio and scsi disks have a PCI position of their own"
            ));
        }
        if let Some(s) = d.pci_slot {
            if !proxmox {
                return Err(format!(
                    "disk {i}: a pinned disk position needs a Proxmox PCI layout"
                ));
            }
            check_slot(&format!("disk {i}"), d.pci_bus.unwrap_or(0), s)?;
        }
    }
    if proxmox {
        for (i, n) in hw.nets.iter().enumerate() {
            if let Some(s) = n.pci_slot {
                check_slot(&format!("net{i}"), n.pci_bus.unwrap_or(0), s)?;
            }
        }
    } else if let Some(i) = hw.nets.iter().position(|n| n.pci_bus.unwrap_or(0) > 1) {
        return Err(format!(
            "net{i}: the Horcrux PCI layout has only the bridge pci.1 (pci.2-pci.4 need a Proxmox layout)"
        ));
    }
    // reserved positions of the tree itself
    let mut used: Vec<(PciPos, String)> = Vec::new();
    if proxmox {
        if p.layout == PciLayout::ProxmoxI440fx {
            used.push((PciPos::new("pci.0", 0x1e), "bridge pci.1".into()));
            used.push((PciPos::new("pci.0", 0x1f), "bridge pci.2".into()));
            if p.buses.iter().any(|b| b.contains("id=pci.3,")) {
                used.push((PciPos::new("pci.0", 0x05), "bridge pci.3".into()));
            }
        }
        used.push((PciPos::new("pci.1", 0x1c), "bridge pci.4".into()));
    }
    let named = |v: &[Option<PciPos>], what: &str| -> Vec<(PciPos, String)> {
        v.iter()
            .enumerate()
            .filter_map(|(i, x)| x.clone().map(|x| (x, format!("{what}{i}"))))
            .collect()
    };
    let mut all = named(&p.nets, "net");
    all.extend(named(&p.disks, "disk "));
    all.extend(named(&p.hostpci, "hostpci"));
    for (x, w) in [
        (&p.ahci, "the SATA controller"),
        (&p.balloon, "the balloon device"),
        (&p.agent_serial, "the guest agent channel"),
    ] {
        if let Some(x) = x {
            all.push((x.clone(), w.to_string()));
        }
    }
    for (pos, what) in all {
        if let Some((_, other)) = used.iter().find(|(u, _)| *u == pos) {
            return Err(format!(
                "{what}: PCI position {} is already taken by {other}",
                pos.label()
            ));
        }
        used.push((pos, what));
    }
    Ok(())
}

/// Range of a pinned slot behind Proxmox bridge `bus`: the q35/i440FX root
/// functions own slots 0-2 and 0x1d-0x1f of bus 0 (`pci.0` doubles as the
/// i440FX root bus); a bridge's slot 0 is not hot-pluggable, so 1-31.
fn check_slot(what: &str, bus: u8, slot: u8) -> Result<(), String> {
    if bus > PROXMOX_PCI_BUS_MAX {
        return Err(format!(
            "{what}: PCI bridge pci.{bus} does not exist (pci.0-pci.{PROXMOX_PCI_BUS_MAX})"
        ));
    }
    let (lo, hi) = if bus == 0 {
        (crate::NIC_PCI_SLOT_MIN, crate::NIC_PCI_SLOT_MAX)
    } else {
        (
            crate::NIC_PCI_BRIDGE_SLOT_MIN,
            crate::NIC_PCI_BRIDGE_SLOT_MAX,
        )
    };
    if !(lo..=hi).contains(&slot) {
        return Err(format!(
            "{what}: PCI slot 0x{slot:02x} on pci.{bus} must be 0x{lo:02x}-0x{hi:02x}"
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{VmHostPci, VmNic};

    fn nic() -> VmNic {
        VmNic {
            model: Default::default(),
            bridge: "br0".into(),
            attach: Default::default(),
            mac: None,
            vlan: None,
            rate_mbps: None,
            macvtap_multicast: Default::default(),
            macvtap_multicast: Default::default(),
            pci_slot: None,
            pci_bus: None,
        }
    }
    fn disk(t: &str) -> VmDisk {
        VmDisk {
            path: "/d".into(),
            size_gb: 1,
            disk_type: t.into(),
            ..Default::default()
        }
    }
    fn hw(layout: PciLayout, nets: usize) -> VmHardware {
        VmHardware {
            pci_layout: layout,
            machine: if layout == PciLayout::ProxmoxQ35 {
                MachineType::Q35
            } else {
                MachineType::I440fx
            },
            nets: (0..nets).map(|_| nic()).collect(),
            ..Default::default()
        }
    }
    fn labels(v: &[Option<PciPos>]) -> Vec<String> {
        v.iter()
            .map(|x| x.as_ref().map(PciPos::label).unwrap_or_default())
            .collect()
    }

    /// The default layout places nothing (today's command lines stay).
    #[test]
    fn horcrux_layout_places_nothing() {
        let h = VmHardware {
            nets: vec![nic(), nic()],
            machine: MachineType::Q35,
            balloon: true,
            guest_agent: true,
            ..Default::default()
        };
        let p = plan(&h, &[disk("scsi"), disk("virtio")], true);
        assert_eq!(p.layout, PciLayout::Horcrux);
        assert!(p.buses.is_empty());
        assert_eq!(p.nets, vec![None, None]);
        assert_eq!(p.disks, vec![None, None]);
        assert!(p.balloon.is_none() && p.agent_serial.is_none());
    }

    /// qemu-server: net0-net5 = pci.0 0x12-0x17, net6.. = pci.1 slot 1..,
    /// for 1..4 NICs and past 6, on both machine types.
    #[test]
    fn proxmox_nic_positions() {
        for layout in [PciLayout::ProxmoxQ35, PciLayout::ProxmoxI440fx] {
            for n in 1..=4 {
                let p = plan(&hw(layout, n), &[], true);
                let want: Vec<String> = (0..n)
                    .map(|i| format!("pci.0:0x{:02x}", 0x12 + i))
                    .collect();
                assert_eq!(labels(&p.nets), want, "{layout:?} {n}");
            }
            let p = plan(&hw(layout, 8), &[], true);
            assert_eq!(labels(&p.nets)[6..], ["pci.1:0x01", "pci.1:0x02"]);
        }
    }

    /// The q35 bus tree is pve-q35-4.0.cfg + pci.4, in that order.
    #[test]
    fn proxmox_q35_tree() {
        let p = plan(&hw(PciLayout::ProxmoxQ35, 1), &[], true);
        assert_eq!(
            p.buses,
            [
                "pcie-root-port,id=ich9-pcie-port-1,x-speed=16,x-width=32,multifunction=on,bus=pcie.0,addr=0x1c.0,port=1,chassis=1",
                "pcie-root-port,id=ich9-pcie-port-2,x-speed=16,x-width=32,multifunction=on,bus=pcie.0,addr=0x1c.1,port=2,chassis=2",
                "pcie-root-port,id=ich9-pcie-port-3,x-speed=16,x-width=32,multifunction=on,bus=pcie.0,addr=0x1c.2,port=3,chassis=3",
                "pcie-root-port,id=ich9-pcie-port-4,x-speed=16,x-width=32,multifunction=on,bus=pcie.0,addr=0x1c.3,port=4,chassis=4",
                "i82801b11-bridge,id=pcidmi,bus=pcie.0,addr=0x1e",
                "pci-bridge,id=pci.0,chassis_nr=1,bus=pcidmi,addr=0x1",
                "pci-bridge,id=pci.1,chassis_nr=2,bus=pcidmi,addr=0x2",
                "pci-bridge,id=pci.2,chassis_nr=3,bus=pcidmi,addr=0x3",
                "pci-bridge,id=pci.3,chassis_nr=4,bus=pcidmi,addr=0x4",
                "pci-bridge,id=pci.4,chassis_nr=4,bus=pci.1,addr=0x1c",
            ]
        );
    }

    #[test]
    fn proxmox_i440fx_tree() {
        let p = plan(&hw(PciLayout::ProxmoxI440fx, 1), &[disk("virtio")], true);
        assert_eq!(
            p.buses,
            [
                "pci-bridge,id=pci.1,chassis_nr=1,bus=pci.0,addr=0x1e",
                "pci-bridge,id=pci.2,chassis_nr=2,bus=pci.0,addr=0x1f",
                "pci-bridge,id=pci.4,chassis_nr=4,bus=pci.1,addr=0x1c",
            ]
        );
        // a virtio-scsi-single disk brings pci.3 at 0x5
        let p = plan(&hw(PciLayout::ProxmoxI440fx, 1), &[disk("scsi")], true);
        assert!(p
            .buses
            .contains(&"pci-bridge,id=pci.3,chassis_nr=3,bus=pci.0,addr=0x05".to_string()));
        assert_eq!(labels(&p.disks), ["pci.3:0x01"]);
    }

    /// The VM the layout was built for: q35, 2 NICs, one virtio-scsi-single
    /// disk, guest agent, a Wi-Fi card on a PCIe root port.
    #[test]
    fn proxmox_q35_router_vm() {
        let mut h = hw(PciLayout::ProxmoxQ35, 2);
        h.guest_agent = true;
        h.hostpci.push(VmHostPci {
            device: "0000:ad:00.0".into(),
            pcie: true,
            ..Default::default()
        });
        let p = plan(&h, &[disk("scsi")], true);
        assert_eq!(labels(&p.nets), ["pci.0:0x12", "pci.0:0x13"]);
        assert_eq!(labels(&p.disks), ["pci.3:0x01"]);
        assert_eq!(p.agent_serial.unwrap().label(), "pci.0:0x08");
        assert_eq!(labels(&p.hostpci), ["ich9-pcie-port-1:0x00"]);
        assert!(check(&h, &[disk("scsi")], true).is_ok());
    }

    #[test]
    fn proxmox_disks_hostpci_and_extra_root_ports() {
        let mut h = hw(PciLayout::ProxmoxQ35, 0);
        h.balloon = true;
        for i in 0..6 {
            h.hostpci.push(VmHostPci {
                device: format!("0000:0{i}:00.0"),
                pcie: i != 1,
                ..Default::default()
            });
        }
        let disks: Vec<VmDisk> = (0..8)
            .map(|_| disk("virtio"))
            .chain([disk("sata"), disk("scsi"), disk("ide")])
            .collect();
        let p = plan(&h, &disks, true);
        assert_eq!(
            labels(&p.disks),
            [
                "pci.0:0x0a",
                "pci.0:0x0b",
                "pci.0:0x0c",
                "pci.0:0x0d",
                "pci.0:0x0e",
                "pci.0:0x0f",
                "pci.2:0x01",
                "pci.2:0x02",
                "",
                "pci.3:0x01",
                ""
            ]
        );
        assert_eq!(p.ahci.unwrap().label(), "pci.0:0x07");
        assert_eq!(p.balloon.unwrap().label(), "pci.0:0x03");
        assert_eq!(
            labels(&p.hostpci),
            [
                "ich9-pcie-port-1:0x00",
                "pci.0:0x11",
                "ich9-pcie-port-3:0x00",
                "ich9-pcie-port-4:0x00",
                "ich9-pcie-port-5:0x00",
                "ich9-pcie-port-6:0x00"
            ]
        );
        assert!(p
            .buses
            .iter()
            .any(|b| b.starts_with("pcie-root-port,id=ich9-pcie-port-5,addr=0x10.0,")));
        assert!(p
            .buses
            .iter()
            .any(|b| b.starts_with("pcie-root-port,id=ich9-pcie-port-6,addr=0x10.1,")));
        assert!(check(&h, &disks, true).is_ok());
    }

    /// Explicit positions win; a NIC pinned without a layout keeps the
    /// Proxmox tree of its machine (VMs imported before `pci_layout`).
    #[test]
    fn explicit_and_implicit() {
        let mut h = hw(PciLayout::Horcrux, 2);
        h.machine = MachineType::Q35;
        h.nets[1].pci_slot = Some(0x15);
        let p = plan(&h, &[], true);
        assert_eq!(p.layout, PciLayout::ProxmoxQ35);
        assert_eq!(labels(&p.nets), ["pci.0:0x12", "pci.0:0x15"]);
        // ARM: root bus
        let p = plan(&h, &[], false);
        assert_eq!(p.layout, PciLayout::Horcrux);
        assert_eq!(labels(&p.nets), ["", "pcie.0:0x15"]);
        // explicit disk position
        let mut d = disk("scsi");
        d.pci_bus = Some(3);
        d.pci_slot = Some(7);
        let p = plan(&hw(PciLayout::ProxmoxQ35, 0), &[d], true);
        assert_eq!(labels(&p.disks), ["pci.3:0x07"]);
    }

    #[test]
    fn check_rejects_conflicts_and_mismatches() {
        let mut h = hw(PciLayout::ProxmoxQ35, 2);
        h.nets[0].pci_slot = Some(0x12);
        h.nets[1].pci_slot = Some(0x12);
        assert!(check(&h, &[], true)
            .unwrap_err()
            .contains("already taken by net0"));
        // an unpinned card moves past a pinned one
        h.nets[0].pci_slot = None;
        assert_eq!(
            labels(&plan(&h, &[], true).nets),
            ["pci.0:0x13", "pci.0:0x12"]
        );
        assert!(check(&h, &[], true).is_ok());
        let mut h = hw(PciLayout::ProxmoxQ35, 1);
        h.machine = MachineType::I440fx;
        assert!(check(&h, &[], true)
            .unwrap_err()
            .contains("needs machine type q35"));
        assert!(check(&hw(PciLayout::ProxmoxQ35, 1), &[], false).is_err());
        // bridge pci.3 owns i440FX slot 5
        let mut h = hw(PciLayout::ProxmoxI440fx, 1);
        h.nets[0].pci_slot = Some(5);
        assert!(check(&h, &[disk("scsi")], true)
            .unwrap_err()
            .contains("bridge pci.3"));
        assert!(check(&h, &[disk("virtio")], true).is_ok());
        // pci.4 slot 0x1c of pci.1
        let mut h = hw(PciLayout::ProxmoxQ35, 1);
        h.nets[0].pci_bus = Some(1);
        h.nets[0].pci_slot = Some(0x1c);
        assert!(check(&h, &[], true).unwrap_err().contains("bridge pci.4"));
        let mut d = disk("sata");
        d.pci_slot = Some(9);
        assert!(check(&hw(PciLayout::ProxmoxQ35, 0), &[d], true).is_err());
        let mut d = disk("virtio");
        d.pci_slot = Some(9);
        assert!(check(&hw(PciLayout::Horcrux, 0), &[d.clone()], false)
            .unwrap_err()
            .contains("Proxmox"));
        d.pci_bus = Some(5);
        assert!(check(&hw(PciLayout::ProxmoxQ35, 0), &[d], true)
            .unwrap_err()
            .contains("pci.5"));
    }

    #[test]
    fn layout_serde_names() {
        for (l, s) in [
            (PciLayout::Horcrux, "\"horcrux\""),
            (PciLayout::ProxmoxQ35, "\"proxmox-q35\""),
            (PciLayout::ProxmoxI440fx, "\"proxmox-i440fx\""),
        ] {
            assert_eq!(serde_json::to_string(&l).unwrap(), s);
            assert_eq!(serde_json::from_str::<PciLayout>(s).unwrap(), l);
            assert_eq!(format!("\"{}\"", l.as_str()), s);
        }
    }
}
