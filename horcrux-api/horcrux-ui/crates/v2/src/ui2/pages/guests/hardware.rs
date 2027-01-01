//! Hardware tab. Fields are edited in place; nothing is sent until Apply, and the pending bar says for each change whether
//! it applies now (name, CD-ROM, hot-plugged CPUs and memory), needs a restart, or applies at the next start.
//!
//! API note: this uses what is on main. A running VM can take the name, the CD-ROM, added CPUs and memory (when the
//! hot-plug limits were set at its last start) at once. Everything else needs the VM stopped, and main has no server-side
//! "pending" list yet (vmb-backend-rest-v6), so the drafts live in this page: Apply offers to shut down, apply and start
//! again, and a start that fails opens the roll-back dialog that puts the old settings back.

use super::super::super::components::{
    Banner, Btn, Card, InlineEdit, PendingBar, PendingItem, RollbackDialog, Skeleton,
};
use super::super::super::fmt;
use super::super::super::live::use_live;
use super::super::super::ui::{use_ui, DialogSpec};
use super::common::*;
use crate::api::{self, VmConfigUpdate};
use horcrux_common::{
    BootDevice, DisplayProtocol, Firmware, MachineType, NicModel, SoundDevice, TpmModel,
    VideoDevice, VmConfig, VmDisplay, VmHardware, VmNic,
};
use leptos::*;

/// What the form edits: the name, CPUs, memory, the hardware and the display of the VM.
#[derive(Clone, PartialEq, Debug)]
pub struct Draft {
    pub name: String,
    pub cpus: u32,
    pub memory: u64,
    pub hw: VmHardware,
    pub display: VmDisplay,
}

impl Draft {
    pub fn of(c: &VmConfig) -> Self {
        Draft {
            name: c.name.clone(),
            cpus: c.cpus,
            memory: c.memory,
            hw: c.hardware.clone(),
            display: c.display.clone(),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum When {
    /// Takes effect at once on the running VM.
    Now,
    /// Added to the running VM through hot-plug.
    Hotplug,
    /// The VM is running: needs a shut down and start.
    Restart,
    /// The VM is stopped: saved now, applies when it starts.
    Start,
}

impl When {
    pub fn text(self) -> &'static str {
        match self {
            When::Now => "applies now",
            When::Hotplug => "hot-plugged now",
            When::Restart => "needs a restart",
            When::Start => "applies at the next start",
        }
    }
}

#[derive(Clone, PartialEq, Debug)]
pub struct Change {
    pub what: String,
    pub when: When,
}

fn on_off(b: bool) -> &'static str {
    if b {
        "on"
    } else {
        "off"
    }
}

/// What differs between the saved VM and the draft, and when each difference takes effect (pure; tested).
pub fn changes(orig: &Draft, new: &Draft, running: bool) -> Vec<Change> {
    let cold = if running { When::Restart } else { When::Start };
    let live = if running { When::Now } else { When::Start };
    let mut v = Vec::new();
    let mut add = |what: String, when: When| v.push(Change { what, when });
    if orig.name != new.name {
        add(format!("Name: {} → {}", orig.name, new.name), When::Now);
    }
    if orig.cpus != new.cpus {
        let hot =
            running && new.cpus > orig.cpus && orig.hw.adv.max_cpus.is_some_and(|m| m >= new.cpus);
        add(
            format!("Processors: {} → {}", orig.cpus, new.cpus),
            if hot { When::Hotplug } else { cold },
        );
    }
    if orig.memory != new.memory {
        let hot = running
            && new.memory > orig.memory
            && orig.hw.adv.max_memory_mb.is_some_and(|m| m >= new.memory);
        add(
            format!("Memory: {} → {}", size(orig.memory), size(new.memory)),
            if hot { When::Hotplug } else { cold },
        );
    }
    let (a, b) = (&orig.hw, &new.hw);
    if a.cdrom != b.cdrom {
        add(
            format!(
                "CD-ROM: {} → {}",
                a.cdrom.as_deref().unwrap_or("empty"),
                b.cdrom.as_deref().unwrap_or("empty")
            ),
            live,
        );
    }
    if a.adv.protection != b.adv.protection {
        add(format!("Protection: {}", on_off(b.adv.protection)), live);
    }
    if a.adv.lock != b.adv.lock {
        add(
            format!("Lock: {}", if b.adv.lock.is_some() { "on" } else { "off" }),
            live,
        );
    }
    if a.firmware != b.firmware {
        add(
            format!(
                "Firmware: {}",
                if b.firmware == Firmware::Ovmf {
                    "UEFI"
                } else {
                    "BIOS"
                }
            ),
            cold,
        );
    }
    if a.machine != b.machine {
        add(
            format!(
                "Chipset: {}",
                if b.machine == MachineType::Q35 {
                    "Q35"
                } else {
                    "i440FX"
                }
            ),
            cold,
        );
    }
    if a.cpu_type != b.cpu_type {
        add(
            format!("CPU type: {}", b.cpu_type.as_deref().unwrap_or("default")),
            cold,
        );
    }
    if a.sockets != b.sockets {
        add(format!("Sockets: {}", b.sockets.unwrap_or(1)), cold);
    }
    if a.secure_boot != b.secure_boot {
        add(format!("Secure Boot: {}", on_off(b.secure_boot)), cold);
    }
    if a.tpm != b.tpm || a.tpm_model != b.tpm_model {
        add(format!("TPM: {}", on_off(b.tpm)), cold);
    }
    if a.balloon != b.balloon {
        add(format!("Memory balloon: {}", on_off(b.balloon)), cold);
    }
    if a.guest_agent != b.guest_agent {
        add(format!("Guest agent: {}", on_off(b.guest_agent)), cold);
    }
    if a.usb_controller != b.usb_controller {
        add(
            format!("USB controller: {}", on_off(b.usb_controller)),
            cold,
        );
    }
    if a.boot != b.boot {
        add("Boot order".to_string(), cold);
    }
    if a.nets != b.nets {
        add(
            format!(
                "Network cards: {}",
                if a.nets.len() != b.nets.len() {
                    format!("{} → {}", a.nets.len(), b.nets.len())
                } else {
                    "changed".into()
                }
            ),
            cold,
        );
    }
    if a.hostpci != b.hostpci {
        add("Host devices".to_string(), cold);
    }
    if a.extra_cdroms != b.extra_cdroms {
        add("Extra CD-ROM drives".to_string(), cold);
    }
    // the advanced block, field by field would be long: one line for what is left
    let mut a_adv = a.adv.clone();
    let mut b_adv = b.adv.clone();
    for x in [&mut a_adv, &mut b_adv] {
        x.protection = false;
        x.lock = None;
    }
    if a_adv != b_adv {
        add("Advanced settings".to_string(), cold);
    }
    if orig.display != new.display {
        add("Display, video card or sound".to_string(), cold);
    }
    v
}

pub fn pending_items(ch: &[Change]) -> Vec<PendingItem> {
    ch.iter()
        .map(|c| PendingItem {
            what: c.what.clone(),
            when: c.when.text(),
        })
        .collect()
}

/// The pieces of the draft a running VM can take now, applied to the saved hardware (what the node accepts while it runs).
pub fn live_hardware(orig: &VmHardware, new: &VmHardware) -> VmHardware {
    let mut h = orig.clone();
    h.cdrom = new.cdrom.clone();
    h.adv.protection = new.adv.protection;
    h.adv.lock = new.adv.lock.clone();
    h
}

fn nic_model_name(m: NicModel) -> &'static str {
    match m {
        NicModel::Virtio => "virtio",
        NicModel::E1000 => "e1000",
        NicModel::E1000e => "e1000e",
        NicModel::Rtl8139 => "rtl8139",
        NicModel::Vmxnet3 => "vmxnet3",
    }
}
fn nic_model_from(s: &str) -> NicModel {
    match s {
        "e1000" => NicModel::E1000,
        "e1000e" => NicModel::E1000e,
        "rtl8139" => NicModel::Rtl8139,
        "vmxnet3" => NicModel::Vmxnet3,
        _ => NicModel::Virtio,
    }
}

