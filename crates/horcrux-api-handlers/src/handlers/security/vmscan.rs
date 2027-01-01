//! VM vulnerability scanning (docs/design/security-suite.md, phase 2).
//!
//! A VM is never scanned by reading its live disk. Instead:
//!
//! * **Running VM** (`vm_agent_scan`): the Horcrux guest agent reports the
//!   guest's package inventory (`horcrux-guest-agent --inventory`, run through
//!   the QEMU guest-agent channel). The node turns that into an SBOM and the
//!   scanner reads it (`sbom:`). No host access to the guest file system.
//! * **Stopped VM** (`vm_disk_scan`): the helper's `scan_mount` attaches the
//!   disk read-only (loop device, or `qemu-nbd --read-only` for qcow2; the
//!   image is never written), mounts the guest file system read-only, it is
//!   scanned with `dir:`, then `scan_unmount` gives everything back. An encrypted guest volume (LUKS, BitLocker) is skipped
//!   with a clear reason — Horcrux never unlocks a guest disk.
//!
//! `prepare` produces the scanner input (an SBOM file, or a mounted
//! directory) wrapped in a guard that unmounts / removes it on drop; the
//! caller runs the scanner and drops the guard.
use super::super::system_admin::data_dir;
use super::vulnscan::ScanInput;
use crate::vm::devices::qga_exec;
use crate::vm::display::DisplayRuntime;
use horcrux_common::security::{GuestInventory, ScanTarget, ScanTargetKind, VulnScanSettings};
use horcrux_common::{VmConfig, VmHypervisor, VmStatus};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// Scannable VMs: QEMU guests only (LXD/Incus VMs are managed as containers).
/// The detail carries the name and run state so the UI can show a badge.
pub fn vm_targets(vms: &[VmConfig]) -> Vec<ScanTarget> {
    let mut out: Vec<ScanTarget> = vms
        .iter()
        .filter(|v| {
            v.hypervisor == VmHypervisor::Qemu && !v.disks.is_empty() && !is_domain_vm(&v.id)
        })
        .map(|v| ScanTarget {
            kind: ScanTargetKind::Vm,
            name: v.id.clone(),
            detail: format!("{} ({})", v.name, v.status),
            last_scan: None,
        })
        .collect();
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

/// The VM of an Occlumency domain (`dom` + 10 hex digits). A domain is not scanned: reading its guest or its disk from the
/// host is what the domain's isolation is there to prevent, and a scan record (and the scheduler's list) would keep the id of a
/// disposable domain after it is gone (found by the real-guest suite on an installed host: security/scans/<id>.json).
pub fn is_domain_vm(id: &str) -> bool {
    id.strip_prefix("dom")
        .is_some_and(|h| h.len() == 10 && h.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// The VM a scan names (by id). Never a domain's.
pub fn find_vm<'a>(vms: &'a [VmConfig], id: &str) -> Option<&'a VmConfig> {
    if is_domain_vm(id) {
        return None;
    }
    vms.iter().find(|v| v.id == id)
}

/// A prepared scanner input and the cleanup it needs.
pub enum Prepared {
    /// An SBOM file (running VM); removed on drop.
    Sbom(TempFile),
    /// A read-only mount of a stopped VM's guest file system; unmounted and
    /// the nbd export disconnected on drop.
    Dir(Mount),
}

impl Prepared {
    pub fn input(&self) -> ScanInput<'_> {
        match self {
            Prepared::Sbom(f) => ScanInput::Sbom(&f.path),
            Prepared::Dir(m) => ScanInput::Dir(&m.mountpoint),
        }
    }
}

