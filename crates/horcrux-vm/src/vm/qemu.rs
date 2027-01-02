//! QEMU/KVM integration
use super::rbd;
use horcrux_common::{Result, VmConfig, VmHypervisor, VmStatus};
use std::path::PathBuf;
use std::process::Stdio;
use tokio::process::Command;
use tracing::{debug, error, info, warn};

/// QEMU virtual machine instance
#[derive(Debug, Clone)]
pub struct QemuVm {
    pub id: String,
    pub name: String,
    pub memory: u64,
    pub cpus: u32,
    pub disk_path: PathBuf,
    pub disk_size: u64,
    pub status: VmStatus,
    pub _pid: Option<u32>, // Reserved for future process monitoring
    /// Which hypervisor backs this VM (QEMU, or an LXD/Incus VM).
    pub hypervisor: VmHypervisor,
    /// Guest CPU architecture (selects the qemu-system-* binary).
    pub architecture: horcrux_common::VmArchitecture,
    /// Display protocol, video card and sound card.
    pub display: horcrux_common::VmDisplay,
    /// Network cards, CD-ROM and boot order.
    pub hardware: horcrux_common::VmHardware,
    /// Every disk, `disks[0]` being the one at `disk_path` (the VM's
    /// console sockets, serial log, EFI vars and TPM state sit next to
    /// it). Empty = just `disk_path` on the legacy default bus.
    pub disks: Vec<horcrux_common::VmDisk>,
}

impl QemuVm {
    /// All disks, `disk_path` first (filled in for handles that only know
    /// the first disk).
    pub fn all_disks(&self) -> Vec<horcrux_common::VmDisk> {
        let mut disks = self.disks.clone();
        if disks.is_empty() {
            disks.push(horcrux_common::VmDisk {
                path: self.disk_path.to_string_lossy().to_string(),
                size_gb: self.disk_size,
                disk_type: "default".to_string(),
                ..Default::default()
            });
        } else if !rbd::is_rbd(&disks[0].path) {
            // An RBD first disk keeps its own path; `disk_path` is then the
            // local anchor for the VM's side files.
            disks[0].path = self.disk_path.to_string_lossy().to_string();
        }
        disks
    }

    pub fn to_config(&self) -> VmConfig {
        VmConfig {
            id: self.id.clone(),
            name: self.name.clone(),
            hypervisor: self.hypervisor.clone(),
            memory: self.memory,
            cpus: self.cpus,
            disk_size: self.disk_size,
            status: self.status.clone(),
            architecture: self.architecture.clone(),
            disks: self.all_disks(),
            display: self.display.clone(),
            hardware: self.hardware.clone(),
        }
    }
}

/// `qemu-system-*` binary and (for non-PC targets) the machine type.
pub fn qemu_binary_and_machine(
    arch: &horcrux_common::VmArchitecture,
) -> (&'static str, Option<&'static str>) {
    use horcrux_common::VmArchitecture::*;
    match arch {
        X86_64 => ("qemu-system-x86_64", None),
        Aarch64 => ("qemu-system-aarch64", Some("virt")),
        Riscv64 => ("qemu-system-riscv64", Some("virt")),
        Ppc64le => ("qemu-system-ppc64", Some("pseries")),
    }
}

#[cfg(test)]
thread_local! {
    /// Unit tests (each on its own thread) point the per-VM runtime files at a temporary directory.
    static TEST_RUN_DIR: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
}

/// Directory of the per-VM runtime files (pidfile, QEMU log).
fn run_dir() -> String {
    #[cfg(test)]
    if let Some(d) = TEST_RUN_DIR.with(|c| c.borrow().clone()) {
        return d;
    }
    "/var/run".to_string()
}

/// Pidfile QEMU writes for a VM (`-pidfile`).
pub fn pidfile(vm_id: &str) -> String {
    format!("{}/horcrux-vm-{vm_id}.pid", run_dir())
}

/// Where QEMU's own log goes (`-D`). A daemonized QEMU closes stdout/stderr,
/// so without this the reason it died (a device-reset failure, a vfio DMA
/// error, a guest error) is lost; with it those lines land in a file the
/// start path can read back to tell the operator what happened.
pub fn qemu_log(vm_id: &str) -> String {
    format!("{}/horcrux-vm-{vm_id}.qemu.log", run_dir())
}

/// How long a passthrough VM's QEMU is watched after it daemonizes: a VFIO
/// device or DMA-mapping failure ends it as soon as the firmware programs
/// the PCI BARs, about a second in. Checked every `PASSTHROUGH_POLL_MS`.
const PASSTHROUGH_START_GRACE_MS: u64 = 5000;
const PASSTHROUGH_POLL_MS: u64 = 250;

/// The start-grace watch applies to a VM with passed-through PCI devices that
/// starts normally; an incoming migration's guest stays paused under `-S`.
fn passthrough_grace_applies(incoming: bool, hostpci: &[horcrux_common::VmHostPci]) -> bool {
    !incoming && !hostpci.is_empty()
}

/// Watch `running` for up to `grace_ms`, polling every `poll_ms`; true when
/// the process is gone by the end (it exited inside the grace).
async fn exited_within_grace(grace_ms: u64, poll_ms: u64, running: impl Fn() -> bool) -> bool {
    let mut waited = 0;
    while waited < grace_ms && running() {
        tokio::time::sleep(std::time::Duration::from_millis(poll_ms)).await;
        waited += poll_ms;
    }
    !running()
}

/// A VM that should have passthrough watched did exit inside the grace.
async fn passthrough_start_failed(
    grace_ms: u64,
    poll_ms: u64,
    incoming: bool,
    hostpci: &[horcrux_common::VmHostPci],
    running: impl Fn() -> bool,
) -> bool {
    passthrough_grace_applies(incoming, hostpci)
        && exited_within_grace(grace_ms, poll_ms, running).await
}

/// Only x86_64 guests get the VFIO IOVA (guest physical address bits) check.
fn wants_guest_phys_bits(arch: &horcrux_common::VmArchitecture) -> bool {
    *arch == horcrux_common::VmArchitecture::X86_64
}

/// A VM with passthrough exited inside the start grace: the operator-facing
/// error with what QEMU said and how to recover (`horcrux vm set <id>
/// --remove-hostpci`, or an empty hostpci list through `PUT
/// /api/vms/<id>/config`).
fn passthrough_early_exit_error(
    vm: &QemuVm,
    exit: Option<&horcrux_common::VmLastExit>,
) -> horcrux_common::Error {
    let devs: Vec<&str> = vm
        .hardware
        .hostpci
        .iter()
        .map(|d| d.device.as_str())
        .collect();
    let said = match exit {
        Some(e) => format!(" QEMU reported: {}.", e.lines.join(" / ")),
        None => format!(
            " QEMU left no error message (its log is {}).",
            qemu_log(&vm.id)
        ),
    };
    horcrux_common::Error::System(format!(
        "VM {id} stopped right after starting.{said} It has passed-through device(s) [{devs}]; \
         to boot it without them, remove the passthrough (`horcrux vm set {id} --remove-hostpci`, \
         or PUT /api/vms/{id}/config with an empty hostpci list).",
        id = vm.id,
        devs = devs.join(", "),
    ))
}

/// Whether `pid` is a live process. A zombie (exited, not yet reaped -
/// e.g. a daemonized QEMU whose parent is a container's non-reaping PID 1)
/// no longer runs the guest or writes its disks, so it counts as exited.
///
/// A zombie thread-group LEADER is not an exited process while another thread
/// of the group still runs: after SIGKILL the main thread of a QEMU dies at
/// once and shows `Z` in `/proc/<pid>/stat`, but an iothread/worker stuck in
/// uninterruptible storage I/O (shared NFS cut off by a partition) lives on and
/// can still write the guest's disks once the I/O returns. Reading only the
/// leader's state reported such a QEMU as gone, so the fence never reset the
/// node and the survivors' copy shared the disks with it (lab j02289, partition
/// of 1 node: "SIGKILL pending until the heal").
pub fn pid_alive(pid: u32) -> bool {
    pid_alive_in(std::path::Path::new("/proc"), pid)
}

/// The state letter of a `/proc/.../stat` line ("pid (comm) S ..."; the state
/// follows the last ')').
fn stat_state(stat: &str) -> Option<char> {
    stat.rsplit_once(')')
        .and_then(|(_, rest)| rest.split_whitespace().next())
        .and_then(|s| s.chars().next())
}

/// [`pid_alive`] against another proc root (unit tests).
pub(crate) fn pid_alive_in(proc: &std::path::Path, pid: u32) -> bool {
    let Ok(stat) = std::fs::read_to_string(proc.join(format!("{pid}/stat"))) else {
        return false;
    };
    match stat_state(&stat) {
        Some('Z') | Some('X') => {}
        _ => return true,
    }
    // Zombie leader: alive while any other thread of the group is not dead.
    let Ok(tasks) = std::fs::read_dir(proc.join(format!("{pid}/task"))) else {
        return false;
    };
    tasks.flatten().any(|t| {
        t.file_name().to_string_lossy() != pid.to_string()
            && std::fs::read_to_string(t.path().join("stat"))
                .ok()
                .map(|s| !matches!(stat_state(&s), Some('Z') | Some('X')))
                .unwrap_or(false)
    })
}

/// How long QEMU gets to exit after SIGTERM before it is killed.
const STOP_TERM_GRACE: std::time::Duration = std::time::Duration::from_secs(10);
/// How long to wait for a SIGKILLed QEMU to disappear.
const STOP_KILL_GRACE: std::time::Duration = std::time::Duration::from_secs(10);

/// Wait until none of `pids` is alive; false when some still is after `limit`.
async fn wait_dead(pids: &[u32], limit: std::time::Duration) -> bool {
    let deadline = tokio::time::Instant::now() + limit;
    loop {
        if !pids.iter().any(|p| pid_alive(*p)) {
            return true;
        }
        if tokio::time::Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
}

/// Wait for the real end of `pid`: a pidfd turns readable when the process
/// has exited (no polling interval, no sleep). Falls back to short polls when
/// the kernel has no pidfd_open or the pid is not ours to watch. A zombie
/// leader with a live worker thread is still "alive" (`pid_alive`), so the
/// pidfd is only a wake-up and `pid_alive` has the last word.
async fn wait_pid_end(pid: u32, limit: std::time::Duration) -> bool {
    use std::os::fd::{FromRawFd, OwnedFd};
    let deadline = tokio::time::Instant::now() + limit;
    while pid_alive(pid) {
        let now = tokio::time::Instant::now();
        if now >= deadline {
            return false;
        }
        let fd =
            unsafe { nix::libc::syscall(nix::libc::SYS_pidfd_open, pid as nix::libc::pid_t, 0) };
        let woke = if fd >= 0 {
            let owned = unsafe { OwnedFd::from_raw_fd(fd as i32) };
            // SAFETY: `owned` is a valid pidfd that the AsyncFd now owns until it is dropped.
            match unsafe {
                tokio::io::unix::AsyncFd::register_with_interest(
                    owned,
                    tokio::io::Interest::READABLE,
                )
            } {
                Ok(afd) => tokio::time::timeout(deadline - now, afd.readable())
                    .await
                    .is_ok(),
                Err(_) => false,
            }
        } else {
            false
        };
        if !woke {
            // no pidfd (or the wait timed out): a short poll step
            tokio::time::sleep(std::time::Duration::from_millis(50).min(deadline - now)).await;
        } else if pid_alive(pid) {
            // leader gone, a worker thread still runs: re-check shortly
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    }
    true
}

/// Every live QEMU that is (still) part of VM `vm`: by its `-pidfile`
/// argument and by its disks. The same set `start_vm` refuses to start next
/// to, so waiting for it to be empty makes the start's guard pass.
pub fn vm_live_pids(vm: &QemuVm) -> Vec<u32> {
    let mut pids = qemu_pids_for(&vm.id);
    for d in vm.all_disks() {
        for p in qemu_pids_using(&d.path) {
            if !pids.contains(&p) {
                pids.push(p);
            }
        }
    }
    pids
}

/// The old QEMU of a stop is still ending after the limit.
#[derive(Debug)]
pub struct StillEnding {
    pub pids: Vec<u32>,
}

/// Wait up to `limit` for every QEMU of the VM to be really gone (its disk
/// released), calling `progress(pids, seconds_waited)` about once a second.
/// Returns at once when none is left; `Err(StillEnding)` at the limit.
pub async fn wait_vm_exited(
    vm: &QemuVm,
    limit: std::time::Duration,
    progress: &(dyn Fn(&[u32], u64) + Send + Sync),
) -> std::result::Result<(), StillEnding> {
    let start = tokio::time::Instant::now();
    let deadline = start + limit;
    loop {
        let pids = vm_live_pids(vm);
        if pids.is_empty() {
            return Ok(());
        }
        let now = tokio::time::Instant::now();
        if now >= deadline {
            return Err(StillEnding { pids });
        }
        progress(&pids, (now - start).as_secs());
        let step = (deadline - now).min(std::time::Duration::from_secs(1));
        // all of them, in parallel, for at most one progress step
        let _ = tokio::time::timeout(
            step,
            futures::future::join_all(pids.iter().map(|p| wait_pid_end(*p, step))),
        )
        .await;
    }
}

/// The process state letter of `pid` ("D" = uninterruptible sleep).
fn proc_state(pid: u32) -> char {
    std::fs::read_to_string(format!("/proc/{pid}/stat"))
        .ok()
        .and_then(|s| stat_state(&s))
        .unwrap_or('?')
}

/// Live QEMU processes whose command line satisfies `pred` (the arguments).
fn qemu_pids_where(pred: impl Fn(&[&[u8]]) -> bool) -> Vec<u32> {
    let Ok(rd) = std::fs::read_dir("/proc") else {
        return Vec::new();
    };
    // temp-name-ok: our own pid is only skipped when looking through /proc for holders; nothing is named with it
    let me = std::process::id();
    let mut out = Vec::new();
    for e in rd.flatten() {
        let Some(pid) = e.file_name().to_str().and_then(|n| n.parse::<u32>().ok()) else {
            continue;
        };
        if pid == me {
            continue;
        }
        let Ok(cmd) = std::fs::read(format!("/proc/{pid}/cmdline")) else {
            continue;
        };
        let args: Vec<&[u8]> = cmd.split(|b| *b == 0).collect();
        let argv0 = String::from_utf8_lossy(args.first().copied().unwrap_or_default());
        let base = argv0.rsplit('/').next().unwrap_or_default();
        if !base.starts_with("qemu-system") || !pid_alive(pid) {
            continue;
        }
        if pred(&args) {
            out.push(pid);
        }
    }
    out
}

/// QEMU processes started for VM `id` (its `-pidfile` argument), whether or
/// not the pidfile is still there.
pub fn qemu_pids_for(id: &str) -> Vec<u32> {
    let want = pidfile(id);
    qemu_pids_where(|args| args.contains(&want.as_bytes()))
}

/// QEMU processes that name `path` in their arguments (a disk, `file=...`):
/// the ones that would be a second writer of that disk.
pub fn qemu_pids_using(path: &str) -> Vec<u32> {
    if path.is_empty() {
        return Vec::new();
    }
    qemu_pids_where(|args| {
        args.iter().any(|a| {
            let a = String::from_utf8_lossy(a);
            a.split(',')
                .any(|part| part.strip_prefix("file=") == Some(path) || part == path)
        })
    })
}

/// Whether the pid in a VM's pidfile is a live QEMU process: not a zombie,
/// and still QEMU (a stale pidfile's pid may have been reused by anything).
fn qemu_running_from_pidfile(path: &std::path::Path) -> bool {
    let Some(pid) = std::fs::read_to_string(path)
        .ok()
        .and_then(|s| s.trim().parse::<u32>().ok())
    else {
        return false;
    };
    if !pid_alive(pid) {
        return false;
    }
    std::fs::read(format!("/proc/{pid}/cmdline"))
        .map(|cmd| {
            let argv0 = cmd.split(|b| *b == 0).next().unwrap_or_default();
            if argv0.is_empty() {
                // a zombie leader with live threads has no cmdline any more; its comm stays
                return std::fs::read_to_string(format!("/proc/{pid}/comm"))
                    .map(|c| c.contains("qemu"))
                    .unwrap_or(false);
            }
            String::from_utf8_lossy(argv0).contains("qemu")
        })
        .unwrap_or(false)
}

/// Where a VM's cloud-init seed ISO lives (next to its first disk).
pub fn cloudinit_seed(disk: &std::path::Path) -> PathBuf {
    super::sidecar::anchor(disk).with_extension("cidata.iso")
}

/// UEFI firmware images for aarch64 `virt` guests, in order: QEMU's own
/// edk2 build (Gentoo, Fedora, upstream installs), Debian/Ubuntu
/// qemu-efi-aarch64, Fedora/Arch edk2, Debian AAVMF (64 MiB flash image).
pub const AARCH64_FIRMWARE: &[&str] = &[
    "/usr/share/qemu/edk2-aarch64-code.fd",
    "/usr/share/qemu-efi-aarch64/QEMU_EFI.fd",
    "/usr/share/edk2/aarch64/QEMU_EFI.fd",
    "/usr/share/edk2/aarch64/QEMU_EFI.silent.fd",
    "/usr/share/AAVMF/AAVMF_CODE.fd",
];

/// The first firmware image of `candidates` that exists.
pub fn aarch64_firmware(candidates: &[&str]) -> Option<String> {
    candidates
        .iter()
        .find(|p| std::path::Path::new(p).is_file())
        .map(|p| p.to_string())
}

/// `-bios <edk2 image>` for an aarch64 guest when one of `candidates` exists;
/// nothing for every other architecture.
pub fn bios_args(arch: &horcrux_common::VmArchitecture, candidates: &[&str]) -> Vec<String> {
    if *arch != horcrux_common::VmArchitecture::Aarch64 {
        return Vec::new();
    }
    match aarch64_firmware(candidates) {
        Some(fw) => vec!["-bios".into(), fw],
        None => Vec::new(),
    }
}

/// Input devices for the graphical console. x86 machines have PS/2 keyboard
/// and mouse built in, so they only get the absolute USB tablet (see
/// VmDisplay::relative_mouse). ARM and RISC-V `virt` machines have no input
/// device at all: without a USB keyboard (and a tablet or mouse) every key
/// and click the console sends is dropped.
fn console_input_args(vm: &QemuVm, x86: bool) -> Vec<String> {
    let graphical = vm.display.protocol != horcrux_common::DisplayProtocol::None
        && vm.display.video != horcrux_common::VideoDevice::None;
    let rel = vm.display.relative_mouse;
    if !graphical || (x86 && rel) {
        return Vec::new();
    }
    let mut a = Vec::new();
    if !vm.hardware.usb_controller && vm.hardware.usb.is_empty() {
        a.extend(["-device".into(), "qemu-xhci,id=hxusb".into()]);
    }
    if !rel {
        a.extend([
            "-device".into(),
            "usb-tablet,bus=hxusb.0,id=hxtablet".into(),
        ]);
    }
    if !x86 {
        if rel {
            a.extend(["-device".into(), "usb-mouse,bus=hxusb.0,id=hxmouse".into()]);
        }
        a.extend(["-device".into(), "usb-kbd,bus=hxusb.0,id=hxkbd".into()]);
    }
    a
}

/// Whether `vm` boots with UEFI (OVMF): only x86 guests set to OVMF (the
/// aarch64 `virt` machine gets edk2 through `-bios`, see
/// [`AARCH64_FIRMWARE`]; RISC-V `virt` brings OpenSBI).
pub fn uses_ovmf(vm: &QemuVm) -> bool {
    vm.architecture == horcrux_common::VmArchitecture::X86_64
        && vm.hardware.firmware == horcrux_common::Firmware::Ovmf
}

/// Start the VM with QEMU's D-Bus display for the Horcrux Console? It needs a
/// framebuffer, the node's console setting, and the D-Bus display module in
/// this QEMU; the module is probed last, only when the first two hold.
async fn dbus_display_wanted<F, Fut>(
    video: &horcrux_common::VideoDevice,
    console_enabled: bool,
    module_present: F,
) -> bool
where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    *video != horcrux_common::VideoDevice::None && console_enabled && module_present().await
}

/// The guest-tools ISO to attach: the configured path, when one is set and
/// the file exists.
fn guest_tools_iso_if_present(path: &str) -> Option<PathBuf> {
    let iso = PathBuf::from(path);
    (!path.is_empty() && iso.is_file()).then_some(iso)
}

/// Does a start check that the VM's TPM state exists? Every start but the
/// receiving side of a live migration, whose stream carries the state.
fn tpm_state_check_needed(incoming: bool) -> bool {
    !incoming
}

/// The complete QEMU command line for `vm`: binary plus every argument.
///
/// This is the ONE place QEMU arguments are assembled; `start_vm` only
/// runs what it returns. Add new device/feature arguments here (or in a
/// helper called from here, like `display::qemu_args` for the consoles),
/// and cover them in this module's tests.
pub fn qemu_command(
    vm: &QemuVm,
    runtime: &super::display::DisplayRuntime,
    kvm_available: bool,
    ovmf: Option<&super::firmware::Ovmf>,
) -> (&'static str, Vec<String>) {
    // Binary per guest architecture (this used to always be
    // qemu-system-x86_64, so aarch64/riscv64 VMs silently became x86).
    let (binary, machine) = qemu_binary_and_machine(&vm.architecture);
    let x86 = vm.architecture == horcrux_common::VmArchitecture::X86_64;
    // x86: the configured chipset (i440FX stays QEMU's plain default, so
    // existing VMs keep their exact command line).
    let machine = machine
        .or((x86 && !vm.hardware.machine.is_default()).then(|| vm.hardware.machine.qemu_name()));
    let mut args: Vec<String> = Vec::new();

    // KVM when the host has it and the guest is the host's architecture,
    // otherwise software emulation (TCG) rather than failing. Uses
    // "-machine accel=..." since older QEMU lacks "-accel kvm:tcg".
    let native = vm.architecture == horcrux_common::VmArchitecture::default();
    let accel = if native && kvm_available {
        "kvm:tcg"
    } else {
        "tcg"
    };
    // Secure Boot firmware keeps its variables in SMM-protected flash.
    let secure = x86 && vm.hardware.secure_boot && uses_ovmf(vm);
    args.push("-machine".into());
    args.push(match (machine, secure) {
        (Some(m), true) => format!("{m},smm=on,accel={accel}"),
        (None, true) => format!("pc,smm=on,accel={accel}"),
        (Some(m), false) => format!("{m},accel={accel}"),
        (None, false) => format!("accel={accel}"),
    });
    if secure {
        args.extend([
            "-global".into(),
            "driver=cfi.pflash01,property=secure,value=on".into(),
        ]);
    }
    // CPU model; Windows guests (adv.hyperv) get the node's Hyper-V
    // enlightenments on top (super::tuning).
    let cpu = if x86 {
        super::tuning::cpu_arg(
            vm.hardware.cpu_type.as_deref(),
            &vm.hardware.adv,
            super::tuning::config(),
        )
    } else {
        vm.hardware.cpu_type.clone()
    };
    // Feature flags (`cpu_flags`) follow the model.
    let cpu = cpu.map(|c| {
        let flags: Vec<&str> = vm
            .hardware
            .cpu_flags
            .iter()
            .map(String::as_str)
            .filter(|f| horcrux_common::valid_cpu_flag(f))
            .collect();
        if x86 && !flags.is_empty() {
            format!("{c},{}", flags.join(","))
        } else {
            c
        }
    });
    // VFIO: keep every PCI BAR inside what the host IOMMU can map.
    let cpu = if x86 {
        super::iova::cpu_with_phys_bits(cpu, runtime.guest_phys_bits)
    } else {
        cpu
    };
    match cpu {
        Some(cpu) => args.extend(["-cpu".into(), cpu]),
        None if !x86 => args.extend(["-cpu".into(), "max".into()]),
        None => {}
    }
    // QEMU's aarch64 `virt` machine loads no firmware by itself: without
    // UEFI (edk2) from the distribution the guest boots neither a disk nor
    // an ISO (a blank screen).
    args.extend(bios_args(&vm.architecture, AARCH64_FIRMWARE));

    // CPU topology and memory.
    args.extend(super::advanced::cpu_mem_args(vm));

    // UEFI: read-only OVMF code + the VM's own variable store (qcow2).
    if uses_ovmf(vm) {
        if let Some(ovmf) = ovmf {
            args.extend([
                "-drive".into(),
                format!(
                    "if=pflash,unit=0,format={},readonly=on,file={}",
                    ovmf.code_format(),
                    escape(&ovmf.code.to_string_lossy())
                ),
                "-drive".into(),
                format!(
                    "if=pflash,unit=1,id={},format={},file={}",
                    super::firmware::EFIVARS_DRIVE_ID,
                    super::firmware::efivars_format(&vm.disk_path),
                    escape(&super::firmware::efivars_path(&vm.disk_path).to_string_lossy())
                ),
            ]);
        }
    }

    // Guest PCI layout: its bridges go first, so no automatically placed
    // card can take one of their slots.
    let pci = pci_plan(vm);
    args.extend(pci_bus_args(&pci));

    // Disks (one -drive per disk; with a bus, plus its controller/device).
    let boot_index = BootIndex::new(vm);
    args.extend(disk_args(vm, &boot_index, &pci));

    // Cloud-init NoCloud seed (volume label "cidata"), generated by
    // POST /api/cloudinit/:vm_id next to the disk: attached as a read-only
    // CD-ROM so cloud images configure themselves on first boot.
    let seed = cloudinit_seed(&vm.disk_path);
    if seed.exists() {
        args.extend([
            "-drive".into(),
            format!("file={},format=raw,media=cdrom,readonly=on", seed.display()),
        ]);
    }

    // CD-ROM drive (installer ISOs) with a stable device id, so media can
    // be changed while the VM runs (QMP blockdev-change-medium / eject).
    args.extend(cdrom_args(vm, &boot_index));
    args.extend(extra_cdrom_args(vm));

    // Boot order: per-device bootindex (SeaBIOS and OVMF), or for VMs
    // with a legacy-bus disk (no -device to put it on) SeaBIOS letters.
    args.extend(boot_args(vm, &boot_index));

    // Networking. Without any -nic/-netdev QEMU silently adds a default
    // user-mode (SLIRP) NIC, which NATs the guest through the HOST's own
    // network stack: on a cloud host the guest could then read the host's
    // instance metadata service (169.254.169.254) and its IAM role
    // credentials. So a VM gets exactly the NICs it is configured with
    // (tap devices on host bridges, see `network_args`), and `-nic none`
    // when it has none. Only the implicit NIC is removed - no -nodefaults,
    // so QEMU's other default devices stay.
    args.extend(network_args(vm, &boot_index, &pci));

    // TPM 2.0: swtpm (started by `start_vm`) on its control socket.
    if vm.hardware.tpm {
        let device = vm.hardware.tpm_model().qemu_device(x86);
        args.extend([
            "-chardev".into(),
            format!(
                "socket,id=chrtpm,path={}",
                escape(&super::firmware::tpm_socket(&vm.disk_path).to_string_lossy())
            ),
            "-tpmdev".into(),
            "emulator,id=tpm0,chardev=chrtpm".into(),
            "-device".into(),
            format!("{device},tpmdev=tpm0"),
        ]);
    }

    args.extend(device_args(&vm.hardware, &vm.disk_path, &pci));
    // Occlumency: the guest -> host service channel (copy, file, link) rides on vsock. Only a domain whose policy needs it
    // gets the device, and only for the start that holds its ticket; the CID is the one in the host-signed record.
    if let Some(cid) = crate::domain::guard::vsock_for(&vm.id) {
        args.extend([
            "-device".into(),
            format!("vhost-vsock-pci,id=hxvsock0,guest-cid={cid}"),
        ]);
    }

    args.extend(console_input_args(vm, x86));
    args.extend(super::advanced::device_args(vm));

    // Serial console, QMP, display protocol, video and sound.
    args.extend(super::display::qemu_args(
        &vm.display,
        &vm.architecture,
        runtime,
    ));

    // QEMU's own log file: a daemonized QEMU closes stdout/stderr, so a
    // device/guest error after the fork (the kind a flaky passthrough
    // device triggers) would otherwise vanish. `-d guest_errors` makes
    // QEMU record invalid guest/device operations there too.
    args.extend([
        "-D".into(),
        qemu_log(&vm.id),
        "-d".into(),
        "guest_errors".into(),
    ]);

    // Run detached; the pidfile is how stop/status find the process.
    args.extend(["-daemonize".into(), "-pidfile".into(), pidfile(&vm.id)]);
    (binary, args)
}

/// The receiving QEMU of a live migration: `-S -incoming defer` before
/// `-daemonize`. -S keeps the guest paused after its state arrived, until
/// the source has completed its disk mirrors (the commit then resumes it).
pub fn with_incoming(mut args: Vec<String>) -> Vec<String> {
    let at = args
        .iter()
        .position(|a| a == "-daemonize")
        .unwrap_or(args.len());
    args.splice(
        at..at,
        [
            "-S".to_string(),
            "-incoming".to_string(),
            "defer".to_string(),
        ],
    );
    args
}

/// QMP/QOM id of a VM's CD-ROM drive (used by live media changes).
pub const CDROM_DEVICE_ID: &str = "cdrom0";

/// The host tap device of a VM's `index`-th NIC: `tap<8 hex>i<n>`, derived
/// from the VM id (Linux interface names are limited to 15 characters, VM
/// ids are longer) and stable across restarts, so firewall rules and
/// monitoring can find it.
pub fn tap_name(vm_id: &str, index: usize) -> String {
    horcrux_common::vm_tap_name(vm_id, index)
}

/// File descriptor number QEMU gets the macvtap device of NIC `index` on
/// (`-netdev tap,fd=N`); `start_vm` moves the opened device there in the
/// child before exec (see `pass_fds`).
pub fn macvtap_fd(index: usize) -> i32 {
    MACVTAP_FD_BASE + index as i32
}

const MACVTAP_FD_BASE: i32 = 200;

/// Make each `(file, target)` pair's file descriptor appear as `target` in
/// the child (inheritable, i.e. without close-on-exec). Every source is
/// first copied above all targets, so a source that happens to sit on
/// another pair's target number is never overwritten.
fn pass_fds(cmd: &mut Command, fds: &[(std::fs::File, i32)]) {
    use std::os::fd::AsRawFd;
    if fds.is_empty() {
        return;
    }
    let pairs: Vec<(i32, i32)> = fds.iter().map(|(f, t)| (f.as_raw_fd(), *t)).collect();
    let above = MACVTAP_FD_BASE + horcrux_common::MAX_VM_NICS as i32;
    // SAFETY: only async-signal-safe calls (fcntl, dup2, close) on plain
    // integers and a stack array run between fork and exec (no allocation).
    unsafe {
        cmd.pre_exec(move || {
            // Slots past `pairs.len()` are never read, so the filler value is irrelevant.
            let mut tmp = [0i32; horcrux_common::MAX_VM_NICS];
            for (k, (raw, _)) in pairs.iter().enumerate().take(tmp.len()) {
                tmp[k] = nix::fcntl::fcntl(*raw, nix::fcntl::FcntlArg::F_DUPFD(above))
                    .map_err(std::io::Error::from)?;
            }
            for (k, (_, target)) in pairs.iter().enumerate().take(tmp.len()) {
                nix::unistd::dup2(tmp[k], *target).map_err(std::io::Error::from)?;
                let _ = nix::unistd::close(tmp[k]);
            }
            Ok(())
        });
    }
}

/// How long `wait_monitor` waits for QMP, and after how long without any QEMU process it gives up early.
const MONITOR_READY_SECS: u64 = 120;
const MONITOR_NO_PROCESS_SECS: u64 = 20;

/// QEMU was seen running and is gone again before its monitor answered.
fn exited_during_start(pid_seen: bool, up: bool) -> bool {
    pid_seen && !up
}

/// What a start does about the same-host raw-frame ring (`shm_frames`).
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
enum FrameRingPlan {
    /// Not asked for.
    Off,
    /// Asked for, but the API runs without root: the ring is a root-made file the API cannot create.
    NotWithHelper,
    /// Make it.
    Create,
}

fn frame_ring_plan(shm_frames: bool, helper_mode: bool) -> FrameRingPlan {
    match (shm_frames, helper_mode) {
        (false, _) => FrameRingPlan::Off,
        (true, true) => FrameRingPlan::NotWithHelper,
        (true, false) => FrameRingPlan::Create,
    }
}

/// Without root the helper starts QEMU, and it has no operation for macvtap NICs yet: such a VM is refused.
fn helper_mode_refuses_macvtap(macvtaps: usize) -> bool {
    macvtaps > 0
}

/// The first `n` bytes read from the monitor socket are QEMU's QMP greeting.
fn is_qmp_greeting(buf: &[u8], n: usize) -> bool {
    n > 0 && buf.starts_with(b"{\"QMP\"")
}

/// Why `wait_monitor` stops waiting after `elapsed`, if it must.
fn monitor_timeout(elapsed: std::time::Duration, pid_seen: bool) -> Option<&'static str> {
    if elapsed > std::time::Duration::from_secs(MONITOR_READY_SECS) {
        return Some("QEMU did not become ready in 120 s");
    }
    if !pid_seen && elapsed > std::time::Duration::from_secs(MONITOR_NO_PROCESS_SECS) {
        // no QEMU process at all: the launcher failed quietly
        return Some("QEMU did not start");
    }
    None
}

