use crate::api;
use leptos::*;
use leptos_router::*;

/// localStorage key: the VM the last snapshot was taken of (the Create
/// dialog's default when the page shows every VM).
const LAST_VM_KEY: &str = "hx-snapshots-last-vm";

fn local_storage() -> Option<web_sys::Storage> {
    web_sys::window().and_then(|w| w.local_storage().ok().flatten())
}

/// Newest first; ties broken by VM and name so the order is stable.
pub fn sort_snapshots(v: &mut [api::VmSnapshot]) {
    v.sort_by(|a, b| {
        b.created_at
            .cmp(&a.created_at)
            .then_with(|| a.vm_id.cmp(&b.vm_id))
            .then_with(|| a.name.cmp(&b.name))
    });
}

/// The VM the Create dialog starts on: the filtered VM, else the VM of the
/// last snapshot taken here (if it still exists), else the first VM.
pub fn default_snapshot_vm(
    filter: &str,
    last_used: Option<&str>,
    vm_ids: &[String],
) -> Option<String> {
    if !filter.is_empty() && vm_ids.iter().any(|v| v == filter) {
        return Some(filter.to_string());
    }
    last_used
        .filter(|l| vm_ids.iter().any(|v| v == l))
        .map(str::to_string)
        .or_else(|| vm_ids.first().cloned())
}

/// The confirmation shown before a rollback: what is lost and what is kept.
pub fn restore_question(vm: &str, snapshot: &str) -> String {
    format!(
        "Roll {vm} back to snapshot {snapshot}? Changes made since the snapshot are lost; \
         other snapshots are kept."
    )
}

/// The Parent column: the snapshot this one was taken on top of, or "-"
/// for the first one (Proxmox shows the same chain as a tree).
pub fn parent_label(all: &[api::VmSnapshot], s: &api::VmSnapshot) -> String {
    s.parent_id
        .as_deref()
        .map(|p| {
            all.iter()
                .find(|o| o.id == p)
                .map(|o| o.name.clone())
                .unwrap_or_else(|| "(deleted)".to_string())
        })
        .unwrap_or_else(|| "-".to_string())
}