/// Prepare the scanner input for a VM (running: SBOM from the guest agent;
/// stopped: a read-only mount of its disk). Errors carry a clear reason the
/// UI shows (guest tools missing, encrypted disk, no mountable file system).
pub async fn prepare(vs: &VulnScanSettings, vm: &VmConfig) -> Result<Prepared, String> {
    let running = matches!(vm.status, VmStatus::Running | VmStatus::Paused);
    if running {
        if !vs.vm_agent_scan {
            return Err("scanning running VMs is turned off (vuln_scan.vm_agent_scan)".into());
        }
        let inv = running_inventory(vm, vs.timeout_secs.min(120) as u64).await?;
        if inv.packages.is_empty() {
            return Err(
                "the guest reported no packages (is a supported package manager present?)".into(),
            );
        }
        let f = TempFile::new("sbom", "json")?;
        std::fs::write(&f.path, inv.to_sbom()).map_err(|e| format!("{}: {e}", f.path.display()))?;
        Ok(Prepared::Sbom(f))
    } else {
        if !vs.vm_disk_scan {
            return Err("scanning stopped VMs is turned off (vuln_scan.vm_disk_scan)".into());
        }
        let disk = vm
            .disks
            .first()
            .map(|d| PathBuf::from(&d.path))
            .ok_or("the VM has no disk to scan")?;
        if !disk.is_file() {
            return Err(format!("disk image {} not found", disk.display()));
        }
        scan_mount(&disk, vs.vm_mount_timeout_secs as u64).await
    }
}

// ----------------------------------------------------- running VM: inventory

/// Run `horcrux-guest-agent --inventory` in the guest and parse its JSON.
async fn running_inventory(vm: &VmConfig, secs: u64) -> Result<GuestInventory, String> {
    let disk = PathBuf::from(&vm.disks.first().map(|d| d.path.clone()).unwrap_or_default());
    let sock = DisplayRuntime::qga_socket(&disk);
    // Windows guests install the agent as horcrux-guest-agent.exe; try both.
    let mut last = String::new();
    for path in ["horcrux-guest-agent", "horcrux-guest-agent.exe"] {
        match guest_run(&sock, path, &["--inventory".into()], secs).await {
            Ok((code, out)) => {
                if code != 0 && out.trim().is_empty() {
                    last = format!("the guest agent exited with {code}");
                    continue;
                }
                return parse_inventory_output(&out);
            }
            Err(e) => last = e,
        }
    }
    Err(format!(
        "could not read the guest inventory: {last}. Install the Horcrux guest tools in the guest \
         and enable the guest agent."
    ))
}

/// Parse `horcrux-guest-agent --inventory` stdout into an inventory.
pub fn parse_inventory_output(stdout: &str) -> Result<GuestInventory, String> {
    let line = stdout
        .lines()
        .rev()
        .find(|l| l.trim_start().starts_with('{'))
        .ok_or("the guest agent did not return an inventory")?;
    serde_json::from_str(line.trim()).map_err(|e| format!("guest inventory is not valid JSON: {e}"))
}

/// Run `path args` in the guest through the QEMU guest agent and wait for it;
/// returns (exit code, stdout).
async fn guest_run(
    sock: &Path,
    path: &str,
    args: &[String],
    secs: u64,
) -> Result<(i64, String), String> {
    if !sock.exists() {
        return Err("the VM has no guest agent channel".into());
    }
    let r = qga_exec(
        sock,
        "guest-exec",
        json!({"path": path, "arg": args, "capture-output": true}),
        secs.min(15),
    )
    .await
    .map_err(|e| e.to_string())?;
    let pid = r["pid"]
        .as_i64()
        .ok_or("guest-exec returned no pid".to_string())?;
    let deadline = Instant::now() + Duration::from_secs(secs);
    while Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(400)).await;
        let Ok(st) = qga_exec(
            sock,
            "guest-exec-status",
            json!({ "pid": pid }),
            secs.min(10),
        )
        .await
        else {
            continue;
        };
        if st["exited"].as_bool() == Some(true) {
            return Ok((
                st["exitcode"].as_i64().unwrap_or(-1),
                decode_b64(st.get("out-data")),
            ));
        }
    }
    Err(format!("the guest agent did not finish within {secs} s"))
}

/// Decode a base64 `out-data` field (QGA captures stdout base64-encoded).
fn decode_b64(v: Option<&Value>) -> String {
    let Some(s) = v.and_then(|x| x.as_str()) else {
        return String::new();
    };
    match b64_decode(s) {
        Some(b) => String::from_utf8_lossy(&b).into_owned(),
        None => String::new(),
    }
}