/// A new card with the defaults the node fills in.
fn new_nic() -> VmNic {
    serde_json::from_value(serde_json::json!({"bridge": ""})).expect("a NIC with only a bridge")
}

fn opt_u(s: String) -> Option<u32> {
    s.trim().parse().ok().filter(|v| *v > 0)
}
fn opt_s(s: String) -> Option<String> {
    Some(s.trim().to_string()).filter(|s| !s.is_empty())
}

#[component]
pub fn Hardware(id: String) -> impl IntoView {
    let mounted = store_value(());
    let live = use_live();
    let ui = use_ui();
    let gid = store_value(id);
    let guest = use_guest(move || gid.get_value());
    let running = Signal::derive(move || guest.get().is_some_and(|g| is_up(&g)));
    let orig = create_rw_signal(None::<Draft>);
    let draft = create_rw_signal(None::<Draft>);
    let loaded_cfg = create_rw_signal(None::<VmConfig>);
    let problem = create_rw_signal(None::<String>);
    let options = create_rw_signal(None::<api::VmHostOptions>);
    let busy = create_rw_signal(false);
    let undo = create_rw_signal(None::<Draft>);
    let rb_left = create_rw_signal(0u32);
    let rb_open = create_rw_signal(false);
    // the form is rebuilt only when this changes (load, discard, a card added or removed), never on a keystroke
    let form_gen = create_rw_signal(0u32);

    let load = move || {
        let Some(id_now) = gid.try_get_value() else {
            return;
        };
        spawn_local(async move {
            match api::get_vm(&id_now.clone()).await {
                Ok(c) => {
                    let d = Draft::of(&c);
                    // the page may have been left while the request was in flight
                    let (Some(cur), Some(was)) =
                        (draft.try_get_untracked(), orig.try_get_untracked())
                    else {
                        return;
                    };
                    // keep what the user typed when only the node's copy changed under them
                    if cur.is_none() || cur == was {
                        draft.put(Some(d.clone()));
                    }
                    orig.put(Some(d));
                    loaded_cfg.put(Some(c));
                    form_gen.try_update(|g| *g += 1);
                    problem.put(None);
                }
                Err(e) => problem.put(Some(err_text(&e))),
            }
            if let Ok(o) = api::get_vm_host_options().await {
                options.put(Some(o));
            }
        });
    };
    load();

    let ch = Signal::derive(move || match (orig.get(), draft.get()) {
        (Some(o), Some(d)) => changes(&o, &d, running.get()),
        _ => vec![],
    });
    let items = Signal::derive(move || pending_items(&ch.get()));
    let upd = move |f: &dyn Fn(&mut Draft)| {
        draft.update(|d| {
            if let Some(d) = d {
                f(d)
            }
        })
    };

    // ---- apply -------------------------------------------------------------------------------------------------------
    let finish = move |msg: String| {
        ui.ok(msg);
        live.refresh();
        load();
    };
    let apply_now = move |o: Draft, n: Draft, with_restart: bool| {
        busy.set(true);
        let id = horcrux_ui_base::while_mounted!(gid.try_get_value());
        spawn_local(async move {
            let Some(was_running) = running.try_get_untracked() else {
                return;
            };
            let res: Result<String, String> = async {
                if with_restart && was_running {
                    api::shutdown_vm(&id, 120, false).await.map_err(|e| {
                        format!(
                            "The VM did not shut down, nothing was changed: {}",
                            err_text(&e)
                        )
                    })?;
                }
                let live_only = was_running && !with_restart;
                let upd = VmConfigUpdate {
                    name: (o.name != n.name).then(|| n.name.trim().to_string()),
                    cpus: (!live_only && o.cpus != n.cpus).then_some(n.cpus),
                    memory: (!live_only && o.memory != n.memory).then_some(n.memory),
                    hardware: if live_only {
                        (live_hardware(&o.hw, &n.hw) != o.hw).then(|| live_hardware(&o.hw, &n.hw))
                    } else {
                        (o.hw != n.hw).then(|| n.hw.clone())
                    },
                };
                if upd != VmConfigUpdate::default() {
                    api::update_vm_config(&id, &upd)
                        .await
                        .map_err(|e| err_text(&e))?;
                }
                if !live_only && o.display != n.display {
                    api::set_vm_display(&id, &n.display)
                        .await
                        .map_err(|e| err_text(&e))?;
                }
                if live_only {
                    if n.cpus > o.cpus {
                        crate::api::vm_devices::hotplug_cpu(&id, n.cpus)
                            .await
                            .map_err(|e| format!("CPUs: {}", err_text(&e)))?;
                    }
                    if n.memory > o.memory {
                        crate::api::vm_devices::hotplug_memory(&id, n.memory - o.memory)
                            .await
                            .map_err(|e| format!("Memory: {}", err_text(&e)))?;
                    }
                }
                if with_restart && was_running {
                    api::start_vm(&id).await.map_err(|e| {
                        format!("Saved, but the VM did not start again: {}", err_text(&e))
                    })?;
                }
                Ok(if with_restart && was_running {
                    "Saved. The VM was restarted with the new settings.".to_string()
                } else if running.try_get_untracked().unwrap_or(was_running) {
                    "Applied to the running VM.".to_string()
                } else {
                    "Saved. It applies when the VM starts.".to_string()
                })
            }
            .await;
            busy.put(false);
            match res {
                Ok(m) => {
                    undo.put(Some(o));
                    finish(m)
                }
                Err(e) => {
                    ui.bad(e.clone());
                    problem.put(Some(e.clone()));
                    // a start that failed after the change: offer to put the old settings back, with a countdown
                    if e.starts_with("Saved, but") {
                        undo.put(Some(o));
                        rb_left.put(60);
                        rb_open.put(true);
                    }
                    live.refresh();
                    load();
                }
            }
        });
    };
    // countdown for the roll-back dialog: at zero the old settings go back
    let rollback = Callback::new(move |_| {
        rb_open.set(false);
        if let Some(o) = undo.get_untracked() {
            let id = horcrux_ui_base::while_mounted!(gid.try_get_value());
            busy.set(true);
            spawn_local(async move {
                let upd = VmConfigUpdate {
                    name: Some(o.name.clone()),
                    cpus: Some(o.cpus),
                    memory: Some(o.memory),
                    hardware: Some(o.hw.clone()),
                };
                let r = async {
                    api::update_vm_config(&id, &upd)
                        .await
                        .map_err(|e| err_text(&e))?;
                    api::set_vm_display(&id, &o.display)
                        .await
                        .map_err(|e| err_text(&e))?;
                    api::start_vm(&id).await.map_err(|e| err_text(&e))
                }
                .await;
                busy.put(false);
                match r {
                    Ok(()) => finish("The old settings are back and the VM is starting.".into()),
                    Err(e) => ui.bad(format!("Roll back: {e}")),
                }
            });
        }
    });
    let alive = store_value(true);
    on_cleanup(move || alive.set_value(false));
    spawn_local(async move {
        while alive.try_get_value().unwrap_or(false) {
            gloo_timers::future::TimeoutFuture::new(1000).await;
            if rb_open.try_get_untracked().unwrap_or(false) {
                let n = rb_left.try_get_untracked().unwrap_or(0);
                if n <= 1 {
                    if mounted.try_get_value().is_some() {
                        rollback.call(())
                    };
                } else {
                    rb_left.put(n - 1);
                }
            }
        }
    });

    let on_apply = Callback::new(move |_| {
        let (Some(o), Some(n)) = (orig.get_untracked(), draft.get_untracked()) else {
            return;
        };
        let list = changes(&o, &n, running.get_untracked());
        if n.name.trim().is_empty() || n.cpus == 0 || n.memory < 16 {
            problem.set(Some(
                "Name, at least 1 processor and at least 16 MiB of memory are needed.".into(),
            ));
            return;
        }
        if list.iter().any(|c| c.when == When::Restart) {
            let names: Vec<String> = list
                .iter()
                .filter(|c| c.when == When::Restart)
                .map(|c| c.what.clone())
                .collect();
            ui.confirm(DialogSpec {
                title: "Shut down to apply?".into(),
                body: format!("These need the VM stopped: {}. It gets a normal shutdown request, the changes are saved, and it starts again. If it does not start, you can put the old settings back.", names.join("; ")),
                confirm: "Shut down, apply and start".into(),
                danger: true,
                on_confirm: Callback::new(move |_| apply_now(o.clone(), n.clone(), true)),
            });
        } else {
            apply_now(o, n, false);
        }
    });
    let on_discard = Callback::new(move |_| {
        draft.set(orig.get_untracked());
        form_gen.update(|g| *g += 1);
    });

    // ---- the form ----------------------------------------------------------------------------------------------------
    // the marker word next to an edited value: when that very change takes effect
    let mark = move |prefix: &'static str| {
        Signal::derive(move || {
            ch.get()
                .iter()
                .find(|c| c.what.starts_with(prefix))
                .map(|c| match c.when {
                    When::Now | When::Hotplug => "live",
                    When::Restart | When::Start => "restart",
                })
                .unwrap_or("")
        })
    };
    view! {
        <div data-testid="hardware" class="hw">
            {move || problem.get().map(|p| view! { <div style="margin-bottom:12px"><Banner kind="crit"><b>"Not done. "</b>{p}</Banner></div> })}
            {move || running.get().then(|| view! {
                <div style="margin-bottom:12px"><Banner kind="info" ><span data-testid="hw-running-note">"The VM is running. The name, the CD-ROM, added processors and memory (up to the hot-plug limits) apply at once; the rest needs a restart, and Apply offers to do it."</span></Banner></div>
            })}
            {move || undo.get().filter(|_| !rb_open.get()).map(|_| view! {
                <div style="margin-bottom:12px"><Banner kind="ok"><span data-testid="hw-undo-note">"The change is applied."</span>
                    <button class="btn sm" type="button" data-testid="hw-undo" style="margin-left:10px" on:click=move |_| rollback.call(())>"Undo: put the old settings back"</button></Banner></div>
            })}
            {move || draft.with(|d| d.is_none()).then(|| view! { <Skeleton lines=6/> })}
            {move || { form_gen.get(); draft.get_untracked() }.map(|d| {
                let cfg = loaded_cfg.get_untracked();
                let nets = d.hw.nets.clone();
                let dm = d.display.clone();
                let hw = d.hw.clone();
                let disks = cfg.map(|c| c.disks).unwrap_or_default();
                view! {
                    <Card title="Machine" icon="cpu">
                        <div class="kv" data-testid="hw-machine-card">
                            <div class="k">"Name"</div>
                            <div><InlineEdit value=Signal::derive(move || draft.get().map(|d| d.name).unwrap_or_default()) state=mark("Name") label="name" testid="hw-name"
                                on_commit=Callback::new(move |v: String| upd(&|d| d.name = v.trim().to_string()))/></div>
                            <div class="k">"Processor"</div>
                            <div><InlineEdit value=Signal::derive(move || draft.get().map(|d| d.cpus.to_string()).unwrap_or_default()) state=mark("Processors") label="processors" testid="hw-cpus"
                                    on_commit=Callback::new(move |v: String| upd(&|d| d.cpus = v.trim().parse().unwrap_or(d.cpus)))/>
                                <span class="muted">{move || { let (c, s) = draft.get().map(|d| (d.cpus, d.hw.sockets.unwrap_or(1))).unwrap_or((1, 1)); format!("{} · {}", if c == 1 { "core" } else { "cores" }, fmt::plural(s as usize, "socket")) }}</span>
                                <span class="faint small">"Added while running only within the hot-plug limit (Advanced)."</span></div>
                            <div class="k">"Memory"</div>
                            <div><InlineEdit value=Signal::derive(move || draft.get().map(|d| d.memory.to_string()).unwrap_or_default()) state=mark("Memory") label="memory" testid="hw-memory"
                                    on_commit=Callback::new(move |v: String| upd(&|d| d.memory = v.trim().parse().unwrap_or(d.memory)))/>
                                <span class="muted">{move || guest.get().and_then(|g| g.mem_used_mb).map(|u| format!("MiB · now using {}", size(u))).unwrap_or_else(|| "MiB".into())}</span></div>
                            <div class="k">"CPU type"</div>
                            <div><InlineEdit value=Signal::derive(move || draft.get().and_then(|d| d.hw.cpu_type).unwrap_or_else(|| "default".into())) state=mark("CPU type") label="CPU type" testid="hw-cputype"
                                on_commit=Callback::new(move |v: String| upd(&|d| d.hw.cpu_type = opt_s(v.clone()).filter(|x| x != "default")))/></div>
                            <div class="k">"Firmware"</div>
                            <div><select class="in" aria-label="Firmware" data-testid="hw-firmware" on:change=move |e| upd(&|d| d.hw.firmware = if event_target_value(&e) == "ovmf" { Firmware::Ovmf } else { Firmware::Seabios })>
                                    <option value="seabios" selected=hw.firmware == Firmware::Seabios>"BIOS (SeaBIOS)"</option>
                                    <option value="ovmf" selected=hw.firmware == Firmware::Ovmf>"UEFI (OVMF)"</option></select>
                                <select class="in" aria-label="Chipset" data-testid="hw-machine" on:change=move |e| upd(&|d| d.hw.machine = if event_target_value(&e) == "q35" { MachineType::Q35 } else { MachineType::I440fx })>
                                    <option value="i440fx" selected=hw.machine == MachineType::I440fx>"i440FX"</option>
                                    <option value="q35" selected=hw.machine == MachineType::Q35>"Q35"</option></select>
                                {hw.secure_boot.then(|| view! { <span class="tag">"Secure Boot"</span> })}</div>
                            <div class="k">"TPM 2.0"</div>
                            <div><button type="button" class="toggle" class:on=hw.tpm role="switch" aria-label="TPM" data-testid="hw-tpm"
                                    on:click=move |_| upd(&|d| { d.hw.tpm = !d.hw.tpm; if d.hw.tpm && d.hw.tpm_model.is_none() { d.hw.tpm_model = Some(TpmModel::Tis) } })><i></i></button>
                                {hw.tpm.then(|| view! { <TpmReset id=gid.get_value()/> })}</div>
                            <div class="k">"Boot order"</div>
                            <div data-testid="hw-boot">
                                {[(BootDevice::Disk, "Disk"), (BootDevice::Cdrom, "CD-ROM"), (BootDevice::Net, "Network")].into_iter().map(|(b, l)| {
                                    let on = hw.boot.contains(&b);
                                    view! { <label class="row"><input type="checkbox" class="cb" prop:checked=on
                                        on:change=move |e| { let c = event_target_checked(&e); upd(&|d| { d.hw.boot.retain(|x| *x != b); if c { d.hw.boot.push(b) } }) }/>{l}</label> }
                                }).collect_view()}
                                <span class="faint small">"In the order ticked; none ticked: disk, then CD-ROM."</span></div>
                            <div class="k">"CD drive"</div>
                            <div><select class="in" aria-label="CD-ROM" data-testid="hw-cdrom" on:change=move |e| upd(&|d| d.hw.cdrom = opt_s(event_target_value(&e)))>
                                    <option value="" selected=hw.cdrom.is_none()>"Empty"</option>
                                    {move || options.get().map(|o| o.isos.into_iter().map(|i| { let sel = hw.cdrom.as_deref() == Some(i.path.as_str()); view! { <option value=i.path.clone() selected=sel>{i.name.clone()}</option> } }).collect_view())}
                                </select><span class="faint small">"Changeable while the VM runs. ISOs are added under Storage."</span></div>
                        </div>
                    </Card>
                    <div class="sect">"Disks"</div>
                    <Disks id=gid.get_value() disks=disks running=running options=options reload=Callback::new(move |_| { live.refresh(); load() })/>
                    <div class="sect">"Network"</div>
                    <Card title="Network cards" icon="net" right=frag(move || view! {
                        <Btn sm=true icon="plus" testid="hw-nic-add" on_click=Callback::new(move |_| { upd(&|d| d.hw.nets.push(VmNic { bridge: options.get_untracked().and_then(|o| o.bridges.first().map(|b| b.name.clone())).unwrap_or_default(), ..new_nic() })); form_gen.update(|g| *g += 1); })>"Add network"</Btn> }.into_view())>
                        {if nets.is_empty() { view! { <p class="muted">"No network card: the VM has no network."</p> }.into_view() } else {
                            nets.iter().enumerate().map(|(i, n)| {
                                let model = nic_model_name(n.model);
                                let bridge = n.bridge.clone();
                                view! {
                                    <div class="row" data-testid="hw-nic" style="flex-wrap:wrap;margin-bottom:8px">
                                        <b class="mono">{format!("net{i}")}</b>
                                        <select class="in" aria-label="Bridge" data-testid="hw-nic-bridge" on:change=move |e| upd(&|d| d.hw.nets[i].bridge = event_target_value(&e))>
                                            {move || { let b = bridge.clone(); options.get().map(|o| { let mut names: Vec<String> = o.bridges.iter().map(|b| b.name.clone()).collect(); if !names.contains(&b) { names.push(b.clone()); } names.into_iter().map(|x| { let s = x == b; view! { <option value=x.clone() selected=s>{x.clone()}</option> } }).collect_view() }) }}
                                        </select>
                                        <select class="in" aria-label="Card model" on:change=move |e| upd(&|d| d.hw.nets[i].model = nic_model_from(&event_target_value(&e)))>
                                            {["virtio", "e1000", "e1000e", "rtl8139", "vmxnet3"].into_iter().map(|m| view! { <option value=m selected=m == model>{m}</option> }).collect_view()}
                                        </select>
                                        <input class="in" style="width:80px" placeholder="VLAN" aria-label="VLAN" prop:value=n.vlan.map(|v| v.to_string()).unwrap_or_default()
                                            on:input=move |e| upd(&|d| d.hw.nets[i].vlan = event_target_value(&e).trim().parse().ok())/>
                                        <input class="in" style="width:110px" placeholder="Mbit/s cap" aria-label="Rate limit" prop:value=n.rate_mbps.map(|v| v.to_string()).unwrap_or_default()
                                            on:input=move |e| upd(&|d| d.hw.nets[i].rate_mbps = opt_u(event_target_value(&e)))/>
                                        <span class="muted mono small">{n.mac.clone().unwrap_or_else(|| "MAC at start".into())}</span>
                                        <span class="grow"></span>
                                        <Btn sm=true icon_only=true icon="trash" title="Remove this card" testid="hw-nic-remove" on_click=Callback::new(move |_| { upd(&|d| { d.hw.nets.remove(i); }); form_gen.update(|g| *g += 1); })/>
                                    </div>
                                }
                            }).collect_view().into_view() }}
                    </Card>
                    <div class="sect">"Display"</div>
                    <Card title="Display and sound" icon="console">
                        <div class="kv">
                            <div class="k">"Console"</div>
                            <div><select class="in" aria-label="Console protocol" data-testid="hw-proto" on:change=move |e| upd(&|d| d.display.protocol = match event_target_value(&e).as_str() { "spice" => DisplayProtocol::Spice, "none" => DisplayProtocol::None, _ => DisplayProtocol::Vnc })>
                                    <option value="vnc" selected=dm.protocol == DisplayProtocol::Vnc>"VNC"</option>
                                    <option value="spice" selected=dm.protocol == DisplayProtocol::Spice>"SPICE"</option>
                                    <option value="none" selected=dm.protocol == DisplayProtocol::None>"None"</option></select></div>
                            <div class="k">"Video card"</div>
                            <div><select class="in" aria-label="Video card" data-testid="hw-video" on:change=move |e| upd(&|d| d.display.video = match event_target_value(&e).as_str() { "virtio" => VideoDevice::Virtio, "qxl" => VideoDevice::Qxl, "none" => VideoDevice::None, _ => VideoDevice::Std })>
                                    <option value="std" selected=dm.video == VideoDevice::Std>"Standard VGA"</option>
                                    <option value="virtio" selected=dm.video == VideoDevice::Virtio>"VirtIO"</option>
                                    <option value="qxl" selected=dm.video == VideoDevice::Qxl>"QXL"</option>
                                    <option value="none" selected=dm.video == VideoDevice::None>"None"</option></select></div>
                            <div class="k">"Sound"</div>
                            <div><select class="in" aria-label="Sound" data-testid="hw-sound" on:change=move |e| upd(&|d| d.display.sound = match event_target_value(&e).as_str() { "hda" => SoundDevice::IntelHda, "ich9" => SoundDevice::Ich9IntelHda, "ac97" => SoundDevice::Ac97, _ => SoundDevice::None })>
                                    <option value="none" selected=dm.sound == SoundDevice::None>"None"</option>
                                    <option value="hda" selected=dm.sound == SoundDevice::IntelHda>"Intel HDA"</option>
                                    <option value="ich9" selected=dm.sound == SoundDevice::Ich9IntelHda>"Intel HDA (ICH9)"</option>
                                    <option value="ac97" selected=dm.sound == SoundDevice::Ac97>"AC97"</option></select></div>
                            <div class="k">"Console options"</div>
                            <div><label class="row"><input type="checkbox" class="cb" prop:checked=dm.relative_mouse on:change=move |e| upd(&|d| d.display.relative_mouse = event_target_checked(&e))/>"Relative mouse"</label>
                                <label class="row"><input type="checkbox" class="cb" prop:checked=dm.clipboard_agent on:change=move |e| upd(&|d| d.display.clipboard_agent = event_target_checked(&e))/>"Share the clipboard"</label>
                                <label class="row"><input type="checkbox" class="cb" prop:checked=dm.record_console on:change=move |e| upd(&|d| d.display.record_console = event_target_checked(&e))/>"Record the console"</label></div>
                        </div>
                    </Card>
                    <div class="sect">"Devices"</div>
                    <div class="grid g2">
                        <Card title="Built-in devices" icon="usb">
                            <div class="kv">
                                {[("hw-balloon", "Memory balloon", hw.balloon, 0u8), ("hw-agent", "Guest agent", hw.guest_agent, 1), ("hw-usb", "USB controller", hw.usb_controller, 2)].into_iter().map(|(t, l, on, k)| view! {
                                    <div class="k">{l}</div>
                                    <div><button type="button" class="toggle" class:on=on role="switch" aria-label=l data-testid=t
                                        on:click=move |_| upd(&|d| match k { 0 => d.hw.balloon = !d.hw.balloon, 1 => d.hw.guest_agent = !d.hw.guest_agent, _ => d.hw.usb_controller = !d.hw.usb_controller })><i></i></button></div>
                                }).collect_view()}
                            </div>
                        </Card>
                        <HostDevices draft=draft running=running/>
                    </div>
                    <LiveDevices id=gid.get_value() running=running draft=draft reload=Callback::new(move |_| load())/>
                    <Advanced draft=draft running=running/>
                }
            })}
            <div class="pendspace"></div>
            <PendingBar items=items on_apply=on_apply on_discard=on_discard
                says=if running.get_untracked() { "Applies at once where it can; the rest asks before it restarts the VM.".to_string() } else { "Saved now; applies when the VM starts.".to_string() }/>
            {move || rb_open.get().then(|| view! {
                <RollbackDialog title="The VM did not start with the new settings"
                    body="Put the old settings back and start it again? This happens by itself when the time runs out."
                    seconds_left=rb_left on_keep=Callback::new(move |_| rb_open.set(false)) on_rollback=rollback/>
            })}
        </div>
    }
}

