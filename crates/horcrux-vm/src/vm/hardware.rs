//! VM hardware edits and power actions beyond start/stop: Proxmox `qm set`
//! (name, CPUs, memory, network cards, CD-ROM, boot order), live CD-ROM
//! media changes, and `qm shutdown` / `qm reboot` / `qm reset`.
use super::display::{qmp_command, qmp_command_within, DisplayRuntime};
use super::{qemu, QemuManager, VmManager};
use horcrux_common::power_ops::{PowerGuard, PowerKind};
use horcrux_common::{Error, Result, VmConfig, VmHardware, VmHypervisor, VmStatus};
use serde::{Deserialize, Serialize};
use std::time::Duration;

/// A random locally administered unicast MAC (`x2:..`, like Proxmox's
/// generated addresses: never collides with a vendor-assigned one).
pub fn generate_mac() -> String {
    use rand::Rng;
    let mut b = [0u8; 6];
    rand::thread_rng().fill(&mut b);
    b[0] = (b[0] & 0xfc) | 0x02;
    b.iter()
        .map(|x| format!("{x:02x}"))
        .collect::<Vec<_>>()
        .join(":")
}

/// Validate a VM's hardware, normalize its MAC addresses and generate the
/// missing ones. Hardware settings exist for QEMU VMs only; an LXD/Incus VM
/// with any of them is refused rather than silently ignoring them.
pub fn prepare_hardware(config: &mut VmConfig) -> Result<()> {
    if config.hypervisor != VmHypervisor::Qemu && config.hardware != VmHardware::default() {
        return Err(Error::Validation(
            "Network cards, CD-ROM, boot order, CPU type, chipset, firmware and TPM are \
             QEMU VM settings; LXD/Incus VMs get them from the LXD/Incus profile"
                .into(),
        ));
    }
    config
        .hardware
        .validate_for(&config.architecture, config.cpus)
        .map_err(Error::Validation)?;
    horcrux_common::pci_layout::check(
        &config.hardware,
        &config.disks,
        config.architecture == horcrux_common::VmArchitecture::X86_64,
    )
    .map_err(Error::Validation)?;
    let mut used: Vec<String> = Vec::new();
    for nic in &mut config.hardware.nets {
        if let Some(m) = &nic.mac {
            let m = horcrux_common::normalize_mac(m).map_err(Error::Validation)?;
            used.push(m.clone());
            nic.mac = Some(m);
        }
    }
    // USB ids are stored lower-case, 4 digits: QEMU device ids derive from them.
    super::devices::normalize_usb(&mut config.hardware.usb)?;
    super::advanced::prepare(config)?;
    for nic in &mut config.hardware.nets {
        if nic.mac.is_none() {
            let mut m = generate_mac();
            while used.contains(&m) {
                m = generate_mac();
            }
            used.push(m.clone());
            nic.mac = Some(m);
        }
    }
    Ok(())
}

/// `PUT /api/vms/:id/config`: the fields to change (absent = keep).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct VmConfigUpdate {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub cpus: Option<u32>,
    /// MB
    #[serde(default)]
    pub memory: Option<u64>,
    #[serde(default)]
    pub hardware: Option<VmHardware>,
}

impl VmManager {
    /// Change a VM's name, CPUs, memory and hardware (`qm set`). Only the
    /// name and the CD-ROM can change while the VM runs; everything else
    /// needs it stopped and applies at the next start.
    pub async fn update_config(&self, id: &str, upd: VmConfigUpdate) -> Result<VmConfig> {
        self.ensure_writable_sandbox_base(id).await?;
        let cdrom_live = {
            let mut vms = self.vms.write().await;
            self.hydrate(&mut vms, id).await?;
            let vm = vms
                .get_mut(id)
                .ok_or_else(|| Error::VmNotFound(id.to_string()))?;
            let running = vm.hypervisor == VmHypervisor::Qemu
                && QemuManager::process_running(&vm.id)
                || vm.hypervisor != VmHypervisor::Qemu && vm.status == VmStatus::Running;

            let mut next = vm.to_config();
            if let Some(name) = &upd.name {
                let name = name.trim();
                if name.is_empty() || name.len() > 128 {
                    return Err(Error::Validation("name must be 1-128 characters".into()));
                }
                next.name = name.to_string();
            }
            if let Some(c) = upd.cpus {
                if !(1..=512).contains(&c) {
                    return Err(Error::Validation("cpus must be 1-512".into()));
                }
                next.cpus = c;
            }
            if let Some(m) = upd.memory {
                if m < 16 {
                    return Err(Error::Validation("memory must be at least 16 MB".into()));
                }
                next.memory = m;
            }
            if let Some(hw) = &upd.hardware {
                next.hardware = hw.clone();
                // Server-managed: a client replacing the hardware (even one
                // that never heard of the field) cannot make the VM forget
                // that its TPM holds state.
                next.hardware.tpm_state_expected = vm.hardware.tpm_state_expected;
                // Likewise the edits waiting for the next start.
                next.hardware.adv.pending = vm.hardware.adv.pending.clone();
            }
            prepare_hardware(&mut next)?;

            if vm.hypervisor != VmHypervisor::Qemu
                && (next.cpus != vm.cpus || next.memory != vm.memory)
            {
                return Err(Error::Validation(
                    "CPU and memory of LXD/Incus VMs are managed by LXD/Incus".into(),
                ));
            }
            // A locked VM changes nothing but its lock.
            if vm.hardware.adv.lock.is_some() && next.hardware.adv.lock.is_some() {
                return Err(Error::Conflict(format!(
                    "VM {id} is locked: unlock it before changing its configuration"
                )));
            }
            let mut hw_without_cdrom = next.hardware.clone();
            hw_without_cdrom.cdrom = vm.hardware.cdrom.clone();
            // protection, lock and hookscript apply at once, even while running
            hw_without_cdrom.adv.protection = vm.hardware.adv.protection;
            hw_without_cdrom.adv.lock = vm.hardware.adv.lock.clone();
            hw_without_cdrom.adv.hookscript = vm.hardware.adv.hookscript.clone();
            // remote play is host-side (forwards, relay, Wake-on-LAN): live
            hw_without_cdrom.adv.remote_play = vm.hardware.adv.remote_play.clone();
            let cold_change =
                next.cpus != vm.cpus || next.memory != vm.memory || hw_without_cdrom != vm.hardware;
            if running && cold_change {
                return Err(Error::Conflict(
                    "Stop the VM before changing CPUs, memory, network cards or boot order \
                     (the name and the CD-ROM can change while it runs)"
                        .into(),
                ));
            }
            let cdrom_changed = next.hardware.cdrom != vm.hardware.cdrom;
            if running && cdrom_changed {
                // Insert/eject in the running QEMU first; only record the
                // new medium once QEMU took it.
                Some((vm.disk_path.clone(), next.hardware.cdrom.clone()))
            } else {
                vm.name = next.name;
                vm.cpus = next.cpus;
                vm.memory = next.memory;
                vm.hardware = next.hardware;
                let config = vm.to_config();
                if let Some(db) = &self.db {
                    db.update_vm(&config).await?;
                }
                return Ok(config);
            }
        };
        let (disk, iso) = cdrom_live.expect("live CD-ROM change");
        change_medium(&disk, iso.as_deref()).await?;
        let mut vms = self.vms.write().await;
        let vm = vms
            .get_mut(id)
            .ok_or_else(|| Error::VmNotFound(id.to_string()))?;
        if let Some(name) = upd.name {
            vm.name = name.trim().to_string();
        }
        vm.hardware.cdrom = iso;
        let config = vm.to_config();
        if let Some(db) = &self.db {
            db.update_vm(&config).await?;
        }
        Ok(config)
    }

