//! Guest physical address width for VMs that own VFIO devices.
//!
//! VFIO maps every RAM-backed region of the guest's address space into the
//! host IOMMU, so a passed-through device can reach it by DMA. That includes
//! RAM that sits behind an emulated device's PCI BAR, such as an ivshmem
//! region (the Horcrux Console frame ring, `adv.ivshmem`). The guest
//! firmware (OVMF) places the 64-bit PCI window at the top of the guest's
//! physical address space, whose size is the guest CPU's `phys-bits`; with
//! `-cpu host` that is the host CPU's width (46 bits on many current Intel
//! CPUs). The host IOMMU, though, often maps a smaller range: VT-d units with
//! a 42-bit MGAW in first-stage mode accept IO virtual addresses below 2^41
//! only. A RAM BAR placed above that cannot be mapped, the kernel answers
//! `EINVAL` and QEMU stops with `vfio: DMA mapping failed, unable to
//! continue` about a second after it started, before the guest prints
//! anything.
//!
//! The fix: before such a VM starts, ask the kernel which IOVA ranges VFIO
//! can map for the VM's devices (`VFIO_IOMMU_GET_INFO`, IOVA range
//! capability) and cap the guest's physical address width to it, so the
//! firmware keeps every BAR inside the mappable range. When the group cannot
//! be asked (in use), an Intel IOMMU's capability register gives a
//! conservative width. `adv.phys_bits` sets the width explicitly instead.
use horcrux_common::{HostPciKind, VmHostPci};
use std::os::fd::{AsRawFd, OwnedFd};
use std::path::Path;

/// Where the width came from (for the start log).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IovaWidth {
    /// Every IOVA below 2^bits can be mapped.
    pub bits: u8,
    pub source: String,
}

/// Width of a set of IOVA ranges `(start, end)` (inclusive): every address
/// below 2^n up to the top of the highest range. Holes below 4 GiB (the MSI
/// window) don't matter here: the top bounds the guest's 64-bit PCI window.
pub fn bits_of_ranges(ranges: &[(u64, u64)]) -> Option<u8> {
    let top = ranges.iter().map(|r| r.1).max()?;
    if top == u64::MAX {
        return Some(64);
    }
    // floor(log2(top + 1)): 0x1ff_ffff_ffff -> 41.
    Some((63 - (top + 1).leading_zeros()) as u8)
}

/// Parse the buffer `VFIO_IOMMU_GET_INFO` filled (`struct
/// vfio_iommu_type1_info` + capability chain) into its IOVA ranges.
pub fn parse_iommu_info(buf: &[u8]) -> Option<Vec<(u64, u64)>> {
    const VFIO_IOMMU_INFO_CAPS: u32 = 1 << 1;
    const CAP_IOVA_RANGE: u16 = 1;
    let u16_at = |o: usize| buf.get(o..o + 2).map(|b| u16::from_ne_bytes([b[0], b[1]]));
    let u32_at = |o: usize| {
        buf.get(o..o + 4)
            .map(|b| u32::from_ne_bytes(b.try_into().unwrap()))
    };
    let u64_at = |o: usize| {
        buf.get(o..o + 8)
            .map(|b| u64::from_ne_bytes(b.try_into().unwrap()))
    };
    let flags = u32_at(4)?;
    if flags & VFIO_IOMMU_INFO_CAPS == 0 {
        return None;
    }
    let mut off = u32_at(16)? as usize;
    let mut hops = 0;
    while off != 0 && hops < 32 {
        hops += 1;
        let id = u16_at(off)?;
        let next = u32_at(off + 4)? as usize;
        if id == CAP_IOVA_RANGE {
            let n = u32_at(off + 8)? as usize;
            let mut v = Vec::with_capacity(n);
            for i in 0..n {
                let o = off + 16 + 16 * i;
                v.push((u64_at(o)?, u64_at(o + 8)?));
            }
            return (!v.is_empty()).then_some(v);
        }
        if next <= off {
            break;
        }
        off = next;
    }
    None
}