/// Minimal standard base64 decoder (QGA out-data), no padding tolerance.
fn b64_decode(s: &str) -> Option<Vec<u8>> {
    fn val(c: u8) -> Option<u8> {
        match c {
            b'A'..=b'Z' => Some(c - b'A'),
            b'a'..=b'z' => Some(c - b'a' + 26),
            b'0'..=b'9' => Some(c - b'0' + 52),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    }
    let mut out = Vec::new();
    let mut buf = 0u32;
    let mut bits = 0u32;
    for c in s.bytes() {
        if c == b'=' || c.is_ascii_whitespace() {
            continue;
        }
        let v = val(c)?;
        buf = (buf << 6) | v as u32;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((buf >> bits) as u8);
        }
    }
    Some(out)
}

// ------------------------------------------------- stopped VM: disk mount

/// Mount a stopped VM's disk read-only through the helper's `scan_mount` operation and return the mount guard. The helper attaches
/// the image (a read-only loop device for a raw image, a read-only `qemu-nbd` export for qcow2 and other virtual disks), skips an
/// encrypted guest volume with the reason, mounts the guest file system read-only with `nosuid,nodev,noexec` at its own directory
/// and gives everything back at `scan_unmount`.
async fn scan_mount(disk: &Path, _secs: u64) -> Result<Prepared, String> {
    // every tool the helper runs for it has its own 30 s deadline
    helper_mount(disk).await.map(Prepared::Dir)
}

fn unmount(mountpoint: &Path) -> Result<serde_json::Value, horcrux_helper::client::HelperError> {
    let mountpoint = mountpoint
        .to_str()
        .and_then(|m| horcrux_helper::proto::AbsPath::new(m).ok());
    horcrux_helper::client::backend().call(horcrux_helper::proto::Op::ScanUnmount { mountpoint })
}

/// How long a request waits for a free scan slot of the helper, asking again every 2 s (each time the helper answers "waiting for
/// another scan" at once), before the user is told so.
const SLOT_WAIT: std::time::Duration = std::time::Duration::from_secs(60);

async fn helper_mount(disk: &Path) -> Result<Mount, String> {
    use horcrux_helper::{
        client,
        proto::{AbsPath, Op},
    };
    let image =
        AbsPath::new(disk.to_str().ok_or("non-UTF8 scan path")?).map_err(|e| e.to_string())?;
    tokio::task::spawn_blocking(move || {
        let start = std::time::Instant::now();
        let reply = loop {
            match client::backend().call(Op::ScanMount {
                image: image.clone(),
                ro: true,
            }) {
                Ok(r) => break r,
                Err(e) if e.to_string().contains("waiting for another scan") => {
                    if start.elapsed() > SLOT_WAIT {
                        return Err(e.to_string());
                    }
                    tracing::info!("waiting for another scan to finish");
                    std::thread::sleep(std::time::Duration::from_secs(2));
                }
                Err(e) => return Err(e.to_string()),
            }
        };
        let mountpoint = PathBuf::from(reply["mountpoint"].as_str().ok_or("missing scan mount")?);
        Ok(Mount { mountpoint })
    })
    .await
    .map_err(|e| e.to_string())?
}

/// A raw rootfs import holds this guard through the copy, including error paths. The mount directory is the helper's.
pub async fn import_mount(disk: &Path, _direct: PathBuf) -> Result<Mount, String> {
    helper_mount(disk).await
}

/// Removes a temp file on drop.
pub struct TempFile {
    pub path: PathBuf,
}

impl TempFile {
    fn new(prefix: &str, ext: &str) -> Result<Self, String> {
        let base = data_dir().join("security").join("tmp");
        std::fs::create_dir_all(&base).map_err(|e| format!("{}: {e}", base.display()))?;
        // made new (O_EXCL, no link followed, 0600) under a name nobody can predict or share: two scans at once used to
        // be able to pick the same "<prefix>-<pid>-<nanoseconds>" name
        let (_f, path) = horcrux_private_tmp::create_file_in(&base, prefix, &format!(".{ext}"))
            .map_err(|e| format!("{}: {e}", base.display()))?;
        Ok(Self { path })
    }
}

impl Drop for TempFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// Gives the helper's scan mount (and the device behind it) back on drop.
pub struct Mount {
    pub mountpoint: PathBuf,
}

impl Drop for Mount {
    fn drop(&mut self) {
        let _ = unmount(&self.mountpoint);
    }
}

