//! Create a virtual machine, on one page: what is it, how big, when. Choosing Windows 11 sets UEFI, a TPM and the
//! virtio drivers disc for you (Proxmox needs the OS tab and five more choices for the same). The right-hand panel says
//! what the VM will take from this node, from the node's own figures. Everything the classic form offered is under
//! "More options": VM ID, hypervisor, architecture, disks, network cards, CD-ROMs, boot order, CPU, chipset, firmware,
//! Secure Boot, TPM and the display.

use super::console::DisplayForm;
use super::shared::plain_error;
use crate::api::{self, VmHostOptions};
use crate::ui2::components::{Banner, Btn, LinkBtn, PageHead};
use crate::ui2::icons::Icon;
use crate::ui2::live::use_live;
use crate::ui2::ui::use_ui;
use crate::ui2::{fmt, links};
use horcrux_common::{
    BootDevice, Firmware, MachineType, NicModel, PciLayout, TpmModel, VmArchitecture, VmConfig,
    VmDisk, VmDisplay, VmHardware, VmHypervisor, VmNic, VmStatus,
};
use leptos::*;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum OsKind {
    Linux,
    Windows,
    Other,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Source {
    Iso,
    Cloud,
    Nothing,
}

// ---- pure rules (tested natively) -------------------------------------------------------------------------------

/// The first free `vm-<N>` ID from 100 up.
pub fn next_free_vm_id(existing: &[String]) -> String {
    (100u32..)
        .map(|n| format!("vm-{n}"))
        .find(|id| !existing.iter().any(|e| e == id))
        .unwrap_or_else(|| "vm-100".into())
}

/// Why `id` can't be a new VM's ID (the server's rules), or `None`.
pub fn vm_id_problem(id: &str, existing: &[String]) -> Option<String> {
    let id = id.trim();
    if id.is_empty() {
        return Some("Enter a VM ID".into());
    }
    if id.len() > 64 {
        return Some("The VM ID can have at most 64 characters".into());
    }
    if id.starts_with('-') || !id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
        return Some("The VM ID can only contain letters, digits and hyphens (not first)".into());
    }
    if existing.iter().any(|e| e == id) {
        return Some(format!("A VM with the ID {id} already exists"));
    }
    None
}

/// Why `name` is not a valid VM name (the server's rules), or `None`.
pub fn vm_name_problem(name: &str) -> Option<String> {
    let name = name.trim();
    if name.is_empty() {
        return Some("Give it a name".into());
    }
    if name.len() > 255 {
        return Some("The name can have at most 255 characters".into());
    }
    if !name
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return Some("Use letters, digits, - and _ in the name (no spaces)".into());
    }
    None
}

/// What the chosen operating system sets on the hardware, and what is missing on this node for it.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct Preset {
    pub machine: MachineType,
    pub firmware: Firmware,
    pub tpm: bool,
    pub secure_boot: bool,
    pub disk_bus: &'static str,
    pub nic: NicModel,
    /// Attach the virtio drivers disc.
    pub virtio_disc: bool,
    pub min_memory_mb: u64,
    pub min_disk_gb: u64,
    /// Things this node lacks for this choice, in words.
    pub missing: Vec<&'static str>,
}

pub fn preset(os: OsKind, ovmf: bool, swtpm: bool, virtio_iso: bool) -> Preset {
    match os {
        OsKind::Linux => Preset {
            machine: if ovmf {
                MachineType::Q35
            } else {
                MachineType::I440fx
            },
            firmware: if ovmf {
                Firmware::Ovmf
            } else {
                Firmware::Seabios
            },
            disk_bus: "virtio",
            nic: NicModel::Virtio,
            ..Default::default()
        },
        OsKind::Windows => {
            let mut missing = Vec::new();
            if !ovmf {
                missing.push("UEFI firmware (OVMF, sys-firmware/edk2-bin)");
            }
            if !swtpm {
                missing.push("the TPM emulator (swtpm, app-crypt/swtpm)");
            }
            Preset {
                machine: MachineType::Q35,
                firmware: if ovmf {
                    Firmware::Ovmf
                } else {
                    Firmware::Seabios
                },
                tpm: swtpm,
                secure_boot: false,
                // Windows setup sees a virtio disk only with the drivers: without them, SATA and an Intel NIC install as is.
                disk_bus: if virtio_iso { "virtio" } else { "sata" },
                nic: if virtio_iso {
                    NicModel::Virtio
                } else {
                    NicModel::E1000e
                },
                virtio_disc: virtio_iso,
                min_memory_mb: 4096,
                min_disk_gb: 64,
                missing,
            }
        }
        OsKind::Other => Preset {
            machine: MachineType::I440fx,
            firmware: Firmware::Seabios,
            disk_bus: "sata",
            nic: NicModel::E1000,
            ..Default::default()
        },
    }
}

/// A virtio-win drivers disc in the library (by its name).
pub fn find_virtio_iso(isos: &[api::IsoFile]) -> Option<&api::IsoFile> {
    isos.iter().find(|i| {
        let n = i.name.to_lowercase();
        !i.downloading
            && i.error.is_none()
            && n.contains("virtio")
            && n.contains("win")
            && n.ends_with(".iso")
    })
}

/// The memory a new VM wants, against what the node has left. `None` = fits.
pub fn memory_problem(want_mb: u64, headroom_mb: i64, start: bool) -> Option<String> {
    if !start {
        return None;
    }
    if (want_mb as i64) > headroom_mb {
        Some(format!(
            "It wants {} and this node has {} left for guests. It can be created, but it will not start until something else stops.",
            fmt::mib(want_mb),
            fmt::mib(headroom_mb.max(0) as u64)
        ))
    } else {
        None
    }
}

fn step_index(steps: &[u64], v: u64) -> usize {
    steps
        .iter()
        .enumerate()
        .min_by_key(|(_, s)| (**s as i64 - v as i64).abs())
        .map(|(i, _)| i)
        .unwrap_or(0)
}

// ---- small pieces -------------------------------------------------------------------------------------------------

/// A slider over sensible stops plus a box to type the exact number. `scale`: 1024 shows a MB value in GiB.
#[component]
fn Size(
    label: &'static str,
    id: &'static str,
    value: RwSignal<u64>,
    #[prop(into)] steps: Signal<Vec<u64>>,
    #[prop(into)] limit: Signal<u64>,
    unit: &'static str,
    #[prop(default = 1.0)] scale: f64,
    #[prop(into)] shown: Signal<String>,
) -> impl IntoView {
    let _ = shown; // the number box carries the value; the prop stays for callers
    view! {
        <label for=id>{label}</label>
        <div class="row nw" data-testid=format!("{id}-wrap")>
            <input type="range" class="grow" id=id min="0" prop:max=move || steps.with(|s| s.len().saturating_sub(1)).to_string() step="1" data-testid=id
                aria-label=label
                prop:value=move || steps.with(|s| step_index(s, value.get())).to_string()
                on:input=move |e| {
                    let i: usize = event_target_value(&e).parse().unwrap_or(0);
                    if let Some(v) = steps.with(|s| s.get(i).copied()) { value.set(v); }
                }/>
            <input type="number" class="in" style="width:84px" min="0" step={if scale > 1.0 { "0.5" } else { "1" }} data-testid=format!("{id}-num")
                aria-label=format!("{label} in {unit}")
                prop:value=move || { let v = value.get() as f64 / scale; if (v.fract()).abs() < 0.001 { format!("{}", v as u64) } else { format!("{v:.1}") } }
                on:change=move |e| {
                    if let Ok(x) = event_target_value(&e).trim().parse::<f64>() {
                        let v = (x * scale).round().max(1.0) as u64;
                        value.set(v);
                    }
                }/>
            <span class="muted" style="min-width:34px">{unit}</span>
        </div>
        {move || (limit.get() > 0 && value.get() > limit.get()).then(|| view! {
            <div class="hintt" style="margin-top:4px" data-testid=format!("{id}-over")>{format!("More than this node can give: at most {} fits.", limit.get() as f64 / scale)}</div>
        })}
    }
}