/// MGAW (maximum guest address width) of an Intel VT-d unit from its
/// capability register (`/sys/class/iommu/dmarN/intel-iommu/cap`, hex).
pub fn intel_mgaw(cap_hex: &str) -> Option<u8> {
    let cap = u64::from_str_radix(cap_hex.trim().trim_start_matches("0x"), 16).ok()?;
    Some((((cap >> 16) & 0x3f) + 1) as u8)
}

/// The host CPU's physical address width (`/proc/cpuinfo` "address sizes").
pub fn cpu_phys_bits(cpuinfo: &str) -> Option<u8> {
    cpuinfo
        .lines()
        .find(|l| l.starts_with("address sizes"))
        .and_then(|l| l.split(':').nth(1))
        .and_then(|v| v.split_whitespace().next())
        .and_then(|n| n.parse().ok())
}

/// Smallest width that leaves room for the guest's RAM (plus the 4 GiB
/// below it) and a 64-bit PCI window at least as big again.
fn min_bits_for(ram_top: u64) -> u8 {
    let need = ram_top.saturating_mul(2).max(1 << 32);
    (64 - (need - 1).leading_zeros()) as u8
}

/// The guest physical width to use: None = leave QEMU's default.
/// `iommu` = what the host IOMMU maps, `cpu` = the host CPU's width,
/// `ram_mb` = guest RAM incl. the hotplug maximum.
pub fn decide(iommu: Option<u8>, cpu: Option<u8>, ram_mb: u64) -> Option<u8> {
    let iommu = iommu?;
    // The guest can't be given more than the CPU has; nothing to cap when
    // the IOMMU maps at least that much.
    if cpu.is_some_and(|c| iommu >= c) {
        return None;
    }
    let ram_top = (4u64 << 30).saturating_add(ram_mb.saturating_mul(1 << 20));
    (iommu >= min_bits_for(ram_top)).then_some(iommu)
}

/// `cpu` (the `-cpu` value, None = QEMU's default model) with the guest's
/// physical address width limited to `bits`.
pub fn cpu_with_phys_bits(cpu: Option<String>, bits: Option<u8>) -> Option<String> {
    let Some(bits) = bits else {
        return cpu;
    };
    let cpu = cpu.unwrap_or_else(|| "qemu64".to_string());
    if cpu.contains("phys-bits") {
        // Set by hand in the CPU type: that wins.
        return Some(cpu);
    }
    let model = cpu.split(',').next().unwrap_or_default();
    // host/max take the host's width (host-phys-bits); the limit caps it.
    // Named models have a fixed width that phys-bits replaces.
    let prop = if matches!(model, "host" | "max") {
        "host-phys-bits-limit"
    } else {
        "phys-bits"
    };
    Some(format!("{cpu},{prop}={bits}"))
}

// ------------------------------------------------------------ host side

/// IOMMU group number of a hostpci device (`sys` = sysfs root).
pub fn group_of(sys: &Path, dev: &VmHostPci) -> Option<String> {
    let base = match dev.kind().ok()? {
        HostPciKind::Pci(a) => sys.join("bus/pci/devices").join(a),
        HostPciKind::Mdev(u) => sys.join("bus/mdev/devices").join(u),
    };
    std::fs::read_link(base.join("iommu_group"))
        .ok()
        .and_then(|l| l.file_name().map(|n| n.to_string_lossy().into_owned()))
}

/// The Intel IOMMU unit's MGAW for a PCI device, minus one: first-stage
/// translation only takes the lower half of the address space, and sysfs
/// does not say which stage a domain uses.
fn intel_width(sys: &Path, dev: &VmHostPci) -> Option<u8> {
    let HostPciKind::Pci(a) = dev.kind().ok()? else {
        return None;
    };
    let cap = std::fs::read_to_string(
        sys.join("bus/pci/devices")
            .join(a)
            .join("iommu/intel-iommu/cap"),
    )
    .ok()?;
    intel_mgaw(&cap).map(|m| m.saturating_sub(1))
}

