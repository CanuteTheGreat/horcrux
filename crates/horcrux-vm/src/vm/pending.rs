//! Edits of a running VM: what QEMU can take now is applied at once
//! (memory and CPUs grow, a disk or network card is hot-plugged, the name
//! and CD-ROM change), everything else is stored as a *pending* change
//! beside the current value and applied when the VM's QEMU is next started.
//!
//! A field is addressed by a flat key: `name`, `cpus`, `memory`,
//! `hardware.<field>`, `hardware.adv.<field>`, `hardware.nets.<i>` (one
//! network card; `null` removes it, an index equal to the card count adds
//! one), `disks.<i>` (a new disk, index equal to the disk count) and
//! `disks.<i>.size_gb` (grow). The API contract is in
//! `docs/VM-API-PENDING.md`.
use super::display::qmp_command;
use super::hardware::{prepare_hardware, DiskSpec, DiskUpdate, VmConfigUpdate};
use super::{qemu, QemuManager, VmManager};
use horcrux_common::{
    Error, MachineType, PendingChange, Result, VmArchitecture, VmConfig, VmHypervisor,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;

/// What happens to one edited field of a running VM.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum ApplyMode {
    /// Applied to the running QEMU now.
    Live,
    /// Stored, applied at the next start.
    Restart,
    /// Refused.
    Blocked,
}

/// One field of an edit, as previewed and as done.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FieldPlan {
    pub field: String,
    pub current: Value,
    pub new: Value,
    pub mode: ApplyMode,
    /// A plain sentence: why this mode, and what to do next.
    pub reason: String,
    /// Extra hint (a Windows client ignores hot-added memory).
    pub note: Option<String>,
    /// `preview` | `applied` | `pending` | `blocked` | `unchanged`
    pub result: String,
}

/// Answer of `POST /api/vms/:id/changes` (and the `apply` part of `PUT .../config`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChangesResult {
    pub dry_run: bool,
    pub running: bool,
    pub fields: Vec<FieldPlan>,
    pub applied: Vec<String>,
    pub pending_restart: Vec<String>,
    pub blocked: Vec<String>,
    /// The VM as it runs now (left out where the VM is the body already).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub config: Option<VmConfig>,
}

/// One entry of `GET /api/vms/:id/pending`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PendingEntry {
    pub field: String,
    pub current: Value,
    pub pending: Value,
    pub mode: ApplyMode,
    pub reason: String,
    pub since: i64,
    pub by: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PendingView {
    pub running: bool,
    pub pending: Vec<PendingEntry>,
    pub restart_required: bool,
}

// ---------------------------------------------------------------------
// Pure helpers (unit-tested)
// ---------------------------------------------------------------------

/// Settings the server owns: never part of an edit.
fn is_server_managed(key: &str) -> bool {
    key == "hardware.tpm_state_expected" || key == "hardware.adv.pending"
}

/// The VM as flat `field -> value` (see the module doc for the keys).
/// Fields that are off or unset are absent.
pub fn flatten(cfg: &VmConfig) -> BTreeMap<String, Value> {
    let v = serde_json::to_value(cfg).unwrap_or(Value::Null);
    let mut out = BTreeMap::new();
    for k in ["name", "cpus", "memory"] {
        out.insert(k.to_string(), v[k].clone());
    }
    if let Some(hw) = v["hardware"].as_object() {
        for (k, val) in hw {
            match k.as_str() {
                "nets" => {
                    for (i, n) in val.as_array().into_iter().flatten().enumerate() {
                        out.insert(format!("hardware.nets.{i}"), n.clone());
                    }
                }
                "adv" => {
                    for (ak, av) in val.as_object().into_iter().flatten() {
                        out.insert(format!("hardware.adv.{ak}"), av.clone());
                    }
                }
                _ => {
                    out.insert(format!("hardware.{k}"), val.clone());
                }
            }
        }
    }
    for (i, d) in v["disks"].as_array().into_iter().flatten().enumerate() {
        out.insert(format!("disks.{i}"), d.clone());
        out.insert(format!("disks.{i}.size_gb"), d["size_gb"].clone());
    }
    out.retain(|k, _| !is_server_managed(k));
    out
}

/// Off, unset and empty are the same thing in a stored config.
fn blank(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) | Some(Value::Bool(false)) => true,
        Some(Value::Array(a)) => a.is_empty(),
        Some(Value::Object(o)) => o.is_empty(),
        Some(Value::String(s)) => s.is_empty(),
        _ => false,
    }
}

fn same(a: Option<&Value>, b: Option<&Value>) -> bool {
    if blank(a) && blank(b) {
        return true;
    }
    a == b
}

/// Keys whose value differs between two flat configs; the new value
/// (`null` when gone). A disk's own `disks.<i>` entry never counts as an
/// edit (only `disks.<i>.size_gb` does) unless the disk is new.
pub fn diff(
    base: &BTreeMap<String, Value>,
    want: &BTreeMap<String, Value>,
) -> BTreeMap<String, Value> {
    let mut out = BTreeMap::new();
    let existing_disk = |k: &str, m: &BTreeMap<String, Value>| {
        k.strip_prefix("disks.")
            .filter(|r| !r.contains('.'))
            .is_some_and(|_| m.contains_key(k))
    };
    for k in base.keys().chain(want.keys()) {
        if out.contains_key(k) {
            continue;
        }
        if existing_disk(k, base) && existing_disk(k, want) {
            continue;
        }
        let (b, w) = (base.get(k), want.get(k));
        if !same(b, w) {
            out.insert(k.clone(), w.cloned().unwrap_or(Value::Null));
        }
    }
    out
}

/// Apply flat edits to a VM config. `disks.<i>` additions are not
/// handled here (they need an image file); everything else is.
pub fn apply_set(
    cfg: &VmConfig,
    set: &BTreeMap<String, Value>,
) -> std::result::Result<VmConfig, String> {
    let mut v = serde_json::to_value(cfg).map_err(|e| e.to_string())?;
    let mut remove_nets: Vec<usize> = Vec::new();
    for (key, val) in set {
        let parts: Vec<&str> = key.split('.').collect();
        match parts.as_slice() {
            ["name"] | ["cpus"] | ["memory"] => v[key.as_str()] = val.clone(),
            ["hardware", "nets", i] => {
                let i: usize = i.parse().map_err(|_| format!("bad field {key}"))?;
                let nets = v["hardware"]["nets"]
                    .as_array_mut()
                    .ok_or("hardware has no network cards")?;
                if val.is_null() {
                    if i >= nets.len() {
                        return Err(format!("the VM has no net{i}"));
                    }
                    remove_nets.push(i);
                } else if i < nets.len() {
                    nets[i] = val.clone();
                } else if i == nets.len() {
                    nets.push(val.clone());
                } else {
                    return Err(format!("net{i}: the next free card is net{}", nets.len()));
                }
            }
            ["hardware", "adv", f] => set_field(&mut v["hardware"]["adv"], f, val),
            ["hardware", f] => set_field(&mut v["hardware"], f, val),
            ["disks", i, "size_gb"] => {
                let i: usize = i.parse().map_err(|_| format!("bad field {key}"))?;
                let d = v["disks"]
                    .get_mut(i)
                    .ok_or_else(|| format!("the VM has no disk{i}"))?;
                d["size_gb"] = val.clone();
            }
            ["disks", _] => return Err(format!("{key}: a new disk is added with its own call")),
            _ => return Err(format!("unknown field {key}")),
        }
    }
    remove_nets.sort_unstable();
    for i in remove_nets.into_iter().rev() {
        if let Some(nets) = v["hardware"]["nets"].as_array_mut() {
            nets.remove(i);
        }
    }
    serde_json::from_value(v).map_err(|e| format!("not a valid setting: {e}"))
}