#[component]
fn Tile(
    title: &'static str,
    detail: &'static str,
    #[prop(into)] on: Signal<bool>,
    testid: &'static str,
    on_pick: Callback<()>,
) -> impl IntoView {
    view! {
        <button type="button" class="opt" style="text-align:left" class:on=move || on.get() role="radio" aria-checked=move || on.get().to_string() data-testid=testid
            on:click=move |_| on_pick.call(())>
            <div><b style="font-weight:650;color:var(--text)">{title}</b><span>{detail}</span></div>
        </button>
    }
}

fn nic_model_of(v: &str) -> NicModel {
    match v {
        "e1000" => NicModel::E1000,
        "e1000e" => NicModel::E1000e,
        "rtl8139" => NicModel::Rtl8139,
        "vmxnet3" => NicModel::Vmxnet3,
        _ => NicModel::Virtio,
    }
}
fn nic_model_value(m: NicModel) -> &'static str {
    match m {
        NicModel::Virtio => "virtio",
        NicModel::E1000 => "e1000",
        NicModel::E1000e => "e1000e",
        NicModel::Rtl8139 => "rtl8139",
        NicModel::Vmxnet3 => "vmxnet3",
    }
}

const DISK_BUSES: [(&str, &str); 5] = [
    (
        "virtio",
        "VirtIO Block (fastest; Linux, Windows with the virtio drivers)",
    ),
    ("scsi", "SCSI (VirtIO SCSI; discard and SSD flag)"),
    ("sata", "SATA (works without drivers)"),
    ("ide", "IDE (very old guests)"),
    ("default", "Legacy default (IDE)"),
];
const DISK_CACHES: [(&str, &str); 6] = [
    ("", "Default (writeback)"),
    ("none", "No cache (direct I/O)"),
    ("writethrough", "Write through"),
    ("writeback", "Write back"),
    ("directsync", "Direct sync"),
    ("unsafe", "Unsafe (ignores flushes)"),
];
const CPU_TYPES: [(&str, &str); 7] = [
    ("", "Default (QEMU's own)"),
    ("host", "host (all host CPU features; KVM only)"),
    ("max", "max (everything QEMU can offer)"),
    ("x86-64-v2-AES", "x86-64-v2-AES (portable)"),
    ("x86-64-v3", "x86-64-v3 (AVX2; Haswell / Zen and newer)"),
    ("kvm64", "kvm64"),
    ("qemu64", "qemu64"),
];

/// Bus, cache and the three switches of one disk.
#[component]
fn DiskOptions(
    disk: RwSignal<VmDisk>,
    #[prop(into)] pools: Signal<Vec<api::VmDiskPool>>,
    prefix: String,
) -> impl IntoView {
    view! {
        <select class="in" aria-label="Disk bus" data-testid=format!("{prefix}-bus") on:change=move |e| { let v = event_target_value(&e); disk.update(|d| d.disk_type = v) }>
            {DISK_BUSES.iter().map(|(v, l)| view! { <option value=*v selected=move || disk.get().disk_type == *v>{*l}</option> }).collect_view()}
        </select>
        <select class="in" aria-label="Disk cache mode" on:change=move |e| { let v = event_target_value(&e); disk.update(|d| d.cache = v) }>
            {DISK_CACHES.iter().map(|(v, l)| view! { <option value=*v selected=move || disk.get().cache == *v>{*l}</option> }).collect_view()}
        </select>
        <label class="row"><input type="checkbox" class="cb" prop:checked=move || disk.get().discard on:change=move |e| { let v = event_target_checked(&e); disk.update(|d| d.discard = v) }/>" Discard"</label>
        <label class="row"><input type="checkbox" class="cb" prop:checked=move || disk.get().ssd on:change=move |e| { let v = event_target_checked(&e); disk.update(|d| d.ssd = v) }/>" SSD"</label>
        <label class="row"><input type="checkbox" class="cb" prop:checked=move || disk.get().iothread on:change=move |e| { let v = event_target_checked(&e); disk.update(|d| d.iothread = v) }/>" I/O thread"</label>
        <select class="in" aria-label="Storage" on:change=move |e| { let v = event_target_value(&e); disk.update(|d| d.storage = (!v.is_empty()).then_some(v)) }>
            <option value="" selected=move || disk.get().storage.is_none()>"VM storage directory"</option>
            {move || pools.get().into_iter().map(|p| { let id = p.id.clone(); let id2 = id.clone();
                view! { <option value=id selected=move || disk.get().storage.as_deref() == Some(id2.as_str())>{format!("{} ({} GiB free)", p.name, p.available)}</option> } }).collect_view()}
        </select>
    }
}

// ---- the page -----------------------------------------------------------------------------------------------------

