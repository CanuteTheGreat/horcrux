//! Common types and utilities shared between horcrux-api and horcrux-ui

pub mod auth;
pub mod buildinfo;
pub mod cloudinit;
pub mod console;
pub mod guest_secrets;
#[cfg(target_os = "linux")]
pub mod helper_guard;
#[cfg(target_os = "linux")]
pub mod host_info;
pub mod import_schema;
#[cfg(not(target_arch = "wasm32"))]
pub mod job_lock;
pub mod lxc;
pub mod memory;
pub mod os_type;
pub use os_type::OsKind;
pub mod domain;
pub mod durable;
pub mod package_update;
pub mod pci_layout;
pub mod pentest;
pub mod power_ops;
pub mod redact;
pub mod remote_play;
#[cfg(target_os = "linux")]
pub mod runtime_socket;
pub mod sandbox;
pub mod security;
pub mod security_activity;
pub mod system_logs;
pub mod wslimits;

pub use lxc::{
    LxcCatalogEntry, LxcFeatures, LxcMount, LxcNet, LxcOptions, LxcSnapshot, LxcTemplate,
};

use serde::{Deserialize, Serialize};

/// Virtual machine hypervisor type
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum VmHypervisor {
    Qemu,  // QEMU/KVM
    Lxd,   // LXD (can do VMs)
    Incus, // Incus (LXD fork)
}

/// CPU architecture for VMs
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum VmArchitecture {
    #[serde(rename = "x86_64")]
    X86_64, // amd64
    #[serde(rename = "aarch64")]
    Aarch64, // arm64
    #[serde(rename = "riscv64")]
    Riscv64, // risc-v 64-bit
    #[serde(rename = "ppc64le")]
    Ppc64le, // powerpc 64-bit little-endian
}

impl Default for VmArchitecture {
    fn default() -> Self {
        // Default to host architecture
        match std::env::consts::ARCH {
            "x86_64" => VmArchitecture::X86_64,
            "aarch64" => VmArchitecture::Aarch64,
            "riscv64" => VmArchitecture::Riscv64,
            "powerpc64" => VmArchitecture::Ppc64le,
            _ => VmArchitecture::X86_64,
        }
    }
}

/// Virtual machine disk configuration
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct VmDisk {
    pub path: String,
    pub size_gb: u64,
    /// Bus the guest sees the disk on: "virtio" (virtio-blk), "scsi"
    /// (virtio-scsi), "sata" (AHCI), "ide", or "default" = QEMU's default
    /// interface for the machine (IDE on x86 PC): what every disk got
    /// before buses were configurable, kept for those VMs so their guests
    /// still find their disks.
    pub disk_type: String,
    /// Host cache mode: "none", "writethrough", "writeback", "directsync",
    /// "unsafe". Empty = QEMU's default (writeback).
    pub cache: String,
    /// Pass guest TRIM/UNMAP through to the image (frees space in qcow2).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub discard: bool,
    /// Report the disk to the guest as an SSD (non-rotational); not on virtio-blk.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub ssd: bool,
    /// Give the disk its own I/O thread (virtio / virtio-scsi only).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub iothread: bool,
    /// Storage pool (id) the image lives in; `None` = the node's VM
    /// storage directory. Chosen at create / add-disk time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub storage: Option<String>,
    /// I/O limits (QEMU block throttling); unset = unlimited.
    #[serde(default, skip_serializing_if = "DiskThrottle::is_none")]
    pub throttle: DiskThrottle,
    /// Guest PCI slot of the disk's own PCI function (the virtio-blk device,
    /// or the disk's virtio-scsi controller) behind the Proxmox bridge
    /// `pci_bus`; virtio and scsi disks with a Proxmox `pci_layout` only.
    /// Unset = the layout's position for the disk's index (see
    /// `pci_layout`). Keeps `/dev/disk/by-path` names of a moved VM.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "de_pci_slot"
    )]
    pub pci_slot: Option<u8>,
    /// Proxmox PCI bridge (`pci.N`, 0-4) of `pci_slot`; unset = 0.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pci_bus: Option<u8>,
    /// The disk is a LUKS volume (QEMU `format=luks`) and this file holds its key (a QEMU `secret` object reads it at
    /// start). Used for the encrypted home volume of an Occlumency domain; unset for every other disk.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub luks_key_file: Option<String>,
}

/// Per-disk I/O limits (`VmDisk::throttle`): bytes/s and operations/s,
/// read and write separately (Proxmox `mbps_rd`/`mbps_wr`/`iops_rd`/`iops_wr`).
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct DiskThrottle {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bps_rd: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bps_wr: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub iops_rd: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub iops_wr: Option<u64>,
}

impl DiskThrottle {
    pub fn is_none(&self) -> bool {
        *self == DiskThrottle::default()
    }

    /// Largest accepted limit (bytes/s or operations/s): far above any real
    /// device and below QEMU's own ceiling (1e15).
    pub const MAX: u64 = 1_000_000_000_000;

    /// Zero means "unlimited" like unset; store it as unset.
    pub fn normalized(self) -> Self {
        let z = |v: Option<u64>| v.filter(|v| *v > 0);
        DiskThrottle {
            bps_rd: z(self.bps_rd),
            bps_wr: z(self.bps_wr),
            iops_rd: z(self.iops_rd),
            iops_wr: z(self.iops_wr),
        }
    }

    pub fn validate(&self, index: usize) -> std::result::Result<(), String> {
        for (k, v, unit) in [
            ("bps_rd", self.bps_rd, "bytes/s"),
            ("bps_wr", self.bps_wr, "bytes/s"),
            ("iops_rd", self.iops_rd, "operations/s"),
            ("iops_wr", self.iops_wr, "operations/s"),
        ] {
            if v.is_some_and(|v| v > Self::MAX) {
                return Err(format!(
                    "disk{index}: throttle {k} must be at most {} {unit} (0 or unset = unlimited)",
                    Self::MAX
                ));
            }
        }
        Ok(())
    }

    /// Limits of QMP `block_set_io_throttle` (0 = unlimited; the total
    /// limits stay 0 because the read/write ones are used); the caller adds
    /// the `device` / `id` member that names the disk.
    pub fn qmp_arguments(&self) -> serde_json::Value {
        serde_json::json!({
            "bps": 0,
            "bps_rd": self.bps_rd.unwrap_or(0),
            "bps_wr": self.bps_wr.unwrap_or(0),
            "iops": 0,
            "iops_rd": self.iops_rd.unwrap_or(0),
            "iops_wr": self.iops_wr.unwrap_or(0),
        })
    }

    /// `throttling.*` options for QEMU's `-drive` (empty when unlimited).
    pub fn drive_opts(&self) -> String {
        let mut s = String::new();
        for (k, v) in [
            ("bps-read", self.bps_rd),
            ("bps-write", self.bps_wr),
            ("iops-read", self.iops_rd),
            ("iops-write", self.iops_wr),
        ] {
            if let Some(v) = v.filter(|v| *v > 0) {
                s.push_str(&format!(",throttling.{k}={v}"));
            }
        }
        s
    }
}

/// Disk buses a VM disk can use (`VmDisk::disk_type`).
pub const DISK_BUSES: [&str; 5] = ["virtio", "scsi", "sata", "ide", "default"];

/// Host cache modes a VM disk can use (`VmDisk::cache`, "" = default).
pub const DISK_CACHE_MODES: [&str; 6] = [
    "",
    "none",
    "writethrough",
    "writeback",
    "directsync",
    "unsafe",
];

/// Most disks one VM can have.
pub const MAX_VM_DISKS: usize = 16;

impl VmDisk {
    /// Check bus/cache/option combinations QEMU would refuse or ignore.
    pub fn validate(&self, index: usize) -> std::result::Result<(), String> {
        if !DISK_BUSES.contains(&self.disk_type.as_str()) {
            return Err(format!(
                "disk{index}: bus must be one of {}",
                DISK_BUSES.join(", ")
            ));
        }
        if !DISK_CACHE_MODES.contains(&self.cache.as_str()) {
            return Err(format!(
                "disk{index}: cache must be one of none, writethrough, writeback, directsync, unsafe"
            ));
        }
        if self.ssd && matches!(self.disk_type.as_str(), "virtio" | "default") {
            return Err(format!(
                "disk{index}: SSD emulation needs the scsi, sata or ide bus (virtio-blk has no rotation rate)"
            ));
        }
        if self.iothread && !matches!(self.disk_type.as_str(), "virtio" | "scsi") {
            return Err(format!(
                "disk{index}: an I/O thread needs the virtio or scsi bus"
            ));
        }
        if self.discard && self.disk_type == "default" {
            return Err(format!(
                "disk{index}: pick a bus to use discard (the legacy default bus has no options)"
            ));
        }
        self.throttle.validate(index)?;
        if !self.throttle.is_none() && self.disk_type == "default" {
            return Err(format!(
                "disk{index}: pick a bus to use I/O limits (the legacy default bus has no options)"
            ));
        }
        Ok(())
    }
}

/// Virtual machine configuration
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VmConfig {
    pub id: String,
    pub name: String,
    pub hypervisor: VmHypervisor,
    pub memory: u64, // Memory in MB
    pub cpus: u32,
    pub disk_size: u64, // Disk size in GB (legacy, kept for compatibility)
    pub status: VmStatus,
    #[serde(default)]
    pub architecture: VmArchitecture, // CPU architecture
    #[serde(default)]
    pub disks: Vec<VmDisk>, // Disk configurations
    /// Graphical console, video card and sound (defaults: VNC, std VGA, no sound).
    #[serde(default)]
    pub display: VmDisplay,
    /// Network cards, CD-ROM (ISO) and boot order (QEMU VMs).
    #[serde(default)]
    pub hardware: VmHardware,
}

/// Emulated network card model.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum NicModel {
    /// Paravirtual (best performance; Linux guests, Windows with virtio drivers).
    #[default]
    Virtio,
    /// Intel e1000 (works without drivers in almost every OS installer).
    E1000,
    /// Intel 82574 e1000e (the model Windows 10/11 and virt-manager guests are installed with; keeps their drivers and licence/BitLocker hardware binding).
    E1000e,
    /// Realtek RTL8139 (very old guests).
    Rtl8139,
    /// VMware vmxnet3 (guests imported from ESXi).
    Vmxnet3,
}

impl NicModel {
    /// QEMU `-device` driver name.
    pub fn qemu_device(&self) -> &'static str {
        match self {
            NicModel::Virtio => "virtio-net-pci",
            NicModel::E1000 => "e1000",
            NicModel::E1000e => "e1000e",
            NicModel::Rtl8139 => "rtl8139",
            NicModel::Vmxnet3 => "vmxnet3",
        }
    }
}

/// How a VM network card reaches the network.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum NicAttach {
    /// A tap device plugged into a host Linux bridge (`VmNic::bridge`).
    #[default]
    Bridge,
    /// A macvtap device (bridge mode) directly on a host network interface
    /// (`VmNic::bridge` names that interface, e.g. the wired uplink). The
    /// guest gets its own MAC on that LAN without turning the host's uplink
    /// into a bridge, so the host's own address and connections are never
    /// touched. As with every macvtap setup, the host itself and the guest
    /// can't talk to each other directly (other machines and other macvtap
    /// guests on the same interface can). Wired interfaces only: Wi-Fi
    /// access points drop frames from a second MAC.
    Macvtap,
}

impl NicAttach {
    pub fn is_bridge(&self) -> bool {
        *self == NicAttach::Bridge
    }
}

/// How the host's macvtap device of a NIC learns which multicast groups the
/// guest listens on. A macvtap device only passes the multicast frames its
/// own filter lists, and the kernel knows nothing of the guest's groups:
/// without them the guest never sees IPv6 neighbour solicitations for its
/// global addresses (solicited-node groups) and v6 stops working.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum MacvtapMulticast {
    /// Follow the guest's own receive filter (QEMU's `NIC_RX_FILTER_CHANGED`
    /// event and `query-rx-filter`, the way libvirt does with
    /// trustGuestRxFilters); the device passes all multicast until the
    /// guest has reported once.
    #[default]
    Follow,
    /// Pass all multicast to the guest (`allmulticast on`), whatever it
    /// subscribed to: the fallback for a guest NIC that never reports a
    /// filter.
    All,
}

impl MacvtapMulticast {
    pub fn is_default(&self) -> bool {
        *self == MacvtapMulticast::Follow
    }
}