fn set_field(obj: &mut Value, field: &str, val: &Value) {
    if !obj.is_object() {
        *obj = json!({});
    }
    if val.is_null() {
        obj.as_object_mut().map(|o| o.remove(field));
    } else {
        obj[field] = val.clone();
    }
}

/// What the running QEMU of a VM can take.
#[derive(Debug, Clone)]
pub struct Caps {
    pub running: bool,
    pub x86: bool,
    pub machine: MachineType,
    pub max_cpus: Option<u32>,
    pub max_memory_mb: Option<u64>,
    pub hotplug_slots: u32,
    pub locked: bool,
}

impl Caps {
    pub fn of(cfg: &VmConfig, running: bool) -> Self {
        Caps {
            running,
            x86: cfg.architecture == VmArchitecture::X86_64,
            machine: cfg.hardware.machine,
            max_cpus: cfg.hardware.adv.max_cpus,
            max_memory_mb: cfg.hardware.adv.max_memory_mb,
            hotplug_slots: cfg.hardware.adv.hotplug_slots.unwrap_or(0),
            locked: cfg.hardware.adv.lock.is_some(),
        }
    }

    /// A PCI card can be added while the VM runs.
    fn pci_hotplug(&self) -> bool {
        self.x86 && (self.machine == MachineType::I440fx || self.hotplug_slots > 0)
    }

    fn no_slot_reason(&self) -> String {
        if !self.x86 {
            "Only x86_64 VMs take a new card while they run. It applies after a restart.".into()
        } else {
            "This q35 VM has no spare hot-plug slot. Set \"hot-plug slots\" under Advanced; it applies after a restart and then cards can be added without one.".into()
        }
    }
}

fn num(v: &Value) -> Option<u64> {
    v.as_u64()
}

/// Mode of one edited field of a RUNNING VM (`cur` is the VM as it runs).
pub fn classify(
    key: &str,
    cur: &VmConfig,
    new: &Value,
    caps: &Caps,
) -> (ApplyMode, String, Option<String>) {
    use ApplyMode::*;
    let flat = flatten(cur);
    if caps.locked && key != "hardware.adv.lock" {
        return (
            Blocked,
            "The VM is locked. Unlock it first (Options > Lock), then edit.".into(),
            None,
        );
    }
    let restart = |why: &str| (Restart, why.to_string(), None);
    let blocked_queues = || {
        (
            Blocked,
            "Queues of a network card are set on a stopped VM only: stop the VM, then change them (the tap and the virtio device are made when the VM starts)."
                .to_string(),
            None,
        )
    };
    match key {
        "name" => (Live, "The name changes now.".into(), None),
        "hardware.cdrom" => (
            Live,
            "The disc is changed in the running VM now.".into(),
            None,
        ),
        "hardware.adv.protection"
        | "hardware.adv.lock"
        | "hardware.adv.hookscript"
        | "hardware.adv.remote_play" => (Live, "A host-side setting: it applies now.".into(), None),
        "cpus" => {
            let (Some(old), Some(want)) = (flat.get("cpus").and_then(num), num(new)) else {
                return restart("CPUs apply after a restart.");
            };
            if !caps.x86 {
                restart("CPUs of this VM change after a restart.")
            } else if want < old {
                restart(
                    "CPUs can only be added while the VM runs. Fewer CPUs apply after a restart.",
                )
            } else if let Some(max) = caps.max_cpus {
                if want as u32 <= max {
                    (
                        Live,
                        format!("Adds {} CPU(s) now.", want - old),
                        Some("A Windows client edition may need a restart to use them.".into()),
                    )
                } else {
                    restart(&format!("This VM can grow to {max} CPUs while it runs. {want} applies after a restart."))
                }
            } else {
                restart("CPU hot-add needs \"max CPUs\", fixed at start. Set it now (after a restart) and later CPUs can be added live.")
            }
        }
        "memory" => {
            let (Some(old), Some(want)) = (flat.get("memory").and_then(num), num(new)) else {
                return restart("Memory applies after a restart.");
            };
            if !caps.x86 {
                restart("Memory of this VM changes after a restart.")
            } else if want < old {
                restart(
                    "Memory can only grow while the VM runs. Less memory applies after a restart.",
                )
            } else if !(want - old).is_multiple_of(128) {
                restart(
                    "Memory is added live in steps of 128 MB. This value applies after a restart.",
                )
            } else if let Some(max) = caps.max_memory_mb {
                if want <= max {
                    (
                        Live,
                        format!("Adds {} MB now.", want - old),
                        Some(
                            "A Windows client edition ignores hot-added memory until it restarts."
                                .into(),
                        ),
                    )
                } else {
                    restart(&format!("This VM can grow to {max} MB while it runs. {want} MB applies after a restart."))
                }
            } else {
                restart("Memory hot-add needs \"max memory\", fixed at start. Set it now (after a restart) and later memory can be added live.")
            }
        }
        k if k.starts_with("hardware.nets.") => {
            let idx: usize = k["hardware.nets.".len()..].parse().unwrap_or(usize::MAX);
            let count = cur.hardware.nets.len();
            if idx == count && !new.is_null() {
                let macvtap = new["attach"] == "macvtap";
                if !new["queues"].is_null() {
                    blocked_queues()
                } else if macvtap {
                    restart("A macvtap card is added after a restart.")
                } else if !new["mtu"].is_null() {
                    restart("A card with an explicit MTU is added after a restart (the MTU is set when the VM starts).")
                } else if !caps.pci_hotplug() {
                    (Restart, caps.no_slot_reason(), None)
                } else {
                    (Live, "The card is plugged in now.".into(), None)
                }
            } else if new.is_null() {
                restart("A card is removed after a restart.")
            } else if new["queues"]
                != cur
                    .hardware
                    .nets
                    .get(idx)
                    .and_then(|n| n.queues)
                    .map_or(Value::Null, Value::from)
            {
                blocked_queues()
            } else {
                restart("Changing a card applies after a restart (add a new card to use it now).")
            }
        }
        k if k.starts_with("disks.") && k.ends_with(".size_gb") => {
            let i: usize = k["disks.".len()..k.len() - ".size_gb".len()]
                .parse()
                .unwrap_or(usize::MAX);
            match (cur.disks.get(i).map(|d| d.size_gb), num(new)) {
                (Some(old), Some(want)) if want > old => (
                    Live,
                    format!("The disk grows to {want} GB now."),
                    Some("Grow the partition and file system in the guest to use it.".into()),
                ),
                (Some(old), Some(want)) if want < old => (
                    Blocked,
                    "A disk cannot shrink; that would lose data.".into(),
                    None,
                ),
                _ => restart("Disk size applies after a restart."),
            }
        }
        k if k.starts_with("disks.") => {
            let bus = new["bus"].as_str().unwrap_or("virtio");
            if matches!(bus, "virtio" | "scsi")
                && caps.pci_hotplug()
                && !new["iothread"].as_bool().unwrap_or(false)
            {
                (Live, "The disk is attached now.".into(), None)
            } else if !caps.pci_hotplug() && matches!(bus, "virtio" | "scsi") {
                (Restart, caps.no_slot_reason(), None)
            } else {
                restart("This disk type is attached after a restart. VirtIO and SCSI disks are added while the VM runs.")
            }
        }
        _ => restart("Applies after the VM is restarted."),
    }
}