const VFIO_TYPE: u64 = b';' as u64;
const VFIO_SET_IOMMU: u64 = (VFIO_TYPE << 8) | 102;
const VFIO_GROUP_SET_CONTAINER: u64 = (VFIO_TYPE << 8) | 104;
const VFIO_IOMMU_GET_INFO: u64 = (VFIO_TYPE << 8) | 112;
const VFIO_TYPE1V2_IOMMU: u64 = 3;

fn open_rw(p: &Path) -> std::io::Result<OwnedFd> {
    Ok(std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(p)?
        .into())
}

fn ioctl_ptr(fd: &OwnedFd, req: u64, arg: *mut u8) -> std::io::Result<()> {
    // SAFETY: `arg` points at a live buffer at least as large as the
    // `argsz` it starts with.
    let r = unsafe { nix::libc::ioctl(fd.as_raw_fd(), req as _, arg) };
    if r < 0 {
        Err(std::io::Error::last_os_error())
    } else {
        Ok(())
    }
}

fn ioctl_val(fd: &OwnedFd, req: u64, val: u64) -> std::io::Result<()> {
    // SAFETY: plain integer argument.
    let r = unsafe { nix::libc::ioctl(fd.as_raw_fd(), req as _, val as nix::libc::c_ulong) };
    if r < 0 {
        Err(std::io::Error::last_os_error())
    } else {
        Ok(())
    }
}

/// Ask VFIO (legacy container) which IOVA ranges it maps for `group`.
/// Opens no device, so nothing is reset; fails with EBUSY while a running
/// QEMU holds the group.
pub fn probe_group(dev_root: &Path, group: &str) -> std::io::Result<Vec<(u64, u64)>> {
    let container = open_rw(&dev_root.join("vfio/vfio"))?;
    let g = open_rw(&dev_root.join("vfio").join(group))?;
    let mut cfd = container.as_raw_fd();
    ioctl_ptr(
        &g,
        VFIO_GROUP_SET_CONTAINER,
        (&mut cfd as *mut i32).cast::<u8>(),
    )?;
    ioctl_val(&container, VFIO_SET_IOMMU, VFIO_TYPE1V2_IOMMU)?;
    // First call learns the size the capability chain needs.
    let mut buf = vec![0u8; 24];
    buf[0..4].copy_from_slice(&24u32.to_ne_bytes());
    ioctl_ptr(&container, VFIO_IOMMU_GET_INFO, buf.as_mut_ptr())?;
    let need = u32::from_ne_bytes(buf[0..4].try_into().unwrap()) as usize;
    if need > buf.len() && need <= 1 << 16 {
        buf = vec![0u8; need];
        buf[0..4].copy_from_slice(&(need as u32).to_ne_bytes());
        ioctl_ptr(&container, VFIO_IOMMU_GET_INFO, buf.as_mut_ptr())?;
    }
    parse_iommu_info(&buf).ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "the kernel reported no IOVA ranges",
        )
    })
}

/// The narrowest IOVA width over `devices`' IOMMU groups.
pub fn host_iova_width(sys: &Path, dev_root: &Path, devices: &[VmHostPci]) -> Option<IovaWidth> {
    let mut best: Option<IovaWidth> = None;
    for d in devices {
        let w = group_of(sys, d).and_then(|g| match probe_group(dev_root, &g) {
            Ok(r) => bits_of_ranges(&r).map(|bits| IovaWidth {
                bits,
                source: format!("VFIO IOVA ranges of IOMMU group {g}"),
            }),
            Err(e) => {
                tracing::debug!("IOVA ranges of IOMMU group {g}: {e}");
                None
            }
        });
        let w = w.or_else(|| {
            intel_width(sys, d).map(|bits| IovaWidth {
                bits,
                source: format!("Intel IOMMU address width of {}", d.device),
            })
        });
        if let Some(w) = w {
            if best.as_ref().is_none_or(|b| w.bits < b.bits) {
                best = Some(w);
            }
        }
    }
    best
}