/// One VM network card: a tap device on a host Linux bridge, or a macvtap
/// device directly on a host interface (see `attach`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct VmNic {
    #[serde(default)]
    pub model: NicModel,
    /// Host bridge the NIC's tap device is attached to (e.g. vmbr0, br0);
    /// with `attach: macvtap` the host interface the macvtap device sits on
    /// (e.g. eth0).
    pub bridge: String,
    /// Bridge (default) or macvtap on a host interface.
    #[serde(default, skip_serializing_if = "NicAttach::is_bridge")]
    pub attach: NicAttach,
    /// MAC address; generated (locally administered) and stored when unset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mac: Option<String>,
    /// VLAN tag (the tap's PVID; the bridge must be VLAN-aware).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vlan: Option<u16>,
    /// Bandwidth cap in Mbit/s, applied to the tap in both directions
    /// (`tc`) when the VM starts; unset = unlimited.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rate_mbps: Option<u32>,
    /// Explicit MTU the guest's card is told to use (QEMU `host_mtu`, the
    /// virtio-net MTU feature); unset = the guest's own default. Bridged
    /// virtio cards only, `NIC_MTU_MIN`-`NIC_MTU_MAX`, and never above the
    /// bridge's own MTU or the tap default of 1500 (Horcrux never changes a
    /// host link's MTU). Applies at the next cold start.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mtu: Option<u16>,
    /// Queue pairs of the guest's virtio card (multiqueue): the host tap gets
    /// this many queues, QEMU `mq=on` and `vectors=2*N+2`. Unset = one queue
    /// pair, exactly as before. Bridged virtio cards only, of a stopped VM,
    /// `NIC_QUEUES_MIN`-`NIC_QUEUES_MAX` and never above the VM's vCPUs. The
    /// guest driver decides how many it uses (Linux: up to the vCPU count by
    /// itself; `ethtool -L` changes it).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub queues: Option<u8>,
    /// macvtap only: how the device's multicast filter is kept (follow the
    /// guest's receive filter, or pass all multicast).
    #[serde(default, skip_serializing_if = "MacvtapMulticast::is_default")]
    pub macvtap_multicast: MacvtapMulticast,
    /// PCI slot of the card on the machine's root bus (bus 0, function 0),
    /// e.g. 18 (0x12). Unset = QEMU picks the next free slot. The guest's
    /// predictable interface name (`enp0s18`) and anything derived from the
    /// PCI path (a systemd-networkd DHCP client-id IAID) follow this slot, so
    /// a VM moved from another hypervisor keeps its network identity when
    /// the slot is kept (the Proxmox importer does this: net0 = 0x12, ...).
    /// PCI slot of the card, function 0: on x86 a pinned card (or a
    /// `pci_layout` of `proxmox-q35`/`proxmox-i440fx`) puts the VM on Proxmox
    /// VE's PCI bus tree, and the slot is on its bridge `pci_bus`; on ARM
    /// `virt` it is on the root bus. E.g. 18 (0x12). Unset = the layout's
    /// position for the card's index (Proxmox: net0 = 0x12, ...) or, with
    /// the Horcrux layout, the next free slot. The guest's predictable
    /// interface name (`ens18`/`enp6s18`) and anything derived from the
    /// PCI path (a systemd-networkd DHCP client-id IAID) follow it, so a VM
    /// moved from another hypervisor keeps its network identity.
    /// Accepted in JSON as a number or a string (`"0x12"`, `"18"`,
    /// `"00:12.0"`).
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "de_pci_slot"
    )]
    pub pci_slot: Option<u8>,
    /// Proxmox PCI bridge the card sits behind: unset/0 = `pci.0` (bus 0 on
    /// i440FX/ARM `virt`; the bridge `pci.0` behind the DMI-to-PCI bridge on
    /// q35), 1-4 = the bridges `pci.1`-`pci.4` (the Horcrux layout of ARM
    /// VMs has only `pci.1`). Needs `pci_slot`; behind a bridge the slot is
    /// 1-31. Proxmox seats net6 and up on `pci.1` (net6 = slot 1, ...).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pci_bus: Option<u8>,
}

/// Highest PCI bridge number a NIC can sit behind (Proxmox's `pci.0`-
/// `pci.4`; the Horcrux layout only has `pci.1`, see `pci_layout::check`).
pub const NIC_PCI_BUS_MAX: u8 = pci_layout::PROXMOX_PCI_BUS_MAX;
/// Slots of a PCI bridge (`pci.1`) a NIC can be pinned to.
pub const NIC_PCI_BRIDGE_SLOT_MIN: u8 = 1;
pub const NIC_PCI_BRIDGE_SLOT_MAX: u8 = 0x1f;

/// Lowest and highest root-bus PCI slot a NIC can be pinned to: slots 0-2
/// belong to the host bridge, the chipset and the display adapter, and the
/// top slots (0x1d-0x1f) to the chipset's own functions.
pub const NIC_PCI_SLOT_MIN: u8 = 3;
pub const NIC_PCI_SLOT_MAX: u8 = 0x1c;

/// Parse a NIC PCI slot: `0x12` (hex), `18` (decimal: only the `0x` prefix
/// or the `bus:slot.fn` form is hex), or `00:12.0` (as `lspci` prints it:
/// bus must be 00, slot in hex, function 0).
pub fn parse_pci_slot(s: &str) -> std::result::Result<u8, String> {
    let t = s.trim();
    let bad = || format!("invalid PCI slot {s:?} (use 0x12, 18 or 00:12.0)");
    let v = if let Some(h) = t.strip_prefix("0x").or_else(|| t.strip_prefix("0X")) {
        u8::from_str_radix(h, 16).map_err(|_| bad())?
    } else if t.contains(':') || t.contains('.') {
        let t = t.strip_prefix("0000:").unwrap_or(t);
        let (bus, rest) = t.split_once(':').ok_or_else(bad)?;
        let (slot, func) = rest.split_once('.').ok_or_else(bad)?;
        if u8::from_str_radix(bus, 16).map_err(|_| bad())? != 0 {
            return Err(format!(
                "PCI slot {s:?}: only bus 00 (the root bus) is supported"
            ));
        }
        if func != "0" {
            return Err(format!("PCI slot {s:?}: only function 0 is supported"));
        }
        u8::from_str_radix(slot, 16).map_err(|_| bad())?
    } else {
        t.parse::<u8>().map_err(|_| bad())?
    };
    // the bus decides the exact range (`VmHardware::validate`)
    if !(NIC_PCI_BRIDGE_SLOT_MIN..=NIC_PCI_BRIDGE_SLOT_MAX).contains(&v) {
        return Err(format!(
            "PCI slot {v} (0x{v:02x}) is outside {NIC_PCI_BRIDGE_SLOT_MIN}-{NIC_PCI_BRIDGE_SLOT_MAX}"
        ));
    }
    Ok(v)
}

/// Parse the PCI position box of the UI: a slot (`0x12`, see
/// [`parse_pci_slot`]) or `pci.1:0x01` for a slot behind the bridge `pci.1`.
/// Returns `(pci_bus, pci_slot)`.
pub fn parse_nic_pci_pos(s: &str) -> std::result::Result<(Option<u8>, u8), String> {
    match s.trim().split_once(':') {
        Some((b, slot)) if b.trim().starts_with("pci.") => {
            let bus: u8 = b.trim()["pci.".len()..]
                .parse()
                .map_err(|_| format!("invalid PCI bridge {b:?} (pci.1)"))?;
            if bus == 0 {
                return parse_pci_slot(slot).map(|s| (None, s));
            }
            if bus > NIC_PCI_BUS_MAX {
                return Err(format!(
                    "PCI bridge pci.{bus}: only pci.1-pci.{NIC_PCI_BUS_MAX} exist"
                ));
            }
            parse_pci_slot(slot).map(|s| (Some(bus), s))
        }
        _ => parse_pci_slot(s).map(|s| (None, s)),
    }
}

/// The text of [`parse_nic_pci_pos`] for a card.
pub fn format_nic_pci_pos(bus: Option<u8>, slot: u8) -> String {
    match bus.unwrap_or(0) {
        0 => format!("0x{slot:02x}"),
        b => format!("pci.{b}:0x{slot:02x}"),
    }
}

fn de_pci_slot<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> std::result::Result<Option<u8>, D::Error> {
    use serde::de::Error;
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Raw {
        N(u64),
        S(String),
    }
    match Option::<Raw>::deserialize(d)? {
        None => Ok(None),
        Some(Raw::N(n)) => u8::try_from(n)
            .map_err(|_| D::Error::custom(format!("invalid PCI slot {n}")))
            .map(Some),
        Some(Raw::S(s)) if s.trim().is_empty() => Ok(None),
        Some(Raw::S(s)) => parse_pci_slot(&s).map(Some).map_err(D::Error::custom),
    }
}

/// The root-bus slot Proxmox VE gives guest NIC `netN`: net0-net5 sit at
/// bus 0 slots 0x12-0x17 (`bus=pci.0,addr=0x12` for net0 on the QEMU command
/// line; confirmed against `qm showcmd` of i440fx and q35 guests). net6 and
/// up live on the PCI bridge `pci.1` at slots 1-26 (net6 = 1, net31 = 26;
/// qemu-server `PCI.pm`): returned as `(bridge, slot)`. `None` past net31.
pub fn proxmox_nic_pci_addr(n: u32) -> Option<(u8, u8)> {
    match n {
        0..=5 => Some((0, 0x12 + n as u8)),
        6..=31 => Some((1, (n - 5) as u8)),
        _ => None,
    }
}

/// Highest NIC rate limit accepted (Mbit/s).
pub const MAX_NIC_RATE_MBPS: u32 = 400_000;
/// Guest-side bounds of an explicit NIC MTU: the IPv4 minimum (68; the Linux
/// virtio-net driver ignores a smaller device MTU) and the 16-bit field of
/// QEMU's `host_mtu`.
pub const NIC_MTU_MIN: u16 = 68;
pub const NIC_MTU_MAX: u16 = 65535;
/// MTU of a freshly created tap device (the kernel default). Horcrux does not
/// change a tap's or a bridge's MTU, so this is the ceiling of a NIC MTU.
pub const NIC_TAP_MTU: u16 = 1500;
/// Bounds of an explicit NIC queue-pair count (unset = 1). The ceiling is
/// well inside what a tap (256 queues) and virtio-net accept.
pub const NIC_QUEUES_MIN: u8 = 2;
pub const NIC_QUEUES_MAX: u8 = 16;
/// MSI-X vectors of a multiqueue virtio NIC: one per RX and TX queue, plus config and control.
pub fn nic_queue_vectors(queues: u8) -> u32 {
    2 * u32::from(queues) + 2
}

/// A boot device class, in `VmHardware::boot` order.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum BootDevice {
    Disk,
    Cdrom,
    Net,
}

/// Per-VM hardware beyond CPU/memory/disk/display.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct VmHardware {
    /// Guest OS type chosen at creation (sets the device models and
    /// firmware, see `os_type`); informational afterwards.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub os_type: Option<os_type::OsKind>,
    /// Network cards (net0, net1, ...). Empty = no network at all.
    #[serde(default)]
    pub nets: Vec<VmNic>,
    /// ISO image in the CD-ROM drive (a file from the ISO library); None =
    /// drive empty. Can be changed while the VM runs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cdrom: Option<String>,
    /// More CD-ROM drives with ISOs from the ISO library (x86 only; e.g. the
    /// virtio-win driver ISO next to a Windows installer). Not bootable;
    /// changed with the VM stopped.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extra_cdroms: Vec<String>,
    /// Boot order; empty = disk, then CD-ROM.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub boot: Vec<BootDevice>,
    /// QEMU CPU model (`host`, `max`, `qemu64`, `x86-64-v2-AES`,
    /// `EPYC-v4`, ...). None = QEMU's default for the machine.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu_type: Option<String>,
    /// QEMU CPU feature flags appended to the model (`+aes`, `-pcid`,
    /// `kvm=off`), e.g. the flags of an imported Proxmox `cpu:` line.
    /// Needs `cpu_type`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cpu_flags: Vec<String>,
    /// CPU sockets the VM's CPUs are split over (CPUs = sockets x cores;
    /// must divide the CPU count). None = 1 socket.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sockets: Option<u32>,
    /// Chipset of x86 VMs.
    #[serde(default, skip_serializing_if = "MachineType::is_default")]
    pub machine: MachineType,
    /// Guest PCI bus tree and card positions (`pci_layout` module):
    /// `horcrux` (QEMU's own, the default), or `proxmox-q35` /
    /// `proxmox-i440fx` = exactly the bridges and slots Proxmox VE gives
    /// the same VM, so a moved guest keeps its interface names (`ens18`),
    /// disk by-path links and DHCP identity. Must match `machine`.
    #[serde(default, skip_serializing_if = "PciLayout::is_default")]
    pub pci_layout: PciLayout,
    /// Firmware of x86 VMs: SeaBIOS (legacy BIOS) or OVMF (UEFI, with a
    /// per-VM EFI variable store next to the first disk).
    #[serde(default, skip_serializing_if = "Firmware::is_default")]
    pub firmware: Firmware,
    /// UEFI Secure Boot: the Secure Boot build of OVMF with the vendor keys
    /// enrolled in the VM's variable store (needs `firmware: ovmf`). The
    /// guest's measured-boot state (BitLocker/PCR7) depends on it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub secure_boot: bool,
    /// Emulated TPM 2.0 chip (swtpm; its state lives next to the first disk).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub tpm: bool,
    /// TPM interface model. None = a VM from before the setting existed
    /// (TIS, what it always ran). New VMs get CRB (what libvirt and
    /// virt-manager use for Windows 11); an import keeps the source's model.
    /// Changing it keeps the TPM state: only the device interface differs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tpm_model: Option<TpmModel>,
    /// The VM's TPM has been in use, so its state (keys, BitLocker/Windows
    /// Hello/Entra sealing) MUST exist when the VM starts. A start without
    /// the state is refused instead of silently creating an empty TPM
    /// (`POST /api/vms/:id/tpm/reset` is the explicit way to start over).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub tpm_state_expected: bool,
    /// Memory ballooning (virtio-balloon): the host can take memory back
    /// from the running guest and give it back (`POST /api/vms/:id/balloon`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub balloon: bool,
    /// QEMU guest agent channel (virtio-serial socket on the host); the
    /// agent itself runs in the guest (`qemu-guest-agent`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub guest_agent: bool,
    /// An xHCI USB controller, so host USB devices can be passed through and
    /// hot-plugged. Implied by a non-empty `usb` list.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub usb_controller: bool,
    /// Host USB devices handed to the guest (by vendor:product id).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub usb: Vec<UsbDevice>,
    /// Host PCI devices (GPUs, NICs, NVMe, ...) and mediated devices
    /// (NVIDIA vGPU, Intel GVT-g) handed to the guest through vfio-pci.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hostpci: Vec<VmHostPci>,
    /// Serial ports, virtiofs shares, shared memory, SMBIOS, VM Generation
    /// ID, NUMA and CPU/memory hotplug limits, protection, lock, hookscript.
    #[serde(default, skip_serializing_if = "VmAdvanced::is_default")]
    pub adv: VmAdvanced,
}