/// `what`, plus the last non-empty line of QEMU's own log.
fn log_tail_text(log: &str, what: &str) -> String {
    match log.lines().rev().find(|l| !l.trim().is_empty()) {
        Some(l) => format!("{what}: {}", l.trim()),
        None => what.to_string(),
    }
}

/// The isolated launcher (`setsid -f ...`) must exit 0.
fn launcher_failure(st: std::process::ExitStatus) -> Option<String> {
    if st.success() {
        None
    } else {
        Some(format!("the launcher exited with {st}"))
    }
}

/// The old (privileged) start path runs unless the isolated one started QEMU.
fn needs_privileged_start(isolated_started: bool) -> bool {
    !isolated_started
}

/// The error text of a QEMU start that did not succeed (`None` = it succeeded). `log` is the path of QEMU's own log.
fn start_failure_text(output: &std::process::Output, log: &str) -> Option<String> {
    if output.status.success() {
        return None;
    }
    let mut stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    if stderr.trim().is_empty() {
        // A process that dies on a signal or says nothing: the exit status is the only clue.
        // QEMU's own log (-D) holds what the daemonized child said before it died.
        let log = std::fs::read_to_string(log).unwrap_or_default();
        let tail: Vec<&str> = log.lines().rev().take(20).collect();
        let tail = tail.into_iter().rev().collect::<Vec<_>>().join("\n");
        stderr = format!(
            "QEMU exited with {} and printed nothing; its log: {}",
            output.status,
            if tail.trim().is_empty() {
                "(empty)"
            } else {
                tail.as_str()
            }
        );
    }
    Some(stderr)
}

/// QEMU id of spare hot-plug root port `n`.
pub fn hotplug_port_id(n: u32) -> String {
    format!("hxhp{n}")
}

/// Ballooning, guest agent channel and USB (controller + passed-through
/// host devices).
pub fn device_args(
    hw: &horcrux_common::VmHardware,
    disk: &std::path::Path,
    pci: &horcrux_common::pci_layout::PciPlan,
) -> Vec<String> {
    let at = |p: &Option<horcrux_common::pci_layout::PciPos>| {
        p.as_ref().map(|p| p.qemu()).unwrap_or_default()
    };
    let mut a: Vec<String> = Vec::new();
    // Spare PCIe root ports: the only places a q35 machine can take a disk
    // or network card while it runs (`hotplug_slots`; i440FX needs none).
    if hw.machine == horcrux_common::MachineType::Q35 {
        for n in 0..hw.adv.hotplug_slots.unwrap_or(0) {
            a.extend([
                "-device".into(),
                format!(
                    "pcie-root-port,id={},chassis={}",
                    hotplug_port_id(n),
                    101 + n
                ),
            ]);
        }
    }
    if hw.balloon {
        a.extend([
            "-device".into(),
            format!(
                "virtio-balloon-pci,id=balloon0,deflate-on-oom=on{}",
                at(&pci.balloon)
            ),
        ]);
    }
    if hw.guest_agent {
        a.extend([
            "-chardev".into(),
            format!(
                "socket,id=qga0,path={},server=on,wait=off",
                escape(&super::display::DisplayRuntime::qga_socket(disk).to_string_lossy())
            ),
            "-device".into(),
            format!("virtio-serial-pci,id=hxserial{}", at(&pci.agent_serial)),
            "-device".into(),
            "virtserialport,chardev=qga0,name=org.qemu.guest_agent.0,id=qga".into(),
        ]);
    }
    if hw.usb_controller || !hw.usb.is_empty() {
        a.extend(["-device".into(), "qemu-xhci,id=hxusb".into()]);
        for d in &hw.usb {
            a.extend([
                "-device".into(),
                format!(
                    "usb-host,bus=hxusb.0,vendorid=0x{},productid=0x{},id={}",
                    d.vendor_id,
                    d.product_id,
                    super::devices::usb_device_id(d)
                ),
            ]);
        }
    }
    for (i, d) in hw.hostpci.iter().enumerate() {
        let mut dev = super::mdev::device_args(i, d);
        if let Some(last) = dev.last_mut() {
            last.push_str(&pos_at(&pci.hostpci, i));
        }
        a.extend(dev);
    }
    a.extend(super::tuning::device_args(&hw.adv));
    a
}

/// The VM's guest PCI layout (bridges and card positions, see
/// `horcrux_common::pci_layout`): Horcrux's own (nothing placed) or the
/// Proxmox VE tree, so a moved guest sees its cards at the same PCI paths.
pub fn pci_plan(vm: &QemuVm) -> horcrux_common::pci_layout::PciPlan {
    horcrux_common::pci_layout::plan(
        &vm.hardware,
        &vm.all_disks(),
        vm.architecture == horcrux_common::VmArchitecture::X86_64,
    )
}

/// `-device` arguments of the layout's bridges and root ports.
fn pci_bus_args(plan: &horcrux_common::pci_layout::PciPlan) -> Vec<String> {
    plan.buses
        .iter()
        .flat_map(|d| ["-device".to_string(), d.clone()])
        .collect()
}

/// `,bus=..,addr=..` of position `i` of a plan list, or nothing.
fn pos_at(v: &[Option<horcrux_common::pci_layout::PciPos>], i: usize) -> String {
    v.get(i)
        .and_then(|p| p.as_ref())
        .map(|p| p.qemu())
        .unwrap_or_default()
}

/// The queue-pair count of a bridged virtio card that asks for more than one
/// (validated at save time); every other card is single-queue, as before.
pub fn nic_queues(nic: &horcrux_common::VmNic) -> Option<u8> {
    match (nic.queues, nic.model, nic.attach) {
        (Some(q), horcrux_common::NicModel::Virtio, horcrux_common::NicAttach::Bridge)
            if q >= horcrux_common::NIC_QUEUES_MIN =>
        {
            Some(q)
        }
        _ => None,
    }
}

/// Network arguments for `vm`: one tap netdev + NIC device per configured
/// card (the taps are created and attached to their bridges by
/// `setup_taps` before QEMU starts), or `-nic none` when the VM has no
/// network (see the comment in `qemu_command`).
fn network_args(
    vm: &QemuVm,
    boot: &BootIndex,
    plan: &horcrux_common::pci_layout::PciPlan,
) -> Vec<String> {
    if vm.hardware.nets.is_empty() {
        return vec!["-nic".into(), "none".into()];
    }
    let mut args = Vec::new();
    for (i, nic) in vm.hardware.nets.iter().enumerate() {
        args.push("-netdev".into());
        if nic.attach == horcrux_common::NicAttach::Macvtap {
            // A macvtap device can't be opened by name: `start_vm` opens its
            // character device (/dev/tap<ifindex>) and hands it to QEMU as
            // this descriptor.
            args.push(format!("tap,id=net{i},fd={}", macvtap_fd(i)));
        } else {
            let queues = nic_queues(nic)
                .map(|q| format!(",queues={q}"))
                .unwrap_or_default();
            args.push(format!(
                "tap,id=net{i},ifname={},script=no,downscript=no{queues}",
                tap_name(&vm.id, i)
            ));
        }
        let mut dev = format!("{},netdev=net{i},id=nic{i}", nic.model.qemu_device());
        if let Some(mac) = &nic.mac {
            dev.push_str(&format!(",mac={mac}"));
        }
        // Only a bridged virtio card with an explicit MTU (validated at save
        // time) is told its MTU; every other argv stays as it was.
        if let (Some(mtu), horcrux_common::NicModel::Virtio, horcrux_common::NicAttach::Bridge) =
            (nic.mtu, nic.model, nic.attach)
        {
            dev.push_str(&format!(",host_mtu={mtu}"));
        }
        if let Some(q) = nic_queues(nic) {
            dev.push_str(&format!(
                ",mq=on,vectors={}",
                horcrux_common::nic_queue_vectors(q)
            ));
        }
        dev.push_str(&pos_at(&plan.nets, i));
        if let Some(n) = boot.nic(i) {
            dev.push_str(&format!(",bootindex={n}"));
        }
        args.push("-device".into());
        args.push(dev);
    }
    // macvtap NICs: a monitor of their own for the receive-filter watcher.
    args.extend(super::rxfilter::monitor_args(
        &vm.hardware.nets,
        &vm.disk_path,
    ));
    args
}

/// CD-ROM drive: IDE on the x86 PC machine, virtio-SCSI elsewhere (the
/// ARM/RISC-V `virt` machines have no IDE). Always present, empty when no
/// ISO is configured, so an ISO can be inserted later without a restart.
fn cdrom_args(vm: &QemuVm, boot: &BootIndex) -> Vec<String> {
    let mut drive = "if=none,id=cd0,media=cdrom,readonly=on".to_string();
    if let Some(iso) = &vm.hardware.cdrom {
        drive.push_str(&format!(",format=raw,file={}", escape(iso)));
    }
    let bootindex = boot
        .cdrom()
        .map(|n| format!(",bootindex={n}"))
        .unwrap_or_default();
    let mut args = vec!["-drive".into(), drive];
    if vm.architecture == horcrux_common::VmArchitecture::X86_64 {
        args.extend([
            "-device".into(),
            format!("ide-cd,drive=cd0,id={CDROM_DEVICE_ID}{bootindex}"),
        ]);
    } else {
        args.extend([
            "-device".into(),
            "virtio-scsi-pci,id=cdscsi".into(),
            "-device".into(),
            format!("scsi-cd,bus=cdscsi.0,drive=cd0,id={CDROM_DEVICE_ID}{bootindex}"),
        ]);
    }
    args
}

/// Escape a value for QEMU's option parser (a comma is written twice).
fn escape(v: &str) -> String {
    v.replace(',', ",,")
}

/// Where a VM's generated Windows answer-file disc lives (next to its first
/// disk, like the cloud-init seed). Attached while the file exists; Horcrux
/// deletes it once the installed guest's agent answers.
pub fn unattend_iso(disk: &std::path::Path) -> PathBuf {
    super::sidecar::anchor(disk).with_extension("unattend.iso")
}

/// The extra CD-ROM drives (`hardware.extra_cdroms`, read-only ISOs from the
/// library) and the generated answer-file disc when it exists. x86 only: the
/// drives go on the chipset's IDE/AHCI ports.
fn extra_cdrom_args(vm: &QemuVm) -> Vec<String> {
    let mut args = Vec::new();
    if vm.architecture != horcrux_common::VmArchitecture::X86_64 {
        return args;
    }
    let mut isos: Vec<(String, String)> = vm
        .hardware
        .extra_cdroms
        .iter()
        .enumerate()
        .map(|(i, iso)| (format!("cdx{}", i + 1), iso.clone()))
        .collect();
    let answer = unattend_iso(&vm.disk_path);
    if answer.is_file() {
        isos.push(("cdunattend".into(), answer.to_string_lossy().to_string()));
    }
    // Explicit ports: QEMU places an unplaced ide-cd/ide-hd on the LAST IDE
    // bus and fails once that is full ("bus supports only 1 units"), while
    // legacy default-bus disks (`-drive file=`, if=ide) take index slots
    // from the first port up. So: q35 (ich9 AHCI, one unit on each of
    // ide.0-ide.5): the CD-ROM sits on ide.5, legacy disks on ide.0 up, the
    // extra drives on the next free ports above the legacy disks. i440FX
    // (PIIX, two channels x two units): the CD-ROM takes ide.1 unit 0, legacy
    // disks fill ide.0 first, the extra drives get what is left.
    let legacy = vm
        .all_disks()
        .iter()
        .filter(|d| d.disk_type == "default")
        .count();
    let slots: Vec<String> = if vm.hardware.machine == horcrux_common::MachineType::Q35 {
        (legacy..Q35_AHCI_PORTS - 1)
            .map(|p| format!("bus=ide.{p}"))
            .collect()
    } else {
        [(0, 0), (0, 1), (1, 1)]
            .into_iter()
            .filter(|(b, u)| b * 2 + u >= legacy)
            .map(|(b, u)| format!("bus=ide.{b},unit={u}"))
            .collect()
    };
    for (n, (id, iso)) in isos.into_iter().enumerate() {
        // more drives than free ports: QEMU's own error names the drive
        let bus = slots
            .get(n)
            .cloned()
            .unwrap_or_else(|| "bus=ide.0".to_string());
        args.extend([
            "-drive".into(),
            format!(
                "if=none,id={id},media=cdrom,readonly=on,format=raw,file={}",
                escape(&iso)
            ),
            "-device".into(),
            format!("ide-cd,{bus},drive={id},id=dev{id}"),
        ]);
    }
    args
}

/// Ports of the AHCI controller built into QEMU's q35 machine (ich9-ahci).
const Q35_AHCI_PORTS: usize = 6;

/// QEMU drive id (QMP `device`/block backend name) of a VM's `index`-th
/// disk. Stable, so snapshots, live migration mirrors and resizes can
/// address a disk by it.
pub fn disk_drive_id(index: usize) -> String {
    format!("drive-disk{index}")
}

/// Guest-device id (`-device ...,id=diskN`) of a disk with a bus; QMP
/// `block_set_io_throttle` addresses the disk through it.
pub fn disk_device_id(index: usize) -> String {
    format!("disk{index}")
}

/// Delete a disk's backing store: an RBD image (with its snapshots) or a file.
pub async fn remove_disk_file(path: &str) {
    if rbd::is_rbd(path) {
        if let Err(e) = rbd::remove(path).await {
            tracing::warn!("removing RBD disk {path}: {e}");
        }
    } else {
        let _ = tokio::fs::remove_file(path).await;
    }
}

/// QEMU `file=` value of a disk path: an RBD path becomes the librbd
/// spelling with the node's Ceph conf, anything else is the path itself.
pub fn drive_file(path: &str) -> String {
    rbd::qemu_file(path).unwrap_or_else(|| path.to_string())
}

/// Image format of a disk file, from its name (Horcrux creates qcow2).
pub fn disk_format(path: &str) -> &'static str {
    if path.ends_with(".qcow2") {
        "qcow2"
    } else {
        "raw"
    }
}

/// Boot priority of each bootable device (`bootindex=`), from the VM's
/// boot order. Only used when every disk has a bus; a VM with a legacy
/// default-bus disk keeps SeaBIOS `-boot order=` letters (that disk has
/// no -device to carry a bootindex).
struct BootIndex {
    disks: Vec<Option<u32>>,
    cdrom: Option<u32>,
    nics: Vec<Option<u32>>,
    legacy: bool,
}

impl BootIndex {
    fn new(vm: &QemuVm) -> Self {
        use horcrux_common::BootDevice;
        let disks = vm.all_disks();
        let legacy = disks.iter().any(|d| d.disk_type == "default");
        let order: Vec<BootDevice> = if vm.hardware.boot.is_empty() {
            vec![BootDevice::Disk, BootDevice::Cdrom]
        } else {
            vm.hardware.boot.clone()
        };
        let mut b = BootIndex {
            disks: vec![None; disks.len()],
            cdrom: None,
            nics: vec![None; vm.hardware.nets.len()],
            legacy,
        };
        if legacy {
            return b;
        }
        let mut next = 1u32;
        for dev in order {
            match dev {
                BootDevice::Disk => {
                    for d in b.disks.iter_mut() {
                        *d = Some(next);
                        next += 1;
                    }
                }
                BootDevice::Cdrom => {
                    b.cdrom = Some(next);
                    next += 1;
                }
                BootDevice::Net => {
                    for n in b.nics.iter_mut() {
                        *n = Some(next);
                        next += 1;
                    }
                }
            }
        }
        b
    }
    fn disk(&self, i: usize) -> Option<u32> {
        self.disks.get(i).copied().flatten()
    }
    fn cdrom(&self) -> Option<u32> {
        self.cdrom
    }
    fn nic(&self, i: usize) -> Option<u32> {
        self.nics.get(i).copied().flatten()
    }
}

/// `-drive` (+ controller and device) arguments of every disk.
fn disk_args(
    vm: &QemuVm,
    boot: &BootIndex,
    pci: &horcrux_common::pci_layout::PciPlan,
) -> Vec<String> {
    let mut args = Vec::new();
    let mut sata_port = 0usize;
    for (i, d) in vm.all_disks().iter().enumerate() {
        let id = disk_drive_id(i);
        let mut fmt = disk_format(&d.path).to_string();
        let mut secret = String::new();
        if let Some(key) = d.luks_key_file.as_deref() {
            // LUKS volume: QEMU opens it with the key from a secret object (never on the command line).
            args.extend([
                "-object".into(),
                format!("secret,id=hxk{i},file={}", escape(key)),
            ]);
            fmt = "luks".into();
            secret = format!(",key-secret=hxk{i}");
        }
        if d.disk_type == "default" {
            // Exactly the drive every VM got before buses existed (QEMU's
            // default interface), plus a stable id.
            args.extend([
                "-drive".into(),
                format!(
                    "file={},format={fmt}{secret},id={id}",
                    escape(&drive_file(&d.path))
                ),
            ]);
            continue;
        }
        let mut drive = format!(
            "if=none,id={id},file={},format={fmt}{secret}",
            escape(&drive_file(&d.path))
        );
        if !d.cache.is_empty() {
            drive.push_str(&format!(",cache={}", d.cache));
        }
        if d.discard {
            drive.push_str(",discard=unmap");
        }
        drive.push_str(&d.throttle.drive_opts());
        args.extend(["-drive".into(), drive]);
        if d.iothread {
            args.extend(["-object".into(), format!("iothread,id=io{i}")]);
        }
        let bootindex = boot
            .disk(i)
            .map(|n| format!(",bootindex={n}"))
            .unwrap_or_default();
        let ssd = if d.ssd { ",rotation_rate=1" } else { "" };
        let iothread = if d.iothread {
            format!(",iothread=io{i}")
        } else {
            String::new()
        };
        match d.disk_type.as_str() {
            "virtio" => args.extend([
                "-device".into(),
                format!(
                    "virtio-blk-pci,drive={id},id=disk{i}{iothread}{}{bootindex}",
                    pos_at(&pci.disks, i)
                ),
            ]),
            "scsi" => args.extend([
                // One virtio-scsi controller per disk (like Proxmox's
                // virtio-scsi-single), so each can have its own I/O thread.
                "-device".into(),
                format!(
                    "virtio-scsi-pci,id=scsihw{i}{iothread}{}",
                    pos_at(&pci.disks, i)
                ),
                "-device".into(),
                format!("scsi-hd,bus=scsihw{i}.0,drive={id},id=disk{i}{ssd}{bootindex}"),
            ]),
            "sata" => {
                if sata_port == 0 {
                    args.extend([
                        "-device".into(),
                        format!(
                            "ahci,id=ahci0{}",
                            pci.ahci.as_ref().map(|p| p.qemu()).unwrap_or_default()
                        ),
                    ]);
                }
                args.extend([
                    "-device".into(),
                    format!("ide-hd,bus=ahci0.{sata_port},drive={id},id=disk{i}{ssd}{bootindex}"),
                ]);
                sata_port += 1;
            }
            _ => args.extend([
                "-device".into(),
                format!("ide-hd,drive={id},id=disk{i}{ssd}{bootindex}"),
            ]),
        }
    }
    args
}

/// `-boot order=...` (SeaBIOS letters) for x86 guests that have a legacy
/// default-bus disk; everything else boots by bootindex. Default: disk,
/// then CD-ROM - a blank disk falls through to the installer ISO.
fn boot_args(vm: &QemuVm, boot: &BootIndex) -> Vec<String> {
    use horcrux_common::BootDevice;
    if vm.architecture != horcrux_common::VmArchitecture::X86_64 || !boot.legacy {
        return Vec::new();
    }
    let order: String = if vm.hardware.boot.is_empty() {
        "cd".into()
    } else {
        vm.hardware
            .boot
            .iter()
            .map(|d| match d {
                BootDevice::Disk => 'c',
                BootDevice::Cdrom => 'd',
                BootDevice::Net => 'n',
            })
            .collect()
    };
    vec!["-boot".into(), format!("order={order}")]
}

/// `qemu-system-x86_64` -> `/usr/bin/qemu-system-x86_64` (the first match on PATH); an absolute path stays as it is.
fn absolute_program(name: &str) -> Option<String> {
    if name.starts_with('/') {
        return Some(name.to_string());
    }
    std::env::var_os("PATH").and_then(|p| {
        std::env::split_paths(&p)
            .map(|d| d.join(name))
            .find(|c| c.is_file())
            .map(|c| c.to_string_lossy().to_string())
    })
}

/// A VM id as the helper's protocol wants it.
fn helper_vm(id: &str) -> Result<horcrux_helper::proto::VmId> {
    horcrux_helper::proto::VmId::new(id)
        .map_err(|e| horcrux_common::Error::Validation(e.to_string()))
}

/// One privileged operation through the node's helper backend, off the async threads (the call blocks on a socket).
async fn helper_call(op: horcrux_helper::proto::Op) -> Result<serde_json::Value> {
    helper_call_within(op, std::time::Duration::from_secs(900)).await
}

/// The helper's stop of a VM and how long to wait for its answer: the helper itself waits up to both grace periods (each capped at ten
/// minutes by the protocol), the call gets 30 s more.
fn helper_stop_request(
    vm_id: &str,
    term_grace: std::time::Duration,
    kill_grace: std::time::Duration,
) -> Result<(horcrux_helper::proto::Op, std::time::Duration)> {
    let budget = term_grace + kill_grace + std::time::Duration::from_secs(30);
    let op = horcrux_helper::proto::Op::VmStop {
        vm_id: helper_vm(vm_id)?,
        term_grace_ms: term_grace.as_millis().min(600_000) as u32,
        kill_grace_ms: kill_grace.as_millis().min(600_000) as u32,
    };
    Ok((op, budget))
}

/// Why the helper did not start a VM: `refusal` = its policy (or "needs root") said no.
struct HelperStartError {
    refusal: bool,
    message: String,
}

/// A refusal by the helper's policy is a fact about this node's setup with a way out (424, with the reason and a hint), not an
/// internal error (500).
fn helper_start_error(vm_id: &str, e: HelperStartError) -> horcrux_common::Error {
    if e.refusal {
        horcrux_common::Error::NodeLacks {
            reason: "helper-policy",
            message: format!(
                "VM {vm_id} cannot start without root: the privileged helper refuses it: {}.",
                e.message
            ),
            hint: "Add what the VM needs to /etc/horcrux/helper/policy.toml, or turn the unprivileged switch off (HORCRUX_UNPRIVILEGED / the systemd drop-in) so the API starts it as before.".into(),
        }
    } else {
        horcrux_common::Error::System(format!("VM {vm_id} cannot start: {}", e.message))
    }
}

async fn helper_call_within(
    op: horcrux_helper::proto::Op,
    limit: std::time::Duration,
) -> Result<serde_json::Value> {
    helper_call_on(horcrux_helper::client::backend(), op, limit).await
}

/// [`helper_call_within`] against a given backend (tests talk to a stand-in helper on a socket of their own).
async fn helper_call_on(
    be: &horcrux_helper::client::Backend,
    op: horcrux_helper::proto::Op,
    limit: std::time::Duration,
) -> Result<serde_json::Value> {
    let be = be.clone();
    tokio::task::spawn_blocking(move || be.call_within(op, limit))
        .await
        .map_err(|e| horcrux_common::Error::System(e.to_string()))?
        .map_err(|e| horcrux_common::Error::System(e.message))
}