/// Guest physical width for a VM start: the VM's own setting, else the
/// host's IOVA width when the VM owns VFIO devices and the guest CPU would
/// otherwise address more than the IOMMU maps. None = QEMU's default.
pub fn guest_phys_bits(
    adv_phys_bits: Option<u8>,
    devices: &[VmHostPci],
    ram_mb: u64,
    vm_id: &str,
) -> Option<u8> {
    if adv_phys_bits.is_some() {
        return adv_phys_bits;
    }
    if devices.is_empty() {
        return None;
    }
    let width = host_iova_width(Path::new("/sys"), Path::new("/dev"), devices)?;
    let cpu = std::fs::read_to_string("/proc/cpuinfo")
        .ok()
        .and_then(|c| cpu_phys_bits(&c));
    let bits = decide(Some(width.bits), cpu, ram_mb);
    match bits {
        Some(b) => tracing::info!(
            "VM {vm_id}: guest physical address width capped to {b} bits ({}; host CPU {}): \
             every PCI BAR stays where the IOMMU can map it",
            width.source,
            cpu.map(|c| c.to_string())
                .unwrap_or_else(|| "unknown".into())
        ),
        None if cpu.is_some_and(|c| width.bits < c) => tracing::warn!(
            "VM {vm_id}: the host IOMMU maps {} bits ({}), too few for this VM's memory; \
             starting with QEMU's default width",
            width.bits,
            width.source
        ),
        None => {}
    }
    bits
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info(ranges: &[(u64, u64)]) -> Vec<u8> {
        // header (24) + a capability that is not the IOVA range (id 2, 16
        // bytes) + the IOVA range capability.
        let mut b = vec![0u8; 24];
        let caps_at = 24u32;
        let iova_at = caps_at + 16;
        b[4..8].copy_from_slice(&(1u32 << 1 | 1).to_ne_bytes());
        b[16..20].copy_from_slice(&caps_at.to_ne_bytes());
        let mut other = vec![0u8; 16];
        other[0..2].copy_from_slice(&2u16.to_ne_bytes());
        other[4..8].copy_from_slice(&iova_at.to_ne_bytes());
        b.extend(other);
        let mut c = vec![0u8; 16];
        c[0..2].copy_from_slice(&1u16.to_ne_bytes());
        c[8..12].copy_from_slice(&(ranges.len() as u32).to_ne_bytes());
        for (s, e) in ranges {
            c.extend(s.to_ne_bytes());
            c.extend(e.to_ne_bytes());
        }
        b.extend(c);
        let len = b.len() as u32;
        b[0..4].copy_from_slice(&len.to_ne_bytes());
        b
    }

    #[test]
    fn iova_ranges_are_read_from_the_capability_chain() {
        // What a VT-d unit with MGAW 42 in first-stage mode reports.
        let r = [(0, 0xfedf_ffff), (0xfef0_0000, 0x1ff_ffff_ffff)];
        assert_eq!(parse_iommu_info(&info(&r)), Some(r.to_vec()));
        assert_eq!(bits_of_ranges(&r), Some(41));
        assert_eq!(bits_of_ranges(&[(0xfef0_0000, 0x7f_ffff_ffff)]), Some(39));
        assert_eq!(bits_of_ranges(&[(0, u64::MAX)]), Some(64));
        // No capability flag: nothing to read.
        let mut b = info(&r);
        b[4..8].copy_from_slice(&0u32.to_ne_bytes());
        assert_eq!(parse_iommu_info(&b), None);
        // A truncated buffer never panics.
        assert_eq!(parse_iommu_info(&info(&r)[..30]), None);
    }

    #[test]
    fn intel_capability_and_cpuinfo_widths() {
        assert_eq!(intel_mgaw("e9de008cee690462"), Some(42));
        assert_eq!(intel_mgaw("1c0000c40660462\n"), Some(39));
        assert_eq!(
            cpu_phys_bits("model name\t: x\naddress sizes\t: 46 bits physical, 48 bits virtual\n"),
            Some(46)
        );
        assert_eq!(cpu_phys_bits("flags: x"), None);
    }

    #[test]
    fn width_is_capped_only_when_the_iommu_maps_less_than_the_cpu_addresses() {
        // 46-bit CPU, IOMMU maps below 2^41: cap at 41.
        assert_eq!(decide(Some(41), Some(46), 2048), Some(41));
        // IOMMU as wide as the CPU (a laptop with 39/39): no change.
        assert_eq!(decide(Some(39), Some(39), 2048), None);
        assert_eq!(decide(Some(48), Some(46), 2048), None);
        // CPU width unknown: still cap to what the IOMMU maps.
        assert_eq!(decide(Some(41), None, 2048), Some(41));
        // No IOMMU answer: leave QEMU alone.
        assert_eq!(decide(None, Some(46), 2048), None);
        // A width too small for the guest's memory is not applied.
        assert_eq!(decide(Some(33), Some(46), 4096), None);
        assert_eq!(decide(Some(36), Some(46), 16 * 1024), Some(36));
    }

    #[test]
    fn cpu_argument_carries_the_width() {
        let host = Some("host".to_string());
        assert_eq!(cpu_with_phys_bits(host.clone(), None), host);
        assert_eq!(
            cpu_with_phys_bits(host, Some(41)).as_deref(),
            Some("host,host-phys-bits-limit=41")
        );
        assert_eq!(
            cpu_with_phys_bits(Some("max,vmx=on".into()), Some(39)).as_deref(),
            Some("max,vmx=on,host-phys-bits-limit=39")
        );
        assert_eq!(
            cpu_with_phys_bits(Some("x86-64-v2-AES".into()), Some(39)).as_deref(),
            Some("x86-64-v2-AES,phys-bits=39")
        );
        assert_eq!(
            cpu_with_phys_bits(None, Some(39)).as_deref(),
            Some("qemu64,phys-bits=39")
        );
        // A width typed into the CPU type by hand wins.
        assert_eq!(
            cpu_with_phys_bits(Some("host,host-phys-bits-limit=40".into()), Some(39)).as_deref(),
            Some("host,host-phys-bits-limit=40")
        );
    }

    #[test]
    fn host_width_falls_back_to_the_intel_capability_and_takes_the_narrowest() {
        let t = tempfile::tempdir().unwrap();
        let sys = t.path().join("sys");
        let dev = t.path().join("dev"); // no /dev/vfio: the probe fails
        for (addr, group, cap) in [
            ("0000:01:00.0", "7", "e9de008cee690462"),
            ("0000:02:00.0", "8", "1c0000c40660462"),
        ] {
            let d = sys.join("bus/pci/devices").join(addr);
            std::fs::create_dir_all(&d).unwrap();
            let g = sys.join("kernel/iommu_groups").join(group);
            std::fs::create_dir_all(&g).unwrap();
            std::os::unix::fs::symlink(&g, d.join("iommu_group")).unwrap();
            let unit = sys.join("class/iommu").join(format!("dmar{group}"));
            std::fs::create_dir_all(unit.join("intel-iommu")).unwrap();
            std::fs::write(unit.join("intel-iommu/cap"), cap).unwrap();
            std::os::unix::fs::symlink(&unit, d.join("iommu")).unwrap();
        }
        let hp = |d: &str| VmHostPci {
            device: d.into(),
            ..Default::default()
        };
        assert_eq!(group_of(&sys, &hp("0000:01:00.0")).as_deref(), Some("7"));
        let w = host_iova_width(&sys, &dev, &[hp("0000:01:00.0")]).unwrap();
        assert_eq!(w.bits, 41, "{w:?}");
        let w = host_iova_width(&sys, &dev, &[hp("0000:01:00.0"), hp("0000:02:00.0")]).unwrap();
        assert_eq!(w.bits, 38, "{w:?}");
        assert!(host_iova_width(&sys, &dev, &[hp("0000:03:00.0")]).is_none());
        // The VM's own setting wins and needs no host.
        assert_eq!(
            guest_phys_bits(Some(40), &[hp("0000:01:00.0")], 2048, "t"),
            Some(40)
        );
        assert_eq!(guest_phys_bits(None, &[], 2048, "t"), None);
    }
}
