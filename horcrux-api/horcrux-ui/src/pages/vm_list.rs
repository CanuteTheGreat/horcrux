use crate::api;
use crate::components::vm_power::{self, PowerAction};
use horcrux_common::VmConfig;
use leptos::*;
use leptos_router::*;

/// Does a VM status pass the `?state=` filter of the list? The dashboard's
/// "Running VMs" / "Stopped VMs" cards link here; an empty or unknown
/// filter shows everything.
pub fn vm_state_matches(filter: &str, status: &horcrux_common::VmStatus) -> bool {
    use horcrux_common::VmStatus::*;
    match filter {
        "running" => matches!(status, Running),
        "stopped" => matches!(status, Stopped),
        "paused" => matches!(status, Paused),
        _ => true,
    }
}

#[component]
pub fn VmList() -> impl IntoView {
    let query = use_query_map();
    let state_filter = move || query.with(|q| q.get("state").cloned().unwrap_or_default());
    let (vms, set_vms) = create_signal(Vec::<VmConfig>::new());
    let (loading, set_loading) = create_signal(true);
    let (error, set_error) = create_signal(None::<String>);
    let (notice, set_notice) = create_signal(None::<String>);
    // A failed action shows as an error (red) until the next action, not as a blue notice.
    let (notice_failed, set_notice_failed) = create_signal(false);
    // What the VM's running shutdown/reboot is doing ("waiting for the guest ...").
    let (progress, set_progress) = create_signal(None::<horcrux_common::power_ops::PowerStatus>);
    let (progress_vm, set_progress_vm) = create_signal((String::new(), String::new()));
    create_effect(move |prev: Option<Option<String>>| {
        let n = notice.get();
        if prev.is_some() && !n.as_deref().is_some_and(|t| t.starts_with("Failed: ")) {
            set_notice_failed.set(false);
        }
        n
    });
    // Saved states (Hyper-V-style "Save state"), by VM id.
    let (saved, set_saved) =
        create_signal(std::collections::HashMap::<String, api::SavedState>::new());
    let (blockers, set_blockers) =
        create_signal(std::collections::HashMap::<String, (String, String)>::new());

    // Every action used to only log to the browser console and never
    // refreshed the list, so Start/Stop/Delete looked like they did nothing.
    let reload = move || {
        spawn_local(async move {
            if let Ok(o) = api::power_overview().await {
                set_saved.set(
                    o.guests
                        .iter()
                        .filter(|g| g.kind == "vm")
                        .filter_map(|g| g.saved.clone().map(|s| (g.id.clone(), s)))
                        .collect(),
                );
                set_blockers.set(
                    o.guests
                        .iter()
                        .filter(|g| g.kind == "vm" && !g.can_save && g.policy.stop_action == "save")
                        .filter_map(|g| {
                            g.save_blocker
                                .clone()
                                .map(|b| (g.id.clone(), (b, crate::pages::blocker_summary_of(g))))
                        })
                        .collect(),
                );
            }
            match api::get_vms().await {
                Ok(vm_list) => {
                    set_vms.set(vm_list);
                    set_error.set(None);
                }
                Err(e) => set_error.set(Some(e.message)),
            }
            set_loading.set(false);
        });
    };

    create_effect(move |_| {
        set_loading.set(true);
        reload();
    });

    let report = move |what: String, r: Result<(), api::ApiError>| {
        match r {
            Ok(()) => set_notice.set(Some(what)),
            // The user pressed Force off while this waited: that action's
            // own answer says the VM is stopped.
            Err(e) if api::is_cancelled_by_force_off(&e) => {}
            Err(e) => {
                set_notice.set(Some(format!("Failed: {}", e.message)));
                set_notice_failed.set(true);
            }
        }
        reload();
    };

    // The reason a VM's last action failed, kept next to that VM's row (the page
    // can be hundreds of rows long: a banner at the top is out of sight).
    let (row_errors, set_row_errors) =
        create_signal(std::collections::HashMap::<String, (String, String)>::new());
    let report_vm = move |vm_id: &str, verb: &str, what: String, r: Result<(), api::ApiError>| {
        match &r {
            Err(e) => set_row_errors.update(|m| {
                m.insert(vm_id.to_string(), (verb.to_string(), e.message.clone()));
            }),
            Ok(()) => set_row_errors.update(|m| {
                m.remove(vm_id);
            }),
        }
        report(what, r);
    };

    let resume_vm = move |vm_id: String| {
        set_notice.set(Some(format!("Resuming VM {}...", vm_id)));
        spawn_local(async move {
            let r = api::resume_vm(&vm_id).await.map(|_| ());
            report_vm(
                &vm_id,
                "Resume",
                format!("VM {} is running again", vm_id),
                r,
            );
        });
    };

    let start_vm = move |vm_id: String| {
        set_notice.set(Some(format!("Starting VM {}...", vm_id)));
        spawn_local(async move {
            let mut r = api::start_vm(&vm_id).await;
            // One click: a saved state that no longer matches the disks is set
            // aside (kept) and the VM starts normally.
            if let Err(e) = &r {
                if api::is_stale_state_conflict(e)
                    && vm_power::ask(&format!(
                        "VM {vm_id} has a saved state that no longer matches its disks, so it cannot be resumed.\n\n\
                         Discard it and start the VM normally? (The old state is kept aside on the host, not deleted.)"
                    ))
                {
                    r = api::start_vm_discard_state(&vm_id).await;
                }
            }
            report_vm(&vm_id, "Start", format!("VM {} started", vm_id), r);
        });
    };

    // Clean shutdown (ACPI power button), reboot.
    let shutdown_vm = move |vm_id: String| {
        if !vm_power::ask(
            &vm_power::confirm_text(PowerAction::Shutdown, &vm_id).unwrap_or_default(),
        ) {
            return;
        }
        set_notice.set(Some(format!("Shutting down VM {}...", vm_id)));
        let active = std::rc::Rc::new(std::cell::Cell::new(true));
        set_progress_vm.set((vm_id.clone(), vm_id.clone()));
        vm_power::watch_power(vm_id.clone(), active.clone(), set_progress);
        spawn_local(async move {
            let r = api::shutdown_vm(&vm_id, 60, false).await.map(|_| ());
            active.set(false);
            report_vm(&vm_id, "Shutdown", format!("VM {} has shut down", vm_id), r);
        });
    };
    let reboot_vm = move |vm_id: String| {
        if !vm_power::ask(&vm_power::confirm_text(PowerAction::Reboot, &vm_id).unwrap_or_default())
        {
            return;
        }
        set_notice.set(Some(format!("Rebooting VM {}...", vm_id)));
        let active = std::rc::Rc::new(std::cell::Cell::new(true));
        set_progress_vm.set((vm_id.clone(), vm_id.clone()));
        vm_power::watch_power(vm_id.clone(), active.clone(), set_progress);
        spawn_local(async move {
            let r = api::reboot_vm(&vm_id).await.map(|_| ());
            active.set(false);
            report_vm(
                &vm_id,
                "Reboot",
                format!("VM {} rebooted and running again", vm_id),
                r,
            );
        });
    };

    let save_state = move |vm_id: String| {
        set_notice.set(Some(format!("Saving state of VM {}...", vm_id)));
        spawn_local(async move {
            let r = api::save_guest_state("vm", &vm_id).await.map(|_| ());
            report_vm(
                &vm_id,
                "Save state",
                format!("VM {} saved to disk and stopped", vm_id),
                r,
            );
        });
    };
    let resume_state = move |vm_id: String| {
        set_notice.set(Some(format!(
            "Resuming VM {} from its saved state...",
            vm_id
        )));
        spawn_local(async move {
            let r = api::resume_guest_state("vm", &vm_id).await.map(|_| ());
            report_vm(&vm_id, "Resume", format!("VM {} resumed", vm_id), r);
        });
    };
    let discard_state = move |vm_id: String| {
        spawn_local(async move {
            let r = api::discard_guest_state("vm", &vm_id).await;
            report(format!("Saved state of VM {} discarded", vm_id), r);
        });
    };

    let stop_vm = move |vm_id: String| {
        if !vm_power::ask(&vm_power::confirm_text(PowerAction::Stop, &vm_id).unwrap_or_default()) {
            return;
        }
        set_notice.set(Some(format!("Stopping VM {}...", vm_id)));
        spawn_local(async move {
            let r = api::stop_vm(&vm_id).await;
            report_vm(
                &vm_id,
                "Stop",
                format!("VM {} is stopped (its process is gone)", vm_id),
                r,
            );
        });
    };

    // Clone dialog: name, full or linked, start afterwards. (It used to be
    // a browser prompt for the name that always sent mode "full".)
    let (clone_src, set_clone_src) = create_signal(None::<VmConfig>);
    let (clone_name, set_clone_name) = create_signal(String::new());
    let (clone_mode, set_clone_mode) = create_signal("full".to_string());
    let (clone_start, set_clone_start) = create_signal(false);
    let (clone_error, set_clone_error) = create_signal(None::<String>);
    let (cloning, set_cloning) = create_signal(false);
    let (clone_storage, set_clone_storage) = create_signal(String::new());
    let (file_pools, set_file_pools) = create_signal(Vec::<api::StoragePoolInfo>::new());
    // Clone > Snapshot (Proxmox): "" = the current state.
    let (clone_from, set_clone_from) = create_signal(String::new());
    // Optional ID for the clone; empty = the next free number (shown as the hint).
    let (clone_id, set_clone_id) = create_signal(String::new());
    let (clone_id_hint, set_clone_id_hint) = create_signal(String::new());
    let (clone_snaps, set_clone_snaps) = create_signal(Vec::<api::VmSnapshot>::new());

    let open_clone = move |vm: VmConfig| {
        set_clone_name.set(format!("{}-clone", vm.name));
        set_clone_mode.set("full".to_string());
        set_clone_start.set(false);
        set_clone_error.set(None);
        set_clone_storage.set(String::new());
        set_clone_from.set(String::new());
        set_clone_id.set(String::new());
        set_clone_id_hint.set(String::new());
        spawn_local(async move {
            if let Ok(id) = api::next_vm_id_hint().await {
                set_clone_id_hint.set(id);
            }
        });
        set_clone_snaps.set(Vec::new());
        let snap_vm = vm.id.clone();
        spawn_local(async move {
            if let Ok(s) = api::get_vm_snapshots(&snap_vm).await {
                set_clone_snaps.set(s);
            }
        });
        spawn_local(async move {
            if let Ok(p) = api::get_storage_pools().await {
                set_file_pools.set(
                    p.into_iter()
                        .filter(crate::pages::backup::dashboard::restore_pool)
                        .collect(),
                );
            }
        });
        set_clone_src.set(Some(vm));
    };

    let submit_clone = move |ev: leptos::ev::SubmitEvent| {
        ev.prevent_default();
        let Some(src) = clone_src.get() else { return };
        let name = clone_name.get();
        if name.trim().is_empty() {
            set_clone_error.set(Some("Enter a name for the clone".to_string()));
            return;
        }
        let (mode, start) = (clone_mode.get(), clone_start.get());
        let storage = clone_storage.get();
        let from = clone_from.get();
        let new_id = clone_id.get();
        let from_name = clone_snaps
            .get()
            .into_iter()
            .find(|s| s.id == from)
            .map(|s| s.name);
        let mode = if from.is_empty() {
            mode
        } else {
            "full".to_string()
        };
        set_cloning.set(true);
        spawn_local(async move {
            let r = api::clone_vm_to(
                &src.id,
                &name,
                &mode,
                start,
                Some(&storage),
                Some(&from),
                Some(&new_id),
            )
            .await;
            set_cloning.set(false);
            match r {
                Ok(vm) => {
                    set_clone_src.set(None);
                    report(
                        match &from_name {
                            Some(sn) => format!(
                                "VM {} cloned from snapshot {} as {} ({})",
                                src.id, sn, vm.name, vm.id
                            ),
                            None => format!(
                                "VM {} cloned ({}) as {} ({})",
                                src.id, mode, vm.name, vm.id
                            ),
                        },
                        Ok(()),
                    );
                }
                // Keep the dialog open with the API's reason.
                Err(e) => set_clone_error.set(Some(e.message)),
            }
        });
    };

    // Like Proxmox: deleting is permanent, so the user types the VM's id.
    let delete_vm = move |vm_id: String| {
        let running = vms
            .get_untracked()
            .iter()
            .any(|v| v.id == vm_id && v.status == horcrux_common::VmStatus::Running);
        if vm_power::confirm_delete(&vm_id, running) {
            set_notice.set(Some(if running {
                format!("Stopping VM {} before deleting it...", vm_id)
            } else {
                format!("Deleting VM {}...", vm_id)
            }));
            spawn_local(async move {
                // the server refuses to delete a running VM: power it off first, as the question said
                if running {
                    if let Err(e) = vm_power::run_power_action(&vm_id, PowerAction::Stop).await {
                        report(String::new(), Err(e));
                        return;
                    }
                }
                let r = api::delete_vm(&vm_id).await;
                report(format!("VM {} deleted", vm_id), r);
            });
        }
    };

    view! {
        <div class="vm-list">
            <div class="page-header">
                <h1>"Virtual Machines"</h1>
                <crate::components::sandbox::SandboxLaunch />
                <A href="/vms/create" class="btn btn-primary">"Create VM"</A>
                <A href="/vms/gaming/new" class="btn" id="vm-new-gaming">"New Gaming VM"</A>
                <A href="/vms/import-ovf" class="btn">"Import OVF / OVA"</A>
                <A href="/vms/import-esxi" class="btn">"Import from ESXi"</A>
                <A href="/vms/import-libvirt" class="btn">"Import from libvirt"</A>
                <A href="/vms/incus" class="btn" id="vm-incus-instances">"Incus instances"</A>
                <A href="/vms/import-proxmox" class="btn" id="vm-import-proxmox">"Import from Proxmox"</A>
            </div>
            <crate::pages::UnmanagedLibvirtBanner/>
            <nav class="filter-links" id="vm-state-filter" aria-label="Filter by state">
                <A href="/vms" class="filter-link" attr:id="vm-filter-all">"All"</A>
                <A href="/vms?state=running" class="filter-link" attr:id="vm-filter-running">"Running"</A>
                <A href="/vms?state=stopped" class="filter-link" attr:id="vm-filter-stopped">"Stopped"</A>
                <A href="/vms?state=paused" class="filter-link" attr:id="vm-filter-paused">"Paused"</A>
            </nav>
            {move || {
                let (id, name) = progress_vm.get();
                view! { <vm_power::PowerProgress progress=progress id=id name=name
                    on_forced=Callback::new(move |m: String| { set_notice.set(Some(m)); reload(); })/> }
            }}
            {move || notice.get().filter(|_| progress.get().is_none() || notice_failed.get()).map(|n| view! {
                <div class=move || if notice_failed.get() { "alert alert-error" } else { "alert alert-info" } id="vm-notice"
                    role=move || if notice_failed.get() { "alert" } else { "status" }>{n}</div>
            })}

            {move || {
                if loading.get() {
                    view! { <p class="loading">"Loading VMs..."</p> }.into_view()
                } else if let Some(err) = error.get() {
                    view! { <p class="error">"Error: " {err}</p> }.into_view()
                } else {
                    let filter = state_filter();
                    let total = vms.get().len();
                    let vm_list: Vec<VmConfig> = vms.get().into_iter().filter(|v| vm_state_matches(&filter, &v.status)).collect();
                    if vm_list.is_empty() && total > 0 {
                        view! { <p class="no-data" id="vm-filter-empty">{format!("No {} VMs. ", filter)}<A href="/vms">"Show all VMs"</A></p> }.into_view()
                    } else if vm_list.is_empty() {
                        view! { <p class="no-data">"No virtual machines found. Create one to get started!"</p> }.into_view()
                    } else {
                        view! {
                            <table class="vm-table">
                                <thead>
                                    <tr>
                                        <th>"ID"</th>
                                        <th>"Name"</th>
                                        <th>"Status"</th>
                                        <th>"Hypervisor"</th>
                                        <th>"CPUs"</th>
                                        <th>"Memory"</th>
                                        <th>"Architecture"</th>
                                        <th>"Actions"</th>
                                    </tr>
                                </thead>
                                <tbody>
                                    {vm_list.into_iter().map(|vm| {
                                        let console_href = format!("/vms/{}/console", vm.id);
                                        let vm_id_start = vm.id.clone();
                                        let vm_id_stop = vm.id.clone();
                                        let vm_id_shutdown = vm.id.clone();
                                        let vm_id_reboot = vm.id.clone();
                                        let hardware_href = format!("/vms/{}/hardware", vm.id);
                                        let detail_href = format!("/vms/{}", vm.id);
                                        let template_href = format!("/templates?vm={}", vm.id);
                                        let is_qemu = vm.hypervisor == horcrux_common::VmHypervisor::Qemu;
                                        let vm_id_delete = vm.id.clone();
                                        let vm_id_save = vm.id.clone();
                                        let vm_id_resume = vm.id.clone();
                                        let vm_id_discard = vm.id.clone();
                                        let saved_state = saved.get().get(&vm.id).cloned();
                                        let blocker = blockers.get().get(&vm.id).cloned();
                                        let running = matches!(vm.status, horcrux_common::VmStatus::Running | horcrux_common::VmStatus::Paused);
                                        // Power buttons follow the state: a stopped VM cannot be shut down,
                                        // rebooted or stopped, a running one cannot be started again.
                                        let is_running = vm.status == horcrux_common::VmStatus::Running;
                                        let is_stopped = vm.status == horcrux_common::VmStatus::Stopped;
                                        let is_paused = vm.status == horcrux_common::VmStatus::Paused;
                                        let vm_for_clone = vm.clone();
                                        let status_class = match vm.status {
                                            horcrux_common::VmStatus::Running => "status-running",
                                            horcrux_common::VmStatus::Stopped => "status-stopped",
                                            horcrux_common::VmStatus::Paused => "status-paused",
                                            horcrux_common::VmStatus::Unknown => "status-unknown",
                                        };

                                        view! {
                                            <tr data-vm-id=vm.id.clone()>
                                                <td>{&vm.id}</td>
                                                <td><strong>{&vm.name}</strong></td>
                                                <td><span class={status_class}>{vm.status.to_string()}</span>
                                                    {
                                                        let eid = vm.id.clone();
                                                        let tid = vm.id.clone();
                                                        move || row_errors.get().get(&eid).cloned().map(|(verb, msg)| {
                                                            let eid = eid.clone();
                                                            view! {
                                                                <div class="alert alert-error vm-row-error" role="alert" data-vm-error=eid.clone()>
                                                                    <strong>{format!("{verb} failed: ")}</strong>{msg}" "
                                                                    <A href=format!("/tasks?target={}", urlencoding::encode(&tid))>"Task log"</A>
                                                                    " "
                                                                    <button class="btn btn-sm vm-row-error-dismiss" type="button"
                                                                        on:click=move |_| set_row_errors.update(|m| { m.remove(&eid); })>"Dismiss"</button>
                                                                </div>
                                                            }
                                                        })
                                                    }
                                                    {saved_state.clone().map(|s| view! {
                                                        <span class="badge badge-info saved-badge" title=s.mechanism.clone()>{crate::pages::saved_label(&s)}</span>
                                                    })}
                                                    {blocker.map(|(full, short)| view! { <small class="save-blocker" title=full>" ⚠ "{short}" "<a href="/system/power">"Details"</a></small> })}
                                                </td>
                                                <td>{format!("{:?}", vm.hypervisor)}</td>
                                                <td>{vm.cpus}</td>
                                                <td>{format!("{} MB", vm.memory)}</td>
                                                <td>{format!("{:?}", vm.architecture)}</td>
                                                <td class="actions">
                                                    <A href=console_href class="btn btn-sm btn-primary">"Console"</A>
                                                    <button
                                                        class="btn btn-sm btn-success vm-start"
                                                        disabled=is_running
                                                        title=if is_paused { "The VM is paused: let it run again" } else { "Power on the VM" }
                                                        on:click=move |_| if is_paused { resume_vm(vm_id_start.clone()) } else { start_vm(vm_id_start.clone()) }
                                                    >{if is_paused { "Resume" } else if saved_state.is_some() { "Start (resume)" } else { "Start" }}</button>
                                                    {saved_state.is_some().then(|| view! {
                                                        <button class="btn btn-sm btn-success vm-resume-state"
                                                            on:click=move |_| resume_state(vm_id_resume.clone())>"Resume"</button>
                                                        <button class="btn btn-sm btn-secondary vm-discard-state"
                                                            title="Delete the saved state; the VM then boots normally"
                                                            on:click=move |_| discard_state(vm_id_discard.clone())>"Discard state"</button>
                                                    })}
                                                    {(running && saved_state.is_none()).then(|| view! {
                                                        <button class="btn btn-sm btn-warning vm-save-state"
                                                            title="Save RAM and device state to disk and stop the VM"
                                                            on:click=move |_| save_state(vm_id_save.clone())>"Save state"</button>
                                                    })}
                                                    {is_qemu.then(|| view! {
                                                        <button
                                                            class="btn btn-sm btn-warning vm-shutdown"
                                                            disabled=is_stopped
                                                            title="ACPI shutdown (the guest powers itself off)"
                                                            on:click=move |_| shutdown_vm(vm_id_shutdown.clone())
                                                        >"Shutdown"</button>
                                                        <button
                                                            class="btn btn-sm btn-secondary vm-reboot"
                                                            disabled=is_stopped
                                                            on:click=move |_| reboot_vm(vm_id_reboot.clone())
                                                        >"Reboot"</button>
                                                    })}
                                                    <button
                                                        class="btn btn-sm btn-warning vm-stop"
                                                        disabled=is_stopped
                                                        title="Stop immediately (like pulling the power)"
                                                        on:click=move |_| stop_vm(vm_id_stop.clone())
                                                    >"Stop"</button>
                                                    <A href=detail_href class="btn btn-sm btn-secondary vm-detail-link">"Details"</A>
                                                    <A href=hardware_href class="btn btn-sm btn-secondary vm-hardware-link">"Hardware"</A>
                                                    <button
                                                        class="btn btn-sm btn-secondary"
                                                        on:click=move |_| open_clone(vm_for_clone.clone())
                                                    >"Clone"</button>
                                                    <A href=template_href class="btn btn-sm btn-secondary vm-template-link">"Make template"</A>
                                                    <button
                                                        class="btn btn-sm btn-danger"
                                                        on:click=move |_| delete_vm(vm_id_delete.clone())
                                                    >"Delete"</button>
                                                </td>
                                            </tr>
                                        }
                                    }).collect_view()}
                                </tbody>
                            </table>
                        }.into_view()
                    }
                }
            }}

            {move || clone_src.get().map(|src| view! {
                <div class="modal" id="clone-dialog">
                    <div class="modal-content">
                        <h2>"Clone " {src.name.clone()}</h2>
                        <form id="clone-vm-form" on:submit=submit_clone>
                            {move || clone_error.get().map(|e| view! { <div class="alert alert-error" id="clone-error">{e}</div> })}
                            <div class="form-group">
                                <label for="clone-name">"Name"</label>
                                <input id="clone-name" type="text" required prop:value=clone_name
                                    on:input=move |ev| set_clone_name.set(event_target_value(&ev))/>
                            </div>
                            <div class="form-group">
                                <label for="clone-id">"ID (optional)"</label>
                                <input id="clone-id" type="text" prop:value=clone_id
                                    placeholder=move || clone_id_hint.get()
                                    on:input=move |ev| set_clone_id.set(event_target_value(&ev))/>
                                <small>"Leave empty for the next free ID."</small>
                            </div>
                            <div class="form-group">
                                <label for="clone-from">"Clone from"</label>
                                <select id="clone-from" on:change=move |ev| {
                                    let v = event_target_value(&ev);
                                    if !v.is_empty() {
                                        set_clone_mode.set("full".to_string());
                                    }
                                    set_clone_from.set(v);
                                }>
                                    <option value="" selected=move || clone_from.get().is_empty()>"Current state"</option>
                                    {move || clone_snaps.get().into_iter().map(|s| {
                                        let id = s.id.clone();
                                        view! {
                                            <option value=s.id.clone() selected=move || clone_from.get() == id>
                                                {format!("Snapshot {} ({})", s.name, crate::utils::format_local(s.created_at))}
                                            </option>
                                        }
                                    }).collect_view()}
                                </select>
                                {move || (!clone_from.get().is_empty()).then(|| view! {
                                    <small class="form-help" id="clone-from-help">
                                        "The clone gets the disks and hardware as they were at this snapshot (a full copy; this VM is not changed and may keep running)."
                                    </small>
                                })}
                            </div>
                            <div class="form-group">
                                <label for="clone-mode">"Mode"</label>
                                <select id="clone-mode" prop:value=clone_mode
                                    on:change=move |ev| set_clone_mode.set(event_target_value(&ev))>
                                    <option value="full">"Full clone (independent copy of the disk)"</option>
                                    <option value="linked" disabled=move || !clone_from.get().is_empty()>"Linked clone (qcow2 overlay on this VM's disk)"</option>
                                </select>
                                {move || (clone_mode.get() == "linked").then(|| view! {
                                    <small class="form-help" id="clone-linked-help">
                                        "A linked clone only stores its own changes and reads the rest from this VM's disk, so this VM can't be deleted while the clone exists."
                                    </small>
                                })}
                            </div>
                            <div class="form-group">
                                <label for="clone-storage">"Target storage"</label>
                                <select id="clone-storage" on:change=move |ev| set_clone_storage.set(event_target_value(&ev))>
                                    <option value="" selected=move || clone_storage.get().is_empty()>"VM storage (default)"</option>
                                    {move || file_pools.get().into_iter().map(|p| {
                                        let id = p.id.clone();
                                        view! {
                                            <option value=p.id.clone() selected=move || clone_storage.get() == id>
                                                {format!("{} ({} free)", p.name, api::human_bytes(p.available_bytes))}
                                            </option>
                                        }
                                    }).collect_view()}
                                </select>
                            </div>
                            <div class="form-group">
                                <label>
                                    <input id="clone-start" type="checkbox" prop:checked=clone_start
                                        on:change=move |ev| set_clone_start.set(event_target_checked(&ev))/>
                                    " Start the clone afterwards"
                                </label>
                            </div>
                            <div class="form-actions">
                                <button type="button" class="btn btn-secondary"
                                    on:click=move |_| set_clone_src.set(None)>"Cancel"</button>
                                <button id="clone-submit" type="submit" class="btn btn-primary" disabled=cloning>
                                    {move || if cloning.get() { "Cloning..." } else { "Clone" }}
                                </button>
                            </div>
                        </form>
                    </div>
                </div>
            })}
        </div>
    }
}

#[cfg(test)]
mod filter_tests {
    use super::vm_state_matches;
    use horcrux_common::VmStatus::*;

    #[test]
    fn state_filter_selects_the_right_subset() {
        assert!(vm_state_matches("running", &Running));
        assert!(!vm_state_matches("running", &Stopped));
        assert!(vm_state_matches("stopped", &Stopped));
        assert!(!vm_state_matches("stopped", &Paused));
        assert!(vm_state_matches("paused", &Paused));
        for s in [Running, Stopped, Paused, Unknown] {
            assert!(vm_state_matches("", &s));
            assert!(vm_state_matches("bogus", &s));
        }
    }
}