#[component]
pub fn SnapshotList() -> impl IntoView {
    // "" = every VM (the default: a snapshot just taken is always visible).
    let (selected_vm, set_selected_vm) = create_signal(String::new());
    let (snapshots, set_snapshots) = create_signal(Vec::<api::VmSnapshot>::new());
    let (vms, set_vms) = create_signal(Vec::<horcrux_common::VmConfig>::new());
    let (vms_loaded, set_vms_loaded) = create_signal(false);
    let (loading, set_loading) = create_signal(false);
    let (error, set_error) = create_signal(None::<String>);
    let (show_create_dialog, set_show_create_dialog) = create_signal(false);
    let (notice, set_notice) = create_signal(None::<String>);
    let (refresh, set_refresh) = create_signal(0u32);
    let (snap_vm, set_snap_vm) = create_signal(String::new());
    // Only a running VM has memory to save.
    let snap_vm_running = move || {
        let id = snap_vm.get();
        vms.with(|v| {
            v.iter()
                .any(|vm| vm.id == id && vm.status == horcrux_common::VmStatus::Running)
        })
    };
    let (snap_name, set_snap_name) = create_signal(String::new());
    let (snap_desc, set_snap_desc) = create_signal(String::new());
    let (snap_memory, set_snap_memory) = create_signal(false);
    let (creating, set_creating) = create_signal(false);
    let (create_error, set_create_error) = create_signal(None::<String>);
    let load_seq = store_value(0u64);

    // `?vm=<id>` (VM detail page, links) preselects one VM.
    let query = use_query_map();
    create_effect(move |_| {
        if let Some(v) = query.get().get("vm") {
            set_selected_vm.set(v.clone());
        }
    });

    // Load VMs for the filter and the Create dialog
    spawn_local(async move {
        match api::get_vms().await {
            Ok(vm_list) => set_vms.set(vm_list),
            Err(e) => set_error.set(Some(format!("Could not load VMs: {}", e.message))),
        }
        set_vms_loaded.set(true);
    });

    // Load the snapshots of the selected VM, or of every VM.
    create_effect(move |_| {
        let vm_id = selected_vm.get();
        let _ = refresh.get();
        let ids: Vec<String> = if vm_id.is_empty() {
            vms.get().into_iter().map(|v| v.id).collect()
        } else {
            vec![vm_id]
        };
        load_seq.update_value(|n| *n += 1);
        let seq = load_seq.get_value();
        set_loading.set(true);
        spawn_local(async move {
            let mut all = Vec::new();
            let mut failed = Vec::new();
            for id in &ids {
                match api::get_vm_snapshots(id).await {
                    Ok(list) => all.extend(list),
                    Err(e) => failed.push(format!("{id}: {}", e.message)),
                }
            }
            if load_seq.get_value() != seq {
                return; // a newer load (filter changed) owns the table
            }
            sort_snapshots(&mut all);
            set_snapshots.set(all);
            set_error.set(
                (!failed.is_empty())
                    .then(|| format!("Could not load snapshots of {}", failed.join("; "))),
            );
            set_loading.set(false);
        });
    });

    let vm_name = move |id: &str| {
        vms.with(|v| {
            v.iter()
                .find(|vm| vm.id == id)
                .map(|vm| vm.name.clone())
                .unwrap_or_else(|| id.to_string())
        })
    };

    let confirm = |msg: &str| {
        web_sys::window()
            .and_then(|w| w.confirm_with_message(msg).ok())
            .unwrap_or(false)
    };

    // Messages name the snapshot and its VM (users never see snapshot ids).
    let restore_snapshot = move |vm_id: String,
                                 snapshot_id: String,
                                 name: String,
                                 ram: bool,
                                 settings_saved: bool| {
        let vm = vm_name(&vm_id);
        let running = vms.with(|v| {
            v.iter()
                .any(|x| x.id == vm_id && x.status == horcrux_common::VmStatus::Running)
        });
        let mut q = restore_question(&vm, &name);
        // Say up front what comes back: the settings only for snapshots that hold them.
        q.push_str(if settings_saved {
            " The VM's settings (CPUs, memory, hardware) go back as well."
        } else {
            " This snapshot was taken before settings were saved with snapshots: only the disks go back; CPUs, memory and hardware stay as they are now."
        });
        if ram && !running {
            q.push_str(" The snapshot holds the VM's memory: the VM is started and resumes where the snapshot was taken.");
        } else if !ram && running {
            q.push_str(" This snapshot has no memory state: shut the VM down first.");
        }
        if confirm(&q) {
            set_notice.set(None);
            set_error.set(None);
            spawn_local(async move {
                match api::restore_snapshot_with(&vm_id, &snapshot_id, ram).await {
                    // The server says what was rolled back ("disks only", "disks and settings").
                    Ok(o) => set_notice.set(Some(format!(
                        "{vm}, snapshot {name}: {}.{}",
                        if o.summary.is_empty() {
                            "Rolled back"
                        } else {
                            &o.summary
                        },
                        o.settings_note.map(|n| format!(" {n}")).unwrap_or_default()
                    ))),
                    Err(e) => set_error.set(Some(format!(
                        "Rolling {vm} back to {name} failed: {}",
                        e.message
                    ))),
                }
                set_refresh.update(|n| *n += 1);
            });
        }
    };

    let delete_snapshot = move |vm_id: String, snapshot_id: String, name: String| {
        let vm = vm_name(&vm_id);
        if confirm(&format!(
            "Delete snapshot {name} of {vm}? The VM keeps its current state; only this restore point is removed."
        )) {
            set_notice.set(None);
            set_error.set(None);
            spawn_local(async move {
                match api::delete_snapshot(&vm_id, &snapshot_id).await {
                    Ok(_) => set_notice.set(Some(format!("Snapshot {name} of {vm} deleted"))),
                    Err(e) => set_error.set(Some(format!(
                        "Deleting snapshot {name} of {vm} failed: {}",
                        e.message
                    ))),
                }
                set_refresh.update(|n| *n += 1);
            });
        }
    };

    let open_create = move |_: ev::MouseEvent| {
        let ids: Vec<String> = vms.with(|v| v.iter().map(|vm| vm.id.clone()).collect());
        let last = local_storage().and_then(|s| s.get_item(LAST_VM_KEY).ok().flatten());
        set_snap_vm.set(
            default_snapshot_vm(&selected_vm.get_untracked(), last.as_deref(), &ids)
                .unwrap_or_default(),
        );
        set_create_error.set(None);
        set_show_create_dialog.set(true);
    };

    let submit_create = move |ev: ev::SubmitEvent| {
        ev.prevent_default();
        let vm_id = snap_vm.get();
        if vm_id.is_empty() {
            set_create_error.set(Some("Choose the VM to snapshot".to_string()));
            return;
        }
        let name = snap_name.get().trim().to_string();
        if name.is_empty() {
            set_create_error.set(Some("Snapshot name is required".to_string()));
            return;
        }
        let desc = snap_desc.get();
        let desc = (!desc.trim().is_empty()).then_some(desc);
        let memory = snap_memory.get() && snap_vm_running();
        set_creating.set(true);
        spawn_local(async move {
            match api::create_snapshot(&vm_id, &name, desc, memory).await {
                Ok(_) => {
                    set_show_create_dialog.set(false);
                    set_create_error.set(None);
                    set_snap_name.set(String::new());
                    set_snap_desc.set(String::new());
                    if let Some(s) = local_storage() {
                        let _ = s.set_item(LAST_VM_KEY, &vm_id);
                    }
                    // keep the new snapshot in view: a filter on another VM
                    // switches to the snapshotted one
                    let f = selected_vm.get_untracked();
                    if !f.is_empty() && f != vm_id {
                        set_selected_vm.set(vm_id.clone());
                    }
                    set_error.set(None);
                    set_notice.set(Some(format!(
                        "Snapshot {} of {} created",
                        name,
                        vm_name(&vm_id)
                    )));
                    set_refresh.update(|n| *n += 1);
                }
                Err(e) => set_create_error.set(Some(e.message)),
            }
            set_creating.set(false);
        });
    };

    view! {
        <div class="snapshot-list">
            {move || notice.get().map(|n| view! { <div class="alert alert-success" id="snapshot-notice">{n}</div> })}
            <div class="page-header">
                <h1>"VM Snapshots"</h1>
                <div class="header-actions actions">
                    <a class="btn btn-secondary" id="snapshot-schedules-link" href="/backup/snapshots">"Schedules and quotas"</a>
                    <button
                        id="snapshot-create-btn"
                        class="btn btn-primary"
                        on:click=open_create
                        disabled=move || vms.with(|v| v.is_empty())
                    >"Create Snapshot"</button>
                </div>
            </div>

            <div class="form-group vm-selector" style="max-width:32rem">
                <label for="snapshot-vm-filter">"Show snapshots of"</label>
                <select
                    id="snapshot-vm-filter"
                    on:change=move |ev| set_selected_vm.set(event_target_value(&ev))
                >
                    <option value="" selected=move || selected_vm.get().is_empty()>"All VMs"</option>
                    {move || vms.get().into_iter().map(|vm| {
                        let id = vm.id.clone();
                        view! {
                            <option value={vm.id.clone()} selected=move || selected_vm.get() == id>{format!("{} ({})", vm.name, vm.id)}</option>
                        }
                    }).collect_view()}
                </select>
            </div>

            {move || error.get().map(|err| view! { <p class="error" id="snapshot-error">"Error: " {err}</p> })}

            {move || {
                let list = snapshots.get();
                if vms_loaded.get() && vms.with(|v| v.is_empty()) {
                    view! {
                        <div class="no-data empty-state" id="snapshots-no-vms">
                            <p>"There are no VMs yet, so there is nothing to snapshot."</p>
                            <a class="btn btn-primary" href="/vms/create">"Create VM"</a>
                        </div>
                    }.into_view()
                } else if (loading.get() || !vms_loaded.get()) && list.is_empty() {
                    view! { <p class="loading">"Loading snapshots..."</p> }.into_view()
                } else if list.is_empty() {
                    view! {
                        <div class="no-data" id="snapshots-empty">
                            <p>{move || if selected_vm.get().is_empty() {
                                "No VM has a snapshot yet.".to_string()
                            } else {
                                format!("{} has no snapshots yet.", vm_name(&selected_vm.get()))
                            }}</p>
                            <p>"Create Snapshot saves a VM's current disk (and optionally memory) state."</p>
                        </div>
                    }.into_view()
                } else {
                    view! {
                        <table class="snapshot-table" id="snapshot-table">
                            <thead>
                                <tr>
                                    <th>"VM"</th>
                                    <th>"Name"</th>
                                    <th>"Description"</th>
                                    <th>"Parent"</th>
                                    <th>"Created"</th>
                                    <th>"Size"</th>
                                    <th>"Memory"</th>
                                    <th>"Actions"</th>
                                </tr>
                            </thead>
                            <tbody>
                                {list.clone().into_iter().map(|snapshot| {
                                    let parent = parent_label(&list, &snapshot);
                                    let name_restore = snapshot.name.clone();
                                    let ram_restore = snapshot.memory_included;
                                    let settings_restore = snapshot.settings_saved;
                                    let name_delete = snapshot.name.clone();
                                    let vm_id_restore = snapshot.vm_id.clone();
                                    let snapshot_id_restore = snapshot.id.clone();
                                    let settings_restore = snapshot.settings_saved;
                                    let vm_id_delete = snapshot.vm_id.clone();
                                    let snapshot_id_delete = snapshot.id.clone();
                                    let vm_href = format!("/vms/{}", snapshot.vm_id);
                                    let vm_label = vm_name(&snapshot.vm_id);

                                    view! {
                                        <tr data-snapshot-name=snapshot.name.clone() data-vm-id=snapshot.vm_id.clone()>
                                            <td><a href=vm_href>{vm_label}</a></td>
                                            <td title=snapshot.id.clone()><strong>{&snapshot.name}</strong></td>
                                            <td>
                                                {snapshot.description.as_ref().map(|d| d.to_string()).unwrap_or_else(|| "-".to_string())}
                                            </td>
                                            <td class="snapshot-parent">{parent}</td>
                                            <td><crate::utils::Time secs=snapshot.created_at/></td>
                                            <td class="snapshot-size">{snapshot.size_label()}</td>
                                            <td>
                                                {if snapshot.memory_included {
                                                    view! { <span class="badge badge-success">"Yes"</span> }.into_view()
                                                } else {
                                                    view! { <span class="badge badge-secondary">"No"</span> }.into_view()
                                                }}
                                            </td>
                                            <td class="actions">
                                                <button
                                                    class="btn btn-sm btn-primary"
                                                    title="Roll the VM back to this snapshot"
                                                    on:click=move |_| restore_snapshot(vm_id_restore.clone(), snapshot_id_restore.clone(), name_restore.clone(), ram_restore, settings_restore)
                                                >"Restore"</button>
                                                <button
                                                    class="btn btn-sm btn-danger"
                                                    on:click=move |_| delete_snapshot(vm_id_delete.clone(), snapshot_id_delete.clone(), name_delete.clone())
                                                >"Delete"</button>
                                            </td>
                                        </tr>
                                    }
                                }).collect_view()}
                            </tbody>
                        </table>
                    }.into_view()
                }
            }}

            // Create Snapshot dialog
            {move || {
                if show_create_dialog.get() {
                    view! {
                        <div class="modal">
                            <div class="modal-content">
                                <h2>"Create Snapshot"</h2>
                                <form id="create-snapshot-form" on:submit=submit_create>
                                    {move || create_error.get().map(|e| view! { <div class="alert alert-error" id="create-snapshot-error">{e}</div> })}
                                    <div class="form-group">
                                        <label for="snap-vm">"VM"</label>
                                        <select id="snap-vm" on:change=move |ev| set_snap_vm.set(event_target_value(&ev))>
                                            {move || vms.get().into_iter().map(|vm| {
                                                let id = vm.id.clone();
                                                view! { <option value=vm.id.clone() selected=move || snap_vm.get() == id>{format!("{} ({})", vm.name, vm.id)}</option> }
                                            }).collect_view()}
                                        </select>
                                    </div>
                                    <div class="form-group">
                                        <label for="snap-name">"Name"</label>
                                        <input id="snap-name" type="text" required prop:value=snap_name
                                            on:input=move |ev| set_snap_name.set(event_target_value(&ev))/>
                                    </div>
                                    <div class="form-group">
                                        <label for="snap-desc">"Description"</label>
                                        <input id="snap-desc" type="text" prop:value=snap_desc
                                            on:input=move |ev| set_snap_desc.set(event_target_value(&ev))/>
                                    </div>
                                    <div class="form-group">
                                        <label>
                                            // For a stopped VM the box used to be clickable and was silently ignored.
                                            <input id="snap-memory" type="checkbox"
                                                prop:checked=move || snap_memory.get() && snap_vm_running()
                                                disabled=move || !snap_vm_running()
                                                on:change=move |ev| set_snap_memory.set(event_target_checked(&ev))/>
                                            {move || if snap_vm_running() { " Include memory (RAM state)" } else { " Include memory (only for a running VM)" }}
                                        </label>
                                    </div>
                                    <div class="form-actions">
                                        <button type="button" class="btn btn-secondary"
                                            on:click=move |_| set_show_create_dialog.set(false)>"Cancel"</button>
                                        <button id="snap-submit" type="submit" class="btn btn-primary" disabled=creating>
                                            {move || if creating.get() { "Creating..." } else { "Create" }}
                                        </button>
                                    </div>
                                </form>
                            </div>
                        </div>
                    }.into_view()
                } else {
                    view! { <div></div> }.into_view()
                }
            }}
        </div>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snap(vm: &str, name: &str, at: i64) -> api::VmSnapshot {
        serde_json::from_value(serde_json::json!({
            "id": format!("{vm}-{name}"), "vm_id": vm, "name": name, "created_at": at
        }))
        .unwrap()
    }

    #[test]
    fn every_vms_snapshots_are_listed_newest_first() {
        let mut v = vec![
            snap("a", "old", 1_762_000_000),
            snap("b", "new", 1_763_400_000),
            snap("a", "mid", 1_762_800_000),
        ];
        sort_snapshots(&mut v);
        let names: Vec<_> = v.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, ["new", "mid", "old"]);
    }

    #[test]
    fn rows_name_their_parent_and_messages_use_names() {
        let mut child = snap("a", "two", 2);
        let root = snap("a", "one", 1);
        child.parent_id = Some(root.id.clone());
        let mut orphan = snap("a", "three", 3);
        orphan.parent_id = Some("gone".into());
        let all = vec![child.clone(), root.clone(), orphan.clone()];
        assert_eq!(parent_label(&all, &child), "one");
        assert_eq!(parent_label(&all, &root), "-");
        assert_eq!(parent_label(&all, &orphan), "(deleted)");
        let q = restore_question("web01", "before-upgrade");
        assert!(q.contains("web01") && q.contains("before-upgrade"));
        assert!(!q.contains("a-one"));
    }

    #[test]
    fn the_create_dialog_starts_on_a_useful_vm() {
        let ids = vec!["vm1".to_string(), "vm2".to_string()];
        assert_eq!(
            default_snapshot_vm("vm2", Some("vm1"), &ids).as_deref(),
            Some("vm2")
        );
        // all VMs shown: the VM snapshotted last, if it still exists
        assert_eq!(
            default_snapshot_vm("", Some("vm2"), &ids).as_deref(),
            Some("vm2")
        );
        assert_eq!(
            default_snapshot_vm("", Some("gone"), &ids).as_deref(),
            Some("vm1")
        );
        assert_eq!(default_snapshot_vm("", None, &[]), None);
    }
}