/// Merge the stored pending values into `cfg` (those that validate);
/// returns the merged config and the keys that had to be dropped.
pub fn merge_pending(cfg: &VmConfig) -> (VmConfig, Vec<(String, String)>) {
    let pending = cfg.hardware.adv.pending.clone();
    let mut base = cfg.clone();
    base.hardware.adv.pending.clear();
    let mut dropped = Vec::new();
    // All together first (they often depend on each other: max memory + memory).
    let all: BTreeMap<String, Value> = pending
        .iter()
        .filter(|(k, _)| !k.starts_with("disks.") || k.ends_with(".size_gb"))
        .map(|(k, p)| (k.clone(), p.value.clone()))
        .collect();
    if let Ok(mut next) = apply_set(&base, &all) {
        if prepare_hardware(&mut next).is_ok() {
            return (next, dropped);
        }
    }
    let mut next = base;
    for (k, v) in all {
        let one = BTreeMap::from([(k.clone(), v)]);
        match apply_set(&next, &one).and_then(|mut c| {
            prepare_hardware(&mut c).map_err(|e| e.to_string())?;
            Ok(c)
        }) {
            Ok(c) => next = c,
            Err(e) => dropped.push((k, e)),
        }
    }
    (next, dropped)
}

// ---------------------------------------------------------------------
// VmManager: apply, list, revert
// ---------------------------------------------------------------------

fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

impl VmManager {
    async fn mutate_vm<F>(&self, id: &str, f: F) -> Result<VmConfig>
    where
        F: FnOnce(&mut qemu::QemuVm) -> Result<()>,
    {
        let mut vms = self.vms.write().await;
        self.hydrate(&mut vms, id).await?;
        let vm = vms
            .get_mut(id)
            .ok_or_else(|| Error::VmNotFound(id.to_string()))?;
        f(vm)?;
        let config = vm.to_config();
        if let Some(db) = &self.db {
            db.update_vm(&config).await?;
        }
        Ok(config)
    }

    async fn vm_running(&self, id: &str) -> Result<(VmConfig, bool)> {
        let vm = self.qemu_vm(id).await?;
        let running = QemuManager::process_running(&vm.id);
        Ok((vm.to_config(), running))
    }

    /// The VM with its pending values applied (what the next start runs).
    pub fn effective(cfg: &VmConfig) -> VmConfig {
        if cfg.hardware.adv.pending.is_empty() {
            return cfg.clone();
        }
        let (mut eff, _) = merge_pending(cfg);
        eff.hardware.adv.pending = cfg.hardware.adv.pending.clone();
        eff
    }

    /// `GET /api/vms/:id/pending`.
    pub async fn pending_view(&self, id: &str) -> Result<PendingView> {
        let (cfg, running) = self.vm_running(id).await?;
        let flat = flatten(&cfg);
        let caps = Caps::of(&cfg, running);
        let pending = cfg
            .hardware
            .adv
            .pending
            .iter()
            .map(|(k, p)| {
                let (_, reason, _) = classify(k, &cfg, &p.value, &caps);
                PendingEntry {
                    field: k.clone(),
                    current: flat.get(k).cloned().unwrap_or(Value::Null),
                    pending: p.value.clone(),
                    mode: ApplyMode::Restart,
                    reason,
                    since: p.since,
                    by: p.by.clone(),
                }
            })
            .collect::<Vec<_>>();
        Ok(PendingView {
            running,
            restart_required: running && !pending.is_empty(),
            pending,
        })
    }

    /// Revert one pending field (`Some`) or all of them (`None`).
    pub async fn revert_pending(&self, id: &str, field: Option<&str>) -> Result<PendingView> {
        let mut removed_disks: Vec<String> = Vec::new();
        self.mutate_vm(id, |vm| {
            let p = &mut vm.hardware.adv.pending;
            match field {
                Some(f) => {
                    if p.remove(f).is_none() {
                        return Err(Error::NotFound(format!("{f} has no pending change")));
                    }
                }
                None => {
                    removed_disks = p
                        .keys()
                        .filter(|k| k.starts_with("disks."))
                        .cloned()
                        .collect();
                    p.clear();
                }
            }
            Ok(())
        })
        .await?;
        let _ = removed_disks;
        self.pending_view(id).await
    }