async fn run_ip(program: &str, args: &[&str]) -> Result<()> {
    let out = Command::new(program)
        .args(args)
        .output()
        .await
        .map_err(|e| horcrux_common::Error::System(format!("{program}: {e}")))?;
    if !out.status.success() {
        return Err(horcrux_common::Error::System(format!(
            "{program} {}: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        )));
    }
    Ok(())
}

/// The host's network devices as Horcrux sees them: sysfs `class/net` to
/// look them up and the iproute2 programs (`ip`, `bridge`) that change
/// them. Production uses [`HostNet::system`]; tests point it at a fake
/// sysfs tree and stand-in programs, since real bridges and taps need
/// CAP_NET_ADMIN.
#[derive(Debug, Clone)]
pub struct HostNet {
    sys_class_net: PathBuf,
    /// Where macvtap character devices (`tap<ifindex>`) appear.
    dev_dir: PathBuf,
    /// argv prefix that runs `ip` / `bridge`.
    ip: Vec<String>,
    bridge: Vec<String>,
    /// argv prefix that runs `tc` (NIC rate limits).
    tc: Vec<String>,
    /// How many 50 ms looks `ensure_mac` takes at a new device's address.
    mac_settle_checks: u32,
}

impl HostNet {
    /// This host: /sys/class/net, `ip` and `bridge` from PATH.
    pub fn system() -> Self {
        Self {
            sys_class_net: PathBuf::from("/sys/class/net"),
            dev_dir: PathBuf::from("/dev"),
            ip: vec!["ip".into()],
            bridge: vec!["bridge".into()],
            tc: vec!["tc".into()],
            mac_settle_checks: 8,
        }
    }

    /// This host's view for the tap operations (the same code the root helper runs).
    fn tap_env(&self) -> horcrux_helper::ops::tap::TapEnv {
        horcrux_helper::ops::tap::TapEnv {
            sys_class_net: self.sys_class_net.clone(),
            ip: self.ip.clone(),
            bridge: self.bridge.clone(),
            tc: self.tc.clone(),
            nft: vec!["nft".into()],
            modprobe: vec!["modprobe".into()],
            proc_sys: "/proc/sys".into(),
        }
    }

    /// Cap the tap `tap` at `mbps` Mbit/s both ways: a token-bucket filter
    /// on its egress (traffic towards the guest) and an ingress policer
    /// (traffic the guest sends). The qdiscs go away with the device.
    async fn limit_rate(&self, tap: &str, mbps: u32) -> Result<()> {
        let rate = format!("{mbps}mbit");
        // ~10 ms worth of bytes, at least one jumbo frame's worth.
        let burst = format!("{}", (u64::from(mbps) * 125_000 / 100).max(32_768));
        Self::run(
            &self.tc,
            &[
                "qdisc", "replace", "dev", tap, "root", "tbf", "rate", &rate, "burst", &burst,
                "latency", "50ms",
            ],
        )
        .await?;
        Self::run(
            &self.tc,
            &["qdisc", "replace", "dev", tap, "handle", "ffff:", "ingress"],
        )
        .await?;
        Self::run(
            &self.tc,
            &[
                "filter", "replace", "dev", tap, "parent", "ffff:", "protocol", "all", "prio", "1",
                "u32", "match", "u32", "0", "0", "police", "rate", &rate, "burst", &burst, "drop",
                "flowid", ":1",
            ],
        )
        .await
    }

    async fn run(tool: &[String], args: &[&str]) -> Result<()> {
        let mut argv: Vec<&str> = tool[1..].iter().map(String::as_str).collect();
        argv.extend_from_slice(args);
        run_ip(&tool[0], &argv).await
    }

    /// Run `ip <args>`; a failure is logged, not returned (best-effort
    /// filter updates on a running NIC).
    pub(super) async fn ip_cmd(&self, args: &[&str]) {
        if let Err(e) = Self::run(&self.ip, args).await {
            tracing::debug!("{e}");
        }
    }

    /// A host whose `ip` is the given argv (tests).
    #[cfg(test)]
    pub(super) fn with_ip(ip: Vec<String>) -> Self {
        Self {
            sys_class_net: PathBuf::from("/nonexistent"),
            dev_dir: PathBuf::from("/nonexistent"),
            ip,
            bridge: vec!["true".into()],
            tc: vec!["true".into()],
            mac_settle_checks: 0,
        }
    }

    /// Check that `tap` carries `mac` and keeps it while udev handles the
    /// new device: a changed address is set back once, a second change is an
    /// error naming both addresses. A device without a readable address
    /// (a test tree) is accepted.
    async fn ensure_mac(&self, tap: &str, mac: &str) -> std::result::Result<(), String> {
        let path = self.sys_class_net.join(tap).join("address");
        let current = || {
            std::fs::read_to_string(&path)
                .ok()
                .map(|s| s.trim().to_lowercase())
        };
        let want = mac.to_lowercase();
        let mut reset = false;
        let mut stable = 0;
        // udev acts a few ms after the device appears: watch it settle.
        for _ in 0..=self.mac_settle_checks {
            match current() {
                None => return Ok(()),
                Some(c) if c == want => stable += 1,
                Some(c) => {
                    if reset {
                        return Err(format!(
                            "{tap} has MAC {c} instead of {mac}: something (udev MACAddressPolicy?) keeps changing it; install the horcrux link file for macvtap/tap devices"
                        ));
                    }
                    reset = true;
                    stable = 0;
                    tracing::warn!("{tap}: MAC became {c}, setting {mac} again");
                    Self::run(&self.ip, &["link", "set", tap, "address", mac])
                        .await
                        .map_err(|e| e.to_string())?;
                }
            }
            if stable > self.mac_settle_checks / 2 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        Ok(())
    }

    fn exists(&self, ifname: &str) -> bool {
        self.sys_class_net.join(ifname).exists()
    }

    /// Whether the host has a Linux bridge called `name`, and if it
    /// filters VLANs (`vlan_filtering`).
    pub fn bridge_vlan_aware(&self, name: &str) -> Option<bool> {
        if !horcrux_common::valid_ifname(name) {
            return None;
        }
        let dir = self.sys_class_net.join(name);
        if !dir.join("bridge").is_dir() {
            return None;
        }
        Some(
            std::fs::read_to_string(dir.join("bridge/vlan_filtering"))
                .map(|s| s.trim() == "1")
                .unwrap_or(false),
        )
    }

    /// The MTU of a host network device (`/sys/class/net/<name>/mtu`), read
    /// only: Horcrux never writes a host link's MTU.
    pub fn link_mtu(&self, name: &str) -> Option<u16> {
        if !horcrux_common::valid_ifname(name) {
            return None;
        }
        std::fs::read_to_string(self.sys_class_net.join(name).join("mtu"))
            .ok()?
            .trim()
            .parse()
            .ok()
    }

    /// Refuse a NIC MTU the backing bridge can't carry (the guest-side bounds
    /// are `VmHardware::validate`'s). `net{i}` names the card in the message.
    pub fn check_nic_mtu(
        &self,
        i: usize,
        nic: &horcrux_common::VmNic,
    ) -> std::result::Result<(), String> {
        let Some(mtu) = nic.mtu else { return Ok(()) };
        let link = self
            .link_mtu(&nic.bridge)
            .ok_or_else(|| format!("net{i}: can't read the MTU of bridge {}", nic.bridge))?;
        if mtu > link {
            return Err(format!(
                "net{i}: MTU {mtu} is above the MTU {link} of bridge {} (Horcrux never changes a host link's MTU)",
                nic.bridge
            ));
        }
        Ok(())
    }

    /// Create the tap device of each NIC and plug it into its bridge (with
    /// the VLAN tag as the port's PVID) before QEMU starts. On failure
    /// every tap made so far is removed again.
    pub async fn setup_taps(&self, vm: &QemuVm) -> Result<()> {
        for (i, nic) in vm.hardware.nets.iter().enumerate() {
            if let Err(e) = self.setup_tap(vm, i, nic).await {
                self.remove_taps(&vm.id).await;
                return Err(e);
            }
        }
        Ok(())
    }

    pub async fn setup_tap(
        &self,
        vm: &QemuVm,
        i: usize,
        nic: &horcrux_common::VmNic,
    ) -> Result<()> {
        if nic.attach == horcrux_common::NicAttach::Macvtap {
            return self.setup_macvtap(vm, i, nic).await;
        }
        let vlan_aware = self.bridge_vlan_aware(&nic.bridge).ok_or_else(|| {
            horcrux_common::Error::Validation(format!(
                "net{i}: bridge {} does not exist on this host",
                nic.bridge
            ))
        })?;
        if nic.vlan.is_some() && !vlan_aware {
            return Err(horcrux_common::Error::Validation(format!(
                "net{i}: VLAN tag set but bridge {} is not VLAN-aware (vlan_filtering is off)",
                nic.bridge
            )));
        }
        self.check_nic_mtu(i, nic)
            .map_err(horcrux_common::Error::Validation)?;
        let tap = tap_name(&vm.id, i);
        if horcrux_helper::client::is_remote() {
            // The API does not run as root: the helper makes the tap (named, owned and plugged in by it).
            let (vm_id, bridge, vlan, rate) =
                (vm.id.clone(), nic.bridge.clone(), nic.vlan, nic.rate_mbps);
            let queues = nic_queues(nic);
            return helper_call(horcrux_helper::proto::Op::TapCreate {
                vm_id: helper_vm(&vm_id)?,
                index: i as u8,
                bridge: horcrux_helper::proto::IfName::new(&bridge)
                    .map_err(|e| horcrux_common::Error::Validation(e.to_string()))?,
                vlan,
                rate_mbps: rate,
                queues,
            })
            .await
            .map(|_| ());
        }
        let env = self.tap_env();
        let owner = super::isolation::tap_owner(&vm.id);
        let (t2, b2, vlan, rate) = (tap.clone(), nic.bridge.clone(), nic.vlan, nic.rate_mbps);
        let queues = nic_queues(nic);
        tokio::task::spawn_blocking(move || env.create_tap(&t2, &b2, vlan, rate, queues, owner))
            .await
            .map_err(|e| horcrux_common::Error::System(e.to_string()))?
            .map_err(horcrux_common::Error::System)?;
        debug!("VM {}: net{i} = {tap} on {}", vm.id, nic.bridge);
        Ok(())
    }

    /// Why `name` can't carry a macvtap NIC, or None when it can: it must
    /// exist and be an Ethernet-like device of its own - not a bridge (use
    /// bridge mode there), not a bridge port (the bridge owns its frames),
    /// not Wi-Fi (access points drop frames from a second MAC) and not
    /// another VM's tap/macvtap.
    pub fn macvtap_problem(&self, name: &str) -> Option<String> {
        if !horcrux_common::valid_ifname(name) {
            return Some(format!("{name:?} is not an interface name"));
        }
        let dir = self.sys_class_net.join(name);
        if !dir.exists() {
            return Some(format!("host interface {name} does not exist on this host"));
        }
        if dir.join("bridge").is_dir() {
            return Some(format!(
                "{name} is a bridge: attach the card to the bridge instead of macvtap"
            ));
        }
        if dir.join("brport").exists() || dir.join("master").exists() {
            return Some(format!(
                "{name} is a port of a bridge or bond: use that device instead"
            ));
        }
        if dir.join("wireless").exists() || dir.join("phy80211").exists() {
            return Some(format!(
                "{name} is a Wi-Fi interface: Wi-Fi access points drop frames from a second MAC, so macvtap only works on wired interfaces"
            ));
        }
        if dir.join("tun_flags").exists() || dir.join("macvtap").is_dir() || name == "lo" {
            return Some(format!("{name} can't carry a macvtap card"));
        }
        None
    }

    /// NIC `i` as a macvtap device (bridge mode) on the host interface
    /// `nic.bridge`, carrying the NIC's own MAC. The host's interface and
    /// its addresses are not touched.
    async fn setup_macvtap(
        &self,
        vm: &QemuVm,
        i: usize,
        nic: &horcrux_common::VmNic,
    ) -> Result<()> {
        if let Some(p) = self.macvtap_problem(&nic.bridge) {
            return Err(horcrux_common::Error::Validation(format!("net{i}: {p}")));
        }
        if nic.vlan.is_some() {
            return Err(horcrux_common::Error::Validation(format!(
                "net{i}: a macvtap card can't carry a VLAN tag; use the VLAN interface (e.g. {}.20) as its host interface",
                nic.bridge
            )));
        }
        let mac = nic.mac.as_deref().ok_or_else(|| {
            horcrux_common::Error::Validation(format!(
                "net{i}: a macvtap card needs a fixed MAC address (save the VM once to generate one)"
            ))
        })?;
        let tap = tap_name(&vm.id, i);
        if self.exists(&tap) {
            let _ = Self::run(&self.ip, &["link", "del", &tap]).await;
        }
        // The MAC is part of the creation request. Setting it afterwards
        // lets udev (systemd's 99-default.link, MACAddressPolicy=persistent)
        // rewrite the device's random MAC to a "persistent" one in between,
        // and the host then drops every frame meant for the guest.
        Self::run(
            &self.ip,
            &[
                "link",
                "add",
                "link",
                &nic.bridge,
                "name",
                &tap,
                "address",
                mac,
                "type",
                "macvtap",
                "mode",
                "bridge",
            ],
        )
        .await?;
        Self::run(&self.ip, &["link", "set", &tap, "up"]).await?;
        // All multicast passes until the guest reports its own filter (see
        // vm::rxfilter), and for good with `macvtap_multicast: all`.
        self.init_macvtap_filter(&tap).await;
        if let Err(e) = self.ensure_mac(&tap, mac).await {
            let _ = Self::run(&self.ip, &["link", "del", &tap]).await;
            return Err(horcrux_common::Error::System(format!("net{i}: {e}")));
        }
        if let Some(mbps) = nic.rate_mbps {
            self.limit_rate(&tap, mbps).await?;
        }
        debug!("VM {}: net{i} = macvtap {tap} on {}", vm.id, nic.bridge);
        Ok(())
    }

    /// Open the character device of every macvtap NIC of `vm` (made by
    /// `setup_taps`), paired with the descriptor number QEMU expects it on.
    /// udev creates `/dev/tap<ifindex>`; when it hasn't (yet), the node is
    /// made from the device number sysfs reports.
    pub async fn open_macvtaps(&self, vm: &QemuVm) -> Result<Vec<(std::fs::File, i32)>> {
        let mut out = Vec::new();
        for (i, nic) in vm.hardware.nets.iter().enumerate() {
            if nic.attach != horcrux_common::NicAttach::Macvtap {
                continue;
            }
            let tap = tap_name(&vm.id, i);
            let sys = self.sys_class_net.join(&tap);
            let ifindex = std::fs::read_to_string(sys.join("ifindex"))
                .map(|s| s.trim().to_string())
                .map_err(|e| {
                    horcrux_common::Error::System(format!("net{i}: macvtap {tap}: {e}"))
                })?;
            let node = self.dev_dir.join(format!("tap{ifindex}"));
            for _ in 0..30 {
                if node.exists() {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            }
            if !node.exists() {
                let devno = std::fs::read_to_string(sys.join(format!("macvtap/tap{ifindex}/dev")))
                    .map_err(|e| {
                        horcrux_common::Error::System(format!(
                            "net{i}: macvtap {tap} has no character device: {e}"
                        ))
                    })?;
                let (maj, min) = devno.trim().split_once(':').ok_or_else(|| {
                    horcrux_common::Error::System(format!("net{i}: bad device number {devno:?}"))
                })?;
                let (maj, min): (u64, u64) = (maj.parse().unwrap_or(0), min.parse().unwrap_or(0));
                nix::sys::stat::mknod(
                    &node,
                    nix::sys::stat::SFlag::S_IFCHR,
                    nix::sys::stat::Mode::from_bits_truncate(0o600),
                    nix::sys::stat::makedev(maj, min),
                )
                .map_err(|e| {
                    horcrux_common::Error::System(format!("net{i}: mknod {}: {e}", node.display()))
                })?;
            }
            let f = std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(&node)
                .map_err(|e| {
                    horcrux_common::Error::System(format!("net{i}: open {}: {e}", node.display()))
                })?;
            out.push((f, macvtap_fd(i)));
        }
        Ok(out)
    }

    /// Remove a VM's tap devices (after stop, failed start or delete). Taps
    /// of NICs removed from the config since the last start are covered by
    /// scanning up to the maximum NIC count.
    pub async fn remove_taps(&self, vm_id: &str) {
        if horcrux_helper::client::is_remote() {
            if let Ok(v) = helper_vm(vm_id) {
                if let Err(e) =
                    helper_call(horcrux_helper::proto::Op::TapRemoveAll { vm_id: v }).await
                {
                    tracing::warn!("VM {vm_id}: could not remove its taps: {e}");
                }
            }
            return;
        }
        let env = self.tap_env();
        let id = vm_id.to_string();
        let _ = tokio::task::spawn_blocking(move || {
            for i in 0..horcrux_common::MAX_VM_NICS {
                let tap = tap_name(&id, i);
                if let Err(e) = env.remove_tap(&tap) {
                    tracing::warn!("VM {id}: could not remove {tap}: {e}");
                }
            }
        })
        .await;
    }
}

/// Clean up after a QEMU that exited by itself (guest powered off): its
/// pidfile, console sockets/state and tap devices.
pub async fn cleanup_after_exit(vm: &QemuVm) {
    let _ = tokio::fs::remove_file(pidfile(&vm.id)).await;
    super::display::DisplayRuntime::remove(&vm.disk_path).await;
    HostNet::system().remove_taps(&vm.id).await;
    super::advanced::after_exit(vm).await;
}

/// Checks across a VM's disks: no two share a file, and the buses with a
/// fixed number of ports aren't overfilled (6 SATA ports on the AHCI
/// controller; IDE has 4 units, one of them the CD-ROM).
pub fn validate_disk_set(disks: &[horcrux_common::VmDisk]) -> std::result::Result<(), String> {
    for (i, d) in disks.iter().enumerate() {
        if disks[..i]
            .iter()
            .any(|o| o.path == d.path && !d.path.is_empty())
        {
            return Err(format!(
                "disk{i}: {} is already another disk of this VM",
                d.path
            ));
        }
    }
    let sata = disks.iter().filter(|d| d.disk_type == "sata").count();
    if sata > 6 {
        return Err(format!(
            "{sata} SATA disks: the SATA controller has 6 ports"
        ));
    }
    let ide = disks
        .iter()
        .filter(|d| matches!(d.disk_type.as_str(), "ide" | "default"))
        .count();
    if ide > 3 {
        return Err(format!(
            "{ide} IDE disks: IDE has room for 3 disks next to the CD-ROM; use VirtIO, SCSI or SATA"
        ));
    }
    Ok(())
}

/// QEMU manager for VM operations
pub struct QemuManager {
    storage_path: PathBuf,
}

impl Default for QemuManager {
    fn default() -> Self {
        Self::new()
    }
}

impl QemuManager {
    pub fn new() -> Self {
        Self {
            storage_path: PathBuf::from("/var/lib/horcrux/vms"),
        }
    }

    /// Create a QEMU manager that stores VM disk images under the given
    /// path instead of the hardcoded default. Lets deployments (and tests)
    /// honor `HORCRUX_DATA_DIR`/`HORCRUX_VM_STORAGE` instead of always
    /// requiring `/var/lib/horcrux/vms` to exist and be writable.
    pub fn with_storage_path(storage_path: PathBuf) -> Self {
        rbd::set_anchor_dir(&storage_path);
        Self { storage_path }
    }

    /// Path of a VM's `index`-th disk in this manager's storage directory.
    pub fn disk_file(&self, vm_id: &str, index: usize) -> PathBuf {
        if index == 0 {
            self.storage_path.join(format!("{vm_id}.qcow2"))
        } else {
            self.storage_path.join(format!("{vm_id}-disk{index}.qcow2"))
        }
    }

    /// The VM storage directory.
    pub fn storage_path(&self) -> &std::path::Path {
        &self.storage_path
    }

    /// Create a qcow2 image of `size_gb` GB at `path`.
    pub async fn create_disk_image(path: &std::path::Path, size_gb: u64) -> Result<()> {
        debug!("Creating disk image at {:?} with size {}GB", path, size_gb);
        let output = Command::new("qemu-img")
            .arg("create")
            .arg("-f")
            .arg("qcow2")
            .arg(path)
            .arg(format!("{size_gb}G"))
            .output()
            .await
            .map_err(|e| horcrux_common::Error::System(format!("Failed to run qemu-img: {}", e)))?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            error!("qemu-img failed: {}", stderr);
            return Err(horcrux_common::Error::System(format!(
                "Failed to create disk image: {}",
                stderr
            )));
        }
        Ok(())
    }

    /// Create an empty qcow2 image of exactly `bytes` virtual size (the
    /// receiving end of a live migration's disk mirror).
    pub async fn create_disk_image_bytes(path: &std::path::Path, bytes: u64) -> Result<()> {
        let output = Command::new("qemu-img")
            .args(["create", "-f", "qcow2"])
            .arg(path)
            .arg(bytes.to_string())
            .output()
            .await
            .map_err(|e| horcrux_common::Error::System(format!("Failed to run qemu-img: {}", e)))?;
        if !output.status.success() {
            return Err(horcrux_common::Error::System(format!(
                "Failed to create disk image {}: {}",
                path.display(),
                String::from_utf8_lossy(&output.stderr).trim()
            )));
        }
        Ok(())
    }

    /// Virtual size in bytes of a disk image (`qemu-img info`).
    pub async fn virtual_size(path: &std::path::Path) -> Result<u64> {
        let out = Command::new("qemu-img")
            .args(["info", "--output=json", "-U"])
            .arg(path)
            .output()
            .await
            .map_err(|e| horcrux_common::Error::System(format!("qemu-img: {e}")))?;
        if !out.status.success() {
            return Err(horcrux_common::Error::System(format!(
                "qemu-img info {}: {}",
                path.display(),
                String::from_utf8_lossy(&out.stderr).trim()
            )));
        }
        let v: serde_json::Value = serde_json::from_slice(&out.stdout)
            .map_err(|e| horcrux_common::Error::System(format!("qemu-img info: {e}")))?;
        v["virtual-size"].as_u64().ok_or_else(|| {
            horcrux_common::Error::System(format!(
                "qemu-img info {}: no virtual-size",
                path.display()
            ))
        })
    }

    /// The disks a new VM gets: `config.disks` describes them (bus, cache,
    /// options, size; a size of 0 on the first means `disk_size`) - their
    /// paths are always chosen here, never taken from the request - or,
    /// without any, one VirtIO disk of `disk_size` GB.
    pub fn planned_disks(&self, config: &VmConfig) -> Result<Vec<horcrux_common::VmDisk>> {
        let mut disks: Vec<horcrux_common::VmDisk> = if config.disks.is_empty() {
            vec![horcrux_common::VmDisk {
                size_gb: config.disk_size,
                disk_type: "virtio".into(),
                ..Default::default()
            }]
        } else {
            config.disks.clone()
        };
        if disks.len() > horcrux_common::MAX_VM_DISKS {
            return Err(horcrux_common::Error::Validation(format!(
                "a VM can have at most {} disks",
                horcrux_common::MAX_VM_DISKS
            )));
        }
        for (i, d) in disks.iter_mut().enumerate() {
            if d.disk_type.is_empty() {
                d.disk_type = "virtio".into();
            }
            if i == 0 && d.size_gb == 0 {
                d.size_gb = config.disk_size;
            }
            if d.size_gb == 0 {
                return Err(horcrux_common::Error::Validation(format!(
                    "disk{i}: size must be at least 1 GB"
                )));
            }
            d.validate(i).map_err(horcrux_common::Error::Validation)?;
            // File names are always server-chosen. A disk on a storage pool
            // keeps the directory the API resolved the pool to (the
            // directory of the `path` it set); any other disk goes to the
            // VM storage directory, whatever path the request carried.
            let file = self.disk_file(&config.id, i);
            if let (Some(_), Some((pool, _))) = (&d.storage, rbd::parse(&d.path)) {
                // A disk on a Ceph pool is an RBD image named after the VM
                // and the disk index.
                d.path = rbd::path_of(&pool, &rbd::image_name(&config.id, i));
                continue;
            }
            d.path = match &d.storage {
                None => file.to_string_lossy().to_string(),
                Some(pool) => {
                    let p = std::path::Path::new(&d.path);
                    let dir = p.parent().filter(|dir| {
                        dir.is_absolute()
                            && !dir
                                .components()
                                .any(|c| matches!(c, std::path::Component::ParentDir))
                    });
                    match (dir, file.file_name()) {
                        (Some(dir), Some(name)) => dir.join(name).to_string_lossy().to_string(),
                        _ => {
                            return Err(horcrux_common::Error::Validation(format!(
                                "disk{i}: storage pool {pool} was not resolved to a directory"
                            )))
                        }
                    }
                }
            };
        }
        validate_disk_set(&disks).map_err(horcrux_common::Error::Validation)?;
        Ok(disks)
    }

    /// Create a new QEMU virtual machine (and each of its disks).
    pub async fn create_vm(&self, config: &VmConfig) -> Result<QemuVm> {
        info!("Creating VM: {} (ID: {})", config.name, config.id);

        // Create storage directory if it doesn't exist
        tokio::fs::create_dir_all(&self.storage_path)
            .await
            .map_err(|e| {
                horcrux_common::Error::System(format!("Failed to create storage directory: {}", e))
            })?;

        let disks = self.planned_disks(config)?;
        let mut created: Vec<String> = Vec::new();
        for d in &disks {
            let made = if rbd::is_rbd(&d.path) {
                // `rbd::create` refuses an existing image (409): never reuse one.
                rbd::create(&d.path, d.size_gb).await
            } else {
                let path = PathBuf::from(&d.path);
                // A pool may already hold a volume of that name: never overwrite it.
                if d.storage.is_some() && path.exists() {
                    Err(horcrux_common::Error::AlreadyExists(format!(
                        "{} already exists in storage pool {}",
                        path.display(),
                        d.storage.as_deref().unwrap_or_default()
                    )))
                } else {
                    Self::create_disk_image(&path, d.size_gb).await
                }
            };
            if let Err(e) = made {
                for c in &created {
                    remove_disk_file(c).await;
                }
                return Err(e);
            }
            created.push(d.path.clone());
        }
        // The VM's side files (sockets, EFI vars, TPM, seed) sit next to a
        // local anchor when the first disk is an RBD image.
        let disk_path = if rbd::is_rbd(&created[0]) {
            rbd::anchor_path(&self.storage_path, &config.id)
        } else {
            PathBuf::from(&created[0])
        };

        info!("VM {} created successfully", config.id);

        Ok(QemuVm {
            id: config.id.clone(),
            name: config.name.clone(),
            memory: config.memory,
            cpus: config.cpus,
            disk_path,
            disk_size: disks[0].size_gb,
            status: VmStatus::Stopped,
            _pid: None,
            hypervisor: VmHypervisor::Qemu,
            architecture: config.architecture.clone(),
            display: config.display.clone(),
            hardware: config.hardware.clone(),
            disks,
        })
    }

    /// Rebuild the runtime handle for a VM that exists in the database but
    /// not in this process's memory (e.g. after an API restart). Nothing is
    /// created on disk; the status is taken from the live QEMU process.
    pub fn vm_from_config(&self, config: &VmConfig) -> QemuVm {
        let disk_path = config
            .disks
            .first()
            .filter(|d| !rbd::is_rbd(&d.path))
            .map(|d| PathBuf::from(&d.path))
            .unwrap_or_else(|| rbd::anchor_path(&self.storage_path, &config.id));
        let status = if Self::process_running(&config.id) {
            VmStatus::Running
        } else {
            VmStatus::Stopped
        };
        QemuVm {
            id: config.id.clone(),
            name: config.name.clone(),
            memory: config.memory,
            cpus: config.cpus,
            disk_path,
            disk_size: config.disk_size,
            status,
            _pid: None,
            hypervisor: config.hypervisor.clone(),
            architecture: config.architecture.clone(),
            display: config.display.clone(),
            hardware: config.hardware.clone(),
            disks: config.disks.clone(),
        }
    }

    /// Whether the QEMU process for `vm_id` (per its pidfile) is alive (see
    /// `qemu_running_from_pidfile`: not a zombie, and still QEMU).
    pub fn process_running(vm_id: &str) -> bool {
        // QEMU unlinks its pidfile early in its exit, while it still closes
        // the disks: without the pidfile a VM that is still ending would
        // read as stopped and a restart would start a second QEMU on it.
        qemu_running_from_pidfile(std::path::Path::new(&pidfile(vm_id)))
            || !qemu_pids_for(vm_id).is_empty()
    }

    /// Start a QEMU virtual machine
    pub async fn start_vm(&self, vm: &QemuVm) -> Result<()> {
        self.start_vm_with(vm, false, &Default::default()).await
    }

    /// Start QEMU for the receiving side of a live migration: everything
    /// as for a normal start, but with `-incoming defer` (the guest stays
    /// paused until `migrate-incoming` brings its state over QMP).
    pub async fn start_vm_incoming(&self, vm: &QemuVm) -> Result<()> {
        self.start_vm_with(vm, true, &Default::default()).await
    }

    pub(super) async fn start_vm_with(
        &self,
        vm: &QemuVm,
        incoming: bool,
        sandbox: &super::sandbox::Runtime<'_>,
    ) -> Result<()> {
        info!("Starting VM: {} (ID: {})", vm.name, vm.id);

        if vm.status == VmStatus::Running {
            return Err(horcrux_common::Error::InvalidConfig(format!(
                "VM {} is already running",
                vm.id
            )));
        }

        // Never a second QEMU on the same disk: the stored status can be
        // wrong (the process outlived a failed stop or lost its pidfile),
        // the processes are the truth.
        if !incoming {
            let mut other = qemu_pids_for(&vm.id);
            for d in vm.all_disks() {
                for p in qemu_pids_using(&d.path) {
                    if !other.contains(&p) {
                        other.push(p);
                    }
                }
            }
            if !other.is_empty() {
                return Err(horcrux_common::Error::Conflict(format!(
                    "VM {} is already running (QEMU process {}), or another QEMU still has its disk open; not starting a second one",
                    vm.id,
                    other.iter().map(|p| p.to_string()).collect::<Vec<_>>().join(", ")
                )));
            }
        }

        // Consoles: serial Unix socket (+ <disk>.serial.log), QMP, and the
        // VM's display protocol / video / sound (see vm/display.rs).
        let runtime = super::display::DisplayRuntime::plan(&vm.disk_path, &vm.display)?;
        for stale in [
            &runtime.serial_socket,
            &runtime.qmp_socket,
            &super::display::DisplayRuntime::qga_socket(&vm.disk_path),
            &super::display::DisplayRuntime::guest_tools_socket_path(&vm.disk_path),
        ] {
            let _ = tokio::fs::remove_file(stale).await;
        }
        if let Some(iso) = &vm.hardware.cdrom {
            if !std::path::Path::new(iso).is_file() {
                return Err(horcrux_common::Error::Validation(format!(
                    "The ISO in the VM's CD-ROM drive is missing: {iso}"
                )));
            }
        }
        for iso in &vm.hardware.extra_cdroms {
            if !std::path::Path::new(iso).is_file() {
                return Err(horcrux_common::Error::Validation(format!(
                    "The ISO in one of the VM's extra CD-ROM drives is missing: {iso}"
                )));
            }
        }
        // Nested virtualisation (VBS/HVCI, Hyper-V in the guest) needs it
        // enabled in the host's KVM module.
        if vm.hardware.adv.nested_virt {
            if let Some(why) = super::tuning::nested_kvm_problem(std::path::Path::new("/sys")) {
                return Err(horcrux_common::Error::Validation(why));
            }
        }
        for (i, d) in vm.all_disks().iter().enumerate() {
            // Rebuilding the root can outlast the link checked during home
            // reconciliation. Check both domain devices at launch.
            if crate::domain::guard::has_ticket(&vm.id) {
                if let Some(dataset) = d.path.strip_prefix("/dev/zvol/") {
                    crate::domain::backend::wait_zvol(&d.path, dataset).await?;
                    continue;
                }
            }
            let present = if rbd::is_rbd(&d.path) {
                rbd::exists(&d.path).await?
            } else {
                std::path::Path::new(&d.path).exists()
            };
            if !present {
                return Err(horcrux_common::Error::Validation(format!(
                    "disk{i} of VM {} is missing: {}",
                    vm.id, d.path
                )));
            }
        }
        // Huge pages and the managed device hand-off (gaming VMs) come
        // before the readiness checks; a failed start undoes them, a
        // running VM gets its CPU pinning and an exit watcher.
        if !super::tuning::needs_lifecycle(vm) {
            return self.start_vm_launch(vm, runtime, incoming, sandbox).await;
        }
        super::tuning::prepare_start(vm).await?;
        match self.start_vm_launch(vm, runtime, incoming, sandbox).await {
            Ok(()) => {
                super::tuning::after_start(vm).await;
                Ok(())
            }
            Err(e) => {
                super::tuning::undo_start(vm).await;
                Err(e)
            }
        }
    }

    /// The part of a start that launches QEMU (see `start_vm_with`).
    async fn start_vm_launch(
        &self,
        vm: &QemuVm,
        runtime: super::display::DisplayRuntime,
        incoming: bool,
        sandbox: &super::sandbox::Runtime<'_>,
    ) -> Result<()> {
        // A package update on this node may be replacing a library QEMU needs: wait for it (a few minutes at most) and refuse with a plain
        // message, before swtpm, taps and the other helpers are started for a launch that cannot happen.
        {
            let bin = qemu_binary_and_machine(&vm.architecture).0;
            let out = tokio::task::spawn_blocking(move || {
                horcrux_common::package_update::retry_on_loader_gap(bin, || {
                    std::process::Command::new(bin)
                        .arg("--version")
                        .stdin(Stdio::null())
                        .output()
                })
            })
            .await;
            if let Ok(Ok(o)) = out {
                let stderr = String::from_utf8_lossy(&o.stderr).to_string();
                if horcrux_common::package_update::loader_failure(o.status.code(), &stderr) {
                    return Err(horcrux_common::Error::Conflict(
                        horcrux_common::package_update::gap_message(bin, &stderr),
                    ));
                }
            }
        }
        // Passed-through PCI / mediated devices must be ready (vfio-pci,
        // IOMMU group): QEMU's own failure is far less readable.
        for d in &vm.hardware.hostpci {
            super::mdev::check_device(std::path::Path::new("/sys"), d)?;
        }
        // The devices are free right now: ask the kernel whether their
        // drivers can save device state (a running QEMU holds them, so the
        // answer is kept for the host-save decision).
        {
            let (disk, devs) = (vm.disk_path.clone(), vm.hardware.hostpci.clone());
            let _ = tokio::task::spawn_blocking(move || {
                let env = super::gpucap::Env {
                    sys: std::path::Path::new("/sys"),
                    dev: std::path::Path::new("/dev"),
                    probe: &super::gpucap::KernelVfio,
                };
                super::gpucap::record_probe(&env, &disk, &devs);
            })
            .await;
        }
        // Hookscript: a failing pre-start stops the start.
        super::advanced::run_hook(&vm.hardware.adv, &vm.id, "pre-start").await?;
        // UEFI: OVMF must be installed; the VM gets its variable store.
        let ovmf = if uses_ovmf(vm) {
            let o = super::firmware::find_ovmf_matching(vm.hardware.secure_boot, &vm.disk_path)?;
            super::firmware::ensure_efivars(&vm.disk_path, &o).await?;
            Some(o)
        } else {
            None
        };
        // TPM: swtpm serves the socket QEMU connects to.
        if vm.hardware.tpm {
            // An incoming live migration brings the TPM state in its stream;
            // every other start needs the state the VM had (never an empty TPM).
            if tpm_state_check_needed(incoming) {
                super::firmware::check_tpm_state_for_start(&vm.id, &vm.disk_path, &vm.hardware)?;
            }
            super::firmware::start_swtpm(&vm.id, &vm.disk_path).await?;
        }
        // Tap devices on the configured bridges (before QEMU opens them).
        if let Err(e) = HostNet::system().setup_taps(vm).await {
            super::firmware::stop_swtpm(&vm.disk_path).await;
            return Err(e);
        }
        // virtiofs: one virtiofsd per share, serving the socket QEMU connects to.
        if let Err(e) = super::advanced::start_virtiofsd(vm).await {
            super::firmware::stop_swtpm(&vm.disk_path).await;
            HostNet::system().remove_taps(&vm.id).await;
            return Err(e);
        }
        let kvm = tokio::fs::metadata("/dev/kvm").await.is_ok();
        // Horcrux Console: the D-Bus display when the node has it turned on,
        // the VM has a framebuffer and this QEMU ships the module; the
        // classic consoles stay as they are either way.
        let mut runtime = runtime;
        let c = crate::console::hxc_settings::get();
        runtime.dbus_display = dbus_display_wanted(&vm.display.video, c.enabled, || async {
            #[cfg(feature = "qemu")]
            let present = crate::console::hxc::qemu_dbus::qemu_has_dbus_display(
                qemu_binary_and_machine(&vm.architecture).0,
            )
            .await;
            #[cfg(not(feature = "qemu"))]
            let present = false;
            present
        })
        .await;
        if runtime.dbus_display {
            if c.guest_tools {
                runtime.guest_tools_port = Some(c.guest_tools_port.clone());
                runtime.guest_tools_socket = Some(
                    super::display::DisplayRuntime::guest_tools_socket_path(&vm.disk_path),
                );
                runtime.guest_tools_iso = guest_tools_iso_if_present(&c.guest_tools_iso);
            }
            runtime.dbus_audio = c.audio;
            // Same-host raw frames: a frame ring the guest tools write and
            // the native viewer reads. A failure only costs the local
            // raw-frame path, never the VM start.
            // With the root helper (unprivileged API) there is no ring yet:
            // the ring is a root-made file in a directory the API cannot
            // write, and the helper has no operation for it. Counted as
            // left in docs/HORCRUX-PRIVILEGES.md.
            match frame_ring_plan(c.shm_frames, horcrux_helper::client::is_remote()) {
                FrameRingPlan::Off => {}
                FrameRingPlan::NotWithHelper => tracing::info!(
                    "VM {}: no frame ring while the API runs without root (helper mode); the same-host viewer uses the stream",
                    vm.id
                ),
                FrameRingPlan::Create => {
                    let fps = c.gaming.max_fps;
                    match super::display::create_frame_ring(
                        &c.shm_frames_dir,
                        &vm.id,
                        c.shm_frames_size_mib,
                        c.shm_frames_slots,
                        fps,
                    ) {
                        Ok(p) => {
                            runtime.frame_ring = Some(p);
                            runtime.frame_ring_mib = c.shm_frames_size_mib;
                        }
                        Err(e) => tracing::warn!(
                            "VM {}: no frame ring in {} ({e}); the same-host viewer uses the stream",
                            vm.id,
                            c.shm_frames_dir
                        ),
                    }
                }
            }
        }
        // VFIO devices: the guest may address no more than the host IOMMU
        // maps, or QEMU dies on the first DMA mapping above it (vm::iova).
        if wants_guest_phys_bits(&vm.architecture) {
            let (adv, devs) = (vm.hardware.adv.phys_bits, vm.hardware.hostpci.clone());
            let ram = vm.memory.max(vm.hardware.adv.max_memory_mb.unwrap_or(0));
            let id = vm.id.clone();
            runtime.guest_phys_bits = tokio::task::spawn_blocking(move || {
                super::iova::guest_phys_bits(adv, &devs, ram, &id)
            })
            .await
            .unwrap_or(None);
        }
        let (binary, mut args) = qemu_command(vm, &runtime, kvm, ovmf.as_ref());
        if incoming {
            args = with_incoming(args);
        }
        if let Some(path) = sandbox.share {
            args.extend([
                "-virtfs".into(),
                format!(
                    "local,path={},mount_tag=sandbox,security_model=none,readonly=on",
                    escape(&path.to_string_lossy())
                ),
            ]);
        }
        // macvtap NICs: QEMU gets their character devices as descriptors.
        let macvtaps = match HostNet::system().open_macvtaps(vm).await {
            Ok(f) => f,
            Err(e) => {
                super::firmware::stop_swtpm(&vm.disk_path).await;
                super::advanced::stop_virtiofsd(vm).await;
                HostNet::system().remove_taps(&vm.id).await;
                return Err(e);
            }
        };
        // A new run: the previous run's exit reason no longer applies.
        super::exitlog::clear(&vm.disk_path);
        // Unprivileged QEMU (vm::isolation): when this command line allows
        // it, QEMU runs as an account of its own under seccomp. A VM that
        // cannot, or whose isolated start fails for any reason, is started
        // exactly as before and the reason is recorded: this never makes a
        // start fail.
        // vhost-net (CVE-2026-137688): nothing Horcrux generates names it; if
        // the final command line does anyway, say so loudly (never blocks).
        let _ = super::vhost_guard::check_and_note(&vm.id, binary, &args);
        let mut started = false;
        if sandbox.namespace.is_some() {
            super::isolation::note(
                &vm.id,
                false,
                "sandbox VMs run in their own network namespace",
            );
        } else if horcrux_helper::client::is_remote() {
            // The API does not run as root: only the helper can start QEMU, and there is no start as root to fall back to. A VM
            // that cannot run unprivileged is refused with the reason.
            if helper_mode_refuses_macvtap(macvtaps.len()) {
                super::firmware::stop_swtpm(&vm.disk_path).await;
                super::advanced::stop_virtiofsd(vm).await;
                HostNet::system().remove_taps(&vm.id).await;
                return Err(horcrux_common::Error::System(
                    "macvtap NICs are not supported while the API runs without root (the network helper family is not complete)".into(),
                ));
            }
            match Self::launch_via_helper(
                horcrux_helper::client::backend(),
                vm,
                binary,
                &args,
                &runtime,
            )
            .await
            {
                Ok(()) => {
                    super::isolation::note(&vm.id, true, "");
                    info!(
                        "VM {} runs as its own account under seccomp (started by the helper)",
                        vm.id
                    );
                    started = true;
                }
                Err(e) => {
                    Self::undo_via_helper(horcrux_helper::client::backend(), vm).await;
                    super::firmware::stop_swtpm(&vm.disk_path).await;
                    super::advanced::stop_virtiofsd(vm).await;
                    HostNet::system().remove_taps(&vm.id).await;
                    super::isolation::note(&vm.id, false, &e.message);
                    return Err(helper_start_error(&vm.id, e));
                }
            }
        } else {
            match super::isolation::prepare(&vm.id, &args) {
                Ok(prep) => {
                    match Self::launch_isolated(vm, binary, &prep, &runtime, &macvtaps).await {
                        Ok(()) => {
                            super::isolation::note(&vm.id, true, "");
                            info!(
                                "VM {} runs as account {} under seccomp",
                                vm.id, prep.account.uid
                            );
                            started = true;
                        }
                        Err(reason) => {
                            warn!(
                                "VM {} cannot start unprivileged ({reason}); starting it as before",
                                vm.id
                            );
                            Self::undo_isolated_attempt(vm, &runtime).await;
                            super::isolation::note(&vm.id, false, &reason);
                        }
                    }
                }
                Err(reason) => {
                    info!("VM {} stays privileged: {reason}", vm.id);
                    super::isolation::note(&vm.id, false, &reason);
                }
            }
        }
        if needs_privileged_start(started) {
            // QEMU runs in a cgroup/scope of its own: a manager restart or upgrade never ends a running guest (vm::scope)
            let mut cmd = if let Some(namespace) = sandbox.namespace {
                let mut cmd = super::scope::command(&vm.id, "qemu", "ip");
                cmd.args(["netns", "exec", namespace, binary]);
                cmd
            } else {
                super::scope::command(&vm.id, "qemu", binary)
            };
            cmd.args(&args).stdout(Stdio::null()).stderr(Stdio::piped());
            pass_fds(&mut cmd, &macvtaps);

            debug!("QEMU command: {:?}", cmd);

            let output = cmd
                .output()
                .await
                .map_err(|e| horcrux_common::Error::System(format!("Failed to start VM: {}", e)))?;
            // QEMU has daemonized with its own copies; the API keeps none open.
            drop(macvtaps);

            if let Some(stderr) = start_failure_text(&output, &qemu_log(&vm.id)) {
                error!("QEMU failed to start: {}", stderr);
                // QEMU creates the serial/QMP sockets before it opens the disks;
                // a start that fails afterwards (e.g. a missing backing file)
                // would otherwise leave them behind.
                let _ = tokio::fs::remove_file(pidfile(&vm.id)).await;
                super::display::DisplayRuntime::remove(&vm.disk_path).await;
                HostNet::system().remove_taps(&vm.id).await;
                super::firmware::stop_swtpm(&vm.disk_path).await;
                super::advanced::stop_virtiofsd(vm).await;
                return Err(horcrux_common::Error::System(format!(
                    "Failed to start VM: {}",
                    stderr
                )));
            }
        }

        runtime.save(&vm.disk_path).await?;
        #[cfg(feature = "qemu")]
        crate::console::hxc::deliver::resume(
            &vm.id,
            super::display::DisplayRuntime::qga_socket(&vm.disk_path),
            c.guest_tools_install_timeout_secs.into(),
        );
        super::rxfilter::spawn_watcher(&vm.id, &vm.disk_path, &vm.hardware.nets);
        // Without a password nobody can attach to VNC/SPICE; set this run's.
        // If that fails, don't leave a VM running whose console nobody can
        // ever open: stop it and report the start as failed.
        if let Err(e) = super::display::apply_password(&runtime).await {
            error!(
                "VM {} started but console password could not be set: {}",
                vm.id, e
            );
            if let Some(pid) = std::fs::read_to_string(pidfile(&vm.id))
                .ok()
                .and_then(|s| s.trim().parse::<i32>().ok())
            {
                use nix::sys::signal::{kill, Signal};
                let _ = kill(nix::unistd::Pid::from_raw(pid), Signal::SIGTERM);
            }
            let _ = tokio::fs::remove_file(pidfile(&vm.id)).await;
            super::display::DisplayRuntime::remove(&vm.disk_path).await;
            HostNet::system().remove_taps(&vm.id).await;
            return Err(e);
        }

        super::advanced::run_hook_lenient(&vm.hardware.adv, &vm.id, "post-start").await;

        // A VM with passed-through PCI devices that vanishes within a moment
        // of starting (QEMU daemonized fine, then the device's runtime vfio
        // reset or a guest error killed the process) must fail the start
        // LOUDLY with the reason, not be left for the reconciler to quietly
        // mark Stopped. Otherwise a bad passthrough makes the guest
        // unbootable with no diagnostics and no recourse. The grace only
        // runs for VMs that actually have passthrough, and not for an
        // incoming migration (its guest stays paused under `-S`).
        if passthrough_start_failed(
            PASSTHROUGH_START_GRACE_MS,
            PASSTHROUGH_POLL_MS,
            incoming,
            &vm.hardware.hostpci,
            || Self::process_running(&vm.id),
        )
        .await
        {
            let exit = super::exitlog::record(&vm.disk_path, &qemu_log(&vm.id), true, true);
            error!(
                "VM {} exited right after starting (has passthrough): {}",
                vm.id,
                exit.as_ref()
                    .map(|e| e.reason.as_str())
                    .unwrap_or("no QEMU message")
            );
            let _ = tokio::fs::remove_file(pidfile(&vm.id)).await;
            super::display::DisplayRuntime::remove(&vm.disk_path).await;
            HostNet::system().remove_taps(&vm.id).await;
            super::firmware::stop_swtpm(&vm.disk_path).await;
            super::advanced::stop_virtiofsd(vm).await;
            return Err(passthrough_early_exit_error(vm, exit.as_ref()));
        }

        info!("VM {} started successfully", vm.id);
        Ok(())
    }

    /// Start QEMU as the VM's own account (see `vm::isolation`): in the
    /// foreground below `setsid -f`, ready when its QMP monitor answers.
    async fn launch_isolated(
        vm: &QemuVm,
        binary: &str,
        prep: &super::isolation::Prepared,
        runtime: &super::display::DisplayRuntime,
        macvtaps: &[(std::fs::File, i32)],
    ) -> std::result::Result<(), String> {
        let log = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(qemu_log(&vm.id))
            .map_err(|e| format!("cannot open the QEMU log: {e}"))?;
        let mut cmd =
            super::isolation::command(binary, prep, |p| super::scope::command(&vm.id, "qemu", p));
        cmd.stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::from(log));
        super::isolation::pass(&mut cmd, prep);
        pass_fds(&mut cmd, macvtaps);
        debug!("QEMU command (isolated): {:?}", cmd);
        let st = cmd
            .status()
            .await
            .map_err(|e| format!("cannot run the launcher: {e}"))?;
        if let Some(why) = launcher_failure(st) {
            return Err(why);
        }
        Self::wait_monitor(&vm.id, &runtime.qmp_socket).await
    }

    /// Start QEMU through the root helper (the API has no root): the helper checks the command line against its policy, grants,
    /// binds the sockets, opens the log and starts QEMU as the VM's account; ready when its QMP monitor answers.
    async fn launch_via_helper(
        be: &horcrux_helper::client::Backend,
        vm: &QemuVm,
        binary: &str,
        args: &[String],
        runtime: &super::display::DisplayRuntime,
    ) -> std::result::Result<(), HelperStartError> {
        let plain = |m: String| HelperStartError {
            refusal: false,
            message: m,
        };
        let bin =
            absolute_program(binary).ok_or_else(|| plain(format!("{binary} is not installed")))?;
        let op = horcrux_helper::proto::Op::VmLaunch {
            vm_id: horcrux_helper::proto::VmId::new(&vm.id).map_err(|e| plain(e.to_string()))?,
            binary: horcrux_helper::proto::AbsPath::new(&bin).map_err(|e| plain(e.to_string()))?,
            args: args.to_vec(),
        };
        let be = be.clone();
        tokio::task::spawn_blocking(move || {
            be.call_within(op, std::time::Duration::from_secs(300))
        })
        .await
        .map_err(|e| plain(e.to_string()))?
        .map_err(|e| HelperStartError {
            // the policy said no (or this VM needs root): a fact about this node's setup, not a fault of the API
            refusal: !e.unreachable
                && matches!(
                    e.code,
                    horcrux_helper::proto::Code::Refused | horcrux_helper::proto::Code::NeedsRoot
                ),
            message: e.message,
        })?;
        Self::wait_monitor(&vm.id, &runtime.qmp_socket)
            .await
            .map_err(plain)
    }

    /// A start through the helper failed half way: stop whatever it left (its processes, grants, sockets).
    async fn undo_via_helper(be: &horcrux_helper::client::Backend, vm: &QemuVm) {
        let Ok(id) = horcrux_helper::proto::VmId::new(&vm.id) else {
            return;
        };
        let _ = helper_call_on(
            be,
            horcrux_helper::proto::Op::VmStop {
                vm_id: id,
                term_grace_ms: 500,
                kill_grace_ms: 5_000,
            },
            std::time::Duration::from_secs(30),
        )
        .await;
    }

    /// QEMU answers on QMP only after its initialisation (devices realised,
    /// disks open): the point `-daemonize` used to wait for.
    async fn wait_monitor(vm_id: &str, qmp: &std::path::Path) -> std::result::Result<(), String> {
        use tokio::io::AsyncReadExt;
        let started = tokio::time::Instant::now();
        let mut pid_seen = false;
        loop {
            let up = Self::process_running(vm_id);
            if up {
                pid_seen = true;
            }
            if exited_during_start(pid_seen, up) {
                return Err(Self::log_tail(vm_id, "QEMU exited during start"));
            }
            if let Ok(Ok(mut s)) = tokio::time::timeout(
                std::time::Duration::from_millis(500),
                tokio::net::UnixStream::connect(qmp),
            )
            .await
            {
                let mut b = [0u8; 16];
                if let Ok(Ok(n)) =
                    tokio::time::timeout(std::time::Duration::from_millis(700), s.read(&mut b))
                        .await
                {
                    if is_qmp_greeting(&b, n) {
                        return Ok(());
                    }
                }
            }
            if let Some(what) = monitor_timeout(started.elapsed(), pid_seen) {
                return Err(Self::log_tail(vm_id, what));
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
    }

    fn log_tail(vm_id: &str, what: &str) -> String {
        let log = std::fs::read_to_string(qemu_log(vm_id)).unwrap_or_default();
        log_tail_text(&log, what)
    }

    /// An isolated attempt failed: nothing of it may linger before the VM is
    /// started the old way.
    async fn undo_isolated_attempt(vm: &QemuVm, runtime: &super::display::DisplayRuntime) {
        let vm_id = vm.id.as_str();
        if let Some(pid) = std::fs::read_to_string(pidfile(vm_id))
            .ok()
            .and_then(|s| s.trim().parse::<i32>().ok())
        {
            let _ = nix::sys::signal::kill(
                nix::unistd::Pid::from_raw(pid),
                nix::sys::signal::Signal::SIGKILL,
            );
        }
        let _ = tokio::fs::remove_file(pidfile(vm_id)).await;
        super::isolation::release(vm_id);
        for s in [
            &runtime.serial_socket,
            &runtime.qmp_socket,
            &super::display::DisplayRuntime::qga_socket(&vm.disk_path),
            &super::display::DisplayRuntime::guest_tools_socket_path(&vm.disk_path),
        ] {
            let _ = tokio::fs::remove_file(s).await;
        }
    }

    /// Stop a QEMU virtual machine
    pub async fn stop_vm(&self, vm: &QemuVm) -> Result<()> {
        self.stop_vm_within(vm, STOP_TERM_GRACE, STOP_KILL_GRACE)
            .await
    }

    /// [`Self::stop_vm`] with explicit grace periods (SIGTERM, then SIGKILL).
    pub(crate) async fn stop_vm_within(
        &self,
        vm: &QemuVm,
        term_grace: std::time::Duration,
        kill_grace: std::time::Duration,
    ) -> Result<()> {
        info!("Stopping VM: {} (ID: {})", vm.name, vm.id);

        if vm.status == VmStatus::Stopped {
            return Err(horcrux_common::Error::InvalidConfig(format!(
                "VM {} is already stopped",
                vm.id
            )));
        }

        super::advanced::run_hook_lenient(&vm.hardware.adv, &vm.id, "pre-stop").await;
        let pidfile = pidfile(&vm.id);
        if horcrux_helper::client::is_remote() {
            // The API does not run as root and QEMU is another account's process: the helper stops it (SIGTERM, then SIGKILL after
            // the grace periods) and answers only when none of its processes is left.
            let (op, budget) = helper_stop_request(&vm.id, term_grace, kill_grace)?;
            helper_call_within(op, budget).await.map_err(|e| {
                horcrux_common::Error::System(format!("VM {} is NOT stopped: {e}", vm.id))
            })?;
        } else {
            // Every QEMU process of this VM: the one in the pidfile and any
            // that lost its pidfile (found by their -pidfile argument).
            let mut pids = qemu_pids_for(&vm.id);
            if let Some(p) = std::fs::read_to_string(&pidfile)
                .ok()
                .and_then(|s| s.trim().parse::<u32>().ok())
            {
                if qemu_running_from_pidfile(std::path::Path::new(&pidfile)) && !pids.contains(&p) {
                    pids.push(p);
                }
            }

            use nix::sys::signal::{kill, Signal};
            use nix::unistd::Pid;

            // SIGTERM first (QEMU quits at once, closing its devices); SIGKILL
            // when it has not exited after a grace period (a guest-stuck
            // device, a stopped process). Success is only reported once no such
            // process is left: a false "stopped" lets the admin edit, move or
            // start the same disk a second time.
            for pid in &pids {
                debug!("Sending SIGTERM to PID {pid}");
                let _ = kill(Pid::from_raw(*pid as i32), Signal::SIGTERM);
            }
            if !wait_dead(&pids, term_grace).await {
                for pid in pids.iter().filter(|p| pid_alive(**p)) {
                    tracing::warn!(
                        "VM {}: QEMU pid {pid} ignored SIGTERM for {} s, sending SIGKILL",
                        vm.id,
                        term_grace.as_secs()
                    );
                    let _ = kill(Pid::from_raw(*pid as i32), Signal::SIGKILL);
                }
                if !wait_dead(&pids, kill_grace).await {
                    let stuck: Vec<String> = pids
                        .iter()
                        .filter(|p| pid_alive(**p))
                        .map(|p| format!("{p} (state {})", proc_state(*p)))
                        .collect();
                    return Err(horcrux_common::Error::System(format!(
                        "VM {} is NOT stopped: QEMU process {} did not exit even after SIGKILL \
                         (blocked in the kernel, usually storage I/O). Its disks are still in use: \
                         do not edit, move or start them. It is still shown as running.",
                        vm.id,
                        stuck.join(", ")
                    )));
                }
            }
        }

        // Remove pidfile
        tokio::fs::remove_file(&pidfile).await.ok(); // Ignore errors if file doesn't exist
        super::isolation::release(&vm.id);
        super::display::DisplayRuntime::remove(&vm.disk_path).await;
        HostNet::system().remove_taps(&vm.id).await;
        super::advanced::after_exit(vm).await;

        info!("VM {} stopped successfully", vm.id);
        Ok(())
    }

    /// Delete a QEMU virtual machine
    pub async fn delete_vm(&self, vm: &QemuVm) -> Result<()> {
        info!("Deleting VM: {} (ID: {})", vm.name, vm.id);

        // Ensure VM is stopped first
        if vm.status == VmStatus::Running {
            return Err(horcrux_common::Error::InvalidConfig(format!(
                "Cannot delete running VM {}. Stop it first.",
                vm.id
            )));
        }

        // Files that belong to the disk: console state + serial/QMP
        // sockets (left behind by a QEMU that failed to start or was
        // killed), serial log, cloud-init seed, an interrupted operation's
        // hold marker.
        super::display::DisplayRuntime::remove(&vm.disk_path).await;
        for ext in ["cidata.iso", "serial.log", "display.json", "hold.json"] {
            let _ =
                tokio::fs::remove_file(super::sidecar::anchor(&vm.disk_path).with_extension(ext))
                    .await;
        }
        let _ = tokio::fs::remove_file(pidfile(&vm.id)).await;
        super::exitlog::clear(&vm.disk_path);
        HostNet::system().remove_taps(&vm.id).await;
        super::firmware::remove_state(&vm.disk_path).await;
        super::advanced::stop_virtiofsd(vm).await;

        // Delete the disk images (already gone is fine: the rest is
        // cleaned). The first disk last, since the others' side files
        // are found through it.
        let mut disks: Vec<String> = vm.all_disks().iter().map(|d| d.path.clone()).collect();
        disks.rotate_left(1);
        for disk in disks {
            if rbd::is_rbd(&disk) {
                rbd::remove(&disk).await?;
                continue;
            }
            let disk = PathBuf::from(&disk);
            if super::sidecar::is_device(&disk) {
                // A device disk is never unlinked (that would only drop the
                // /dev node). A zvol Horcrux made for this VM (an adopted
                // clone, `horcrux:vm=<id>`) is destroyed; any other device
                // belongs to someone else and stays.
                super::sidecar::destroy_owned_zvol(&disk, &vm.id).await?;
                continue;
            }
            match tokio::fs::remove_file(&disk).await {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => {
                    return Err(horcrux_common::Error::System(format!(
                        "Failed to delete disk image {}: {}",
                        disk.display(),
                        e
                    )))
                }
            }
        }

        info!("VM {} deleted successfully", vm.id);
        Ok(())
    }

    /// The images `disk` sits on top of in its qcow2 backing chain,
    /// nearest first, as absolute paths. A backing file that no longer
    /// exists is still listed (it ends the chain). Empty for a standalone
    /// image or one qemu-img can't read.
    pub async fn backing_files(disk: &std::path::Path) -> Vec<PathBuf> {
        let mut chain = Vec::new();
        let mut current = disk.to_path_buf();
        // A chain longer than this is a loop, not something to follow.
        for _ in 0..32 {
            let out = match Command::new("qemu-img")
                .args(["info", "--output=json", "-U"])
                .arg(&current)
                .output()
                .await
            {
                Ok(o) if o.status.success() => o,
                _ => break,
            };
            let info: serde_json::Value = match serde_json::from_slice(&out.stdout) {
                Ok(v) => v,
                Err(_) => break,
            };
            let backing = info["full-backing-filename"]
                .as_str()
                .or_else(|| info["backing-filename"].as_str())
                .filter(|b| !b.is_empty());
            let Some(backing) = backing else { break };
            let mut next = PathBuf::from(backing);
            if next.is_relative() {
                if let Some(dir) = current.parent() {
                    next = dir.join(next);
                }
            }
            chain.push(next.clone());
            if !next.is_file() {
                break;
            }
            current = next;
        }
        chain
    }

    /// Check if KVM is available
    pub fn check_kvm_available() -> bool {
        std::path::Path::new("/dev/kvm").exists()
    }

    /// Get QEMU version
    pub async fn get_qemu_version() -> Result<String> {
        let output = Command::new("qemu-system-x86_64")
            .arg("--version")
            .output()
            .await
            .map_err(|e| {
                horcrux_common::Error::System(format!("Failed to run qemu-system-x86_64: {}", e))
            })?;

        if !output.status.success() {
            return Err(horcrux_common::Error::System(
                "QEMU not found or not working".to_string(),
            ));
        }

        let version = String::from_utf8_lossy(&output.stdout);
        Ok(version.lines().next().unwrap_or("Unknown").to_string())
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_helper_refusal_is_not_an_internal_error() {
        let refused = super::helper_start_error(
            "v1",
            super::HelperStartError {
                refusal: true,
                message: "device /dev/net/tun is not on the policy's list".into(),
            },
        );
        match refused {
            horcrux_common::Error::NodeLacks {
                reason,
                message,
                hint,
            } => {
                assert_eq!(reason, "helper-policy");
                assert!(
                    message.contains("/dev/net/tun") && message.contains("v1"),
                    "{message}"
                );
                assert!(hint.contains("policy.toml"), "{hint}");
            }
            other => panic!("a policy refusal must not be {other}"),
        }
        let failed = super::helper_start_error(
            "v1",
            super::HelperStartError {
                refusal: false,
                message: "qemu exited".into(),
            },
        );
        assert!(matches!(failed, horcrux_common::Error::System(_)));
    }

    /// QMP `block_set_io_throttle` addresses a disk by these two ids; pin both
    /// spellings (a mutant returning a constant would throttle the wrong disk).
    #[test]
    fn disk_ids_are_per_index() {
        assert_eq!(super::disk_drive_id(0), "drive-disk0");
        assert_eq!(super::disk_drive_id(3), "drive-disk3");
        assert_eq!(super::disk_device_id(0), "disk0");
        assert_eq!(super::disk_device_id(7), "disk7");
    }

    #[test]
    fn zombie_leader_with_a_live_thread_is_alive() {
        let d = std::env::temp_dir().join(format!("hx-proc-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let mk = |pid: &str, tid: &str, state: char| {
            let t = d.join(pid).join("task").join(tid);
            std::fs::create_dir_all(&t).unwrap();
            let line = format!("{tid} (qemu-system-x86) {state} 1 1 1 0 -1 0\n");
            std::fs::write(t.join("stat"), &line).unwrap();
            if tid == pid {
                std::fs::write(d.join(pid).join("stat"), &line).unwrap();
            }
        };
        mk("10", "10", 'Z');
        mk("10", "11", 'D'); // iothread stuck in storage I/O
        assert!(
            super::pid_alive_in(&d, 10),
            "live thread keeps the group alive"
        );
        mk("10", "11", 'Z');
        assert!(!super::pid_alive_in(&d, 10), "all threads dead");
        mk("20", "20", 'S');
        assert!(super::pid_alive_in(&d, 20));
        assert!(!super::pid_alive_in(&d, 30), "no such pid");
        let _ = std::fs::remove_dir_all(&d);
    }
    #[test]
    fn exited_unreaped_qemu_is_not_running() {
        use std::os::unix::process::CommandExt;
        let dir = tempfile::tempdir().unwrap();
        let pidfile = dir.path().join("vm.pid");
        // No pidfile / garbage pidfile.
        assert!(!qemu_running_from_pidfile(&pidfile));
        std::fs::write(&pidfile, "not-a-pid").unwrap();
        assert!(!qemu_running_from_pidfile(&pidfile));

        // A live process that is QEMU (argv[0] as QEMU sets it) is running.
        let mut live = std::process::Command::new("sleep")
            .arg0("qemu-system-x86_64")
            .arg("30")
            .spawn()
            .unwrap();
        // spawn() returns once the child's close-on-exec fds are closed,
        // which happens inside execve before the kernel has set up the new
        // argv; /proc/<pid>/cmdline reads empty for that instant. Wait for
        // the exec to finish (a real QEMU writes its pidfile long after).
        for _ in 0..250 {
            if std::fs::read(format!("/proc/{}/cmdline", live.id()))
                .map(|c| !c.is_empty())
                .unwrap_or(false)
            {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        std::fs::write(&pidfile, format!("{}\n", live.id())).unwrap();
        assert!(qemu_running_from_pidfile(&pidfile), "live QEMU is running");

        // The same QEMU after it exited but before anyone reaped it: a
        // zombie, which must count as stopped.
        live.kill().unwrap();
        let zpid = live.id();
        for _ in 0..250 {
            if !pid_alive(zpid) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert!(
            std::fs::read_to_string(format!("/proc/{zpid}/stat")).is_ok(),
            "still unreaped (a zombie) at this point"
        );
        assert!(!pid_alive(zpid), "zombie is not alive");
        assert!(
            !qemu_running_from_pidfile(&pidfile),
            "exited-but-unreaped QEMU is not running"
        );
        live.wait().unwrap();
        assert!(!qemu_running_from_pidfile(&pidfile), "reaped QEMU is gone");

        // A stale pidfile whose pid now belongs to something else.
        let mut other = std::process::Command::new("sleep")
            .arg("30")
            .spawn()
            .unwrap();
        std::fs::write(&pidfile, other.id().to_string()).unwrap();
        assert!(
            !qemu_running_from_pidfile(&pidfile),
            "a reused pid that is not QEMU is not the VM"
        );
        other.kill().unwrap();
        other.wait().unwrap();
    }

    use super::*;

    #[test]
    fn cloudinit_seed_is_attached_only_when_generated() {
        let d = std::env::temp_dir().join(format!("ci-seed-test-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let mut v = vm(VmArchitecture::X86_64, VmDisplay::default());
        v.disk_path = d.join("seed-vm.qcow2");
        let rt = crate::vm::display::DisplayRuntime::plan(&v.disk_path, &v.display).unwrap();
        let has_seed = |args: &[String]| args.iter().any(|a| a.contains("cidata.iso"));
        let (_, args) = qemu_command(&v, &rt, false, None);
        assert!(!has_seed(&args), "no seed generated: {args:?}");
        std::fs::write(cloudinit_seed(&v.disk_path), b"iso").unwrap();
        let (_, args) = qemu_command(&v, &rt, false, None);
        let seed = format!(
            "file={},format=raw,media=cdrom,readonly=on",
            d.join("seed-vm.cidata.iso").display()
        );
        assert!(args.contains(&seed), "{args:?}");
        std::fs::remove_dir_all(&d).unwrap();
    }

    use horcrux_common::{DisplayProtocol, SoundDevice, VideoDevice, VmArchitecture, VmDisplay};

    fn vm(arch: VmArchitecture, display: VmDisplay) -> QemuVm {
        QemuVm {
            id: "t1".into(),
            name: "t1".into(),
            memory: 256,
            cpus: 2,
            disk_path: "/vms/t1.qcow2".into(),
            disk_size: 1,
            status: VmStatus::Stopped,
            _pid: None,
            hypervisor: VmHypervisor::Qemu,
            architecture: arch,
            display,
            hardware: Default::default(),
            disks: Vec::new(),
        }
    }

    // These fixtures describe an x86 guest even when the runner is ARM.
    fn x86_accel() -> &'static str {
        if cfg!(target_arch = "x86_64") {
            "kvm:tcg"
        } else {
            "tcg"
        }
    }

    #[test]
    fn one_command_line_with_consoles_and_pidfile() {
        let d = VmDisplay {
            protocol: DisplayProtocol::Spice,
            video: VideoDevice::Qxl,
            sound: SoundDevice::IntelHda,
            relative_mouse: false,
            keyboard_layout: None,
            clipboard_agent: false,
            record_console: false,
        };
        let v = vm(VmArchitecture::X86_64, d.clone());
        let rt = super::super::display::DisplayRuntime::plan(&v.disk_path, &d).unwrap();
        let (bin, args) = qemu_command(&v, &rt, true, None);
        let a = args.join(" ");
        assert_eq!(bin, "qemu-system-x86_64");
        assert!(
            a.starts_with(&format!(
                "-machine accel={} -m 256 -smp 2 -drive file=/vms/t1.qcow2,format=qcow2",
                x86_accel()
            )),
            "{a}"
        );
        assert!(a.contains("-serial chardev:serial0") && a.contains("-qmp unix:/vms/t1.qmp.sock"));
        assert!(a.contains("-spice port=") && a.contains("-audiodev spice,id=snd0"));
        assert!(
            a.ends_with("-daemonize -pidfile /var/run/horcrux-vm-t1.pid"),
            "{a}"
        );
    }

    /// QEMU's implicit default NIC is user-mode networking through the
    /// host's own stack (a guest on a cloud host could read the host's
    /// instance metadata). Every generated command line must disable it,
    /// on every guest architecture, without -nodefaults (which would also
    /// drop QEMU's other default devices).
    #[test]
    fn no_implicit_user_mode_nic() {
        for arch in [
            VmArchitecture::X86_64,
            VmArchitecture::Aarch64,
            VmArchitecture::Riscv64,
        ] {
            let v = vm(arch.clone(), VmDisplay::default());
            let rt = super::super::display::DisplayRuntime::plan(&v.disk_path, &v.display).unwrap();
            let (_, args) = qemu_command(&v, &rt, true, None);
            let nic = args
                .windows(2)
                .filter(|w| w[0] == "-nic" || w[0] == "-net" || w[0] == "-netdev")
                .map(|w| format!("{} {}", w[0], w[1]))
                .collect::<Vec<_>>();
            assert_eq!(nic, vec!["-nic none".to_string()], "{arch:?}: {args:?}");
            assert!(
                !args
                    .iter()
                    .any(|a| a == "-nodefaults" || a.contains("user")),
                "{arch:?}: {args:?}"
            );
        }
    }

    #[test]
    fn e1000e_and_vmxnet3_nics_keep_their_models() {
        use horcrux_common::{NicModel, VmNic};
        let mut v = vm(VmArchitecture::X86_64, VmDisplay::default());
        v.hardware.nets = [NicModel::E1000e, NicModel::Vmxnet3]
            .into_iter()
            .map(|model| VmNic {
                model,
                bridge: "br1".into(),
                attach: Default::default(),
                mac: None,
                vlan: None,
                rate_mbps: None,
                mtu: None,
                queues: None,
                macvtap_multicast: Default::default(),
                pci_slot: None,
                pci_bus: None,
            })
            .collect();
        let rt = super::super::display::DisplayRuntime::plan(&v.disk_path, &v.display).unwrap();
        let (_, args) = qemu_command(&v, &rt, true, None);
        let a = args.join(" ");
        assert!(a.contains("-device e1000e,netdev=net0"), "{a}");
        assert!(a.contains("-device vmxnet3,netdev=net1"), "{a}");
        assert_eq!(
            serde_json::from_str::<NicModel>("\"e1000e\"").unwrap(),
            NicModel::E1000e
        );
    }

    #[test]
    fn pinned_nic_slots_become_bus_and_addr_with_the_proxmox_pci_layout() {
        use horcrux_common::{MachineType, NicModel, VmNic};
        let mk = |slot| VmNic {
            model: NicModel::Virtio,
            bridge: "vmbr0".into(),
            attach: Default::default(),
            mac: Some("02:00:00:00:00:01".into()),
            vlan: None,
            rate_mbps: None,
            mtu: None,
            queues: None,
            macvtap_multicast: Default::default(),
            pci_slot: slot,
            pci_bus: None,
        };
        let line = |arch, machine, nets: Vec<VmNic>| {
            let mut v = vm(arch, VmDisplay::default());
            v.hardware.machine = machine;
            v.hardware.nets = nets;
            let rt = super::super::display::DisplayRuntime::plan(&v.disk_path, &v.display).unwrap();
            qemu_command(&v, &rt, true, None).1.join(" ")
        };
        // i440FX: pci.0 is bus 0; a pinned card brings Proxmox's tree, and an
        // unpinned card next to it gets Proxmox's position for its index
        let a = line(
            VmArchitecture::X86_64,
            MachineType::I440fx,
            vec![mk(Some(0x12)), mk(Some(0x13)), mk(None)],
        );
        assert!(a.contains("-device virtio-net-pci,netdev=net0,id=nic0,mac=02:00:00:00:00:01,bus=pci.0,addr=0x12"), "{a}");
        assert!(
            a.contains("netdev=net1,id=nic1,mac=02:00:00:00:00:01,bus=pci.0,addr=0x13"),
            "{a}"
        );
        assert!(
            a.contains("netdev=net2,id=nic2,mac=02:00:00:00:00:01,bus=pci.0,addr=0x14"),
            "{a}"
        );
        for want in [
            "-device pci-bridge,id=pci.1,chassis_nr=1,bus=pci.0,addr=0x1e",
            "-device pci-bridge,id=pci.2,chassis_nr=2,bus=pci.0,addr=0x1f",
            "-device pci-bridge,id=pci.4,chassis_nr=4,bus=pci.1,addr=0x1c",
        ] {
            assert!(a.contains(want), "{want}: {a}");
        }
        // q35 as Proxmox lays it out: root ports, DMI-to-PCI bridge, the
        // legacy bus is the bridge pci.0 behind it (guest bus 6, not 0)
        let a = line(
            VmArchitecture::X86_64,
            MachineType::Q35,
            vec![mk(Some(0x12))],
        );
        assert!(
            a.contains("nic0,mac=02:00:00:00:00:01,bus=pci.0,addr=0x12"),
            "{a}"
        );
        for want in [
            "-device pcie-root-port,id=ich9-pcie-port-1,x-speed=16,x-width=32,multifunction=on,bus=pcie.0,addr=0x1c.0,port=1,chassis=1",
            "ich9-pcie-port-4,x-speed=16,x-width=32,multifunction=on,bus=pcie.0,addr=0x1c.3,port=4,chassis=4",
            "-device i82801b11-bridge,id=pcidmi,bus=pcie.0,addr=0x1e",
            "-device pci-bridge,id=pci.0,chassis_nr=1,bus=pcidmi,addr=0x1",
            "-device pci-bridge,id=pci.3,chassis_nr=4,bus=pcidmi,addr=0x4",
            "-device pci-bridge,id=pci.4,chassis_nr=4,bus=pci.1,addr=0x1c",
        ] {
            assert!(a.contains(want), "{want}: {a}");
        }
        // the Horcrux layout (nothing pinned) keeps the old command line
        for m in [MachineType::Q35, MachineType::I440fx] {
            let a = line(VmArchitecture::X86_64, m, vec![mk(None), mk(None)]);
            assert!(
                !a.contains("pci-bridge") && !a.contains("pcie-root-port"),
                "{a}"
            );
            assert!(!a.contains("bus=pci"), "{a}");
        }
        // net6 and up: the bridge pci.1
        let mut far = mk(Some(1));
        far.pci_bus = Some(1);
        let a = line(
            VmArchitecture::X86_64,
            MachineType::Q35,
            vec![mk(Some(0x12)), far],
        );
        assert!(
            a.contains("nic1,mac=02:00:00:00:00:01,bus=pci.1,addr=0x01"),
            "{a}"
        );
        // ARM virt: the root bus pcie.0, no Proxmox tree
        let a = line(
            VmArchitecture::Aarch64,
            MachineType::I440fx,
            vec![mk(Some(0x12))],
        );
        assert!(
            a.contains("bus=pcie.0,addr=0x12") && !a.contains("pcidmi"),
            "{a}"
        );
    }

    /// `pci_layout = proxmox-q35` on a router-shaped VM: the same positions
    /// `qm showcmd` prints for it on Proxmox VE (2 virtio NICs, one
    /// virtio-scsi-single disk with an I/O thread, guest agent, a Wi-Fi card
    /// with pcie=1), and the bridges come before every other device.
    #[test]
    fn proxmox_q35_layout_matches_qm_showcmd_positions() {
        use horcrux_common::{MachineType, NicModel, PciLayout, VmDisk, VmHostPci, VmNic};
        let mut v = vm(VmArchitecture::X86_64, VmDisplay::default());
        v.hardware.machine = MachineType::Q35;
        v.hardware.pci_layout = PciLayout::ProxmoxQ35;
        v.hardware.guest_agent = true;
        v.hardware.balloon = true;
        v.hardware.nets = ["CA:23:83:2F:BB:47", "AA:01:99:8B:4C:6F"]
            .iter()
            .map(|m| VmNic {
                model: NicModel::Virtio,
                bridge: "vmbr0".into(),
                attach: Default::default(),
                mac: Some(m.to_string()),
                vlan: None,
                rate_mbps: None,
                mtu: None,
                queues: None,
                macvtap_multicast: Default::default(),
                pci_slot: None,
                pci_bus: None,
            })
            .collect();
        v.hardware.hostpci = vec![VmHostPci {
            device: "0000:ad:00.0".into(),
            pcie: true,
            ..Default::default()
        }];
        v.disks = vec![VmDisk {
            path: "/vm/d0".into(),
            size_gb: 16,
            disk_type: "scsi".into(),
            iothread: true,
            ..Default::default()
        }];
        let rt = super::super::display::DisplayRuntime::plan(&v.disk_path, &v.display).unwrap();
        let args = qemu_command(&v, &rt, true, None).1;
        let a = args.join(" ");
        for want in [
            "-device virtio-net-pci,netdev=net0,id=nic0,mac=CA:23:83:2F:BB:47,bus=pci.0,addr=0x12",
            "-device virtio-net-pci,netdev=net1,id=nic1,mac=AA:01:99:8B:4C:6F,bus=pci.0,addr=0x13",
            "-device virtio-scsi-pci,id=scsihw0,iothread=io0,bus=pci.3,addr=0x01",
            "-device virtio-serial-pci,id=hxserial,bus=pci.0,addr=0x08",
            "-device virtio-balloon-pci,id=balloon0,deflate-on-oom=on,bus=pci.0,addr=0x03",
            "id=hostpci0,bus=ich9-pcie-port-1,addr=0x00",
        ] {
            assert!(a.contains(want), "{want}: {a}");
        }
        let first_bridge = args
            .iter()
            .position(|x| x.starts_with("pcie-root-port"))
            .unwrap();
        let first_card = args
            .iter()
            .position(|x| x.starts_with("virtio-") || x.starts_with("vfio-pci"))
            .unwrap();
        assert!(first_bridge < first_card, "{a}");
        assert!(horcrux_common::pci_layout::check(&v.hardware, &v.all_disks(), true).is_ok());
    }

    /// The PCI part of the command line `pci_layout_names_e2e.sh` boots a
    /// guest with: the router-shaped VM above (2 virtio NICs, one
    /// virtio-scsi-single disk, guest agent) on `proxmox-q35` and
    /// `proxmox-i440fx`. With `HX_PCI_ARGS_DIR` set the `-device` values are
    /// written there (`q35.args`, `i440fx.args`, one per line).
    #[test]
    fn pci_layout_e2e_argv() {
        use horcrux_common::{MachineType, NicModel, PciLayout, VmDisk, VmNic};
        for (name, machine, layout) in [
            ("q35", MachineType::Q35, PciLayout::ProxmoxQ35),
            ("i440fx", MachineType::I440fx, PciLayout::ProxmoxI440fx),
        ] {
            let mut v = vm(VmArchitecture::X86_64, VmDisplay::default());
            v.hardware.machine = machine;
            v.hardware.pci_layout = layout;
            v.hardware.guest_agent = true;
            v.hardware.nets = ["bc:24:11:50:a7:30", "bc:24:11:50:a7:31"]
                .iter()
                .map(|m| VmNic {
                    model: NicModel::Virtio,
                    bridge: "vmbr0".into(),
                    attach: Default::default(),
                    mac: Some(m.to_string()),
                    vlan: None,
                    rate_mbps: None,
                    mtu: None,
                    queues: None,
                    macvtap_multicast: Default::default(),
                    pci_slot: None,
                    pci_bus: None,
                })
                .collect();
            v.disks = vec![VmDisk {
                path: "/vm/d0".into(),
                size_gb: 12,
                disk_type: "scsi".into(),
                ..Default::default()
            }];
            let rt = super::super::display::DisplayRuntime::plan(&v.disk_path, &v.display).unwrap();
            let args = qemu_command(&v, &rt, true, None).1;
            let wanted = |d: &str| {
                [
                    "pcie-root-port,",
                    "i82801b11-bridge,",
                    "pci-bridge,",
                    "virtio-net-pci,",
                    "virtio-scsi-pci,",
                    "scsi-hd,",
                    "virtio-serial-pci,",
                ]
                .iter()
                .any(|p| d.starts_with(p))
            };
            let devs: Vec<&String> = args
                .windows(2)
                .filter(|w| w[0] == "-device" && wanted(&w[1]))
                .map(|w| &w[1])
                .collect();
            assert!(
                devs.iter().any(|d| d.contains("bus=pci.0,addr=0x12")),
                "{devs:?}"
            );
            assert!(
                devs.iter().any(|d| d.contains("bus=pci.3,addr=0x01")),
                "{devs:?}"
            );
            if let Ok(dir) = std::env::var("HX_PCI_ARGS_DIR") {
                let text: String = devs.iter().map(|d| format!("{d}\n")).collect();
                std::fs::write(
                    std::path::Path::new(&dir).join(format!("{name}.args")),
                    text,
                )
                .unwrap();
            }
        }
    }

    #[test]
    fn configured_nics_are_tap_devices_on_their_bridges() {
        use horcrux_common::{NicModel, VmNic};
        let mut v = vm(VmArchitecture::X86_64, VmDisplay::default());
        v.hardware.nets = vec![
            VmNic {
                model: NicModel::Virtio,
                bridge: "vmbr0".into(),
                attach: Default::default(),
                mac: Some("02:00:00:00:00:01".into()),
                vlan: Some(20),
                rate_mbps: None,
                mtu: None,
                queues: None,
                macvtap_multicast: Default::default(),
                pci_slot: None,
                pci_bus: None,
            },
            VmNic {
                model: NicModel::E1000,
                bridge: "br1".into(),
                attach: Default::default(),
                mac: Some("02:00:00:00:00:02".into()),
                vlan: None,
                rate_mbps: None,
                mtu: None,
                queues: None,
                macvtap_multicast: Default::default(),
                pci_slot: None,
                pci_bus: None,
            },
        ];
        let rt = super::super::display::DisplayRuntime::plan(&v.disk_path, &v.display).unwrap();
        let (_, args) = qemu_command(&v, &rt, true, None);
        let a = args.join(" ");
        let (t0, t1) = (tap_name("t1", 0), tap_name("t1", 1));
        assert!(
            a.contains(&format!(
                "-netdev tap,id=net0,ifname={t0},script=no,downscript=no -device virtio-net-pci,netdev=net0,id=nic0,mac=02:00:00:00:00:01"
            )),
            "{a}"
        );
        assert!(
            a.contains(&format!(
                "-netdev tap,id=net1,ifname={t1},script=no,downscript=no -device e1000,netdev=net1,id=nic1,mac=02:00:00:00:00:02"
            )),
            "{a}"
        );
        // A VM with NICs has no "-nic none" and still no user-mode NIC.
        assert!(!a.contains("-nic none") && !a.contains("user"), "{a}");
    }

    /// `host_mtu` is added to the one bridged virtio card that has an
    /// explicit MTU; the argv of every VM without one is byte-for-byte the
    /// old one.
    #[test]
    fn an_explicit_nic_mtu_adds_host_mtu_to_that_card_only() {
        let mut v = vm(VmArchitecture::X86_64, VmDisplay::default());
        let mk = |mac: &str, mtu: Option<u16>| {
            let mut n = nic("br0", None);
            n.mac = Some(mac.into());
            n.model = horcrux_common::NicModel::Virtio;
            n.mtu = mtu;
            n
        };
        v.hardware.nets = vec![mk("02:00:00:00:00:01", None), mk("02:00:00:00:00:02", None)];
        let rt = super::super::display::DisplayRuntime::plan(&v.disk_path, &v.display).unwrap();
        let legacy = qemu_command(&v, &rt, true, None).1;
        assert!(!legacy.join(" ").contains("host_mtu"), "{legacy:?}");
        // The legacy JSON of the NIC (no `mtu` key) reads back as no MTU and writes no key.
        let j = serde_json::to_value(&v.hardware.nets[0]).unwrap();
        assert!(j.get("mtu").is_none(), "{j}");

        v.hardware.nets[1].mtu = Some(1400);
        let a = qemu_command(&v, &rt, true, None).1;
        let diff: Vec<_> = a.iter().zip(&legacy).filter(|(x, y)| x != y).collect();
        assert_eq!(a.len(), legacy.len());
        assert_eq!(diff.len(), 1, "{diff:?}");
        assert_eq!(
            diff[0].0,
            "virtio-net-pci,netdev=net1,id=nic1,mac=02:00:00:00:00:02,host_mtu=1400"
        );
    }

    /// Queues add `queues=N` to that card's netdev and `mq=on,vectors=2N+2` to
    /// its device, for two distinct cards independently; without `queues`
    /// the argv is the old one, and a card that is not bridged virtio never
    /// gets them.
    #[test]
    fn queues_add_mq_and_vectors_to_their_own_card_only() {
        let mut v = vm(VmArchitecture::X86_64, VmDisplay::default());
        let mk = |mac: &str, q: Option<u8>| {
            let mut n = nic("br0", None);
            n.mac = Some(mac.into());
            n.model = horcrux_common::NicModel::Virtio;
            n.queues = q;
            n
        };
        v.hardware.nets = vec![mk("02:00:00:00:00:01", None), mk("02:00:00:00:00:02", None)];
        let rt = super::super::display::DisplayRuntime::plan(&v.disk_path, &v.display).unwrap();
        let legacy = qemu_command(&v, &rt, true, None).1;
        let l = legacy.join(" ");
        assert!(
            !l.contains("queues=") && !l.contains("mq=") && !l.contains("vectors="),
            "{l}"
        );
        let j = serde_json::to_value(&v.hardware.nets[0]).unwrap();
        assert!(j.get("queues").is_none(), "{j}");

        v.hardware.nets[0].queues = Some(2);
        v.hardware.nets[1].queues = Some(4);
        let a = qemu_command(&v, &rt, true, None).1;
        assert_eq!(a.len(), legacy.len());
        let diff: Vec<_> = a
            .iter()
            .zip(&legacy)
            .filter(|(x, y)| x != y)
            .map(|(x, _)| x.as_str())
            .collect();
        assert_eq!(
            diff,
            [
                "tap,id=net0,ifname=TAP0,script=no,downscript=no,queues=2",
                "virtio-net-pci,netdev=net0,id=nic0,mac=02:00:00:00:00:01,mq=on,vectors=6",
                "tap,id=net1,ifname=TAP1,script=no,downscript=no,queues=4",
                "virtio-net-pci,netdev=net1,id=nic1,mac=02:00:00:00:00:02,mq=on,vectors=10",
            ]
            .map(|s| s
                .replace("TAP0", &tap_name(&v.id, 0))
                .replace("TAP1", &tap_name(&v.id, 1)))
            .iter()
            .map(String::as_str)
            .collect::<Vec<_>>()
        );
        // only one card with queues: the other keeps its legacy words
        v.hardware.nets[0].queues = None;
        let b = qemu_command(&v, &rt, true, None).1;
        assert_eq!(b.iter().zip(&legacy).filter(|(x, y)| x != y).count(), 2);
        // a card that is not bridged virtio ignores a stray value (validation refuses it earlier)
        v.hardware.nets[0].queues = Some(2);
        v.hardware.nets[0].model = horcrux_common::NicModel::E1000;
        v.hardware.nets[1].queues = None;
        let c = qemu_command(&v, &rt, true, None).1.join(" ");
        assert!(!c.contains("queues=") && !c.contains("mq=on"), "{c}");
    }

    #[test]
    fn a_nic_mtu_is_checked_against_the_bridge_without_touching_it() {
        let f = FakeNet::new();
        f.add_bridge("vmbr0", Some("0"));
        std::fs::write(f.net().join("vmbr0/mtu"), "1500\n").unwrap();
        f.add_bridge("vmbr1", Some("0")); // no readable mtu
        let mut n = nic("vmbr0", None);
        assert!(f.host.check_nic_mtu(0, &n).is_ok(), "unset is always fine");
        n.mtu = Some(1500);
        assert!(f.host.check_nic_mtu(0, &n).is_ok());
        n.mtu = Some(1400);
        assert!(f.host.check_nic_mtu(0, &n).is_ok());
        std::fs::write(f.net().join("vmbr0/mtu"), "1400\n").unwrap();
        n.mtu = Some(1500);
        let e = f.host.check_nic_mtu(2, &n).unwrap_err();
        assert!(
            e.contains("net2") && e.contains("1500") && e.contains("1400"),
            "{e}"
        );
        n.bridge = "vmbr1".into();
        assert!(f
            .host
            .check_nic_mtu(0, &n)
            .unwrap_err()
            .contains("can't read"));
        n.bridge = "nope".into();
        assert!(f.host.check_nic_mtu(0, &n).is_err());
        assert_eq!(f.host.link_mtu("../x"), None);
        assert!(f.calls().is_empty(), "read-only: {:?}", f.calls());
    }

    #[test]
    fn tap_names_fit_linux_interface_names_and_are_stable() {
        let t = tap_name("vm-1792357611", 7);
        assert!(t.len() <= 15 && horcrux_common::valid_ifname(&t), "{t}");
        assert_eq!(t, tap_name("vm-1792357611", 7));
        assert_ne!(tap_name("vm-1", 0), tap_name("vm-2", 0));
        assert_ne!(tap_name("vm-1", 0), tap_name("vm-1", 1));
    }

    #[test]
    fn cdrom_and_boot_order() {
        use horcrux_common::BootDevice;
        let mut v = vm(VmArchitecture::X86_64, VmDisplay::default());
        let rt = super::super::display::DisplayRuntime::plan(&v.disk_path, &v.display).unwrap();
        // Empty drive, default order disk then CD-ROM.
        let a = qemu_command(&v, &rt, true, None).1.join(" ");
        assert!(
            a.contains(
                "-drive if=none,id=cd0,media=cdrom,readonly=on -device ide-cd,drive=cd0,id=cdrom0"
            ),
            "{a}"
        );
        assert!(a.contains("-boot order=cd"), "{a}");
        v.hardware.cdrom = Some("/isos/a,b.iso".into());
        v.hardware.boot = vec![BootDevice::Cdrom, BootDevice::Disk, BootDevice::Net];
        let a = qemu_command(&v, &rt, true, None).1.join(" ");
        // Commas in a path are escaped for QEMU's option parser.
        assert!(a.contains("format=raw,file=/isos/a,,b.iso"), "{a}");
        assert!(a.contains("-boot order=dcn"), "{a}");
        // ARM virt has no IDE: the CD-ROM sits on virtio-SCSI, no -boot.
        let mut v = vm(VmArchitecture::Aarch64, VmDisplay::default());
        v.hardware.cdrom = Some("/isos/x.iso".into());
        let a = qemu_command(&v, &rt, true, None).1.join(" ");
        assert!(
            a.contains("-device virtio-scsi-pci,id=cdscsi -device scsi-cd,bus=cdscsi.0,drive=cd0,id=cdrom0"),
            "{a}"
        );
        assert!(!a.contains("-boot"), "{a}");
    }

    #[test]
    fn extra_cdroms_and_the_answer_disc_get_their_own_drives() {
        let t = tempfile::tempdir().unwrap();
        let mut v = vm(VmArchitecture::X86_64, VmDisplay::default());
        v.disk_path = t.path().join("g1.qcow2");
        v.hardware.machine = horcrux_common::MachineType::Q35;
        v.hardware.cdrom = Some("/isos/win11.iso".into());
        v.hardware.extra_cdroms = vec!["/isos/virtio,win.iso".into()];
        let rt = super::super::display::DisplayRuntime::plan(&v.disk_path, &v.display).unwrap();
        let a = qemu_command(&v, &rt, true, None).1.join(" ");
        // q35: the legacy disk is on ide.0, the CD-ROM is placed on ide.5
        assert!(
            a.contains("-drive if=none,id=cdx1,media=cdrom,readonly=on,format=raw,file=/isos/virtio,,win.iso -device ide-cd,bus=ide.1,drive=cdx1,id=devcdx1"),
            "{a}"
        );
        assert!(!a.contains("cdunattend"), "{a}");
        // the generated answer disc is attached while it exists
        let iso = super::unattend_iso(&v.disk_path);
        assert_eq!(iso, t.path().join("g1.unattend.iso"));
        std::fs::write(&iso, b"x").unwrap();
        let a = qemu_command(&v, &rt, true, None).1.join(" ");
        assert!(
            a.contains(&format!(
                "id=cdunattend,media=cdrom,readonly=on,format=raw,file={} -device ide-cd,bus=ide.2,",
                iso.display()
            )),
            "{a}"
        );
        // a virtio system disk leaves ide.0 free
        v.disks = vec![disk("/vms/g1.qcow2", "virtio")];
        let a = qemu_command(&v, &rt, true, None).1.join(" ");
        assert!(a.contains("ide-cd,bus=ide.0,drive=cdx1"), "{a}");
        assert!(a.contains("ide-cd,bus=ide.1,drive=cdunattend"), "{a}");
        // i440FX: what the legacy disk (ide.0 unit 0) and the CD-ROM
        // (ide.1 unit 0) leave free
        v.disks = vec![];
        v.hardware.machine = horcrux_common::MachineType::I440fx;
        let a = qemu_command(&v, &rt, true, None).1.join(" ");
        assert!(a.contains("ide-cd,bus=ide.0,unit=1,drive=cdx1"), "{a}");
        assert!(
            a.contains("ide-cd,bus=ide.1,unit=1,drive=cdunattend"),
            "{a}"
        );
        // ARM: no extra IDE drives
        let mut v = vm(VmArchitecture::Aarch64, VmDisplay::default());
        v.hardware.extra_cdroms = vec!["/isos/x.iso".into()];
        let a = qemu_command(&v, &rt, true, None).1.join(" ");
        assert!(!a.contains("cdx1"), "{a}");
    }

    /// More drives than free AHCI ports: the ports run ide.0-ide.4 on q35
    /// (ide.5 is the CD-ROM's), the rest fall back to ide.0.
    #[test]
    fn q35_extra_cdroms_use_ports_up_to_ide4_then_fall_back() {
        let mut v = vm(VmArchitecture::X86_64, VmDisplay::default());
        v.hardware.machine = horcrux_common::MachineType::Q35;
        v.disks = vec![disk("/vms/t1.qcow2", "virtio")];
        v.hardware.extra_cdroms = (1..=6).map(|i| format!("/isos/{i}.iso")).collect();
        let rt = super::super::display::DisplayRuntime::plan(&v.disk_path, &v.display).unwrap();
        let a = qemu_command(&v, &rt, true, None).1.join(" ");
        for (n, port) in [(1, 0), (2, 1), (3, 2), (4, 3), (5, 4)] {
            assert!(
                a.contains(&format!("ide-cd,bus=ide.{port},drive=cdx{n},")),
                "cdx{n} on ide.{port}: {a}"
            );
        }
        assert!(a.contains("ide-cd,bus=ide.0,drive=cdx6,"), "{a}");
    }

    /// i440FX with two legacy disks (ide.0 units 0 and 1): the only port
    /// left is ide.1 unit 1.
    #[test]
    fn i440fx_extra_cdrom_takes_the_port_the_legacy_disks_leave() {
        let mut v = vm(VmArchitecture::X86_64, VmDisplay::default());
        v.hardware.machine = horcrux_common::MachineType::I440fx;
        v.disks = vec![
            disk("/vms/t1.qcow2", "default"),
            disk("/vms/t1b.qcow2", "default"),
        ];
        v.hardware.extra_cdroms = vec!["/isos/a.iso".into(), "/isos/b.iso".into()];
        let rt = super::super::display::DisplayRuntime::plan(&v.disk_path, &v.display).unwrap();
        let a = qemu_command(&v, &rt, true, None).1.join(" ");
        assert!(a.contains("ide-cd,bus=ide.1,unit=1,drive=cdx1,"), "{a}");
        // no port left for the second: QEMU's own error will name it
        assert!(a.contains("ide-cd,bus=ide.0,drive=cdx2,"), "{a}");
    }

    #[tokio::test]
    async fn dbus_display_needs_video_setting_and_module_and_probes_last() {
        use horcrux_common::VideoDevice;
        use std::cell::Cell;
        for (video, enabled, module, want, probed) in [
            (VideoDevice::Qxl, true, true, true, true),
            (VideoDevice::Qxl, true, false, false, true),
            (VideoDevice::Qxl, false, true, false, false),
            (VideoDevice::None, true, true, false, false),
            (VideoDevice::None, false, true, false, false),
            (VideoDevice::Qxl, false, false, false, false),
        ] {
            let called = Cell::new(false);
            let got = dbus_display_wanted(&video, enabled, || async {
                called.set(true);
                module
            })
            .await;
            assert_eq!(got, want, "{video:?} enabled={enabled} module={module}");
            assert_eq!(called.get(), probed, "{video:?} enabled={enabled}");
        }
    }

    #[test]
    fn guest_tools_iso_only_when_set_and_present() {
        let dir = tempfile::tempdir().unwrap();
        let iso = dir.path().join("tools.iso");
        assert_eq!(guest_tools_iso_if_present(""), None);
        assert_eq!(guest_tools_iso_if_present(&iso.to_string_lossy()), None);
        std::fs::write(&iso, b"x").unwrap();
        assert_eq!(
            guest_tools_iso_if_present(&iso.to_string_lossy()),
            Some(iso)
        );
        // a directory is not an ISO
        assert_eq!(
            guest_tools_iso_if_present(&dir.path().to_string_lossy()),
            None
        );
    }

    #[test]
    fn tpm_state_is_checked_except_for_an_incoming_migration() {
        assert!(tpm_state_check_needed(false));
        assert!(!tpm_state_check_needed(true));
    }

    /// The generated command gives QEMU a log file and turns on guest-error
    /// logging, so a daemonized QEMU that dies after the fork leaves a reason
    /// behind (a bare `-daemonize` closes stdout/stderr and loses it).
    #[test]
    fn command_captures_qemu_log_and_guest_errors() {
        let v = vm(VmArchitecture::X86_64, VmDisplay::default());
        let rt = super::super::display::DisplayRuntime::plan(&v.disk_path, &v.display).unwrap();
        let a = qemu_command(&v, &rt, true, None).1.join(" ");
        assert!(
            a.contains("-D /var/run/horcrux-vm-t1.qemu.log -d guest_errors"),
            "{a}"
        );
        // Still daemonized last, so stop/status find the pid.
        assert!(
            a.ends_with("-daemonize -pidfile /var/run/horcrux-vm-t1.pid"),
            "{a}"
        );
    }

    /// A passthrough VM that exits inside the start grace produces an error
    /// that names the device and tells the operator the escape hatch, instead
    /// of a silent "stored Running but Stopped".
    #[test]
    fn passthrough_early_exit_names_device_and_escape_hatch() {
        let mut v = vm(VmArchitecture::X86_64, VmDisplay::default());
        v.id = "router".into();
        v.hardware.hostpci = vec![horcrux_common::VmHostPci {
            device: "0000:ad:00.0".into(),
            managed: true,
            ..Default::default()
        }];
        let exit = super::super::exitlog::from_log(
            "qemu-system-x86_64: vfio_container_dma_map(0x1, 0x384000000000, 0x8000000, 0x2) = -22 (Invalid argument)\n\
             qemu: hardware error: vfio: DMA mapping failed, unable to continue\nCPU #0:\nRAX=0\n",
            "/run/r.qemu.log",
            true,
            true,
        );
        let e = passthrough_early_exit_error(&v, exit.as_ref()).to_string();
        assert!(e.contains("0000:ad:00.0"), "{e}");
        assert!(e.contains("vfio: DMA mapping failed"), "{e}");
        assert!(!e.contains("RAX="), "no register dump in the message: {e}");
        let e = passthrough_early_exit_error(&v, None).to_string();
        assert!(e.contains("no error message"), "{e}");
        assert!(e.contains("horcrux vm set router --remove-hostpci"), "{e}");
        assert!(e.contains("/api/vms/router/config"), "{e}");
    }

    #[tokio::test]
    async fn start_vm_launch_reports_a_missing_passthrough_device() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = QemuManager::new();
        let mut v = temp_vm(dir.path(), "launch");
        v.hardware.hostpci = vec![horcrux_common::VmHostPci {
            device: "0000:ff:1f.7".into(),
            primary_gpu: false,
            ..Default::default()
        }];
        let rt = super::super::display::DisplayRuntime::plan(&v.disk_path, &v.display).unwrap();
        let err = mgr
            .start_vm_launch(&v, rt, false, &Default::default())
            .await
            .unwrap_err();
        assert!(
            matches!(&err, horcrux_common::Error::Validation(m) if m.contains("0000:ff:1f.7")),
            "{err}"
        );
    }

    fn disk(path: &str, bus: &str) -> horcrux_common::VmDisk {
        horcrux_common::VmDisk {
            path: path.into(),
            size_gb: 1,
            disk_type: bus.into(),
            ..Default::default()
        }
    }

    /// A VM recorded before buses existed keeps its exact old drive (QEMU's
    /// default interface) plus a stable id, and SeaBIOS boot letters.
    #[test]
    fn legacy_disks_keep_their_old_drive_and_boot_letters() {
        let mut v = vm(VmArchitecture::X86_64, VmDisplay::default());
        v.disks = vec![disk("/vms/t1.qcow2", "default")];
        let rt = super::super::display::DisplayRuntime::plan(&v.disk_path, &v.display).unwrap();
        let a = qemu_command(&v, &rt, true, None).1.join(" ");
        assert!(
            a.contains("-drive file=/vms/t1.qcow2,format=qcow2,id=drive-disk0 "),
            "{a}"
        );
        assert!(
            a.contains("-boot order=cd") && !a.contains("bootindex"),
            "{a}"
        );
    }

    #[test]
    fn every_disk_gets_its_bus_options_and_boot_index() {
        use horcrux_common::BootDevice;
        let mut v = vm(VmArchitecture::X86_64, VmDisplay::default());
        let mut d1 = disk("/vms/t1-disk1.qcow2", "scsi");
        d1.ssd = true;
        d1.discard = true;
        d1.iothread = true;
        d1.cache = "none".into();
        let d2 = disk("/vms/data.raw", "sata");
        let d3 = disk("/vms/t1-disk3.qcow2", "ide");
        v.disks = vec![disk("/vms/t1.qcow2", "virtio"), d1, d2, d3];
        v.hardware.boot = vec![BootDevice::Cdrom, BootDevice::Disk];
        let rt = super::super::display::DisplayRuntime::plan(&v.disk_path, &v.display).unwrap();
        let a = qemu_command(&v, &rt, true, None).1.join(" ");
        for want in [
            "-drive if=none,id=drive-disk0,file=/vms/t1.qcow2,format=qcow2 -device virtio-blk-pci,drive=drive-disk0,id=disk0,bootindex=2",
            "-drive if=none,id=drive-disk1,file=/vms/t1-disk1.qcow2,format=qcow2,cache=none,discard=unmap -object iothread,id=io1 -device virtio-scsi-pci,id=scsihw1,iothread=io1 -device scsi-hd,bus=scsihw1.0,drive=drive-disk1,id=disk1,rotation_rate=1,bootindex=3",
            "-drive if=none,id=drive-disk2,file=/vms/data.raw,format=raw -device ahci,id=ahci0 -device ide-hd,bus=ahci0.0,drive=drive-disk2,id=disk2,bootindex=4",
            "-device ide-hd,drive=drive-disk3,id=disk3,bootindex=5",
            "-device ide-cd,drive=cd0,id=cdrom0,bootindex=1",
        ] {
            assert!(a.contains(want), "missing {want}\nin {a}");
        }
        assert!(!a.contains("-boot "), "bootindex replaces -boot order: {a}");
    }

    #[test]
    fn host_pci_and_mediated_devices_become_vfio_pci_devices() {
        use horcrux_common::VmHostPci;
        let mut v = vm(VmArchitecture::X86_64, VmDisplay::default());
        let rt = super::super::display::DisplayRuntime::plan(&v.disk_path, &v.display).unwrap();
        assert!(!qemu_command(&v, &rt, true, None)
            .1
            .join(" ")
            .contains("vfio-pci"));
        v.hardware.hostpci = vec![
            VmHostPci {
                device: "01:00.0".into(),
                primary_gpu: true,
                ..Default::default()
            },
            VmHostPci {
                device: "6b1f3a6e-5d0b-4b5f-9f61-0123456789ab".into(),
                primary_gpu: false,
                ..Default::default()
            },
        ];
        let a = qemu_command(&v, &rt, true, None).1.join(" ");
        assert!(
            a.contains("-device vfio-pci,host=0000:01:00.0,id=hostpci0,x-vga=on"),
            "{a}"
        );
        assert!(
            a.contains("-device vfio-pci,sysfsdev=/sys/bus/mdev/devices/6b1f3a6e-5d0b-4b5f-9f61-0123456789ab,id=hostpci1"),
            "{a}"
        );
    }

    #[test]
    fn vfio_vm_guest_width_is_capped_on_the_cpu_argument() {
        // A host whose IOMMU maps fewer address bits than the CPU has: the
        // start sets the width in the runtime and -cpu carries it, so OVMF
        // keeps every RAM BAR (e.g. the console frame ring) mappable.
        let mut v = vm(VmArchitecture::X86_64, VmDisplay::default());
        v.hardware.cpu_type = Some("host".into());
        v.hardware.hostpci = vec![horcrux_common::VmHostPci {
            device: "0000:ad:00.0".into(),
            managed: true,
            ..Default::default()
        }];
        let mut rt = super::super::display::DisplayRuntime::plan(&v.disk_path, &v.display).unwrap();
        let a = qemu_command(&v, &rt, true, None).1.join(" ");
        assert!(
            a.contains("-cpu host "),
            "no width without a host answer: {a}"
        );
        rt.guest_phys_bits = Some(41);
        let a = qemu_command(&v, &rt, true, None).1.join(" ");
        assert!(a.contains("-cpu host,host-phys-bits-limit=41 "), "{a}");
        // QEMU's default model gets an explicit one with phys-bits.
        v.hardware.cpu_type = None;
        let a = qemu_command(&v, &rt, true, None).1.join(" ");
        assert!(a.contains("-cpu qemu64,phys-bits=41 "), "{a}");
    }

    #[test]
    fn legacy_vm_reports_its_one_disk_with_size_and_path() {
        let mut v = vm(VmArchitecture::X86_64, VmDisplay::default());
        v.disk_size = 20;
        let d = v.all_disks();
        assert_eq!(d.len(), 1);
        assert_eq!(
            (d[0].path.as_str(), d[0].size_gb, d[0].disk_type.as_str()),
            ("/vms/t1.qcow2", 20, "default")
        );
        assert_eq!(v.to_config().disks, d);
        // With a disk list, disk0's path is always the VM's disk_path.
        v.disks = vec![
            disk("/elsewhere.qcow2", "virtio"),
            disk("/vms/b.raw", "sata"),
        ];
        let d = v.all_disks();
        assert_eq!(
            d.iter().map(|d| d.path.as_str()).collect::<Vec<_>>(),
            ["/vms/t1.qcow2", "/vms/b.raw"]
        );
    }

    #[test]
    fn smp_topology_only_when_the_sockets_divide_the_cpus() {
        let smp = |cpus: u32, sockets: Option<u32>| {
            let mut v = vm(VmArchitecture::X86_64, VmDisplay::default());
            v.cpus = cpus;
            v.hardware.sockets = sockets;
            let rt = super::super::display::DisplayRuntime::plan(&v.disk_path, &v.display).unwrap();
            let a = qemu_command(&v, &rt, true, None).1;
            a[a.iter().position(|x| x == "-smp").unwrap() + 1].clone()
        };
        assert_eq!(smp(4, None), "4");
        assert_eq!(smp(4, Some(1)), "4", "one socket: plain -smp");
        assert_eq!(smp(3, Some(2)), "3", "3 CPUs can't split over 2 sockets");
        assert_eq!(smp(6, Some(3)), "6,sockets=3,cores=2,threads=1");
        assert_eq!(smp(2, Some(2)), "2,sockets=2,cores=1,threads=1");
    }

    #[test]
    fn network_boot_gets_bootindexes_in_the_configured_order() {
        use horcrux_common::BootDevice;
        let mut v = vm(VmArchitecture::X86_64, VmDisplay::default());
        v.disks = vec![disk("/vms/t1.qcow2", "virtio")];
        v.hardware.nets = vec![nic("vmbr0", None), nic("vmbr1", None)];
        v.hardware.boot = vec![BootDevice::Net, BootDevice::Disk];
        let rt = super::super::display::DisplayRuntime::plan(&v.disk_path, &v.display).unwrap();
        let a = qemu_command(&v, &rt, true, None).1.join(" ");
        for want in [
            "id=nic0,bootindex=1",
            "id=nic1,bootindex=2",
            "virtio-blk-pci,drive=drive-disk0,id=disk0,bootindex=3",
        ] {
            assert!(a.contains(want), "missing {want}\nin {a}");
        }
        assert!(
            !a.contains("cdrom0,bootindex"),
            "CD-ROM not in the order: {a}"
        );
        // Without Net in the boot order the NICs get no bootindex.
        v.hardware.boot = vec![BootDevice::Disk];
        let a = qemu_command(&v, &rt, true, None).1.join(" ");
        assert!(
            !a.contains("id=nic0,bootindex") && !a.contains("id=nic1,bootindex"),
            "{a}"
        );
        assert!(a.contains("id=disk0,bootindex=1"), "{a}");
    }

    #[test]
    fn sata_disks_share_one_ahci_controller_on_consecutive_ports() {
        let mut v = vm(VmArchitecture::X86_64, VmDisplay::default());
        v.disks = vec![
            disk("/vms/t1.qcow2", "sata"),
            disk("/vms/t1-disk1.qcow2", "virtio"),
            disk("/vms/t1-disk2.qcow2", "sata"),
            disk("/vms/t1-disk3.qcow2", "sata"),
        ];
        let rt = super::super::display::DisplayRuntime::plan(&v.disk_path, &v.display).unwrap();
        let a = qemu_command(&v, &rt, true, None).1.join(" ");
        assert_eq!(a.matches("ahci,id=ahci0").count(), 1, "{a}");
        for want in [
            "ide-hd,bus=ahci0.0,drive=drive-disk0,id=disk0",
            "ide-hd,bus=ahci0.1,drive=drive-disk2,id=disk2",
            "ide-hd,bus=ahci0.2,drive=drive-disk3,id=disk3",
        ] {
            assert!(a.contains(want), "missing {want}\nin {a}");
        }
    }

    #[test]
    fn cpu_flags_follow_the_model() {
        let mut v = vm(VmArchitecture::X86_64, VmDisplay::default());
        v.hardware.cpu_type = Some("Westmere".into());
        v.hardware.cpu_flags = vec![
            "+aes".into(),
            "-pcid".into(),
            "kvm=off".into(),
            "x,y".into(),
        ];
        let rt = super::super::display::DisplayRuntime::plan(&v.disk_path, &v.display).unwrap();
        let a = qemu_command(&v, &rt, true, None).1.join(" ");
        // an invalid flag (it could add a QEMU option) is never emitted
        assert!(a.contains("-cpu Westmere,+aes,-pcid,kvm=off -m"), "{a}");
        // no model, no flags: QEMU's default
        v.hardware.cpu_type = None;
        let a = qemu_command(&v, &rt, true, None).1.join(" ");
        assert!(!a.contains("-cpu"), "{a}");
    }

    #[test]
    fn cpu_type_topology_q35_ovmf_and_tpm() {
        use horcrux_common::{Firmware, MachineType};
        let mut v = vm(VmArchitecture::X86_64, VmDisplay::default());
        v.cpus = 4;
        v.hardware.cpu_type = Some("x86-64-v2-AES".into());
        v.hardware.sockets = Some(2);
        v.hardware.machine = MachineType::Q35;
        v.hardware.firmware = Firmware::Ovmf;
        v.hardware.tpm = true;
        let rt = super::super::display::DisplayRuntime::plan(&v.disk_path, &v.display).unwrap();
        let ovmf = crate::vm::firmware::Ovmf {
            code: "/usr/share/OVMF/OVMF_CODE_4M.fd".into(),
            vars_template: "/usr/share/OVMF/OVMF_VARS_4M.fd".into(),
        };
        let a = qemu_command(&v, &rt, true, Some(&ovmf)).1.join(" ");
        for want in [
            &format!("-machine q35,accel={} -cpu x86-64-v2-AES -m 256 -smp 4,sockets=2,cores=2,threads=1", x86_accel()),
            "-drive if=pflash,unit=0,format=raw,readonly=on,file=/usr/share/OVMF/OVMF_CODE_4M.fd",
            "-drive if=pflash,unit=1,id=drive-efivars,format=qcow2,file=/vms/t1.efivars.qcow2",
            "-chardev socket,id=chrtpm,path=/vms/t1.tpm.sock -tpmdev emulator,id=tpm0,chardev=chrtpm -device tpm-tis,tpmdev=tpm0",
        ] {
            assert!(a.contains(want), "missing {want}\nin {a}");
        }
        // The model is the VM's own: CRB where the source had CRB.
        let mut c = v.clone();
        c.hardware.tpm_model = Some(horcrux_common::TpmModel::Crb);
        let a = qemu_command(&c, &rt, true, Some(&ovmf)).1.join(" ");
        assert!(a.contains("-device tpm-crb,tpmdev=tpm0"), "{a}");
        assert!(!a.contains("tpm-tis"), "{a}");
        // Defaults: i440FX stays QEMU's plain default machine, no -cpu on
        // x86, plain -smp, no firmware/TPM arguments.
        let v = vm(VmArchitecture::X86_64, VmDisplay::default());
        let a = qemu_command(&v, &rt, true, Some(&ovmf)).1.join(" ");
        assert!(
            a.starts_with(&format!("-machine accel={} -m 256 -smp 2 ", x86_accel())),
            "{a}"
        );
        assert!(
            !a.contains("pflash") && !a.contains("tpm") && !a.contains("-cpu"),
            "{a}"
        );
    }

    #[test]
    fn disk_sets_refuse_shared_files_and_full_buses() {
        let ok = vec![disk("/a", "virtio"), disk("/b", "sata")];
        assert!(validate_disk_set(&ok).is_ok());
        let dup = vec![disk("/a", "virtio"), disk("/a", "scsi")];
        assert!(validate_disk_set(&dup).unwrap_err().contains("already"));
        let sata: Vec<_> = (0..7).map(|i| disk(&format!("/s{i}"), "sata")).collect();
        assert!(validate_disk_set(&sata).is_err());
        let ide: Vec<_> = (0..4).map(|i| disk(&format!("/i{i}"), "ide")).collect();
        assert!(validate_disk_set(&ide).unwrap_err().contains("IDE"));
        // Exactly full buses are fine: 6 SATA ports, 3 IDE units (one of
        // them may be the legacy default-bus disk) next to the CD-ROM.
        let sata6: Vec<_> = (0..6).map(|i| disk(&format!("/s{i}"), "sata")).collect();
        assert_eq!(validate_disk_set(&sata6), Ok(()));
        let ide3 = vec![
            disk("/i0", "default"),
            disk("/i1", "ide"),
            disk("/i2", "ide"),
        ];
        assert_eq!(validate_disk_set(&ide3), Ok(()));
        let ide4 = [ide3.clone(), vec![disk("/i3", "default")]].concat();
        assert!(validate_disk_set(&ide4)
            .unwrap_err()
            .contains("4 IDE disks"));
    }

    #[tokio::test]
    async fn disk_image_of_an_exact_byte_size() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("mirror.qcow2");
        let bytes = 3 * 1024 * 1024 + 64 * 1024;
        QemuManager::create_disk_image_bytes(&p, bytes)
            .await
            .unwrap();
        assert_eq!(QemuManager::virtual_size(&p).await.unwrap(), bytes);
        let err = QemuManager::virtual_size(&dir.path().join("absent.qcow2"))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("absent.qcow2"), "{err}");
        // qemu-img's failure is reported, naming the image.
        let bad = dir.path().join("no/such/dir/x.qcow2");
        let err = QemuManager::create_disk_image_bytes(&bad, bytes)
            .await
            .unwrap_err();
        assert!(
            matches!(&err, horcrux_common::Error::System(m) if m.contains(&*bad.to_string_lossy())),
            "{err}"
        );
        assert!(!bad.exists());
    }

    #[test]
    fn planned_disks_get_server_chosen_paths() {
        let m = QemuManager::with_storage_path("/srv/vms".into());
        let mut cfg = vm(VmArchitecture::X86_64, VmDisplay::default()).to_config();
        cfg.id = "vm-9".into();
        cfg.disk_size = 12;
        cfg.disks = vec![];
        let d = m.planned_disks(&cfg).unwrap();
        assert_eq!(d.len(), 1);
        assert_eq!(
            (d[0].path.as_str(), d[0].size_gb, d[0].disk_type.as_str()),
            ("/srv/vms/vm-9.qcow2", 12, "virtio")
        );
        let mut extra = disk("/etc/passwd", "scsi");
        extra.size_gb = 4;
        cfg.disks = vec![disk("", "sata"), extra];
        cfg.disks[0].size_gb = 0;
        let d = m.planned_disks(&cfg).unwrap();
        assert_eq!(d[0].path, "/srv/vms/vm-9.qcow2");
        assert_eq!(d[0].size_gb, 12, "size 0 on disk0 = disk_size");
        assert_eq!(
            d[1].path, "/srv/vms/vm-9-disk1.qcow2",
            "request paths are ignored"
        );
        cfg.disks[1].size_gb = 0;
        assert!(m.planned_disks(&cfg).is_err());
        // Up to MAX_VM_DISKS disks; one more is refused.
        let max = horcrux_common::MAX_VM_DISKS;
        cfg.disks = (0..max).map(|_| disk("", "virtio")).collect();
        assert_eq!(m.planned_disks(&cfg).unwrap().len(), max);
        cfg.disks.push(disk("", "virtio"));
        let err = m.planned_disks(&cfg).unwrap_err();
        assert!(
            err.to_string().contains(&format!("at most {max} disks")),
            "{err}"
        );
    }

    #[test]
    fn planned_disks_on_a_storage_pool_keep_the_pool_directory() {
        let m = QemuManager::with_storage_path("/srv/vms".into());
        let mut cfg = vm(VmArchitecture::X86_64, VmDisplay::default()).to_config();
        cfg.id = "vm-7".into();
        cfg.disk_size = 4;
        let mut d0 = disk("/pools/fast/whatever.qcow2", "virtio");
        d0.storage = Some("fast".into());
        let mut d1 = disk("/etc/passwd", "virtio");
        d1.size_gb = 2;
        let mut d2 = disk("/pools/slow/x", "scsi");
        d2.size_gb = 3;
        d2.storage = Some("slow".into());
        cfg.disks = vec![d0, d1, d2];
        let d = m.planned_disks(&cfg).unwrap();
        assert_eq!(d[0].path, "/pools/fast/vm-7.qcow2");
        assert_eq!(d[0].storage.as_deref(), Some("fast"));
        assert_eq!(
            d[1].path, "/srv/vms/vm-7-disk1.qcow2",
            "no pool: default dir"
        );
        assert_eq!(d[2].path, "/pools/slow/vm-7-disk2.qcow2");
        // Unresolved or escaping pool directories are refused.
        for bad in ["", "relative/x", "/pools/../etc/x"] {
            cfg.disks[2].path = bad.into();
            assert!(m.planned_disks(&cfg).is_err(), "{bad:?}");
        }
    }

    /// create_vm never truncates a volume a storage pool already holds under
    /// the planned name (and removes the disks it made before it), while a
    /// leftover image in the VM storage directory - which only Horcrux
    /// writes - is replaced by a fresh one. Needs qemu-img (CI has it).
    #[tokio::test]
    async fn create_vm_keeps_pool_volumes_and_replaces_stale_default_disks() {
        let vms = tempfile::tempdir().unwrap();
        let pool = tempfile::tempdir().unwrap();
        let m = QemuManager::with_storage_path(vms.path().to_path_buf());
        let mut cfg = vm(VmArchitecture::X86_64, VmDisplay::default()).to_config();
        cfg.id = "vm-5".into();
        cfg.disk_size = 1;
        let default_disk = vms.path().join("vm-5.qcow2");

        // The pool already has vm-5-disk1.qcow2: refused, left untouched,
        // and disk0 (already created in the VM directory) is rolled back.
        let taken = pool.path().join("vm-5-disk1.qcow2");
        std::fs::write(&taken, b"someone else's volume").unwrap();
        let mut on_pool = disk(&pool.path().join("x.qcow2").to_string_lossy(), "virtio");
        on_pool.storage = Some("fast".into());
        cfg.disks = vec![disk("", "virtio"), on_pool];
        match m.create_vm(&cfg).await {
            Err(horcrux_common::Error::AlreadyExists(msg)) => {
                assert!(msg.contains("storage pool fast"), "{msg}")
            }
            other => panic!("an existing pool volume must be refused, got {other:?}"),
        }
        assert_eq!(std::fs::read(&taken).unwrap(), b"someone else's volume");
        assert!(!default_disk.exists(), "disk0 must be rolled back");

        // A stale image in the VM directory is not a reason to refuse.
        std::fs::write(&default_disk, b"stale").unwrap();
        cfg.disks = Vec::new();
        let made = m
            .create_vm(&cfg)
            .await
            .expect("a stale default-directory image is recreated (needs qemu-img)");
        assert_eq!(made.disk_path, default_disk);
        assert_eq!(
            QemuManager::virtual_size(&default_disk).await.unwrap(),
            1 << 30
        );
    }

    #[test]
    fn incoming_start_waits_paused_for_the_state() {
        let v = vm(VmArchitecture::X86_64, VmDisplay::default());
        let rt = super::super::display::DisplayRuntime::plan(&v.disk_path, &v.display).unwrap();
        let (_, args) = qemu_command(&v, &rt, true, None);
        let args = with_incoming(args);
        assert!(args
            .join(" ")
            .ends_with("-S -incoming defer -daemonize -pidfile /var/run/horcrux-vm-t1.pid"));
    }

    #[test]
    fn bios_args_only_for_aarch64_with_an_image() {
        let d = tempfile::tempdir().unwrap();
        let fw = d.path().join("fw.fd");
        std::fs::write(&fw, b"fw").unwrap();
        let fw = fw.to_str().unwrap();
        assert_eq!(
            bios_args(&VmArchitecture::Aarch64, &[fw]),
            vec!["-bios".to_string(), fw.to_string()]
        );
        assert!(bios_args(&VmArchitecture::X86_64, &[fw]).is_empty());
        assert!(bios_args(&VmArchitecture::Riscv64, &[fw]).is_empty());
        assert!(bios_args(&VmArchitecture::Aarch64, &["/nonexistent/x.fd"]).is_empty());
    }

    #[test]
    fn aarch64_firmware_is_the_first_image_found() {
        let d = tempfile::tempdir().unwrap();
        let a = d.path().join("a.fd");
        let b = d.path().join("b.fd");
        std::fs::write(&b, b"fw").unwrap();
        let (a, b) = (a.to_str().unwrap(), b.to_str().unwrap());
        assert_eq!(aarch64_firmware(&[a, b]), Some(b.to_string()));
        std::fs::write(a, b"fw").unwrap();
        assert_eq!(aarch64_firmware(&[a, b]), Some(a.to_string()));
        assert_eq!(aarch64_firmware(&["/nonexistent/x.fd"]), None);
    }

    #[test]
    fn foreign_arch_uses_tcg_and_its_machine() {
        let (guest, binary) = if cfg!(target_arch = "aarch64") {
            (VmArchitecture::Riscv64, "qemu-system-riscv64")
        } else {
            (VmArchitecture::Aarch64, "qemu-system-aarch64")
        };
        let v = vm(guest, VmDisplay::default());
        let rt = super::super::display::DisplayRuntime::plan(&v.disk_path, &v.display).unwrap();
        let (bin, args) = qemu_command(&v, &rt, true, None);
        assert_eq!(bin, binary);
        assert!(args
            .join(" ")
            .starts_with("-machine virt,accel=tcg -cpu max"));
    }

    // Host-side helpers and lifecycle guards: each test below targets
    // surviving mutants of the vm-runtime cargo-mutants group.

    fn temp_vm(dir: &std::path::Path, id: &str) -> QemuVm {
        let mut v = vm(VmArchitecture::X86_64, VmDisplay::default());
        v.id = format!("hxtest-{id}-{}", std::process::id());
        v.name = v.id.clone();
        v.disk_path = dir.join(format!("{id}.qcow2"));
        v
    }

    #[test]
    fn passthrough_grace_only_for_a_normal_start_with_hostpci() {
        let dev = vec![horcrux_common::VmHostPci::default()];
        assert!(passthrough_grace_applies(false, &dev));
        assert!(
            !passthrough_grace_applies(true, &dev),
            "incoming stays paused"
        );
        assert!(!passthrough_grace_applies(false, &[]), "no passthrough");
        assert!(!passthrough_grace_applies(true, &[]));
    }

    #[tokio::test]
    async fn start_failure_needs_passthrough_and_an_exited_process() {
        let dev = vec![horcrux_common::VmHostPci::default()];
        // passthrough + process gone inside the grace: the start failed
        assert!(passthrough_start_failed(5, 1, false, &dev, || false).await);
        // passthrough + process alive for the whole grace: fine
        assert!(!passthrough_start_failed(5, 1, false, &dev, || true).await);
        // no passthrough (or an incoming migration): never a passthrough failure
        assert!(!passthrough_start_failed(5, 1, false, &[], || false).await);
        assert!(!passthrough_start_failed(5, 1, true, &dev, || false).await);
        assert!(!passthrough_start_failed(5, 1, false, &[], || true).await);
    }

    #[test]
    fn guest_phys_bits_check_is_x86_64_only() {
        use horcrux_common::VmArchitecture as A;
        assert!(wants_guest_phys_bits(&A::X86_64));
        assert!(!wants_guest_phys_bits(&A::Aarch64));
        assert!(!wants_guest_phys_bits(&A::Riscv64));
    }

    #[tokio::test]
    async fn grace_watch_polls_the_full_grace_for_a_live_process() {
        let calls = std::cell::Cell::new(0u32);
        let gone = exited_within_grace(5, 1, || {
            calls.set(calls.get() + 1);
            true
        })
        .await;
        assert!(!gone, "still running after the grace");
        // 5 loop checks (waited 0..=4) + the final check
        assert_eq!(calls.get(), 6);
    }

    #[tokio::test]
    async fn grace_watch_reports_an_exit_and_stops_polling() {
        let calls = std::cell::Cell::new(0u32);
        let t = std::time::Instant::now();
        // already gone: no polling at all, one loop check + the final check
        let gone = exited_within_grace(5000, 1000, || {
            calls.set(calls.get() + 1);
            false
        })
        .await;
        assert!(gone);
        assert_eq!(calls.get(), 2);
        assert!(t.elapsed() < std::time::Duration::from_millis(900));
        // dies after 3 polls
        let calls = std::cell::Cell::new(0u32);
        let gone = exited_within_grace(50, 1, || {
            calls.set(calls.get() + 1);
            calls.get() < 4
        })
        .await;
        assert!(gone);
        assert_eq!(calls.get(), 5);
    }

    #[test]
    fn vm_from_config_keeps_a_local_first_disk_and_anchors_an_rbd_one() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = QemuManager::new();
        let mut cfg = temp_vm(dir.path(), "fromcfg").to_config();
        let local = dir.path().join("first.qcow2").to_string_lossy().to_string();
        cfg.disks = vec![horcrux_common::VmDisk {
            path: local.clone(),
            ..Default::default()
        }];
        assert_eq!(mgr.vm_from_config(&cfg).disk_path, PathBuf::from(&local));
        cfg.disks[0].path = "rbd:pool/image".into();
        assert_eq!(
            mgr.vm_from_config(&cfg).disk_path,
            rbd::anchor_path(&mgr.storage_path, &cfg.id)
        );
    }

    #[tokio::test]
    async fn run_ip_fails_on_a_failing_or_missing_program() {
        run_ip("true", &[]).await.expect("exit status 0 is success");
        let err = run_ip("false", &["link", "show"]).await.unwrap_err();
        assert!(err.to_string().contains("false link show"), "{err}");
        let err = run_ip("/nonexistent/hx-ip", &[]).await.unwrap_err();
        assert!(err.to_string().contains("/nonexistent/hx-ip"), "{err}");
    }

    /// A host with a fake `class/net` tree and stand-ins for `ip` and
    /// `bridge` that log each call to `<root>/calls` and make the device
    /// appear / disappear on `tuntap add` / `link del`, the way the kernel
    /// does. A call whose arguments equal the content of `<root>/fail`
    /// fails, like a real `ip` that hits an error.
    struct FakeNet {
        root: tempfile::TempDir,
        host: HostNet,
    }

    impl FakeNet {
        fn new() -> Self {
            let root = tempfile::tempdir().unwrap();
            let r = root.path();
            std::fs::create_dir(r.join("net")).unwrap();
            std::fs::create_dir(r.join("dev")).unwrap();
            // The decision to fail uses shell builtins only (no dirname, basename, cat, no subshell): a program that cannot be started
            // (the shard runs hundreds of tests in parallel inside a container with a process limit: "Cannot fork") must never turn
            // "fail on this call" into "succeed". Run 70058: the call was not failed, `setup_taps` returned Ok, and the test
            // died in unwrap_err(). Only the effects below (mkdir, rm) use programs, and a missing effect shows in the test.
            let script = r#"d=${0%/*}
n=${0##*/}
echo "$n $*" >> "$d/calls"
if [ -f "$d/fail" ]; then
  read -r want < "$d/fail"
  if [ "$*" = "$want" ]; then echo "RTNETLINK answers: busy" >&2; exit 2; fi
fi
case "$*" in
  "tuntap add dev "*" mode tap") mkdir "$d/net/$4" ;;
  "link add link "*" type macvtap mode bridge") mkdir "$d/net/$6"; if [ -f "$d/racer" ]; then echo 96:ba:38:df:23:ae > "$d/net/$6/address"; else echo "$8" > "$d/net/$6/address"; fi ;;
  "link set "*" address "*) if [ -f "$d/racer2" ]; then echo 96:ba:38:df:23:ae > "$d/net/$3/address"; else echo "$5" > "$d/net/$3/address"; fi ;;
  "link del "*) rm -rf "$d/net/$3" ;;
esac
"#;
            for tool in ["ip", "bridge", "tc"] {
                std::fs::write(r.join(tool), script).unwrap();
            }
            let sh = |tool: &str| vec!["sh".to_string(), r.join(tool).to_string_lossy().into()];
            let host = HostNet {
                sys_class_net: r.join("net"),
                dev_dir: r.join("dev"),
                ip: sh("ip"),
                bridge: sh("bridge"),
                tc: sh("tc"),
                mac_settle_checks: 2,
            };
            FakeNet { root, host }
        }

        fn net(&self) -> PathBuf {
            self.root.path().join("net")
        }

        fn add_bridge(&self, name: &str, vlan_filtering: Option<&str>) {
            std::fs::create_dir_all(self.net().join(name).join("bridge")).unwrap();
            if let Some(f) = vlan_filtering {
                std::fs::write(self.net().join(name).join("bridge/vlan_filtering"), f).unwrap();
            }
        }

        fn add_dev(&self, name: &str) {
            std::fs::create_dir_all(self.net().join(name)).unwrap();
        }

        fn has_dev(&self, name: &str) -> bool {
            self.net().join(name).exists()
        }

        fn fail_on(&self, args: &str) {
            std::fs::write(self.root.path().join("fail"), args).unwrap();
        }

        fn calls(&self) -> Vec<String> {
            std::fs::read_to_string(self.root.path().join("calls"))
                .unwrap_or_default()
                .lines()
                .map(str::to_string)
                .collect()
        }
    }

    fn nic(bridge: &str, vlan: Option<u16>) -> horcrux_common::VmNic {
        horcrux_common::VmNic {
            model: Default::default(),
            bridge: bridge.into(),
            attach: Default::default(),
            mac: None,
            vlan,
            rate_mbps: None,
            mtu: None,
            queues: None,
            macvtap_multicast: Default::default(),
            pci_slot: None,
            pci_bus: None,
        }
    }

    /// `ensure_mac` stops looking once the address was right on more than
    /// half of the looks (`checks / 2 + 1` of them, `checks / 2` sleeps of
    /// 50 ms), not on fewer, not on all of them, and not at once.
    #[tokio::test]
    async fn ensure_mac_returns_after_half_the_looks_found_the_address() {
        let mut f = FakeNet::new();
        f.host.mac_settle_checks = 20;
        f.add_dev("hxsettle0");
        std::fs::write(f.net().join("hxsettle0/address"), "96:BA:38:DF:23:AE\n").unwrap();
        let start = std::time::Instant::now();
        f.host
            .ensure_mac("hxsettle0", "96:ba:38:df:23:ae")
            .await
            .unwrap();
        let took = start.elapsed();
        // 10 sleeps of 50 ms; every look more would add 50 ms, every look less
        // would take 50 ms off, a look at 0 or all of them is 0 / 1050 ms.
        assert!(took >= std::time::Duration::from_millis(500), "{took:?}");
        assert!(took < std::time::Duration::from_millis(800), "{took:?}");
        assert!(f.calls().is_empty(), "{:?}", f.calls());
    }

    #[test]
    fn bridge_vlan_aware_reads_bridge_and_vlan_filtering_from_sysfs() {
        let f = FakeNet::new();
        f.add_bridge("vmbr0", Some("1\n"));
        f.add_bridge("vmbr1", Some("0\n"));
        f.add_bridge("vmbr2", None);
        f.add_dev("eth0");
        // A bridge one level up, reachable only through a path in the name.
        std::fs::create_dir_all(f.root.path().join("evil/bridge")).unwrap();
        std::fs::write(f.root.path().join("evil/bridge/vlan_filtering"), "1").unwrap();

        let h = &f.host;
        assert_eq!(h.bridge_vlan_aware("vmbr0"), Some(true));
        assert_eq!(h.bridge_vlan_aware("vmbr1"), Some(false));
        assert_eq!(h.bridge_vlan_aware("vmbr2"), Some(false));
        assert_eq!(h.bridge_vlan_aware("eth0"), None, "not a bridge");
        assert_eq!(h.bridge_vlan_aware("vmbr9"), None, "no such device");
        assert_eq!(h.bridge_vlan_aware("../evil"), None, "not an ifname");
        // The real sysfs: loopback exists in every netns and is no bridge.
        assert_eq!(HostNet::system().bridge_vlan_aware("lo"), None);
    }

    #[tokio::test]
    async fn setup_taps_refuses_a_bridge_missing_on_this_host() {
        let dir = tempfile::tempdir().unwrap();
        let mut v = temp_vm(dir.path(), "nobr");
        v.hardware.nets = vec![nic("hxnobr0", None)];
        // The real host (no such bridge in any CI netns) and a fake one.
        let f = FakeNet::new();
        for host in [HostNet::system(), f.host.clone()] {
            let err = host.setup_taps(&v).await.unwrap_err();
            assert!(
                matches!(&err, horcrux_common::Error::Validation(m)
                    if m.contains("net0") && m.contains("hxnobr0") && m.contains("does not exist")),
                "{err}"
            );
        }
        assert!(f.calls().is_empty(), "{:?}", f.calls());
    }

    #[tokio::test]
    async fn setup_taps_plugs_each_nic_into_its_bridge_with_its_vlan() {
        let dir = tempfile::tempdir().unwrap();
        let f = FakeNet::new();
        f.add_bridge("vmbr0", Some("0"));
        f.add_bridge("vmbr1", Some("1"));
        let mut v = temp_vm(dir.path(), "taps");
        // An untagged NIC on a plain bridge, a tagged one on a VLAN-aware bridge.
        v.hardware.nets = vec![nic("vmbr0", None), nic("vmbr1", Some(42))];
        let (t0, t1) = (tap_name(&v.id, 0), tap_name(&v.id, 1));
        // A tap left over from a QEMU that died: replaced by a fresh one.
        f.add_dev(&t1);

        f.host.setup_taps(&v).await.expect("both NICs set up");
        assert_eq!(
            f.calls(),
            [
                format!("ip tuntap add dev {t0} mode tap"),
                format!("ip link set {t0} master vmbr0"),
                format!("ip link set {t0} up"),
                format!("ip link del {t1}"),
                format!("ip tuntap add dev {t1} mode tap"),
                format!("ip link set {t1} master vmbr1"),
                format!("bridge vlan del dev {t1} vid 1"),
                format!("bridge vlan add dev {t1} vid 42 pvid untagged"),
                format!("ip link set {t1} up"),
            ]
        );
        assert!(f.has_dev(&t0) && f.has_dev(&t1));
    }

    #[tokio::test]
    async fn a_nic_rate_limit_becomes_tc_shaping_on_its_tap() {
        let dir = tempfile::tempdir().unwrap();
        let f = FakeNet::new();
        f.add_bridge("vmbr0", Some("0"));
        let mut v = temp_vm(dir.path(), "rate");
        let mut limited = nic("vmbr0", None);
        limited.rate_mbps = Some(100);
        v.hardware.nets = vec![limited, nic("vmbr0", None)];
        let (t0, t1) = (tap_name(&v.id, 0), tap_name(&v.id, 1));

        f.host.setup_taps(&v).await.expect("both NICs set up");
        let calls = f.calls();
        assert!(
            calls.contains(&format!(
                "tc qdisc replace dev {t0} root tbf rate 100mbit burst 125000 latency 50ms"
            )),
            "{calls:?}"
        );
        assert!(
            calls.contains(&format!("tc qdisc replace dev {t0} handle ffff: ingress")),
            "{calls:?}"
        );
        assert!(
            calls.iter().any(|c| c.starts_with(&format!(
                "tc filter replace dev {t0} parent ffff: protocol all prio 1 u32 match u32 0 0 police rate 100mbit burst 125000 drop"
            ))),
            "{calls:?}"
        );
        assert!(
            !calls
                .iter()
                .any(|c| c.starts_with("tc ") && c.contains(&t1)),
            "an unlimited NIC gets no qdisc: {calls:?}"
        );
    }

    fn macvtap_nic(dev: &str, mac: Option<&str>) -> horcrux_common::VmNic {
        horcrux_common::VmNic {
            attach: horcrux_common::NicAttach::Macvtap,
            mac: mac.map(Into::into),
            ..nic(dev, None)
        }
    }

    #[test]
    fn a_graphical_console_gets_a_usb_tablet_unless_relative_mouse() {
        let dir = tempfile::tempdir().unwrap();
        let mut v = temp_vm(dir.path(), "tablet");
        v.display.protocol = horcrux_common::DisplayProtocol::Vnc;
        v.display.video = horcrux_common::VideoDevice::Std;
        let rt = super::super::display::DisplayRuntime::plan(&v.disk_path, &v.display).unwrap();
        let a = qemu_command(&v, &rt, true, None).1.join(" ");
        assert!(
            a.contains("-device qemu-xhci,id=hxusb -device usb-tablet,bus=hxusb.0,id=hxtablet"),
            "{a}"
        );
        // an existing USB controller is reused, never a second one
        v.hardware.usb_controller = true;
        let a = qemu_command(&v, &rt, true, None).1.join(" ");
        assert_eq!(a.matches("qemu-xhci").count(), 1, "{a}");
        assert!(a.contains("usb-tablet,bus=hxusb.0"), "{a}");
        v.display.relative_mouse = true;
        let a = qemu_command(&v, &rt, true, None).1.join(" ");
        assert!(!a.contains("usb-tablet"), "{a}");
    }

    #[test]
    fn an_arm_console_gets_a_usb_keyboard_and_pointer() {
        // ARM virt has no PS/2: without these, console keys and clicks are dropped.
        let dir = tempfile::tempdir().unwrap();
        let mut v = temp_vm(dir.path(), "armin");
        v.architecture = VmArchitecture::Aarch64;
        v.display.protocol = horcrux_common::DisplayProtocol::Vnc;
        v.display.video = horcrux_common::VideoDevice::Std;
        let rt = super::super::display::DisplayRuntime::plan(&v.disk_path, &v.display).unwrap();
        let a = qemu_command(&v, &rt, false, None).1.join(" ");
        assert!(
            a.contains("-device qemu-xhci,id=hxusb -device usb-tablet,bus=hxusb.0,id=hxtablet -device usb-kbd,bus=hxusb.0,id=hxkbd"),
            "{a}"
        );
        v.display.relative_mouse = true;
        let a = qemu_command(&v, &rt, false, None).1.join(" ");
        assert!(!a.contains("usb-tablet"), "{a}");
        assert!(
            a.contains("usb-mouse,bus=hxusb.0") && a.contains("usb-kbd,bus=hxusb.0"),
            "{a}"
        );
        // x86 keeps its built-in PS/2 keyboard
        v.architecture = VmArchitecture::X86_64;
        v.display.relative_mouse = false;
        let a = qemu_command(&v, &rt, true, None).1.join(" ");
        assert!(!a.contains("usb-kbd") && !a.contains("usb-mouse"), "{a}");
        // no graphical console, no input devices
        v.architecture = VmArchitecture::Aarch64;
        v.display.protocol = horcrux_common::DisplayProtocol::None;
        let a = qemu_command(&v, &rt, false, None).1.join(" ");
        assert!(!a.contains("usb-kbd") && !a.contains("hxusb"), "{a}");
    }

    #[test]
    fn macvtap_problem_accepts_only_a_plain_wired_interface() {
        let f = FakeNet::new();
        f.add_dev("eth0");
        f.add_bridge("vmbr0", None);
        f.add_dev("eth1");
        std::fs::write(f.net().join("eth1/brport"), "").unwrap();
        f.add_dev("wlan0");
        std::fs::create_dir(f.net().join("wlan0/wireless")).unwrap();
        f.add_dev("tap1");
        std::fs::write(f.net().join("tap1/tun_flags"), "0x1002").unwrap();
        // another VM's macvtap device (a `macvtap` directory, no tun_flags) and the loopback device
        f.add_dev("macvtap0");
        std::fs::create_dir(f.net().join("macvtap0/macvtap")).unwrap();
        f.add_dev("lo");
        let h = &f.host;
        assert_eq!(h.macvtap_problem("eth0"), None);
        for (dev, why) in [
            ("vmbr0", "is a bridge"),
            ("eth1", "port of a bridge"),
            ("wlan0", "Wi-Fi"),
            ("tap1", "can't carry"),
            ("macvtap0", "can't carry"),
            ("lo", "can't carry"),
            ("eth9", "does not exist"),
            ("../x", "not an interface name"),
        ] {
            let p = h.macvtap_problem(dev).unwrap_or_default();
            assert!(p.contains(why), "{dev}: {p}");
        }
    }

    #[tokio::test]
    async fn setup_taps_puts_a_macvtap_nic_on_the_host_interface_with_its_mac() {
        let dir = tempfile::tempdir().unwrap();
        let f = FakeNet::new();
        f.add_dev("eth0");
        f.add_bridge("vmbr0", None);
        let mut v = temp_vm(dir.path(), "mvt");
        v.hardware.nets = vec![
            nic("vmbr0", None),
            macvtap_nic("eth0", Some("02:00:00:5e:10:01")),
        ];
        let (t0, t1) = (tap_name(&v.id, 0), tap_name(&v.id, 1));
        f.host.setup_taps(&v).await.expect("set up");
        assert_eq!(
            f.calls(),
            [
                format!("ip tuntap add dev {t0} mode tap"),
                format!("ip link set {t0} master vmbr0"),
                format!("ip link set {t0} up"),
                format!(
                    "ip link add link eth0 name {t1} address 02:00:00:5e:10:01 type macvtap mode bridge"
                ),
                format!("ip link set {t1} up"),
                // all multicast until the guest reports its own filter
                format!("ip link set {t1} allmulticast on"),
            ]
        );
        // QEMU opens the bridge tap by name and gets the macvtap as an fd.
        let rt = super::super::display::DisplayRuntime::plan(&v.disk_path, &v.display).unwrap();
        let a = qemu_command(&v, &rt, true, None).1.join(" ");
        // The receive-filter watcher's own monitor (macvtap only).
        assert!(a.contains("-chardev socket,id=hxrxf,path="), "{a}");
        assert!(a.contains("-mon chardev=hxrxf,mode=control"), "{a}");
        assert!(
            a.contains(&format!(
                "-netdev tap,id=net0,ifname={t0},script=no,downscript=no"
            )),
            "{a}"
        );
        assert!(
            a.contains(&format!("-netdev tap,id=net1,fd={} ", macvtap_fd(1))),
            "{a}"
        );
        assert!(
            a.contains("netdev=net1,id=nic1,mac=02:00:00:5e:10:01"),
            "{a}"
        );

        // its character device (made by udev in real life) is opened for QEMU
        std::fs::write(f.net().join(&t1).join("ifindex"), "42\n").unwrap();
        std::fs::write(f.root.path().join("dev/tap42"), "").unwrap();
        let fds = f.host.open_macvtaps(&v).await.expect("opened");
        assert_eq!(fds.len(), 1);
        assert_eq!(fds[0].1, macvtap_fd(1));
    }

    #[tokio::test]
    async fn macvtap_is_created_with_its_mac_and_a_rewrite_by_udev_is_undone() {
        let dir = tempfile::tempdir().unwrap();
        let f = FakeNet::new();
        f.add_dev("eth0");
        let mut v = temp_vm(dir.path(), "mvr");
        v.hardware.nets = vec![macvtap_nic("eth0", Some("9A:05:6D:B7:63:65"))];
        let t = tap_name(&v.id, 0);
        // The race seen on a host with MACAddressPolicy=persistent: the new
        // device's address is rewritten behind our back.
        std::fs::write(f.root.path().join("racer"), "").unwrap();
        f.host.setup_taps(&v).await.expect("set up");
        let calls = f.calls();
        assert_eq!(
            calls[0],
            format!(
                "ip link add link eth0 name {t} address 9A:05:6D:B7:63:65 type macvtap mode bridge"
            )
        );
        assert!(
            calls.contains(&format!("ip link set {t} address 9A:05:6D:B7:63:65")),
            "{calls:?}"
        );
        let got = std::fs::read_to_string(f.net().join(&t).join("address")).unwrap();
        assert_eq!(got.trim(), "9A:05:6D:B7:63:65");
    }

    #[tokio::test]
    async fn macvtap_whose_mac_keeps_changing_fails_the_start_and_is_removed() {
        let dir = tempfile::tempdir().unwrap();
        let f = FakeNet::new();
        f.add_dev("eth0");
        let mut v = temp_vm(dir.path(), "mvf");
        v.hardware.nets = vec![macvtap_nic("eth0", Some("02:00:00:5e:10:02"))];
        std::fs::write(f.root.path().join("racer"), "").unwrap();
        std::fs::write(f.root.path().join("racer2"), "").unwrap();
        let err = f.host.setup_taps(&v).await.unwrap_err().to_string();
        assert!(
            err.contains("96:ba:38:df:23:ae") && err.contains("02:00:00:5e:10:02"),
            "{err}"
        );
        assert!(!f.host.exists(&tap_name(&v.id, 0)), "device left behind");
    }

    /// Real devices for horcrux-api/tests/macvtap_e2e.sh (root + a network
    /// namespace): makes the macvtap NIC from the env on the real host with
    /// the product's own code and holds it until the script is done.
    #[tokio::test]
    #[ignore = "needs root and real devices: run by horcrux-api/tests/macvtap_e2e.sh"]
    async fn macvtap_real_setup_for_e2e() {
        let env = |k: &str| std::env::var(k).unwrap_or_default();
        let dir = tempfile::tempdir().unwrap();
        let mut v = temp_vm(dir.path(), "e2e");
        v.hardware.nets = vec![macvtap_nic(&env("HX_E2E_PARENT"), Some(&env("HX_E2E_MAC")))];
        let host = HostNet::system();
        let tap = tap_name(&v.id, 0);
        let res = host.setup_taps(&v).await;
        std::fs::write(env("HX_E2E_READY"), format!("{tap} {res:?}\n")).unwrap();
        if res.is_ok() {
            while !std::path::Path::new(&env("HX_E2E_DONE")).exists() {
                tokio::time::sleep(std::time::Duration::from_millis(200)).await;
            }
            host.remove_taps(&v.id).await;
        }
    }

    #[tokio::test]
    async fn setup_taps_refuses_macvtap_without_a_mac_or_on_a_bridge() {
        let dir = tempfile::tempdir().unwrap();
        let f = FakeNet::new();
        f.add_dev("eth0");
        f.add_bridge("vmbr0", None);
        let mut v = temp_vm(dir.path(), "mvtbad");
        v.hardware.nets = vec![macvtap_nic("eth0", None)];
        let err = f.host.setup_taps(&v).await.unwrap_err();
        assert!(err.to_string().contains("fixed MAC"), "{err}");
        v.hardware.nets = vec![macvtap_nic("vmbr0", Some("02:00:00:00:00:09"))];
        let err = f.host.setup_taps(&v).await.unwrap_err();
        assert!(err.to_string().contains("is a bridge"), "{err}");
        assert!(f.calls().is_empty(), "{:?}", f.calls());
    }

    #[test]
    fn pass_fds_makes_each_file_appear_on_its_target_descriptor_in_the_child() {
        // `ls -l /proc/self/fd/<n>` in the child shows where the fd points.
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("a");
        let b = dir.path().join("b");
        std::fs::write(&a, "").unwrap();
        std::fs::write(&b, "").unwrap();
        let fds = vec![
            (std::fs::File::open(&a).unwrap(), macvtap_fd(0)),
            (std::fs::File::open(&b).unwrap(), macvtap_fd(1)),
        ];
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let out = rt.block_on(async {
            let mut cmd = Command::new("sh");
            cmd.arg("-c").arg(format!(
                "readlink /proc/self/fd/{} /proc/self/fd/{}",
                macvtap_fd(0),
                macvtap_fd(1)
            ));
            pass_fds(&mut cmd, &fds);
            cmd.output().await.unwrap()
        });
        let s = String::from_utf8_lossy(&out.stdout).to_string();
        let lines: Vec<&str> = s.lines().collect();
        assert_eq!(lines.len(), 2, "{s}");
        assert!(lines[0].ends_with("/a") && lines[1].ends_with("/b"), "{s}");
    }

    #[test]
    fn macvtap_fd_numbers_start_at_200_and_count_up_by_nic_index() {
        // QEMU is handed these literal numbers on its command line: pin them.
        assert_eq!(macvtap_fd(0), 200);
        assert_eq!(macvtap_fd(1), 201);
        assert_eq!(macvtap_fd(3), 203);
    }

    #[test]
    fn pass_fds_never_parks_a_source_copy_on_a_target_descriptor() {
        // Occupy every descriptor just below the targets, so a scratch copy made from a base that
        // is too low would land exactly on a target (200) and be closed again by the cleanup.
        use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
        let low = macvtap_fd(0) - horcrux_common::MAX_VM_NICS as i32;
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("a");
        std::fs::write(&a, "").unwrap();
        let src = std::fs::File::open(&a).unwrap();
        let mut filler = Vec::new();
        loop {
            let raw =
                nix::fcntl::fcntl(src.as_raw_fd(), nix::fcntl::FcntlArg::F_DUPFD_CLOEXEC(low))
                    .expect("dup a filler descriptor");
            // SAFETY: `raw` is a fresh descriptor returned by F_DUPFD_CLOEXEC, owned only here.
            filler.push(unsafe { OwnedFd::from_raw_fd(raw) });
            if raw >= macvtap_fd(0) - 1 {
                break;
            }
        }
        assert!(
            !filler.is_empty() && filler.iter().all(|f| f.as_raw_fd() < macvtap_fd(0)),
            "descriptors {low}..{} must be taken and {} free",
            macvtap_fd(0) - 1,
            macvtap_fd(0)
        );
        let fds = vec![(src, macvtap_fd(0))];
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let out = rt.block_on(async {
            let mut cmd = Command::new("sh");
            cmd.arg("-c")
                .arg(format!("readlink /proc/self/fd/{}", macvtap_fd(0)));
            pass_fds(&mut cmd, &fds);
            cmd.output().await.unwrap()
        });
        let s = String::from_utf8_lossy(&out.stdout).to_string();
        assert!(
            s.trim().ends_with("/a"),
            "fd {} in the child: {s:?}",
            macvtap_fd(0)
        );
    }

    #[tokio::test]
    async fn setup_taps_refuses_a_vlan_tag_on_a_bridge_without_vlan_filtering() {
        let dir = tempfile::tempdir().unwrap();
        let f = FakeNet::new();
        f.add_bridge("vmbr0", Some("1"));
        f.add_bridge("vmbr1", None);
        let mut v = temp_vm(dir.path(), "vlan");
        v.hardware.nets = vec![nic("vmbr0", None), nic("vmbr1", Some(7))];
        let err = f.host.setup_taps(&v).await.unwrap_err();
        assert!(
            matches!(&err, horcrux_common::Error::Validation(m)
                if m.contains("net1") && m.contains("vmbr1") && m.contains("not VLAN-aware")),
            "{err}"
        );
        // net0 had been made already: it is removed again.
        let t0 = tap_name(&v.id, 0);
        assert_eq!(f.calls().last(), Some(&format!("ip link del {t0}")));
        assert!(!f.has_dev(&t0));
    }

    /// The fake's "fail on this call" must not depend on any program being startable (see `FakeNet::new`): with an empty PATH, as
    /// when `dirname`/`cat` cannot be forked, the call still fails and is still logged.
    #[test]
    fn the_fake_fails_a_call_even_when_no_program_can_be_started() {
        let f = FakeNet::new();
        f.fail_on("vlan add dev t1 vid 5 pvid untagged");
        let script = f.root.path().join("bridge");
        let run = |args: &[&str]| {
            std::process::Command::new("/bin/sh")
                .arg(&script)
                .args(args)
                .env_clear()
                .env("PATH", "")
                .output()
                .unwrap()
        };
        let out = run(&["vlan", "add", "dev", "t1", "vid", "5", "pvid", "untagged"]);
        assert_eq!(out.status.code(), Some(2), "{out:?}");
        assert!(String::from_utf8_lossy(&out.stderr).contains("RTNETLINK answers: busy"));
        assert_eq!(f.calls(), ["bridge vlan add dev t1 vid 5 pvid untagged"]);
        // any other call goes through (and a failing one is exactly that one)
        assert_eq!(
            run(&["vlan", "add", "dev", "t2", "vid", "5", "pvid", "untagged"])
                .status
                .code(),
            Some(0)
        );
    }

    #[tokio::test]
    async fn setup_taps_reports_a_failing_ip_and_removes_the_taps_made() {
        let dir = tempfile::tempdir().unwrap();
        let f = FakeNet::new();
        f.add_bridge("vmbr0", Some("1"));
        let mut v = temp_vm(dir.path(), "fail");
        v.hardware.nets = vec![nic("vmbr0", None), nic("vmbr0", Some(5))];
        let (t0, t1) = (tap_name(&v.id, 0), tap_name(&v.id, 1));
        f.fail_on(&format!("vlan add dev {t1} vid 5 pvid untagged"));
        let err = f.host.setup_taps(&v).await.unwrap_err();
        assert!(
            matches!(&err, horcrux_common::Error::System(m)
                if m.contains("vlan add") && m.contains("RTNETLINK answers: busy")),
            "{err}"
        );
        let calls = f.calls();
        assert!(
            !calls.contains(&format!("ip link set {t1} up")),
            "{calls:?}"
        );
        assert!(
            calls.ends_with(&[format!("ip link del {t0}"), format!("ip link del {t1}")]),
            "{calls:?}"
        );
        assert!(!f.has_dev(&t0) && !f.has_dev(&t1));
    }

    #[tokio::test]
    async fn remove_taps_deletes_every_tap_of_the_vm_and_nothing_else() {
        let f = FakeNet::new();
        let id = "hxtest-rm";
        // Taps of NICs since removed from the config are found too.
        f.add_dev(&tap_name(id, 0));
        f.add_dev(&tap_name(id, 5));
        f.add_dev(&tap_name(id, horcrux_common::MAX_VM_NICS - 1));
        f.add_dev(&tap_name("hxtest-other", 0));
        // A tap that can't be deleted doesn't stop the others' removal.
        f.fail_on(&format!("link del {}", tap_name(id, 0)));
        f.host.remove_taps(id).await;
        assert_eq!(
            f.calls(),
            [0, 5, horcrux_common::MAX_VM_NICS - 1]
                .map(|i| format!("ip link del {}", tap_name(id, i)))
        );
        assert!(f.has_dev(&tap_name(id, 0)), "the failed delete");
        assert!(!f.has_dev(&tap_name(id, 5)));
        assert!(!f.has_dev(&tap_name(id, horcrux_common::MAX_VM_NICS - 1)));
        assert!(f.has_dev(&tap_name("hxtest-other", 0)), "another VM's tap");
    }

    #[tokio::test]
    async fn cleanup_after_exit_removes_the_console_sockets_and_state() {
        let dir = tempfile::tempdir().unwrap();
        let v = temp_vm(dir.path(), "exit");
        let d = &v.disk_path;
        let files = [
            super::super::display::DisplayRuntime::state_path(d),
            super::super::display::DisplayRuntime::serial_socket(d),
            super::super::display::DisplayRuntime::qmp_socket(d),
            super::super::display::DisplayRuntime::qga_socket(d),
            super::super::display::DisplayRuntime::guest_tools_socket_path(d),
        ];
        for p in &files {
            std::fs::write(p, b"x").unwrap();
        }
        std::fs::write(d, b"disk").unwrap();
        cleanup_after_exit(&v).await;
        for p in &files {
            assert!(!p.exists(), "{} left behind", p.display());
        }
        assert!(d.exists(), "the disk itself stays");
    }

    #[tokio::test]
    async fn start_vm_refuses_missing_media_before_launching_anything() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = QemuManager::new();
        let mut v = temp_vm(dir.path(), "start");
        let iso = dir.path().join("gone.iso").to_string_lossy().to_string();
        v.hardware.cdrom = Some(iso.clone());
        let err = mgr.start_vm(&v).await.unwrap_err();
        assert!(
            matches!(&err, horcrux_common::Error::Validation(m) if m.contains("ISO") && m.contains(&iso)),
            "{err}"
        );
        v.hardware.cdrom = None;
        v.hardware.extra_cdroms = vec![iso.clone()];
        let err = mgr.start_vm(&v).await.unwrap_err();
        assert!(
            matches!(&err, horcrux_common::Error::Validation(m) if m.contains("extra CD-ROM") && m.contains(&iso)),
            "{err}"
        );
        v.hardware.extra_cdroms = vec![];
        let err = mgr.start_vm(&v).await.unwrap_err();
        assert!(
            matches!(&err, horcrux_common::Error::Validation(m) if m.contains("disk0") && m.contains("missing")),
            "{err}"
        );
        // The receiving side of a migration checks the same.
        let err = mgr.start_vm_incoming(&v).await.unwrap_err();
        assert!(
            matches!(&err, horcrux_common::Error::Validation(m) if m.contains("disk0") && m.contains("missing")),
            "{err}"
        );
        v.status = VmStatus::Running;
        let err = mgr.start_vm(&v).await.unwrap_err();
        assert!(err.to_string().contains("already running"), "{err}");
        let err = mgr.start_vm_incoming(&v).await.unwrap_err();
        assert!(err.to_string().contains("already running"), "{err}");
    }

    #[tokio::test]
    async fn stop_vm_with_nothing_running_cleans_up_and_succeeds() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = QemuManager::new();
        let mut v = temp_vm(dir.path(), "stop");
        let err = mgr.stop_vm(&v).await.unwrap_err();
        assert!(err.to_string().contains("already stopped"), "{err}");
        // The stored status says running but no QEMU exists: it IS stopped.
        v.status = VmStatus::Running;
        assert!(!std::path::Path::new(&pidfile(&v.id)).exists());
        mgr.stop_vm(&v).await.unwrap();
    }

    /// A process named like QEMU running `script`, with its pidfile written.
    /// None when /var/run is not writable (CI runs the tests as root).
    fn fake_qemu(script: &str, vm: &QemuVm) -> Option<std::process::Child> {
        use std::os::unix::process::CommandExt;
        let child = std::process::Command::new("sh")
            .arg0("qemu-system-fake")
            .args(["-c", script])
            .spawn()
            .unwrap();
        // Let sh install its trap before any signal arrives.
        std::thread::sleep(std::time::Duration::from_millis(200));
        if std::fs::write(pidfile(&vm.id), child.id().to_string()).is_err() {
            let mut c = child;
            let _ = c.kill();
            let _ = c.wait();
            eprintln!("skipped: {} not writable", pidfile(&vm.id));
            return None;
        }
        Some(child)
    }

    #[tokio::test]
    async fn stop_vm_kills_a_qemu_that_ignores_sigterm_and_only_then_succeeds() {
        let dir = tempfile::tempdir().unwrap();
        let mut v = temp_vm(dir.path(), "deafterm");
        v.status = VmStatus::Running;
        let Some(mut child) = fake_qemu("trap '' TERM; while true; do sleep 0.05; done", &v) else {
            return;
        };
        let pid = child.id();
        let r = QemuManager::new()
            .stop_vm_within(
                &v,
                std::time::Duration::from_millis(300),
                std::time::Duration::from_secs(5),
            )
            .await;
        // before the test cleans up after itself: a stop that returns while QEMU still runs is the fault
        let alive = pid_alive(pid);
        let _ = child.kill();
        let _ = child.wait();
        r.unwrap();
        assert!(!alive, "success was reported while QEMU still ran");
        assert!(!std::path::Path::new(&pidfile(&v.id)).exists());
    }

    #[tokio::test]
    async fn stop_vm_kills_a_stopped_qemu() {
        // A hung QEMU (SIGSTOP): SIGTERM stays pending, only SIGKILL works.
        let dir = tempfile::tempdir().unwrap();
        let mut v = temp_vm(dir.path(), "hungq");
        v.status = VmStatus::Running;
        let Some(mut child) = fake_qemu("while true; do sleep 0.05; done", &v) else {
            return;
        };
        let pid = child.id();
        use nix::sys::signal::{kill, Signal};
        kill(nix::unistd::Pid::from_raw(pid as i32), Signal::SIGSTOP).unwrap();
        let r = QemuManager::new()
            .stop_vm_within(
                &v,
                std::time::Duration::from_millis(300),
                std::time::Duration::from_secs(5),
            )
            .await;
        let alive = pid_alive(pid);
        let _ = child.kill();
        let _ = child.wait();
        r.unwrap();
        assert!(!alive, "a hung QEMU must be really gone before 'stopped'");
    }

    #[tokio::test]
    async fn a_second_qemu_on_a_disk_in_use_is_refused() {
        use std::os::unix::process::CommandExt;
        let dir = tempfile::tempdir().unwrap();
        let v = temp_vm(dir.path(), "dupdisk");
        let disk = v.disk_path.to_string_lossy().to_string();
        let mut child = std::process::Command::new("sh")
            .arg0("qemu-system-fake")
            .args(["-c", "sleep 30", "-drive"])
            .arg(format!("file={disk},if=virtio"))
            .spawn()
            .unwrap();
        std::thread::sleep(std::time::Duration::from_millis(200));
        let found = qemu_pids_using(&disk);
        let err = QemuManager::new().start_vm(&v).await.unwrap_err();
        let _ = child.kill();
        let _ = child.wait();
        assert!(found.contains(&child.id()), "{found:?}");
        assert!(
            err.to_string().contains("not starting a second one"),
            "{err}"
        );
    }

    #[test]
    fn only_x86_guests_set_to_ovmf_use_uefi() {
        use horcrux_common::Firmware;
        let mut v = vm(VmArchitecture::X86_64, VmDisplay::default());
        assert!(!uses_ovmf(&v), "BIOS by default");
        v.hardware.firmware = Firmware::Ovmf;
        assert!(uses_ovmf(&v));
        for arch in [VmArchitecture::Aarch64, VmArchitecture::Riscv64] {
            let mut a = vm(arch, VmDisplay::default());
            assert!(!uses_ovmf(&a));
            a.hardware.firmware = Firmware::Ovmf;
            assert!(!uses_ovmf(&a), "virt machines bring their own firmware");
        }
    }

    #[tokio::test]
    async fn stop_vm_waits_for_qemu_to_exit() {
        // A "QEMU" that takes a moment to shut down after SIGTERM.
        use std::os::unix::process::CommandExt;
        let mut child = std::process::Command::new("sh")
            .arg0("qemu-system-fake")
            .args([
                "-c",
                "trap 'sleep 0.4; exit 0' TERM; while true; do sleep 0.05; done",
            ])
            .spawn()
            .unwrap();
        let pid = child.id();
        // Let sh install its trap before the signal arrives.
        std::thread::sleep(std::time::Duration::from_millis(200));
        let dir = tempfile::tempdir().unwrap();
        let mut v = temp_vm(dir.path(), "wait");
        v.status = VmStatus::Running;
        let pf = pidfile(&v.id);
        if let Err(e) = std::fs::write(&pf, pid.to_string()) {
            // /var/run is root's; CI runs the tests as root.
            let _ = child.kill();
            let _ = child.wait();
            assert_eq!(e.kind(), std::io::ErrorKind::PermissionDenied, "{e}");
            eprintln!("skipped: {pf} not writable");
            return;
        }
        let t = std::time::Instant::now();
        let r = QemuManager::new().stop_vm(&v).await;
        let waited = t.elapsed();
        let gone = !pid_alive(pid);
        let _ = child.kill();
        let _ = child.wait();
        r.unwrap();
        assert!(gone, "stop_vm returned while QEMU was still running");
        assert!(
            waited < std::time::Duration::from_secs(4),
            "stop_vm kept waiting after QEMU exited: {waited:?}"
        );
        assert!(!std::path::Path::new(&pf).exists(), "pidfile removed");
    }

    /// A "QEMU" for `vm` that names the VM's -pidfile (found by
    /// `qemu_pids_for`) but has NO pidfile on disk: what QEMU looks like while
    /// it closes its disks after it unlinked the pidfile. `script` decides how
    /// it reacts to SIGTERM.
    fn ending_qemu(script: &str, vm: &QemuVm) -> std::process::Child {
        use std::os::unix::process::CommandExt;
        let child = std::process::Command::new("sh")
            .arg0("qemu-system-fake")
            .args(["-c", script, "qemu", "-pidfile", &pidfile(&vm.id)])
            .spawn()
            .unwrap();
        // let sh install its trap
        std::thread::sleep(std::time::Duration::from_millis(300));
        child
    }

    fn term(child: &std::process::Child) {
        let _ = nix::sys::signal::kill(
            nix::unistd::Pid::from_raw(child.id() as i32),
            nix::sys::signal::Signal::SIGTERM,
        );
    }

    #[tokio::test]
    async fn a_qemu_without_pidfile_still_counts_as_running() {
        let dir = tempfile::tempdir().unwrap();
        let v = temp_vm(dir.path(), "nopf");
        assert!(!QemuManager::process_running(&v.id));
        let mut c = ending_qemu(
            "trap 'sleep 1; exit 0' TERM; while true; do sleep 0.05; done",
            &v,
        );
        assert!(
            QemuManager::process_running(&v.id),
            "ending QEMU without pidfile must not read as stopped"
        );
        term(&c);
        wait_vm_exited(&v, std::time::Duration::from_secs(10), &|_, _| {})
            .await
            .unwrap();
        assert!(!QemuManager::process_running(&v.id));
        let _ = c.wait();
    }

    /// QEMU needing 1, 10 and 60 s to end after the stop: the wait returns
    /// when (and not before) the process is gone, and reports progress.
    #[tokio::test]
    async fn wait_vm_exited_waits_for_a_qemu_that_needs_1_10_and_60_seconds() {
        let dir = tempfile::tempdir().unwrap();
        let mut tasks = Vec::new();
        for secs in [1u64, 10, 60] {
            let v = temp_vm(dir.path(), &format!("late{secs}"));
            let mut c = ending_qemu(
                &format!("trap 'sleep {secs}; exit 0' TERM; while true; do sleep 0.05; done"),
                &v,
            );
            let pid = c.id();
            term(&c);
            let t = std::time::Instant::now();
            tasks.push(tokio::spawn(async move {
                let ticks = std::sync::atomic::AtomicU32::new(0);
                let r = wait_vm_exited(&v, std::time::Duration::from_secs(120), &|_, _| {
                    ticks.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                })
                .await;
                let took = t.elapsed();
                let gone = !pid_alive(pid);
                let _ = tokio::task::spawn_blocking(move || c.wait()).await;
                (
                    secs,
                    r.is_ok(),
                    gone,
                    took,
                    ticks.load(std::sync::atomic::Ordering::SeqCst),
                )
            }));
        }
        for t in tasks {
            let (secs, ok, gone, took, ticks) = t.await.unwrap();
            assert!(ok && gone, "{secs} s: returned before the process ended");
            assert!(
                took >= std::time::Duration::from_secs(secs),
                "{secs} s: returned after only {took:?}"
            );
            assert!(
                took < std::time::Duration::from_secs(secs + 3),
                "{secs} s: kept waiting after the end: {took:?}"
            );
            if secs >= 10 {
                assert!(
                    ticks >= (secs as u32) / 2,
                    "{secs} s: progress was reported {ticks} times"
                );
            }
        }
    }

    #[tokio::test]
    async fn wait_vm_exited_says_still_ending_for_a_qemu_that_never_ends() {
        let dir = tempfile::tempdir().unwrap();
        let v = temp_vm(dir.path(), "never");
        let mut c = ending_qemu("trap '' TERM; while true; do sleep 0.05; done", &v);
        term(&c);
        let t = std::time::Instant::now();
        let e = wait_vm_exited(&v, std::time::Duration::from_secs(2), &|_, _| {})
            .await
            .unwrap_err();
        let took = t.elapsed();
        assert_eq!(e.pids, vec![c.id()]);
        assert!(
            took >= std::time::Duration::from_secs(2) && took < std::time::Duration::from_secs(4),
            "{took:?}"
        );
        let _ = c.kill();
        let _ = c.wait();
    }

    /// The guard against a second QEMU stays: a start by somebody else while
    /// the old QEMU still runs is refused (Conflict, 409).
    #[tokio::test]
    async fn a_start_next_to_a_running_or_ending_qemu_is_still_refused() {
        let dir = tempfile::tempdir().unwrap();
        let v = temp_vm(dir.path(), "second");
        let mut c = ending_qemu(
            "trap 'sleep 30; exit 0' TERM; while true; do sleep 0.05; done",
            &v,
        );
        term(&c); // ending, no pidfile
        let err = QemuManager::new().start_vm(&v).await.unwrap_err();
        assert!(matches!(err, horcrux_common::Error::Conflict(_)), "{err:?}");
        assert!(
            err.to_string().contains("not starting a second one"),
            "{err}"
        );
        let _ = c.kill();
        let _ = c.wait();
    }

    #[tokio::test]
    async fn delete_vm_tolerates_a_gone_disk_but_not_an_undeletable_one() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = QemuManager::new();
        // Disk already gone: the side files are still cleaned, and it's Ok.
        let v = temp_vm(dir.path(), "gone");
        for ext in ["serial.log", "cidata.iso", "hold.json"] {
            std::fs::write(v.disk_path.with_extension(ext), b"x").unwrap();
        }
        mgr.delete_vm(&v).await.expect("a missing disk is fine");
        for ext in ["serial.log", "cidata.iso", "hold.json"] {
            assert!(
                !v.disk_path.with_extension(ext).exists(),
                "{ext} left behind"
            );
        }
        // A disk path that can't be unlinked (a directory) is reported.
        let v = temp_vm(dir.path(), "dir");
        std::fs::create_dir(&v.disk_path).unwrap();
        let err = mgr.delete_vm(&v).await.unwrap_err();
        assert!(
            err.to_string().contains("Failed to delete disk image"),
            "{err}"
        );
        // Running VMs are never deleted.
        let mut v = temp_vm(dir.path(), "run");
        std::fs::write(&v.disk_path, b"x").unwrap();
        v.status = VmStatus::Running;
        assert!(mgr.delete_vm(&v).await.is_err());
        assert!(v.disk_path.exists());
    }

    #[tokio::test]
    async fn backing_chain_is_followed_nearest_first() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        let img = |args: &[&str]| {
            let out = std::process::Command::new("qemu-img")
                .args(args)
                .current_dir(d)
                .output()
                .expect("qemu-img (qemu-utils) is installed on the CI runners");
            assert!(
                out.status.success(),
                "{}",
                String::from_utf8_lossy(&out.stderr)
            );
        };
        img(&["create", "-q", "-f", "qcow2", "base.qcow2", "1M"]);
        img(&[
            "create",
            "-q",
            "-f",
            "qcow2",
            "-b",
            "base.qcow2",
            "-F",
            "qcow2",
            "mid.qcow2",
        ]);
        img(&[
            "create",
            "-q",
            "-f",
            "qcow2",
            "-b",
            "mid.qcow2",
            "-F",
            "qcow2",
            "top.qcow2",
        ]);

        let chain = [d.join("mid.qcow2"), d.join("base.qcow2")];
        assert_eq!(
            QemuManager::backing_files(&d.join("top.qcow2")).await,
            chain
        );
        assert!(QemuManager::backing_files(&d.join("base.qcow2"))
            .await
            .is_empty());
        assert!(QemuManager::backing_files(&d.join("absent.qcow2"))
            .await
            .is_empty());
        // A missing backing file is still listed, and ends the chain.
        std::fs::remove_file(d.join("base.qcow2")).unwrap();
        assert_eq!(
            QemuManager::backing_files(&d.join("top.qcow2")).await,
            chain
        );
    }

    /// CVE-2026-137688: no NIC model, attachment, machine type or architecture
    /// may put vhost on the generated command line (it is not a default and
    /// not a side effect of anything).
    #[test]
    fn generated_command_line_never_enables_vhost() {
        use horcrux_common::{MachineType, NicAttach, NicModel, VmArchitecture, VmDisplay, VmNic};
        let models = [
            NicModel::Virtio,
            NicModel::E1000,
            NicModel::E1000e,
            NicModel::Rtl8139,
            NicModel::Vmxnet3,
        ];
        for arch in [VmArchitecture::X86_64, VmArchitecture::Aarch64] {
            for machine in [MachineType::I440fx, MachineType::Q35] {
                for attach in [NicAttach::Bridge, NicAttach::Macvtap] {
                    let nets: Vec<VmNic> = models
                        .iter()
                        .map(|m| VmNic {
                            model: *m,
                            bridge: "br0".into(),
                            attach,
                            mac: Some("02:00:00:00:00:01".into()),
                            vlan: Some(5),
                            rate_mbps: Some(100),
                            mtu: None,
                            queues: None,
                            macvtap_multicast: Default::default(),
                            pci_slot: None,
                            pci_bus: None,
                        })
                        .collect();
                    let mut v = vm(arch.clone(), VmDisplay::default());
                    v.hardware.machine = machine;
                    v.hardware.nets = nets;
                    let rt = super::super::display::DisplayRuntime::plan(&v.disk_path, &v.display)
                        .unwrap();
                    let (_, args) = qemu_command(&v, &rt, true, None);
                    assert!(
                        super::super::vhost_guard::vhost_options(&args).is_empty(),
                        "vhost on the generated command line: {args:?}"
                    );
                    assert!(
                        !args.join(" ").contains("vhost-net")
                            && !args.join(" ").contains("vhostfd"),
                        "{args:?}"
                    );
                }
            }
        }
        // and with no NIC at all
        let mut v = vm(VmArchitecture::X86_64, VmDisplay::default());
        v.hardware.nets = vec![];
        let rt = super::super::display::DisplayRuntime::plan(&v.disk_path, &v.display).unwrap();
        assert!(
            super::super::vhost_guard::vhost_options(&qemu_command(&v, &rt, true, None).1)
                .is_empty()
        );
    }
}