    /// Clone of a QEMU VM's runtime handle, for actions that must not hold
    /// the VM map's lock while they wait for the guest.
    pub(super) async fn qemu_vm(&self, id: &str) -> Result<qemu::QemuVm> {
        let mut vms = self.vms.write().await;
        self.hydrate(&mut vms, id).await?;
        let vm = vms
            .get(id)
            .ok_or_else(|| Error::VmNotFound(id.to_string()))?;
        if vm.hypervisor != VmHypervisor::Qemu {
            return Err(Error::Validation(
                "This action is for QEMU VMs; use Stop/Start for LXD/Incus VMs".into(),
            ));
        }
        Ok(vm.clone())
    }

    /// The VM's guest-agent socket (`<disk>.qga.sock`), or `None` when the VM
    /// has no guest agent channel (QEMU VMs only).
    pub async fn guest_agent_socket(&self, id: &str) -> Result<Option<std::path::PathBuf>> {
        let vm = self.qemu_vm(id).await?;
        Ok(vm
            .hardware
            .guest_agent
            .then(|| DisplayRuntime::qga_socket(&vm.disk_path)))
    }

    /// Wait up to `timeout` for the guest to power the VM off by itself
    /// (hibernate, or any guest-initiated shutdown). `Ok(true)` once QEMU has
    /// exited and the VM is recorded as stopped; `Ok(false)` when it is still
    /// running at the deadline.
    pub async fn wait_guest_poweroff(&self, id: &str, timeout: Duration) -> Result<bool> {
        let vm = self.qemu_vm(id).await?;
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            if !QemuManager::process_running(&vm.id) && qemu::vm_live_pids(&vm).is_empty() {
                qemu::cleanup_after_exit(&vm).await;
                self.record_status(id, VmStatus::Stopped).await?;
                return Ok(true);
            }
            if tokio::time::Instant::now() >= deadline {
                return Ok(false);
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    }

    pub async fn record_status(&self, id: &str, status: VmStatus) -> Result<VmConfig> {
        let mut vms = self.vms.write().await;
        let vm = vms
            .get_mut(id)
            .ok_or_else(|| Error::VmNotFound(id.to_string()))?;
        vm.status = status;
        let config = vm.to_config();
        if let Some(db) = &self.db {
            db.update_vm(&config).await?;
        }
        Ok(config)
    }

    /// The guest powered off: wait for the REAL end of its QEMU (a process
    /// that is still closing its disks counts as running: the start's guard
    /// refuses a second QEMU next to it), with progress, a stated limit and
    /// a clear answer when it does not end. Only then is the VM recorded as
    /// stopped. Force off (or `force`) kills what is left.
    async fn finish_exit(
        &self,
        id: &str,
        vm: &qemu::QemuVm,
        force: bool,
        guard: &PowerGuard,
    ) -> Result<VmConfig> {
        self.finish_exit_within(id, vm, force, guard, exit_wait_limit())
            .await
    }

    async fn finish_exit_within(
        &self,
        id: &str,
        vm: &qemu::QemuVm,
        force: bool,
        guard: &PowerGuard,
        limit: Duration,
    ) -> Result<VmConfig> {
        let started = tokio::time::Instant::now();
        let r = loop {
            let left = limit.saturating_sub(started.elapsed());
            let step = left.min(Duration::from_secs(1));
            match qemu::wait_vm_exited(vm, step, &|_, _| {}).await {
                Ok(()) => break Ok(()),
                Err(e) => {
                    if guard.cancelled() {
                        return Err(Error::Conflict(format!(
                            "VM {id}: cancelled, Force off was requested"
                        )));
                    }
                    guard.phase(
                        &format!(
                            "the guest powered off; waiting for QEMU (process {}) to close the disks, {} s left",
                            e.pids.iter().map(|p| p.to_string()).collect::<Vec<_>>().join(", "),
                            left.as_secs()
                        ),
                        Some(left),
                    );
                    if left.is_zero() {
                        break Err(e);
                    }
                }
            }
        };
        if let Err(e) = r {
            if force {
                tracing::warn!(
                    "VM {id}: QEMU {:?} still ending after {} s, killing it",
                    e.pids,
                    limit.as_secs()
                );
                guard.phase("QEMU did not end, forcing it off", None);
                return self.stop_vm_unguarded(id).await;
            }
            return Err(Error::Conflict(format!(
                "VM {id} is still shutting down: QEMU process {} has not ended after {} s and still \
                 has the disk open. Nothing was started. Force off? (Force off kills it now: the Force off button, `horcrux vm stop {id}`, or `horcrux vm restart {id} --force`.)",
                e.pids.iter().map(|p| p.to_string()).collect::<Vec<_>>().join(", "),
                limit.as_secs(),
                id = id
            )));
        }
        qemu::cleanup_after_exit(vm).await;
        self.record_status(id, VmStatus::Stopped).await
    }

    /// Clean shutdown (`qm shutdown`): ACPI power button, then wait up to
    /// `timeout` for the guest to power off. If it doesn't, `force` stops
    /// it like Stop does; otherwise the VM keeps running and Conflict says
    /// so. Success means the QEMU process is gone.
    pub async fn shutdown_vm(&self, id: &str, timeout: Duration, force: bool) -> Result<VmConfig> {
        let guard = self.power_guard(id, PowerKind::Shutdown).await?;
        self.shutdown_unguarded(id, timeout, force, &guard).await
    }

    async fn shutdown_unguarded(
        &self,
        id: &str,
        timeout: Duration,
        force: bool,
        guard: &PowerGuard,
    ) -> Result<VmConfig> {
        let vm = self.qemu_vm(id).await?;
        super::advanced::check_unlocked(id, &vm.hardware.adv, "shut it down")?;
        if !QemuManager::process_running(&vm.id) {
            return Err(Error::Conflict(format!("VM {id} is not running")));
        }
        super::advanced::run_hook_lenient(&vm.hardware.adv, &vm.id, "pre-stop").await;
        guard.phase("sending the power button to the guest", None);
        let qmp = DisplayRuntime::qmp_socket(&vm.disk_path);
        let sent = qmp_command_within(
            &qmp,
            serde_json::json!({"execute": "system_powerdown"}),
            Duration::from_secs(8),
        )
        .await;
        if let Err(e) = sent {
            // QEMU does not answer: nothing was asked of the guest. With
            // `force` it is killed like Force off; otherwise say so.
            if !force {
                return Err(Error::Conflict(format!(
                    "VM {id}: QEMU does not answer ({e}); the VM is still running. Use Force off."
                )));
            }
        }
        guard.phase("waiting for the guest to power off", Some(timeout));
        let deadline = tokio::time::Instant::now() + timeout;
        while tokio::time::Instant::now() < deadline {
            if !QemuManager::process_running(&vm.id) {
                return self.finish_exit(id, &vm, force, guard).await;
            }
            if guard.cancelled() {
                return Err(Error::Conflict(format!(
                    "VM {id}: shut down cancelled, Force off was requested"
                )));
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        if !QemuManager::process_running(&vm.id) {
            return self.finish_exit(id, &vm, force, guard).await;
        }
        if force {
            tracing::warn!(
                "VM {id} did not power off within {}s, stopping it",
                timeout.as_secs()
            );
            guard.phase("the guest did not power off, forcing it off", None);
            return self.stop_vm_unguarded(id).await;
        }
        Err(Error::Conflict(format!(
            "VM {id} did not shut down within {} s (the guest ignored the ACPI power button); \
             it is still running. Use Force off to stop it now.",
            timeout.as_secs()
        )))
    }

    /// Reboot (`qm reboot`): clean shutdown, then start again, so pending
    /// hardware changes take effect. A guest that ignores the power button
    /// is NOT killed unless `force`: the reboot then fails after `timeout`
    /// with the VM still running, and the user decides (Force off / Reset).
    pub async fn reboot_vm(&self, id: &str, timeout: Duration, force: bool) -> Result<VmConfig> {
        let guard = self.power_guard(id, PowerKind::Reboot).await?;
        self.shutdown_unguarded(id, timeout, force, &guard).await?;
        if guard.cancelled() {
            return Err(Error::Conflict(format!(
                "VM {id}: reboot cancelled, Force off was requested"
            )));
        }
        guard.phase("starting the VM again", None);
        self.start_vm_unguarded(id).await
    }

    /// Hard reset (`qm reset`): like pressing the reset button.
    pub async fn reset_vm(&self, id: &str) -> Result<VmConfig> {
        let _guard = self.power_guard(id, PowerKind::Reset).await?;
        let vm = self.qemu_vm(id).await?;
        if !QemuManager::process_running(&vm.id) {
            return Err(Error::Conflict(format!("VM {id} is not running")));
        }
        qmp_command_within(
            &DisplayRuntime::qmp_socket(&vm.disk_path),
            serde_json::json!({"execute": "system_reset"}),
            Duration::from_secs(8),
        )
        .await?;
        Ok(vm.to_config())
    }

    /// Freeze a running QEMU VM's vCPUs (`qm suspend --skiplock`, QMP `stop`);
    /// memory and devices stay as they are. Undo with [`Self::resume_vm`].
    pub async fn pause_vm(&self, id: &str) -> Result<VmConfig> {
        let _guard = self.power_guard(id, PowerKind::Pause).await?;
        self.set_run_state(id, "stop", VmStatus::Paused).await
    }

    /// Continue a paused QEMU VM (QMP `cont`).
    pub async fn resume_vm(&self, id: &str) -> Result<VmConfig> {
        let _guard = self.power_guard(id, PowerKind::Resume).await?;
        self.set_run_state(id, "cont", VmStatus::Running).await
    }

    async fn set_run_state(&self, id: &str, command: &str, to: VmStatus) -> Result<VmConfig> {
        let mut vms = self.vms.write().await;
        self.hydrate(&mut vms, id).await?;
        let vm = vms
            .get_mut(id)
            .ok_or_else(|| Error::VmNotFound(id.to_string()))?;
        if vm.hypervisor != VmHypervisor::Qemu {
            return Err(Error::Conflict(format!(
                "pause/resume is for QEMU VMs; {id} is not one"
            )));
        }
        if !QemuManager::process_running(&vm.id) {
            return Err(Error::Conflict(format!("VM {id} is not running")));
        }
        qmp_command_within(
            &DisplayRuntime::qmp_socket(&vm.disk_path),
            serde_json::json!({ "execute": command }),
            Duration::from_secs(8),
        )
        .await?;
        vm.status = to;
        let config = vm.to_config();
        if let Some(db) = &self.db {
            db.update_vm(&config).await?;
        }
        Ok(config)
    }

    /// Add a new, empty disk to a stopped QEMU VM (`qm set --scsi1 local:32`):
    /// a qcow2 image of `size_gb` in the VM storage directory, attached on
    /// the given bus at the next start.
    pub async fn add_disk(&self, id: &str, spec: DiskSpec) -> Result<VmConfig> {
        self.ensure_writable_sandbox_base(id).await?;
        if QemuManager::process_running(id) {
            // A running VM: attached now when QEMU can take it, else kept
            // pending until its next start (see `pending.rs`).
            if spec.dir.is_some() || spec.rbd_pool.is_some() {
                return Err(Error::Conflict(
                    "Stop the VM before adding a disk on a storage pool".into(),
                ));
            }
            let next = self.qemu_vm(id).await?.all_disks().len();
            let set = std::collections::BTreeMap::from([(
                format!("disks.{next}"),
                serde_json::to_value(&spec).map_err(|e| Error::Validation(e.to_string()))?,
            )]);
            let r = self.apply_changes(id, set, false, None).await?;
            return r
                .config
                .ok_or_else(|| Error::System("no config in the result".into()));
        }
        self.add_disk_stopped(id, spec).await
    }

    /// `add_disk` for a stopped VM.
    pub(super) async fn add_disk_stopped(&self, id: &str, spec: DiskSpec) -> Result<VmConfig> {
        let mut vms = self.vms.write().await;
        self.hydrate(&mut vms, id).await?;
        let vm = vms
            .get_mut(id)
            .ok_or_else(|| Error::VmNotFound(id.to_string()))?;
        require_stopped_qemu(vm, "adding a disk")?;
        let disk = self.new_disk_image(vm, &spec).await?;
        let path = disk.path.clone();
        let mut disks = vm.all_disks();
        disks.push(disk);
        vm.disks = disks;
        let config = vm.to_config();
        if let Some(db) = &self.db {
            if let Err(e) = db.update_vm(&config).await {
                qemu::remove_disk_file(&path).await;
                vm.disks.pop();
                return Err(e);
            }
        }
        Ok(config)
    }

    /// Validate a new disk against the VM, pick its file name and create
    /// the (empty) image. The disk is NOT added to the VM.
    pub(super) async fn new_disk_image(
        &self,
        vm: &qemu::QemuVm,
        spec: &DiskSpec,
    ) -> Result<horcrux_common::VmDisk> {
        let id = vm.id.as_str();
        let mut disks = vm.all_disks();
        if disks.len() >= horcrux_common::MAX_VM_DISKS {
            return Err(Error::Validation(format!(
                "a VM can have at most {} disks",
                horcrux_common::MAX_VM_DISKS
            )));
        }
        if spec.size_gb == 0 || spec.size_gb > 65536 {
            return Err(Error::Validation("size must be 1-65536 GB".into()));
        }
        // The first free <id>-disk<N>.qcow2 (a removed disk's number may
        // be reused once its file is gone).
        if spec.storage.is_some() != (spec.dir.is_some() || spec.rbd_pool.is_some()) {
            return Err(Error::Validation(
                "a disk on a storage pool needs the pool's directory".into(),
            ));
        }
        let mut n = disks.len();
        let path: String = loop {
            let cand = if let Some(pool) = &spec.rbd_pool {
                let p = super::rbd::path_of(pool, &super::rbd::image_name(id, n));
                if !super::rbd::exists(&p).await? && !disks.iter().any(|d| d.path == p) {
                    break p;
                }
                n += 1;
                continue;
            } else {
                let mut p = self.qemu.disk_file(id, n);
                if let (Some(dir), Some(file)) = (&spec.dir, p.file_name()) {
                    p = dir.join(file);
                }
                p
            };
            if !cand.exists() && !disks.iter().any(|d| d.path == cand.to_string_lossy()) {
                break cand.to_string_lossy().to_string();
            }
            n += 1;
        };
        let disk = horcrux_common::VmDisk {
            path: path.clone(),
            size_gb: spec.size_gb,
            disk_type: spec.bus.clone(),
            cache: spec.cache.clone(),
            discard: spec.discard,
            ssd: spec.ssd,
            iothread: spec.iothread,
            storage: spec.storage.clone(),
            throttle: spec.throttle,
            pci_slot: None,
            pci_bus: None,
            luks_key_file: None,
        };
        disk.validate(disks.len()).map_err(Error::Validation)?;
        disks.push(disk.clone());
        qemu::validate_disk_set(&disks).map_err(Error::Validation)?;
        horcrux_common::pci_layout::check(
            &vm.hardware,
            &disks,
            vm.architecture == horcrux_common::VmArchitecture::X86_64,
        )
        .map_err(Error::Validation)?;
        if super::rbd::is_rbd(&path) {
            super::rbd::create(&path, spec.size_gb).await?;
        } else {
            QemuManager::create_disk_image(std::path::Path::new(&path), spec.size_gb).await?;
        }
        Ok(disk)
    }

    /// Change a disk's bus/cache/options (stopped VM) and/or grow it
    /// (`qm resize`; also while the VM runs, through QMP `block_resize`).
    pub async fn update_disk(&self, id: &str, index: usize, upd: DiskUpdate) -> Result<VmConfig> {
        self.ensure_writable_sandbox_base(id).await?;
        let (live_resize, new_size, new_throttle) = {
            let mut vms = self.vms.write().await;
            self.hydrate(&mut vms, id).await?;
            let vm = vms
                .get_mut(id)
                .ok_or_else(|| Error::VmNotFound(id.to_string()))?;
            if vm.hypervisor != VmHypervisor::Qemu {
                return Err(Error::Validation(
                    "disks of LXD/Incus VMs are managed by LXD/Incus".into(),
                ));
            }
            let running = QemuManager::process_running(&vm.id);
            let mut disks = vm.all_disks();
            let Some(cur) = disks.get(index).cloned() else {
                return Err(Error::NotFound(format!("VM {id} has no disk{index}")));
            };
            let mut next = cur.clone();
            if let Some(b) = &upd.bus {
                next.disk_type = b.clone();
            }
            if let Some(c) = &upd.cache {
                next.cache = c.clone();
            }
            if let Some(v) = upd.discard {
                next.discard = v;
            }
            if let Some(v) = upd.ssd {
                next.ssd = v;
            }
            if let Some(v) = upd.iothread {
                next.iothread = v;
            }
            if let Some(t) = upd.throttle {
                next.throttle = t.normalized();
            }
            if let Some(p) = &upd.pci {
                if p.trim().is_empty() {
                    next.pci_slot = None;
                    next.pci_bus = None;
                } else {
                    let (b, s) = horcrux_common::parse_nic_pci_pos(p).map_err(Error::Validation)?;
                    next.pci_bus = b;
                    next.pci_slot = Some(s);
                }
            }
            next.validate(index).map_err(Error::Validation)?;
            let options_changed = {
                let mut a = next.clone();
                a.size_gb = cur.size_gb;
                // I/O limits are applied to a running VM through QMP.
                a.throttle = cur.throttle;
                a != cur
            };
            let throttle_changed = next.throttle != cur.throttle;
            if running && options_changed {
                return Err(Error::Conflict(
                    "Stop the VM before changing a disk's bus, cache or options (a running \
                     disk can only be grown)"
                        .into(),
                ));
            }
            let grow = match upd.size_gb {
                Some(s) if s < cur.size_gb => {
                    return Err(Error::Validation(format!(
                    "disk{index} is {} GB: disks can only be grown (shrinking would cut off the \
                         guest's file systems)",
                    cur.size_gb
                )))
                }
                Some(s) if s > 65536 => {
                    return Err(Error::Validation("size must be at most 65536 GB".into()))
                }
                Some(s) if s > cur.size_gb => Some(s),
                _ => None,
            };
            disks[index] = next.clone();
            qemu::validate_disk_set(&disks).map_err(Error::Validation)?;
            horcrux_common::pci_layout::check(
                &vm.hardware,
                &disks,
                vm.architecture == horcrux_common::VmArchitecture::X86_64,
            )
            .map_err(Error::Validation)?;
            if let Some(s) = grow {
                if !running {
                    if super::rbd::is_rbd(&next.path) {
                        super::rbd::resize(&next.path, s, false).await?;
                    } else {
                        resize_image(&next.path, s).await?;
                    }
                    disks[index].size_gb = s;
                }
            }
            // A running VM takes the new limits at once (no restart); done
            // before anything is stored so a refused change leaves both alone.
            if running && throttle_changed {
                set_live_throttle(&vm.disk_path, index, &next.throttle).await?;
            }
            if running && grow.is_some() {
                (Some(vm.disk_path.clone()), grow, Some(next.throttle))
            } else {
                vm.disks = disks;
                if index == 0 {
                    vm.disk_size = vm.disks[0].size_gb;
                }
                let config = vm.to_config();
                if let Some(db) = &self.db {
                    db.update_vm(&config).await?;
                }
                return Ok(config);
            }
        };
        // Grow the disk inside the running QEMU (the guest sees the new size).
        let (Some(disk0), Some(size), Some(throttle)) = (live_resize, new_size, new_throttle)
        else {
            unreachable!("live resize path");
        };
        qmp_command(
            &DisplayRuntime::qmp_socket(&disk0),
            serde_json::json!({
                "execute": "block_resize",
                "arguments": {"device": qemu::disk_drive_id(index), "size": size * 1024 * 1024 * 1024}
            }),
        )
        .await?;
        let mut vms = self.vms.write().await;
        let vm = vms
            .get_mut(id)
            .ok_or_else(|| Error::VmNotFound(id.to_string()))?;
        let mut disks = vm.all_disks();
        disks[index].size_gb = size;
        disks[index].throttle = throttle;
        vm.disks = disks;
        if index == 0 {
            vm.disk_size = size;
        }
        let config = vm.to_config();
        if let Some(db) = &self.db {
            db.update_vm(&config).await?;
        }
        Ok(config)
    }

    /// Detach a disk from a stopped VM (not the first one: the VM's console
    /// sockets, EFI vars and TPM state live next to it). `delete_file`
    /// also deletes the image; otherwise it stays on disk.
    pub async fn remove_disk(&self, id: &str, index: usize, delete_file: bool) -> Result<VmConfig> {
        self.ensure_writable_sandbox_base(id).await?;
        let mut vms = self.vms.write().await;
        self.hydrate(&mut vms, id).await?;
        let vm = vms
            .get_mut(id)
            .ok_or_else(|| Error::VmNotFound(id.to_string()))?;
        require_stopped_qemu(vm, "removing a disk")?;
        super::advanced::check_unlocked(id, &vm.hardware.adv, "remove a disk")?;
        if vm.hardware.adv.protection {
            return Err(Error::Conflict(format!(
                "VM {id} has the protection flag: clear it before removing a disk"
            )));
        }
        let mut disks = vm.all_disks();
        if index == 0 {
            return Err(Error::Validation(
                "disk0 is the VM's main disk and can't be removed (delete the VM instead)".into(),
            ));
        }
        if index >= disks.len() {
            return Err(Error::NotFound(format!("VM {id} has no disk{index}")));
        }
        if delete_file {
            // Deleting the image under a linked clone (an overlay whose
            // backing chain reaches it) leaves that clone unbootable.
            let path = disks[index].path.clone();
            let dependents = self
                .linked_dependents(&vms, "", std::path::Path::new(&path))
                .await;
            if !dependents.is_empty() {
                return Err(Error::Conflict(format!(
                    "disk{index} ({path}) is the base image of the linked clone(s) {}; \
                     detach it without deleting the file, or delete those VMs first",
                    dependents.join(", ")
                )));
            }
        }
        let vm = vms
            .get_mut(id)
            .ok_or_else(|| Error::VmNotFound(id.to_string()))?;
        let removed = disks.remove(index);
        vm.disks = disks;
        let config = vm.to_config();
        if let Some(db) = &self.db {
            db.update_vm(&config).await?;
        }
        if delete_file {
            if super::rbd::is_rbd(&removed.path) {
                if let Err(e) = super::rbd::remove(&removed.path).await {
                    tracing::warn!("VM {id}: could not delete {}: {e}", removed.path);
                }
            } else if let Err(e) = tokio::fs::remove_file(&removed.path).await {
                if e.kind() != std::io::ErrorKind::NotFound {
                    tracing::warn!("VM {id}: could not delete {}: {e}", removed.path);
                }
            }
        }
        Ok(config)
    }
}

fn require_stopped_qemu(vm: &qemu::QemuVm, what: &str) -> Result<()> {
    if vm.hypervisor != VmHypervisor::Qemu {
        return Err(Error::Validation(
            "disks of LXD/Incus VMs are managed by LXD/Incus".into(),
        ));
    }
    if QemuManager::process_running(&vm.id) {
        return Err(Error::Conflict(format!("Stop the VM before {what}")));
    }
    Ok(())
}

pub(super) async fn resize_image(path: &str, size_gb: u64) -> Result<()> {
    use horcrux_helper::proto::{ImageFormat, Op};
    let p = std::path::Path::new(path);
    let fmt = match super::hx::image_info(p).await?["format"].as_str() {
        Some("qcow2") => ImageFormat::Qcow2,
        Some("raw") => ImageFormat::Raw,
        other => {
            return Err(Error::Validation(format!(
                "qemu-img resize {path}: unsupported image format {other:?}"
            )))
        }
    };
    super::hx::call(Op::ImageResize {
        path: super::hx::abs(p)?,
        format: fmt,
        size_bytes: size_gb.saturating_mul(1 << 30),
    })
    .await
    .map(|_| ())
}

/// `POST /api/vms/:id/disks`: a new disk.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiskSpec {
    pub size_gb: u64,
    #[serde(default = "default_bus")]
    pub bus: String,
    #[serde(default)]
    pub cache: String,
    #[serde(default)]
    pub discard: bool,
    #[serde(default)]
    pub ssd: bool,
    #[serde(default)]
    pub iothread: bool,
    /// I/O limits (bytes/s, operations/s); default unlimited.
    #[serde(default)]
    pub throttle: horcrux_common::DiskThrottle,
    /// Storage pool (id) to create the image in; `None` = the VM storage
    /// directory. The API resolves it to `dir` (a file-based pool's
    /// directory) before calling `add_disk`.
    #[serde(default)]
    pub storage: Option<String>,
    #[serde(skip)]
    pub dir: Option<std::path::PathBuf>,
    /// Ceph (RBD) pool name when `storage` is a Ceph pool (set by the API
    /// instead of `dir`).
    #[serde(skip)]
    pub rbd_pool: Option<String>,
}

fn default_bus() -> String {
    "virtio".into()
}

/// `PUT /api/vms/:id/disks/:index`: fields to change (absent = keep).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DiskUpdate {
    #[serde(default)]
    pub size_gb: Option<u64>,
    #[serde(default)]
    pub bus: Option<String>,
    #[serde(default)]
    pub cache: Option<String>,
    #[serde(default)]
    pub discard: Option<bool>,
    #[serde(default)]
    pub ssd: Option<bool>,
    #[serde(default)]
    pub iothread: Option<bool>,
    /// I/O limits, replacing the disk's current ones: `bps_rd`/`bps_wr` in
    /// bytes per second, `iops_rd`/`iops_wr` in operations per second; a
    /// missing or 0 member is unlimited, `{}` clears every limit. Applied
    /// at once to a running VM (QMP `block_set_io_throttle`).
    #[serde(default)]
    pub throttle: Option<horcrux_common::DiskThrottle>,
    /// Guest PCI position of the disk's own PCI function (Proxmox PCI
    /// layouts): `0x0a`, `pci.3:0x01`; an empty string clears it (the
    /// layout's default position for the disk's index).
    #[serde(default)]
    pub pci: Option<String>,
}

/// Apply a disk's I/O limits to the running QEMU (QMP `block_set_io_throttle`).
/// The disk is named by its backend (`-drive id=`); QEMU releases that
/// still want the guest device id (`-device id=`) get the second try.
async fn set_live_throttle(
    disk0: &std::path::Path,
    index: usize,
    t: &horcrux_common::DiskThrottle,
) -> Result<()> {
    let sock = DisplayRuntime::qmp_socket(disk0);
    let mut last = None;
    for (key, name) in [
        ("device", qemu::disk_drive_id(index)),
        ("id", qemu::disk_device_id(index)),
    ] {
        let mut args = t.qmp_arguments();
        args[key] = name.into();
        match qmp_command(
            &sock,
            serde_json::json!({"execute": "block_set_io_throttle", "arguments": args}),
        )
        .await
        {
            Ok(_) => return Ok(()),
            Err(e) => last = Some(e),
        }
    }
    Err(last.expect("two attempts"))
}

/// Insert (`Some`) or eject (`None`) the medium of a running VM's CD-ROM.
pub(super) async fn change_medium(disk: &std::path::Path, iso: Option<&str>) -> Result<()> {
    let sock = DisplayRuntime::qmp_socket(disk);
    let cmd = match iso {
        Some(path) => serde_json::json!({
            "execute": "blockdev-change-medium",
            "arguments": {
                "id": qemu::CDROM_DEVICE_ID,
                "filename": path,
                "format": "raw",
                "read-only-mode": "read-only"
            }
        }),
        None => serde_json::json!({
            "execute": "eject",
            "arguments": {"id": qemu::CDROM_DEVICE_ID, "force": true}
        }),
    };
    qmp_command(&sock, cmd).await.map(|_| ())
}

/// How long a power action waits for a QEMU whose guest has powered off to
/// really end (default 120 s; `HORCRUX_VM_EXIT_WAIT_SECS` overrides).
fn exit_wait_limit() -> Duration {
    std::env::var("HORCRUX_VM_EXIT_WAIT_SECS")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .map(|s| Duration::from_secs(s.clamp(1, 3600)))
        .unwrap_or(Duration::from_secs(120))
}

#[cfg(test)]
mod tests {
    use super::*;
    use horcrux_common::{NicModel, VmNic};