    /// `POST /api/vms/:id/changes` and the running-VM branch of
    /// `PUT /api/vms/:id/config`. `set` is flat edits (see the module doc).
    pub async fn apply_changes(
        &self,
        id: &str,
        set: BTreeMap<String, Value>,
        dry_run: bool,
        by: Option<String>,
    ) -> Result<ChangesResult> {
        self.ensure_writable_sandbox_base(id).await?;
        let (cur, running) = self.vm_running(id).await?;
        if cur.hypervisor != VmHypervisor::Qemu && !set.is_empty() {
            return Err(Error::Validation(
                "CPU, memory and hardware of LXD/Incus VMs are managed by LXD/Incus".into(),
            ));
        }
        for k in set.keys() {
            if is_server_managed(k) {
                return Err(Error::Validation(format!("{k} is managed by the server")));
            }
        }
        if !running {
            // The VM stopped with edits still waiting: they are part of the
            // VM now, so a new edit builds on them (and wins over them).
            let cur = if cur.hardware.adv.pending.is_empty() || dry_run {
                cur
            } else {
                self.fold_pending(id).await?
            };
            return self.apply_stopped(id, cur, set, dry_run).await;
        }
        for (k, v) in &set {
            if k.starts_with("disks.") && !k.ends_with(".size_gb") {
                let spec: DiskSpec = serde_json::from_value(v.clone())
                    .map_err(|e| Error::Validation(format!("{k}: {e}")))?;
                if spec.size_gb == 0 || spec.size_gb > 65536 {
                    return Err(Error::Validation(format!("{k}: size must be 1-65536 GB")));
                }
                if !matches!(spec.bus.as_str(), "virtio" | "scsi" | "sata" | "ide") {
                    return Err(Error::Validation(format!(
                        "{k}: unknown disk bus {}",
                        spec.bus
                    )));
                }
            }
        }
        let caps = Caps::of(&cur, true);
        let cur_flat = flatten(&cur);
        let eff = Self::effective(&cur);
        let eff_flat = flatten(&eff);

        // Plan every field.
        let mut plans: Vec<FieldPlan> = Vec::new();
        let mut keep: BTreeMap<String, Value> = BTreeMap::new();
        for (k, v) in &set {
            let current = cur_flat.get(k).cloned().unwrap_or(Value::Null);
            let is_new_disk = k.starts_with("disks.") && !k.ends_with(".size_gb");
            if !is_new_disk && same(Some(v), cur_flat.get(k)) {
                plans.push(FieldPlan {
                    field: k.clone(),
                    current: current.clone(),
                    new: v.clone(),
                    mode: ApplyMode::Live,
                    reason: "Same as now: any waiting change of this field is dropped.".into(),
                    note: None,
                    result: "unchanged".into(),
                });
                continue;
            }
            if !is_new_disk
                && same(Some(v), eff_flat.get(k))
                && cur.hardware.adv.pending.contains_key(k)
            {
                plans.push(FieldPlan {
                    field: k.clone(),
                    current,
                    new: v.clone(),
                    mode: ApplyMode::Restart,
                    reason: "Already waiting for the next start.".into(),
                    note: None,
                    result: "unchanged".into(),
                });
                continue;
            }
            let (mode, reason, note) = classify(k, &cur, v, &caps);
            plans.push(FieldPlan {
                field: k.clone(),
                current,
                new: v.clone(),
                mode,
                reason,
                note,
                result: "preview".into(),
            });
            keep.insert(k.clone(), v.clone());
        }
        let blocked: Vec<String> = plans
            .iter()
            .filter(|p| p.mode == ApplyMode::Blocked && p.result == "preview")
            .map(|p| p.field.clone())
            .collect();
        if !blocked.is_empty() && !dry_run {
            let why = plans
                .iter()
                .find(|p| p.mode == ApplyMode::Blocked)
                .map(|p| format!("{}: {}", p.field, p.reason))
                .unwrap_or_default();
            return Err(Error::Conflict(format!("Nothing was changed. {why}")));
        }

        // The whole result must be a valid VM (max memory above memory, ...).
        let cfg_edits: BTreeMap<String, Value> = keep
            .iter()
            .filter(|(k, _)| !(k.starts_with("disks.") && !k.ends_with(".size_gb")))
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        let mut candidate = apply_set(&eff, &cfg_edits).map_err(Error::Validation)?;
        candidate.hardware.adv.pending = cur.hardware.adv.pending.clone();
        let mut checked = candidate.clone();
        prepare_hardware(&mut checked)?;
        // Values as the VM will hold them (MACs filled in, ...).
        let checked_flat = flatten(&checked);
        for (k, v) in keep.iter_mut() {
            if let Some(f) = checked_flat.get(k) {
                if !(k.starts_with("disks.") && !k.ends_with(".size_gb")) {
                    *v = f.clone();
                }
            }
        }
        for p in plans.iter_mut() {
            if let Some(v) = keep.get(&p.field) {
                p.new = v.clone();
            }
        }

        if dry_run {
            return Ok(ChangesResult {
                dry_run: true,
                running,
                applied: vec![],
                pending_restart: plans
                    .iter()
                    .filter(|p| p.mode == ApplyMode::Restart)
                    .map(|p| p.field.clone())
                    .collect(),
                blocked,
                fields: plans,
                config: Some(cur),
            });
        }

        // Drop pending entries of fields set back to what runs now.
        let reverted: Vec<String> = plans
            .iter()
            .filter(|p| p.result == "unchanged" && p.reason.starts_with("Same as now"))
            .map(|p| p.field.clone())
            .collect();
        if !reverted.is_empty() {
            self.mutate_vm(id, |vm| {
                for k in &reverted {
                    vm.hardware.adv.pending.remove(k);
                }
                Ok(())
            })
            .await?;
        }

        // Live fields first (CPUs/memory before the rest), then store the others.
        let mut live: Vec<usize> = (0..plans.len())
            .filter(|i| plans[*i].mode == ApplyMode::Live && plans[*i].result == "preview")
            .collect();
        live.sort_by_key(|i| match plans[*i].field.as_str() {
            "cpus" => 0,
            "memory" => 1,
            _ => 2,
        });
        for i in live {
            let (field, val) = (plans[i].field.clone(), plans[i].new.clone());
            match self.apply_live(id, &field, &val).await {
                Ok(()) => plans[i].result = "applied".into(),
                Err(e) => {
                    // QEMU said no at run time: keep the change for the next start.
                    plans[i].mode = ApplyMode::Restart;
                    plans[i].reason = format!(
                        "Not possible while the VM runs ({e}). It applies after a restart."
                    );
                    plans[i].note = None;
                    plans[i].result = "pending".into();
                }
            }
        }
        let to_store: Vec<(String, Value)> = plans
            .iter()
            .filter(|p| p.mode == ApplyMode::Restart && p.result != "unchanged")
            .map(|p| (p.field.clone(), p.new.clone()))
            .collect();
        for p in plans.iter_mut() {
            if p.mode == ApplyMode::Restart && p.result == "preview" {
                p.result = "pending".into();
            }
        }
        let config = self
            .mutate_vm(id, |vm| {
                for (k, v) in &to_store {
                    vm.hardware.adv.pending.insert(
                        k.clone(),
                        PendingChange {
                            value: v.clone(),
                            since: now(),
                            by: by.clone(),
                        },
                    );
                }
                // A live edit that makes a waiting one moot (same value now): drop it.
                let flat = flatten(&vm.to_config());
                let moot: Vec<String> = vm
                    .hardware
                    .adv
                    .pending
                    .iter()
                    .filter(|(k, _)| !k.starts_with("disks.") || k.ends_with(".size_gb"))
                    .filter(|(k, p)| same(Some(&p.value), flat.get(*k)))
                    .map(|(k, _)| k.clone())
                    .collect();
                for k in moot {
                    vm.hardware.adv.pending.remove(&k);
                }
                Ok(())
            })
            .await?;
        Ok(ChangesResult {
            dry_run: false,
            running,
            applied: plans
                .iter()
                .filter(|p| p.result == "applied")
                .map(|p| p.field.clone())
                .collect(),
            pending_restart: plans
                .iter()
                .filter(|p| p.result == "pending")
                .map(|p| p.field.clone())
                .collect(),
            blocked: vec![],
            fields: plans,
            config: Some(config),
        })
    }