/// One edit of a running VM that is applied at its next start.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PendingChange {
    /// The wanted value (`null` = off/unset/removed).
    pub value: serde_json::Value,
    /// When it was made (unix seconds).
    pub since: i64,
    /// Who made it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub by: Option<String>,
}

/// Advanced per-VM settings (see `VmHardware::adv`). Every field is off by
/// default and absent from the stored config until used.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct VmAdvanced {
    /// Extra serial ports: a Unix socket on the host, or a host tty.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub serial: Vec<VmSerialPort>,
    /// Host directories shared into the guest with virtiofs.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub virtiofs: Vec<VmVirtiofs>,
    /// Inter-VM shared memory (ivshmem) backed by `/dev/shm`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ivshmem: Option<VmIvshmem>,
    /// SMBIOS type 1 (system) strings.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub smbios: Option<VmSmbios>,
    /// VM Generation ID GUID (`auto` generates one when saved).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vmgenid: Option<String>,
    /// One NUMA node per CPU socket, memory split evenly.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub numa: bool,
    /// Upper bound for CPU hotplug (`-smp maxcpus`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_cpus: Option<u32>,
    /// Upper bound for memory hotplug in MB (`-m maxmem`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_memory_mb: Option<u64>,
    /// Spare PCIe hot-plug ports of a q35 VM (`pcie-root-port`): each one
    /// takes a disk or network card added while the VM runs. The i440FX
    /// machine hot-plugs without them. Fixed when QEMU starts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hotplug_slots: Option<u32>,
    /// Edits made while the VM ran that wait for its next start, by field
    /// (`memory`, `hardware.machine`, `hardware.nets.1`, ...). Server-managed:
    /// a client replacing the hardware never sets or clears these.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub pending: std::collections::BTreeMap<String, PendingChange>,
    /// Refuse deleting the VM or removing its disks.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub protection: bool,
    /// `manual`: refuse start/stop/delete/config changes until unlocked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lock: Option<String>,
    /// Executable run around the VM's lifecycle: `<vmid> pre-start|post-start|pre-stop|post-stop`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hookscript: Option<String>,
    /// Pin the vCPU threads (and QEMU's own threads) to host CPUs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu_pinning: Option<VmCpuPinning>,
    /// Back guest memory with huge pages (reserved at start, given back at stop).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hugepages: Option<VmHugePages>,
    /// Hyper-V enlightenments for Windows guests (the list is the node
    /// setting `passthrough.hyperv_enlightenments`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub hyperv: bool,
    /// Host keyboards/mice handed to the guest through evdev (`input-linux`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub evdev: Vec<VmEvdev>,
    /// Expose the host CPU's virtualisation extensions (VT-x/AMD-V) to the
    /// guest, so it can run its own hypervisor: Windows VBS / Memory
    /// Integrity (HVCI), Hyper-V, WSL2. Needs nested KVM on the host.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub nested_virt: bool,
    /// Guest physical address width in bits (x86, 32-52). None = automatic:
    /// QEMU's default, capped for VMs with passed-through devices to what
    /// the host IOMMU can map.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub phys_bits: Option<u8>,
    /// Steam Remote Play / Moonlight readiness (network reach, discovery
    /// relay, port forwards, Wake-on-LAN, guest logon settings);
    /// docs/design/gaming-vm.md section 16. None = off.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_play: Option<remote_play::VmRemotePlay>,
}

/// Most evdev input devices one VM can grab.
pub const MAX_VM_EVDEV: usize = 4;

/// CPU pinning of a VM (`VmAdvanced::cpu_pinning`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct VmCpuPinning {
    /// Host CPUs for the vCPU threads: a cpu list (`0-7`, `2,4,6-9`) used
    /// one host CPU per vCPU in order, or `auto` (on a hybrid CPU the
    /// performance cores, otherwise the highest-numbered CPUs; CPU 0 is left
    /// to the host when there are enough CPUs).
    pub vcpus: String,
    /// Host CPUs for QEMU's own threads (I/O, emulator); None or `auto` =
    /// the host CPUs not used by the vCPUs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub emulator: Option<String>,
}

/// Huge-page backing (`VmAdvanced::hugepages`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct VmHugePages {
    /// Page size in KiB: 2048 (2 MiB) or 1048576 (1 GiB).
    #[serde(default = "default_hugepage_kb")]
    pub size_kb: u64,
}

fn default_hugepage_kb() -> u64 {
    2048
}

impl Default for VmHugePages {
    fn default() -> Self {
        Self {
            size_kb: default_hugepage_kb(),
        }
    }
}

/// A host input device handed to the guest (`VmAdvanced::evdev`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct VmEvdev {
    /// `/dev/input/by-id/...-event-kbd` (stable across reboots) or `/dev/input/eventN`.
    pub path: String,
    /// Keyboards: also grab the other evdev devices of this VM, so the
    /// toggle (both Ctrl keys) switches every input between host and guest.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub grab_all: bool,
}

/// Parse a Linux cpu list (`0-3,8,10-11`) into sorted, unique CPU numbers.
pub fn parse_cpu_list(s: &str) -> std::result::Result<Vec<u32>, String> {
    let mut out: Vec<u32> = Vec::new();
    let s = s.trim();
    if s.is_empty() {
        return Err("empty cpu list".into());
    }
    for part in s.split(',') {
        let part = part.trim();
        let num = |x: &str| {
            x.trim()
                .parse::<u32>()
                .map_err(|_| format!("bad cpu list {s:?} (expected e.g. 0-7,10)"))
        };
        match part.split_once('-') {
            Some((a, b)) => {
                let (a, b) = (num(a)?, num(b)?);
                if a > b || b - a > 4096 {
                    return Err(format!("bad cpu range {part:?}"));
                }
                out.extend(a..=b);
            }
            None => out.push(num(part)?),
        }
    }
    out.sort_unstable();
    out.dedup();
    Ok(out)
}

/// Format CPU numbers as a compact cpu list (`0-3,8`).
pub fn format_cpu_list(cpus: &[u32]) -> String {
    let mut v: Vec<u32> = cpus.to_vec();
    v.sort_unstable();
    v.dedup();
    let mut parts: Vec<String> = Vec::new();
    let mut i = 0;
    while i < v.len() {
        let start = v[i];
        let mut end = start;
        while i + 1 < v.len() && v[i + 1] == end + 1 {
            i += 1;
            end = v[i];
        }
        parts.push(if start == end {
            start.to_string()
        } else {
            format!("{start}-{end}")
        });
        i += 1;
    }
    parts.join(",")
}

impl VmAdvanced {
    pub fn is_default(&self) -> bool {
        *self == VmAdvanced::default()
    }
}

/// Why a VM's QEMU process ended without being asked to (`GET
/// /api/vms/:id/last-exit`): read from QEMU's own log when the start path
/// or the status check finds the process gone. Cleared by the next start.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct VmLastExit {
    /// RFC 3339 time the exit was noticed.
    pub at: String,
    /// One line for people: QEMU's first error message.
    pub reason: String,
    /// QEMU's error lines (at most a few), oldest first.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub lines: Vec<String>,
    /// The process ended within the start check (the start was refused).
    #[serde(default)]
    pub during_start: bool,
    /// The VM has passed-through devices (the UI points at removing them).
    #[serde(default)]
    pub has_passthrough: bool,
    /// QEMU's log file on the node, for the full text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub log: Option<String>,
}

/// An extra serial port of a VM.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct VmSerialPort {
    /// Host tty to pass through (`/dev/ttyUSB0`); None = a Unix socket
    /// `<disk>.serialN.sock` on the host.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device: Option<String>,
}

/// A host directory shared with the guest (`mount -t virtiofs <tag> /mnt`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct VmVirtiofs {
    pub tag: String,
    pub path: String,
}

/// Shared memory device; VMs using the same `name` see the same memory.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct VmIvshmem {
    pub name: String,
    /// Power of two, 1-1024.
    pub size_mb: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct VmSmbios {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manufacturer: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub product: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub serial: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub family: Option<String>,
    /// System UUID (keeps a guest's identity when it is moved from another
    /// hypervisor: licences, management agents, machine-bound keys).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uuid: Option<String>,
}

pub const MAX_VM_SERIAL: usize = 4;
pub const MAX_VM_VIRTIOFS: usize = 4;

fn safe_path(what: &str, p: &str) -> std::result::Result<(), String> {
    let ok = p.starts_with('/')
        && !p.split('/').any(|seg| seg == "..")
        && p.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'/' | b'_' | b'.' | b'-' | b'+'));
    if ok {
        Ok(())
    } else {
        Err(format!(
            "{what} {p:?}: an absolute path of letters, digits and / _ . - + (no ..)"
        ))
    }
}