    fn cfg(hypervisor: VmHypervisor) -> VmConfig {
        VmConfig {
            id: "hw".into(),
            name: "hw".into(),
            hypervisor,
            memory: 512,
            cpus: 1,
            disk_size: 1,
            status: VmStatus::Stopped,
            architecture: Default::default(),
            disks: vec![],
            display: Default::default(),
            hardware: Default::default(),
        }
    }

    fn nic(mac: Option<&str>) -> VmNic {
        VmNic {
            model: NicModel::Virtio,
            bridge: "br0".into(),
            attach: Default::default(),
            mac: mac.map(Into::into),
            vlan: None,
            rate_mbps: None,
            mtu: None,
            queues: None,
            macvtap_multicast: Default::default(),
            pci_slot: None,
            pci_bus: None,
        }
    }

    #[test]
    fn generated_macs_are_local_unicast() {
        for _ in 0..200 {
            let m = generate_mac();
            let first = u8::from_str_radix(&m[..2], 16).unwrap();
            assert_eq!(first & 1, 0, "{m} multicast");
            assert_eq!(first & 2, 2, "{m} not locally administered");
            assert_eq!(horcrux_common::normalize_mac(&m).unwrap(), m);
        }
    }

    #[test]
    fn prepare_fills_missing_macs_and_keeps_given_ones() {
        let mut c = cfg(VmHypervisor::Qemu);
        c.hardware.nets = vec![nic(Some("02:AA:00:00:00:01")), nic(None), nic(None)];
        prepare_hardware(&mut c).unwrap();
        let macs: Vec<_> = c
            .hardware
            .nets
            .iter()
            .map(|n| n.mac.clone().unwrap())
            .collect();
        assert_eq!(macs[0], "02:aa:00:00:00:01");
        assert!(macs[1] != macs[2] && macs[1] != macs[0]);
    }