    /// A stopped VM: everything applies now (the old `PUT .../config` path).
    async fn apply_stopped(
        &self,
        id: &str,
        cur: VmConfig,
        set: BTreeMap<String, Value>,
        dry_run: bool,
    ) -> Result<ChangesResult> {
        let flat = flatten(&cur);
        let mut plans: Vec<FieldPlan> = set
            .iter()
            .map(|(k, v)| FieldPlan {
                field: k.clone(),
                current: flat.get(k).cloned().unwrap_or(Value::Null),
                new: v.clone(),
                mode: ApplyMode::Live,
                reason: "The VM is stopped: it is saved now.".into(),
                note: None,
                result: if dry_run { "preview" } else { "applied" }.into(),
            })
            .collect();
        let mut config = cur.clone();
        if !dry_run {
            // New disks first (they need an image), then the rest as one config update.
            let mut cfg_edits = BTreeMap::new();
            for (k, v) in &set {
                if k.starts_with("disks.") && !k.ends_with(".size_gb") {
                    let spec: DiskSpec = serde_json::from_value(v.clone())
                        .map_err(|e| Error::Validation(format!("{k}: {e}")))?;
                    config = self.add_disk_stopped(id, spec).await?;
                } else if let Some(rest) = k
                    .strip_suffix(".size_gb")
                    .and_then(|r| r.strip_prefix("disks."))
                {
                    let i: usize = rest
                        .parse()
                        .map_err(|_| Error::Validation(format!("bad field {k}")))?;
                    let size = v
                        .as_u64()
                        .ok_or_else(|| Error::Validation(format!("{k} must be a number")))?;
                    config = self
                        .update_disk(
                            id,
                            i,
                            DiskUpdate {
                                size_gb: Some(size),
                                ..Default::default()
                            },
                        )
                        .await?;
                } else {
                    cfg_edits.insert(k.clone(), v.clone());
                }
            }
            if !cfg_edits.is_empty() {
                let cur2 = self.qemu_vm(id).await?.to_config();
                let next = apply_set(&cur2, &cfg_edits).map_err(Error::Validation)?;
                let upd = VmConfigUpdate {
                    name: Some(next.name.clone()),
                    cpus: Some(next.cpus),
                    memory: Some(next.memory),
                    hardware: Some(next.hardware.clone()),
                };
                config = self.update_config(id, upd).await?;
            }
        }
        for p in plans.iter_mut() {
            if same(Some(&p.new), Some(&p.current)) && !p.field.starts_with("disks.") {
                p.result = "unchanged".into();
            }
        }
        let applied = plans
            .iter()
            .filter(|p| p.result == "applied")
            .map(|p| p.field.clone())
            .collect();
        Ok(ChangesResult {
            dry_run,
            running: false,
            fields: plans,
            applied,
            pending_restart: vec![],
            blocked: vec![],
            config: Some(config),
        })
    }

    /// One live field.
    async fn apply_live(&self, id: &str, field: &str, val: &Value) -> Result<()> {
        match field {
            "name" => {
                let name = val.as_str().unwrap_or_default().trim().to_string();
                if name.is_empty() || name.len() > 128 {
                    return Err(Error::Validation("name must be 1-128 characters".into()));
                }
                self.mutate_vm(id, |vm| {
                    vm.name = name;
                    Ok(())
                })
                .await?;
            }
            "cpus" => {
                self.hotplug_cpus(id, val.as_u64().unwrap_or(0) as u32)
                    .await?;
            }
            "memory" => {
                let cur = self.qemu_vm(id).await?.memory;
                self.hotplug_memory(id, val.as_u64().unwrap_or(0).saturating_sub(cur))
                    .await?;
            }
            "hardware.cdrom" => {
                let iso = val.as_str().map(str::to_string);
                let vm = self.qemu_vm(id).await?;
                super::hardware::change_medium(&vm.disk_path, iso.as_deref()).await?;
                self.mutate_vm(id, |vm| {
                    vm.hardware.cdrom = iso;
                    Ok(())
                })
                .await?;
            }
            "hardware.adv.protection"
            | "hardware.adv.lock"
            | "hardware.adv.hookscript"
            | "hardware.adv.remote_play" => {
                let cur = self.qemu_vm(id).await?.to_config();
                let one = BTreeMap::from([(field.to_string(), val.clone())]);
                let next = apply_set(&cur, &one).map_err(Error::Validation)?;
                self.mutate_vm(id, |vm| {
                    let a = &mut vm.hardware.adv;
                    match field {
                        "hardware.adv.protection" => a.protection = next.hardware.adv.protection,
                        "hardware.adv.lock" => a.lock = next.hardware.adv.lock.clone(),
                        "hardware.adv.hookscript" => {
                            a.hookscript = next.hardware.adv.hookscript.clone()
                        }
                        _ => a.remote_play = next.hardware.adv.remote_play.clone(),
                    }
                    Ok(())
                })
                .await?;
            }
            f if f.starts_with("hardware.nets.") => {
                let nic: horcrux_common::VmNic = serde_json::from_value(val.clone())
                    .map_err(|e| Error::Validation(format!("{f}: {e}")))?;
                self.hotplug_nic(id, nic).await?;
            }
            f if f.starts_with("disks.") && f.ends_with(".size_gb") => {
                let i: usize = f["disks.".len()..f.len() - ".size_gb".len()]
                    .parse()
                    .unwrap_or(usize::MAX);
                self.update_disk(
                    id,
                    i,
                    DiskUpdate {
                        size_gb: val.as_u64(),
                        ..Default::default()
                    },
                )
                .await?;
            }
            f if f.starts_with("disks.") => {
                let spec: DiskSpec = serde_json::from_value(val.clone())
                    .map_err(|e| Error::Validation(format!("{f}: {e}")))?;
                self.hotplug_disk(id, spec).await?;
            }
            other => {
                return Err(Error::Validation(format!(
                    "{other} cannot change while the VM runs"
                )))
            }
        }
        Ok(())
    }

    /// Plug a new network card into the running QEMU (a tap on the card's
    /// bridge, then `netdev_add` + `device_add`); the card is stored.
    pub async fn hotplug_nic(&self, id: &str, mut nic: horcrux_common::VmNic) -> Result<VmConfig> {
        let (vm, sock) = self.running_qemu(id).await?;
        let caps = Caps::of(&vm.to_config(), true);
        if !caps.pci_hotplug() {
            return Err(Error::Conflict(caps.no_slot_reason()));
        }
        if nic.attach == horcrux_common::NicAttach::Macvtap {
            return Err(Error::Conflict(
                "a macvtap card is added after a restart".into(),
            ));
        }
        let i = vm.hardware.nets.len();
        if i >= horcrux_common::MAX_VM_NICS {
            return Err(Error::Validation(format!(
                "a VM has at most {} network cards",
                horcrux_common::MAX_VM_NICS
            )));
        }
        if nic.mac.is_none() {
            nic.mac = Some(super::hardware::generate_mac());
        }
        let tap = qemu::tap_name(&vm.id, i);
        qemu::HostNet::system().setup_tap(&vm, i, &nic).await?;
        let cleanup = |tap: String| async move {
            if let Ok(name) = horcrux_helper::proto::IfName::new(&tap) {
                let _ = tokio::task::spawn_blocking(move || {
                    horcrux_helper::client::backend()
                        .call(horcrux_helper::proto::Op::LinkDelete { name })
                })
                .await;
            }
        };
        if let Err(e) = qmp_command(
            &sock,
            json!({"execute": "netdev_add", "arguments": {
                "type": "tap", "id": format!("net{i}"), "ifname": tap,
                "script": "no", "downscript": "no"}}),
        )
        .await
        {
            cleanup(tap).await;
            return Err(e);
        }
        let mut dev = json!({
            "driver": nic.model.qemu_device(),
            "netdev": format!("net{i}"),
            "id": format!("nic{i}"),
        });
        if let Some(mac) = &nic.mac {
            dev["mac"] = json!(mac);
        }
        if let Err(e) = add_pci_device(&sock, &caps, dev).await {
            let _ = qmp_command(
                &sock,
                json!({"execute": "netdev_del", "arguments": {"id": format!("net{i}")}}),
            )
            .await;
            cleanup(tap).await;
            return Err(e);
        }
        self.mutate_vm(id, |vm| {
            vm.hardware.nets.push(nic);
            Ok(())
        })
        .await
    }