/// Reset the TPM state: a deliberate action with a data-loss warning.
#[component]
fn TpmReset(id: String) -> impl IntoView {
    let ui = use_ui();
    let id = store_value(id);
    view! {
        <button class="btn sm" type="button" data-testid="hw-tpm-reset" on:click=move |_| {
            ui.confirm(DialogSpec {
                title: "Reset the TPM state?".into(),
                body: "The guest gets a new, empty TPM. Anything sealed to the old one (BitLocker keys, Windows Hello) stops working. This cannot be undone.".into(),
                confirm: "Reset TPM".into(),
                danger: true,
                on_confirm: Callback::new(move |_| { spawn_local(async move {
                    match api::reset_vm_tpm(&horcrux_ui_base::while_mounted!(id.try_get_value())).await { Ok(_) => ui.ok("TPM state reset"), Err(e) => ui.bad(format!("TPM not reset: {}", err_text(&e))) }
                }) }),
            });
        }>"Reset state"</button>
    }
}

/// Host PCI devices handed to the guest (`hardware.hostpci`), added from the host's device list.
#[component]
fn HostDevices(draft: RwSignal<Option<Draft>>, running: Signal<bool>) -> impl IntoView {
    let devices = create_rw_signal(Vec::<crate::api::passthrough::PciDevice>::new());
    spawn_local(async move {
        if let Ok(l) = crate::api::passthrough::list_pci().await {
            devices.put(l);
        }
    });
    let pick = create_rw_signal(String::new());
    view! {
        <Card title="Host devices" icon="gpu">
            {move || {
                let list = draft.get().map(|d| d.hw.hostpci).unwrap_or_default();
                if list.is_empty() { view! { <p class="muted">"No host device is passed through."</p> }.into_view() } else {
                    list.into_iter().enumerate().map(|(i, p)| view! {
                        <div class="row" data-testid="hw-hostpci" style="margin-bottom:6px">
                            <span class="mono">{p.device.clone()}</span>
                            <span class="muted small">{devices.get().iter().find(|x| x.address == p.device).map(|x| format!("{} {}", x.vendor_name, x.class_name)).unwrap_or_default()}</span>
                            <span class="grow"></span>
                            <label class="row small"><input type="checkbox" class="cb" prop:checked=p.primary_gpu on:change=move |e| draft.update(|d| if let Some(d) = d { d.hw.hostpci[i].primary_gpu = event_target_checked(&e) })/>"Primary GPU"</label>
                            <Btn sm=true icon_only=true icon="trash" title="Remove from this VM" on_click=Callback::new(move |_| draft.update(|d| if let Some(d) = d { d.hw.hostpci.remove(i); }))/>
                        </div>
                    }).collect_view().into_view()
                }
            }}
            <div class="row">
                <select class="in" aria-label="Host device" data-testid="hw-hostpci-pick" on:change=move |e| pick.set(event_target_value(&e))>
                    <option value="">"Add a host device…"</option>
                    {move || devices.get().into_iter().map(|d| view! { <option value=d.address.clone()>{format!("{} · {} {}", d.address, d.vendor_name, d.class_name)}</option> }).collect_view()}
                </select>
                <Btn sm=true icon="plus" testid="hw-hostpci-add" on_click=Callback::new(move |_| {
                    let a = pick.get_untracked();
                    if a.is_empty() { return; }
                    draft.update(|d| if let Some(d) = d { if !d.hw.hostpci.iter().any(|p| p.device == a) { d.hw.hostpci.push(horcrux_common::VmHostPci { device: a.clone(), managed: true, ..Default::default() }) } });
                })>"Add"</Btn>
            </div>
            <p class="muted small">{move || if running.get() { "Needs the VM stopped." } else { "The device is handed over when the VM starts. Prepare devices under Settings › GPUs." }}</p>
        </Card>
    }
}