    /// A two-NIC config with one explicit MTU goes through the save path
    /// (`prepare_hardware`), the stored JSON and the in-memory VM and comes
    /// back the same; the invalid forms are refused by that same path.
    #[test]
    fn a_nic_mtu_survives_the_config_path_and_bad_ones_are_refused() {
        let mut c = cfg(VmHypervisor::Qemu);
        let (mut a, mut b) = (
            nic(Some("02:aa:00:00:00:01")),
            nic(Some("02:aa:00:00:00:02")),
        );
        a.mtu = None;
        b.mtu = Some(1400);
        c.hardware.nets = vec![a, b];
        prepare_hardware(&mut c).expect("valid");
        let json = serde_json::to_string(&c).unwrap();
        let stored: VmConfig = serde_json::from_str(&json).unwrap();
        assert_eq!(stored.hardware.nets, c.hardware.nets);
        let vm = VmManager::new().qemu.vm_from_config(&stored);
        let back = vm.to_config();
        assert_eq!(
            back.hardware.nets.iter().map(|n| n.mtu).collect::<Vec<_>>(),
            [None, Some(1400)]
        );
        // the one that carries no MTU has no key in the stored JSON
        let v: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert!(v["hardware"]["nets"][0].get("mtu").is_none());
        assert_eq!(v["hardware"]["nets"][1]["mtu"], 1400);

        for (what, f) in [
            (
                "too small",
                Box::new(|n: &mut VmNic| n.mtu = Some(67)) as Box<dyn Fn(&mut VmNic)>,
            ),
            ("too big", Box::new(|n: &mut VmNic| n.mtu = Some(9000))),
            ("e1000", Box::new(|n: &mut VmNic| n.model = NicModel::E1000)),
            (
                "macvtap",
                Box::new(|n: &mut VmNic| n.attach = horcrux_common::NicAttach::Macvtap),
            ),
        ] {
            let mut bad = stored.clone();
            f(&mut bad.hardware.nets[1]);
            let e = prepare_hardware(&mut bad).expect_err(what).to_string();
            assert!(e.contains("net1"), "{what}: {e}");
        }
    }