    /// Attach a new empty disk to the running QEMU (image created first,
    /// then `blockdev-add` + `device_add`); the disk is stored.
    pub async fn hotplug_disk(&self, id: &str, spec: DiskSpec) -> Result<VmConfig> {
        let (vm, sock) = self.running_qemu(id).await?;
        let caps = Caps::of(&vm.to_config(), true);
        if !matches!(spec.bus.as_str(), "virtio" | "scsi") {
            return Err(Error::Conflict(
                "only VirtIO and SCSI disks are added while the VM runs".into(),
            ));
        }
        if spec.iothread {
            return Err(Error::Conflict(
                "a disk with an I/O thread is added after a restart".into(),
            ));
        }
        if !caps.pci_hotplug() {
            return Err(Error::Conflict(caps.no_slot_reason()));
        }
        let disk = self.new_disk_image(&vm, &spec).await?;
        let i = vm.all_disks().len();
        let node = qemu::disk_drive_id(i);
        let mut file = json!({"driver": "file", "filename": qemu::drive_file(&disk.path)});
        if matches!(disk.cache.as_str(), "none" | "directsync") {
            file["cache"] = json!({"direct": true});
        }
        let mut bd = json!({
            "node-name": node, "driver": qemu::disk_format(&disk.path), "file": file,
        });
        if disk.discard {
            bd["discard"] = json!("unmap");
        }
        let attach = async {
            qmp_command(&sock, json!({"execute": "blockdev-add", "arguments": bd})).await?;
            let r = if disk.disk_type == "virtio" {
                add_pci_device(
                    &sock,
                    &caps,
                    json!({"driver": "virtio-blk-pci", "drive": node, "id": qemu::disk_device_id(i)}),
                )
                .await
            } else {
                add_pci_device(
                    &sock,
                    &caps,
                    json!({"driver": "virtio-scsi-pci", "id": format!("scsihw{i}")}),
                )
                .await?;
                qmp_command(
                    &sock,
                    json!({"execute": "device_add", "arguments": {
                        "driver": "scsi-hd", "bus": format!("scsihw{i}.0"),
                        "drive": node, "id": qemu::disk_device_id(i)}}),
                )
                .await
                .map(|_| ())
            };
            if r.is_err() {
                let _ = qmp_command(
                    &sock,
                    json!({"execute": "blockdev-del", "arguments": {"node-name": node}}),
                )
                .await;
            }
            r
        };
        if let Err(e) = attach.await {
            qemu::remove_disk_file(&disk.path).await;
            return Err(e);
        }
        let d = disk.clone();
        self.mutate_vm(id, move |vm| {
            let mut all = vm.all_disks();
            all.push(d);
            vm.disks = all;
            Ok(())
        })
        .await
    }

    /// Merge waiting edits into a STOPPED VM's configuration now.
    pub async fn fold_pending(&self, id: &str) -> Result<VmConfig> {
        let mut vms = self.vms.write().await;
        self.hydrate(&mut vms, id).await?;
        let vm = vms
            .get_mut(id)
            .ok_or_else(|| Error::VmNotFound(id.to_string()))?;
        if QemuManager::process_running(&vm.id) {
            return Err(Error::Conflict(format!("VM {id} is running")));
        }
        self.apply_pending_at_start(vm).await;
        let config = vm.to_config();
        if let Some(db) = &self.db {
            db.update_vm(&config).await?;
        }
        Ok(config)
    }

    /// `PUT /api/vms/:id/config` for any VM: a stopped VM saves at once (as
    /// always); a running one goes through [`Self::apply_changes`]. Only
    /// fields that differ from what the VM runs now are edits, so a client
    /// that sends the whole form back never reverts a pending value (revert
    /// with `DELETE .../pending/:field`). Returns the VM and, for a running VM or a preview, the
    /// per-field result.
    pub async fn update_config_pending(
        &self,
        id: &str,
        upd: VmConfigUpdate,
        dry_run: bool,
        by: Option<String>,
    ) -> Result<(VmConfig, Option<ChangesResult>)> {
        let (cur, running) = self.vm_running(id).await?;
        if !running && !dry_run {
            let cur = if cur.hardware.adv.pending.is_empty() {
                cur
            } else {
                self.fold_pending(id).await?
            };
            let _ = cur;
            let cfg = self.update_config(id, upd).await?;
            return Ok((cfg, None));
        }
        // Compared with what the VM runs NOW: a form sent back unchanged
        // (it holds current values) is no edit, whatever is pending.
        let mut next = cur.clone();
        if let Some(n) = &upd.name {
            next.name = n.trim().to_string();
        }
        if let Some(c) = upd.cpus {
            next.cpus = c;
        }
        if let Some(m) = upd.memory {
            next.memory = m;
        }
        if let Some(hw) = &upd.hardware {
            next.hardware = hw.clone();
            next.hardware.adv.pending = cur.hardware.adv.pending.clone();
            next.hardware.tpm_state_expected = cur.hardware.tpm_state_expected;
        }
        let set = diff(&flatten(&cur), &flatten(&next));
        let r = self.apply_changes(id, set, dry_run, by).await?;
        let cfg = r.config.clone().unwrap_or(cur);
        Ok((cfg, Some(r)))
    }

    /// Put a snapshot's saved settings back (CPUs, memory, hardware): live where
    /// QEMU takes it, otherwise pending for the next start. The name, the disk
    /// list and the host-side switches (protection, lock, hook script, remote
    /// play) stay as they are.
    pub async fn restore_settings(
        &self,
        id: &str,
        saved: &VmConfig,
        by: Option<String>,
    ) -> Result<ChangesResult> {
        let (cur, running) = self.vm_running(id).await?;
        let cur = if running || cur.hardware.adv.pending.is_empty() {
            cur
        } else {
            self.fold_pending(id).await?
        };
        let mut want = saved.clone();
        want.hardware.adv.pending.clear();
        want.hardware.tpm_state_expected = cur.hardware.tpm_state_expected;
        let keep_as_is = [
            "hardware.adv.protection",
            "hardware.adv.lock",
            "hardware.adv.hookscript",
            "hardware.adv.remote_play",
        ];
        let set: BTreeMap<String, Value> = diff(&flatten(&cur), &flatten(&want))
            .into_iter()
            .filter(|(k, _)| {
                (k == "cpus" || k == "memory" || k.starts_with("hardware."))
                    && !keep_as_is.contains(&k.as_str())
            })
            .collect();
        self.apply_changes(id, set, false, by).await
    }