/// Disks: add, grow, change options, limit I/O, remove. Each is its own action (it touches an image), confirmed where it loses data.
#[component]
fn Disks(
    id: String,
    disks: Vec<horcrux_common::VmDisk>,
    running: Signal<bool>,
    options: RwSignal<Option<api::VmHostOptions>>,
    reload: Callback<()>,
) -> impl IntoView {
    let mounted = store_value(());
    let ui = use_ui();
    let id = store_value(id);
    let size = create_rw_signal("10".to_string());
    let bus = create_rw_signal("virtio".to_string());
    let pool = create_rw_signal(String::new());
    let adding = create_rw_signal(false);
    let add = move |_| {
        let Ok(gb) = size.get_untracked().trim().parse::<u64>() else {
            ui.bad("Give the size in whole GB.");
            return;
        };
        let spec = api::VmDiskSpec {
            size_gb: gb,
            bus: bus.get_untracked(),
            cache: "none".into(),
            discard: true,
            ssd: false,
            iothread: false,
            storage: Some(pool.get_untracked()).filter(|p| !p.is_empty()),
        };
        adding.set(true);
        spawn_local(async move {
            match api::add_vm_disk(&horcrux_ui_base::while_mounted!(id.try_get_value()), &spec)
                .await
            {
                Ok(_) => {
                    ui.ok(format!("Added a {gb} GB disk"));
                    if mounted.try_get_value().is_some() {
                        reload.call(())
                    };
                }
                Err(e) => ui.bad(format!("Disk not added: {}", err_text(&e))),
            }
            adding.put(false);
        });
    };
    let n = disks.len();
    view! {
        <Card title="Disks" icon="disk" sub=format!("{n}")>
            <div class="tw"><table class="tbl cards" data-testid="hw-disks"><thead><tr><th>"#"</th><th>"Image"</th><th>"Size"</th><th>"Bus"</th><th>"Options"</th><th></th></tr></thead><tbody>
                {disks.into_iter().enumerate().map(|(i, d)| {
                    let grow = create_rw_signal(d.size_gb.to_string());
                    let old = d.size_gb;
                    let name = d.path.rsplit('/').next().unwrap_or(&d.path).to_string();
                    let opts = [("discard", d.discard), ("SSD", d.ssd), ("iothread", d.iothread)].iter().filter(|x| x.1).map(|x| x.0).collect::<Vec<_>>().join(", ");
                    let path_full = d.path.clone();
                    let throttle = d.throttle;
                    view! {
                        <tr data-testid="hw-disk">
                            <td class="mono">{format!("disk{i}")}</td>
                            <td class="trunc mono" title=path_full>{name.clone()}{d.storage.clone().map(|s| view! { <span class="muted small">{format!("  ({s})")}</span> })}</td>
                            <td><span class="row"><input class="in" type="number" style="width:80px" aria-label="Size in GB" data-testid="hw-disk-size" prop:value=move || grow.get() on:input=move |e| grow.set(event_target_value(&e))/>"GB"
                                <Btn sm=true testid="hw-disk-grow" disabled=Signal::derive(move || grow.get().trim().parse::<u64>().map_or(true, |v| v <= old)) on_click=Callback::new(move |_| {
                                    let Ok(v) = grow.get_untracked().trim().parse::<u64>() else { return };
                                    spawn_local(async move {
                                        let u = api::VmDiskUpdate { size_gb: Some(v), ..Default::default() };
                                        match api::update_vm_disk(&horcrux_ui_base::while_mounted!(id.try_get_value()), i, &u).await { Ok(_) => { ui.ok(format!("disk{i} is now {v} GB. Grow the file system in the guest to use it.")); if mounted.try_get_value().is_some() { reload.call(()) } } Err(e) => ui.bad(format!("Not resized: {}", err_text(&e))) }
                                    });
                                })>"Grow"</Btn></span></td>
                            <td>{d.disk_type.clone()}</td>
                            <td class="muted">{if opts.is_empty() { "–".to_string() } else { opts }}{(!throttle.is_none()).then_some(" · I/O limited")}</td>
                            <td class="act"><Btn sm=true icon_only=true icon="trash" title="Remove this disk" testid="hw-disk-remove" on_click=Callback::new(move |_| {
                                let nm = name.clone();
                                ui.confirm(DialogSpec {
                                    title: format!("Remove disk{i}?"),
                                    body: format!("{nm} is detached from the VM and its image file is deleted. Snapshots and backups of it stay. This cannot be undone."),
                                    confirm: "Remove and delete the image".into(), danger: true,
                                    on_confirm: Callback::new(move |_| { spawn_local(async move {
                                        match api::remove_vm_disk(&horcrux_ui_base::while_mounted!(id.try_get_value()), i, true).await { Ok(()) => { ui.ok(format!("disk{i} removed")); if mounted.try_get_value().is_some() { reload.call(()) } } Err(e) => ui.bad(format!("Not removed: {}", err_text(&e))) }
                                    }) }),
                                });
                            })/></td>
                        </tr>
                    }
                }).collect_view()}
            </tbody></table></div>
            <div class="row" style="margin-top:10px;flex-wrap:wrap" data-testid="hw-disk-add">
                <b>"Add a disk"</b>
                <input class="in" type="number" style="width:80px" aria-label="New disk size in GB" data-testid="hw-disk-add-size" prop:value=move || size.get() on:input=move |e| size.set(event_target_value(&e))/><span>"GB"</span>
                <select class="in" aria-label="Bus" on:change=move |e| bus.set(event_target_value(&e))>
                    {["virtio", "scsi", "sata", "ide"].into_iter().map(|b| view! { <option value=b>{b}</option> }).collect_view()}
                </select>
                <select class="in" aria-label="Storage" on:change=move |e| pool.set(event_target_value(&e))>
                    <option value="">"VM storage (default)"</option>
                    {move || options.get().map(|o| o.storage_pools.into_iter().map(|p| view! { <option value=p.id.clone()>{format!("{} · {} GB free", p.name, p.available)}</option> }).collect_view())}
                </select>
                <Btn kind="pri" sm=true testid="hw-disk-add-go" disabled=Signal::derive(move || running.get() || adding.get()) on_click=Callback::new(add)>"Add disk"</Btn>
                {move || running.get().then(|| view! { <span class="muted small">"Stop the VM to add a disk."</span> })}
            </div>
        </Card>
    }
}

