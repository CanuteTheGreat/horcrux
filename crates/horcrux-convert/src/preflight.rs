//! Shared preflight library (design sections 11.1 and 12). Each check is a small read-only function returning
//! `{id, status, evidence, fix_hint}`; adapters pick the ones they need ([`run_all`] runs the Occlumency set) and the same
//! list drives the UI wizard and the golden tests. Nothing here writes to the host, and nothing changes a BIOS setting:
//! firmware settings are reported, never changed.

use crate::probe::{PciDev, Probe};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    Ok,
    Warn,
    Block,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Check {
    pub id: String,
    pub status: Status,
    pub evidence: String,
    pub fix_hint: String,
}

impl Check {
    pub fn new(
        id: impl Into<String>,
        status: Status,
        evidence: impl Into<String>,
        fix_hint: impl Into<String>,
    ) -> Self {
        Check {
            id: id.into(),
            status,
            evidence: evidence.into(),
            fix_hint: fix_hint.into(),
        }
    }
    fn ok(id: impl Into<String>, evidence: impl Into<String>) -> Self {
        Check::new(id, Status::Ok, evidence, "")
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DeviceClass {
    Net,
    Usb,
    Audio,
}

impl DeviceClass {
    pub fn matches(self, class: u32) -> bool {
        match self {
            DeviceClass::Net => class >> 16 == 0x02,
            DeviceClass::Usb => class >> 8 == 0x0c03,
            DeviceClass::Audio => class >> 8 == 0x0403 || class >> 8 == 0x0401,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Options {
    /// Device classes the target role hands to service VMs.
    pub claim: Vec<DeviceClass>,
    /// PCI addresses that explicitly stay with the host (a documented exception, stated in the dry-run).
    pub host_owned: Vec<String>,
    /// Kernel config fragment of the target role (`CONFIG_X=y|m|n` lines); None skips the comparison.
    pub fragment: Option<String>,
    pub min_ram_mib: u64,
    /// The operator's session runs over the network (ssh): used for the self-cut decision.
    pub session_over_network: bool,
    /// A local or out-of-band console exists (the tool refuses a self-cut without one).
    pub oob_console: bool,
}

impl Default for Options {
    fn default() -> Self {
        Options {
            claim: vec![DeviceClass::Net, DeviceClass::Usb, DeviceClass::Audio],
            host_owned: vec![],
            fragment: None,
            min_ram_mib: 4096,
            session_over_network: false,
            oob_console: false,
        }
    }
}

/// Devices the role would claim: classes wanted, minus host-owned exceptions.
pub fn claim_candidates(devs: &[PciDev], o: &Options) -> Vec<PciDev> {
    devs.iter()
        .filter(|d| o.claim.iter().any(|c| c.matches(d.class)) && !o.host_owned.contains(&d.addr))
        .cloned()
        .collect()
}

pub fn run_all(p: &Probe, o: &Options) -> Vec<Check> {
    let mut v = vec![
        cpu_virt(p),
        iommu_enabled(p),
        iommu_irq_remap(p),
        tpm2(p),
        uefi(p),
        secure_boot(p),
        kernel_config(p, o.fragment.as_deref()),
        zfs_root(p),
        boot_environments(p),
        boot_space(p),
        encryption(p),
        ram(p, o.min_ram_mib),
        cluster(p),
        host_ports(p),
        guest_hostdev(p),
    ];
    v.extend(devices(p, o));
    v.push(self_cut(p, o));
    v.sort_by(|a, b| a.id.cmp(&b.id));
    v
}

pub fn cpu_virt(p: &Probe) -> Check {
    let t = p.read("/proc/cpuinfo").unwrap_or_default();
    let flags: Vec<&str> = t.lines().filter(|l| l.starts_with("flags")).collect();
    let vmx = flags
        .iter()
        .any(|l| l.split_whitespace().any(|w| w == "vmx" || w == "svm"));
    if vmx {
        Check::ok("cpu.virt", "CPU advertises vmx/svm")
    } else {
        Check::new(
            "cpu.virt",
            Status::Block,
            "no vmx/svm flag in /proc/cpuinfo",
            "enable VT-x/AMD-V in firmware (reported, never changed by this tool)",
        )
    }
}

pub fn iommu_enabled(p: &Probe) -> Check {
    let n = p.list("/sys/class/iommu").len();
    let groups = p.list("/sys/kernel/iommu_groups").len();
    if n > 0 && groups > 0 {
        Check::ok(
            "iommu.enabled",
            format!("{n} IOMMU unit(s), {groups} group(s)"),
        )
    } else {
        Check::new(
            "iommu.enabled",
            Status::Block,
            "no IOMMU units or groups under /sys",
            "enable VT-d/AMD-Vi in firmware and boot with intel_iommu=on / amd_iommu=force_isolation (isolation cannot be claimed without it)",
        )
    }
}

pub fn iommu_irq_remap(p: &Probe) -> Check {
    let log = p.dmesg();
    let on = log.contains("Enabled IRQ remapping")
        || log.contains("Interrupt remapping enabled")
        || log.contains("AMD-Vi: Interrupt remapping");
    let off = log.contains("Interrupt remapping is not enabled")
        || log.contains("IRQ remapping is disabled");
    if on && !off {
        Check::ok("iommu.irq_remap", "interrupt remapping enabled (dmesg)")
    } else {
        Check::new(
            "iommu.irq_remap",
            Status::Block,
            if log.is_empty() { "kernel log unavailable" } else { "no interrupt-remapping line in the kernel log" },
            "interrupt remapping is required so a device cannot inject interrupts into the host; check firmware and kernel parameters",
        )
    }
}

pub fn tpm2(p: &Probe) -> Check {
    match p.read("/sys/class/tpm/tpm0/tpm_version_major") {
        Some(v) if v.trim() == "2" => Check::ok("tpm.v2", "TPM 2.0 present"),
        Some(v) => Check::new(
            "tpm.v2",
            Status::Warn,
            format!("TPM version {}", v.trim()),
            "TPM 2.0 is needed for attestation; the role runs as occlumency-lite without it",
        ),
        None => Check::new(
            "tpm.v2",
            Status::Warn,
            "no /sys/class/tpm/tpm0",
            "no TPM: the role runs without attestation (occlumency-lite)",
        ),
    }
}

pub fn uefi(p: &Probe) -> Check {
    if p.exists("/sys/firmware/efi") {
        Check::ok("boot.uefi", "booted via UEFI")
    } else {
        Check::new(
            "boot.uefi",
            Status::Warn,
            "legacy BIOS boot",
            "measured boot and Secure Boot need UEFI",
        )
    }
}

pub fn secure_boot(p: &Probe) -> Check {
    let vars = p.list("/sys/firmware/efi/efivars");
    let Some(name) = vars.iter().find(|n| n.starts_with("SecureBoot-")) else {
        return Check::new(
            "boot.secureboot",
            Status::Warn,
            "SecureBoot variable not readable",
            "enable Secure Boot with the Horcrux keys (docs/SECURE-BOOT.md)",
        );
    };
    let raw =
        std::fs::read(p.path(&format!("/sys/firmware/efi/efivars/{name}"))).unwrap_or_default();
    if raw.last() == Some(&1) {
        Check::ok("boot.secureboot", "Secure Boot enabled")
    } else {
        Check::new(
            "boot.secureboot",
            Status::Warn,
            "Secure Boot disabled",
            "enable Secure Boot with the Horcrux keys (docs/SECURE-BOOT.md)",
        )
    }
}

/// Parse `CONFIG_X=v` / `# CONFIG_X is not set` lines into (name, value) with value "n" for unset.
pub fn parse_config(text: &str) -> Vec<(String, String)> {
    let mut out = vec![];
    for l in text.lines() {
        let l = l.trim();
        if let Some(r) = l.strip_prefix("CONFIG_") {
            if let Some((k, v)) = r.split_once('=') {
                out.push((format!("CONFIG_{k}"), v.trim_matches('"').to_string()));
            }
        } else if let Some(r) = l.strip_prefix("# CONFIG_") {
            if let Some(k) = r.strip_suffix(" is not set") {
                out.push((format!("CONFIG_{k}"), "n".into()));
            }
        }
    }
    out
}

/// Options of `fragment` that `config` does not satisfy. `y` needs y, `m` needs m or y, `n` needs unset, any other value must match.
pub fn config_gaps(config: &str, fragment: &str) -> Vec<String> {
    let have: std::collections::HashMap<_, _> = parse_config(config).into_iter().collect();
    parse_config(fragment)
        .into_iter()
        .filter(|(k, want)| {
            let got = have.get(k).map(String::as_str).unwrap_or("n");
            !match want.as_str() {
                "y" => got == "y",
                "m" => got == "m" || got == "y",
                "n" => got == "n",
                w => got == w,
            }
        })
        .map(|(k, w)| format!("{k}={w}"))
        .collect()
}

pub fn kernel_config(p: &Probe, fragment: Option<&str>) -> Check {
    let Some(fragment) = fragment else {
        return Check::ok("kernel.config", "no fragment requested");
    };
    let Some(cfg) = p.kernel_config() else {
        return Check::new(
            "kernel.config",
            Status::Warn,
            "running kernel config not readable (/proc/config.gz, /boot/config-*)",
            "build the kernel with IKCONFIG_PROC or keep /boot/config-<release>",
        );
    };
    let gaps = config_gaps(&cfg, fragment);
    if gaps.is_empty() {
        Check::ok(
            "kernel.config",
            "running kernel satisfies the role fragment",
        )
    } else {
        let n = gaps.len();
        let shown = gaps.iter().take(8).cloned().collect::<Vec<_>>().join(" ");
        Check::new(
            "kernel.config",
            Status::Warn,
            format!("{n} option(s) differ: {shown}{}", if n > 8 { " ..." } else { "" }),
            "the dist-kernel rebuild applies sys-kernel/horcrux-occlumency-kconfig in the new boot environment",
        )
    }
}

fn root_fstype(p: &Probe) -> Option<String> {
    let m = p
        .read("/proc/self/mounts")
        .or_else(|| p.read("/proc/mounts"))?;
    m.lines().find_map(|l| {
        let f: Vec<&str> = l.split_whitespace().collect();
        (f.len() > 2 && f[1] == "/").then(|| f[2].to_string())
    })
}

pub fn zfs_root(p: &Probe) -> Check {
    match root_fstype(p).as_deref() {
        Some("zfs") => Check::ok("disk.zfs_root", "root filesystem is ZFS"),
        Some(o) => Check::new(
            "disk.zfs_root",
            Status::Block,
            format!("root filesystem is {o}"),
            "no boot environment and no safe rollback without ZFS: convert the root to ZFS first (a --no-rollback path exists only interactively)",
        ),
        None => Check::new("disk.zfs_root", Status::Block, "root filesystem not found in /proc/mounts", "run on the host itself"),
    }
}

pub fn boot_environments(p: &Probe) -> Check {
    if p.exists("/usr/bin/horcrux-be") || p.exists("/usr/sbin/horcrux-be") {
        Check::ok("disk.boot_env", "horcrux-be installed")
    } else {
        Check::new(
            "disk.boot_env",
            Status::Block,
            "horcrux-be not found",
            "emerge sys-apps/horcrux-be",
        )
    }
}

pub fn boot_space(p: &Probe) -> Check {
    const NEED: u64 = 256 << 20;
    match p.free_bytes("/boot") {
        // no exact number in a passing check's evidence: it would change the dry-run hash with every write
        Some(f) if f >= NEED => Check::ok(
            "disk.boot_space",
            format!("at least {} MiB free in /boot", NEED >> 20),
        ),
        Some(f) => Check::new(
            "disk.boot_space",
            Status::Block,
            format!(
                "{} MiB free in /boot, a second kernel needs {} MiB",
                f >> 20,
                NEED >> 20
            ),
            "free space in /boot (old kernels) before converting",
        ),
        None => Check::new(
            "disk.boot_space",
            Status::Warn,
            "/boot not readable",
            "check /boot is mounted",
        ),
    }
}

pub fn encryption(p: &Probe) -> Check {
    let luks = p.list("/sys/block").iter().any(|b| {
        p.list(&format!("/sys/block/{b}/dm")).iter().any(|_| {
            p.read(&format!("/sys/block/{b}/dm/uuid"))
                .is_some_and(|u| u.starts_with("CRYPT-"))
        })
    });
    let zfsenc = p.exists("/etc/zfs/zfs-encryption") || p.exists("/etc/horcrux/zfs-encrypted");
    if luks || zfsenc {
        Check::ok("disk.encryption", "encrypted root detected")
    } else {
        Check::new("disk.encryption", Status::Warn, "no encrypted root detected", "disk encryption protects against offline theft (threat model (e)); enable before relying on the role")
    }
}

pub fn ram(p: &Probe, min_mib: u64) -> Check {
    match p.mem_total_mib() {
        Some(m) if m >= min_mib => Check::ok("host.ram", format!("{m} MiB RAM")),
        Some(m) => Check::new(
            "host.ram",
            Status::Block,
            format!("{m} MiB RAM, service VMs need {min_mib} MiB"),
            "add memory or use fewer service VMs",
        ),
        None => Check::new("host.ram", Status::Warn, "/proc/meminfo unreadable", ""),
    }
}

pub fn cluster(p: &Probe) -> Check {
    if p.exists("/etc/horcrux/cluster.json") || p.exists("/var/lib/horcrux/cluster") {
        Check::new(
            "cluster.membership",
            Status::Warn,
            "node is a cluster member",
            "convert one node at a time: check the quorum margin (QUORUM-VOTES.md) and move HA guests first (NODE-MAINTENANCE.md)",
        )
    } else {
        Check::ok("cluster.membership", "standalone node")
    }
}

/// Non-loopback TCP listeners (containers publishing host ports, services on the host): the role has none.
pub fn host_ports(p: &Probe) -> Check {
    let mut open = BTreeSet::new();
    for f in ["/proc/net/tcp", "/proc/net/tcp6"] {
        for l in p.read(f).unwrap_or_default().lines().skip(1) {
            let c: Vec<&str> = l.split_whitespace().collect();
            if c.len() > 3 && c[3] == "0A" {
                let (addr, port) = c[1].rsplit_once(':').unwrap_or(("", ""));
                let loopback = addr == "0100007F" || addr == "00000000000000000000000001000000";
                if !loopback {
                    open.insert(u16::from_str_radix(port, 16).unwrap_or(0));
                }
            }
        }
    }
    if open.is_empty() {
        Check::ok("conflicts.host_ports", "no non-loopback TCP listeners")
    } else {
        let l = open
            .iter()
            .map(u16::to_string)
            .collect::<Vec<_>>()
            .join(",");
        Check::new(
            "conflicts.host_ports",
            Status::Warn,
            format!("host listens on TCP {l}"),
            "the strict role has no host listeners; the web UI moves into the management domain, Incus/Podman published ports stop",
        )
    }
}

/// Guests with a host device assignment (hostpci/hostdev/macvtap) may depend on a device that moves.
pub fn guest_hostdev(p: &Probe) -> Check {
    let mut hits = vec![];
    for dir in ["/var/lib/horcrux/vms", "/etc/horcrux/vms"] {
        for f in p.list(dir) {
            if let Some(t) = p.read(&format!("{dir}/{f}")) {
                if t.contains("hostpci") || t.contains("hostdev") || t.contains("macvtap") {
                    hits.push(f);
                }
            }
        }
    }
    if hits.is_empty() {
        Check::ok("conflicts.guest_hostdev", "no guest uses host-only devices")
    } else {
        Check::new(
            "conflicts.guest_hostdev",
            Status::Warn,
            format!(
                "guest(s) with host device dependencies: {}",
                hits.join(", ")
            ),
            "move the controller to its service VM or remove the assignment before converting",
        )
    }
}

/// One check per device that would be claimed: its IOMMU group must hold nothing the host needs.
pub fn devices(p: &Probe, o: &Options) -> Vec<Check> {
    let all = p.pci_devices();
    let claim = claim_candidates(&all, o);
    let claimed: BTreeSet<&str> = claim.iter().map(|d| d.addr.as_str()).collect();
    let mut out = vec![];
    if claim.is_empty() {
        out.push(Check::ok(
            "devices.none",
            "no NIC/USB/audio device to claim",
        ));
    }
    for d in &claim {
        let id = format!("device.{}", d.addr);
        let Some(g) = d.iommu_group else {
            out.push(Check::new(id, Status::Block, format!("{} {} has no IOMMU group", d.addr, d.id()), "not isolatable on this machine (ACS override is not shipped: it breaks the isolation claim); it stays on the host"));
            continue;
        };
        let blockers: Vec<String> = p
            .group_members(g)
            .into_iter()
            .filter(|m| *m != d.addr && !claimed.contains(m.as_str()))
            .filter(|m| !all.iter().any(|x| &x.addr == m && x.is_bridge()))
            .collect();
        if blockers.is_empty() {
            out.push(Check::ok(
                id,
                format!(
                    "{} {} in IOMMU group {g}, no host-needed co-member",
                    d.addr,
                    d.id()
                ),
            ));
        } else {
            out.push(Check::new(
                id,
                Status::Block,
                format!("{} shares IOMMU group {g} with host-needed {}", d.addr, blockers.join(", ")),
                "not isolatable: the role that needs this device must stay on the host (list it in host_owned, which the dry-run will state)",
            ));
        }
    }
    out
}

/// The management path used by this very session (design 11.1: marked **self-cut risk**).
pub fn self_cut(p: &Probe, o: &Options) -> Check {
    let Some((iface, Some(pci))) = p.default_route_iface() else {
        return Check::ok("net.self_cut", "default route is not on a PCI NIC");
    };
    let all = p.pci_devices();
    let claim = claim_candidates(&all, o);
    if !claim.iter().any(|d| d.addr == pci) {
        return Check::ok(
            "net.self_cut",
            format!("default route {iface} ({pci}) stays with the host"),
        );
    }
    if o.session_over_network && !o.oob_console {
        Check::new(
            "net.self_cut",
            Status::Block,
            format!("SELF-CUT RISK: default route {iface} ({pci}) moves to a service VM and this session runs over the network, with no local/OOB console"),
            "run from the local console or IPMI, with the timed rollback armed",
        )
    } else {
        Check::new(
            "net.self_cut",
            Status::Warn,
            format!("SELF-CUT RISK: default route {iface} ({pci}) moves to a service VM"),
            "the host loses its address at cut-over; the timed rollback must be armed and a console available",
        )
    }
}