impl VmAdvanced {
    /// Everything that doesn't need the host. `cpus`/`sockets` are the VM's.
    pub fn validate(
        &self,
        arch: &VmArchitecture,
        cpus: u32,
        sockets: Option<u32>,
    ) -> std::result::Result<(), String> {
        let x86 = *arch == VmArchitecture::X86_64;
        if self.serial.len() > MAX_VM_SERIAL {
            return Err(format!("at most {MAX_VM_SERIAL} extra serial ports"));
        }
        let mut hosts: Vec<&String> = Vec::new();
        for p in &self.serial {
            if let Some(d) = &p.device {
                safe_path("serial device", d)?;
                if !d.starts_with("/dev/tty") {
                    return Err(format!("serial device {d:?} must be a /dev/tty* device"));
                }
                if hosts.contains(&d) {
                    return Err(format!("serial device {d} is listed twice"));
                }
                hosts.push(d);
            }
        }
        if self.virtiofs.len() > MAX_VM_VIRTIOFS {
            return Err(format!("at most {MAX_VM_VIRTIOFS} virtiofs shares"));
        }
        let mut tags: Vec<&String> = Vec::new();
        for v in &self.virtiofs {
            let ok = !v.tag.is_empty()
                && v.tag.len() <= 36
                && v.tag
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'));
            if !ok {
                return Err(format!(
                    "virtiofs tag {:?}: 1-36 letters, digits, _ and -",
                    v.tag
                ));
            }
            if tags.contains(&&v.tag) {
                return Err(format!("virtiofs tag {} is used twice", v.tag));
            }
            tags.push(&v.tag);
            safe_path("virtiofs path", &v.path)?;
            if v.path == "/" {
                return Err("sharing / with a guest is not allowed".into());
            }
        }
        if !self.virtiofs.is_empty() && !x86 {
            return Err("virtiofs is offered for x86_64 guests".into());
        }
        if let Some(p) = &self.cpu_pinning {
            let want = u64::from(self.max_cpus.unwrap_or(cpus).max(cpus));
            if p.vcpus.trim() != "auto" {
                let list =
                    parse_cpu_list(&p.vcpus).map_err(|e| format!("cpu_pinning.vcpus: {e}"))?;
                if (list.len() as u64) < want {
                    return Err(format!(
                        "cpu_pinning.vcpus lists {} host CPUs for {want} vCPUs: give one host CPU per vCPU",
                        list.len()
                    ));
                }
            }
            if let Some(e) = &p.emulator {
                if e.trim() != "auto" {
                    parse_cpu_list(e).map_err(|e| format!("cpu_pinning.emulator: {e}"))?;
                }
            }
        }
        if let Some(h) = &self.hugepages {
            if !matches!(h.size_kb, 2048 | 1048576) {
                return Err("hugepages.size_kb must be 2048 (2 MiB) or 1048576 (1 GiB)".into());
            }
            if !x86 {
                return Err("huge pages are offered for x86_64 guests".into());
            }
        }
        if self.hyperv && !x86 {
            return Err("Hyper-V enlightenments are for x86_64 guests".into());
        }
        if self.nested_virt && !x86 {
            return Err("nested virtualisation is offered for x86_64 guests".into());
        }
        if let Some(b) = self.phys_bits {
            if !x86 {
                return Err("phys_bits is offered for x86_64 guests".into());
            }
            if !(32..=52).contains(&b) {
                return Err("phys_bits must be 32-52".into());
            }
        }
        if let Some(rp) = &self.remote_play {
            rp.validate()?;
        }
        if self.evdev.len() > MAX_VM_EVDEV {
            return Err(format!("at most {MAX_VM_EVDEV} evdev input devices"));
        }
        let mut evs: Vec<&String> = Vec::new();
        for e in &self.evdev {
            safe_path("evdev device", &e.path)?;
            if !e.path.starts_with("/dev/input/") {
                return Err(format!(
                    "evdev device {:?} must be under /dev/input/",
                    e.path
                ));
            }
            if evs.contains(&&e.path) {
                return Err(format!("evdev device {} is listed twice", e.path));
            }
            evs.push(&e.path);
        }
        if let Some(i) = &self.ivshmem {
            let ok = !i.name.is_empty()
                && i.name.len() <= 32
                && i.name
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
            if !ok {
                return Err("ivshmem name: 1-32 lower-case letters, digits and -".into());
            }
            if !(1..=1024).contains(&i.size_mb) || !i.size_mb.is_power_of_two() {
                return Err("ivshmem size must be a power of two, 1-1024 MB".into());
            }
        }
        if let Some(sm) = &self.smbios {
            for (what, v) in [
                ("manufacturer", &sm.manufacturer),
                ("product", &sm.product),
                ("version", &sm.version),
                ("serial", &sm.serial),
                ("family", &sm.family),
            ] {
                if let Some(v) = v {
                    if v.len() > 64 || !v.bytes().all(|b| (0x20..0x7f).contains(&b)) {
                        return Err(format!(
                            "SMBIOS {what}: at most 64 printable ASCII characters"
                        ));
                    }
                }
            }
            if sm.uuid.as_deref().is_some_and(|u| !valid_guid(u)) {
                return Err("SMBIOS UUID must be a UUID (8-4-4-4-12 hex digits)".into());
            }
        }
        if let Some(g) = &self.vmgenid {
            if g != "auto" && !valid_guid(g) {
                return Err("VM Generation ID must be a GUID (or auto)".into());
            }
            if !x86 {
                return Err("VM Generation ID is offered for x86_64 guests".into());
            }
        }
        if self.numa && !x86 {
            return Err("NUMA is offered for x86_64 guests".into());
        }
        if let Some(m) = self.max_cpus {
            if !x86 {
                return Err("CPU hotplug is offered for x86_64 guests".into());
            }
            if m < cpus || m > 512 {
                return Err(format!("max CPUs must be {cpus}-512"));
            }
            if let Some(s) = sockets {
                if !m.is_multiple_of(s) {
                    return Err(format!(
                        "max CPUs ({m}) must divide evenly over {s} sockets"
                    ));
                }
            }
        }
        if self.max_memory_mb.is_some() && !x86 {
            return Err("memory hotplug is offered for x86_64 guests".into());
        }
        if let Some(n) = self.hotplug_slots {
            if !x86 || n > 8 {
                return Err("hot-plug slots are 0-8 and for x86_64 guests".into());
            }
        }
        if let Some(l) = &self.lock {
            if l != "manual" {
                return Err("lock must be \"manual\"".into());
            }
        }
        if let Some(h) = &self.hookscript {
            safe_path("hookscript", h)?;
        }
        Ok(())
    }
}

/// `8-4-4-4-12` hex digits.
pub fn valid_guid(g: &str) -> bool {
    let parts: Vec<&str> = g.split('-').collect();
    parts.len() == 5
        && parts
            .iter()
            .zip([8, 4, 4, 4, 12])
            .all(|(p, n)| p.len() == n && p.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// Most extra CD-ROM drives (`VmHardware::extra_cdroms`) one VM can have.
pub const MAX_VM_EXTRA_CDROMS: usize = 3;

/// Most host PCI / mediated devices one VM can get.
pub const MAX_VM_HOSTPCI: usize = 8;

/// A host PCI device or mediated device passed through to a VM.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct VmHostPci {
    /// A PCI address (`0000:01:00.0`, the domain may be left out) of a
    /// device bound to `vfio-pci`, or the UUID of a mediated device
    /// (`/api/gpu/mdev/devices`).
    pub device: String,
    /// The guest's primary VGA adapter (`x-vga=on`); at most one per VM.
    #[serde(default)]
    pub primary_gpu: bool,
    /// Horcrux moves the device (and the other functions of its IOMMU
    /// group, e.g. a GPU's HDMI audio) to `vfio-pci` when the VM starts and
    /// gives it back to its host driver when the VM stops. Off = the device
    /// must already be bound to `vfio-pci`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub managed: bool,
    /// Managed GPU only: allow the hand-off even though a monitor is
    /// connected to this GPU and no other GPU drives one (single-GPU
    /// passthrough: the host loses its local display while the VM runs).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub allow_display_loss: bool,
    /// Proxmox `pcie=1`: with the `proxmox-q35` layout the device sits on
    /// its own PCIe root port (`ich9-pcie-port-N`), as Proxmox seats it;
    /// off = on the PCI bridge `pci.0`. Ignored by the Horcrux layout.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub pcie: bool,
}

/// What a [`VmHostPci::device`] string names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostPciKind {
    /// `DDDD:BB:DD.F`, lower case.
    Pci(String),
    /// A mediated device UUID, lower case.
    Mdev(String),
}

impl VmHostPci {
    /// Parse the device string: a PCI address (domain defaults to 0000) or a
    /// UUID. Nothing else is accepted, so the value is safe to put into a
    /// QEMU `-device` argument and a sysfs path.
    pub fn kind(&self) -> std::result::Result<HostPciKind, String> {
        let d = self.device.trim().to_ascii_lowercase();
        let hex = |s: &str, n: usize| s.len() == n && s.chars().all(|c| c.is_ascii_hexdigit());
        // UUID 8-4-4-4-12
        let parts: Vec<&str> = d.split('-').collect();
        if parts.len() == 5
            && [8usize, 4, 4, 4, 12]
                .iter()
                .zip(&parts)
                .all(|(n, p)| hex(p, *n))
        {
            return Ok(HostPciKind::Mdev(d));
        }
        // [DDDD:]BB:DD.F
        let (domain, rest) = match d.matches(':').count() {
            2 => d.split_once(':').unwrap(),
            1 => ("0000", d.as_str()),
            _ => ("", ""),
        };
        if let Some((bus_dev, func)) = rest.rsplit_once('.') {
            if let Some((bus, dev)) = bus_dev.split_once(':') {
                if hex(domain, 4)
                    && hex(bus, 2)
                    && hex(dev, 2)
                    && func.len() == 1
                    && func.chars().all(|c| ('0'..='7').contains(&c))
                {
                    return Ok(HostPciKind::Pci(format!("{domain}:{bus}:{dev}.{func}")));
                }
            }
        }
        Err(format!(
            "hostpci device {:?} is neither a PCI address (0000:01:00.0) nor a mediated device UUID",
            self.device
        ))
    }
}

/// A host USB device passed through to a VM.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct UsbDevice {
    /// USB vendor id, 4 hex digits (`046d`)
    pub vendor_id: String,
    /// USB product id, 4 hex digits (`c52b`)
    pub product_id: String,
}

impl UsbDevice {
    /// Lower-case, 4-digit ids or an error naming the bad one.
    pub fn normalized(&self) -> std::result::Result<UsbDevice, String> {
        let norm = |what: &str, v: &str| -> std::result::Result<String, String> {
            let v = v.trim().trim_start_matches("0x").to_ascii_lowercase();
            if v.len() == 4 && v.chars().all(|c| c.is_ascii_hexdigit()) {
                Ok(v)
            } else {
                Err(format!(
                    "USB {what} id {v:?} must be 4 hex digits (e.g. 046d)"
                ))
            }
        };
        Ok(UsbDevice {
            vendor_id: norm("vendor", &self.vendor_id)?,
            product_id: norm("product", &self.product_id)?,
        })
    }
}

/// At most this many passed-through USB devices per VM.
pub const MAX_VM_USB: usize = 8;

/// x86 chipset (`-machine`).
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum MachineType {
    /// i440FX + PIIX (QEMU's `pc`): the default, what every OS knows.
    #[default]
    I440fx,
    /// Q35 + ICH9 (QEMU's `q35`): PCIe, AHCI; preferred for UEFI/Windows 11.
    Q35,
}

impl MachineType {
    pub fn is_default(&self) -> bool {
        *self == MachineType::default()
    }
    /// QEMU machine type name.
    pub fn qemu_name(&self) -> &'static str {
        match self {
            MachineType::I440fx => "pc",
            MachineType::Q35 => "q35",
        }
    }
}

/// Guest PCI layout of a VM (`VmHardware::pci_layout`, see the
/// `pci_layout` module).
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "kebab-case")]
pub enum PciLayout {
    /// QEMU's own machine: cards on the root bus at the next free slot.
    #[default]
    Horcrux,
    /// Proxmox VE's q35 tree (pve-q35-4.0.cfg + qemu-server positions).
    ProxmoxQ35,
    /// Proxmox VE's i440FX tree (bridges pci.1-pci.4 + qemu-server positions).
    ProxmoxI440fx,
}

impl PciLayout {
    pub fn is_default(&self) -> bool {
        *self == PciLayout::Horcrux
    }
    pub fn as_str(&self) -> &'static str {
        match self {
            PciLayout::Horcrux => "horcrux",
            PciLayout::ProxmoxQ35 => "proxmox-q35",
            PciLayout::ProxmoxI440fx => "proxmox-i440fx",
        }
    }
    /// Parse [`PciLayout::as_str`] (UI select, CLI).
    pub fn parse(s: &str) -> Option<PciLayout> {
        [
            PciLayout::Horcrux,
            PciLayout::ProxmoxQ35,
            PciLayout::ProxmoxI440fx,
        ]
        .into_iter()
        .find(|l| l.as_str() == s)
    }
    /// The Proxmox layout of a machine type.
    pub fn proxmox_for(machine: MachineType) -> PciLayout {
        match machine {
            MachineType::Q35 => PciLayout::ProxmoxQ35,
            MachineType::I440fx => PciLayout::ProxmoxI440fx,
        }
    }
}

/// Interface model of the emulated TPM.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum TpmModel {
    /// `tpm-tis` (the legacy default of older VMs).
    #[default]
    Tis,
    /// `tpm-crb` (libvirt/virt-manager's choice for Windows 11).
    Crb,
}

impl TpmModel {
    /// QEMU device name on x86 (aarch64 only has `tpm-tis-device`).
    pub fn qemu_device(self, x86: bool) -> &'static str {
        match (self, x86) {
            (_, false) => "tpm-tis-device",
            (TpmModel::Tis, true) => "tpm-tis",
            (TpmModel::Crb, true) => "tpm-crb",
        }
    }
}

impl VmHardware {
    /// The TPM interface this VM runs (legacy VMs: TIS).
    pub fn tpm_model(&self) -> TpmModel {
        self.tpm_model.unwrap_or_default()
    }
}

/// VM firmware.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum Firmware {
    /// SeaBIOS: legacy BIOS boot.
    #[default]
    Seabios,
    /// OVMF (EDK2): UEFI boot.
    Ovmf,
}

impl Firmware {
    pub fn is_default(&self) -> bool {
        *self == Firmware::default()
    }
}

/// Whether `s` is a plausible QEMU CPU model name (`-cpu` value without
/// flags): letters, digits, `-`, `_`, `.`. QEMU itself checks the model exists.
/// A QEMU `-cpu` feature flag: `+name`, `-name` or `name=value`
/// (letters, digits, `-` `_` `.` only; no commas, so a flag can never add
/// another QEMU option).
pub fn valid_cpu_flag(s: &str) -> bool {
    let body = s.strip_prefix(['+', '-']).unwrap_or(s);
    let (name, val) = match body.split_once('=') {
        Some((n, v)) if !s.starts_with(['+', '-']) => (n, Some(v)),
        Some(_) => return false,
        None => (body, None),
    };
    let ok = |t: &str| {
        !t.is_empty()
            && t.len() <= 64
            && t.chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    };
    ok(name) && val.is_none_or(ok)
}