    /// Queues are checked by the same save path against the VM's vCPUs, the
    /// bounds, the model and the attachment; two cards keep their own counts.
    #[test]
    fn nic_queues_are_bounded_by_vcpus_model_and_attachment() {
        let mut c = cfg(VmHypervisor::Qemu);
        c.cpus = 4;
        let (mut a, mut b) = (
            nic(Some("02:aa:00:00:00:01")),
            nic(Some("02:aa:00:00:00:02")),
        );
        a.queues = Some(2);
        b.queues = Some(4);
        c.hardware.nets = vec![a, b];
        prepare_hardware(&mut c).expect("2 and 4 queues on 4 vCPUs");
        let json = serde_json::to_string(&c).unwrap();
        let stored: VmConfig = serde_json::from_str(&json).unwrap();
        let back = VmManager::new().qemu.vm_from_config(&stored).to_config();
        assert_eq!(
            back.hardware
                .nets
                .iter()
                .map(|n| n.queues)
                .collect::<Vec<_>>(),
            [Some(2), Some(4)]
        );
        type F = Box<dyn Fn(&mut VmConfig)>;
        let bad: Vec<(&str, F)> = vec![
            ("zero", Box::new(|c| c.hardware.nets[1].queues = Some(0))),
            ("one", Box::new(|c| c.hardware.nets[1].queues = Some(1))),
            (
                "too many",
                Box::new(|c| c.hardware.nets[1].queues = Some(17)),
            ),
            ("max", Box::new(|c| c.hardware.nets[1].queues = Some(255))),
            ("above vcpus", Box::new(|c| c.cpus = 3)),
            (
                "e1000",
                Box::new(|c| c.hardware.nets[1].model = NicModel::E1000),
            ),
            (
                "macvtap",
                Box::new(|c| c.hardware.nets[1].attach = horcrux_common::NicAttach::Macvtap),
            ),
        ];
        for (what, f) in bad {
            let mut x = stored.clone();
            f(&mut x);
            let e = prepare_hardware(&mut x).expect_err(what).to_string();
            assert!(e.contains("net"), "{what}: {e}");
        }
        // the same cards without queues stay valid on one vCPU
        let mut one = stored.clone();
        one.cpus = 1;
        one.hardware.nets.iter_mut().for_each(|n| n.queues = None);
        assert!(prepare_hardware(&mut one).is_ok());
    }