#[component]
pub fn CreateVmPage() -> impl IntoView {
    let ui = use_ui();
    let live = use_live();
    let features = crate::features::use_features();

    let name = create_rw_signal(String::new());
    let name_touched = create_rw_signal(false);
    let vm_id = create_rw_signal(String::new());
    let id_touched = create_rw_signal(false);
    let existing = create_rw_signal(Vec::<String>::new());
    let os = create_rw_signal(OsKind::Linux);
    let source = create_rw_signal(Source::Iso);
    let iso = create_rw_signal(String::new());
    let image = create_rw_signal(String::new());
    let cpus = create_rw_signal(2u64);
    let memory = create_rw_signal(4096u64);
    let disk_gb = create_rw_signal(32u64);
    let bridge = create_rw_signal(String::new());
    let start_after = create_rw_signal(true);
    let hypervisor = create_rw_signal(VmHypervisor::Qemu);
    let arch = create_rw_signal(VmArchitecture::X86_64);
    let display = create_rw_signal(VmDisplay::default());
    let hardware = create_rw_signal(VmHardware::default());
    let disk0 = create_rw_signal(VmDisk {
        disk_type: "virtio".into(),
        ..Default::default()
    });
    let extra_disks = create_rw_signal(Vec::<RwSignal<VmDisk>>::new());
    let owner = Owner::current();
    let opts = create_rw_signal(None::<VmHostOptions>);
    let creating = create_rw_signal(false);
    let error = create_rw_signal(None::<String>);
    let created_id = create_rw_signal(None::<String>);
    let baseline = create_rw_signal(None::<String>);
    let add_iso_url = create_rw_signal(String::new());
    let add_iso_busy = create_rw_signal(None::<String>);
    let file_input = create_node_ref::<html::Input>();

    let instance = Signal::derive(move || !matches!(hypervisor.get(), VmHypervisor::Qemu));
    let has_ovmf = move || opts.get().map(|o| o.ovmf).unwrap_or(true);
    let has_swtpm = move || opts.get().map(|o| o.swtpm).unwrap_or(true);
    let virtio_iso = move || {
        opts.with(|o| {
            o.as_ref()
                .and_then(|o| find_virtio_iso(&o.isos).map(|i| i.path.clone()))
        })
    };

    // Apply the operating system's choices to the hardware (and again when the library or the host facts arrive).
    let apply_preset = move || {
        let vio = virtio_iso();
        let p = preset(os.get_untracked(), has_ovmf(), has_swtpm(), vio.is_some());
        hardware.update(|h| {
            h.machine = p.machine;
            h.firmware = p.firmware;
            h.tpm = p.tpm;
            h.tpm_model = if p.tpm { Some(TpmModel::Crb) } else { None };
            h.secure_boot = p.secure_boot;
            for n in h.nets.iter_mut() {
                n.model = p.nic;
            }
            if let Some(vio) = vio.clone() {
                h.extra_cdroms.retain(|c| *c != vio);
                if p.virtio_disc {
                    h.extra_cdroms.push(vio);
                }
            }
        });
        disk0.update(|d| d.disk_type = p.disk_bus.to_string());
        if p.min_memory_mb > 0 && memory.get_untracked() < p.min_memory_mb {
            memory.set(p.min_memory_mb);
        }
        if p.min_disk_gb > 0 && disk_gb.get_untracked() < p.min_disk_gb {
            disk_gb.set(p.min_disk_gb);
        }
    };

    spawn_local(async move {
        if let Ok(vms) = api::get_vms().await {
            let ids: Vec<String> = vms.into_iter().map(|v| v.id).collect();
            if !horcrux_ui_base::while_mounted!(id_touched.try_get_untracked()) {
                let _ = vm_id.try_set(next_free_vm_id(&ids));
            }
            let _ = existing.try_set(ids);
        }
        if let Ok(g) = api::get_cpu_groups().await {
            let _ = baseline.try_set(g.recommended_cpu_model.filter(|_| g.nodes.len() > 1));
        }
    });
    let load_options = move |first: bool| {
        spawn_local(async move {
            if let Ok(o) = api::get_vm_host_options().await {
                if first {
                    let dn = &o.default_networks;
                    let br = dn
                        .override_network
                        .clone()
                        .or_else(|| dn.qemu.clone())
                        .or_else(|| o.bridges.first().map(|b| b.name.clone()));
                    if let Some(b) = br {
                        let _ = bridge.try_set(b.clone());
                        let _ = hardware.try_update(|h| {
                            if h.nets.is_empty() {
                                h.nets.push(VmNic {
                                    model: NicModel::Virtio,
                                    bridge: b,
                                    attach: Default::default(),
                                    mac: None,
                                    vlan: None,
                                    rate_mbps: None,
                                    mtu: None,
                                    queues: None,
                                    macvtap_multicast: Default::default(),
                                    pci_slot: None,
                                    pci_bus: None,
                                });
                            }
                        });
                    }
                    let cpu_max = o.host.cpus.max(1) as u64;
                    if horcrux_ui_base::while_mounted!(cpus.try_get_untracked()) > cpu_max {
                        let _ = cpus.try_set(cpu_max);
                    }
                    let mem_max = o.host.max_vm_memory_mb;
                    if mem_max >= 512
                        && horcrux_ui_base::while_mounted!(memory.try_get_untracked()) > mem_max
                    {
                        let _ = memory.try_set(
                            *crate::components::memory_steps(mem_max)
                                .last()
                                .unwrap_or(&512),
                        );
                    }
                    // the first ISO of the library is the default install medium
                    if horcrux_ui_base::while_mounted!(iso.try_get_untracked()).is_empty() {
                        if let Some(i) = o.isos.iter().find(|i| {
                            !i.downloading
                                && i.error.is_none()
                                && find_virtio_iso(std::slice::from_ref(i)).is_none()
                        }) {
                            let _ = iso.try_set(i.path.clone());
                        }
                    }
                }
                let _ = opts.try_set(Some(o));
                if first {
                    apply_preset();
                }
            }
        });
    };
    load_options(true);

    let id_problem = move || vm_id_problem(&vm_id.get(), &existing.get());
    let name_problem = move || vm_name_problem(&name.get());
    let pools = Signal::derive(move || opts.get().map(|o| o.storage_pools).unwrap_or_default());
    let disk_free = Signal::derive(move || {
        opts.with(|o| {
            o.as_ref().map(|o| match disk0.get().storage {
                Some(id) => o
                    .storage_pools
                    .iter()
                    .find(|p| p.id == id)
                    .map(|p| p.available)
                    .unwrap_or(0),
                None => o.host.default_disk_available_gb,
            })
        })
        .unwrap_or(0)
    });
    let pool_name = Signal::derive(move || {
        opts.with(|o| {
            o.as_ref().and_then(|o| {
                disk0.get().storage.and_then(|id| {
                    o.storage_pools
                        .iter()
                        .find(|p| p.id == id)
                        .map(|p| p.name.clone())
                })
            })
        })
        .unwrap_or_else(|| "VM storage".to_string())
    });
    let cpu_steps = Signal::derive(move || {
        crate::components::cpu_steps(opts.get().map(|o| o.host.cpus).unwrap_or(4))
    });
    let mem_steps = Signal::derive(move || {
        crate::components::memory_steps(opts.get().map(|o| o.host.max_vm_memory_mb).unwrap_or(8192))
    });
    let dsk_steps = Signal::derive(move || {
        crate::components::disk_steps(if disk_free.get() > 0 {
            disk_free.get()
        } else {
            256
        })
    });
    let cpu_limit = Signal::derive(move || opts.get().map(|o| o.host.cpus as u64).unwrap_or(0));
    let mem_limit =
        Signal::derive(move || opts.get().map(|o| o.host.max_vm_memory_mb).unwrap_or(0));

    let isos = Signal::derive(move || {
        opts.get()
            .map(|o| {
                o.isos
                    .into_iter()
                    .filter(|i| !i.downloading && i.error.is_none())
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default()
    });
    let iso_label = Signal::derive(move || {
        let p = iso.get();
        isos.with(|l| l.iter().find(|i| i.path == p).map(|i| i.name.clone()))
    });

    // changing the chosen network changes the first card
    create_effect(move |_| {
        let b = bridge.get();
        hardware.update(|h| {
            if b.is_empty() {
                h.nets.clear();
            } else if let Some(n) = h.nets.first_mut() {
                n.bridge = b;
            } else {
                let model = preset(os.get_untracked(), true, true, virtio_iso().is_some()).nic;
                h.nets.push(VmNic {
                    model,
                    bridge: b,
                    attach: Default::default(),
                    mac: None,
                    vlan: None,
                    rate_mbps: None,
                    mtu: None,
                    queues: None,
                    macvtap_multicast: Default::default(),
                    pci_slot: None,
                    pci_bus: None,
                });
            }
        });
    });

    // what the VM does to this node
    let mem_now = Signal::derive(move || live.memory.get());
    let headroom = Signal::derive(move || mem_now.get().map(|m| m.headroom_mb));
    let running_guests = Signal::derive(move || {
        live.guests.with(|g| {
            g.iter()
                .filter(|g| g.state == crate::ui2::live::GState::Running)
                .count()
        })
    });
    let mem_problem = Signal::derive(move || {
        headroom.get().and_then(|h| {
            memory_problem(
                memory.get(),
                h,
                start_after.get() && !instance.get_untracked() || start_after.get(),
            )
        })
    });
    let node_name = Signal::derive(move || {
        live.host
            .with(|h| h.as_ref().map(|h| h.hostname.clone()))
            .unwrap_or_else(|| "this node".into())
    });

    let features_loaded = move || features.loaded();
    create_effect(move |_| {
        let current = match hypervisor.get_untracked() {
            VmHypervisor::Qemu => "qemu",
            VmHypervisor::Lxd => "lxd",
            VmHypervisor::Incus => "incus",
        };
        if features_loaded() && !features.has(current) {
            for (v, h) in [
                ("qemu", VmHypervisor::Qemu),
                ("incus", VmHypervisor::Incus),
                ("lxd", VmHypervisor::Lxd),
            ] {
                if features.has(v) {
                    hypervisor.set(h);
                    break;
                }
            }
        }
    });

    let add_iso = move || {
        let url = add_iso_url.get_untracked().trim().to_string();
        let file = file_input
            .get_untracked()
            .and_then(|i| i.files())
            .and_then(|f| f.get(0));
        if url.is_empty() && file.is_none() {
            return;
        }
        add_iso_busy.set(Some(if url.is_empty() {
            "Uploading".to_string()
        } else {
            "Downloading".to_string()
        }));
        spawn_local(async move {
            let r = match file {
                Some(f) if url.is_empty() => api::upload_iso("", f, None).await,
                _ => api::download_iso(&url, None, "", None).await,
            };
            match r {
                Ok(i) => {
                    ui.ok(format!("{} is in the library", i.name));
                    let _ = iso.try_set(i.path.clone());
                    let _ = add_iso_url.try_set(String::new());
                    load_options(false);
                }
                Err(e) => ui.bad(format!(
                    "Could not add the image: {}",
                    plain_error(&e.message)
                )),
            }
            let _ = add_iso_busy.try_set(None);
        });
    };

    let navigate_after = move |vm: VmConfig, start: bool| {
        spawn_local(async move {
            if start {
                if let Err(e) = api::start_vm(&vm.id).await {
                    let _ = error.try_set(Some(format!(
                        "VM {} was created, but starting it failed: {}",
                        vm.id,
                        plain_error(&e.message)
                    )));
                    let _ = creating.try_set(false);
                    return;
                }
                links::go(&format!("/vms/{}/console", vm.id));
            } else {
                links::go(&format!("/vms/{}", vm.id));
            }
        });
    };

    let submit = move || {
        name_touched.set(true);
        id_touched.set(true);
        if let Some(p) = name_problem().or_else(id_problem) {
            error.set(Some(p));
            return;
        }
        creating.set(true);
        error.set(None);
        let qemu = !instance.get_untracked();
        let mut hw = hardware.get_untracked();
        if qemu && source.get_untracked() == Source::Iso && !iso.get_untracked().is_empty() {
            hw.cdrom = Some(iso.get_untracked());
        }
        let mut d0 = disk0.get_untracked();
        d0.size_gb = disk_gb.get_untracked();
        let config = VmConfig {
            id: vm_id.get_untracked().trim().to_string(),
            name: name.get_untracked().trim().to_string(),
            hypervisor: hypervisor.get_untracked(),
            memory: memory.get_untracked(),
            cpus: cpus.get_untracked() as u32,
            disk_size: disk_gb.get_untracked(),
            status: VmStatus::Stopped,
            architecture: arch.get_untracked(),
            disks: if qemu {
                std::iter::once(d0)
                    .chain(
                        extra_disks
                            .get_untracked()
                            .iter()
                            .map(|d| d.get_untracked()),
                    )
                    .collect()
            } else {
                Vec::new()
            },
            display: display.get_untracked(),
            hardware: if qemu { hw } else { Default::default() },
        };
        let img = if qemu && source.get_untracked() != Source::Cloud {
            String::new()
        } else {
            image.get_untracked().trim().to_string()
        };
        let already = created_id.get_untracked();
        let start = start_after.get_untracked();
        spawn_local(async move {
            let result = match &already {
                Some(id) => api::get_vm(id).await,
                None if !qemu && !img.is_empty() => api::create_vm_from_image(config, &img).await,
                None => api::create_vm(config).await,
            };
            if let Ok(vm) = &result {
                let _ = created_id.try_set(Some(vm.id.clone()));
            }
            let created = match result {
                Ok(vm) if !img.is_empty() && qemu && already.is_none() => {
                    api::import_vm_disk(&vm.id, &img)
                        .await
                        .map_err(|e| api::ApiError {
                            message: format!(
                                "VM {} was created, but importing its disk failed: {}",
                                vm.id,
                                plain_error(&e.message)
                            ),
                        })
                }
                other => other,
            };
            match created {
                Ok(vm) => {
                    live.refresh();
                    navigate_after(vm, start)
                }
                Err(e) => {
                    let _ = error.try_set(Some(plain_error(&e.message)));
                    let _ = creating.try_set(false);
                }
            }
        });
    };

    let advanced_open = create_rw_signal(false);

    view! {
        <div class="page" data-testid="create-vm">
            <div class="faint" style="margin-bottom:4px"><a href="/vms" rel=links::rel("/vms")>"Guests"</a>" › New"</div>
            <PageHead title="Create a virtual machine" sub=""/>
            <div class="cols">
                <div class="col" style="display:grid;gap:12px">
                    // ---- 1 ----
                    <section class="card"><div class="card-h"><span class="step act">"1"</span>"What is it?"</div><div class="card-b">
                        <div class="frm">
                            <label for="cv-name">"Name"</label>
                            <div>
                                <input class="in" style="width:100%" id="cv-name" data-testid="cv-name" placeholder="e.g. wiki-01" autofocus
                                    prop:value=move || name.get() on:input=move |e| name.set(event_target_value(&e)) on:blur=move |_| name_touched.set(true)/>
                                {move || name_touched.get().then(name_problem).flatten().map(|p| view! { <div class="hintt" style="margin-top:4px;color:var(--crit-text)" data-testid="cv-name-problem">{p}</div> })}
                            </div>
                            {move || (!instance.get()).then(|| view! {
                                <label>"Type"</label>
                                <div style="display:grid;grid-template-columns:repeat(auto-fit,minmax(150px,1fr));gap:8px" role="radiogroup" aria-label="Type of guest">
                                    <Tile title="Linux" detail="UEFI, virtio disk and network" testid="cv-os-linux" on=Signal::derive(move || os.get() == OsKind::Linux)
                                        on_pick=Callback::new(move |_| { os.set(OsKind::Linux); apply_preset(); })/>
                                    <Tile title="Windows 11" detail="UEFI, TPM 2.0, virtio drivers disc" testid="cv-os-windows" on=Signal::derive(move || os.get() == OsKind::Windows)
                                        on_pick=Callback::new(move |_| { os.set(OsKind::Windows); apply_preset(); })/>
                                    <Tile title="Other" detail="BIOS, safest hardware" testid="cv-os-other" on=Signal::derive(move || os.get() == OsKind::Other)
                                        on_pick=Callback::new(move |_| { os.set(OsKind::Other); apply_preset(); })/>
                                </div>
                                <label>"Install from"</label>
                                <div style="display:grid;grid-template-columns:repeat(auto-fit,minmax(150px,1fr));gap:8px" role="radiogroup" aria-label="Install from">
                                    <Tile title="An ISO image" detail="From the library" testid="cv-src-iso" on=Signal::derive(move || source.get() == Source::Iso) on_pick=Callback::new(move |_| source.set(Source::Iso))/>
                                    <Tile title="Cloud image" detail="A ready-made disk" testid="cv-src-cloud" on=Signal::derive(move || source.get() == Source::Cloud) on_pick=Callback::new(move |_| source.set(Source::Cloud))/>
                                    <Tile title="Nothing" detail="Empty disk, boot later" testid="cv-src-none" on=Signal::derive(move || source.get() == Source::Nothing) on_pick=Callback::new(move |_| source.set(Source::Nothing))/>
                                </div>
                            })}
                            {move || (!instance.get() && source.get() == Source::Iso).then(|| view! {
                                <label for="cv-iso">"ISO"</label>
                                <div>
                                    <select class="in" style="width:100%" id="cv-iso" data-testid="cv-iso" on:change=move |e| iso.set(event_target_value(&e))>
                                        <option value="" selected=move || iso.get().is_empty()>"(choose an image)"</option>
                                        {move || isos.get().into_iter().map(|i| {
                                            let p = i.path.clone();
                                            let place = if i.storage_name.is_empty() { String::new() } else { format!(" [{}]", i.storage_name) };
                                            let label = format!("{}{} ({})", i.name, place, api::human_bytes(i.size));
                                            view! { <option value=p.clone() selected=move || iso.get() == p>{label}</option> }
                                        }).collect_view()}
                                    </select>
                                    <div class="faint" style="margin-top:4px" data-testid="cv-iso-count">
                                        {move || format!("{} in the library · ", fmt::plural(isos.with(|l| l.len()), "image"))}
                                        <a href="#cv-addiso" on:click=move |e| { e.prevent_default(); advanced_open.set(true); if let Some(el) = web_sys::window().and_then(|w| w.document()).and_then(|d| d.get_element_by_id("cv-addiso")) { el.scroll_into_view(); } }>"add another"</a>
                                    </div>
                                </div>
                            })}
                            {move || (!instance.get() && source.get() == Source::Cloud).then(|| view! {
                                <label for="cv-image">"Image link"</label>
                                <div>
                                    <input class="in mono" style="width:100%" id="cv-image" data-testid="cv-image" placeholder="https://example.org/disk.qcow2"
                                        prop:value=move || image.get() on:input=move |e| image.set(event_target_value(&e))/>
                                    <div class="faint" style="margin-top:4px">"A link, or a file name in the images directory: qcow2, raw, vmdk, vdi or vhdx. It becomes the VM's disk, grown to the size below."</div>
                                </div>
                            })}
                            {move || instance.get().then(|| view! {
                                <label for="cv-instance-image">"Image"</label>
                                <div>
                                    <input class="in mono" style="width:100%" id="cv-instance-image" data-testid="cv-image" placeholder="debian/12"
                                        prop:value=move || image.get() on:input=move |e| image.set(event_target_value(&e))/>
                                    <div class="faint" style="margin-top:4px">"The LXD/Incus image: debian/12, images:alpine/3.20 or a local alias. Empty means Ubuntu 22.04."</div>
                                </div>
                            })}
                        </div>
                        {move || (os.get() == OsKind::Windows && !instance.get()).then(|| {
                            let p = preset(OsKind::Windows, has_ovmf(), has_swtpm(), virtio_iso().is_some());
                            view! {
                                <div style="margin-top:10px" data-testid="cv-windows-note">
                                    {(!p.missing.is_empty()).then(|| view! { <Banner kind="warn">{format!("Windows 11 needs {} and this node does not have it.", p.missing.join(" and "))}</Banner> })}
                                    {if p.virtio_disc {
                                        view! { <p class="muted" style="margin-top:6px">"The virtio drivers disc is attached. Choose its driver folder when Windows setup asks where to install."</p> }.into_view()
                                    } else {
                                        view! { <p class="muted" style="margin-top:6px" data-testid="cv-no-virtio">"No virtio-win drivers disc is in the library, so the disk and network card use hardware Windows knows (SATA, Intel). Add the disc below to use the faster virtio hardware."</p> }.into_view()
                                    }}
                                </div>
                            }
                        })}
                    </div></section>
                    // ---- 2 ----
                    <section class="card"><div class="card-h"><span class="step act">"2"</span>"Size"</div><div class="card-b"><div class="frm">
                        <Size label="Processor" id="cv-cpus" value=cpus steps=cpu_steps limit=cpu_limit unit="cores" shown=Signal::derive(move || fmt::plural(cpus.get() as usize, "core"))/>
                        <Size label="Memory" id="cv-memory" value=memory steps=mem_steps limit=mem_limit unit="GiB" scale=1024.0 shown=Signal::derive(move || fmt::mib(memory.get()))/>
                        <Size label="Disk" id="cv-disk" value=disk_gb steps=dsk_steps limit=Signal::derive(move || disk_free.get()) unit="GiB" shown=Signal::derive(move || format!("{} GiB", disk_gb.get()))/>
                        {move || (!instance.get()).then(|| view! {
                            <label for="cv-pool">"Store on"</label>
                            <select class="in" id="cv-pool" data-testid="cv-pool" on:change=move |e| { let v = event_target_value(&e); disk0.update(|d| d.storage = (!v.is_empty()).then_some(v)) }>
                                <option value="" selected=move || disk0.get().storage.is_none()>{move || format!("VM storage directory: {} GiB free", opts.get().map(|o| o.host.default_disk_available_gb).unwrap_or(0))}</option>
                                {move || pools.get().into_iter().map(|p| { let id = p.id.clone(); let id2 = id.clone();
                                    view! { <option value=id selected=move || disk0.get().storage.as_deref() == Some(id2.as_str())>{format!("{}: {} GiB free", p.name, p.available)}</option> } }).collect_view()}
                            </select>
                        })}
                        <label for="cv-network">"Network"</label>
                        <select class="in" id="cv-network" data-testid="cv-network" on:change=move |e| bridge.set(event_target_value(&e))>
                            <option value="" selected=move || bridge.get().is_empty()>"No network"</option>
                            {move || opts.get().map(|o| o.bridges).unwrap_or_default().into_iter().map(|b| { let n = b.name.clone(); let n2 = n.clone();
                                view! { <option value=n selected=move || bridge.get() == n2>{b.name.clone()}</option> } }).collect_view()}
                        </select>
                    </div></div></section>
                    // ---- 3 ----
                    <section class="card"><div class="card-h"><span class="step act">"3"</span>"When"</div><div class="card-b">
                        <label class="row"><input type="checkbox" class="cb" data-testid="cv-start" prop:checked=move || start_after.get() on:change=move |e| start_after.set(event_target_checked(&e))/>
                            " Start it as soon as it is created and open its console"</label>
                    </div></section>
                    // ---- more ----
                    <details class="card" prop:open=move || advanced_open.get() on:toggle=move |e| advanced_open.set(event_target::<web_sys::HtmlElement>(&e).get_attribute("open").is_some()) data-testid="cv-advanced">
                        <summary class="card-h" style="cursor:pointer">"More options"<span class="sub">"VM ID, hardware, disks, network cards, CD-ROMs, boot, display"</span></summary>
                        <div class="card-b" style="display:grid;gap:14px">
                            <div class="frm">
                                <label for="cv-id">"VM ID"</label>
                                <div>
                                    <input class="in" id="cv-id" data-testid="cv-id" prop:value=move || vm_id.get() on:input=move |e| { id_touched.set(true); vm_id.set(event_target_value(&e)) }/>
                                    {move || match id_problem() { Some(p) if id_touched.get() => view! { <div class="hintt" style="margin-top:4px;color:var(--crit-text)" data-testid="cv-id-problem">{p}</div> }.into_view(), _ => view! { <div class="hintt" style="margin-top:4px">"Names the VM's disk files. The next free ID is filled in."</div> }.into_view() }}
                                </div>
                                <label for="cv-hypervisor">"Hypervisor"</label>
                                <select class="in" id="cv-hypervisor" data-testid="cv-hypervisor" on:change=move |e| hypervisor.set(match event_target_value(&e).as_str() { "lxd" => VmHypervisor::Lxd, "incus" => VmHypervisor::Incus, _ => VmHypervisor::Qemu })>
                                    {[("qemu", "QEMU/KVM", VmHypervisor::Qemu), ("incus", "Incus", VmHypervisor::Incus), ("lxd", "LXD", VmHypervisor::Lxd)].into_iter()
                                        .filter(|(v, _, _)| features.has(v)).map(|(v, l, h)| view! { <option value=v selected=move || hypervisor.get() == h>{l}</option> }).collect_view()}
                                </select>
                                {move || (features.loaded() && !["qemu", "incus", "lxd"].iter().any(|v| features.has(v))).then(|| view! { <div class="hintt" style="margin-top:4px;color:var(--crit-text)">"No VM hypervisor is built into this node (qemu, lxd or incus)."</div> })}
                                {move || (!instance.get()).then(|| view! {
                                    <label for="cv-arch">"Architecture"</label>
                                    <select class="in" id="cv-arch" on:change=move |e| arch.set(match event_target_value(&e).as_str() { "aarch64" => VmArchitecture::Aarch64, "riscv64" => VmArchitecture::Riscv64, "ppc64le" => VmArchitecture::Ppc64le, _ => VmArchitecture::X86_64 })>
                                        <option value="x86_64" selected=move || arch.get() == VmArchitecture::X86_64>"x86_64 (amd64)"</option>
                                        <option value="aarch64" selected=move || arch.get() == VmArchitecture::Aarch64>"aarch64 (ARM64)"</option>
                                        <option value="riscv64" selected=move || arch.get() == VmArchitecture::Riscv64>"riscv64 (RISC-V)"</option>
                                        <option value="ppc64le" selected=move || arch.get() == VmArchitecture::Ppc64le>"ppc64le (PowerPC)"</option>
                                    </select>
                                })}
                            </div>
                            {move || (!instance.get()).then(|| view! {
                                <div data-testid="cv-adv-hw" style="display:grid;gap:14px">
                                    <div><h4 style="margin-bottom:6px">"Disks"</h4>
                                        <div class="row" style="flex-wrap:wrap;margin-bottom:6px"><b>"disk0"</b><span class="muted">{move || format!("{} GiB", disk_gb.get())}</span><DiskOptions disk=disk0 pools=pools prefix="cv-disk0".to_string()/></div>
                                        {move || extra_disks.get().into_iter().enumerate().map(|(i, row)| view! {
                                            <div class="row" style="flex-wrap:wrap;margin-bottom:6px" data-testid="cv-extra-disk"><b>{format!("disk{}", i + 1)}</b>
                                                <input type="number" min="1" class="in" style="width:80px" aria-label="Disk size in GiB" prop:value=move || row.get().size_gb
                                                    on:change=move |e| { let s = event_target_value(&e).parse().unwrap_or(1); row.update(|d| d.size_gb = s) }/>"GiB"
                                                <DiskOptions disk=row pools=pools prefix=format!("cv-disk{}", i + 1)/>
                                                <Btn sm=true kind="danger" on_click=Callback::new(move |_| extra_disks.update(|ds| { if i < ds.len() { ds.remove(i); } }))>"Remove"</Btn></div>
                                        }).collect_view()}
                                        <Btn sm=true icon="plus" testid="cv-add-disk" disabled=Signal::derive(move || extra_disks.get().len() + 1 >= horcrux_common::MAX_VM_DISKS) on_click=Callback::new(move |_| {
                                            let d = VmDisk { size_gb: 8, disk_type: "virtio".into(), ..Default::default() };
                                            let row = match owner { Some(o) => with_owner(o, || create_rw_signal(d)), None => create_rw_signal(d) };
                                            extra_disks.update(|ds| ds.push(row));
                                        })>"Add a disk"</Btn>
                                    </div>
                                    <div><h4 style="margin-bottom:6px">"Network cards"</h4>
                                        {move || hardware.get().nets.into_iter().enumerate().map(|(i, n)| {
                                            let uplinks = opts.get().map(|o| o.macvtap_uplinks).unwrap_or_default();
                                            let macvtap = matches!(n.attach, horcrux_common::NicAttach::Macvtap);
                                            view! {
                                                <div class="row" style="flex-wrap:wrap;margin-bottom:6px" data-testid="cv-nic"><b>{format!("net{i}")}</b>
                                                    <select class="in" aria-label="Card model" on:change=move |e| { let m = nic_model_of(&event_target_value(&e)); hardware.update(|h| if let Some(x) = h.nets.get_mut(i) { x.model = m }) }>
                                                        {[("virtio", "VirtIO (paravirtual)"), ("e1000", "Intel E1000"), ("e1000e", "Intel E1000e"), ("rtl8139", "Realtek RTL8139"), ("vmxnet3", "VMware vmxnet3")].into_iter()
                                                            .map(|(v, l)| view! { <option value=v selected=nic_model_value(n.model) == v>{l}</option> }).collect_view()}
                                                    </select>
                                                    <select class="in" aria-label="Attach to" on:change=move |e| { let v = event_target_value(&e); hardware.update(|h| if let Some(x) = h.nets.get_mut(i) { x.attach = if v == "macvtap" { horcrux_common::NicAttach::Macvtap } else { Default::default() } }) }>
                                                        <option value="bridge" selected=!macvtap>"Bridge"</option>
                                                        <option value="macvtap" selected=macvtap disabled=uplinks.is_empty()>"Host interface (macvtap)"</option>
                                                    </select>
                                                    <input class="in mono" style="width:130px" aria-label="Bridge or interface" prop:value=n.bridge.clone() on:change=move |e| { let v = event_target_value(&e); hardware.update(|h| if let Some(x) = h.nets.get_mut(i) { x.bridge = v }) }/>
                                                    <input class="in" type="number" min="1" max="4094" style="width:90px" placeholder="VLAN" aria-label="VLAN tag" prop:value=n.vlan.map(|v| v.to_string()).unwrap_or_default()
                                                        on:change=move |e| { let v = event_target_value(&e).trim().parse::<u16>().ok(); hardware.update(|h| if let Some(x) = h.nets.get_mut(i) { x.vlan = v }) }/>
                                                    <input class="in" type="number" min="1" style="width:110px" placeholder="Mbit/s cap" aria-label="Bandwidth cap in Mbit/s" prop:value=n.rate_mbps.map(|v| v.to_string()).unwrap_or_default()
                                                        on:change=move |e| { let v = event_target_value(&e).trim().parse::<u32>().ok(); hardware.update(|h| if let Some(x) = h.nets.get_mut(i) { x.rate_mbps = v }) }/>
                                                    <Btn sm=true kind="danger" on_click=Callback::new(move |_| hardware.update(|h| { if i < h.nets.len() { h.nets.remove(i); } }))>"Remove"</Btn></div>
                                            }
                                        }).collect_view()}
                                        <Btn sm=true icon="plus" testid="cv-add-nic" on_click=Callback::new(move |_| {
                                            let b = opts.get_untracked().and_then(|o| o.bridges.first().map(|b| b.name.clone())).unwrap_or_default();
                                            hardware.update(|h| h.nets.push(VmNic { model: NicModel::Virtio, bridge: b, attach: Default::default(), mac: None, vlan: None, rate_mbps: None, mtu: None, queues: None, macvtap_multicast: Default::default(), pci_slot: None, pci_bus: None }));
                                        })>"Add a network card"</Btn>
                                    </div>
                                    <div class="frm">
                                        <label for="cv-boot">"Boot order"</label>
                                        <select class="in" id="cv-boot" on:change=move |e| { let v = event_target_value(&e); hardware.update(|h| h.boot = match v.as_str() { "cdrom" => vec![BootDevice::Cdrom, BootDevice::Disk], "net" => vec![BootDevice::Net, BootDevice::Disk, BootDevice::Cdrom], _ => Vec::new() }) }>
                                            <option value="disk">"Disk, then CD-ROM"</option>
                                            <option value="cdrom">"CD-ROM first"</option>
                                            <option value="net">"Network first"</option>
                                        </select>
                                        <label>"More CD-ROMs"</label>
                                        <div>
                                            {move || hardware.get().extra_cdroms.into_iter().enumerate().map(|(i, c)| view! {
                                                <div class="row" style="margin-bottom:4px"><code class="trunc">{c}</code><Btn sm=true on_click=Callback::new(move |_| hardware.update(|h| { if i < h.extra_cdroms.len() { h.extra_cdroms.remove(i); } }))>"Remove"</Btn></div>
                                            }).collect_view()}
                                            <select class="in" aria-label="Attach another ISO" on:change=move |e| { let v = event_target_value(&e); if !v.is_empty() { hardware.update(|h| h.extra_cdroms.push(v)); } }>
                                                <option value="">"Attach another ISO…"</option>
                                                {move || isos.get().into_iter().map(|i| view! { <option value=i.path.clone()>{i.name.clone()}</option> }).collect_view()}
                                            </select>
                                        </div>
                                        <label for="cv-cpu-type">"CPU type"</label>
                                        <div>
                                            <select class="in" id="cv-cpu-type" on:change=move |e| { let v = event_target_value(&e); hardware.update(|h| h.cpu_type = (!v.is_empty()).then_some(v)) }>
                                                {CPU_TYPES.iter().map(|(v, l)| view! { <option value=*v selected=move || hardware.get().cpu_type.clone().unwrap_or_default() == *v>{*l}</option>}).collect_view()}
                                            </select>
                                            {move || baseline.get().filter(|b| hardware.get().cpu_type.as_deref() != Some(b.as_str())).map(|b| { let b2 = b.clone(); view! {
                                                <Btn sm=true on_click=Callback::new(move |_| hardware.update(|h| h.cpu_type = Some(b2.clone())))>{format!("Use the cluster baseline ({b}) so it can live-migrate to every node")}</Btn> } })}
                                        </div>
                                        <label for="cv-sockets">"Sockets"</label>
                                        <input class="in" id="cv-sockets" type="number" min="1" style="width:90px" placeholder="1" prop:value=move || hardware.get().sockets.map(|s| s.to_string()).unwrap_or_default()
                                            on:change=move |e| { let v = event_target_value(&e).trim().parse::<u32>().ok(); hardware.update(|h| h.sockets = v.filter(|s| *s > 1)) }/>
                                        <label for="cv-machine">"Chipset"</label>
                                        <select class="in" id="cv-machine" on:change=move |e| { let m = if event_target_value(&e) == "q35" { MachineType::Q35 } else { MachineType::I440fx }; hardware.update(|h| { h.machine = m; if (m == MachineType::Q35 && h.pci_layout == PciLayout::ProxmoxI440fx) || (m == MachineType::I440fx && h.pci_layout == PciLayout::ProxmoxQ35) { h.pci_layout = PciLayout::Horcrux } }) }>
                                            <option value="i440fx" selected=move || hardware.get().machine == MachineType::I440fx>"i440FX (what every OS knows)"</option>
                                            <option value="q35" selected=move || hardware.get().machine == MachineType::Q35>"Q35 (PCIe; preferred for UEFI and Windows 11)"</option>
                                        </select>
                                        <label for="cv-pci">"PCI layout"</label>
                                        <select class="in" id="cv-pci" on:change=move |e| { let v = event_target_value(&e); hardware.update(|h| h.pci_layout = match v.as_str() { "proxmox-q35" => PciLayout::ProxmoxQ35, "proxmox-i440fx" => PciLayout::ProxmoxI440fx, _ => PciLayout::Horcrux }) }>
                                            <option value="horcrux" selected=move || hardware.get().pci_layout == PciLayout::Horcrux>"Horcrux (QEMU's own)"</option>
                                            <option value="proxmox-q35" disabled=move || hardware.get().machine != MachineType::Q35 selected=move || hardware.get().pci_layout == PciLayout::ProxmoxQ35>"Proxmox VE, q35"</option>
                                            <option value="proxmox-i440fx" disabled=move || hardware.get().machine != MachineType::I440fx selected=move || hardware.get().pci_layout == PciLayout::ProxmoxI440fx>"Proxmox VE, i440FX"</option>
                                        </select>
                                        <label for="cv-firmware">"Firmware"</label>
                                        <div>
                                            <select class="in" id="cv-firmware" data-testid="cv-firmware" on:change=move |e| { let f = if event_target_value(&e) == "ovmf" { Firmware::Ovmf } else { Firmware::Seabios }; hardware.update(|h| h.firmware = f) }>
                                                <option value="seabios" selected=move || hardware.get().firmware == Firmware::Seabios>"SeaBIOS (legacy BIOS)"</option>
                                                <option value="ovmf" disabled=move || !has_ovmf() selected=move || hardware.get().firmware == Firmware::Ovmf>"OVMF (UEFI)"</option>
                                            </select>
                                            {move || (!has_ovmf()).then(|| view! { <div class="hintt" style="margin-top:4px">"UEFI needs OVMF on this node (sys-firmware/edk2-bin)."</div> })}
                                        </div>
                                        <label>"Secure Boot"</label>
                                        <label class="row"><input type="checkbox" class="cb" data-testid="cv-secure-boot" disabled=move || hardware.get().firmware != Firmware::Ovmf prop:checked=move || hardware.get().secure_boot
                                            on:change=move |e| { let on = event_target_checked(&e); hardware.update(|h| h.secure_boot = on) }/>" UEFI Secure Boot (needs OVMF)"</label>
                                        <label>"TPM"</label>
                                        <div>
                                            <label class="row"><input type="checkbox" class="cb" data-testid="cv-tpm" disabled=move || !has_swtpm() && !hardware.get().tpm prop:checked=move || hardware.get().tpm
                                                on:change=move |e| { let on = event_target_checked(&e); hardware.update(|h| { h.tpm = on; if on && h.tpm_model.is_none() { h.tpm_model = Some(TpmModel::Crb) } }) }/>" TPM 2.0 (emulated, swtpm)"</label>
                                            {move || hardware.get().tpm.then(|| view! {
                                                <select class="in" aria-label="TPM interface" on:change=move |e| { let m = if event_target_value(&e) == "crb" { TpmModel::Crb } else { TpmModel::Tis }; hardware.update(|h| h.tpm_model = Some(m)) }>
                                                    <option value="crb" selected=move || hardware.get().tpm_model() == TpmModel::Crb>"CRB (Windows 11)"</option>
                                                    <option value="tis" selected=move || hardware.get().tpm_model() == TpmModel::Tis>"TIS (older guests)"</option>
                                                </select>
                                            })}
                                            {move || (!has_swtpm()).then(|| view! { <div class="hintt" style="margin-top:4px">"A TPM needs swtpm on this node (app-crypt/swtpm)."</div> })}
                                        </div>
                                    </div>
                                    <div><h4 style="margin-bottom:6px">"Display"</h4><DisplayForm display=display/></div>
                                    <div id="cv-addiso" data-testid="cv-addiso"><h4 style="margin-bottom:6px">"Add an ISO to the library"</h4>
                                        <div class="row" style="flex-wrap:wrap">
                                            <input class="in mono" style="min-width:260px" placeholder="Link to an ISO to download" aria-label="ISO link" data-testid="cv-addiso-url" prop:value=move || add_iso_url.get() on:input=move |e| add_iso_url.set(event_target_value(&e))/>
                                            <span class="muted">"or"</span>
                                            <input type="file" accept=".iso,.img" node_ref=file_input aria-label="ISO file to upload" data-testid="cv-addiso-file"/>
                                            <Btn sm=true testid="cv-addiso-go" disabled=Signal::derive(move || add_iso_busy.get().is_some()) on_click=Callback::new(move |_| add_iso())>"Add to library"</Btn>
                                            {move || add_iso_busy.get().map(|b| view! { <span class="muted">{format!("{b}. Big images take a while.")}</span> })}
                                        </div>
                                    </div>
                                </div>
                            })}
                            <p class="faint" data-testid="cv-pentest-hint">"Need Kali, Parrot Security or Pentoo? "<a href="/security/templates" rel=links::rel("/security/templates")>"Create it from a pentest template"</a>" (verified image, isolated lab network)."</p>
                        </div>
                    </details>
                </div>
                // ---- what it will do ----
                <aside class="card" data-testid="cv-summary" style="position:sticky;top:8px"><div class="card-h">"This will…"</div><div class="card-b">
                    <div class="kv">
                        <div class="k">"Create"</div><div data-testid="cv-sum-create">{move || format!("{} · {} · VM {}", if name.get().trim().is_empty() { "(no name yet)".to_string() } else { name.get().trim().to_string() },
                            if instance.get() { "Instance".to_string() } else { match os.get() { OsKind::Linux => "Linux", OsKind::Windows => "Windows 11", OsKind::Other => "Other" }.to_string() },
                            vm_id.get().trim().trim_start_matches("vm-"))}</div>
                        <div class="k">"Use"</div><div data-testid="cv-sum-use">{move || format!("{} · {} RAM · {} GiB on {}", fmt::plural(cpus.get() as usize, "core"), fmt::mib(memory.get()), disk_gb.get(), pool_name.get())}</div>
                        <div class="k">"Install"</div><div data-testid="cv-sum-install">{move || if instance.get() { if image.get().trim().is_empty() { "Ubuntu 22.04 (default image)".to_string() } else { image.get().trim().to_string() } } else { match source.get() {
                            Source::Iso => iso_label.get().unwrap_or_else(|| "no ISO chosen yet".into()),
                            Source::Cloud => if image.get().trim().is_empty() { "cloud image (no link yet)".into() } else { image.get().trim().to_string() },
                            Source::Nothing => "nothing: empty disk, boot later".into() } }}</div>
                        {move || (!instance.get()).then(|| view! { <div class="k">"Hardware"</div><div data-testid="cv-sum-hw">{move || { let h = hardware.get(); format!("{}, {}{}{}", if h.machine == MachineType::Q35 { "Q35" } else { "i440FX" }, if h.firmware == Firmware::Ovmf { "UEFI" } else { "BIOS" }, if h.tpm { ", TPM 2.0" } else { "" }, if h.secure_boot { ", Secure Boot" } else { "" }) }}</div> })}
                    </div>
                    <h5 class="muted" style="margin:12px 0 4px;text-transform:uppercase;font-size:11px;letter-spacing:.06em">{move || format!("What it does to {}", node_name.get())}</h5>
                    <div class="kv">
                        {move || mem_now.get().map(|m| view! {
                            <div class="k">"Memory promised"</div>
                            <div data-testid="cv-sum-mem">{move || if start_after.get() { format!("{} → {} of {}", fmt::mib(m.guests_committed_mb), fmt::mib(m.guests_committed_mb + memory.get()), fmt::mib(m.ram_total_mb)) } else { format!("{} of {} (not started)", fmt::mib(m.guests_committed_mb), fmt::mib(m.ram_total_mb)) }}</div>
                        })}
                        {move || (!instance.get() && disk_free.get() > 0).then(|| view! {
                            <div class="k">{move || format!("{} free", pool_name.get())}</div>
                            <div data-testid="cv-sum-disk">{move || format!("{} GiB → {} GiB if the disk fills", disk_free.get(), disk_free.get().saturating_sub(disk_gb.get()))}</div>
                        })}
                        <div class="k">"Running guests"</div>
                        <div data-testid="cv-sum-running">{move || if start_after.get() { format!("{} → {}", running_guests.get(), running_guests.get() + 1) } else { running_guests.get().to_string() }}</div>
                    </div>
                    {move || match (mem_problem.get(), disk_free.get() > 0 && disk_gb.get() > disk_free.get() && !instance.get()) {
                        (Some(p), _) => view! { <div style="margin-top:10px" data-testid="cv-verdict"><Banner kind="warn">{p}</Banner></div> }.into_view(),
                        (None, true) => view! { <div style="margin-top:10px" data-testid="cv-verdict"><Banner kind="warn">"The disk is bigger than the space free there. It is created sparse and can fill the storage."</Banner></div> }.into_view(),
                        _ if headroom.get().is_some() => view! { <div style="margin-top:10px" data-testid="cv-verdict"><Banner kind="ok">"Fits."</Banner></div> }.into_view(),
                        _ => ().into_view(),
                    }}
                    {move || error.get().map(|e| view! { <div class="formerr show" role="alert" style="margin-top:10px" data-testid="cv-error"><Icon name="err" class="sm"/><div><b>"It could not be created"</b>{e}</div></div> })}
                    {move || created_id.get().map(|id| view! { <p class="muted" style="margin-top:8px" data-testid="cv-created">{format!("VM {id} exists; Create retries only the step that failed. ")}<a href=format!("/vms/{id}") rel=links::rel("/vms")>"Open the VM"</a></p> })}
                    <div class="row" style="margin-top:12px;justify-content:space-between">
                        <LinkBtn href="/vms".to_string()>"Cancel"</LinkBtn>
                        <Btn kind="pri" testid="cv-create" disabled=creating on_click=Callback::new(move |_| submit())>
                            {move || if creating.get() { "Creating…" } else if start_after.get() { "Create and start" } else { "Create" }}
                        </Btn>
                    </div>
                </div></aside>
            </div>
        </div>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_next_free_id_skips_taken_ones() {
        assert_eq!(next_free_vm_id(&[]), "vm-100");
        let taken: Vec<String> = ["vm-100", "vm-101", "vm-103", "kali"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        assert_eq!(next_free_vm_id(&taken), "vm-102");
    }

    #[test]
    fn ids_and_names_follow_the_server_rules() {
        let taken = vec!["vm-100".to_string()];
        assert!(vm_id_problem("vm-101", &taken).is_none());
        assert!(vm_id_problem("vm-100", &taken)
            .unwrap()
            .contains("already exists"));
        for bad in ["", "-x", "a b", "a/b", "a.b"] {
            assert!(vm_id_problem(bad, &taken).is_some(), "{bad}");
        }
        assert!(vm_id_problem(&"a".repeat(65), &taken).is_some());
        assert!(vm_name_problem("web_1-a").is_none());
        for bad in ["", "a b", "a/b", "../x"] {
            assert!(vm_name_problem(bad).is_some(), "{bad}");
        }
    }

    #[test]
    fn windows_11_sets_uefi_tpm_and_the_drivers() {
        let p = preset(OsKind::Windows, true, true, true);
        assert_eq!(p.machine, MachineType::Q35);
        assert_eq!(p.firmware, Firmware::Ovmf);
        assert!(p.tpm && p.virtio_disc && p.missing.is_empty());
        assert_eq!((p.disk_bus, p.nic), ("virtio", NicModel::Virtio));
        assert!(p.min_memory_mb >= 4096 && p.min_disk_gb >= 64);
    }

    #[test]
    fn windows_without_the_drivers_disc_uses_hardware_it_knows() {
        let p = preset(OsKind::Windows, true, true, false);
        assert_eq!((p.disk_bus, p.nic), ("sata", NicModel::E1000e));
        assert!(!p.virtio_disc);
    }

    #[test]
    fn windows_says_what_the_node_lacks() {
        let p = preset(OsKind::Windows, false, false, false);
        assert_eq!(p.missing.len(), 2);
        assert_eq!(p.firmware, Firmware::Seabios);
        assert!(!p.tpm);
    }

    #[test]
    fn linux_and_other_get_their_own_hardware() {
        assert_eq!(
            preset(OsKind::Linux, true, true, false).firmware,
            Firmware::Ovmf
        );
        assert_eq!(
            preset(OsKind::Linux, false, true, false).firmware,
            Firmware::Seabios
        );
        let o = preset(OsKind::Other, true, true, true);
        assert_eq!(
            (o.machine, o.firmware, o.disk_bus),
            (MachineType::I440fx, Firmware::Seabios, "sata")
        );
    }

    #[test]
    fn the_virtio_disc_is_found_by_name() {
        let f = |n: &str| api::IsoFile {
            name: n.into(),
            path: format!("/iso/{n}"),
            size: 1,
            downloading: false,
            error: None,
            storage: String::new(),
            storage_name: String::new(),
            task: None,
        };
        let l = vec![f("ubuntu.iso"), f("virtio-win-0.1.240.iso")];
        assert_eq!(find_virtio_iso(&l).unwrap().name, "virtio-win-0.1.240.iso");
        assert!(find_virtio_iso(&l[..1]).is_none());
    }

    #[test]
    fn memory_is_checked_against_what_is_left() {
        assert!(memory_problem(8192, 4096, true)
            .unwrap()
            .contains("will not start"));
        assert!(memory_problem(2048, 4096, true).is_none());
        assert!(memory_problem(99999, 1, false).is_none());
    }

    #[test]
    fn the_slider_finds_the_nearest_stop() {
        assert_eq!(step_index(&[512, 1024, 2048, 4096], 2048), 2);
        assert_eq!(step_index(&[512, 1024, 2048, 4096], 3100), 3);
        assert_eq!(step_index(&[], 5), 0);
    }
}