pub fn valid_cpu_type(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 64
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

/// Host tap device name prefix of a VM's network cards: `tap<8 hex>i`
/// (FNV-1a of the VM id; Linux interface names are limited to 15 characters
/// and VM ids are longer). Stable across restarts and builds, so the VM
/// firewall can match all of a VM's NICs with `iifname "<prefix>*"`.
pub fn vm_tap_prefix(vm_id: &str) -> String {
    let mut h: u32 = 0x811c9dc5;
    for b in vm_id.as_bytes() {
        h ^= *b as u32;
        h = h.wrapping_mul(0x01000193);
    }
    format!("tap{h:08x}i")
}

fn fnv32(id: &str) -> u32 {
    let mut h: u32 = 0x811c9dc5;
    for b in id.as_bytes() {
        h ^= *b as u32;
        h = h.wrapping_mul(0x01000193);
    }
    h
}

/// Host-side veth name prefix of a container's network interfaces:
/// `vc<8 hex>i` (FNV-1a of the container id, like the VM taps). Horcrux
/// gives every container NIC a stable host name (LXC `veth.pair`,
/// LXD/Incus `host_name`, Docker/Podman renamed at start), so the
/// container firewall can match exactly that container's traffic with
/// `iifname/oifname "<prefix>*"`.
pub fn ct_veth_prefix(ct_id: &str) -> String {
    format!("vc{:08x}i", fnv32(ct_id))
}

/// Host-side veth of a container's `index`-th interface (`vc<8 hex>i<n>`).
pub fn ct_veth_name(ct_id: &str, index: usize) -> String {
    format!("{}{index}", ct_veth_prefix(ct_id))
}

/// Host tap device of a VM's `index`-th network card (`tap<8 hex>i<n>`).
pub fn vm_tap_name(vm_id: &str, index: usize) -> String {
    format!("{}{index}", vm_tap_prefix(vm_id))
}

/// Most network cards one VM can have.
pub const MAX_VM_NICS: usize = 8;

/// Whether `name` is a valid Linux interface name (1-15 chars, no '/',
/// whitespace or ':').
pub fn valid_ifname(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 15
        && name != "."
        && name != ".."
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

/// Normalize a MAC address to lower-case `aa:bb:cc:dd:ee:ff`, refusing
/// malformed and multicast addresses (a guest NIC needs a unicast MAC).
pub fn normalize_mac(mac: &str) -> std::result::Result<String, String> {
    let parts: Vec<&str> = mac.trim().split([':', '-']).collect();
    if parts.len() != 6 || parts.iter().any(|p| p.len() != 2) {
        return Err(format!("invalid MAC address {mac:?}"));
    }
    let mut bytes = [0u8; 6];
    for (b, p) in bytes.iter_mut().zip(&parts) {
        *b = u8::from_str_radix(p, 16).map_err(|_| format!("invalid MAC address {mac:?}"))?;
    }
    if bytes[0] & 1 == 1 {
        return Err(format!("{mac} is a multicast address"));
    }
    if bytes == [0; 6] {
        return Err("the all-zero MAC address can't be used".into());
    }
    Ok(bytes
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<Vec<_>>()
        .join(":"))
}

impl VmHardware {
    /// The hardware a clone gets: the same cards, ISO and boot order, but
    /// no MAC addresses (new ones are generated, two guests on one network
    /// with the same MAC break each other's connectivity).
    pub fn for_clone(&self) -> VmHardware {
        let mut hw = self.clone();
        for n in &mut hw.nets {
            n.mac = None;
        }
        // A physical device can only belong to one guest.
        hw.usb.clear();
        hw.hostpci.clear();
        // A host tty belongs to one guest; the clone is a different machine
        // (new Generation ID, not locked/protected, no shared memory ties).
        hw.adv.serial.retain(|p| p.device.is_none());
        if hw.adv.vmgenid.is_some() {
            hw.adv.vmgenid = Some("auto".into());
        }
        hw.adv.protection = false;
        hw.adv.lock = None;
        // Edits waiting for the source's next start are the source's.
        hw.adv.pending.clear();
        hw
    }

    /// Check everything that doesn't need the host (bridges and ISO files
    /// are checked by the server).
    pub fn validate(&self) -> std::result::Result<(), String> {
        if self.nets.len() > MAX_VM_NICS {
            return Err(format!("a VM can have at most {MAX_VM_NICS} network cards"));
        }
        let mut macs = Vec::new();
        let mut slots: Vec<(u8, u8)> = Vec::new();
        for (i, n) in self.nets.iter().enumerate() {
            if !valid_ifname(&n.bridge) {
                return Err(format!("net{i}: invalid bridge name {:?}", n.bridge));
            }
            if let Some(v) = n.vlan {
                if !(1..=4094).contains(&v) {
                    return Err(format!("net{i}: VLAN tag must be 1-4094"));
                }
                if n.attach == NicAttach::Macvtap {
                    return Err(format!(
                        "net{i}: a VLAN tag needs a VLAN-aware bridge; a macvtap card takes \
                         the VLAN interface itself (e.g. eth0.20) as its host interface"
                    ));
                }
            }
            if let Some(mtu) = n.mtu {
                if n.model != NicModel::Virtio {
                    return Err(format!(
                        "net{i}: an explicit MTU needs the virtio model (this card is {})",
                        n.model.qemu_device()
                    ));
                }
                if n.attach != NicAttach::Bridge {
                    return Err(format!(
                        "net{i}: an explicit MTU is only supported on a bridged card, not macvtap"
                    ));
                }
                if !(NIC_MTU_MIN..=NIC_MTU_MAX).contains(&mtu) {
                    return Err(format!(
                        "net{i}: MTU must be {NIC_MTU_MIN}-{NIC_MTU_MAX} (leave it empty for the guest default)"
                    ));
                }
                if mtu > NIC_TAP_MTU {
                    return Err(format!(
                        "net{i}: MTU above {NIC_TAP_MTU} is not supported yet (Horcrux does not change a host link's MTU, and a new tap starts at {NIC_TAP_MTU})"
                    ));
                }
            }
            if let Some(q) = n.queues {
                if n.model != NicModel::Virtio {
                    return Err(format!(
                        "net{i}: queues need the virtio model (this card is {})",
                        n.model.qemu_device()
                    ));
                }
                if n.attach != NicAttach::Bridge {
                    return Err(format!(
                        "net{i}: queues are only supported on a bridged card, not macvtap"
                    ));
                }
                if !(NIC_QUEUES_MIN..=NIC_QUEUES_MAX).contains(&q) {
                    return Err(format!(
                        "net{i}: queues must be {NIC_QUEUES_MIN}-{NIC_QUEUES_MAX} (leave it empty for one queue pair)"
                    ));
                }
            }
            if let Some(m) = &n.mac {
                let m = normalize_mac(m).map_err(|e| format!("net{i}: {e}"))?;
                if macs.contains(&m) {
                    return Err(format!("net{i}: MAC {m} is used twice"));
                }
                macs.push(m);
            }
            if let Some(b) = n.pci_bus {
                if b > NIC_PCI_BUS_MAX {
                    return Err(format!(
                        "net{i}: PCI bridge {b} must be 0-{NIC_PCI_BUS_MAX}"
                    ));
                }
                if n.pci_slot.is_none() {
                    return Err(format!("net{i}: pci_bus needs a pci_slot"));
                }
            }
            if let Some(s) = n.pci_slot {
                let bus = n.pci_bus.unwrap_or(0);
                let (lo, hi) = if bus == 0 {
                    (NIC_PCI_SLOT_MIN, NIC_PCI_SLOT_MAX)
                } else {
                    (NIC_PCI_BRIDGE_SLOT_MIN, NIC_PCI_BRIDGE_SLOT_MAX)
                };
                if !(lo..=hi).contains(&s) {
                    return Err(format!(
                        "net{i}: PCI slot {s} (0x{s:02x}) must be {lo}-{hi} (0x{lo:02x}-0x{hi:02x})"
                    ));
                }
                if slots.contains(&(bus, s)) {
                    return Err(format!("net{i}: PCI slot 0x{s:02x} is used by two cards"));
                }
                slots.push((bus, s));
            }
        }
        for (i, d) in self.boot.iter().enumerate() {
            if self.boot[..i].contains(d) {
                return Err(format!("boot device {d:?} is listed twice"));
            }
        }
        if let Some(iso) = &self.cdrom {
            if iso.trim().is_empty() {
                return Err("cdrom: empty ISO path (omit it to leave the drive empty)".into());
            }
        }
        if self.extra_cdroms.len() > MAX_VM_EXTRA_CDROMS {
            return Err(format!(
                "a VM can have at most {MAX_VM_EXTRA_CDROMS} extra CD-ROM drives"
            ));
        }
        for (i, iso) in self.extra_cdroms.iter().enumerate() {
            if iso.trim().is_empty() {
                return Err(format!("extra_cdroms[{i}]: empty ISO path"));
            }
            if self.extra_cdroms[..i].contains(iso) {
                return Err(format!("extra_cdroms: {iso} is listed twice"));
            }
        }
        if let Some(c) = &self.cpu_type {
            if !valid_cpu_type(c) {
                return Err(format!(
                    "cpu type {c:?}: letters, digits, - _ . only (e.g. host, max, x86-64-v2-AES)"
                ));
            }
        }
        for f in &self.cpu_flags {
            if !valid_cpu_flag(f) {
                return Err(format!(
                    "cpu flag {f:?}: +name, -name or name=value (letters, digits, - _ . only)"
                ));
            }
        }
        if !self.cpu_flags.is_empty() && self.cpu_type.is_none() {
            return Err("cpu_flags need a cpu_type".into());
        }
        if let Some(s) = self.sockets {
            if !(1..=16).contains(&s) {
                return Err("sockets must be 1-16".into());
            }
        }
        if self.usb.len() > MAX_VM_USB {
            return Err(format!("a VM can have at most {MAX_VM_USB} USB devices"));
        }
        let mut seen: Vec<UsbDevice> = Vec::new();
        for d in &self.usb {
            let n = d.normalized()?;
            if seen.contains(&n) {
                return Err(format!(
                    "USB device {}:{} is listed twice",
                    n.vendor_id, n.product_id
                ));
            }
            seen.push(n);
        }
        if self.hostpci.len() > MAX_VM_HOSTPCI {
            return Err(format!(
                "a VM can have at most {MAX_VM_HOSTPCI} host PCI devices"
            ));
        }
        let mut kinds: Vec<HostPciKind> = Vec::new();
        for d in &self.hostpci {
            let k = d.kind()?;
            if kinds.contains(&k) {
                return Err(format!("host PCI device {} is listed twice", d.device));
            }
            kinds.push(k);
        }
        if self.hostpci.iter().filter(|d| d.primary_gpu).count() > 1 {
            return Err("only one host PCI device can be the primary GPU".into());
        }
        for d in &self.hostpci {
            if (d.managed || d.allow_display_loss) && !matches!(d.kind()?, HostPciKind::Pci(_)) {
                return Err(format!(
                    "{}: managed hand-off is for PCI devices, not mediated devices",
                    d.device
                ));
            }
            if d.allow_display_loss && !d.managed {
                return Err(format!(
                    "{}: allow_display_loss needs managed: true",
                    d.device
                ));
            }
        }
        Ok(())
    }

    /// Checks that need the VM's architecture and CPU count.
    pub fn validate_for(
        &self,
        arch: &VmArchitecture,
        cpus: u32,
    ) -> std::result::Result<(), String> {
        self.validate()?;
        for (i, n) in self.nets.iter().enumerate() {
            if let Some(q) = n.queues {
                if u32::from(q) > cpus {
                    return Err(format!(
                        "net{i}: {q} queues need at least {q} vCPUs (this VM has {cpus})"
                    ));
                }
            }
        }
        if self.secure_boot && self.firmware != Firmware::Ovmf {
            return Err("Secure Boot needs UEFI (OVMF) firmware".into());
        }
        if let Some(s) = self.sockets {
            // with CPU hotplug the topology covers the maximum
            let total = self.adv.max_cpus.unwrap_or(cpus);
            if !total.is_multiple_of(s) {
                return Err(format!(
                    "{total} CPUs can't be split evenly over {s} sockets"
                ));
            }
        }
        self.adv.validate(arch, cpus, self.sockets)?;
        if !self.extra_cdroms.is_empty() {
            if *arch != VmArchitecture::X86_64 {
                return Err("extra CD-ROM drives are offered for x86_64 VMs".into());
            }
            // i440FX has four IDE places: the CD-ROM, one extra drive and a
            // generated seed/answer-file disc; Q35's AHCI has six ports.
            if self.machine == MachineType::I440fx && self.extra_cdroms.len() > 1 {
                return Err(
                    "the i440FX chipset has room for one extra CD-ROM drive; use the q35 chipset for more"
                        .into(),
                );
            }
        }
        if *arch != VmArchitecture::X86_64 {
            if self.tpm_model() != TpmModel::Tis {
                return Err(
                    "the CRB TPM interface is for x86_64 VMs (this architecture only has TIS)"
                        .into(),
                );
            }
            if !self.machine.is_default() {
                return Err("the q35 chipset is for x86_64 VMs".into());
            }
            if !self.firmware.is_default() {
                return Err("OVMF (UEFI) firmware is offered for x86_64 VMs".into());
            }
        }
        Ok(())
    }
}

/// Remote display protocol a VM's graphical console is served over.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum DisplayProtocol {
    /// Headless: serial console only.
    None,
    /// VNC on 127.0.0.1, reached through the ticketed noVNC WebSocket proxy.
    #[default]
    Vnc,
    /// SPICE (password per VM start), with audio, clipboard agent and USB redirection.
    Spice,
}

/// Emulated video card.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "kebab-case")]
pub enum VideoDevice {
    #[default]
    Std,
    Virtio,
    /// Paravirtual card for SPICE (x86 only).
    Qxl,
    None,
}

/// Emulated sound card. With SPICE the audio travels over SPICE's playback
/// channels; with VNC or no display the card is still present in the guest
/// (audio is not carried by Horcrux's console, but RDP/SPICE/other remote
/// access inside the guest can use it).
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "kebab-case")]
pub enum SoundDevice {
    #[default]
    None,
    IntelHda,
    Ich9IntelHda,
    Ac97,
}