/// The advanced block of the old hardware page: protection, lock, NUMA, hot-plug limits, SMBIOS, serial ports, virtiofs,
/// shared memory, hook script. In the draft like the rest; hidden behind a disclosure.
#[component]
fn Advanced(draft: RwSignal<Option<Draft>>, running: Signal<bool>) -> impl IntoView {
    let _ = running;
    let a = move || draft.get().map(|d| d.hw.adv).unwrap_or_default();
    let set = move |f: &dyn Fn(&mut horcrux_common::VmAdvanced)| {
        draft.update(|d| {
            if let Some(d) = d {
                f(&mut d.hw.adv)
            }
        })
    };
    let smb = move |f: &dyn Fn(&mut horcrux_common::VmSmbios)| {
        set(&|x| {
            let s = x.smbios.get_or_insert_with(Default::default);
            f(s);
        })
    };
    let lines = |v: Vec<String>| v.join("\n");
    view! {
        <details class="card" data-testid="hw-advanced" style="margin-top:12px">
            <summary class="card-h" style="cursor:pointer">"Advanced"<span class="sub">"protection, lock, hot-plug limits, SMBIOS, serial, virtiofs, shared memory, hook script"</span></summary>
            <div class="card-b"><div class="frm">
                <label>"Protection"</label>
                <label class="row"><input type="checkbox" class="cb" data-testid="hw-protection" prop:checked=move || a().protection on:change=move |e| set(&|x| x.protection = event_target_checked(&e))/>"Refuse delete and disk removal"</label>
                <label>"Lock"</label>
                <label class="row"><input type="checkbox" class="cb" data-testid="hw-lock" prop:checked=move || a().lock.is_some() on:change=move |e| set(&|x| x.lock = event_target_checked(&e).then(|| "locked".to_string()))/>"Refuse start, stop, delete and config changes until unlocked"</label>
                <label>"NUMA"</label>
                <label class="row"><input type="checkbox" class="cb" prop:checked=move || a().numa on:change=move |e| set(&|x| x.numa = event_target_checked(&e))/>"One NUMA node per socket"</label>
                <label>"VM generation ID"</label>
                <label class="row"><input type="checkbox" class="cb" prop:checked=move || a().vmgenid.is_some() on:change=move |e| set(&|x| x.vmgenid = event_target_checked(&e).then(|| "auto".to_string()))/>"Give the guest a generation ID"</label>
                <label for="adv-maxcpu">"Max CPUs (hot-plug)"</label>
                <input id="adv-maxcpu" class="in" type="number" data-testid="hw-maxcpus" prop:value=move || a().max_cpus.map(|v| v.to_string()).unwrap_or_default() on:input=move |e| set(&|x| x.max_cpus = opt_u(event_target_value(&e)))/>
                <label for="adv-maxmem">"Max memory MiB (hot-plug)"</label>
                <input id="adv-maxmem" class="in" type="number" data-testid="hw-maxmem" prop:value=move || a().max_memory_mb.map(|v| v.to_string()).unwrap_or_default() on:input=move |e| set(&|x| x.max_memory_mb = opt_u(event_target_value(&e)).map(|v| v as u64))/>
                <div class="hintt">"A limit is read when the VM starts; only then can processors and memory be added while it runs."</div>
                <label for="adv-hook">"Hook script"</label>
                <input id="adv-hook" class="in" prop:value=move || a().hookscript.unwrap_or_default() on:input=move |e| set(&|x| x.hookscript = opt_s(event_target_value(&e)))/>
                <label>"SMBIOS"</label>
                <span class="row" style="flex-wrap:wrap">
                    <input class="in" placeholder="manufacturer" aria-label="SMBIOS manufacturer" prop:value=move || a().smbios.and_then(|s| s.manufacturer).unwrap_or_default() on:input=move |e| smb(&|s| s.manufacturer = opt_s(event_target_value(&e)))/>
                    <input class="in" placeholder="product" aria-label="SMBIOS product" prop:value=move || a().smbios.and_then(|s| s.product).unwrap_or_default() on:input=move |e| smb(&|s| s.product = opt_s(event_target_value(&e)))/>
                    <input class="in" placeholder="serial" aria-label="SMBIOS serial" prop:value=move || a().smbios.and_then(|s| s.serial).unwrap_or_default() on:input=move |e| smb(&|s| s.serial = opt_s(event_target_value(&e)))/>
                    <input class="in" placeholder="UUID" aria-label="SMBIOS UUID" prop:value=move || a().smbios.and_then(|s| s.uuid).unwrap_or_default() on:input=move |e| smb(&|s| s.uuid = opt_s(event_target_value(&e)))/>
                </span>
                <label for="adv-serial">"Extra serial ports"</label>
                <textarea id="adv-serial" class="in full" rows="2" placeholder="one per line: a socket path or /dev/ttyUSB0"
                    prop:value=move || lines(a().serial.iter().map(|s| s.device.clone().unwrap_or_default()).collect())
                    on:input=move |e| { let t = event_target_value(&e); set(&|x| x.serial = t.lines().map(str::trim).filter(|l| !l.is_empty()).map(|l| horcrux_common::VmSerialPort { device: Some(l.to_string()) }).collect()) }></textarea>
                <label for="adv-virtiofs">"virtiofs shares"</label>
                <textarea id="adv-virtiofs" class="in full" rows="2" placeholder="tag=/pool/directory, one per line"
                    prop:value=move || lines(a().virtiofs.iter().map(|v| format!("{}={}", v.tag, v.path)).collect())
                    on:input=move |e| { let t = event_target_value(&e); set(&|x| x.virtiofs = t.lines().filter_map(|l| l.split_once('=')).map(|(a, b)| horcrux_common::VmVirtiofs { tag: a.trim().into(), path: b.trim().into() }).collect()) }></textarea>
                <label for="adv-shm">"Shared memory (ivshmem)"</label>
                <span class="row"><input id="adv-shm" class="in" placeholder="name" prop:value=move || a().ivshmem.map(|s| s.name).unwrap_or_default()
                        on:input=move |e| { let n = event_target_value(&e); set(&|x| x.ivshmem = if n.trim().is_empty() { None } else { Some(horcrux_common::VmIvshmem { name: n.trim().into(), size_mb: x.ivshmem.as_ref().map(|s| s.size_mb).unwrap_or(32) }) }) }/>
                    <input class="in" style="width:90px" type="number" placeholder="MiB" aria-label="Shared memory size in MiB" prop:value=move || a().ivshmem.map(|s| s.size_mb.to_string()).unwrap_or_default()
                        on:input=move |e| { let v: u64 = event_target_value(&e).trim().parse().unwrap_or(0); set(&|x| if let Some(s) = x.ivshmem.as_mut() { s.size_mb = v }) }/></span>
            </div></div>
        </details>
    }
}