/// The unprivileged-start path (`launch_isolated`, `wait_monitor`, the start
/// failure text) and the hot-plug root ports: each assertion pins one decision
/// a mutant would flip.
#[cfg(test)]
mod launch_tests {
    use super::*;
    use std::os::unix::process::ExitStatusExt;
    use std::time::Duration;

    /// Point this test thread's per-VM runtime files (pidfile, QEMU log) at a temporary directory.
    fn run_dir_for_tests() -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("hx-launch-run-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        TEST_RUN_DIR.with(|c| *c.borrow_mut() = Some(d.to_string_lossy().into_owned()));
        d
    }

    /// A process whose argv[0] says qemu (what `process_running` looks for), recorded in the VM's pidfile.
    #[allow(clippy::zombie_processes)] // every caller kills and waits for it
    fn fake_qemu(vm_id: &str) -> std::process::Child {
        run_dir_for_tests();
        let child = std::process::Command::new("bash")
            .args(["-c", "exec -a qemu-fake sleep 60"])
            .spawn()
            .unwrap();
        std::fs::write(pidfile(vm_id), child.id().to_string()).unwrap();
        for _ in 0..100 {
            if QemuManager::process_running(vm_id) {
                return child;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        panic!("fake qemu did not appear");
    }

    #[test]
    fn hotplug_port_ids_are_per_slot() {
        assert_eq!(hotplug_port_id(0), "hxhp0");
        assert_eq!(hotplug_port_id(12), "hxhp12");
    }

    #[test]
    fn hotplug_root_ports_only_on_q35() {
        use horcrux_common::MachineType;
        let mut hw = horcrux_common::VmHardware::default();
        hw.adv.hotplug_slots = Some(2);
        hw.machine = MachineType::Q35;
        let a = device_args(
            &hw,
            std::path::Path::new("/vms/a.qcow2"),
            &Default::default(),
        );
        assert!(
            a.contains(&"pcie-root-port,id=hxhp0,chassis=101".to_string()),
            "{a:?}"
        );
        assert!(
            a.contains(&"pcie-root-port,id=hxhp1,chassis=102".to_string()),
            "{a:?}"
        );
        assert!(!a.iter().any(|x| x.contains("hxhp2")), "{a:?}");
        hw.machine = MachineType::I440fx;
        let a = device_args(
            &hw,
            std::path::Path::new("/vms/a.qcow2"),
            &Default::default(),
        );
        assert!(!a.iter().any(|x| x.contains("pcie-root-port")), "{a:?}");
    }

    #[test]
    fn exit_during_start_needs_a_process_that_was_seen() {
        assert!(exited_during_start(true, false));
        assert!(!exited_during_start(true, true));
        assert!(!exited_during_start(false, false));
        assert!(!exited_during_start(false, true));
    }

    #[test]
    fn qmp_greeting_needs_bytes_read_and_the_qmp_prefix() {
        let mut b = [0u8; 16];
        b[..6].copy_from_slice(b"{\"QMP\"");
        assert!(is_qmp_greeting(&b, 6));
        assert!(is_qmp_greeting(&b, 16));
        // nothing read (EOF): a stale buffer must not count
        assert!(!is_qmp_greeting(&b, 0));
        // something else answered on the socket
        let mut other = [0u8; 16];
        other[..5].copy_from_slice(b"HTTP/");
        assert!(!is_qmp_greeting(&other, 5));
        assert!(!is_qmp_greeting(&[0u8; 16], 3));
    }

    #[test]
    fn monitor_timeouts_fire_just_after_their_limits() {
        let s = Duration::from_secs;
        assert_eq!(monitor_timeout(Duration::ZERO, false), None);
        assert_eq!(monitor_timeout(s(20), false), None);
        assert_eq!(
            monitor_timeout(s(20) + Duration::from_millis(1), false),
            Some("QEMU did not start")
        );
        // a running QEMU is given the full 120 s
        assert_eq!(monitor_timeout(s(21), true), None);
        assert_eq!(monitor_timeout(s(120), true), None);
        assert_eq!(monitor_timeout(s(120), false), Some("QEMU did not start"));
        assert_eq!(
            monitor_timeout(s(120) + Duration::from_millis(1), true),
            Some("QEMU did not become ready in 120 s")
        );
        assert_eq!(
            monitor_timeout(s(121), false),
            Some("QEMU did not become ready in 120 s")
        );
    }

    #[test]
    fn log_tail_is_the_last_non_empty_line() {
        assert_eq!(log_tail_text("a\nb \n\n  \n", "died"), "died: b");
        assert_eq!(log_tail_text("", "died"), "died");
        assert_eq!(log_tail_text("\n \n", "died"), "died");
    }

    #[test]
    fn launcher_failure_names_the_exit_status() {
        assert_eq!(
            launcher_failure(std::process::ExitStatus::from_raw(0)),
            None
        );
        let e = launcher_failure(std::process::ExitStatus::from_raw(3 << 8)).unwrap();
        assert!(e.starts_with("the launcher exited with "), "{e}");
        assert!(e.contains('3'), "{e}");
    }

    #[test]
    fn privileged_start_runs_unless_the_isolated_one_did() {
        assert!(needs_privileged_start(false));
        assert!(!needs_privileged_start(true));
    }

    #[test]
    fn start_failure_text_cases() {
        let out = |code: i32, err: &str| std::process::Output {
            status: std::process::ExitStatus::from_raw(code << 8),
            stdout: vec![],
            stderr: err.as_bytes().to_vec(),
        };
        let d = tempfile::tempdir().unwrap();
        let log = d.path().join("q.log");
        let log = log.to_str().unwrap();
        assert_eq!(start_failure_text(&out(0, "noise"), log), None);
        assert_eq!(
            start_failure_text(&out(1, "boom"), log).as_deref(),
            Some("boom")
        );
        let none = start_failure_text(&out(1, "  "), log).unwrap();
        assert!(
            none.contains("printed nothing") && none.ends_with("(empty)"),
            "{none}"
        );
        let lines: Vec<String> = (1..=25).map(|i| format!("l{i}")).collect();
        std::fs::write(log, lines.join("\n")).unwrap();
        let t = start_failure_text(&out(1, ""), log).unwrap();
        assert!(t.ends_with("l6\nl7\nl8\nl9\nl10\nl11\nl12\nl13\nl14\nl15\nl16\nl17\nl18\nl19\nl20\nl21\nl22\nl23\nl24\nl25"), "{t}");
        assert!(!t.contains("l5\n"), "{t}");
    }

    #[tokio::test]
    async fn monitor_ready_when_qmp_answers_while_qemu_runs() {
        let d = run_dir_for_tests();
        let mut child = fake_qemu("lt-ready");
        let sock = d.join("lt-ready.qmp");
        let _ = std::fs::remove_file(&sock);
        let l = tokio::net::UnixListener::bind(&sock).unwrap();
        tokio::spawn(async move {
            use tokio::io::AsyncWriteExt;
            if let Ok((mut s, _)) = l.accept().await {
                let _ = s.write_all(b"{\"QMP\": {}}\n").await;
                tokio::time::sleep(Duration::from_secs(2)).await;
            }
        });
        let r = QemuManager::wait_monitor("lt-ready", &sock).await;
        let _ = child.kill();
        let _ = child.wait();
        assert_eq!(r, Ok(()));
    }

    #[tokio::test]
    async fn monitor_reports_a_qemu_that_exits_before_it_answers() {
        let d = run_dir_for_tests();
        let mut child = fake_qemu("lt-exit");
        std::fs::write(qemu_log("lt-exit"), "first\nqemu: vfio DMA error\n\n").unwrap();
        let killer = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(400)).await;
            let _ = child.kill();
            let _ = child.wait();
        });
        let r = QemuManager::wait_monitor("lt-exit", &d.join("none.qmp")).await;
        killer.await.unwrap();
        assert_eq!(
            r,
            Err("QEMU exited during start: qemu: vfio DMA error".to_string())
        );
    }

    fn lt_vm(id: &str, disk: &std::path::Path) -> QemuVm {
        QemuVm {
            id: id.into(),
            name: id.into(),
            memory: 256,
            cpus: 1,
            disk_path: disk.to_path_buf(),
            disk_size: 1,
            status: VmStatus::Stopped,
            _pid: None,
            hypervisor: VmHypervisor::Qemu,
            architecture: horcrux_common::VmArchitecture::X86_64,
            display: Default::default(),
            hardware: Default::default(),
            disks: Vec::new(),
        }
    }

    #[tokio::test]
    async fn failed_isolated_attempt_is_undone() {
        let d = run_dir_for_tests().join("undo");
        std::fs::create_dir_all(&d).unwrap();
        let disk = d.join("u.qcow2");
        let mut child = fake_qemu("lt-undo");
        let vm = lt_vm("lt-undo", &disk);
        let rt = super::super::display::DisplayRuntime {
            protocol: horcrux_common::DisplayProtocol::Vnc,
            vnc_port: None,
            spice_port: None,
            spice_listen: None,
            password: None,
            serial_socket: d.join("u.serial"),
            serial_log: d.join("u.serial.log"),
            qmp_socket: d.join("u.qmp"),
            dbus_display: false,
            guest_tools_port: None,
            guest_tools_socket: None,
            guest_tools_iso: None,
            frame_ring: None,
            frame_ring_mib: 0,
            dbus_audio: false,
            guest_phys_bits: None,
        };
        let leftovers = [
            rt.serial_socket.clone(),
            rt.qmp_socket.clone(),
            super::super::display::DisplayRuntime::qga_socket(&disk),
            super::super::display::DisplayRuntime::guest_tools_socket_path(&disk),
        ];
        for f in &leftovers {
            std::fs::write(f, b"x").unwrap();
        }
        QemuManager::undo_isolated_attempt(&vm, &rt).await;
        assert!(!std::path::Path::new(&pidfile("lt-undo")).exists());
        for f in &leftovers {
            assert!(!f.exists(), "{f:?} left behind");
        }
        let mut gone = false;
        for _ in 0..100 {
            if let Ok(Some(st)) = child.try_wait() {
                assert_eq!(st.signal(), Some(9), "QEMU is killed, not asked");
                gone = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        if !gone {
            let _ = child.kill();
            let _ = child.wait();
        }
        assert!(gone, "the half-started QEMU was left running");
    }

    #[tokio::test]
    async fn isolated_launch_reports_an_unwritable_qemu_log() {
        run_dir_for_tests();
        // the VM id puts the log in a directory that does not exist
        let vm = lt_vm("no-such-dir/x", std::path::Path::new("/vms/x.qcow2"));
        let prep = super::super::isolation::Prepared {
            account: super::super::isolation::Account { uid: 1, gid: 1 },
            args: vec![],
            fds: vec![],
            memlock_bytes: None,
            grants: vec![],
        };
        let rt = super::super::display::DisplayRuntime {
            protocol: horcrux_common::DisplayProtocol::Vnc,
            vnc_port: None,
            spice_port: None,
            spice_listen: None,
            password: None,
            serial_socket: "/vms/x.serial".into(),
            serial_log: "/vms/x.serial.log".into(),
            qmp_socket: "/vms/x.qmp".into(),
            dbus_display: false,
            guest_tools_port: None,
            guest_tools_socket: None,
            guest_tools_iso: None,
            frame_ring: None,
            frame_ring_mib: 0,
            dbus_audio: false,
            guest_phys_bits: None,
        };
        let r = QemuManager::launch_isolated(&vm, "qemu-system-x86_64", &prep, &rt, &[]).await;
        let e = r.expect_err("a VM whose log cannot be opened must not start");
        assert!(e.starts_with("cannot open the QEMU log"), "{e}");
    }
}

/// The start and stop of a VM through the root helper (the API runs without root): a stand-in helper on a socket of the test's own
/// records what it is asked and answers as told, so the calls, the refusal rule, the undo of a half-done start and the time limits
/// of a stop are pinned without a real helper or root. (mutation gate vm-runtime shard 0, run 69800)
#[cfg(test)]
mod helper_path_tests {
    use super::*;
    use horcrux_helper::client::Backend;
    use horcrux_helper::proto::{self, Code, Op};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    /// Per-test runtime directory (pidfile, QEMU log) on this test thread.
    fn run_dir() -> tempfile::TempDir {
        let d = tempfile::tempdir().unwrap();
        TEST_RUN_DIR.with(|c| *c.borrow_mut() = Some(d.path().to_string_lossy().into_owned()));
        d
    }

    /// A helper that answers every request with `code` and `message` and records the operations it was asked for.
    struct StandIn {
        backend: Backend,
        seen: Arc<Mutex<Vec<Op>>>,
        _dir: tempfile::TempDir,
    }

    fn stand_in(code: Code, message: &'static str, data: serde_json::Value) -> StandIn {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("helper.sock");
        let l = std::os::unix::net::UnixListener::bind(&path).unwrap();
        let seen: Arc<Mutex<Vec<Op>>> = Default::default();
        let log = seen.clone();
        std::thread::spawn(move || {
            while let Ok((mut s, _)) = l.accept() {
                if let Ok(Some(req)) = proto::read_frame(&mut s) {
                    log.lock().unwrap().push(req.call);
                    let reply = proto::Reply {
                        id: req.id,
                        code,
                        message: message.to_string(),
                        data: data.clone(),
                    };
                    let _ = proto::write_frame(&mut s, &reply);
                }
            }
        });
        StandIn {
            backend: Backend::Socket(path),
            seen,
            _dir: dir,
        }
    }

    fn vm_named(id: &str, dir: &std::path::Path) -> QemuVm {
        QemuVm {
            id: id.into(),
            name: id.into(),
            memory: 256,
            cpus: 1,
            disk_path: dir.join(format!("{id}.qcow2")),
            disk_size: 1,
            status: VmStatus::Running,
            _pid: None,
            hypervisor: VmHypervisor::Qemu,
            architecture: horcrux_common::VmArchitecture::X86_64,
            display: Default::default(),
            hardware: Default::default(),
            disks: Vec::new(),
        }
    }

    fn runtime_in(dir: &std::path::Path) -> super::super::display::DisplayRuntime {
        super::super::display::DisplayRuntime {
            protocol: horcrux_common::DisplayProtocol::Vnc,
            vnc_port: None,
            spice_port: None,
            spice_listen: None,
            password: None,
            serial_socket: dir.join("x.serial"),
            serial_log: dir.join("x.serial.log"),
            qmp_socket: dir.join("x.qmp"),
            dbus_display: false,
            guest_tools_port: None,
            guest_tools_socket: None,
            guest_tools_iso: None,
            frame_ring: None,
            frame_ring_mib: 0,
            dbus_audio: false,
            guest_phys_bits: None,
        }
    }

    /// A process whose argv[0] says qemu, recorded in the VM's pidfile.
    #[allow(clippy::zombie_processes)] // every caller kills and waits for it
    fn qemu_like(vm_id: &str, script: &str) -> std::process::Child {
        use std::os::unix::process::CommandExt;
        let child = std::process::Command::new("sh")
            .arg0("qemu-fake")
            .args(["-c", script])
            .spawn()
            .unwrap();
        std::fs::write(pidfile(vm_id), child.id().to_string()).unwrap();
        for _ in 0..100 {
            if QemuManager::process_running(vm_id) {
                // let sh install its trap before a signal arrives
                std::thread::sleep(Duration::from_millis(200));
                return child;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        panic!("the stand-in QEMU did not start");
    }

    /// A command line the helper's parser accepts (it refuses an empty one).
    fn qemu_args() -> Vec<String> {
        vec!["-name".to_string(), "hp".to_string()]
    }

    fn reap(mut c: std::process::Child) {
        let _ = c.kill();
        let _ = c.wait();
    }

    // ---- launch -------------------------------------------------------------------------------------------------------

    #[tokio::test]
    async fn the_helper_is_asked_to_launch_and_its_no_is_a_refusal_only_for_policy() {
        let d = run_dir();
        let vm = vm_named("hp-refuse", d.path());
        let rt = runtime_in(d.path());
        let args = vec!["-name".to_string(), "hp-refuse".to_string()];
        for (code, refusal) in [
            (Code::Refused, true),
            (Code::NeedsRoot, true),
            (Code::Failed, false),
            (Code::Malformed, false),
            (Code::Denied, false),
        ] {
            let h = stand_in(code, "no thanks", serde_json::Value::Null);
            let e = match QemuManager::launch_via_helper(&h.backend, &vm, "/bin/sh", &args, &rt)
                .await
            {
                Ok(()) => panic!("{code:?}: a helper that says no must fail the start"),
                Err(e) => e,
            };
            assert_eq!(e.refusal, refusal, "{code:?}");
            assert_eq!(e.message, "no thanks", "{code:?}");
            let seen = h.seen.lock().unwrap().clone();
            assert_eq!(seen.len(), 1, "{code:?}: one launch, no retry");
            match &seen[0] {
                Op::VmLaunch {
                    vm_id,
                    binary,
                    args: a,
                } => {
                    assert_eq!(vm_id.as_str(), "hp-refuse");
                    assert_eq!(binary.as_str(), "/bin/sh");
                    assert_eq!(a, &args);
                }
                other => panic!("asked for {other:?}"),
            }
        }
    }

    #[tokio::test]
    async fn a_helper_that_does_not_answer_is_not_a_policy_refusal() {
        let d = run_dir();
        let vm = vm_named("hp-silent", d.path());
        let rt = runtime_in(d.path());
        let nobody = Backend::Socket(d.path().join("no-helper.sock"));
        let e = QemuManager::launch_via_helper(&nobody, &vm, "/bin/sh", &[], &rt)
            .await
            .expect_err("no helper, no start");
        assert!(!e.refusal, "an API fault is not a fact about the policy");
        assert!(e.message.contains("does not answer"), "{}", e.message);
    }

    #[tokio::test]
    async fn a_program_that_is_not_installed_is_reported_before_the_helper_is_asked() {
        let d = run_dir();
        let vm = vm_named("hp-nobin", d.path());
        let rt = runtime_in(d.path());
        let h = stand_in(Code::Ok, "", serde_json::Value::Null);
        let e = QemuManager::launch_via_helper(&h.backend, &vm, "no-such-qemu-xyzzy", &[], &rt)
            .await
            .expect_err("nothing to run");
        assert!(!e.refusal);
        assert!(
            e.message.contains("no-such-qemu-xyzzy is not installed"),
            "{}",
            e.message
        );
        assert!(h.seen.lock().unwrap().is_empty());
        // an id the protocol refuses never reaches the helper either
        let bad = vm_named("not a valid id", d.path());
        let e = QemuManager::launch_via_helper(&h.backend, &bad, "/bin/sh", &[], &rt)
            .await
            .expect_err("bad id");
        assert!(!e.refusal);
        assert!(h.seen.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_launch_is_done_when_the_helper_says_ok_and_the_monitor_answers() {
        let d = run_dir();
        let vm = vm_named("hp-up", d.path());
        let rt = runtime_in(d.path());
        let qemu = qemu_like("hp-up", "sleep 60");
        let l = tokio::net::UnixListener::bind(&rt.qmp_socket).unwrap();
        tokio::spawn(async move {
            use tokio::io::AsyncWriteExt;
            if let Ok((mut s, _)) = l.accept().await {
                let _ = s.write_all(b"{\"QMP\": {}}\n").await;
                tokio::time::sleep(Duration::from_secs(2)).await;
            }
        });
        let h = stand_in(Code::Ok, "", serde_json::json!({}));
        let r = QemuManager::launch_via_helper(&h.backend, &vm, "/bin/sh", &qemu_args(), &rt).await;
        reap(qemu);
        assert!(r.is_ok(), "{:?}", r.err().map(|e| e.message));
        assert_eq!(h.seen.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn a_qemu_that_dies_after_the_helper_started_it_fails_the_launch_with_its_log() {
        let d = run_dir();
        let vm = vm_named("hp-dies", d.path());
        let rt = runtime_in(d.path());
        std::fs::write(qemu_log("hp-dies"), "first\nqemu: vfio DMA error\n\n").unwrap();
        let qemu = qemu_like("hp-dies", "sleep 60");
        let killer = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(400)).await;
            reap(qemu);
        });
        let h = stand_in(Code::Ok, "", serde_json::json!({}));
        let r = QemuManager::launch_via_helper(&h.backend, &vm, "/bin/sh", &qemu_args(), &rt).await;
        killer.await.unwrap();
        let e = r.expect_err("a QEMU that is gone is not a start");
        assert!(!e.refusal);
        assert_eq!(e.message, "QEMU exited during start: qemu: vfio DMA error");
    }

    // ---- undo of a launch that failed half way -----------------------------------------------------------------------

    #[tokio::test]
    async fn a_failed_launch_is_undone_by_stopping_that_vm_in_the_helper() {
        let d = run_dir();
        let vm = vm_named("hp-undo", d.path());
        let h = stand_in(Code::Ok, "", serde_json::json!({}));
        QemuManager::undo_via_helper(&h.backend, &vm).await;
        let seen = h.seen.lock().unwrap().clone();
        assert_eq!(
            seen,
            vec![Op::VmStop {
                vm_id: proto::VmId::new("hp-undo").unwrap(),
                term_grace_ms: 500,
                kill_grace_ms: 5_000,
            }]
        );
    }

    #[tokio::test]
    async fn the_undo_never_fails_the_caller_and_never_asks_for_an_invalid_id() {
        let d = run_dir();
        // the helper fails: the undo is best effort, the start error stays the one that is reported
        let h = stand_in(Code::Failed, "busy", serde_json::Value::Null);
        QemuManager::undo_via_helper(&h.backend, &vm_named("hp-undo2", d.path())).await;
        assert_eq!(h.seen.lock().unwrap().len(), 1);
        // no helper at all
        let nobody = Backend::Socket(d.path().join("none.sock"));
        QemuManager::undo_via_helper(&nobody, &vm_named("hp-undo3", d.path())).await;
        // an id the protocol refuses: nothing is sent
        let h = stand_in(Code::Ok, "", serde_json::Value::Null);
        QemuManager::undo_via_helper(&h.backend, &vm_named("not valid", d.path())).await;
        assert!(h.seen.lock().unwrap().is_empty());
    }

    // ---- the helper call itself ---------------------------------------------------------------------------------------

    #[tokio::test]
    async fn helper_calls_return_what_the_helper_answered() {
        // The in-process backend (a root API) answers a ping with data.
        if !horcrux_helper::client::is_remote() {
            let a = helper_call(Op::Ping {}).await.unwrap();
            assert_eq!(a["pong"], true, "{a}");
            let b = helper_call_within(Op::Ping {}, Duration::from_secs(5))
                .await
                .unwrap();
            assert_eq!(b["pong"], true, "{b}");
        }
        let h = stand_in(Code::Ok, "", serde_json::json!({"account": "hxvm-7"}));
        let r = helper_call_on(&h.backend, Op::Ping {}, Duration::from_secs(5))
            .await
            .unwrap();
        assert_eq!(r["account"], "hxvm-7");
        let h = stand_in(Code::Failed, "disk full", serde_json::Value::Null);
        let e = helper_call_on(&h.backend, Op::Ping {}, Duration::from_secs(5))
            .await
            .unwrap_err();
        assert!(
            matches!(&e, horcrux_common::Error::System(m) if m == "disk full"),
            "{e}"
        );
    }

    #[test]
    fn programs_are_found_on_path_and_absolute_ones_stay() {
        assert_eq!(absolute_program("/opt/x/qemu"), Some("/opt/x/qemu".into()));
        let sh = absolute_program("sh").expect("sh is on PATH");
        assert!(sh.starts_with('/') && sh.ends_with("/sh"), "{sh}");
        assert!(std::path::Path::new(&sh).is_file(), "{sh}");
        assert_eq!(absolute_program("no-such-program-xyzzy"), None);
    }

    // ---- decisions of the start ---------------------------------------------------------------------------------------

    #[test]
    fn the_frame_ring_is_made_only_when_asked_for_and_not_without_root() {
        assert_eq!(frame_ring_plan(false, false), FrameRingPlan::Off);
        assert_eq!(frame_ring_plan(false, true), FrameRingPlan::Off);
        assert_eq!(frame_ring_plan(true, true), FrameRingPlan::NotWithHelper);
        assert_eq!(frame_ring_plan(true, false), FrameRingPlan::Create);
    }

    #[test]
    fn macvtap_nics_are_refused_without_root_only_when_there_are_any() {
        assert!(!helper_mode_refuses_macvtap(0));
        assert!(helper_mode_refuses_macvtap(1));
        assert!(helper_mode_refuses_macvtap(3));
    }

    // ---- the time limits of a stop ------------------------------------------------------------------------------------

    #[test]
    fn the_helper_stop_gets_both_grace_periods_and_thirty_seconds() {
        let (op, budget) =
            helper_stop_request("hp-stop", Duration::from_secs(10), Duration::from_secs(5))
                .unwrap();
        assert_eq!(budget, Duration::from_secs(45));
        assert_eq!(
            op,
            Op::VmStop {
                vm_id: proto::VmId::new("hp-stop").unwrap(),
                term_grace_ms: 10_000,
                kill_grace_ms: 5_000,
            }
        );
        // a long grace is capped at the protocol's ten minutes, the wait for the answer is not
        let (op, budget) = helper_stop_request(
            "hp-stop",
            Duration::from_secs(900),
            Duration::from_millis(1_500),
        )
        .unwrap();
        assert_eq!(budget, Duration::from_millis(931_500));
        assert_eq!(
            op,
            Op::VmStop {
                vm_id: proto::VmId::new("hp-stop").unwrap(),
                term_grace_ms: 600_000,
                kill_grace_ms: 1_500,
            }
        );
        let e = helper_stop_request("no good", Duration::ZERO, Duration::ZERO).unwrap_err();
        assert!(matches!(e, horcrux_common::Error::Validation(_)), "{e}");
    }

    #[tokio::test]
    async fn a_qemu_that_ignores_sigterm_is_killed_and_gone_when_stop_answers() {
        let d = run_dir();
        let vm = vm_named("hp-deaf", d.path());
        let qemu = qemu_like("hp-deaf", "trap '' TERM; while :; do sleep 0.05; done");
        let pid = qemu.id();
        let t = Instant::now();
        let r = QemuManager::new()
            .stop_vm_within(&vm, Duration::from_millis(400), Duration::from_secs(10))
            .await;
        // checked BEFORE the test cleans up after itself: a stop that reports success while QEMU still runs is the fault
        let alive = pid_alive(pid);
        let took = t.elapsed();
        reap(qemu);
        r.unwrap();
        assert!(!alive, "success was reported while QEMU still ran");
        assert!(
            took >= Duration::from_millis(400),
            "SIGKILL before the SIGTERM grace ran out: {took:?}"
        );
        assert!(took < Duration::from_secs(8), "{took:?}");
        assert!(!std::path::Path::new(&pidfile("hp-deaf")).exists());
    }

    #[tokio::test]
    async fn a_qemu_that_ends_in_time_after_sigterm_is_not_killed() {
        let d = run_dir();
        let vm = vm_named("hp-slow", d.path());
        let marker = d.path().join("clean-exit");
        let script = format!(
            "trap 'sleep 0.7; touch {}; exit 0' TERM; while :; do sleep 0.05; done",
            marker.display()
        );
        let qemu = qemu_like("hp-slow", &script);
        let r = QemuManager::new()
            .stop_vm_within(&vm, Duration::from_secs(5), Duration::from_secs(5))
            .await;
        reap(qemu);
        r.unwrap();
        assert!(marker.exists(), "a QEMU that was ending was killed anyway");
    }

    #[tokio::test]
    async fn a_qemu_that_needs_longer_than_the_grace_is_killed_before_it_finishes() {
        let d = run_dir();
        let vm = vm_named("hp-late", d.path());
        let marker = d.path().join("clean-exit");
        let script = format!(
            "trap 'sleep 1.5; touch {}; exit 0' TERM; while :; do sleep 0.05; done",
            marker.display()
        );
        let qemu = qemu_like("hp-late", &script);
        let pid = qemu.id();
        let r = QemuManager::new()
            .stop_vm_within(&vm, Duration::from_millis(300), Duration::from_secs(10))
            .await;
        let alive = pid_alive(pid);
        reap(qemu);
        r.unwrap();
        assert!(!alive);
        assert!(!marker.exists(), "the grace period was not kept");
    }

    #[tokio::test]
    async fn a_hung_qemu_is_gone_when_stop_answers() {
        let d = run_dir();
        let vm = vm_named("hp-hung", d.path());
        let qemu = qemu_like("hp-hung", "while :; do sleep 0.05; done");
        let pid = qemu.id();
        use nix::sys::signal::{kill, Signal};
        kill(nix::unistd::Pid::from_raw(pid as i32), Signal::SIGSTOP).unwrap();
        let r = QemuManager::new()
            .stop_vm_within(&vm, Duration::from_millis(300), Duration::from_secs(10))
            .await;
        let alive = pid_alive(pid);
        reap(qemu);
        r.unwrap();
        assert!(!alive, "a hung QEMU must be really gone before 'stopped'");
    }

    #[tokio::test]
    async fn a_pidfile_that_names_something_else_is_never_signalled() {
        // A stale pidfile whose number now belongs to another program: stopping the VM must not touch it.
        use std::os::unix::process::CommandExt;
        let d = run_dir();
        let vm = vm_named("hp-stale", d.path());
        let mut other = std::process::Command::new("sleep")
            .arg0("not-a-vm")
            .arg("60")
            .spawn()
            .unwrap();
        std::fs::write(pidfile("hp-stale"), other.id().to_string()).unwrap();
        let r = QemuManager::new()
            .stop_vm_within(&vm, Duration::from_millis(300), Duration::from_secs(2))
            .await;
        let alive = pid_alive(other.id());
        let _ = other.kill();
        let _ = other.wait();
        r.unwrap();
        assert!(alive, "a process that is not this VM's QEMU was killed");
    }
}