/// Per-VM display settings.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct VmDisplay {
    #[serde(default)]
    pub protocol: DisplayProtocol,
    #[serde(default)]
    pub video: VideoDevice,
    #[serde(default)]
    pub sound: SoundDevice,
    /// x86 VMs with a graphical console get a USB tablet (absolute pointer:
    /// the mouse in the web console is exactly where the guest draws it).
    /// `true` leaves only the relative PS/2 mouse, for old guests without
    /// USB HID support.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub relative_mouse: bool,
    /// Keyboard layout of the VM, as a QEMU keymap name (`en-us` when unset,
    /// `de`, `fr`, `en-gb`, `de-ch`, ...). The VNC server turns the keysyms
    /// the web console sends (including the console's typed "Paste") into
    /// the keys of this layout, so it should match the layout the guest OS
    /// is set to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keyboard_layout: Option<String>,
    /// Add a clipboard agent channel (QEMU `qemu-vdagent` with clipboard
    /// sharing on) to a VNC display, so the console can set the guest's
    /// clipboard. Needs `spice-vdagent` (Linux) or the SPICE guest tools /
    /// virtio-win guest tools (Windows) inside the guest. SPICE displays
    /// always carry the agent channel.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub clipboard_agent: bool,
    /// Record every Horcrux Console session of this VM (opt-in, C5): the
    /// viewer is told, recordings are audited and kept per the node's
    /// `[console.recording]` retention.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub record_console: bool,
}

impl VmDisplay {
    /// Reject combinations QEMU can't do (or that would silently do nothing).
    pub fn validate(&self, arch: &VmArchitecture) -> std::result::Result<(), String> {
        if self.video == VideoDevice::Qxl && *arch != VmArchitecture::X86_64 {
            return Err("The qxl video card is only available on x86_64 guests".into());
        }
        if self.sound != SoundDevice::None && *arch != VmArchitecture::X86_64 {
            return Err("Emulated sound cards are only offered for x86_64 guests".into());
        }
        if let Some(l) = &self.keyboard_layout {
            let ok = (2..=8).contains(&l.len())
                && l.bytes().all(|b| b.is_ascii_lowercase() || b == b'-')
                && !l.starts_with('-')
                && !l.ends_with('-');
            if !ok {
                return Err(format!(
                    "Invalid keyboard layout '{l}': use a QEMU keymap name such as en-us, de, fr or en-gb"
                ));
            }
        }
        if self.protocol != DisplayProtocol::None && self.video == VideoDevice::None {
            return Err("A graphical console needs a video card (or set protocol to none)".into());
        }
        Ok(())
    }
}

/// Virtual machine status
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum VmStatus {
    Running,
    Stopped,
    Paused,
    Unknown,
}

impl std::fmt::Display for VmStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Running => write!(f, "running"),
            Self::Stopped => write!(f, "stopped"),
            Self::Paused => write!(f, "paused"),
            Self::Unknown => write!(f, "unknown"),
        }
    }
}

/// Container runtime type
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum ContainerRuntime {
    Lxc,    // LXC
    Lxd,    // LXD (can do containers)
    Incus,  // Incus (LXD fork, can do containers)
    Docker, // Docker (secondary OCI runtime)
    #[default]
    Podman, // Podman (preferred OCI runtime; daemonless, rootful or rootless)
}

/// OCI-runtime (Docker/Podman) creation options: what a user fills in on
/// the "Create Container" form or what a compose service declares. Every
/// field is optional and omitted from JSON when empty, so older clients
/// that only send id/name/runtime/rootfs keep working unchanged.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct ContainerOptions {
    /// `KEY=value` environment entries.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub env: Vec<String>,
    /// Port publications, `[host_ip:]host_port:container_port[/proto]`
    /// or a bare `container_port`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ports: Vec<String>,
    /// Bind mounts / named volumes, `source:target[:ro|rw]`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub volumes: Vec<String>,
    /// Command (argv) overriding the image's default CMD.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub command: Vec<String>,
    /// Network to attach the container to (default: the runtime's bridge).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub network: Option<String>,
    /// DNS aliases on `network` (compose service names).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub network_aliases: Vec<String>,
}

impl ContainerOptions {
    pub fn is_empty(&self) -> bool {
        self == &Self::default()
    }

    /// Reject malformed entries before they reach a runtime CLI, so a bad
    /// form value is a 400 with a clear message instead of a docker error.
    pub fn validate(&self) -> std::result::Result<(), String> {
        for e in &self.env {
            // `KEY=value`, or a bare `KEY` (value taken from the host, as
            // with `docker run -e KEY` and compose's `KEY:` with no value).
            let key = e.split_once('=').map(|(k, _)| k).unwrap_or(e);
            if key.is_empty() || key.contains(char::is_whitespace) {
                return Err(format!(
                    "invalid environment entry '{e}' (expected KEY=value)"
                ));
            }
        }
        for p in &self.ports {
            let (spec, proto) = match p.rsplit_once('/') {
                Some((s, pr)) => (s, Some(pr)),
                None => (p.as_str(), None),
            };
            if let Some(pr) = proto {
                if !matches!(pr, "tcp" | "udp" | "sctp") {
                    return Err(format!("invalid port protocol in '{p}'"));
                }
            }
            let parts: Vec<&str> = spec.split(':').collect();
            let numeric = |s: &str| s.parse::<u16>().map(|n| n > 0).unwrap_or(false);
            let ok = match parts.as_slice() {
                [c] => numeric(c),
                [h, c] => numeric(h) && numeric(c),
                [ip, h, c] => !ip.is_empty() && numeric(h) && numeric(c),
                _ => false,
            };
            if !ok {
                return Err(format!(
                    "invalid port mapping '{p}' (expected [ip:]host:container[/tcp|udp])"
                ));
            }
        }
        for v in &self.volumes {
            let parts: Vec<&str> = v.split(':').collect();
            let ok = match parts.as_slice() {
                [s, t] => !s.is_empty() && t.starts_with('/'),
                [s, t, m] => !s.is_empty() && t.starts_with('/') && matches!(*m, "ro" | "rw"),
                _ => false,
            };
            if !ok || v.starts_with('-') {
                return Err(format!(
                    "invalid volume '{v}' (expected source:/target[:ro|rw])"
                ));
            }
        }
        if let Some(n) = &self.network {
            if n.is_empty() || n.starts_with('-') {
                return Err(format!("invalid network name '{n}'"));
            }
        }
        Ok(())
    }
}

/// Container configuration
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ContainerConfig {
    pub id: String,
    pub name: String,
    pub runtime: ContainerRuntime,
    pub memory: u64, // Memory in MB
    pub cpus: u32,
    pub rootfs: String, // Path to rootfs or image name for Docker
    pub status: ContainerStatus,
    /// Docker/Podman creation options (env, ports, volumes, command, network).
    #[serde(flatten, default)]
    pub options: ContainerOptions,
    /// RFC 3339 creation time, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_at: Option<String>,
    /// LXC settings (network, mounts, idmap, features, limits); only valid
    /// with the `lxc` runtime.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lxc: Option<LxcOptions>,
}

/// Container status
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum ContainerStatus {
    Running,
    Stopped,
    Paused,
    #[default]
    Unknown,
}

impl std::fmt::Display for ContainerStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Running => write!(f, "running"),
            Self::Stopped => write!(f, "stopped"),
            Self::Paused => write!(f, "paused"),
            Self::Unknown => write!(f, "unknown"),
        }
    }
}

/// API error types
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("Virtual machine not found: {0}")]
    VmNotFound(String),

    #[error("Container not found: {0}")]
    ContainerNotFound(String),

    #[error("Invalid configuration: {0}")]
    InvalidConfig(String),

    #[error("Validation error: {0}")]
    Validation(String),

    #[error("System error: {0}")]
    System(String),

    #[error("IO error: {0}")]
    Io(#[from] std::io::Error),

    #[error("Authentication failed")]
    AuthenticationFailed,

    #[error("Authentication error: {0}")]
    Authentication(String),

    #[error("Conflict: {0}")]
    Conflict(String),

    #[error("Invalid session")]
    InvalidSession,

    // NAS-related errors
    #[error("Resource not found: {0}")]
    NotFound(String),

    #[error("Resource already exists: {0}")]
    AlreadyExists(String),

    #[error("Internal error: {0}")]
    Internal(String),

    /// The feature works, but this node lacks something it needs (a kernel
    /// facility, a delegated cgroup controller, a tool). The API answers 424
    /// with the stable `reason`, what is missing (`message`) and what to do
    /// (`hint`).
    #[error("{message} {hint}")]
    NodeLacks {
        reason: &'static str,
        message: String,
        hint: String,
    },
}

pub type Result<T> = std::result::Result<T, Error>;

