//! Read-only view of a host. Every path is resolved under `root`, so the same checks run against the real `/`
//! and against a synthetic tree in tests (design section 11.7 (7): preflight golden outputs on synthetic hosts).

use std::path::{Path, PathBuf};

#[derive(Debug, Clone)]
pub struct Probe {
    root: PathBuf,
}

/// A PCI function as seen in sysfs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PciDev {
    pub addr: String,
    /// 24-bit class code (0x020000 = Ethernet).
    pub class: u32,
    pub vendor: u16,
    pub device: u16,
    pub driver: Option<String>,
    pub iommu_group: Option<u32>,
}

impl PciDev {
    pub fn is_bridge(&self) -> bool {
        (self.class >> 16) == 0x06
    }
    pub fn id(&self) -> String {
        format!("{:04x}:{:04x}", self.vendor, self.device)
    }
}

impl Probe {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Probe { root: root.into() }
    }
    pub fn real() -> Self {
        Probe::new("/")
    }
    pub fn root(&self) -> &Path {
        &self.root
    }
    pub fn path(&self, p: &str) -> PathBuf {
        self.root.join(p.trim_start_matches('/'))
    }
    pub fn read(&self, p: &str) -> Option<String> {
        std::fs::read_to_string(self.path(p)).ok()
    }
    pub fn exists(&self, p: &str) -> bool {
        self.path(p).exists()
    }
    pub fn list(&self, p: &str) -> Vec<String> {
        let mut v: Vec<String> = std::fs::read_dir(self.path(p))
            .map(|rd| {
                rd.flatten()
                    .map(|e| e.file_name().to_string_lossy().into_owned())
                    .collect()
            })
            .unwrap_or_default();
        v.sort();
        v
    }
    pub fn link_name(&self, p: &str) -> Option<String> {
        std::fs::read_link(self.path(p))
            .ok()
            .and_then(|t| t.file_name().map(|n| n.to_string_lossy().into_owned()))
    }

    pub fn hostname(&self) -> String {
        self.read("/etc/hostname")
            .or_else(|| self.read("/proc/sys/kernel/hostname"))
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "unknown".into())
    }

    /// Kernel log text. Real host: `dmesg`; synthetic root: `<root>/dmesg.txt`.
    pub fn dmesg(&self) -> String {
        if let Some(t) = self.read("/dmesg.txt") {
            return t;
        }
        if self.root == Path::new("/") {
            if let Ok(o) = std::process::Command::new("dmesg").output() {
                return String::from_utf8_lossy(&o.stdout).into_owned();
            }
        }
        String::new()
    }

    /// Running kernel config: `/proc/config.gz`, else `/boot/config-<release>`, else a plain `/config` (synthetic roots).
    pub fn kernel_config(&self) -> Option<String> {
        if let Ok(raw) = std::fs::read(self.path("/proc/config.gz")) {
            use std::io::Read;
            let mut s = String::new();
            if flate2::read::GzDecoder::new(&raw[..])
                .read_to_string(&mut s)
                .is_ok()
            {
                return Some(s);
            }
        }
        if let Some(rel) = self.read("/proc/sys/kernel/osrelease") {
            if let Some(t) = self.read(&format!("/boot/config-{}", rel.trim())) {
                return Some(t);
            }
        }
        self.read("/config")
    }

    /// Free bytes on the filesystem holding `p` (None when it cannot be read).
    pub fn free_bytes(&self, p: &str) -> Option<u64> {
        use std::os::unix::ffi::OsStrExt;
        let c = std::ffi::CString::new(self.path(p).as_os_str().as_bytes()).ok()?;
        let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
        // SAFETY: c is a valid NUL-terminated path and st a valid out pointer.
        if unsafe { libc::statvfs(c.as_ptr(), &mut st) } != 0 {
            return None;
        }
        Some(st.f_bavail as u64 * st.f_frsize as u64)
    }

    pub fn mem_total_mib(&self) -> Option<u64> {
        let m = self.read("/proc/meminfo")?;
        let l = m.lines().find(|l| l.starts_with("MemTotal:"))?;
        let kb: u64 = l.split_whitespace().nth(1)?.parse().ok()?;
        Some(kb / 1024)
    }

    pub fn pci_devices(&self) -> Vec<PciDev> {
        let hex = |s: Option<String>| {
            s.and_then(|s| u32::from_str_radix(s.trim().trim_start_matches("0x"), 16).ok())
        };
        self.list("/sys/bus/pci/devices")
            .into_iter()
            .filter_map(|addr| {
                let base = format!("/sys/bus/pci/devices/{addr}");
                let class = hex(self.read(&format!("{base}/class")))?;
                let vendor = hex(self.read(&format!("{base}/vendor")))? as u16;
                let device = hex(self.read(&format!("{base}/device")))? as u16;
                let driver = self.link_name(&format!("{base}/driver"));
                let iommu_group = self
                    .link_name(&format!("{base}/iommu_group"))
                    .and_then(|g| g.parse().ok());
                Some(PciDev {
                    addr,
                    class,
                    vendor,
                    device,
                    driver,
                    iommu_group,
                })
            })
            .collect()
    }

    /// Members of an IOMMU group (PCI addresses).
    pub fn group_members(&self, group: u32) -> Vec<String> {
        self.list(&format!("/sys/kernel/iommu_groups/{group}/devices"))
    }

    /// Network interface owning the default IPv4 route, and its PCI address when it has one.
    pub fn default_route_iface(&self) -> Option<(String, Option<String>)> {
        let t = self.read("/proc/net/route")?;
        let iface = t.lines().skip(1).find_map(|l| {
            let f: Vec<&str> = l.split_whitespace().collect();
            (f.len() > 7 && f[1] == "00000000" && f[7] == "00000000").then(|| f[0].to_string())
        })?;
        let dev = format!("/sys/class/net/{iface}/device");
        let mut pci = self.link_name(&dev);
        // a virtio NIC's device link names the virtio device (virtio1); its PCI function is the parent directory
        if pci.as_deref().is_some_and(|n| n.starts_with("virtio")) {
            pci = std::fs::canonicalize(self.path(&dev)).ok().and_then(|c| {
                c.parent()
                    .and_then(|p| p.file_name())
                    .map(|n| n.to_string_lossy().into_owned())
            });
        }
        Some((iface, pci))
    }
}