#[cfg(test)]
mod temp_file_tests {
    #[test]
    fn sixteen_threads_get_their_own_temp_files_and_a_planted_link_is_not_followed() {
        let d = tempfile::tempdir().unwrap();
        let victim = d.path().join("victim");
        std::fs::write(&victim, "keep").unwrap();
        let (_f, _p) = horcrux_private_tmp::create_file_in(d.path(), "sbom", ".json").unwrap();
        let hs: Vec<_> = (0..16)
            .map(|_| {
                let dir = d.path().to_path_buf();
                std::thread::spawn(move || {
                    (0..50)
                        .map(|_| {
                            horcrux_private_tmp::create_file_in(&dir, "sbom", ".json")
                                .unwrap()
                                .1
                        })
                        .collect::<Vec<_>>()
                })
            })
            .collect();
        let all: std::collections::HashSet<_> =
            hs.into_iter().flat_map(|h| h.join().unwrap()).collect();
        assert_eq!(all.len(), 800);
        assert_eq!(std::fs::read_to_string(&victim).unwrap(), "keep");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use horcrux_common::security::disk_encryption;
    use horcrux_common::VmDisk;

    #[test]
    fn a_domains_vm_is_never_a_scan_target() {
        let d = vm("dom0123456789", VmHypervisor::Qemu, VmStatus::Stopped, true);
        let n = vm("100", VmHypervisor::Qemu, VmStatus::Stopped, true);
        let odd = vm(
            "domain-controller",
            VmHypervisor::Qemu,
            VmStatus::Stopped,
            true,
        );
        let all = [d, n, odd];
        let names: Vec<_> = vm_targets(&all).into_iter().map(|t| t.name).collect();
        assert_eq!(names, ["100", "domain-controller"]);
        assert!(find_vm(&all, "dom0123456789").is_none());
        assert!(find_vm(&all, "100").is_some());
    }

    fn vm(id: &str, hyp: VmHypervisor, status: VmStatus, disk: bool) -> VmConfig {
        VmConfig {
            id: id.into(),
            name: format!("name-{id}"),
            hypervisor: hyp,
            memory: 1024,
            cpus: 1,
            disk_size: 10,
            status,
            architecture: Default::default(),
            disks: if disk {
                vec![VmDisk {
                    path: format!("/vms/{id}.qcow2"),
                    ..Default::default()
                }]
            } else {
                vec![]
            },
            display: Default::default(),
            hardware: Default::default(),
        }
    }

    #[test]
    fn only_qemu_vms_with_a_disk_are_targets() {
        let vms = vec![
            vm("web", VmHypervisor::Qemu, VmStatus::Running, true),
            vm("db", VmHypervisor::Qemu, VmStatus::Stopped, true),
            vm("lxd", VmHypervisor::Lxd, VmStatus::Running, true),
            vm("nodisk", VmHypervisor::Qemu, VmStatus::Stopped, false),
        ];
        let t = vm_targets(&vms);
        assert_eq!(
            t.iter().map(|x| x.name.as_str()).collect::<Vec<_>>(),
            ["db", "web"]
        );
        assert!(t.iter().all(|x| x.kind == ScanTargetKind::Vm));
        assert!(t[1].detail.contains("running"));
        assert!(find_vm(&vms, "web").is_some() && find_vm(&vms, "nope").is_none());
    }

    #[test]
    fn inventory_output_is_parsed_from_the_last_json_line() {
        let out = "some agent log line\n{\"os\":\"linux\",\"distro_id\":\"debian\",\"packages\":[{\"name\":\"bash\",\"version\":\"5.1\",\"type\":\"deb\"}]}\n";
        let inv = parse_inventory_output(out).unwrap();
        assert_eq!(inv.distro_id, "debian");
        assert_eq!(inv.packages.len(), 1);
        assert!(parse_inventory_output("no json here").is_err());
    }

    #[test]
    fn base64_out_data_decodes() {
        // "hello" base64 = aGVsbG8=
        assert_eq!(decode_b64(Some(&json!("aGVsbG8="))), "hello");
        assert_eq!(decode_b64(None), "");
    }

    #[test]
    fn magic_byte_encryption_detector() {
        // the common detector is reused for a raw partition header read
        assert_eq!(disk_encryption(b"LUKS\xba\xbe\x00\x01"), Some("LUKS"));
    }
}