    /// At the start of a VM's QEMU: merge what waited. Returns one line per
    /// applied change (for the start task's log). Values that no longer
    /// validate are dropped, never a failed start.
    pub(super) async fn apply_pending_at_start(&self, vm: &mut qemu::QemuVm) -> Vec<String> {
        if vm.hardware.adv.pending.is_empty() {
            return Vec::new();
        }
        let cfg = vm.to_config();
        let pending = cfg.hardware.adv.pending.clone();
        let (mut next, dropped) = merge_pending(&cfg);
        let mut lines: Vec<String> = pending
            .keys()
            .filter(|k| {
                !dropped.iter().any(|(d, _)| d == *k)
                    && (!k.starts_with("disks.") || k.ends_with(".size_gb"))
            })
            .map(|k| format!("applied pending {k}"))
            .collect();
        for (k, why) in &dropped {
            lines.push(format!("dropped pending {k}: {why}"));
            tracing::warn!("VM {}: pending {k} dropped at start: {why}", vm.id);
        }
        // Disks that were added while the VM ran and could not be plugged in.
        for (k, p) in pending
            .iter()
            .filter(|(k, _)| k.starts_with("disks.") && !k.ends_with(".size_gb"))
        {
            match serde_json::from_value::<DiskSpec>(p.value.clone()) {
                Ok(spec) => match self.new_disk_image(vm, &spec).await {
                    Ok(d) => {
                        next.disks.push(d);
                        lines.push(format!("applied pending {k}"));
                    }
                    Err(e) => lines.push(format!("dropped pending {k}: {e}")),
                },
                Err(e) => lines.push(format!("dropped pending {k}: {e}")),
            }
        }
        // Disk sizes: the image grows too.
        for (k, p) in pending
            .iter()
            .filter(|(k, _)| k.starts_with("disks.") && k.ends_with(".size_gb"))
        {
            if let (Some(i), Some(size)) = (
                k["disks.".len()..k.len() - ".size_gb".len()]
                    .parse::<usize>()
                    .ok(),
                p.value.as_u64(),
            ) {
                if let Some(d) = next.disks.get(i) {
                    if let Err(e) = super::hardware::resize_image(&d.path, size).await {
                        lines.push(format!("dropped pending {k}: {e}"));
                        next.disks[i].size_gb = cfg.disks.get(i).map(|d| d.size_gb).unwrap_or(size);
                    }
                }
            }
        }
        next.hardware.adv.pending.clear();
        vm.name = next.name;
        vm.cpus = next.cpus;
        vm.memory = next.memory;
        vm.hardware = next.hardware;
        vm.disks = next.disks;
        if let Some(d0) = vm.disks.first() {
            vm.disk_size = d0.size_gb;
        }
        if !lines.is_empty() {
            tracing::info!(
                "VM {}: applied {} pending change(s) at start: {}",
                vm.id,
                lines.len(),
                lines.join("; ")
            );
        }
        lines
    }
}

/// `device_add` on the first PCI place that takes it: no bus on i440FX,
/// one of the spare root ports on q35.
async fn add_pci_device(sock: &std::path::Path, caps: &Caps, dev: Value) -> Result<()> {
    if caps.machine != MachineType::Q35 {
        return qmp_command(sock, json!({"execute": "device_add", "arguments": dev}))
            .await
            .map(|_| ());
    }
    let mut last: Option<Error> = None;
    for n in 0..caps.hotplug_slots {
        let mut d = dev.clone();
        d["bus"] = json!(qemu::hotplug_port_id(n));
        match qmp_command(sock, json!({"execute": "device_add", "arguments": d})).await {
            Ok(_) => return Ok(()),
            Err(e) => last = Some(e),
        }
    }
    Err(last.unwrap_or_else(|| Error::Conflict(caps.no_slot_reason())))
}

#[cfg(test)]
mod tests {
    use super::*;
    use horcrux_common::{VmDisk, VmHardware, VmNic, VmStatus};

    fn cfg() -> VmConfig {
        VmConfig {
            id: "vm-1".into(),
            name: "t".into(),
            hypervisor: VmHypervisor::Qemu,
            memory: 2048,
            cpus: 2,
            disk_size: 10,
            status: VmStatus::Running,
            architecture: VmArchitecture::X86_64,
            disks: vec![VmDisk {
                path: "/x/vm-1.qcow2".into(),
                size_gb: 10,
                disk_type: "virtio".into(),
                ..Default::default()
            }],
            display: Default::default(),
            hardware: VmHardware {
                nets: vec![VmNic {
                    model: Default::default(),
                    bridge: "vmbr0".into(),
                    attach: Default::default(),
                    mac: Some("02:00:00:00:00:01".into()),
                    vlan: None,
                    rate_mbps: None,
                    mtu: None,
                    queues: None,
                    macvtap_multicast: Default::default(),
                    pci_slot: None,
                    pci_bus: None,
                }],
                ..Default::default()
            },
        }
    }

    fn caps(c: &VmConfig) -> Caps {
        Caps::of(c, true)
    }

    #[test]
    fn flatten_and_diff_find_only_real_changes() {
        let a = cfg();
        let mut b = cfg();
        b.memory = 4096;
        b.hardware.balloon = true;
        b.hardware.adv.max_cpus = Some(8);
        let d = diff(&flatten(&a), &flatten(&b));
        let keys: Vec<&str> = d.keys().map(String::as_str).collect();
        assert_eq!(
            keys,
            ["hardware.adv.max_cpus", "hardware.balloon", "memory"]
        );
        // off == absent: no change
        assert!(diff(&flatten(&a), &flatten(&cfg())).is_empty());
    }

    #[test]
    fn disk_entries_only_differ_by_size_or_when_new() {
        let a = cfg();
        let mut b = cfg();
        b.disks[0].cache = "none".into();
        assert!(diff(&flatten(&a), &flatten(&b)).is_empty());
        b.disks[0].size_gb = 20;
        assert_eq!(
            diff(&flatten(&a), &flatten(&b)).keys().collect::<Vec<_>>(),
            ["disks.0.size_gb"]
        );
    }

    #[test]
    fn apply_set_edits_fields_nics_and_removes_cards() {
        let a = cfg();
        let mut set = BTreeMap::new();
        set.insert("memory".to_string(), json!(4096));
        set.insert("hardware.balloon".to_string(), json!(true));
        set.insert("hardware.adv.max_memory_mb".to_string(), json!(8192));
        set.insert(
            "hardware.nets.1".to_string(),
            json!({"model": "e1000e", "bridge": "vmbr1"}),
        );
        let n = apply_set(&a, &set).unwrap();
        assert_eq!(n.memory, 4096);
        assert!(n.hardware.balloon);
        assert_eq!(n.hardware.adv.max_memory_mb, Some(8192));
        assert_eq!(n.hardware.nets.len(), 2);
        assert_eq!(n.hardware.nets[1].bridge, "vmbr1");
        // null removes; off-by-one add is refused
        let rm = BTreeMap::from([("hardware.nets.0".to_string(), Value::Null)]);
        assert!(apply_set(&a, &rm).unwrap().hardware.nets.is_empty());
        let gap = BTreeMap::from([("hardware.nets.3".to_string(), json!({"bridge": "b"}))]);
        assert!(apply_set(&a, &gap)
            .unwrap_err()
            .contains("next free card is net1"));
        // null clears an optional field
        let mut c = cfg();
        c.hardware.adv.max_cpus = Some(8);
        let clear = BTreeMap::from([("hardware.adv.max_cpus".to_string(), Value::Null)]);
        assert_eq!(apply_set(&c, &clear).unwrap().hardware.adv.max_cpus, None);
    }