    #[test]
    fn extra_cdroms_and_nested_virt_are_validated() {
        use horcrux_common::{MachineType, VmArchitecture, MAX_VM_EXTRA_CDROMS};
        let mut c = cfg(VmHypervisor::Qemu);
        c.architecture = VmArchitecture::X86_64;
        c.hardware.machine = MachineType::Q35;
        c.hardware.extra_cdroms = vec!["/i/virtio-win.iso".into()];
        c.hardware.adv.nested_virt = true;
        assert!(prepare_hardware(&mut c).is_ok());
        c.hardware.extra_cdroms = vec!["/i/a.iso".into(), "/i/a.iso".into()];
        assert!(prepare_hardware(&mut c)
            .unwrap_err()
            .to_string()
            .contains("twice"));
        c.hardware.extra_cdroms = vec![String::new()];
        assert!(prepare_hardware(&mut c).is_err());
        c.hardware.extra_cdroms = (0..=MAX_VM_EXTRA_CDROMS)
            .map(|i| format!("/i/{i}.iso"))
            .collect();
        assert!(prepare_hardware(&mut c).is_err());
        // i440FX: IDE has room for one extra drive next to CD + answer disc
        c.hardware.machine = MachineType::I440fx;
        c.hardware.extra_cdroms = vec!["/i/a.iso".into(), "/i/b.iso".into()];
        assert!(prepare_hardware(&mut c).is_err());
        c.hardware.extra_cdroms = vec!["/i/a.iso".into()];
        assert!(prepare_hardware(&mut c).is_ok());
        // x86 only
        let mut c = cfg(VmHypervisor::Qemu);
        c.architecture = VmArchitecture::Aarch64;
        c.hardware.adv.nested_virt = true;
        assert!(prepare_hardware(&mut c).is_err());
        c.hardware.adv.nested_virt = false;
        c.hardware.extra_cdroms = vec!["/i/a.iso".into()];
        assert!(prepare_hardware(&mut c).is_err());
    }