/// Cluster status
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClusterStatus {
    pub name: String,
    pub quorum: bool,
    pub nodes: Vec<ClusterNode>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClusterNode {
    pub id: String,
    pub hostname: String,
    pub ip_address: String,
    pub status: NodeStatus,
    pub online: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum NodeStatus {
    Online,
    Offline,
    Unknown,
}

/// Storage types
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StoragePool {
    pub id: String,
    pub name: String,
    pub pool_type: StorageType,
    pub path: String,
    pub size_gb: u64,
    pub used_gb: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum StorageType {
    Lvm,
    Zfs,
    Directory,
    Nfs,
    Ceph,
}

/// Backup types
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BackupInfo {
    pub id: String,
    pub vm_id: String,
    pub backup_type: BackupType,
    pub size_bytes: u64,
    pub created_at: i64,
    pub compression: CompressionType,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum BackupType {
    Full,
    Incremental,
    Differential,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum CompressionType {
    None,
    Gzip,
    Zstd,
    Lz4,
}

/// Monitoring types
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NodeMetrics {
    pub cpu_usage: f64,
    pub memory_total: u64,
    pub memory_used: u64,
    pub disk_total: u64,
    pub disk_used: u64,
    pub network_rx_bytes: u64,
    pub network_tx_bytes: u64,
    pub load_average: f64,
    pub uptime_seconds: u64,
}

/// Alert types
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AlertRule {
    pub name: String,
    pub metric: String,
    pub condition: AlertCondition,
    pub threshold: f64,
    pub severity: AlertSeverity,
    pub enabled: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum AlertCondition {
    GreaterThan,
    LessThan,
    Equals,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum AlertSeverity {
    Critical,
    Warning,
    Info,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Alert {
    pub id: String,
    pub rule_name: String,
    pub target: String,
    pub severity: String,
    pub message: String,
    pub status: String,
    pub fired_at: i64,
}

/// Firewall types
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FirewallRule {
    pub name: String,
    pub action: FirewallAction,
    pub protocol: FirewallProtocol,
    pub source: String,
    pub destination: String,
    pub port: Option<u16>,
    pub enabled: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum FirewallAction {
    Accept,
    Drop,
    Reject,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum FirewallProtocol {
    Tcp,
    Udp,
    Icmp,
    Any,
}

#[cfg(test)]
mod tests {
    #[test]
    fn disk_throttle_qmp_and_normalizing() {
        let t = DiskThrottle {
            bps_rd: Some(104_857_600),
            bps_wr: Some(41_943_040),
            iops_rd: Some(0),
            iops_wr: None,
        };
        assert_eq!(
            t.qmp_arguments(),
            serde_json::json!({"bps": 0, "bps_rd": 104_857_600u64,
                "bps_wr": 41_943_040u64, "iops": 0, "iops_rd": 0, "iops_wr": 0})
        );
        let n = t.normalized();
        assert_eq!(n.iops_rd, None);
        assert_eq!(
            n.drive_opts(),
            ",throttling.bps-read=104857600,throttling.bps-write=41943040"
        );
        // zeros alone mean unlimited: nothing stored, empty QMP limits
        let z = DiskThrottle {
            bps_rd: Some(0),
            ..Default::default()
        }
        .normalized();
        assert!(z.is_none() && z.drive_opts().is_empty());
        let q = z.qmp_arguments();
        assert!(["bps_rd", "bps_wr", "iops_rd", "iops_wr"]
            .iter()
            .all(|k| q[*k] == 0));
    }

    #[test]
    fn disk_throttle_limits_are_bounded() {
        assert!(DiskThrottle::default().validate(0).is_ok());
        let ok = DiskThrottle {
            bps_rd: Some(DiskThrottle::MAX),
            ..Default::default()
        };
        assert!(ok.validate(0).is_ok());
        let bad = DiskThrottle {
            iops_wr: Some(DiskThrottle::MAX + 1),
            ..Default::default()
        };
        let e = bad.validate(2).unwrap_err();
        assert!(e.contains("disk2") && e.contains("iops_wr"), "{e}");
        let mut d = VmDisk {
            size_gb: 1,
            disk_type: "virtio".into(),
            throttle: bad,
            ..Default::default()
        };
        assert!(d.validate(0).is_err());
        d.throttle = ok;
        assert!(d.validate(0).is_ok());
    }

    #[test]
    fn cpu_flags_are_validated() {
        for ok in ["+aes", "-pcid", "kvm=off", "hv-vendor-id=abc", "+md-clear"] {
            assert!(valid_cpu_flag(ok), "{ok}");
        }
        for bad in [
            "", "+", "aes,pcid", "+a=b", "+a b", "=x", "-", "kvm=", "+a;b",
        ] {
            assert!(!valid_cpu_flag(bad), "{bad}");
        }
        let mut hw = VmHardware {
            cpu_flags: vec!["+aes".into()],
            ..Default::default()
        };
        assert!(hw.validate().unwrap_err().contains("need a cpu_type"));
        hw.cpu_type = Some("Westmere".into());
        assert!(hw.validate().is_ok());
        hw.cpu_flags = vec!["+aes,-x".into()];
        assert!(hw.validate().unwrap_err().contains("cpu flag"));
    }

    use super::*;

    #[test]
    fn host_pci_addresses_and_mdev_uuids_are_validated() {
        let h = |d: &str| VmHostPci {
            device: d.into(),
            primary_gpu: false,
            ..Default::default()
        };
        assert_eq!(
            h("01:00.0").kind(),
            Ok(HostPciKind::Pci("0000:01:00.0".into()))
        );
        assert_eq!(
            h(" 0000:0A:00.7 ").kind(),
            Ok(HostPciKind::Pci("0000:0a:00.7".into()))
        );
        assert_eq!(
            h("6B1F3A6E-5D0B-4B5F-9F61-0123456789AB").kind(),
            Ok(HostPciKind::Mdev(
                "6b1f3a6e-5d0b-4b5f-9f61-0123456789ab".into()
            ))
        );
        for bad in [
            "",
            "01:00.8",
            "1:00.0",
            "0000:01:00",
            "zz:00.0",
            "0000:01:00.0,x-vga=on",
            "../../etc",
            "6b1f3a6e-5d0b-4b5f-9f61-0123456789a",
        ] {
            assert!(h(bad).kind().is_err(), "{bad:?} must be refused");
        }
        let mut hw = VmHardware {
            hostpci: vec![h("01:00.0"), h("0000:02:00.0")],
            ..Default::default()
        };
        assert!(hw.validate().is_ok());
        hw.hostpci.push(h("0000:01:00.0"));
        assert!(hw.validate().unwrap_err().contains("twice"));
        hw.hostpci.pop();
        hw.hostpci.iter_mut().for_each(|d| d.primary_gpu = true);
        assert!(hw.validate().unwrap_err().contains("primary"));
        hw.hostpci = (0..9).map(|i| h(&format!("0{i}:00.0"))).collect();
        assert!(hw.validate().unwrap_err().contains("at most"));
        // a device belongs to one guest: clones don't get it
        hw.hostpci = vec![h("01:00.0")];
        assert!(hw.for_clone().hostpci.is_empty());
        // stored configs without the field still load, and it is omitted when empty
        let none: VmHardware = serde_json::from_str("{}").unwrap();
        assert!(none.hostpci.is_empty());
        assert!(!serde_json::to_string(&none).unwrap().contains("hostpci"));
    }

    #[test]
    fn container_options_validation() {
        let ok = ContainerOptions {
            env: vec!["A=1".into(), "HOME_ONLY".into()],
            ports: vec!["80".into(), "8080:80".into(), "127.0.0.1:53:53/udp".into()],
            volumes: vec!["data:/data".into(), "/srv:/srv:ro".into()],
            command: vec!["sleep".into(), "1".into()],
            network: Some("net".into()),
            network_aliases: vec!["web".into()],
        };
        assert!(ok.validate().is_ok());
        for bad in [
            ContainerOptions {
                env: vec!["=1".into()],
                ..Default::default()
            },
            ContainerOptions {
                ports: vec!["0:80".into()],
                ..Default::default()
            },
            ContainerOptions {
                ports: vec!["80:80/icmp".into()],
                ..Default::default()
            },
            ContainerOptions {
                ports: vec!["a:b:c:d".into()],
                ..Default::default()
            },
            ContainerOptions {
                volumes: vec!["data".into()],
                ..Default::default()
            },
            ContainerOptions {
                volumes: vec!["data:relative".into()],
                ..Default::default()
            },
            ContainerOptions {
                volumes: vec!["a:/b:rx".into()],
                ..Default::default()
            },
            ContainerOptions {
                network: Some("--privileged".into()),
                ..Default::default()
            },
        ] {
            assert!(bad.validate().is_err(), "{bad:?} should be rejected");
        }
    }

    #[test]
    fn container_config_json_stays_backward_compatible() {
        // A minimal (pre-options) payload still deserializes...
        let c: ContainerConfig = serde_json::from_str(
            r#"{"id":"a","name":"a","runtime":"docker","memory":64,"cpus":1,
                "rootfs":"busybox","status":"stopped"}"#,
        )
        .unwrap();
        assert!(c.options.is_empty());
        assert!(c.created_at.is_none());
        // ...and empty options are not serialized, while set ones are flat.
        let json = serde_json::to_value(&c).unwrap();
        assert!(json.get("env").is_none() && json.get("options").is_none());
        let c2 = ContainerConfig {
            options: ContainerOptions {
                ports: vec!["80".into()],
                ..Default::default()
            },
            created_at: Some("2026-01-01T00:00:00+00:00".into()),
            ..c
        };
        let json = serde_json::to_value(&c2).unwrap();
        assert_eq!(json["ports"][0], "80");
        assert_eq!(json["created_at"], "2026-01-01T00:00:00+00:00");
        let back: ContainerConfig = serde_json::from_value(json).unwrap();
        assert_eq!(back.options.ports, vec!["80"]);
    }

    #[test]
    fn test_vm_config_serialization() {
        let vm = VmConfig {
            id: "test-vm".to_string(),
            name: "Test VM".to_string(),
            hypervisor: VmHypervisor::Qemu,
            architecture: VmArchitecture::X86_64,
            cpus: 2,
            memory: 2048,
            disk_size: 20,
            status: VmStatus::Running,
            disks: Vec::new(),
            display: Default::default(),
            hardware: Default::default(),
        };

        let json = serde_json::to_string(&vm).unwrap();
        let deserialized: VmConfig = serde_json::from_str(&json).unwrap();
        assert_eq!(deserialized.id, vm.id);
        assert_eq!(deserialized.name, vm.name);
    }

    #[test]
    fn test_vm_status_transitions() {
        let statuses = vec![
            VmStatus::Stopped,
            VmStatus::Running,
            VmStatus::Paused,
            VmStatus::Unknown,
        ];

        for status in statuses {
            let json = serde_json::to_string(&status).unwrap();
            let _: VmStatus = serde_json::from_str(&json).unwrap();
        }
    }

    #[test]
    fn test_node_metrics_validation() {
        let metrics = NodeMetrics {
            cpu_usage: 45.5,
            memory_total: 16384,
            memory_used: 8192,
            disk_total: 500,
            disk_used: 250,
            network_rx_bytes: 1000000,
            network_tx_bytes: 500000,
            load_average: 2.5,
            uptime_seconds: 86400,
        };

        assert!(metrics.cpu_usage >= 0.0 && metrics.cpu_usage <= 100.0);
        assert!(metrics.memory_used <= metrics.memory_total);
        assert!(metrics.disk_used <= metrics.disk_total);
    }

    #[test]
    fn test_alert_rule_creation() {
        let rule = AlertRule {
            name: "high_cpu".to_string(),
            metric: "cpu_usage".to_string(),
            condition: AlertCondition::GreaterThan,
            threshold: 80.0,
            severity: AlertSeverity::Warning,
            enabled: true,
        };

        assert_eq!(rule.name, "high_cpu");
        assert_eq!(rule.threshold, 80.0);
        assert!(rule.enabled);
    }

    #[test]
    fn test_firewall_rule_validation() {
        let rule = FirewallRule {
            name: "allow_http".to_string(),
            action: FirewallAction::Accept,
            protocol: FirewallProtocol::Tcp,
            source: "0.0.0.0/0".to_string(),
            destination: "0.0.0.0/0".to_string(),
            port: Some(80),
            enabled: true,
        };

        assert_eq!(rule.port, Some(80));
        assert!(matches!(rule.action, FirewallAction::Accept));
        assert!(matches!(rule.protocol, FirewallProtocol::Tcp));
    }

    #[test]
    fn test_storage_pool_capacity() {
        let pool = StoragePool {
            id: "pool1".to_string(),
            name: "Main Pool".to_string(),
            pool_type: StorageType::Lvm,
            path: "/dev/vg0/pool1".to_string(),
            size_gb: 100,
            used_gb: 45,
        };

        let available = pool.size_gb - pool.used_gb;
        assert_eq!(available, 55);
        assert!(pool.used_gb <= pool.size_gb);
    }

    #[test]
    fn nic_pci_slot_parses_validates_and_roundtrips() {
        assert_eq!(parse_pci_slot("0x12"), Ok(0x12));
        assert_eq!(parse_pci_slot("18"), Ok(18));
        assert_eq!(parse_pci_slot("00:12.0"), Ok(0x12));
        assert_eq!(parse_pci_slot("0000:00:13.0"), Ok(0x13));
        assert!(parse_pci_slot("01:12.0").unwrap_err().contains("root bus"));
        assert!(parse_pci_slot("00:12.1")
            .unwrap_err()
            .contains("function 0"));
        assert!(parse_pci_slot("0x00").is_err() && parse_pci_slot("0x20").is_err());
        assert!(parse_pci_slot("zz").is_err() && parse_pci_slot("300").is_err());
        assert_eq!(parse_nic_pci_pos("0x12"), Ok((None, 0x12)));
        assert_eq!(parse_nic_pci_pos("pci.1:0x01"), Ok((Some(1), 1)));
        assert_eq!(parse_nic_pci_pos("pci.0:18"), Ok((None, 18)));
        assert_eq!(parse_nic_pci_pos("pci.3:1"), Ok((Some(3), 1)));
        assert!(parse_nic_pci_pos("pci.5:1").is_err() && parse_nic_pci_pos("pci.x:1").is_err());
        assert_eq!(format_nic_pci_pos(Some(1), 1), "pci.1:0x01");
        assert_eq!(format_nic_pci_pos(None, 0x12), "0x12");
        assert_eq!(proxmox_nic_pci_addr(0), Some((0, 0x12)));
        assert_eq!(proxmox_nic_pci_addr(1), Some((0, 0x13)));
        assert_eq!(proxmox_nic_pci_addr(5), Some((0, 0x17)));
        assert_eq!(proxmox_nic_pci_addr(6), Some((1, 1)));
        assert_eq!(proxmox_nic_pci_addr(31), Some((1, 26)));
        assert_eq!(proxmox_nic_pci_addr(32), None);

        let nic: VmNic = serde_json::from_str(r#"{"bridge":"br0","pci_slot":"0x12"}"#).unwrap();
        assert_eq!(nic.pci_slot, Some(0x12));
        let nic: VmNic = serde_json::from_str(r#"{"bridge":"br0","pci_slot":19}"#).unwrap();
        assert_eq!(nic.pci_slot, Some(19));
        let nic: VmNic = serde_json::from_str(r#"{"bridge":"br0","pci_slot":""}"#).unwrap();
        assert_eq!(nic.pci_slot, None);
        assert!(serde_json::from_str::<VmNic>(r#"{"bridge":"br0","pci_slot":"0x99"}"#).is_err());
        // unset = absent from the stored JSON (old rows and specs stay byte-identical)
        let nic: VmNic = serde_json::from_str(r#"{"bridge":"br0"}"#).unwrap();
        assert_eq!(nic.pci_slot, None);
        assert!(!serde_json::to_string(&nic).unwrap().contains("pci_slot"));
        let pinned = VmNic {
            pci_slot: Some(0x12),
            pci_bus: None,
            ..nic
        };
        let back: VmNic = serde_json::from_str(&serde_json::to_string(&pinned).unwrap()).unwrap();
        assert_eq!(back, pinned);

        let mut hw = VmHardware {
            nets: vec![pinned.clone(), pinned.clone()],
            ..Default::default()
        };
        assert!(hw.validate().unwrap_err().contains("two cards"));
        hw.nets[1].pci_slot = Some(0x13);
        assert!(hw.validate().is_ok());
        hw.nets[1].pci_slot = Some(0x1f);
        assert!(hw.validate().unwrap_err().contains("PCI slot"));
        // behind the bridge pci.1 slots 1-31 are fine, and the same slot on
        // another bus is another card position
        hw.nets[1].pci_bus = Some(1);
        hw.nets[1].pci_slot = Some(0x13);
        assert!(hw.validate().is_ok());
        hw.nets[1].pci_slot = Some(0x12);
        assert!(hw.validate().is_ok(), "slot 0x12 on bridge 1 vs on bus 0");
        hw.nets[1].pci_slot = Some(1);
        hw.nets[0].pci_bus = Some(1);
        hw.nets[0].pci_slot = Some(1);
        assert!(hw.validate().unwrap_err().contains("two cards"));
        hw.nets[0].pci_slot = Some(0x12);
        hw.nets[0].pci_bus = Some(5);
        assert!(hw.validate().unwrap_err().contains("bridge"));
        hw.nets[0].pci_bus = None;
        hw.nets[1].pci_slot = None;
        assert!(hw.validate().unwrap_err().contains("needs a pci_slot"));
        hw.nets[1].pci_bus = None;
        hw.nets[0].pci_slot = Some(0x12);
        // a clone is the same machine layout: the slot is kept (MAC is not)
        hw.nets[1].pci_slot = Some(0x13);
        assert_eq!(hw.for_clone().nets[1].pci_slot, Some(0x13));
    }

    #[test]
    fn nic_mtu_is_optional_bridged_virtio_only_and_bounded() {
        // Old JSON (no `mtu` key) reads as unset and is written back without it.
        let old: VmNic = serde_json::from_str(r#"{"bridge":"vmbr0"}"#).unwrap();
        assert_eq!(old.mtu, None);
        assert!(serde_json::to_value(&old).unwrap().get("mtu").is_none());
        // Two NICs, one with an MTU: the JSON round-trips and only that card carries the key.
        let hw: VmHardware = serde_json::from_str(
            r#"{"nets":[{"bridge":"vmbr0"},{"bridge":"vmbr0","mac":"02:00:00:00:00:02","mtu":1400}]}"#,
        )
        .unwrap();
        assert!(hw.validate().is_ok());
        let back: VmHardware = serde_json::from_str(&serde_json::to_string(&hw).unwrap()).unwrap();
        assert_eq!(back.nets, hw.nets);
        assert_eq!([back.nets[0].mtu, back.nets[1].mtu], [None, Some(1400)]);
        let j = serde_json::to_value(&hw).unwrap();
        assert!(j["nets"][0].get("mtu").is_none());
        // The bounds, per card.
        let with = |f: &dyn Fn(&mut VmNic)| {
            let mut h = hw.clone();
            f(&mut h.nets[1]);
            h.validate()
        };
        for ok in [NIC_MTU_MIN, 1280, 1500] {
            assert!(with(&|n| n.mtu = Some(ok)).is_ok(), "{ok}");
        }
        for bad in [0, 1, NIC_MTU_MIN - 1, 1501, 9000, NIC_MTU_MAX] {
            let e = with(&|n| n.mtu = Some(bad)).unwrap_err();
            assert!(e.starts_with("net1:") && e.contains("MTU"), "{bad}: {e}");
        }
        // Not virtio, or not a bridge.
        for m in [
            NicModel::E1000,
            NicModel::E1000e,
            NicModel::Rtl8139,
            NicModel::Vmxnet3,
        ] {
            let e = with(&|n| n.model = m).unwrap_err();
            assert!(e.starts_with("net1:") && e.contains("virtio"), "{e}");
            // the same card without an MTU is as valid as before
            assert!(with(&|n| {
                n.model = m;
                n.mtu = None
            })
            .is_ok());
        }
        let e = with(&|n| n.attach = NicAttach::Macvtap).unwrap_err();
        assert!(e.contains("macvtap"), "{e}");
    }

    #[test]
    fn nic_queues_are_optional_bridged_virtio_only_and_bounded() {
        // Old JSON (no `queues` key) reads as unset and is written back without it.
        let old: VmNic = serde_json::from_str(r#"{"bridge":"vmbr0"}"#).unwrap();
        assert_eq!(old.queues, None);
        assert!(serde_json::to_value(&old).unwrap().get("queues").is_none());
        let hw: VmHardware = serde_json::from_str(
            r#"{"nets":[{"bridge":"vmbr0","queues":2},{"bridge":"vmbr0","mac":"02:00:00:00:00:02","queues":4}]}"#,
        )
        .unwrap();
        assert!(hw.validate().is_ok());
        let back: VmHardware = serde_json::from_str(&serde_json::to_string(&hw).unwrap()).unwrap();
        assert_eq!(
            [back.nets[0].queues, back.nets[1].queues],
            [Some(2), Some(4)]
        );
        let with = |f: &dyn Fn(&mut VmNic)| {
            let mut h = hw.clone();
            f(&mut h.nets[1]);
            h.validate()
        };
        for ok in [NIC_QUEUES_MIN, 8, NIC_QUEUES_MAX] {
            assert!(with(&|n| n.queues = Some(ok)).is_ok(), "{ok}");
        }
        for bad in [0, 1, NIC_QUEUES_MAX + 1, 255] {
            let e = with(&|n| n.queues = Some(bad)).unwrap_err();
            assert!(e.starts_with("net1:") && e.contains("queues"), "{bad}: {e}");
        }
        for m in [
            NicModel::E1000,
            NicModel::E1000e,
            NicModel::Rtl8139,
            NicModel::Vmxnet3,
        ] {
            let e = with(&|n| n.model = m).unwrap_err();
            assert!(e.starts_with("net1:") && e.contains("virtio"), "{e}");
        }
        let e = with(&|n| n.attach = NicAttach::Macvtap).unwrap_err();
        assert!(e.contains("macvtap"), "{e}");
        // vCPU limit (validate_for)
        let arch = VmArchitecture::X86_64;
        assert!(hw.validate_for(&arch, 4).is_ok());
        let e = hw.validate_for(&arch, 2).unwrap_err();
        assert!(e.starts_with("net1:") && e.contains("vCPU"), "{e}");
        assert_eq!(nic_queue_vectors(2), 6);
        assert_eq!(nic_queue_vectors(NIC_QUEUES_MAX), 34);
    }

    #[test]
    fn vm_hardware_validation() {
        let nic = |bridge: &str| VmNic {
            model: NicModel::Virtio,
            bridge: bridge.into(),
            attach: Default::default(),
            mac: None,
            vlan: None,
            rate_mbps: None,
            mtu: None,
            queues: None,
            macvtap_multicast: Default::default(),
            pci_slot: None,
            pci_bus: None,
        };
        let mut hw = VmHardware {
            nets: vec![nic("vmbr0")],
            cdrom: None,
            boot: vec![BootDevice::Cdrom, BootDevice::Disk],
            ..Default::default()
        };
        assert!(hw.validate().is_ok());
        hw.nets[0].vlan = Some(4095);
        assert!(hw.validate().unwrap_err().contains("VLAN"));
        hw.nets[0].vlan = Some(20);
        hw.nets.push(nic("bad/name"));
        assert!(hw.validate().unwrap_err().contains("bridge"));
        hw.nets[1] = nic("averyveryverylongbridge");
        assert!(hw.validate().is_err());
        hw.nets[1] = nic("br1");
        hw.nets[0].mac = Some("02:00:00:00:00:01".into());
        hw.nets[1].mac = Some("02-00-00-00-00-01".into());
        assert!(hw.validate().unwrap_err().contains("used twice"));
        hw.nets[1].mac = None;
        hw.boot.push(BootDevice::Disk);
        assert!(hw.validate().unwrap_err().contains("twice"));
        hw.boot.pop();
        hw.nets = (0..=MAX_VM_NICS).map(|_| nic("br0")).collect();
        assert!(hw.validate().is_err());
    }

    #[test]
    fn usb_devices_are_normalized_unique_and_bounded() {
        let dev = |v: &str, p: &str| UsbDevice {
            vendor_id: v.into(),
            product_id: p.into(),
        };
        assert_eq!(
            dev("0x046D", " C52B").normalized().unwrap(),
            dev("046d", "c52b")
        );
        assert!(dev("46d", "c52b").normalized().is_err());
        assert!(dev("046d", "zzzz")
            .normalized()
            .unwrap_err()
            .contains("product"));
        let mut hw = VmHardware {
            usb: vec![dev("046d", "c52b"), dev("0x046D", "C52B")],
            ..Default::default()
        };
        assert!(hw.validate().unwrap_err().contains("twice"));
        hw.usb = (0..=MAX_VM_USB)
            .map(|i| dev("1d6b", &format!("{i:04x}")))
            .collect();
        assert!(hw.validate().unwrap_err().contains("at most"));
        hw.usb = vec![dev("046d", "c52b")];
        assert!(hw.validate().is_ok());
        assert!(
            hw.for_clone().usb.is_empty(),
            "a clone doesn't get the physical device"
        );
        // new fields stay out of old configs
        let j = serde_json::to_value(VmHardware::default()).unwrap();
        assert!(
            j.get("balloon").is_none() && j.get("usb").is_none() && j.get("guest_agent").is_none()
        );
        let old: VmHardware = serde_json::from_str(r#"{"nets":[]}"#).unwrap();
        assert!(!old.balloon && !old.guest_agent && old.usb.is_empty());
    }

    #[test]
    fn tpm_model_defaults_keep_old_vms_on_tis_and_round_trip() {
        let old: VmHardware = serde_json::from_str(r#"{"nets":[],"tpm":true}"#).unwrap();
        assert_eq!(old.tpm_model(), TpmModel::Tis);
        assert!(!old.tpm_state_expected);
        let j = serde_json::to_value(&old).unwrap();
        assert!(j.get("tpm_model").is_none() && j.get("tpm_state_expected").is_none());
        let hw = VmHardware {
            tpm: true,
            tpm_model: Some(TpmModel::Crb),
            tpm_state_expected: true,
            ..Default::default()
        };
        let back: VmHardware = serde_json::from_str(&serde_json::to_string(&hw).unwrap()).unwrap();
        assert_eq!(back, hw);
        assert_eq!(TpmModel::Crb.qemu_device(true), "tpm-crb");
        assert_eq!(TpmModel::Tis.qemu_device(true), "tpm-tis");
        assert_eq!(TpmModel::Crb.qemu_device(false), "tpm-tis-device");
        // CRB is an x86 interface
        assert!(hw.validate_for(&VmArchitecture::X86_64, 2).is_ok());
        assert!(hw.validate_for(&VmArchitecture::Aarch64, 2).is_err());
    }

    #[test]
    fn cpu_machine_firmware_and_disk_validation() {
        let mut hw = VmHardware {
            cpu_type: Some("x86-64-v2-AES".into()),
            sockets: Some(2),
            machine: MachineType::Q35,
            firmware: Firmware::Ovmf,
            tpm: true,
            ..Default::default()
        };
        assert!(hw.validate_for(&VmArchitecture::X86_64, 4).is_ok());
        assert!(hw
            .validate_for(&VmArchitecture::X86_64, 3)
            .unwrap_err()
            .contains("sockets"));
        assert!(hw.validate_for(&VmArchitecture::Aarch64, 4).is_err());
        hw.cpu_type = Some("host,+vmx".into());
        assert!(hw.validate().is_err(), "flags are not a model name");
        hw.cpu_type = None;
        hw.sockets = Some(0);
        assert!(hw.validate().is_err());
        // Old rows/requests without the new keys parse to the defaults,
        // and the defaults aren't written back.
        let parsed: VmHardware = serde_json::from_str(r#"{"nets":[]}"#).unwrap();
        assert_eq!(parsed, VmHardware::default());
        assert_eq!(serde_json::to_string(&parsed).unwrap(), r#"{"nets":[]}"#);
        assert_eq!(
            serde_json::to_value(MachineType::Q35).unwrap(),
            serde_json::json!("q35")
        );

        let disk = |bus: &str| VmDisk {
            path: "/v/d.qcow2".into(),
            size_gb: 1,
            disk_type: bus.into(),
            ..Default::default()
        };
        assert!(disk("virtio").validate(0).is_ok());
        assert!(disk("floppy").validate(0).is_err());
        let mut d = disk("virtio");
        d.ssd = true;
        assert!(d.validate(1).unwrap_err().contains("disk1"));
        d.disk_type = "scsi".into();
        d.iothread = true;
        d.discard = true;
        d.cache = "none".into();
        assert!(d.validate(1).is_ok());
        d.disk_type = "sata".into();
        assert!(d.validate(1).is_err(), "iothread on sata");
        d.iothread = false;
        d.cache = "bogus".into();
        assert!(d.validate(1).is_err());
        // Disks stored before the new options parse with them off.
        let old: VmDisk = serde_json::from_str(
            r#"{"path":"/v/a.qcow2","size_gb":1,"disk_type":"default","cache":""}"#,
        )
        .unwrap();
        assert!(!old.discard && !old.ssd && !old.iothread);
    }

    #[test]
    fn mac_addresses_are_normalized_and_must_be_unicast() {
        assert_eq!(
            normalize_mac("02:AB:cd:00:11:22").unwrap(),
            "02:ab:cd:00:11:22"
        );
        assert_eq!(
            normalize_mac("52-54-00-12-34-56").unwrap(),
            "52:54:00:12:34:56"
        );
        assert!(normalize_mac("01:00:5e:00:00:01").is_err()); // multicast
        assert!(normalize_mac("00:00:00:00:00:00").is_err());
        assert!(normalize_mac("02:00:00:00:00").is_err());
        assert!(normalize_mac("zz:00:00:00:00:00").is_err());
    }

    #[test]
    fn vm_config_without_hardware_still_parses() {
        // VMs stored or sent before NIC support have no "hardware" key.
        let v: VmConfig = serde_json::from_str(
            r#"{"id":"a","name":"a","hypervisor":"qemu","memory":512,"cpus":1,"disk_size":1,"status":"stopped"}"#,
        )
        .unwrap();
        assert!(v.hardware.nets.is_empty());
        assert!(v.hardware.cdrom.is_none());
    }
}