    #[test]
    fn cpus_and_memory_grow_live_only_with_a_max() {
        let mut c = cfg();
        let (m, why, _) = classify("memory", &c, &json!(4096), &caps(&c));
        assert_eq!(m, ApplyMode::Restart, "{why}");
        assert!(why.contains("max memory"));
        c.hardware.adv.max_memory_mb = Some(8192);
        c.hardware.adv.max_cpus = Some(4);
        assert_eq!(
            classify("memory", &c, &json!(4096), &caps(&c)).0,
            ApplyMode::Live
        );
        assert_eq!(
            classify("memory", &c, &json!(4100), &caps(&c)).0,
            ApplyMode::Restart
        );
        assert_eq!(
            classify("memory", &c, &json!(1024), &caps(&c)).0,
            ApplyMode::Restart
        );
        assert_eq!(
            classify("memory", &c, &json!(16384), &caps(&c)).0,
            ApplyMode::Restart
        );
        assert_eq!(
            classify("cpus", &c, &json!(4), &caps(&c)).0,
            ApplyMode::Live
        );
        assert_eq!(
            classify("cpus", &c, &json!(1), &caps(&c)).0,
            ApplyMode::Restart
        );
        assert_eq!(
            classify("cpus", &c, &json!(8), &caps(&c)).0,
            ApplyMode::Restart
        );
    }

    #[test]
    fn cards_and_disks_need_a_hotplug_place() {
        let mut c = cfg();
        let nic = json!({"model": "virtio", "bridge": "vmbr0"});
        // i440FX hot-plugs natively
        assert_eq!(
            classify("hardware.nets.1", &c, &nic, &caps(&c)).0,
            ApplyMode::Live
        );
        c.hardware.machine = MachineType::Q35;
        let (m, why, _) = classify("hardware.nets.1", &c, &nic, &caps(&c));
        assert_eq!(m, ApplyMode::Restart);
        assert!(why.contains("hot-plug slot"), "{why}");
        c.hardware.adv.hotplug_slots = Some(2);
        assert_eq!(
            classify("hardware.nets.1", &c, &nic, &caps(&c)).0,
            ApplyMode::Live
        );
        // editing or removing a card, and ide disks, wait for a restart
        assert_eq!(
            classify("hardware.nets.0", &c, &nic, &caps(&c)).0,
            ApplyMode::Restart
        );
        assert_eq!(
            classify("hardware.nets.0", &c, &Value::Null, &caps(&c)).0,
            ApplyMode::Restart
        );
        assert_eq!(
            classify(
                "disks.1",
                &c,
                &json!({"size_gb": 5, "bus": "virtio"}),
                &caps(&c)
            )
            .0,
            ApplyMode::Live
        );
        assert_eq!(
            classify(
                "disks.1",
                &c,
                &json!({"size_gb": 5, "bus": "ide"}),
                &caps(&c)
            )
            .0,
            ApplyMode::Restart
        );
        assert_eq!(
            classify("disks.0.size_gb", &c, &json!(20), &caps(&c)).0,
            ApplyMode::Live
        );
        assert_eq!(
            classify("disks.0.size_gb", &c, &json!(5), &caps(&c)).0,
            ApplyMode::Blocked
        );
    }

    /// Queues of a card are never applied to a running VM: adding a card
    /// with queues or changing the count of one is refused (stop the VM first);
    /// an unchanged card keeps its ordinary restart-class answer.
    #[test]
    fn nic_queues_on_a_running_vm_are_blocked() {
        let mut c = cfg();
        assert!(!c.hardware.nets.is_empty());
        let mut with = serde_json::to_value(&c.hardware.nets[0]).unwrap();
        with["queues"] = json!(2);
        let (m, why, _) = classify("hardware.nets.1", &c, &with, &caps(&c));
        assert_eq!(m, ApplyMode::Blocked, "{why}");
        assert!(why.contains("stopped VM"), "{why}");
        let (m, _, _) = classify("hardware.nets.0", &c, &with, &caps(&c));
        assert_eq!(m, ApplyMode::Blocked);
        // an edit that leaves the count alone stays a restart-class change
        let plain = serde_json::to_value(&c.hardware.nets[0]).unwrap();
        assert_eq!(
            classify("hardware.nets.0", &c, &plain, &caps(&c)).0,
            ApplyMode::Restart
        );
        c.hardware.nets[0].queues = Some(2);
        assert_eq!(
            classify("hardware.nets.0", &c, &with, &caps(&c)).0,
            ApplyMode::Restart
        );
        with["queues"] = json!(3);
        assert_eq!(
            classify("hardware.nets.0", &c, &with, &caps(&c)).0,
            ApplyMode::Blocked
        );
    }

    #[test]
    fn host_side_fields_are_live_and_the_rest_waits_and_a_lock_blocks() {
        let mut c = cfg();
        assert_eq!(
            classify("name", &c, &json!("n"), &caps(&c)).0,
            ApplyMode::Live
        );
        assert_eq!(
            classify("hardware.cdrom", &c, &json!("a.iso"), &caps(&c)).0,
            ApplyMode::Live
        );
        assert_eq!(
            classify("hardware.machine", &c, &json!("q35"), &caps(&c)).0,
            ApplyMode::Restart
        );
        assert_eq!(
            classify("hardware.tpm", &c, &json!(true), &caps(&c)).0,
            ApplyMode::Restart
        );
        c.hardware.adv.lock = Some("manual".into());
        let (m, why, _) = classify("name", &c, &json!("n"), &caps(&c));
        assert_eq!(m, ApplyMode::Blocked);
        assert!(why.contains("locked"));
    }

    #[test]
    fn pending_merge_keeps_valid_values_and_drops_a_stale_one() {
        let mut c = cfg();
        let mk = |v: Value| PendingChange {
            value: v,
            since: 1,
            by: None,
        };
        c.hardware
            .adv
            .pending
            .insert("memory".into(), mk(json!(4096)));
        c.hardware
            .adv
            .pending
            .insert("hardware.adv.max_memory_mb".into(), mk(json!(8192)));
        let (n, dropped) = merge_pending(&c);
        assert!(dropped.is_empty(), "{dropped:?}");
        assert_eq!((n.memory, n.hardware.adv.max_memory_mb), (4096, Some(8192)));
        assert!(n.hardware.adv.pending.is_empty());
        // max memory below memory is invalid on its own; the good field still applies
        c.hardware
            .adv
            .pending
            .insert("hardware.adv.max_memory_mb".into(), mk(json!(1000)));
        let (n, dropped) = merge_pending(&c);
        assert_eq!(n.memory, 4096);
        assert_eq!(dropped.len(), 1, "{dropped:?}");
        assert_eq!(dropped[0].0, "hardware.adv.max_memory_mb");
        assert_eq!(n.hardware.adv.max_memory_mb, None);
    }

    #[test]
    fn effective_shows_what_the_next_start_runs() {
        let mut c = cfg();
        c.hardware.adv.pending.insert(
            "hardware.balloon".into(),
            PendingChange {
                value: json!(true),
                since: 1,
                by: None,
            },
        );
        let e = VmManager::effective(&c);
        assert!(e.hardware.balloon);
        assert_eq!(e.hardware.adv.pending.len(), 1);
        assert!(!c.hardware.balloon);
    }
}