    #[test]
    fn hardware_on_lxd_or_incus_vms_is_refused() {
        let mut c = cfg(VmHypervisor::Incus);
        assert!(prepare_hardware(&mut c).is_ok());
        c.hardware.nets.push(nic(None));
        assert!(prepare_hardware(&mut c).is_err());
    }

    /// The guest has powered off but QEMU (pidfile already gone) still closes
    /// its disks: the reboot's wait ends with the process, stays a Conflict
    /// that says so when it does not end, and never records Stopped early.
    #[tokio::test]
    async fn finish_exit_waits_for_the_process_and_answers_when_it_does_not_end() {
        use std::os::unix::process::CommandExt;
        let mgr = VmManager::new();
        let id = format!("hxfin-{}", std::process::id());
        let mut c = cfg(VmHypervisor::Qemu);
        c.id = id.clone();
        c.name = id.clone();
        c.status = VmStatus::Running;
        let vm = mgr.qemu.vm_from_config(&c);
        mgr.vms.write().await.insert(id.clone(), vm.clone());
        let spawn = |script: &str| {
            let ch = std::process::Command::new("sh")
                .arg0("qemu-system-fake")
                .args(["-c", script, "qemu", "-pidfile", &qemu::pidfile(&id)])
                .spawn()
                .unwrap();
            std::thread::sleep(Duration::from_millis(300));
            ch
        };
        let term = |ch: &std::process::Child| {
            let _ = nix::sys::signal::kill(
                nix::unistd::Pid::from_raw(ch.id() as i32),
                nix::sys::signal::Signal::SIGTERM,
            );
        };
        // ends after 3 s
        let mut ch = spawn("trap 'sleep 3; exit 0' TERM; while true; do sleep 0.05; done");
        term(&ch);
        let guard = mgr.power_guard(&id, PowerKind::Reboot).await.unwrap();
        let t = std::time::Instant::now();
        let r = mgr
            .finish_exit_within(&id, &vm, false, &guard, Duration::from_secs(30))
            .await
            .unwrap();
        assert_eq!(r.status, VmStatus::Stopped);
        assert!(t.elapsed() >= Duration::from_secs(3), "{:?}", t.elapsed());
        assert!(qemu::vm_live_pids(&vm).is_empty());
        let _ = ch.wait();
        // never ends
        mgr.record_status(&id, VmStatus::Running).await.unwrap();
        let mut ch = spawn("trap '' TERM; while true; do sleep 0.05; done");
        term(&ch);
        let err = mgr
            .finish_exit_within(&id, &vm, false, &guard, Duration::from_secs(2))
            .await
            .unwrap_err();
        assert!(matches!(err, Error::Conflict(_)), "{err:?}");
        assert!(err.to_string().contains("still shutting down"), "{err}");
        assert!(err.to_string().contains("Force off"), "{err}");
        assert_eq!(
            mgr.get_vm(&id)
                .await
                .map(|v| v.status)
                .unwrap_or(VmStatus::Running),
            VmStatus::Running,
            "must not be recorded as stopped"
        );
        let _ = ch.kill();
        let _ = ch.wait();
    }
}