/// Live devices of a running VM: memory balloon target, USB hot-plug, guest-agent actions.
#[component]
fn LiveDevices(
    id: String,
    running: Signal<bool>,
    draft: RwSignal<Option<Draft>>,
    reload: Callback<()>,
) -> impl IntoView {
    let mounted = store_value(());
    let ui = use_ui();
    let id = store_value(id);
    let usb = create_rw_signal(Vec::<crate::api::vm_devices::HostUsbDevice>::new());
    let pick = create_rw_signal(String::new());
    let balloon = create_rw_signal(String::new());
    spawn_local(async move {
        if let Ok(l) = crate::api::vm_devices::list_host_usb().await {
            usb.put(l.into_iter().filter(|d| !d.is_hub).collect());
        }
    });
    view! {
        <Card title="Live devices" icon="usb" sub=Signal::derive(move || if running.get() { String::new() } else { "most actions need the VM running".to_string() }) class="">
            <div class="row" style="flex-wrap:wrap">
                <b>"USB"</b>
                {move || draft.get().map(|d| d.hw.usb).unwrap_or_default().into_iter().map(|u| {
                    let (v, p) = (u.vendor_id.clone(), u.product_id.clone());
                    view! { <span class="tag" data-testid="hw-usb-dev">{format!("{}:{}", u.vendor_id, u.product_id)}
                        <button class="btn sm ghost" type="button" aria-label="Detach" on:click=move |_| { let (v, p) = (v.clone(), p.clone()); spawn_local(async move {
                            match crate::api::vm_devices::detach_usb(&horcrux_ui_base::while_mounted!(id.try_get_value()), &v, &p).await { Ok(()) => { ui.ok("USB device detached"); if mounted.try_get_value().is_some() { reload.call(()) } } Err(e) => ui.bad(format!("Not detached: {}", err_text(&e))) } }) }>"×"</button></span> }
                }).collect_view()}
                <select class="in" aria-label="Host USB device" on:change=move |e| pick.set(event_target_value(&e))>
                    <option value="">"Attach a host USB device…"</option>
                    {move || usb.get().into_iter().map(|d| view! { <option value=format!("{}:{}", d.vendor_id, d.product_id)>{format!("{}:{} {}", d.vendor_id, d.product_id, d.product.clone().or(d.manufacturer.clone()).unwrap_or_default())}</option> }).collect_view()}
                </select>
                <Btn sm=true icon="plus" testid="hw-usb-attach" on_click=Callback::new(move |_| {
                    let p = pick.get_untracked();
                    let Some((v, pr)) = p.split_once(':').map(|(a, b)| (a.to_string(), b.to_string())) else { return };
                    spawn_local(async move { match crate::api::vm_devices::attach_usb(&horcrux_ui_base::while_mounted!(id.try_get_value()), &v, &pr).await { Ok(_) => { ui.ok("USB device attached"); if mounted.try_get_value().is_some() { reload.call(()) } } Err(e) => ui.bad(format!("Not attached: {}", err_text(&e))) } });
                })>"Attach"</Btn>
            </div>
            <div class="row" style="margin-top:10px;flex-wrap:wrap">
                <b>"Memory balloon"</b>
                <input class="in" type="number" style="width:110px" placeholder="target MiB" aria-label="Balloon target in MiB" prop:value=move || balloon.get() on:input=move |e| balloon.set(event_target_value(&e))/>
                <Btn sm=true disabled=Signal::derive(move || !running.get()) testid="hw-balloon-set" on_click=Callback::new(move |_| {
                    let Ok(v) = balloon.get_untracked().trim().parse::<u64>() else { ui.bad("Give the target in MiB."); return };
                    spawn_local(async move { match crate::api::vm_devices::set_balloon(&horcrux_ui_base::while_mounted!(id.try_get_value()), v).await { Ok(_) => ui.ok(format!("Balloon target set to {}", size(v))), Err(e) => ui.bad(format!("Balloon: {}", err_text(&e))) } });
                })>"Set"</Btn>
                <b style="margin-left:14px">"Guest agent"</b>
                {["ping", "shutdown", "sync"].into_iter().map(|a| view! {
                    <Btn sm=true disabled=Signal::derive(move || !running.get()) on_click=Callback::new(move |_| {
                        spawn_local(async move { match crate::api::vm_devices::agent_action(&horcrux_ui_base::while_mounted!(id.try_get_value()), a).await { Ok(_) => ui.ok(format!("Guest agent: {a} sent")), Err(e) => ui.bad(format!("Guest agent: {}", err_text(&e))) } });
                    })>{a}</Btn>
                }).collect_view()}
            </div>
        </Card>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base() -> Draft {
        Draft {
            name: "web".into(),
            cpus: 2,
            memory: 2048,
            hw: VmHardware::default(),
            display: VmDisplay::default(),
        }
    }

    #[test]
    fn nothing_changed_is_no_change() {
        assert!(changes(&base(), &base(), true).is_empty());
    }

    #[test]
    fn a_running_vm_takes_name_and_cdrom_now_and_the_rest_after_a_restart() {
        let mut n = base();
        n.name = "web2".into();
        n.hw.cdrom = Some("/iso/a.iso".into());
        n.hw.firmware = Firmware::Ovmf;
        let c = changes(&base(), &n, true);
        assert_eq!(
            c.iter().find(|c| c.what.starts_with("Name")).unwrap().when,
            When::Now
        );
        assert_eq!(
            c.iter()
                .find(|c| c.what.starts_with("CD-ROM"))
                .unwrap()
                .when,
            When::Now
        );
        assert_eq!(
            c.iter()
                .find(|c| c.what.starts_with("Firmware"))
                .unwrap()
                .when,
            When::Restart
        );
    }

    #[test]
    fn more_processors_and_memory_are_hot_plugged_only_within_the_limits() {
        let mut o = base();
        o.hw.adv.max_cpus = Some(4);
        o.hw.adv.max_memory_mb = Some(4096);
        let mut n = o.clone();
        n.cpus = 4;
        n.memory = 4096;
        let c = changes(&o, &n, true);
        assert!(c.iter().all(|c| c.when == When::Hotplug), "{c:?}");
        n.cpus = 6;
        let c = changes(&o, &n, true);
        assert_eq!(
            c.iter()
                .find(|c| c.what.starts_with("Processors"))
                .unwrap()
                .when,
            When::Restart
        );
        n.cpus = 1;
        let c = changes(&o, &n, true);
        assert_eq!(
            c.iter()
                .find(|c| c.what.starts_with("Processors"))
                .unwrap()
                .when,
            When::Restart,
            "removing is never hot"
        );
    }

    #[test]
    fn a_stopped_vm_saves_everything_for_the_next_start() {
        let mut n = base();
        n.cpus = 4;
        n.hw.balloon = true;
        let c = changes(&base(), &n, false);
        assert_eq!(c.len(), 2);
        assert!(c.iter().all(|c| c.when == When::Start));
    }

    #[test]
    fn what_a_running_vm_may_take_is_only_cdrom_protection_and_lock() {
        let mut n = base().hw;
        n.cdrom = Some("x".into());
        n.adv.protection = true;
        n.firmware = Firmware::Ovmf;
        let l = live_hardware(&base().hw, &n);
        assert_eq!(l.cdrom, Some("x".into()));
        assert!(l.adv.protection);
        assert_eq!(l.firmware, Firmware::Seabios);
    }
}
